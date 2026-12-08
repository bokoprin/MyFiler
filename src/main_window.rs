use std::cell::RefCell;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, FillRect, GetSysColor, MonitorFromRect, GetMonitorInfoW,
    HBRUSH, HFONT, InvalidateRect, MONITORINFO, MONITOR_DEFAULTTONEAREST, COLOR_HIGHLIGHT,
    COLOR_BTNFACE,
};
use windows::Win32::System::DataExchange::{AddClipboardFormatListener, RemoveClipboardFormatListener};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, SetCapture, ReleaseCapture, SetFocus, VK_CONTROL, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use crate::computer::{self, COMPUTER_PATH};
use crate::dialogs;
use crate::drop_rules::{self, DROPEFFECT_MOVE};
use crate::entry::FileEntry;
use crate::external_apps;
use crate::file_ops::{self, msg_box};
use crate::file_pane::{
    load_entries_sync_or_zip, parent_or_computer, FilePane, OFF_ADDRESS,
    OFF_BACK, OFF_FILTER, OFF_FWD, OFF_REFRESH, OFF_SEARCH_OPTS, OFF_UP,
};
use crate::search::{self, Matcher, SearchInfo, SearchOptions};
use crate::folder_tree::{FolderTree, TreeAction};
use crate::format::format_size;
use crate::icon_cache::{self, WM_APP_ICONS_UPDATED};
use crate::pane_group::{PaneGroup, TabMenuAction};
use crate::settings::{PaneState, Settings, ZOOM_STEPS};
use crate::shell_menu::{self, MenuExtra};
use crate::shortcuts::{
    self, ALL_SHORTCUTS, MOD_ALT, MOD_CONTROL, MOD_SHIFT, VK_DOWN,
    VK_RETURN, WHEEL_DOWN, WHEEL_UP,
};
use crate::ui_helpers::{
    client_rect, create_ui_font, delete_font, font_pixel_height, get_window_text, post_ui_callback,
    register_drop_target, revoke_drop_target, scale_dpi, set_window_text, start_file_drag,
    window_dpi, DropHandler, WM_APP_DEFERRED_INIT, WM_APP_WORK_DONE,
};
use crate::undo_history;
use crate::winutil::{
    combine_path, ends_with_ignore_ascii_case, file_name, log_error, parent_dir, path_equals,
    settings_dir, tick_ms, to_wide, user_profile_dir,
};
use crate::zip_support;

// メニューコマンド ID
const EM_SETSEL: u32 = 0x00B1;
const CMD_UNDO: u32 = 4001;
const CMD_NEW_WINDOW: u32 = 4002;
const CMD_NEW_TAB: u32 = 4003;
const CMD_CLOSE_TAB: u32 = 4004;
const CMD_REOPEN_TAB: u32 = 4005;
const CMD_EVERYTHING: u32 = 4006;
const CMD_NEOVIM: u32 = 4007;
const CMD_TERMINAL: u32 = 4008;
const CMD_WSL: u32 = 4009;
const CMD_SETTINGS_DIR: u32 = 4010;
const CMD_EXIT: u32 = 4011;

const CMD_DUAL_PANE: u32 = 4101;
const CMD_HORIZONTAL: u32 = 4102;
const CMD_TREE: u32 = 4103;
const CMD_HIDDEN: u32 = 4104;
const CMD_OVERLAYS: u32 = 4105;
const CMD_EXPLORER_MENU: u32 = 4106;

const CMD_ZOOM_IN: u32 = 4201;
const CMD_ZOOM_OUT: u32 = 4202;
const CMD_ZOOM_RESET: u32 = 4203;
const CMD_ZOOM_PRESET_BASE: u32 = 4210; // + index into [100,125,150,200,250,300]
const CMD_ZOOM_STEP_BASE: u32 = 4220;   // + index into ZOOM_STEPS

const CMD_ADD_FAVORITE: u32 = 4301;
const CMD_FAV_BASE: u32 = 5000;

const CMD_SHORTCUTS: u32 = 4501;
const CMD_ACTIVE_TAB_COLOR: u32 = 4502;
const CMD_HELP: u32 = 4601;

const ZOOM_PRESETS: [i32; 6] = [100, 125, 150, 200, 250, 300];
const TIMER_MAIN: usize = 1;
const SPLITTER_PX: i32 = 5;

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragSplit {
    None,
    Tree,
    Pane,
}

pub struct AppWindow {
    pub hwnd: HWND,
    pub settings: Settings,
    pub startup_path: Option<String>,
    pub dpi: u32,
    pub content_font: HFONT,
    pub tree: FolderTree,
    pub groups: [PaneGroup; 2],
    pub active_group: usize,
    pub group2_restored: bool,
    pub tx: mpsc::Sender<Box<dyn FnOnce() + Send>>,
    pub rx: mpsc::Receiver<Box<dyn FnOnce() + Send>>,
    // メニューハンドル
    hmenu_bar: HMENU,
    hmenu_file: HMENU,
    hmenu_view: HMENU,
    hmenu_font: HMENU,
    hmenu_step: HMENU,
    hmenu_fav: HMENU,
    // スプリッター
    drag_split: DragSplit,
    tree_split_rc: RECT,
    pane_split_rc: RECT,
    // 遅延・デバウンス状態
    appearance_dirty_since: Option<u64>,
    col_widths_dirty: bool,
    zoom_dirty: bool,
    pending_icon_zoom_since: Option<u64>,
    last_overlay_tick: u64,
    deferred_done: bool,
    window_icon: HICON,
    window_icon_small: HICON,
    // 実行中のバックグラウンドファイル操作の数と、終わったら閉じる予約
    active_file_ops: usize,
    close_when_ops_done: bool,
    // 切り取り表示用のクリップボード読み取り（別スレッド）。実行中に再要求が来たら終わってから読み直す。
    cut_read_running: bool,
    cut_read_again: bool,
}

thread_local! {
    static APP: RefCell<Option<Box<AppWindow>>> = const { RefCell::new(None) };
}

fn with_app<R>(f: impl FnOnce(&mut AppWindow) -> R) -> Option<R> {
    APP.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        guard.as_deref_mut().map(f)
    })
}

pub fn run(startup_path: Option<String>, settings: Settings, startup_bounds: Option<RECT>) {
    let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
    let cls_name = to_wide("MyFilerMainWindow");
    unsafe {
        let wc = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(main_wnd_proc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH((COLOR_BTNFACE.0 + 1) as *mut _),
            lpszClassName: PCWSTR(cls_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);
    }

    // ウィンドウ位置の計算
    let (mut x, mut y, mut w, mut h) = (CW_USEDEFAULT, CW_USEDEFAULT, 1200, 750);
    if let Some(rc) = startup_bounds {
        x = rc.left;
        y = rc.top;
        w = (rc.right - rc.left).max(300);
        h = (rc.bottom - rc.top).max(200);
    } else if let Some(b) = &settings.window_bounds {
        if b.len() == 4 && b[2] > 200 && b[3] > 150 {
            let rc = RECT { left: b[0], top: b[1], right: b[0] + b[2], bottom: b[1] + b[3] };
            let hmon = unsafe { MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST) };
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            if !hmon.is_invalid() && unsafe { GetMonitorInfoW(hmon, &mut mi) }.as_bool() {
                let wa = mi.rcWork;
                if rc.right > wa.left + 40 && rc.left < wa.right - 40 && rc.bottom > wa.top + 40 && rc.top < wa.bottom - 40 {
                    x = b[0];
                    y = b[1];
                    w = b[2];
                    h = b[3];
                }
            }
        }
    }

    let (hmenu_bar, hmenu_file, hmenu_view, hmenu_font, hmenu_step, hmenu_fav) = build_menu_bar(&settings);
    let wtitle = to_wide("MyFiler");
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(cls_name.as_ptr()),
            PCWSTR(wtitle.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            x, y, w, h,
            None,
            hmenu_bar,
            hinst,
            None,
        )
        .unwrap_or_default()
    };
    if hwnd.is_invalid() {
        log_error("CreateWindowExW failed");
        return;
    }

    icon_cache::set_notify_hwnd(hwnd);
    let dpi = window_dpi(hwnd);
    let content_font = create_ui_font(dpi, settings.content_zoom_percent);

    // 初期アイコンサイズを DPI とズームに合わせる
    let icon_sz = calc_icon_size(dpi, settings.content_zoom_percent);
    icon_cache::set_icon_size(icon_sz);

    let (tx, rx) = mpsc::channel();
    let tree = FolderTree::create(hwnd, content_font);
    // ツリー上端に親フォルダーを固定表示する。行のクリックはツリーのクリックと同じく、そのフォルダーを開く。
    crate::tree_sticky::attach(tree.hwnd, std::rc::Rc::new(|item| {
        with_app(|a| {
            if let Some(p) = a.tree.node_path(item) {
                let g = a.active_group;
                a.navigate_pane(g, &p, true, None, false);
            }
        });
    }));
    crate::breadcrumb::set_handler(on_crumb_action);
    if !settings.show_tree {
        unsafe { let _ = ShowWindow(tree.hwnd, SW_HIDE); }
    }
    let col_w = settings.list_column_widths.as_deref();
    let mut g1 = PaneGroup::create(hwnd, 0, content_font, dpi, col_w);
    let mut g2 = PaneGroup::create(hwnd, 1, content_font, dpi, col_w);
    g1.pane.show_hidden = settings.show_hidden;
    g2.pane.show_hidden = settings.show_hidden;
    g1.pane.grep_mode = settings.search_grep;
    g2.pane.grep_mode = settings.search_grep;
    g1.pane.update_shortcut_hints(&settings);
    g2.pane.update_shortcut_hints(&settings);
    g1.pane.set_active(true);
    if !settings.dual_pane {
        g2.set_visible(false);
    }

    let mut app = Box::new(AppWindow {
        hwnd,
        settings,
        startup_path,
        dpi,
        content_font,
        tree,
        groups: [g1, g2],
        active_group: 0,
        group2_restored: false,
        tx,
        rx,
        hmenu_bar,
        hmenu_file,
        hmenu_view,
        hmenu_font,
        hmenu_step,
        hmenu_fav,
        drag_split: DragSplit::None,
        tree_split_rc: RECT::default(),
        pane_split_rc: RECT::default(),
        appearance_dirty_since: None,
        col_widths_dirty: false,
        zoom_dirty: false,
        pending_icon_zoom_since: None,
        last_overlay_tick: tick_ms(),
        deferred_done: false,
        window_icon: HICON::default(),
        window_icon_small: HICON::default(),
        active_file_ops: 0,
        close_when_ops_done: false,
        cut_read_running: false,
        cut_read_again: false,
    });

    // 第1ペインのタブ復元＋先読み反映（最初の描画に間に合わせる）
    let home = user_profile_dir().to_string();
    let tabs1: Vec<PaneState> = if let Some(sp) = app.startup_path.clone() {
        vec![PaneState { path: Some(sp), sort_column: 0, sort_ascending: true }]
    } else if let Some(t) = &app.settings.tabs1 {
        t.clone()
    } else if let Some(p) = &app.settings.pane1 {
        vec![p.clone()]
    } else {
        vec![PaneState { path: Some(home.clone()), sort_column: 0, sort_ascending: true }]
    };
    let idx1 = if app.startup_path.is_some() { 0 } else { app.settings.tab_index1.max(0) as usize };
    app.groups[0].restore_tabs(&tabs1, idx1, &home);

    if app.settings.dual_pane {
        app.restore_group2();
    }

    app.layout_all();
    app.sync_menu_checks();

    // 初期パスを先読み済みなら即座に開く
    let start_p0 = app.groups[0].tabs[app.groups[0].selected].path.clone();
    let start_p1 = if app.settings.dual_pane {
        Some(app.groups[1].tabs[app.groups[1].selected].path.clone())
    } else {
        None
    };

    let show_cmd = if startup_bounds.is_none() && app.settings.maximized {
        SW_SHOWMAXIMIZED
    } else {
        SW_SHOWNORMAL
    };

    APP.with(|cell| *cell.borrow_mut() = Some(app));

    // 先読み結果があれば表示前に流し込む
    with_app(|a| {
        a.navigate_pane(0, &start_p0, false, None, true);
        if let Some(p1) = start_p1 {
            a.navigate_pane(1, &p1, false, None, true);
        }
        a.groups[0].pane.focus_list();
    });

    unsafe {
        let _ = AddClipboardFormatListener(hwnd);
        let _ = SetTimer(hwnd, TIMER_MAIN, 100, None);
        let _ = ShowWindow(hwnd, show_cmd);
        let _ = windows::Win32::Graphics::Gdi::UpdateWindow(hwnd);
        // 初回描画後にツリー構築・D&D 登録・アイコン取得・ZIP 一時クリーンアップを実行
        let _ = PostMessageW(hwnd, WM_APP_DEFERRED_INIT, WPARAM(0), LPARAM(0));
    }

    // メインメッセージループ
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        if handle_pre_translate_message(&msg) {
            continue;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    unsafe {
        let _ = KillTimer(hwnd, TIMER_MAIN);
        let _ = RemoveClipboardFormatListener(hwnd);
    }
    if let Some(mut app) = APP.with(|cell| cell.borrow_mut().take()) {
        revoke_drop_target(app.tree.hwnd);
        revoke_drop_target(app.groups[0].pane.list);
        revoke_drop_target(app.groups[1].pane.list);
        revoke_drop_target(app.groups[0].tabs_hwnd);
        revoke_drop_target(app.groups[1].tabs_hwnd);
        app.groups[0].pane.stop_watcher();
        app.groups[1].pane.stop_watcher();
        delete_font(&mut app.content_font);
        if !app.window_icon.is_invalid() {
            unsafe { let _ = DestroyIcon(app.window_icon); }
        }
        if !app.window_icon_small.is_invalid() {
            unsafe { let _ = DestroyIcon(app.window_icon_small); }
        }
    }
}

fn calc_icon_size(dpi: u32, zoom: i32) -> i32 {
    let raw = (16.0 * (dpi as f64) / 96.0 * (zoom as f64) / 100.0).round() as i32;
    let fh = font_pixel_height(dpi, zoom);
    raw.min(((fh as f64) * 1.2) as i32).clamp(icon_cache::MIN_ICON_SIZE, icon_cache::MAX_ICON_SIZE)
}

fn build_menu_bar(settings: &Settings) -> (HMENU, HMENU, HMENU, HMENU, HMENU, HMENU) {
    unsafe {
        let bar = CreateMenu().unwrap();
        let file = CreatePopupMenu().unwrap();
        let view = CreatePopupMenu().unwrap();
        let font = CreatePopupMenu().unwrap();
        let step = CreatePopupMenu().unwrap();
        let fav = CreatePopupMenu().unwrap();
        let opt = CreatePopupMenu().unwrap();
        let help = CreatePopupMenu().unwrap();

        let add = |m: HMENU, id: u32, text: &str| {
            if text == "-" {
                let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
            } else {
                let w = to_wide(text);
                let _ = AppendMenuW(m, MF_STRING, id as usize, PCWSTR(w.as_ptr()));
            }
        };
        let add_sc = |m: HMENU, id: u32, text: &str, sc_id: &str| {
            let lbl = shortcuts::label_id(settings, sc_id);
            let full = if lbl.is_empty() { text.to_string() } else { format!("{}\t{}", text, lbl) };
            add(m, id, &full);
        };

        // ファイル
        add_sc(file, CMD_UNDO, "元に戻す(&U)", "Undo");
        add(file, 0, "-");
        add_sc(file, CMD_NEW_WINDOW, "新しいウィンドウで開く(&N)", "NewWindow");
        add_sc(file, CMD_NEW_TAB, "新しいタブ(&T)", "NewTab");
        add_sc(file, CMD_CLOSE_TAB, "タブを閉じる(&W)", "CloseTab");
        add_sc(file, CMD_REOPEN_TAB, "閉じたタブを開く(&R)", "ReopenTab");
        add_sc(file, CMD_EVERYTHING, "Everythingで現在のフォルダーを検索", "Everything");
        add_sc(file, CMD_NEOVIM, "Neovimで現在のフォルダーを開く", "OpenNeovim");
        add_sc(file, CMD_TERMINAL, "ターミナルで現在のフォルダーを開く", "OpenTerminal");
        add_sc(file, CMD_WSL, "WSLで現在のフォルダーを開く", "OpenWsl");
        add(file, 0, "-");
        add(file, CMD_SETTINGS_DIR, "設定フォルダーを開く(&S)");
        add(file, 0, "-");
        add(file, CMD_EXIT, "終了(&X)");

        // 表示
        add_sc(view, CMD_DUAL_PANE, "2画面表示(&D)", "DualPane");
        add_sc(view, CMD_HORIZONTAL, "上下に並べる(&O)", "Horizontal");
        add_sc(view, CMD_TREE, "フォルダーツリー(&T)", "Tree");
        add(view, 0, "-");
        add_sc(view, CMD_HIDDEN, "隠しファイルを表示(&H)", "Hidden");
        add(view, CMD_OVERLAYS, "Git・SVN の状態マーク(&G)");
        add(view, 0, "-");
        add(view, CMD_EXPLORER_MENU, "エクスプローラーと同じ右クリックメニュー(&M)");

        // 文字サイズサブメニュー
        add_sc(font, CMD_ZOOM_IN, "文字を拡大", "ZoomIn");
        add_sc(font, CMD_ZOOM_OUT, "文字を縮小", "ZoomOut");
        add_sc(font, CMD_ZOOM_RESET, "文字サイズを標準に戻す", "ZoomReset");
        add(font, 0, "-");
        for (i, &p) in ZOOM_PRESETS.iter().enumerate() {
            add(font, CMD_ZOOM_PRESET_BASE + i as u32, &format!("{}%", p));
        }
        add(font, 0, "-");
        for (i, &st) in ZOOM_STEPS.iter().enumerate() {
            add(step, CMD_ZOOM_STEP_BASE + i as u32, &format!("{}%", st));
        }
        let wstep = to_wide("拡大・縮小の幅");
        let _ = AppendMenuW(font, MF_POPUP, step.0 as usize, PCWSTR(wstep.as_ptr()));
        let wfont = to_wide("文字サイズ");
        let _ = AppendMenuW(view, MF_POPUP, font.0 as usize, PCWSTR(wfont.as_ptr()));

        // お気に入り（開くたびに動的構築）
        add_sc(fav, CMD_ADD_FAVORITE, "現在のフォルダーを追加(&A)", "Favorite");

        // オプション / ヘルプ
        add(opt, CMD_SHORTCUTS, "ショートカットキーの設定(&K)");
        add(opt, CMD_ACTIVE_TAB_COLOR, "アクティブなタブの色(&C)…");
        add_sc(help, CMD_HELP, "キー操作一覧(&K)", "Help");

        let append_top = |sub: HMENU, label: &str| {
            let w = to_wide(label);
            let _ = AppendMenuW(bar, MF_POPUP, sub.0 as usize, PCWSTR(w.as_ptr()));
        };
        append_top(file, "ファイル(&F)");
        append_top(view, "表示(&V)");
        append_top(fav, "お気に入り(&A)");
        append_top(opt, "オプション(&O)");
        append_top(help, "ヘルプ(&H)");

        (bar, file, view, font, step, fav)
    }
}

impl AppWindow {
    fn active_pane(&self) -> &FilePane {
        &self.groups[self.active_group].pane
    }

    fn other_pane_idx(&self, idx: usize) -> Option<usize> {
        if self.settings.dual_pane { Some(1 - idx) } else { None }
    }

    fn restore_group2(&mut self) {
        if self.group2_restored {
            return;
        }
        self.group2_restored = true;
        let home = user_profile_dir().to_string();
        let tabs2: Vec<PaneState> = if let Some(t) = &self.settings.tabs2 {
            t.clone()
        } else if let Some(p) = &self.settings.pane2 {
            vec![p.clone()]
        } else {
            vec![PaneState { path: Some(home.clone()), sort_column: 0, sort_ascending: true }]
        };
        let idx2 = self.settings.tab_index2.max(0) as usize;
        self.groups[1].restore_tabs(&tabs2, idx2, &home);
    }

    fn layout_all(&mut self) {
        let rc = client_rect(self.hwnd);
        let w = (rc.right - rc.left).max(1);
        let h = (rc.bottom - rc.top).max(1);
        let split_px = scale_dpi(SPLITTER_PX, self.dpi);

        let mut right_left = rc.left;
        if self.settings.show_tree {
            let tw = scale_dpi(self.settings.tree_width, self.dpi).clamp(scale_dpi(60, self.dpi), (w - scale_dpi(200, self.dpi)).max(60));
            unsafe { let _ = MoveWindow(self.tree.hwnd, rc.left, rc.top, tw, h, true); }
            self.tree_split_rc = RECT { left: rc.left + tw, top: rc.top, right: rc.left + tw + split_px, bottom: rc.bottom };
            right_left = self.tree_split_rc.right;
        } else {
            self.tree_split_rc = RECT::default();
        }

        let right_rc = RECT { left: right_left, top: rc.top, right: rc.right, bottom: rc.bottom };
        if !self.settings.dual_pane {
            self.pane_split_rc = RECT::default();
            self.groups[0].layout(right_rc, self.dpi, self.settings.content_zoom_percent);
        } else {
            let ratio = self.settings.pane_ratio.clamp(0.1, 0.9);
            if !self.settings.horizontal {
                let rw = (right_rc.right - right_rc.left - split_px).max(100);
                let w1 = ((rw as f64) * ratio).round() as i32;
                let r1 = RECT { left: right_rc.left, top: right_rc.top, right: right_rc.left + w1, bottom: right_rc.bottom };
                self.pane_split_rc = RECT { left: r1.right, top: right_rc.top, right: r1.right + split_px, bottom: right_rc.bottom };
                let r2 = RECT { left: self.pane_split_rc.right, top: right_rc.top, right: right_rc.right, bottom: right_rc.bottom };
                self.groups[0].layout(r1, self.dpi, self.settings.content_zoom_percent);
                self.groups[1].layout(r2, self.dpi, self.settings.content_zoom_percent);
            } else {
                let rh = (right_rc.bottom - right_rc.top - split_px).max(100);
                let h1 = ((rh as f64) * ratio).round() as i32;
                let r1 = RECT { left: right_rc.left, top: right_rc.top, right: right_rc.right, bottom: right_rc.top + h1 };
                self.pane_split_rc = RECT { left: right_rc.left, top: r1.bottom, right: right_rc.right, bottom: r1.bottom + split_px };
                let r2 = RECT { left: right_rc.left, top: self.pane_split_rc.bottom, right: right_rc.right, bottom: right_rc.bottom };
                self.groups[0].layout(r1, self.dpi, self.settings.content_zoom_percent);
                self.groups[1].layout(r2, self.dpi, self.settings.content_zoom_percent);
            }
        }
    }

    fn rebuild_menu_bar(&mut self) {
        let old_bar = self.hmenu_bar;
        let (bar, file, view, font, step, fav) = build_menu_bar(&self.settings);
        self.hmenu_bar = bar;
        self.hmenu_file = file;
        self.hmenu_view = view;
        self.hmenu_font = font;
        self.hmenu_step = step;
        self.hmenu_fav = fav;
        self.sync_menu_checks();
        unsafe {
            let _ = SetMenu(self.hwnd, bar);
            let _ = DrawMenuBar(self.hwnd);
            if !old_bar.is_invalid() {
                let _ = DestroyMenu(old_bar);
            }
        }
    }

    fn sync_menu_checks(&self) {
        unsafe {
            let chk = |m: HMENU, id: u32, on: bool| {
                CheckMenuItem(m, id, (MF_BYCOMMAND | if on { MF_CHECKED } else { MF_UNCHECKED }).0);
            };
            chk(self.hmenu_view, CMD_DUAL_PANE, self.settings.dual_pane);
            chk(self.hmenu_view, CMD_HORIZONTAL, self.settings.horizontal);
            chk(self.hmenu_view, CMD_TREE, self.settings.show_tree);
            chk(self.hmenu_view, CMD_HIDDEN, self.settings.show_hidden);
            chk(self.hmenu_view, CMD_OVERLAYS, self.settings.show_overlays);
            chk(self.hmenu_view, CMD_EXPLORER_MENU, self.settings.explorer_context_menu);
            for (i, &p) in ZOOM_PRESETS.iter().enumerate() {
                chk(self.hmenu_font, CMD_ZOOM_PRESET_BASE + i as u32, self.settings.content_zoom_percent == p);
            }
            for (i, &st) in ZOOM_STEPS.iter().enumerate() {
                chk(self.hmenu_step, CMD_ZOOM_STEP_BASE + i as u32, self.settings.zoom_step == st);
            }
        }
    }

    fn rebuild_favorites_menu(&self) {
        unsafe {
            while GetMenuItemCount(self.hmenu_fav) > 0 {
                let _ = DeleteMenu(self.hmenu_fav, 0, MF_BYPOSITION);
            }
            let lbl = shortcuts::label_id(&self.settings, "Favorite");
            let add_txt = if lbl.is_empty() {
                "現在のフォルダーを追加(&A)".to_string()
            } else {
                format!("現在のフォルダーを追加(&A)\t{}", lbl)
            };
            let wadd = to_wide(&add_txt);
            let _ = AppendMenuW(self.hmenu_fav, MF_STRING, CMD_ADD_FAVORITE as usize, PCWSTR(wadd.as_ptr()));
            if !self.settings.favorites.is_empty() {
                let _ = AppendMenuW(self.hmenu_fav, MF_SEPARATOR, 0, PCWSTR::null());
                for (i, fav) in self.settings.favorites.iter().enumerate() {
                    let wf = to_wide(fav);
                    let _ = AppendMenuW(self.hmenu_fav, MF_STRING, (CMD_FAV_BASE + i as u32) as usize, PCWSTR(wf.as_ptr()));
                }
            }
        }
    }

    fn update_undo_menu_item(&self) {
        let desc = undo_history::description();
        let lbl = shortcuts::label_id(&self.settings, "Undo");
        let text = if lbl.is_empty() { desc } else { format!("{}\t{}", desc, lbl) };
        let w = to_wide(&text);
        let flags = MF_BYCOMMAND | MF_STRING | if undo_history::can_undo() { MF_ENABLED } else { MF_GRAYED };
        unsafe {
            let _ = ModifyMenuW(self.hmenu_file, CMD_UNDO, flags, CMD_UNDO as usize, PCWSTR(w.as_ptr()));
        }
    }

    fn update_title(&self) {
        let p = &self.active_pane().current_path;
        let title = if p.is_empty() {
            "MyFiler".to_string()
        } else {
            format!("{} - MyFiler", computer::display_path(p))
        };
        set_window_text(self.hwnd, &title);
    }

    fn set_active_group(&mut self, idx: usize) {
        let idx = if self.settings.dual_pane { idx.min(1) } else { 0 };
        let changed = self.active_group != idx;
        self.active_group = idx;
        self.groups[0].pane.set_active(idx == 0);
        self.groups[1].pane.set_active(idx == 1);
        self.update_title();
        if changed {
            for group in &self.groups {
                unsafe { let _ = InvalidateRect(group.tabs_hwnd, None, false); }
            }
            self.sync_tree();
        }
    }

    fn navigate_pane(&mut self, pane_idx: usize, raw_path: &str, push_history: bool, select_name: Option<String>, quiet: bool) {
        let normalized = FilePane::normalize_input_path(raw_path);
        let pane = &mut self.groups[pane_idx].pane;
        if let Some(c) = pane.load_cancel.take() {
            c.store(true, Ordering::Relaxed);
        }
        pane.nav_version = pane.nav_version.wrapping_add(1);
        let ver = pane.nav_version;
        let prev = pane.current_path.clone();
        let show_hidden = pane.show_hidden;
        let cancel = Arc::new(AtomicBool::new(false));
        pane.load_cancel = Some(Arc::clone(&cancel));
        set_window_text(pane.lbl_status, "読み込み中...");

        let target = normalized.clone();
        let main_hwnd = self.hwnd.0 as isize;
        let tx = self.tx.clone();
        // 存在確認も読み込みスレッドで行う。WSL やネットワーク上のパスは、確認だけで数秒かかることがある。
        std::thread::spawn(move || {
            let is_computer = computer::is_computer_path(Some(&target));
            let exists = !is_computer && Path::new(&target).exists();
            if !is_computer && !exists && zip_support::try_split(&target).is_none() {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                post_ui_callback(main_hwnd, &tx, move || {
                    with_app(|app| app.navigate_failed(pane_idx, ver, &target, quiet, exists));
                });
                return;
            }
            // ファイル指定なら親フォルダーを開いてそのファイルを選択
            if exists && Path::new(&target).is_file() && !zip_support::is_archive(&target) {
                if let Some(dir) = parent_dir(&target) {
                    let fname = file_name(&target).to_string();
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    post_ui_callback(main_hwnd, &tx, move || {
                        with_app(|app| {
                            if app.groups[pane_idx].pane.nav_version == ver {
                                app.navigate_pane(pane_idx, &dir, push_history, Some(fname), quiet);
                            }
                        });
                    });
                    return;
                }
            }
            let res = load_entries_sync_or_zip(&target, show_hidden, &cancel);
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            post_ui_callback(main_hwnd, &tx, move || {
                with_app(|app| {
                    app.finish_load(pane_idx, ver, target, prev, push_history, select_name, quiet, res);
                });
            });
        });
    }

    /// 開こうとした場所が見つからなかったとき（読み込みスレッドでの存在確認の結果）。
    fn navigate_failed(&mut self, pane_idx: usize, ver: u64, target: &str, quiet: bool, exists: bool) {
        let pane = &mut self.groups[pane_idx].pane;
        if pane.nav_version != ver {
            return;
        }
        pane.load_cancel = None;
        pane.update_status();
        if !quiet {
            msg_box(self.hwnd, &format!("開けません:
{}", target), "MyFiler", MB_OK | MB_ICONWARNING);
        } else if self.startup_path.is_some() && !exists {
            // コントロールパネル等の特殊フォルダーは標準エクスプローラーへ
            let _ = Command::new("explorer.exe").arg(target).spawn();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_load(
        &mut self,
        pane_idx: usize,
        ver: u64,
        target: String,
        prev: String,
        push_history: bool,
        select_name: Option<String>,
        quiet: bool,
        res: Result<(Vec<FileEntry>, Option<String>), String>,
    ) {
        let pane = &mut self.groups[pane_idx].pane;
        if pane.nav_version != ver {
            return;
        }
        match res {
            Ok((entries, zip_file)) => {
                let was_search = pane.search.is_some();
                pane.end_search();
                let changed = was_search || !path_equals(&pane.current_path, &target);
                if changed && push_history && !prev.is_empty() && !path_equals(&prev, &target) {
                    pane.back_stack.push(prev);
                    if pane.back_stack.len() > 100 {
                        pane.back_stack.remove(0);
                    }
                    pane.forward_stack.clear();
                }
                pane.current_path = target.clone();
                pane.zip_file = zip_file;
                pane.all_entries = entries;
                pane.sorted_state = None;
                pane.folder_size_status = None;
                pane.overlays.clear();
                pane.any_overlay = false;
                if changed {
                    pane.suppress_filter = true;
                    set_window_text(pane.txt_filter, "");
                    pane.suppress_filter = false;
                    if let Some(c) = pane.folder_size_cancel.take() {
                        c.store(true, Ordering::Relaxed);
                    }
                }
                pane.set_address(&target);
                let sel_keys = select_name.map(|n| vec![n]);
                pane.rebuild_view(sel_keys.as_deref(), 0, changed);
                pane.update_buttons();

                // 監視開始
                let main_hwnd = self.hwnd.0 as isize;
                let tx_w = self.tx.clone();
                let p_idx = pane_idx;
                pane.start_watcher(&target, &self.tx, move || {
                    post_ui_callback(main_hwnd, &tx_w, move || {
                        with_app(|a| {
                            a.groups[p_idx].pane.fs_dirty_since = Some(tick_ms());
                        });
                    });
                });

                // 空き容量取得
                let tx_s = self.tx.clone();
                pane.refresh_drive_space(!changed, &tx_s, move |sver, desc| {
                    with_app(|a| {
                        let p = &mut a.groups[p_idx].pane;
                        if p.drive_space_version == sver {
                            p.drive_space_text = desc;
                            p.update_status();
                        }
                    });
                });

                // オーバーレイ取得
                let show_ov = self.settings.show_overlays;
                let tx_o = self.tx.clone();
                pane.refresh_overlays(show_ov, &tx_o, move |tok, list| {
                    with_app(|a| a.groups[p_idx].pane.apply_overlays(tok, list));
                });

                self.groups[pane_idx].update_current_tab_title();
                if pane_idx == self.active_group {
                    self.update_title();
                    self.sync_tree();
                }
            }
            Err(err) => {
                pane.update_status();
                if !quiet {
                    msg_box(self.hwnd, &format!("開けません:\n{}\n\n{}", target, err), "MyFiler", MB_OK | MB_ICONWARNING);
                }
            }
        }
    }

    fn reload_pane(&mut self, pane_idx: usize) {
        let pane = &mut self.groups[pane_idx].pane;
        if pane.current_path.is_empty() {
            return;
        }
        if pane.renaming_index.is_some() {
            pane.reload_pending = true;
            return;
        }
        if let Some(info) = pane.search.clone() {
            self.start_search(pane_idx, SearchInfo::new(info.root, info.query, info.opts));
            return;
        }
        let path = pane.current_path.clone();
        let sel = pane.selected_entries().first().map(|e| e.selection_key().to_string());
        self.navigate_pane(pane_idx, &path, false, sel, true);
    }

    /// 選んでいるタブの中身を表示する（検索結果タブなら、残っている結果を出すか検索し直す）。
    fn show_selected_tab(&mut self, group_idx: usize) {
        let g = &mut self.groups[group_idx];
        let Some(session) = g.tabs.get(g.selected).cloned() else { return };
        g.pane.apply_session_immediate(&session);
        if let Some(info) = session.search {
            if session.entries.is_none() || !info.complete {
                self.start_search(group_idx, SearchInfo::new(info.root, info.query, info.opts));
            } else {
                g.pane.update_status();
            }
            return;
        }
        let path = session.path.clone();
        let sel = session.selected.first().cloned();
        self.navigate_pane(group_idx, &path, false, sel, true);
    }

    fn search_options(&self) -> SearchOptions {
        SearchOptions {
            case_sensitive: self.settings.search_case_sensitive,
            regex: self.settings.search_regex,
            grep: self.settings.search_grep,
        }
    }

    /// 検索欄の文字で、今のフォルダー以下を探す。結果はもう一方のペインの「検索結果」タブに出す。
    /// 検索結果タブの中で実行したときは、そのタブで探し直す。
    fn run_search(&mut self, src: usize) {
        let query = get_window_text(self.groups[src].pane.txt_filter).trim().to_string();
        if query.is_empty() {
            return;
        }
        let opts = self.search_options();
        if let Err(e) = Matcher::new(&query, opts) {
            msg_box(self.hwnd, &e, "検索", MB_OK | MB_ICONWARNING);
            return;
        }
        let (root, dst) = if let Some(s) = &self.groups[src].pane.search {
            (s.root.clone(), src)
        } else {
            let p = &self.groups[src].pane;
            if p.current_path.is_empty() || p.in_zip() || computer::is_computer_path(Some(&p.current_path)) {
                msg_box(self.hwnd, "この場所の中は検索できません。フォルダーを開いてから検索してください。", "検索", MB_OK | MB_ICONINFORMATION);
                return;
            }
            (p.current_path.clone(), 1 - src)
        };
        if dst != src {
            if !self.settings.dual_pane {
                self.toggle_dual_pane();
            }
            // もう一方のペインで検索結果タブを表示中ならそれを使い、そうでなければ新しいタブを開く
            if self.groups[dst].pane.search.is_none() {
                let (sc, sa) = (self.groups[dst].pane.sort_col, self.groups[dst].pane.sort_asc);
                self.groups[dst].add_tab(root.clone(), true, sc, sa);
            }
            // 元のペインの絞り込みは外す（結果は隣に出る）
            let sp = &mut self.groups[src].pane;
            sp.suppress_filter = true;
            set_window_text(sp.txt_filter, "");
            sp.suppress_filter = false;
            sp.filter_dirty_since = None;
            let keys = sp.selected_keys();
            sp.rebuild_view(Some(&keys), sp.top_index(), false);
        }
        // 入力中の検索で同じ条件の結果が出ていれば、探し直さずにそのまま使う
        let same = self.groups[dst].pane.search.as_ref().is_some_and(|s| {
            s.root == root && s.query == query && s.opts == opts
        });
        if !same {
            self.start_search(dst, SearchInfo::new(root, query, opts));
        }
        self.set_active_group(dst);
        self.groups[dst].pane.focus_list();
    }

    /// 検索欄への入力が止まったら、今のフォルダー以下を探して隣のペインに出す。
    /// 入力は続けられるように、フォーカスと検索欄の文字はそのままにする。
    fn incremental_search(&mut self, src: usize) {
        let p = &self.groups[src].pane;
        if p.search.is_some() || self.settings.search_grep {
            return;
        }
        let query = get_window_text(p.txt_filter).trim().to_string();
        if query.is_empty() || p.current_path.is_empty() || p.in_zip() || computer::is_computer_path(Some(&p.current_path)) {
            return;
        }
        let opts = self.search_options();
        // 正規表現の入力途中などで式が不正なら何もしない（Enter のときに知らせる）
        if Matcher::new(&query, opts).is_err() {
            return;
        }
        let root = p.current_path.clone();
        let txt = p.txt_filter;
        let had_focus = unsafe { GetFocus() } == txt;
        let dst = 1 - src;
        if let Some(s) = &self.groups[dst].pane.search {
            if s.root == root && s.query == query && s.opts == opts {
                return;
            }
        }
        if !self.settings.dual_pane {
            self.toggle_dual_pane();
        }
        if self.groups[dst].pane.search.is_none() {
            let (sc, sa) = (self.groups[dst].pane.sort_col, self.groups[dst].pane.sort_asc);
            self.groups[dst].add_tab(root.clone(), true, sc, sa);
        }
        self.start_search(dst, SearchInfo::new(root, query, opts));
        // 2画面への切り替えなどで入力欄からフォーカスが外れたときだけ戻す
        unsafe {
            if had_focus && GetFocus() != txt {
                let _ = SetFocus(txt);
            }
        }
        if self.active_group != src {
            self.set_active_group(src);
        }
    }

    /// pane_idx のペインを検索結果表示にして、別スレッドで探し始める。
    fn start_search(&mut self, pane_idx: usize, info: SearchInfo) {
        let matcher = match Matcher::new(&info.query, info.opts) {
            Ok(m) => m,
            Err(e) => {
                msg_box(self.hwnd, &e, "検索", MB_OK | MB_ICONWARNING);
                return;
            }
        };
        let pane = &mut self.groups[pane_idx].pane;
        pane.begin_search(info.clone(), false);
        let ver = pane.nav_version;
        let cancel = Arc::new(AtomicBool::new(false));
        pane.load_cancel = Some(Arc::clone(&cancel));
        let show_hidden = pane.show_hidden;
        self.groups[pane_idx].update_current_tab_title();
        if pane_idx == self.active_group {
            self.update_title();
        }
        let main_hwnd = self.hwnd.0 as isize;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let outcome = search::run_best(&info.root, &matcher, &info.query, info.opts, show_hidden, &cancel, |batch, scanned| {
                post_ui_callback(main_hwnd, &tx, move || {
                    with_app(|a| {
                        let p = &mut a.groups[pane_idx].pane;
                        if p.nav_version == ver {
                            p.append_search_results(batch, scanned);
                        }
                    });
                });
            });
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            post_ui_callback(main_hwnd, &tx, move || {
                with_app(|a| {
                    let p = &mut a.groups[pane_idx].pane;
                    if p.nav_version != ver {
                        return;
                    }
                    p.load_cancel = None;
                    if let Some(s) = &mut p.search {
                        s.complete = true;
                        s.truncated = outcome.truncated;
                        s.scanned_dirs = outcome.scanned_dirs;
                        s.everything = outcome.everything;
                    }
                    let sel = p.selected_keys();
                    let top = p.top_index();
                    p.rebuild_view(Some(&sel), top, false);
                    a.groups[pane_idx].update_current_tab_title();
                });
            });
        });
    }

    /// 検索欄の右の ▾ ボタン：検索の設定メニュー。
    fn show_search_options_menu(&mut self, idx: usize) {
        let Ok(hmenu) = (unsafe { CreatePopupMenu() }) else { return };
        let add = |id: usize, text: &str, checked: bool| unsafe {
            if text == "-" {
                let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
            } else {
                let w = to_wide(text);
                let f = if checked { MF_STRING | MF_CHECKED } else { MF_STRING };
                let _ = AppendMenuW(hmenu, f, id, PCWSTR(w.as_ptr()));
            }
        };
        let has_text = !get_window_text(self.groups[idx].pane.txt_filter).trim().is_empty();
        let label = if self.groups[idx].pane.search.is_some() { "この条件で探し直す\tEnter" } else { "このフォルダー以下を検索\tEnter" };
        unsafe {
            let w = to_wide(label);
            let f = if has_text { MF_STRING } else { MF_STRING | MF_GRAYED };
            let _ = AppendMenuW(hmenu, f, 1, PCWSTR(w.as_ptr()));
        }
        add(0, "-", false);
        add(2, "大文字と小文字を区別する", self.settings.search_case_sensitive);
        add(3, "正規表現を使う", self.settings.search_regex);
        add(4, "ファイルの中身を検索する（grep）", self.settings.search_grep);
        let mut rc = RECT::default();
        unsafe { let _ = GetWindowRect(self.groups[idx].pane.btn_search_opts, &mut rc); }
        unsafe { let _ = SetForegroundWindow(self.hwnd); }
        let cmd = unsafe {
            TrackPopupMenuEx(hmenu, (TPM_RETURNCMD | TPM_RIGHTALIGN).0, rc.right, rc.bottom, self.hwnd, None).0 as u32
        };
        unsafe { let _ = DestroyMenu(hmenu); }
        match cmd {
            1 => self.run_search(idx),
            2 => self.settings.search_case_sensitive = !self.settings.search_case_sensitive,
            3 => self.settings.search_regex = !self.settings.search_regex,
            4 => {
                self.settings.search_grep = !self.settings.search_grep;
                for g in 0..2 {
                    self.groups[g].pane.grep_mode = self.settings.search_grep;
                    self.groups[g].pane.update_shortcut_hints(&self.settings);
                    let keys = self.groups[g].pane.selected_keys();
                    let top = self.groups[g].pane.top_index();
                    self.groups[g].pane.rebuild_view(Some(&keys), top, false);
                }
            }
            _ => {}
        }
        if cmd >= 2 {
            unsafe { let _ = SetFocus(self.groups[idx].pane.txt_filter); }
        }
    }

    /// 検索結果で選んだ項目の場所を、もう一方のペインで開く。
    fn open_result_location(&mut self, idx: usize) {
        let Some(e) = self.groups[idx].pane.selected_entries().first().map(|e| (*e).clone()) else { return };
        let dst = if self.settings.dual_pane { 1 - idx } else { idx };
        self.navigate_pane(dst, &e.parent_path, true, Some(e.name.clone()), false);
        self.set_active_group(dst);
        self.groups[dst].pane.focus_list();
    }

    fn reload_visible_panes(&mut self) {
        self.reload_pane(0);
        if self.settings.dual_pane {
            self.reload_pane(1);
        }
    }

    fn switch_tab(&mut self, group_idx: usize, new_tab: usize) {
        if new_tab >= self.groups[group_idx].tabs.len() {
            return;
        }
        self.groups[group_idx].save_current_tab();
        self.groups[group_idx].selected = new_tab;
        unsafe {
            SendMessageW(self.groups[group_idx].tabs_hwnd, TCM_SETCURSEL, WPARAM(new_tab), LPARAM(0));
            let _ = InvalidateRect(self.groups[group_idx].tabs_hwnd, None, false);
        }
        self.show_selected_tab(group_idx);
        if group_idx == self.active_group {
            self.update_title();
            self.sync_tree();
        }
    }

    fn open_selected(&mut self, pane_idx: usize) {
        let entries: Vec<FileEntry> = self.groups[pane_idx].pane.selected_entries().into_iter().cloned().collect();
        if entries.is_empty() {
            return;
        }
        if entries.len() == 1 {
            let e = &entries[0];
            if e.is_computer() {
                self.navigate_pane(pane_idx, COMPUTER_PATH, true, None, false);
                return;
            }
            if e.is_dir {
                let p = e.full_path();
                self.navigate_pane(pane_idx, &p, true, None, false);
                return;
            }
            let full = e.full_path();
            if zip_support::is_archive(&full) && !self.groups[pane_idx].pane.in_zip() {
                self.navigate_pane(pane_idx, &full, true, None, false);
                return;
            }
            if ends_with_ignore_ascii_case(&full, ".lnk") && !self.groups[pane_idx].pane.in_zip() {
                if let Some(target) = file_ops::resolve_shortcut(&full) {
                    if Path::new(&target).is_dir() {
                        self.navigate_pane(pane_idx, &target, true, None, false);
                        return;
                    }
                }
            }
        }
        // ファイルを開く（ZIP 内なら一時展開してから開く）
        if let Some(zip_file) = self.groups[pane_idx].pane.zip_file.clone() {
            let inners: Vec<String> = entries.iter().filter_map(|e| e.zip_inner.as_deref().map(str::to_string)).collect();
            let tmp = zip_support::new_temp_dir();
            let main_hwnd = self.hwnd.0 as isize;
            let tx = self.tx.clone();
            set_window_text(self.groups[pane_idx].pane.lbl_status, "アーカイブを展開中...");
            std::thread::spawn(move || {
                let res = zip_support::extract(&zip_file, &inners, &tmp);
                post_ui_callback(main_hwnd, &tx, move || {
                    let hwnd = HWND(main_hwnd as *mut _);
                    with_app(|a| a.groups[pane_idx].pane.update_status());
                    match res {
                        Ok(extracted) => {
                            for p in extracted {
                                file_ops::open(hwnd, &p);
                            }
                        }
                        Err(e) => msg_box(hwnd, &format!("展開できませんでした:\n{}", e), "MyFiler", MB_OK | MB_ICONWARNING),
                    }
                });
            });
        } else {
            for e in entries {
                file_ops::open(self.hwnd, &e.full_path());
            }
        }
    }

    fn go_back(&mut self, pane_idx: usize) {
        let Some(prev) = self.groups[pane_idx].pane.back_stack.pop() else { return };
        let cur = self.groups[pane_idx].pane.current_path.clone();
        if !cur.is_empty() {
            self.groups[pane_idx].pane.forward_stack.push(cur);
        }
        self.navigate_pane(pane_idx, &prev, false, None, false);
    }

    fn go_forward(&mut self, pane_idx: usize) {
        let Some(next) = self.groups[pane_idx].pane.forward_stack.pop() else { return };
        let cur = self.groups[pane_idx].pane.current_path.clone();
        if !cur.is_empty() {
            self.groups[pane_idx].pane.back_stack.push(cur);
        }
        self.navigate_pane(pane_idx, &next, false, None, false);
    }

    fn go_up(&mut self, pane_idx: usize) {
        let cur = self.groups[pane_idx].pane.current_path.clone();
        if let Some(parent) = parent_or_computer(&cur) {
            let sel = if computer::is_computer_path(Some(&parent)) {
                Some(cur)
            } else {
                Some(file_name(&cur).to_string())
            };
            self.navigate_pane(pane_idx, &parent, true, sel, false);
        }
    }

    fn sync_tree(&mut self) {
        if !self.settings.show_tree || !self.tree.built {
            return;
        }
        let mut path = self.active_pane().current_path.clone();
        if let Some(z) = &self.active_pane().zip_file {
            if let Some(dir) = parent_dir(z) {
                path = dir;
            }
        }
        let (target_node, need_load) = self.tree.find_sync_step(&path);
        if let Some(load_h) = need_load {
            let show_hidden = self.settings.show_hidden;
            let tx = self.tx.clone();
            self.tree.request_children(load_h, show_hidden, &tx, move |h, dirs| {
                with_app(|a| {
                    a.tree.apply_children(h, dirs);
                    a.sync_tree();
                });
            });
        } else if target_node != 0 {
            self.tree.select_node(target_node);
        }
    }

    fn apply_zoom(&mut self, percent: i32) {
        let percent = percent.clamp(50, 300);
        if self.settings.content_zoom_percent == percent {
            return;
        }
        self.settings.content_zoom_percent = percent;
        delete_font(&mut self.content_font);
        self.content_font = create_ui_font(self.dpi, percent);
        crate::ui_helpers::set_font(self.tree.hwnd, self.content_font, true);
        self.groups[0].set_font(self.content_font);
        self.groups[1].set_font(self.content_font);
        self.layout_all();
        self.sync_menu_checks();
        self.pending_icon_zoom_since = Some(tick_ms());
        self.mark_appearance_dirty(false, true);
    }

    fn apply_settled_icon_size(&mut self) {
        let sz = calc_icon_size(self.dpi, self.settings.content_zoom_percent);
        if let Some(old_himl) = icon_cache::set_icon_size(sz) {
            self.tree.set_image_list();
            self.groups[0].pane.set_image_list();
            self.groups[1].pane.set_image_list();
            icon_cache::destroy_himl(old_himl);
            self.tree.refresh_icons();
            let item_h = (font_pixel_height(self.dpi, self.settings.content_zoom_percent) + scale_dpi(4, self.dpi)).max(sz + 2);
            self.tree.set_item_height(item_h);
            unsafe {
                let _ = InvalidateRect(self.groups[0].pane.list, None, false);
                let _ = InvalidateRect(self.groups[1].pane.list, None, false);
            }
        }
    }

    fn mark_appearance_dirty(&mut self, cols: bool, zoom: bool) {
        if cols { self.col_widths_dirty = true; }
        if zoom { self.zoom_dirty = true; }
        self.appearance_dirty_since = Some(tick_ms());
    }

    fn flush_appearance(&mut self) {
        if self.appearance_dirty_since.take().is_some() {
            let cols = self.col_widths_dirty;
            let zoom = self.zoom_dirty;
            self.col_widths_dirty = false;
            self.zoom_dirty = false;
            self.settings.save(false, cols, zoom);
        }
    }

    fn open_new_window(&mut self, path: &str) {
        self.flush_appearance();
        let mut rc = RECT::default();
        unsafe { let _ = GetWindowRect(self.hwnd, &mut rc); }
        let hmon = unsafe { MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST) };
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let work = if !hmon.is_invalid() && unsafe { GetMonitorInfoW(hmon, &mut mi) }.as_bool() {
            mi.rcWork
        } else {
            RECT { left: 0, top: 0, right: 1920, bottom: 1080 }
        };
        let ox = scale_dpi(28, self.dpi);
        let oy = scale_dpi(40, self.dpi);
        let w = (rc.right - rc.left).min((work.right - work.left - ox).max(200));
        let h = (rc.bottom - rc.top).min((work.bottom - work.top - oy).max(150));
        let nx = if rc.left + ox <= work.right - w { rc.left + ox } else { (rc.left - ox).max(work.left) };
        let ny = if rc.top + oy <= work.bottom - h { rc.top + oy } else { (rc.top - oy).max(work.top) };
        if let Ok(exe) = std::env::current_exe() {
            let _ = Command::new(exe)
                .args([
                    "--new-window-bounds",
                    &nx.to_string(),
                    &ny.to_string(),
                    &w.to_string(),
                    &h.to_string(),
                    path,
                ])
                .spawn();
        }
    }

    fn add_favorite(&mut self, path: &str) {
        if path.is_empty() || computer::is_computer_path(Some(path)) {
            return;
        }
        if self.settings.favorites.iter().any(|f| path_equals(f, path)) {
            return;
        }
        self.settings.favorites.push(path.to_string());
        self.settings.save(false, false, false);
        self.tree.rebuild_favorites(&self.settings.favorites);
    }

    fn remove_favorite(&mut self, path: &str) {
        self.settings.favorites.retain(|f| !path_equals(f, path));
        self.settings.save(false, false, false);
        self.tree.rebuild_favorites(&self.settings.favorites);
    }

    fn toggle_dual_pane(&mut self) {
        self.settings.dual_pane = !self.settings.dual_pane;
        if self.settings.dual_pane {
            self.restore_group2();
            self.groups[1].set_visible(true);
            self.show_selected_tab(1);
        } else {
            self.groups[1].save_current_tab();
            self.groups[1].set_visible(false);
            if self.active_group == 1 {
                self.set_active_group(0);
                self.groups[0].pane.focus_list();
            }
        }
        self.layout_all();
        self.sync_menu_checks();
    }

    fn toggle_horizontal(&mut self) {
        self.settings.horizontal = !self.settings.horizontal;
        self.layout_all();
        self.sync_menu_checks();
    }

    fn toggle_tree(&mut self) {
        self.settings.show_tree = !self.settings.show_tree;
        unsafe { let _ = ShowWindow(self.tree.hwnd, if self.settings.show_tree { SW_SHOW } else { SW_HIDE }); }
        if self.settings.show_tree && !self.tree.built {
            self.build_tree();
        }
        self.layout_all();
        self.sync_menu_checks();
        self.sync_tree();
    }

    fn build_tree(&mut self) {
        let favs = self.settings.favorites.clone();
        let tx = self.tx.clone();
        let on_tip = |h: isize, desc: String| {
            with_app(|a| a.tree.set_tooltip(h, desc));
        };
        self.tree.build(
            &favs,
            &tx,
            move |drives| {
                with_app(|a| {
                    let tx2 = a.tx.clone();
                    a.tree.populate_drives(&drives, &tx2, move |h, desc| {
                        with_app(|app| app.tree.set_tooltip(h, desc));
                    });
                    a.sync_tree();
                });
            },
            on_tip,
        );
        let item_h = (font_pixel_height(self.dpi, self.settings.content_zoom_percent) + scale_dpi(4, self.dpi))
            .max(icon_cache::icon_size() + 2);
        self.tree.set_item_height(item_h);
    }

    fn toggle_hidden(&mut self) {
        self.settings.show_hidden = !self.settings.show_hidden;
        self.groups[0].pane.show_hidden = self.settings.show_hidden;
        self.groups[1].pane.show_hidden = self.settings.show_hidden;
        self.reload_visible_panes();
        self.sync_menu_checks();
    }

    fn execute_shortcut_id(&mut self, id: &str) -> bool {
        let idx = self.active_group;
        match id {
            "ZoomIn" => self.apply_zoom(self.settings.content_zoom_percent + self.settings.zoom_step),
            "ZoomOut" => self.apply_zoom(self.settings.content_zoom_percent - self.settings.zoom_step),
            "ZoomReset" => self.apply_zoom(100),
            "Undo" => self.do_undo(),
            "NewWindow" => {
                let p = self.active_pane().current_path.clone();
                let target = if p.is_empty() { FilePane::home_dir() } else { p };
                self.open_new_window(&target);
            }
            "NewTab" => {
                let p = self.active_pane().current_path.clone();
                let target = if p.is_empty() { FilePane::home_dir() } else { p };
                let (sc, sa) = (self.active_pane().sort_col, self.active_pane().sort_asc);
                let new_i = self.groups[idx].add_tab(target.clone(), true, sc, sa);
                self.switch_tab(idx, new_i);
                self.groups[idx].pane.focus_list();
            }
            "CloseTab" => {
                let sel = self.groups[idx].selected;
                if idx == 1 && self.settings.dual_pane && self.groups[1].tabs.len() <= 1 {
                    // 右（下）の最後のタブなら、2画面表示の切り替えと同じく1画面にする
                    self.toggle_dual_pane();
                } else if self.groups[idx].tabs.len() <= 1 {
                    // 閉じるタブが最後の1つなら、メニューの「終了」と同じくウィンドウを閉じる
                    unsafe { let _ = PostMessageW(self.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)); }
                } else if self.groups[idx].close_tab(sel) {
                    let cur = self.groups[idx].selected;
                    self.switch_tab(idx, cur);
                    self.groups[idx].pane.focus_list();
                }
            }
            "NextTab" => {
                let n = self.groups[idx].tabs.len();
                if n > 1 {
                    let next = (self.groups[idx].selected + 1) % n;
                    self.switch_tab(idx, next);
                    self.groups[idx].pane.focus_list();
                }
            }
            "PreviousTab" => {
                let n = self.groups[idx].tabs.len();
                if n > 1 {
                    let prev = (self.groups[idx].selected + n - 1) % n;
                    self.switch_tab(idx, prev);
                    self.groups[idx].pane.focus_list();
                }
            }
            "ReopenTab" => {
                if let Some(p) = self.groups[idx].closed_paths.pop() {
                    let (sc, sa) = (self.active_pane().sort_col, self.active_pane().sort_asc);
                    let ni = self.groups[idx].add_tab(p, true, sc, sa);
                    self.switch_tab(idx, ni);
                    self.groups[idx].pane.focus_list();
                }
            }
            "OtherPane" => {
                if !self.settings.dual_pane { return false; }
                let other = 1 - idx;
                self.set_active_group(other);
                self.groups[other].pane.focus_list();
            }
            "DualPane" => self.toggle_dual_pane(),
            "Horizontal" => self.toggle_horizontal(),
            "Tree" => self.toggle_tree(),
            "Hidden" => self.toggle_hidden(),
            "Favorite" => {
                let p = self.active_pane().current_path.clone();
                self.add_favorite(&p);
            }
            "Help" => dialogs::show_help_dialog(self.hwnd, &self.settings),
            "Everything" => self.open_external_app("Everything"),
            "OpenNeovim" => self.open_external_app("Neovim"),
            "OpenTerminal" => self.open_external_app("Terminal"),
            "OpenWsl" => self.open_external_app("WSL"),
            "Back" => self.go_back(idx),
            "Forward" => self.go_forward(idx),
            "Up" | "UpList" => self.go_up(idx),
            "Refresh" => self.reload_pane(idx),
            "Address" => self.groups[idx].pane.begin_address_edit(),
            "Filter" => {
                let ed = self.groups[idx].pane.txt_filter;
                unsafe {
                    let _ = SetFocus(ed);
                    SendMessageW(ed, EM_SETSEL, WPARAM(0), LPARAM(-1));
                }
            }
            "Rename" => self.groups[idx].pane.begin_rename(),
            "Delete" => self.delete_selected(idx, false),
            "DeletePermanently" => self.delete_selected(idx, true),
            "Copy" => self.copy_or_cut(idx, false),
            "Cut" => self.copy_or_cut(idx, true),
            "Paste" => self.paste_into(idx),
            "SelectAll" => self.groups[idx].pane.set_item_state(-1, LVIS_SELECTED.0, LVIS_SELECTED.0),
            "NewFolder" => self.create_new_folder(idx),
            "CopyPaths" => self.copy_paths(idx),
            "Properties" => self.show_selected_properties(idx),
            _ => return false,
        }
        true
    }

    fn open_external_app(&self, kind: &str) {
        let pane = self.active_pane();
        if pane.in_zip() {
            msg_box(self.hwnd, "ZIP内のフォルダーは開けません。通常のフォルダーに移動してください。", kind, MB_OK | MB_ICONWARNING);
            return;
        }
        // フォルダーを1つだけ選んでいれば、そのフォルダーを開く。それ以外は表示中のフォルダーを開く。
        let selected_dir = match pane.selected_entries().as_slice() {
            [e] if e.is_dir && e.zip_inner.is_none() => Some(e.full_path()).filter(|p| Path::new(p).is_dir()),
            _ => None,
        };
        let folder = selected_dir.as_deref().unwrap_or(&pane.current_path);
        if !Path::new(folder).is_dir() {
            msg_box(self.hwnd, "開くフォルダーが読み込まれていません。", kind, MB_OK | MB_ICONWARNING);
            return;
        }
        let res = match kind {
            "Everything" => external_apps::open_everything(&self.settings.everything_path, folder),
            "Neovim" => external_apps::open_neovim(&self.settings.neovim_path, folder),
            "Terminal" => external_apps::open_terminal(folder),
            "WSL" => external_apps::open_wsl(folder),
            _ => Ok(()),
        };
        if let Err(e) = res {
            msg_box(self.hwnd, &e, kind, MB_OK | MB_ICONWARNING);
        }
    }

    fn do_undo(&mut self) {
        if !undo_history::can_undo() {
            return;
        }
        if let Err(err) = undo_history::try_undo(self.hwnd) {
            msg_box(self.hwnd, &err, "元に戻す", MB_OK | MB_ICONWARNING);
        }
        self.reload_visible_panes();
    }

    /// コピー・移動・削除を別スレッドで実行する（進捗ダイアログは出るが、その間もウィンドウを操作できる）。
    /// 終わったら UI スレッドで元に戻す履歴を記録し、`after` を呼ぶ。
    fn start_file_op(&mut self, op: Option<file_ops::PlannedOp>, after: impl FnOnce(&mut AppWindow, bool) + Send + 'static) {
        let Some(op) = op else { return };
        self.active_file_ops += 1;
        let main_hwnd = self.hwnd.0 as isize;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            unsafe { let _ = windows::Win32::System::Ole::OleInitialize(None); }
            let out = file_ops::execute(HWND(main_hwnd as *mut _), &op);
            post_ui_callback(main_hwnd, &tx, move || {
                with_app(|a| {
                    a.active_file_ops = a.active_file_ops.saturating_sub(1);
                    if a.close_when_ops_done {
                        // 閉じる予約中は結果の記録だけ行い、最後の操作が終わったら閉じる
                        let _ = file_ops::finish(a.hwnd, &out);
                        if a.active_file_ops == 0 {
                            unsafe { let _ = DestroyWindow(a.hwnd); }
                        }
                        return;
                    }
                    let ok = file_ops::finish(a.hwnd, &out);
                    after(a, ok);
                });
            });
            unsafe { windows::Win32::System::Ole::OleUninitialize(); }
        });
    }

    fn copy_or_cut(&mut self, idx: usize, cut: bool) {
        let pane = &self.groups[idx].pane;
        let sel: Vec<FileEntry> = pane.selected_entries().into_iter().cloned().collect();
        if sel.is_empty() {
            return;
        }
        if let Some(zip_file) = &pane.zip_file {
            if cut { return; }
            let inners: Vec<String> = sel.iter().filter_map(|e| e.zip_inner.as_deref().map(str::to_string)).collect();
            let tmp = zip_support::new_temp_dir();
            if let Ok(paths) = zip_support::extract(zip_file, &inners, &tmp) {
                file_ops::set_clipboard_files(self.hwnd, &paths, false);
            }
        } else {
            let paths: Vec<String> = sel.into_iter().filter(|e| e.location_path.is_none()).map(|e| e.full_path()).collect();
            if !paths.is_empty() {
                file_ops::set_clipboard_files(self.hwnd, &paths, cut);
                self.refresh_cut_paths();
            }
        }
    }

    fn paste_into(&mut self, idx: usize) {
        let Some(dest) = self.groups[idx].pane.writable_folder().map(|s| s.to_string()) else { return };
        let Some((files, cut)) = file_ops::get_clipboard_files(self.hwnd) else { return };
        if files.is_empty() {
            return;
        }
        let op = if cut { file_ops::plan_move(&files, &dest) } else { file_ops::plan_copy(&files, &dest) };
        self.start_file_op(op, move |a, ok| {
            if ok && cut {
                unsafe {
                    if file_ops::open_clipboard_retry(a.hwnd) {
                        let _ = windows::Win32::System::DataExchange::EmptyClipboard();
                        let _ = windows::Win32::System::DataExchange::CloseClipboard();
                    }
                }
            }
            a.refresh_cut_paths();
            a.reload_visible_panes();
        });
    }

    fn delete_selected(&mut self, idx: usize, permanent: bool) {
        if self.groups[idx].pane.in_zip() {
            return;
        }
        let paths: Vec<String> = self.groups[idx]
            .pane
            .selected_entries()
            .into_iter()
            .filter(|e| e.location_path.is_none())
            .map(|e| e.full_path())
            .collect();
        if paths.is_empty() {
            return;
        }
        let op = file_ops::plan_delete(&paths, permanent);
        self.start_file_op(op, |a, ok| if ok { a.reload_visible_panes(); });
    }

    fn create_new_folder(&mut self, idx: usize) {
        let Some(dir) = self.groups[idx].pane.writable_folder().map(|s| s.to_string()) else { return };
        let Some(name) = dialogs::show_input_dialog(self.hwnd, "新しいフォルダー", "フォルダー名:", "新しいフォルダー") else { return };
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let full = combine_path(&dir, name);
        match std::fs::create_dir(&full) {
            Ok(()) => {
                undo_history::record_created_folder(&full);
                self.navigate_pane(idx, &dir, false, Some(name.to_string()), true);
            }
            Err(e) => msg_box(self.hwnd, &format!("作成できませんでした:\n{}", e), "MyFiler", MB_OK | MB_ICONWARNING),
        }
    }

    fn copy_paths(&self, idx: usize) {
        let pane = &self.groups[idx].pane;
        let sel = pane.selected_entries();
        let text = if sel.is_empty() {
            if pane.current_path.is_empty() {
                return;
            }
            format!("\"{}\"", pane.current_path)
        } else {
            sel.into_iter()
                .map(|e| format!("\"{}\"", e.full_path()))
                .collect::<Vec<_>>()
                .join("\r\n")
        };
        file_ops::set_clipboard_text(self.hwnd, &text);
    }

    fn show_selected_properties(&self, idx: usize) {
        let target = self.groups[idx]
            .pane
            .selected_entries()
            .first()
            .map(|e| e.full_path())
            .unwrap_or_else(|| self.groups[idx].pane.current_path.clone());
        if !target.is_empty() {
            file_ops::show_properties(self.hwnd, &target);
        }
    }

    fn prepare_pane_context_menu(&self, idx: usize, extended: bool) -> Option<(String, Vec<FileEntry>, bool, bool, Option<String>, bool)> {
        let pane = &self.groups[idx].pane;
        let sel: Vec<FileEntry> = pane.selected_entries().into_iter().cloned().collect();
        let mut folder = pane.current_path.clone();
        let in_search = pane.search.is_some();
        if in_search {
            let first_parent = sel.first().map(|e| e.parent_path.to_string());
            match first_parent {
                Some(fp) if sel.iter().all(|e| path_equals(&e.parent_path, &fp)) => folder = fp,
                _ => return None,
            }
        }
        let in_zip = pane.in_zip();
        let other_dir = self.other_pane_idx(idx).and_then(|o| self.groups[o].pane.writable_folder().map(|s| s.to_string()));
        let use_explorer = !in_zip && !folder.is_empty() && (self.settings.explorer_context_menu || (extended && !sel.is_empty()));
        let writable = pane.writable_folder().is_some();
        Some((folder, sel, in_search, use_explorer, other_dir, writable))
    }
    fn show_custom_pane_menu(&mut self, idx: usize, screen_pt: POINT) {
        let Ok(hmenu) = (unsafe { CreatePopupMenu() }) else { return };
        let pane = &self.groups[idx].pane;
        let sel = pane.selected_entries();
        let has_sel = !sel.is_empty();
        let in_zip = pane.in_zip();
        let add = |id: usize, text: &str, enabled: bool| unsafe {
            if text == "-" {
                let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
            } else {
                let w = to_wide(text);
                let f = if enabled { MF_STRING } else { MF_STRING | MF_GRAYED };
                let _ = AppendMenuW(hmenu, f, id, PCWSTR(w.as_ptr()));
            }
        };
        let in_search = pane.search.is_some();
        if has_sel {
            add(1, "開く", true);
            if in_search {
                add(14, "ファイルの場所を開く", sel.len() == 1);
            }
            if sel[0].can_navigate() {
                add(2, "新しいタブで開く", true);
                add(3, "新しいウィンドウで開く", true);
            }
            add(0, "-", true);
            add(4, "コピー", true);
            if !in_zip {
                add(5, "切り取り", true);
                add(6, "削除", true);
                add(7, "名前の変更", sel.len() == 1);
            }
        }
        if !in_zip && !in_search {
            add(8, "貼り付け", pane.writable_folder().is_some());
            add(9, "新しいフォルダー", pane.writable_folder().is_some());
            add(0, "-", true);
            add(10, "フォルダーのサイズを計算", true);
        }
        add(11, "パスをコピー", true);
        add(12, "最新の情報に更新", true);
        if !in_zip {
            add(13, "プロパティ", true);
        }

        unsafe { let _ = SetForegroundWindow(self.hwnd); }
        let cmd = unsafe { TrackPopupMenuEx(hmenu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, screen_pt.x, screen_pt.y, self.hwnd, None).0 as u32 };
        unsafe { let _ = DestroyMenu(hmenu); }

        match cmd {
            1 => self.open_selected(idx),
            2 => {
                if let Some(e) = self.groups[idx].pane.selected_entries().first().filter(|e| e.can_navigate()) {
                    let p = e.full_path();
                    let (sc, sa) = (self.groups[idx].pane.sort_col, self.groups[idx].pane.sort_asc);
                    self.groups[idx].add_tab(p, false, sc, sa);
                }
            }
            3 => {
                if let Some(e) = self.groups[idx].pane.selected_entries().first().filter(|e| e.can_navigate()) {
                    let p = e.full_path();
                    self.open_new_window(&p);
                }
            }
            4 => self.copy_or_cut(idx, false),
            5 => self.copy_or_cut(idx, true),
            6 => self.delete_selected(idx, false),
            7 => self.groups[idx].pane.begin_rename(),
            8 => self.paste_into(idx),
            9 => self.create_new_folder(idx),
            10 => self.start_folder_size_calc(idx),
            11 => self.copy_paths(idx),
            12 => self.reload_pane(idx),
            13 => self.show_selected_properties(idx),
            14 => self.open_result_location(idx),
            _ => {}
        }
    }

    fn start_folder_size_calc(&mut self, idx: usize) {
        let tx = self.tx.clone();
        self.groups[idx].pane.calculate_folder_sizes(&tx, move |results, grand| {
            with_app(|a| {
                let p = &mut a.groups[idx].pane;
                for (name, sz) in results {
                    for e in &mut p.all_entries {
                        if e.is_dir && e.name.eq_ignore_ascii_case(&name) {
                            e.set_computed_folder_size(sz);
                        }
                    }
                }
                p.sorted_state = None;
                p.folder_size_status = Some(format!("合計サイズ: {}", format_size(grand)));
                p.update_status();
                unsafe { let _ = InvalidateRect(p.list, None, false); }
            });
        });
    }

    fn save_all_on_close(&mut self) {
        self.flush_appearance();
        let mut wp = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        if unsafe { GetWindowPlacement(self.hwnd, &mut wp) }.is_ok() {
            let r = wp.rcNormalPosition;
            self.settings.window_bounds = Some(vec![r.left, r.top, r.right - r.left, r.bottom - r.top]);
            self.settings.maximized = wp.showCmd == SW_SHOWMAXIMIZED.0 as u32;
        }
        self.settings.tabs1 = Some(self.groups[0].get_pane_states());
        self.settings.tab_index1 = self.groups[0].selected as i32;
        if self.group2_restored {
            self.settings.tabs2 = Some(self.groups[1].get_pane_states());
            self.settings.tab_index2 = self.groups[1].selected as i32;
        }
        self.settings.pane1 = None;
        self.settings.pane2 = None;
        self.settings.save(false, false, false);
    }

    /// 切り取り中のファイルを別スレッドで読み取り、両ペインの表示に反映する。
    /// クリップボードの読み取りはコピー元の応答待ちで数秒止まることがあるため UI スレッドでは行わない。
    fn refresh_cut_paths(&mut self) {
        if self.cut_read_running {
            self.cut_read_again = true;
            return;
        }
        self.cut_read_running = true;
        self.cut_read_again = false;
        let main_hwnd = self.hwnd.0 as isize;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let paths = file_ops::read_cut_paths();
            post_ui_callback(main_hwnd, &tx, move || {
                with_app(|a| {
                    a.cut_read_running = false;
                    a.groups[0].pane.set_cut_paths(paths.clone());
                    a.groups[1].pane.set_cut_paths(paths);
                    if a.cut_read_again {
                        a.refresh_cut_paths();
                    }
                });
            });
        });
    }

    fn run_deferred_init(&mut self) {
        if self.deferred_done {
            return;
        }
        self.deferred_done = true;

        // 左ツリー構築
        if self.settings.show_tree && !self.tree.built {
            self.build_tree();
            self.sync_tree();
        }

        // ウィンドウアイコン（explorer.exe から非同期取得）
        let main_hwnd = self.hwnd.0 as isize;
        let tx = self.tx.clone();
        crate::shell_worker::post(move || {
            let sys = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
            let exp = combine_path(&sys, "explorer.exe");
            let w = to_wide(&exp);
            let mut large = HICON::default();
            let mut small = HICON::default();
            let n = unsafe {
                windows::Win32::UI::Shell::ExtractIconExW(PCWSTR(w.as_ptr()), 0, Some(&mut large), Some(&mut small), 1)
            };
            if n > 0 {
                let h_large = large.0 as isize;
                let h_small = small.0 as isize;
                post_ui_callback(main_hwnd, &tx, move || {
                    with_app(|a| unsafe {
                        if h_large != 0 {
                            SendMessageW(a.hwnd, WM_SETICON, WPARAM(ICON_BIG as usize), LPARAM(h_large));
                            a.window_icon = HICON(h_large as *mut _);
                        }
                        if h_small != 0 {
                            SendMessageW(a.hwnd, WM_SETICON, WPARAM(ICON_SMALL as usize), LPARAM(h_small));
                            a.window_icon_small = HICON(h_small as *mut _);
                        }
                    });
                });
            }
        });

        // 古い ZIP 一時フォルダーの掃除
        std::thread::spawn(zip_support::cleanup_temp);

        // 最初の右クリックメニューを速く出すための準備（自分の exe とそのフォルダーで、ローカルのみ）。
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                shell_menu::warm_up(exe.to_string_lossy().into_owned(), dir.to_string_lossy().into_owned());
            }
        }

        // クリップボード切り取り状態の初回同期
        self.refresh_cut_paths();

        // ドラッグ＆ドロップターゲット登録（一覧・ツリー・タブ）
        register_drop_target(self.groups[0].pane.list, Box::new(ListDropHandler { pane_idx: 0 }));
        register_drop_target(self.groups[1].pane.list, Box::new(ListDropHandler { pane_idx: 1 }));
        register_drop_target(self.tree.hwnd, Box::new(TreeDropHandler));
        register_drop_target(self.groups[0].tabs_hwnd, Box::new(TabDropHandler { group_idx: 0 }));
        register_drop_target(self.groups[1].tabs_hwnd, Box::new(TabDropHandler { group_idx: 1 }));
    }

    fn on_timer(&mut self) {
        let now = tick_ms();
        // 絞り込みデバウンス (150ms)
        for i in 0..2 {
            if let Some(t) = self.groups[i].pane.filter_dirty_since {
                if now.saturating_sub(t) >= 150 {
                    self.groups[i].pane.filter_dirty_since = None;
                    self.groups[i].pane.rebuild_view(None, 0, false);
                }
            }
            if let Some(t) = self.groups[i].pane.incr_search_since {
                if now.saturating_sub(t) >= 350 {
                    self.groups[i].pane.incr_search_since = None;
                    self.incremental_search(i);
                }
            }
            if let Some(t) = self.groups[i].pane.fs_dirty_since {
                if now.saturating_sub(t) >= 500 {
                    self.groups[i].pane.fs_dirty_since = None;
                    self.reload_pane(i);
                }
            }
        }
        // アイコンサイズ遅延反映 (250ms)
        if let Some(t) = self.pending_icon_zoom_since {
            if now.saturating_sub(t) >= 250 {
                self.pending_icon_zoom_since = None;
                self.apply_settled_icon_size();
            }
        }
        // 表示設定自動保存 (250ms)
        if let Some(t) = self.appearance_dirty_since {
            if now.saturating_sub(t) >= 250 {
                self.flush_appearance();
            }
        }
        // ツリーのドラッグ中ホバー展開 (800ms)
        if self.tree.hover_item != 0 && now.saturating_sub(self.tree.hover_since) >= 800 {
            let h = self.tree.hover_item;
            self.tree.hover_item = 0;
            let show_hidden = self.settings.show_hidden;
            let tx = self.tx.clone();
            self.tree.request_children(h, show_hidden, &tx, move |hi, dirs| {
                with_app(|a| a.tree.apply_children(hi, dirs));
            });
            unsafe { SendMessageW(self.tree.hwnd, TVM_EXPAND, WPARAM(TVE_EXPAND.0 as usize), LPARAM(h)); }
        }
        // オーバーレイ 3 秒ごと再確認（前面時・マークありフォルダーのみ）
        if self.settings.show_overlays && now.saturating_sub(self.last_overlay_tick) >= 3000 {
            self.last_overlay_tick = now;
            if unsafe { GetForegroundWindow() } == self.hwnd {
                for i in 0..2 {
                    if self.groups[i].visible && self.groups[i].pane.any_overlay {
                        let tx = self.tx.clone();
                        self.groups[i].pane.refresh_overlays(true, &tx, move |tok, list| {
                            with_app(|a| a.groups[i].pane.apply_overlays(tok, list));
                        });
                    }
                }
            }
        }
    }
}

fn show_pane_context_menu_detached(owner: HWND, idx: usize, screen_pt: POINT, extended: bool) {
    let prep = with_app(|a| a.prepare_pane_context_menu(idx, extended)).flatten();
    let Some((folder, sel, in_search, use_explorer, other_dir, writable)) = prep else {
        with_app(|a| a.show_custom_pane_menu(idx, screen_pt));
        return;
    };

    if use_explorer {
        let items: Vec<String> = sel.iter().map(|e| e.full_path()).collect();
        let mut extras = Vec::new();
        let first_dir = sel.first().filter(|e| e.is_dir).map(|e| e.full_path());
        if let Some(d) = first_dir.clone() {
            let d2 = d.clone();
            extras.push(MenuExtra::item("新しいタブで開く", true, move || {
                with_app(|a| {
                    let (sc, sa) = (a.groups[idx].pane.sort_col, a.groups[idx].pane.sort_asc);
                    let _ = a.groups[idx].add_tab(d, false, sc, sa);
                });
            }));
            extras.push(MenuExtra::item("新しいウィンドウで開く", true, move || {
                with_app(|a| a.open_new_window(&d2));
            }));
        }
        if let Some(od) = other_dir {
            if !sel.is_empty() {
                let paths: Vec<String> = sel.iter().filter(|e| e.location_path.is_none()).map(|e| e.full_path()).collect();
                let p2 = paths.clone();
                let od2 = od.clone();
                extras.push(MenuExtra::item("もう一方のペインへコピー", !paths.is_empty(), move || {
                    with_app(|a| {
                        let op = file_ops::plan_copy(&paths, &od);
                        a.start_file_op(op, |app, ok| if ok { app.reload_visible_panes(); });
                    });
                }));
                extras.push(MenuExtra::item("もう一方のペインへ移動", !p2.is_empty(), move || {
                    with_app(|a| {
                        let op = file_ops::plan_move(&p2, &od2);
                        a.start_file_op(op, |app, ok| if ok { app.reload_visible_panes(); });
                    });
                }));
            }
        }
        if sel.len() == 1 && zip_support::is_archive(&sel[0].full_path()) {
            let zf = sel[0].full_path();
            let base_name = Path::new(&sel[0].name)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| sel[0].name.clone());
            let parent = folder.clone();
            extras.push(MenuExtra::item("フォルダーに展開", true, move || {
                with_app(|a| {
                    let dest = combine_path(&parent, &base_name);
                    let main_hwnd = a.hwnd.0 as isize;
                    let tx = a.tx.clone();
                    set_window_text(a.groups[idx].pane.lbl_status, "アーカイブを展開中...");
                    std::thread::spawn(move || {
                        let res = zip_support::extract_all(&zf, &dest);
                        post_ui_callback(main_hwnd, &tx, move || {
                            if let Err(e) = res {
                                msg_box(HWND(main_hwnd as *mut _), &format!("展開に失敗しました:\n{}", e), "MyFiler", MB_OK | MB_ICONWARNING);
                            }
                            with_app(|app| app.reload_visible_panes());
                        });
                    });
                });
            }));
        }
        if in_search {
            extras.push(MenuExtra::item("ファイルの場所を開く", true, move || {
                with_app(|a| a.open_result_location(idx));
            }));
        }
        extras.push(MenuExtra::separator());
        extras.push(MenuExtra::item("フォルダーのサイズを計算", true, move || {
            with_app(|a| a.start_folder_size_calc(idx));
        }));
        extras.push(MenuExtra::item("新しいフォルダー", writable, move || {
            with_app(|a| a.create_new_folder(idx));
        }));
        extras.push(MenuExtra::item("パスをコピー", true, move || {
            with_app(|a| a.copy_paths(idx));
        }));
        let fav_target = sel.first().filter(|e| e.is_dir).map(|e| e.full_path()).unwrap_or_else(|| folder.clone());
        extras.push(MenuExtra::item("お気に入りに追加", !computer::is_computer_path(Some(&fav_target)), move || {
            with_app(|a| a.add_favorite(&fav_target));
        }));

        let mut intercepted = None::<String>;
        let shown = shell_menu::show(owner, &folder, &items, screen_pt, extended, extras, |verb| {
            let v = verb.to_lowercase();
            if matches!(v.as_str(), "open" | "opennewtab" | "opennewwindow" | "opennewprocess" | "rename") {
                if v == "open" && sel.len() == 1 && (sel[0].can_navigate() || zip_support::is_archive(&sel[0].full_path())) {
                    intercepted = Some(v);
                    return true;
                } else if v != "open" {
                    intercepted = Some(v);
                    return true;
                }
            }
            false
        });
        if let Some(v) = intercepted {
            with_app(|a| match v.as_str() {
                "open" => a.open_selected(idx),
                "opennewtab" => {
                    if let Some(e) = sel.first().filter(|e| e.can_navigate()) {
                        let (sc, sa) = (a.groups[idx].pane.sort_col, a.groups[idx].pane.sort_asc);
                        a.groups[idx].add_tab(e.full_path(), false, sc, sa);
                    }
                }
                "opennewwindow" | "opennewprocess" => {
                    if let Some(e) = sel.first().filter(|e| e.can_navigate()) {
                        a.open_new_window(&e.full_path());
                    }
                }
                "rename" => a.groups[idx].pane.begin_rename(),
                _ => {}
            });
        }
        if shown {
            return;
        }
    }

    with_app(|a| a.show_custom_pane_menu(idx, screen_pt));
}

// ---------- DropHandler 実装 ----------

struct ListDropHandler {
    pane_idx: usize,
}

impl DropHandler for ListDropHandler {
    fn on_drag_over(&self, pt: POINT, key_state: u32, allowed: u32, files: &[String]) -> u32 {
        with_app(|a| {
            let pane = &a.groups[self.pane_idx].pane;
            let target = if let Some(vi) = pane.hit_test_screen(pt) {
                let e = &pane.all_entries[pane.view[vi]];
                if e.is_dir && e.location_path.is_none() && !pane.in_zip() {
                    Some(e.full_path())
                } else {
                    pane.writable_folder().map(|s| s.to_string())
                }
            } else {
                pane.writable_folder().map(|s| s.to_string())
            };
            target.map(|t| drop_rules::decide(key_state, allowed, files, &t)).unwrap_or(0)
        })
        .unwrap_or(0)
    }

    fn on_drag_leave(&self) {}

    fn on_drop(&self, pt: POINT, effect: u32, files: Vec<String>) {
        with_app(|a| {
            let pane = &a.groups[self.pane_idx].pane;
            let target = if let Some(vi) = pane.hit_test_screen(pt) {
                let e = &pane.all_entries[pane.view[vi]];
                if e.is_dir && e.location_path.is_none() && !pane.in_zip() {
                    Some(e.full_path())
                } else {
                    pane.writable_folder().map(|s| s.to_string())
                }
            } else {
                pane.writable_folder().map(|s| s.to_string())
            };
            if let Some(dest) = target {
                let main_hwnd = a.hwnd.0 as isize;
                let tx = a.tx.clone();
                post_ui_callback(main_hwnd, &tx, move || {
                    with_app(|app| {
                        let op = if effect == DROPEFFECT_MOVE { file_ops::plan_move(&files, &dest) } else { file_ops::plan_copy(&files, &dest) };                        app.start_file_op(op, |a2, ok| if ok { a2.reload_visible_panes(); });
                    });
                });
            }
        });
    }
}

struct TreeDropHandler;

impl DropHandler for TreeDropHandler {
    fn on_drag_over(&self, pt: POINT, key_state: u32, allowed: u32, files: &[String]) -> u32 {
        with_app(|a| {
            let h = a.tree.hit_test_screen(pt);
            a.tree.set_drop_highlight(h);
            if h != a.tree.hover_item {
                a.tree.hover_item = h;
                a.tree.hover_since = tick_ms();
            }
            if let Some(p) = a.tree.node_path(h) {
                if !computer::is_computer_path(Some(&p)) {
                    return drop_rules::decide(key_state, allowed, files, &p);
                }
            }
            0
        })
        .unwrap_or(0)
    }

    fn on_drag_leave(&self) {
        with_app(|a| {
            a.tree.set_drop_highlight(0);
            a.tree.hover_item = 0;
        });
    }

    fn on_drop(&self, pt: POINT, effect: u32, files: Vec<String>) {
        with_app(|a| {
            let h = a.tree.hit_test_screen(pt);
            a.tree.set_drop_highlight(0);
            a.tree.hover_item = 0;
            if let Some(dest) = a.tree.node_path(h) {
                if !computer::is_computer_path(Some(&dest)) {
                    let main_hwnd = a.hwnd.0 as isize;
                    let tx = a.tx.clone();
                    post_ui_callback(main_hwnd, &tx, move || {
                        with_app(|app| {
                            let op = if effect == DROPEFFECT_MOVE { file_ops::plan_move(&files, &dest) } else { file_ops::plan_copy(&files, &dest) };                            app.start_file_op(op, |a2, ok| if ok { a2.reload_visible_panes(); });
                        });
                    });
                }
            }
        });
    }
}

struct TabDropHandler {
    group_idx: usize,
}

impl DropHandler for TabDropHandler {
    fn on_drag_over(&self, pt: POINT, key_state: u32, allowed: u32, files: &[String]) -> u32 {
        with_app(|a| {
            let idx = a.groups[self.group_idx].hit_test_screen(pt)?;
            let p = a.groups[self.group_idx].tabs[idx].path.clone();
            if p.is_empty() || computer::is_computer_path(Some(&p)) || zip_support::try_split(&p).is_some() {
                return Some(0);
            }
            Some(drop_rules::decide(key_state, allowed, files, &p))
        })
        .flatten()
        .unwrap_or(0)
    }

    fn on_drag_leave(&self) {}

    fn on_drop(&self, pt: POINT, effect: u32, files: Vec<String>) {
        with_app(|a| {
            let Some(idx) = a.groups[self.group_idx].hit_test_screen(pt) else { return };
            let dest = a.groups[self.group_idx].tabs[idx].path.clone();
            if dest.is_empty() || computer::is_computer_path(Some(&dest)) || zip_support::try_split(&dest).is_some() {
                return;
            }
            let main_hwnd = a.hwnd.0 as isize;
            let tx = a.tx.clone();
            post_ui_callback(main_hwnd, &tx, move || {
                with_app(|app| {
                    let op = if effect == DROPEFFECT_MOVE { file_ops::plan_move(&files, &dest) } else { file_ops::plan_copy(&files, &dest) };                    app.start_file_op(op, |a2, ok| if ok { a2.reload_visible_panes(); });
                });
            });
        });
    }
}

// ---------- キーボード・ホイール・マウス前処理 ----------

fn current_modifiers() -> i32 {
    let mut m = 0i32;
    unsafe {
        if (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 { m |= MOD_CONTROL; }
        if (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 { m |= MOD_SHIFT; }
        if (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 { m |= MOD_ALT; }
    }
    m
}

fn handle_pre_translate_message(msg: &MSG) -> bool {
    match msg.message {
        WM_LBUTTONDOWN => {
            return with_app(|a| {
                let pt = POINT { x: msg.pt.x, y: msg.pt.y };
                for g in 0..2 {
                    if msg.hwnd == a.groups[g].tabs_hwnd {
                        a.groups[g].dragging_tab = a.groups[g].hit_test_screen(pt);
                        return false;
                    }
                }
                false
            })
            .unwrap_or(false);
        }
        WM_MOUSEMOVE => {
            return with_app(|a| {
                let pt = POINT { x: msg.pt.x, y: msg.pt.y };
                for g in 0..2 {
                    if msg.hwnd == a.groups[g].tabs_hwnd
                        && let Some(from) = a.groups[g].dragging_tab
                    {
                        if (msg.wParam.0 & 1) == 0 {
                            a.groups[g].dragging_tab = None;
                        } else if let Some(to) = a.groups[g].hit_test_screen(pt)
                            && to != from
                        {
                            a.groups[g].move_tab(from, to);
                            a.groups[g].dragging_tab = Some(to);
                        }
                        return false;
                    }
                }
                false
            })
            .unwrap_or(false);
        }
        WM_LBUTTONUP => {
            return with_app(|a| {
                for g in 0..2 {
                    a.groups[g].dragging_tab = None;
                }
                false
            })
            .unwrap_or(false);
        }
        WM_MBUTTONUP => {
            return with_app(|a| {
                let pt = POINT { x: msg.pt.x, y: msg.pt.y };
                // タブ見出し中クリック → 閉じる
                for g in 0..2 {
                    if msg.hwnd == a.groups[g].tabs_hwnd {
                        if let Some(ti) = a.groups[g].hit_test_screen(pt) {
                            if a.groups[g].close_tab(ti) {
                                let cur = a.groups[g].selected;
                                a.switch_tab(g, cur);
                            }
                            return true;
                        }
                    }
                    // フォルダー中クリック → 新しいタブ
                    if msg.hwnd == a.groups[g].pane.list {
                        if let Some(vi) = a.groups[g].pane.hit_test_screen(pt) {
                            let e = &a.groups[g].pane.all_entries[a.groups[g].pane.view[vi]];
                            if e.can_navigate() {
                                let p = e.full_path();
                                let (sc, sa) = (a.groups[g].pane.sort_col, a.groups[g].pane.sort_asc);
                                a.groups[g].add_tab(p, false, sc, sa);
                                return true;
                            }
                        }
                    }
                }
                // ツリー中クリック → 新しいタブ
                if msg.hwnd == a.tree.hwnd {
                    let h = a.tree.hit_test_screen(pt);
                    if let Some(p) = a.tree.node_path(h) {
                        let g = a.active_group;
                        let (sc, sa) = (a.groups[g].pane.sort_col, a.groups[g].pane.sort_asc);
                        a.groups[g].add_tab(p, false, sc, sa);
                        return true;
                    }
                }
                false
            })
            .unwrap_or(false);
        }
        WM_RBUTTONUP => {
            let pt = POINT { x: msg.pt.x, y: msg.pt.y };
            let hit = with_app(|a| {
                for g in 0..2 {
                    if msg.hwnd == a.groups[g].tabs_hwnd {
                        if let Some(ti) = a.groups[g].hit_test_screen(pt) {
                            let (can_close, can_reopen) = a.groups[g].tab_menu_flags();
                            return Some((a.hwnd, g, ti, can_close, can_reopen));
                        }
                    }
                }
                None
            })
            .flatten();
            if let Some((owner, g, ti, can_close, can_reopen)) = hit {
                if let Some(act) = PaneGroup::show_tab_context_menu_flags(owner, ti, pt, can_close, can_reopen) {
                    with_app(|a| match act {
                        TabMenuAction::Close(i) => {
                            if a.groups[g].close_tab(i) {
                                let cur = a.groups[g].selected;
                                a.switch_tab(g, cur);
                            }
                        }
                        TabMenuAction::CloseOthers(keep) => {
                            if keep < a.groups[g].tabs.len() {
                                let keep_path = a.groups[g].tabs[keep].clone();
                                a.groups[g].tabs = vec![keep_path];
                                a.groups[g].selected = 0;
                                a.groups[g].sync_tab_headers();
                                a.switch_tab(g, 0);
                            }
                        }
                        TabMenuAction::Duplicate(i) => {
                            if i < a.groups[g].tabs.len() {
                                let t = a.groups[g].tabs[i].clone();
                                let ni = a.groups[g].add_tab(t.path, true, t.sort_col, t.sort_asc);
                                a.switch_tab(g, ni);
                            }
                        }
                        TabMenuAction::ReopenClosed => {
                            if let Some(p) = a.groups[g].closed_paths.pop() {
                                let (sc, sa) = (a.groups[g].pane.sort_col, a.groups[g].pane.sort_asc);
                                let ni = a.groups[g].add_tab(p, true, sc, sa);
                                a.switch_tab(g, ni);
                            }
                        }
                    });
                }
                return true;
            }
            return false;
        }
        WM_MOUSEWHEEL => {
            let delta = ((msg.wParam.0 >> 16) as u16) as i16;
            let mods = current_modifiers();
            if mods != 0 {
                let key = (if delta > 0 { WHEEL_UP } else { WHEEL_DOWN }) | mods;
                return with_app(|a| {
                    let focused = unsafe { GetFocus() };
                    let list_focused = focused == a.groups[0].pane.list || focused == a.groups[1].pane.list;
                    for def in ALL_SHORTCUTS {
                        if def.list_only && !list_focused { continue; }
                        if shortcuts::keys_for(&a.settings, def).contains(&key) {
                            return a.execute_shortcut_id(def.id);
                        }
                    }
                    false
                })
                .unwrap_or(false);
            }
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = msg.wParam.0 as i32;
            let mods = current_modifiers();
            let key = vk | mods;
            return with_app(|a| {
                let focused = unsafe { GetFocus() };
                // インライン名前編集中はショートカットを横取りしない
                if a.groups[0].pane.renaming_index.is_some() || a.groups[1].pane.renaming_index.is_some() {
                    return false;
                }
                // アドレスバー / 絞り込みバーでの専用キー
                for g in 0..2 {
                    if focused == a.groups[g].pane.txt_address {
                        if vk == VK_RETURN {
                            let txt = get_window_text(a.groups[g].pane.txt_address);
                            a.set_active_group(g);
                            a.navigate_pane(g, &txt, true, None, false);
                            a.groups[g].pane.focus_list();
                            return true;
                        }
                        if vk == 0x1B {
                            a.groups[g].pane.end_address_edit();
                            a.groups[g].pane.focus_list();
                            return true;
                        }
                        return false;
                    }
                    if focused == a.groups[g].pane.txt_filter {
                        if vk == VK_RETURN && !get_window_text(a.groups[g].pane.txt_filter).trim().is_empty() {
                            a.groups[g].pane.filter_dirty_since = None;
                            a.groups[g].pane.incr_search_since = None;
                            a.run_search(g);
                            return true;
                        }
                        if vk == VK_RETURN || vk == VK_DOWN {
                            a.groups[g].pane.filter_dirty_since = None;
                            a.groups[g].pane.rebuild_view(None, 0, false);
                            a.groups[g].pane.focus_list();
                            return true;
                        }
                        if vk == 0x1B {
                            set_window_text(a.groups[g].pane.txt_filter, "");
                            a.groups[g].pane.filter_dirty_since = None;
                            a.groups[g].pane.incr_search_since = None;
                            a.groups[g].pane.rebuild_view(None, 0, false);
                            a.groups[g].pane.focus_list();
                            return true;
                        }
                        return false;
                    }
                }
                let list_focused = focused == a.groups[0].pane.list || focused == a.groups[1].pane.list;
                if list_focused {
                    let g = if focused == a.groups[0].pane.list { 0 } else { 1 };
                    a.set_active_group(g);
                    if vk == VK_RETURN && mods == 0 {
                        a.open_selected(g);
                        return true;
                    }
                    // Esc で選択を解除する（Neovim などを表示中のフォルダー全体で開きたいとき用）。
                    if vk == 0x1B && mods == 0 {
                        a.groups[g].pane.set_item_state(-1, 0, LVIS_SELECTED.0);
                        return true;
                    }
                }
                // メニューズーム (Ctrl+±) → コンテンツズームとしても利便性高く扱う
                let mz = shortcuts::menu_zoom_direction(key);
                if mz != 0 {
                    a.apply_zoom(a.settings.content_zoom_percent + mz * a.settings.zoom_step);
                    return true;
                }
                for def in ALL_SHORTCUTS {
                    if def.list_only && !list_focused { continue; }
                    if shortcuts::keys_for(&a.settings, def).contains(&key) {
                        return a.execute_shortcut_id(def.id);
                    }
                }
                false
            })
            .unwrap_or(false);
        }
        _ => {}
    }
    false
}

// ---------- メインウィンドウプロシージャ ----------

fn pt_in_rect(rc: RECT, x: i32, y: i32) -> bool {
    x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom
}

unsafe extern "system" fn main_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if let Some(res) = shell_menu::handle_message(msg, wparam, lparam) {
        return res;
    }

    match msg {
        WM_APP_DEFERRED_INIT => {
            with_app(|a| a.run_deferred_init());
            return LRESULT(0);
        }
        WM_APP_WORK_DONE => {
            let jobs: Vec<Box<dyn FnOnce() + Send>> = with_app(|a| {
                let mut v = Vec::new();
                while let Ok(job) = a.rx.try_recv() {
                    v.push(job);
                }
                v
            })
            .unwrap_or_default();
            for job in jobs {
                job();
            }
            return LRESULT(0);
        }
        WM_APP_ICONS_UPDATED => {
            let changed = icon_cache::drain_ready_icons();
            with_app(|a| {
                if changed {
                    a.tree.refresh_icons();
                }
                unsafe {
                    let _ = InvalidateRect(a.groups[0].pane.list, None, false);
                    let _ = InvalidateRect(a.groups[1].pane.list, None, false);
                }
            });
            return LRESULT(0);
        }
        WM_TIMER => {
            if wparam.0 == TIMER_MAIN {
                with_app(|a| a.on_timer());
            }
            return LRESULT(0);
        }
        WM_CLIPBOARDUPDATE => {
            with_app(|a| a.refresh_cut_paths());
            return LRESULT(0);
        }
        WM_ACTIVATE => {
            let active = (wparam.0 & 0xFFFF) != 0;
            with_app(|a| {
                if !active {
                    a.flush_appearance();
                } else if a.settings.show_overlays {
                    for i in 0..2 {
                        if a.groups[i].visible {
                            let tx = a.tx.clone();
                            a.groups[i].pane.refresh_overlays(true, &tx, move |tok, list| {
                                with_app(|app| app.groups[i].pane.apply_overlays(tok, list));
                            });
                        }
                    }
                }
            });
            return LRESULT(0);
        }
        WM_SIZE => {
            with_app(|a| a.layout_all());
            return LRESULT(0);
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            let suggested = unsafe { *(lparam.0 as *const RECT) };
            with_app(|a| {
                a.dpi = new_dpi.max(96);
                delete_font(&mut a.content_font);
                a.content_font = create_ui_font(a.dpi, a.settings.content_zoom_percent);
                crate::ui_helpers::set_font(a.tree.hwnd, a.content_font, true);
                a.groups[0].set_font(a.content_font);
                a.groups[1].set_font(a.content_font);
                unsafe {
                    let _ = SetWindowPos(
                        hwnd, None,
                        suggested.left, suggested.top,
                        suggested.right - suggested.left, suggested.bottom - suggested.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                a.groups[0].pane.apply_column_widths(None);
                a.groups[1].pane.apply_column_widths(None);
                a.apply_settled_icon_size();
                a.layout_all();
            });
            return LRESULT(0);
        }
        WM_DRAWITEM => {
            let dis = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
            if dis.CtlType == ODT_TAB {
                let active_color = with_app(|a| {
                    (dis.hwndItem == a.groups[a.active_group].tabs_hwnd)
                        .then_some(a.settings.active_tab_color)
                }).flatten();
                PaneGroup::draw_tab(dis, active_color);
                return LRESULT(1);
            }
            with_app(|a| {
                let is_active = (dis.hwndItem == a.groups[0].pane.active_bar && a.groups[0].pane.active)
                    || (dis.hwndItem == a.groups[1].pane.active_bar && a.groups[1].pane.active);
                let col = unsafe { GetSysColor(if is_active { COLOR_HIGHLIGHT } else { COLOR_BTNFACE }) };
                let br = unsafe { CreateSolidBrush(COLORREF(col)) };
                unsafe {
                    FillRect(dis.hDC, &dis.rcItem, br);
                    let _ = DeleteObject(br);
                }
            });
            return LRESULT(1);
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                let mut pt = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                    let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt);
                }
                let cur = with_app(|a| {
                    if pt_in_rect(a.tree_split_rc, pt.x, pt.y) {
                        Some(IDC_SIZEWE)
                    } else if pt_in_rect(a.pane_split_rc, pt.x, pt.y) {
                        Some(if a.settings.horizontal { IDC_SIZENS } else { IDC_SIZEWE })
                    } else {
                        None
                    }
                })
                .flatten();
                if let Some(id) = cur {
                    unsafe {
                        if let Ok(hcur) = LoadCursorW(None, id) {
                            SetCursor(hcur);
                        }
                    }
                    return LRESULT(1);
                }
            }
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            with_app(|a| {
                if pt_in_rect(a.tree_split_rc, x, y) {
                    a.drag_split = DragSplit::Tree;
                    unsafe { SetCapture(hwnd); }
                } else if pt_in_rect(a.pane_split_rc, x, y) {
                    a.drag_split = DragSplit::Pane;
                    unsafe { SetCapture(hwnd); }
                }
            });
            return LRESULT(0);
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            with_app(|a| {
                match a.drag_split {
                    DragSplit::Tree => {
                        let logical = crate::ui_helpers::unscale_dpi(x.max(50), a.dpi);
                        a.settings.tree_width = logical.clamp(60, 800);
                        a.layout_all();
                    }
                    DragSplit::Pane => {
                        let rc = client_rect(hwnd);
                        let left = if a.settings.show_tree { a.tree_split_rc.right } else { rc.left };
                        if !a.settings.horizontal {
                            let total = (rc.right - left).max(100) as f64;
                            a.settings.pane_ratio = (((x - left) as f64) / total).clamp(0.1, 0.9);
                        } else {
                            let total = (rc.bottom - rc.top).max(100) as f64;
                            a.settings.pane_ratio = (((y - rc.top) as f64) / total).clamp(0.1, 0.9);
                        }
                        a.layout_all();
                    }
                    DragSplit::None => {}
                }
            });
            return LRESULT(0);
        }
        WM_LBUTTONUP | WM_CAPTURECHANGED => {
            with_app(|a| {
                if a.drag_split != DragSplit::None {
                    a.drag_split = DragSplit::None;
                    if msg == WM_LBUTTONUP {
                        unsafe { let _ = ReleaseCapture(); }
                    }
                }
            });
            return LRESULT(0);
        }
        WM_INITMENUPOPUP => {
            let hmenu = HMENU(wparam.0 as *mut _);
            with_app(|a| {
                if hmenu == a.hmenu_file {
                    a.update_undo_menu_item();
                } else if hmenu == a.hmenu_fav {
                    a.rebuild_favorites_menu();
                } else if hmenu == a.hmenu_view || hmenu == a.hmenu_font || hmenu == a.hmenu_step {
                    a.sync_menu_checks();
                }
            });
            return LRESULT(0);
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as u32;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            if id == CMD_ACTIVE_TAB_COLOR {
                if let Some(current) = with_app(|a| a.settings.active_tab_color)
                    && let Some(color) = dialogs::choose_tab_color(hwnd, current)
                {
                    with_app(|a| {
                        a.settings.set_active_tab_color(color);
                        let tabs = a.groups[a.active_group].tabs_hwnd;
                        unsafe { let _ = InvalidateRect(tabs, None, false); }
                    });
                }
                return LRESULT(0);
            }
            if id == CMD_SHORTCUTS {
                if let Some(cur) = with_app(|a| a.settings.clone())
                    && let Some(res) = dialogs::show_shortcut_dialog(hwnd, &cur)
                {
                    with_app(|a| {
                        a.settings.shortcut_keys = res.bindings;
                        a.settings.shortcut_version = 2;
                        a.settings.everything_path = res.everything_path;
                        a.settings.neovim_path = res.neovim_path;
                        a.settings.save(true, false, false);
                        a.groups[0].pane.update_shortcut_hints(&a.settings);
                        a.groups[1].pane.update_shortcut_hints(&a.settings);
                        a.rebuild_menu_bar();
                    });
                }
                return LRESULT(0);
            }
            if id == CMD_HELP {
                if let Some(cur) = with_app(|a| a.settings.clone()) {
                    dialogs::show_help_dialog(hwnd, &cur);
                }
                return LRESULT(0);
            }
            with_app(|a| {
                // ペイン内ボタン・テキスト変更
                for g in 0..2 {
                    let base = a.groups[g].pane.base_id as u32;
                    if id == base + OFF_BACK as u32 { a.set_active_group(g); a.go_back(g); return; }
                    if id == base + OFF_FWD as u32 { a.set_active_group(g); a.go_forward(g); return; }
                    if id == base + OFF_UP as u32 { a.set_active_group(g); a.go_up(g); return; }
                    if id == base + OFF_REFRESH as u32 { a.set_active_group(g); a.reload_pane(g); return; }
                    if id == base + OFF_SEARCH_OPTS as u32 { a.set_active_group(g); a.show_search_options_menu(g); return; }
                    if id == base + OFF_FILTER as u32 && code == EN_CHANGE {
                        if !a.groups[g].pane.suppress_filter {
                            a.groups[g].pane.filter_dirty_since = Some(tick_ms());
                            // 検索結果タブの中の絞り込みと grep は Enter のときだけ検索する
                            if a.groups[g].pane.search.is_none() && !a.settings.search_grep {
                                a.groups[g].pane.incr_search_since = Some(tick_ms());
                            }
                        }
                        return;
                    }
                    if id == base + OFF_ADDRESS as u32 && code == EN_KILLFOCUS {
                        a.groups[g].pane.end_address_edit();
                        return;
                    }
                    if (id == base + OFF_ADDRESS as u32 || id == base + OFF_FILTER as u32) && code == EN_SETFOCUS {
                        a.set_active_group(g);
                        return;
                    }
                }
                // メニューコマンド
                match id {
                    CMD_UNDO => { a.execute_shortcut_id("Undo"); }
                    CMD_NEW_WINDOW => { a.execute_shortcut_id("NewWindow"); }
                    CMD_NEW_TAB => { a.execute_shortcut_id("NewTab"); }
                    CMD_CLOSE_TAB => { a.execute_shortcut_id("CloseTab"); }
                    CMD_REOPEN_TAB => { a.execute_shortcut_id("ReopenTab"); }
                    CMD_EVERYTHING => { a.execute_shortcut_id("Everything"); }
                    CMD_NEOVIM => { a.execute_shortcut_id("OpenNeovim"); }
                    CMD_TERMINAL => { a.execute_shortcut_id("OpenTerminal"); }
                    CMD_WSL => { a.execute_shortcut_id("OpenWsl"); }
                    CMD_SETTINGS_DIR => {
                        let d = settings_dir();
                        let _ = std::fs::create_dir_all(&d);
                        let g = a.active_group;
                        a.navigate_pane(g, &d, true, None, false);
                    }
                    CMD_EXIT => unsafe { let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)); },
                    CMD_DUAL_PANE => a.toggle_dual_pane(),
                    CMD_HORIZONTAL => a.toggle_horizontal(),
                    CMD_TREE => a.toggle_tree(),
                    CMD_HIDDEN => a.toggle_hidden(),
                    CMD_OVERLAYS => {
                        a.settings.show_overlays = !a.settings.show_overlays;
                        a.sync_menu_checks();
                        if a.settings.show_overlays {
                            a.reload_visible_panes();
                        } else {
                            a.groups[0].pane.overlays.clear();
                            a.groups[1].pane.overlays.clear();
                            unsafe {
                                let _ = InvalidateRect(a.groups[0].pane.list, None, false);
                                let _ = InvalidateRect(a.groups[1].pane.list, None, false);
                            }
                        }
                    }
                    CMD_EXPLORER_MENU => {
                        a.settings.explorer_context_menu = !a.settings.explorer_context_menu;
                        a.sync_menu_checks();
                    }
                    CMD_ZOOM_IN => { a.execute_shortcut_id("ZoomIn"); }
                    CMD_ZOOM_OUT => { a.execute_shortcut_id("ZoomOut"); }
                    CMD_ZOOM_RESET => { a.execute_shortcut_id("ZoomReset"); }
                    x if (CMD_ZOOM_PRESET_BASE..CMD_ZOOM_PRESET_BASE + 6).contains(&x) => {
                        a.apply_zoom(ZOOM_PRESETS[(x - CMD_ZOOM_PRESET_BASE) as usize]);
                    }
                    x if (CMD_ZOOM_STEP_BASE..CMD_ZOOM_STEP_BASE + 4).contains(&x) => {
                        a.settings.zoom_step = ZOOM_STEPS[(x - CMD_ZOOM_STEP_BASE) as usize];
                        a.settings.save(false, false, false);
                        a.sync_menu_checks();
                    }
                    CMD_ADD_FAVORITE => { a.execute_shortcut_id("Favorite"); }
                    x if x >= CMD_FAV_BASE && (x - CMD_FAV_BASE) < 500 => {
                        let i = (x - CMD_FAV_BASE) as usize;
                        if let Some(p) = a.settings.favorites.get(i).cloned() {
                            let g = a.active_group;
                            a.navigate_pane(g, &p, true, None, false);
                        }
                    }


                    _ => {}
                }
            });
            return LRESULT(0);
        }
        WM_CONTEXTMENU => {
            let src = HWND(wparam.0 as *mut _);
            let lp = lparam.0 as i32;
            let keyboard = lp == -1;
            let mut pt = if keyboard {
                let mut rc = RECT::default();
                unsafe { let _ = GetWindowRect(src, &mut rc); }
                POINT { x: rc.left + 20, y: rc.top + 40 }
            } else {
                POINT { x: (lp & 0xFFFF) as i16 as i32, y: ((lp >> 16) & 0xFFFF) as i16 as i32 }
            };
            let shift = (current_modifiers() & MOD_SHIFT) != 0;

            enum CtxTarget {
                None,
                Pane(usize, POINT),
                Tree(isize),
            }
            let target = with_app(|a| {
                for g in 0..2 {
                    if src == a.groups[g].pane.list {
                        a.set_active_group(g);
                        if !keyboard {
                            if let Some(vi) = a.groups[g].pane.hit_test_screen(pt) {
                                let sel = a.groups[g].pane.selected_indices();
                                if !sel.contains(&vi) {
                                    a.groups[g].pane.set_item_state(-1, 0, LVIS_SELECTED.0 | LVIS_FOCUSED.0);
                                    a.groups[g].pane.set_item_state(vi as i32, LVIS_SELECTED.0 | LVIS_FOCUSED.0, LVIS_SELECTED.0 | LVIS_FOCUSED.0);
                                }
                            } else {
                                a.groups[g].pane.set_item_state(-1, 0, LVIS_SELECTED.0);
                            }
                        } else if let Some(fi) = a.groups[g].pane.focused_index() {
                            let mut irc = RECT { left: LVIR_BOUNDS as i32, ..Default::default() };
                            unsafe {
                                SendMessageW(src, LVM_GETITEMRECT, WPARAM(fi), LPARAM(&mut irc as *mut _ as isize));
                                let mut p2 = POINT { x: irc.left + 16, y: irc.bottom };
                                let _ = windows::Win32::Graphics::Gdi::ClientToScreen(src, &mut p2);
                                pt = p2;
                            }
                        }
                        return CtxTarget::Pane(g, pt);
                    }
                }
                if src == a.tree.hwnd {
                    let h = a.tree.hit_test_screen(pt);
                    if h != 0 {
                        a.tree.select_node(h);
                        return CtxTarget::Tree(h);
                    }
                }
                CtxTarget::None
            })
            .unwrap_or(CtxTarget::None);

            match target {
                CtxTarget::None => {}
                CtxTarget::Pane(g, pt) => show_pane_context_menu_detached(hwnd, g, pt, shift && !keyboard),
                CtxTarget::Tree(h) => {
                    let act = with_app(|a| a.tree.show_context_menu(hwnd, h, pt, a.settings.dual_pane)).flatten();
                    if let Some(act) = act {
                        with_app(|a| {
                            let g = a.active_group;
                            match act {
                                TreeAction::OpenHere(p, focus) => {
                                    a.navigate_pane(g, &p, true, None, false);
                                    if focus { a.groups[g].pane.focus_list(); }
                                }
                                TreeAction::OpenInNewTab(p, select) => {
                                    let (sc, sa) = (a.groups[g].pane.sort_col, a.groups[g].pane.sort_asc);
                                    let ni = a.groups[g].add_tab(p, select, sc, sa);
                                    if select { a.switch_tab(g, ni); }
                                }
                                TreeAction::OpenInNewWindow(p) => a.open_new_window(&p),
                                TreeAction::OpenInOtherPane(p) => {
                                    if let Some(o) = a.other_pane_idx(g) {
                                        a.navigate_pane(o, &p, true, None, false);
                                    }
                                }
                                TreeAction::AddFavorite(p) => a.add_favorite(&p),
                                TreeAction::RemoveFavorite(p) => a.remove_favorite(&p),
                                TreeAction::RefreshTree => a.build_tree(),
                            }
                        });
                    }
                }
            }
            return LRESULT(0);
        }
        WM_NOTIFY => {
            let hdr = unsafe { &*(lparam.0 as *const NMHDR) };
            let mut result_override: Option<LRESULT> = None;
            let mut pending_drag: Option<Vec<String>> = None;
            with_app(|a| {
                // タブ切り替え
                for g in 0..2 {
                    if hdr.hwndFrom == a.groups[g].tabs_hwnd && hdr.code == TCN_SELCHANGE {
                        let sel = unsafe { SendMessageW(a.groups[g].tabs_hwnd, TCM_GETCURSEL, WPARAM(0), LPARAM(0)).0 };
                        if sel >= 0 {
                            a.set_active_group(g);
                            a.switch_tab(g, sel as usize);
                        }
                        return;
                    }
                }
                // フォルダーツリー通知
                if hdr.hwndFrom == a.tree.hwnd {
                    match hdr.code {
                        TVN_ITEMEXPANDINGW => {
                            let nmtv = unsafe { &*(lparam.0 as *const NMTREEVIEWW) };
                            if nmtv.action == TVE_EXPAND {
                                let h = nmtv.itemNew.hItem.0;
                                let show_hidden = a.settings.show_hidden;
                                let tx = a.tx.clone();
                                a.tree.request_children(h, show_hidden, &tx, move |hi, dirs| {
                                    with_app(|app| app.tree.apply_children(hi, dirs));
                                });
                            }
                        }
                        NM_CLICK => {
                            let mut pt = POINT::default();
                            unsafe { let _ = GetCursorPos(&mut pt); }
                            let h = a.tree.hit_test_screen(pt);
                            if let Some(p) = a.tree.node_path(h) {
                                let g = a.active_group;
                                a.navigate_pane(g, &p, true, None, false);
                            }
                        }
                        TVN_GETINFOTIPW => {
                            let tip = unsafe { &mut *(lparam.0 as *mut NMTVGETINFOTIPW) };
                            if let Some(text) = a.tree.get_tooltip(tip.hItem.0) {
                                let w = to_wide(text);
                                let max = (tip.cchTextMax as usize).saturating_sub(1);
                                let n = (w.len().saturating_sub(1)).min(max);
                                if !tip.pszText.0.is_null() && max > 0 {
                                    unsafe {
                                        std::ptr::copy_nonoverlapping(w.as_ptr(), tip.pszText.0, n);
                                        *tip.pszText.0.add(n) = 0;
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                    return;
                }
                // ファイル一覧（ListView）通知
                for g in 0..2 {
                    if hdr.hwndFrom == a.groups[g].pane.list {
                        match hdr.code {
                            LVN_GETDISPINFOW => {
                                let disp = unsafe { &mut *(lparam.0 as *mut NMLVDISPINFOW) };
                                a.groups[g].pane.on_get_disp_info(disp);
                            }
                            LVN_ODFINDITEMW => {
                                let find = unsafe { &*(lparam.0 as *const NMLVFINDITEMW) };
                                result_override = Some(LRESULT(a.groups[g].pane.on_find_item(find)));
                            }
                            LVN_ITEMACTIVATE => {
                                a.set_active_group(g);
                                a.open_selected(g);
                            }
                            LVN_ITEMCHANGED | LVN_ODSTATECHANGED => {
                                a.groups[g].pane.update_status();
                            }
                            NM_SETFOCUS => {
                                a.set_active_group(g);
                            }
                            LVN_COLUMNCLICK => {
                                let nm = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
                                let col = nm.iSubItem as usize;
                                let p = &mut a.groups[g].pane;
                                if p.sort_col == col {
                                    p.sort_asc = !p.sort_asc;
                                } else {
                                    p.sort_col = col;
                                    p.sort_asc = true;
                                }
                                let sel: Vec<String> = p.selected_keys();
                                p.update_sort_header();
                                p.rebuild_view(Some(&sel), 0, false);
                            }
                            LVN_ENDLABELEDITW => {
                                let disp = unsafe { &*(lparam.0 as *const NMLVDISPINFOW) };
                                let renaming = a.groups[g].pane.renaming_index.take();
                                let reload_after = std::mem::take(&mut a.groups[g].pane.reload_pending);
                                if let Some(vi) = renaming {
                                    if !disp.item.pszText.0.is_null() {
                                        let new_name = unsafe { crate::winutil::from_pwstr(disp.item.pszText) };
                                        let new_name = new_name.trim();
                                        if let Some(&ei) = a.groups[g].pane.view.get(vi) {
                                            let old_entry = a.groups[g].pane.all_entries[ei].clone();
                                            if !new_name.is_empty() && new_name != old_entry.name {
                                                let invalid = ['\\', '/', ':', '*', '?', '"', '<', '>', '|'];
                                                if new_name.chars().any(|c| invalid.contains(&c)) {
                                                    msg_box(hwnd, "ファイル名に使えない文字が含まれています。", "名前の変更", MB_OK | MB_ICONWARNING);
                                                } else if file_ops::rename_item(hwnd, &old_entry.full_path(), new_name) {
                                                    if a.groups[g].pane.search.is_some() {
                                                        // 検索結果はその項目だけ名前を変える
                                                        let p = &mut a.groups[g].pane;
                                                        p.all_entries[ei].name = new_name.to_string();
                                                        let key = vec![p.all_entries[ei].full_path()];
                                                        let top = p.top_index();
                                                        p.rebuild_view(Some(&key), top, false);
                                                        return;
                                                    }
                                                    let dir = a.groups[g].pane.current_path.clone();
                                                    a.navigate_pane(g, &dir, false, Some(new_name.to_string()), true);
                                                    return;
                                                }
                                            }
                                        }
                                    }
                                }
                                if reload_after {
                                    a.reload_pane(g);
                                }
                            }
                            LVN_BEGINDRAG => {
                                let pane = &a.groups[g].pane;
                                let sel: Vec<FileEntry> = pane.selected_entries().into_iter().cloned().collect();
                                if !sel.is_empty() {
                                    let paths: Vec<String> = if let Some(zf) = &pane.zip_file {
                                        let inners: Vec<String> = sel.iter().filter_map(|e| e.zip_inner.as_deref().map(str::to_string)).collect();
                                        let tmp = zip_support::new_temp_dir();
                                        zip_support::extract(zf, &inners, &tmp).unwrap_or_default()
                                    } else {
                                        sel.into_iter().filter(|e| e.location_path.is_none()).map(|e| e.full_path()).collect()
                                    };
                                    if !paths.is_empty() {
                                        pending_drag = Some(paths);
                                    }
                                }
                            }
                            _ => {}
                        }
                        return;
                    }
                    // 列ヘッダー幅変更検知
                    let lv_hdr = unsafe { HWND(SendMessageW(a.groups[g].pane.list, LVM_GETHEADER, WPARAM(0), LPARAM(0)).0 as *mut _) };
                    if !lv_hdr.is_invalid() && hdr.hwndFrom == lv_hdr && matches!(hdr.code, HDN_ENDTRACKW | HDN_DIVIDERDBLCLICKW) {
                        if !a.groups[g].pane.applying_col_widths {
                            let widths = a.groups[g].pane.read_logical_column_widths();
                            a.settings.list_column_widths = Some(widths.to_vec());
                            a.groups[1 - g].pane.apply_column_widths(Some(&widths));
                            a.mark_appearance_dirty(true, false);
                        }
                        return;
                    }
                }
            });
            if let Some(paths) = pending_drag {
                start_file_drag(&paths);
            }
            if let Some(r) = result_override {
                return r;
            }
            return LRESULT(0);
        }
        WM_CLOSE => {
            let wait = with_app(|a| {
                a.save_all_on_close();
                if a.active_file_ops > 0 {
                    // コピー中なら終わるまで見えない状態で待ってから閉じる
                    a.close_when_ops_done = true;
                    unsafe { let _ = ShowWindow(a.hwnd, SW_HIDE); }
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
            if !wait {
                unsafe { let _ = DestroyWindow(hwnd); }
            }
            return LRESULT(0);
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0); }
            return LRESULT(0);
        }
        _ => {}
    }

    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// アドレスバーのパンくずでの操作。メニュー表示中に他のメッセージが with_app を使えるよう、
/// メニューを出している間は with_app の外にいる。
fn on_crumb_action(crumb: HWND, act: crate::breadcrumb::CrumbAction) {
    use crate::breadcrumb::{popup_list, CrumbAction};
    let Some((g, show_hidden, main)) = with_app(|a| {
        (0..2).find(|&g| a.groups[g].pane.crumb == crumb).map(|g| (g, a.settings.show_hidden, a.hwnd))
    }).flatten() else {
        return;
    };
    let target = match act {
        CrumbAction::Navigate(p) => Some(p),
        CrumbAction::NewTab(p) => {
            with_app(|a| {
                let (sc, sa) = (a.groups[g].pane.sort_col, a.groups[g].pane.sort_asc);
                let ni = a.groups[g].add_tab(p, false, sc, sa);
                let _ = ni;
            });
            None
        }
        CrumbAction::Edit => {
            with_app(|a| {
                a.set_active_group(g);
                a.groups[g].pane.begin_address_edit();
            });
            None
        }
        CrumbAction::Hidden(items, pt) => {
            let labels: Vec<String> = items.iter().rev().map(|(l, _)| l.clone()).collect();
            popup_list(main, &labels, pt).map(|i| items[items.len() - 1 - i].1.clone())
        }
        CrumbAction::Children(path, pt) => {
            let children: Vec<(String, String)> = if computer::is_computer_path(Some(&path)) {
                computer::read_drives().into_iter().map(|d| (d.name, d.root)).collect()
            } else {
                list_subfolders(&path, show_hidden)
            };
            let labels: Vec<String> = children.iter().map(|(l, _)| l.clone()).collect();
            popup_list(main, &labels, pt).map(|i| children[i].1.clone())
        }
    };
    if let Some(p) = target {
        with_app(|a| {
            a.set_active_group(g);
            a.navigate_pane(g, &p, true, None, false);
            a.groups[g].pane.focus_list();
        });
    }
}

/// フォルダー直下のフォルダー（表示名, パス）を名前順で返す。
fn list_subfolders(path: &str, show_hidden: bool) -> Vec<(String, String)> {
    use std::os::windows::fs::MetadataExt;
    let mut out: Vec<(String, String)> = Vec::new();
    let Ok(rd) = std::fs::read_dir(path) else { return out };
    for e in rd.flatten() {
        let Ok(md) = e.metadata() else { continue };
        if !md.is_dir() {
            continue;
        }
        let attr = md.file_attributes();
        if !show_hidden && (attr & 0x2 != 0 || attr & 0x4 != 0) {
            continue;
        }
        let name = e.file_name().to_string_lossy().to_string();
        out.push((name.clone(), crate::winutil::combine_path(path, &name)));
    }
    out.sort_by(|a, b| crate::winutil::cmp_logical(&a.0, &b.0));
    out
}
