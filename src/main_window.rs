mod context_menu;
mod drag_drop;
mod file_commands;
mod input_handler;
mod navigation;
mod remote_commands;
mod search_commands;
mod tab_manager;

use context_menu::*;
use drag_drop::*;
use input_handler::*;
use remote_commands::*;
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
    GetAsyncKeyState, GetFocus, GetKeyState, SetCapture, ReleaseCapture, SetFocus, VK_CONTROL, VK_LBUTTON, VK_MENU,
    VK_RBUTTON, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use crate::computer::{self, COMPUTER_PATH};
use crate::dialogs;
use crate::drop_rules::{self, DROPEFFECT_MOVE};
use crate::dir_reader;
use crate::entry::FileEntry;
use crate::external_apps;
use crate::file_ops::{self, msg_box};
use crate::file_pane::{
    load_entries_sync_or_zip, parent_or_computer, sort_entries, FilePane, OFF_ADDRESS,
    OFF_BACK, OFF_FILTER, OFF_FWD, OFF_REFRESH, OFF_SEARCH_OPTS, OFF_UP,
};
use crate::search::{self, Matcher, SearchInfo, SearchOptions};
use crate::folder_tree::{FolderTree, TreeAction};
use crate::format::format_size;
use crate::icon_cache::{self, WM_APP_ICONS_UPDATED};
use crate::menu::{self, MainMenu};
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
use crate::toast::{self, ToastKind};
use crate::undo_history;
use crate::winutil::{
    combine_path, ends_with_ignore_ascii_case, file_name, log_error, parent_dir, path_equals,
    settings_dir, tick_ms, to_wide, user_profile_dir,
};
use crate::zip_support;

// メニューコマンド ID
const EM_SETSEL: u32 = 0x00B1;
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
    menu: MainMenu,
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
    // コピーした SSH 接続先の項目を、ほかのアプリ用に取り出している処理
    clipboard_fetch: Option<Arc<crate::remote::Progress>>,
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

    let menu = MainMenu::build(&settings);
    let wtitle = to_wide("MyFiler");
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(cls_name.as_ptr()),
            PCWSTR(wtitle.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            x, y, w, h,
            None,
            menu.bar,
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
        menu,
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
        clipboard_fetch: None,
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

impl AppWindow {
    /// APP 借用を外してから MessageBoxW を表示する（モーダル表示中の ListView 再描画を止めないため）。
    fn post_msg_box(&self, text: String, title: &'static str, flags: MESSAGEBOX_STYLE) {
        let main_hwnd = self.hwnd.0 as isize;
        let tx = self.tx.clone();
        post_ui_callback(main_hwnd, &tx, move || {
            msg_box(HWND(main_hwnd as *mut _), &text, title, flags);
        });
    }

    fn active_pane(&self) -> &FilePane {
        &self.groups[self.active_group].pane
    }

    fn other_pane_idx(&self, idx: usize) -> Option<usize> {
        if self.settings.dual_pane { Some(1 - idx) } else { None }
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
        self.menu.replace_on(self.hwnd, &self.settings);
    }

    fn sync_menu_checks(&self) {
        self.menu.sync_checks(&self.settings);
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

    fn sync_tree(&mut self) {
        if !self.settings.show_tree || !self.tree.built {
            return;
        }
        let mut path = self.active_pane().current_path.clone();
        if crate::remote::is_remote(&path) {
            return;
        }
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
        self.tree.refresh_loaded(self.settings.show_hidden, &self.tx, |found| {
            with_app(|a| {
                a.tree.apply_refreshed(found);
                a.sync_tree();
            });
        });
    }

    /// 選択の変化をステータスに反映する。まとめて選択すると通知が大量に届くので、1 回にまとめる。
    fn queue_status_update(&mut self, idx: usize) {
        if std::mem::replace(&mut self.groups[idx].pane.status_queued, true) {
            return;
        }
        post_ui_callback(self.hwnd.0 as isize, &self.tx, move || {
            with_app(|a| {
                a.groups[idx].pane.status_queued = false;
                a.groups[idx].pane.update_status();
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

    /// 最初の描画の後に、ツリーの構築やドロップ先の登録など急がない準備を行う。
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
        crate::io_pool::spawn(zip_support::cleanup_temp);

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
            let pane = &mut self.groups[i].pane;
            pane.settle_inline_edits();
            if pane.renaming.is_none() {
                // 名前の変更中に延ばしていた更新
                if std::mem::take(&mut pane.rebuild_pending) {
                    pane.refresh_view_in_place();
                }
                if std::mem::take(&mut pane.reload_pending) {
                    self.reload_pane(i);
                }
            }
            self.groups[i].pane.resort_by_new_types();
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
            self.poll_directory(i, now);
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
                if hmenu == a.menu.file {
                    a.menu.update_undo(&a.settings);
                } else if hmenu == a.menu.fav {
                    a.menu.rebuild_favorites(&a.settings);
                } else if hmenu == a.menu.view || hmenu == a.menu.font || hmenu == a.menu.step {
                    a.sync_menu_checks();
                }
            });
            return LRESULT(0);
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as u32;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            if id == menu::CMD_ACTIVE_TAB_COLOR {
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
            if id == menu::CMD_SHORTCUTS {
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
            if id == menu::CMD_HELP {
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
                    if id == base + OFF_SEARCH_OPTS as u32 {
                        a.set_active_group(g);
                        let main_hwnd = a.hwnd.0 as isize;
                        let tx = a.tx.clone();
                        post_ui_callback(main_hwnd, &tx, move || show_search_options_menu_detached(g));
                        return;
                    }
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
                        if id == base + OFF_FILTER as u32 {
                            crate::wsl_search::prewarm(&a.groups[g].pane.current_path);
                        }
                        return;
                    }
                }
                // メニューコマンド
                match id {
                    menu::CMD_UNDO => { a.execute_shortcut_id("Undo"); }
                    menu::CMD_NEW_WINDOW => { a.execute_shortcut_id("NewWindow"); }
                    menu::CMD_NEW_TAB => { a.execute_shortcut_id("NewTab"); }
                    menu::CMD_CLOSE_TAB => { a.execute_shortcut_id("CloseTab"); }
                    menu::CMD_REOPEN_TAB => { a.execute_shortcut_id("ReopenTab"); }
                    menu::CMD_EVERYTHING => { a.execute_shortcut_id("Everything"); }
                    menu::CMD_NEOVIM => { a.execute_shortcut_id("OpenNeovim"); }
                    menu::CMD_TERMINAL => { a.execute_shortcut_id("OpenTerminal"); }
                    menu::CMD_WSL => { a.execute_shortcut_id("OpenWsl"); }
                    menu::CMD_SETTINGS_DIR => {
                        let d = settings_dir();
                        let _ = std::fs::create_dir_all(&d);
                        let g = a.active_group;
                        a.navigate_pane(g, &d, true, None, false);
                    }
                    menu::CMD_EXIT => unsafe { let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)); },
                    menu::CMD_DUAL_PANE => a.toggle_dual_pane(),
                    menu::CMD_HORIZONTAL => a.toggle_horizontal(),
                    menu::CMD_TREE => a.toggle_tree(),
                    menu::CMD_HIDDEN => a.toggle_hidden(),
                    menu::CMD_OVERLAYS => {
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
                    menu::CMD_EXPLORER_MENU => {
                        a.settings.explorer_context_menu = !a.settings.explorer_context_menu;
                        a.sync_menu_checks();
                    }
                    menu::CMD_ZOOM_IN => { a.execute_shortcut_id("ZoomIn"); }
                    menu::CMD_ZOOM_OUT => { a.execute_shortcut_id("ZoomOut"); }
                    menu::CMD_ZOOM_RESET => { a.execute_shortcut_id("ZoomReset"); }
                    x if (menu::CMD_ZOOM_PRESET_BASE..menu::CMD_ZOOM_PRESET_BASE + 6).contains(&x) => {
                        a.apply_zoom(menu::ZOOM_PRESETS[(x - menu::CMD_ZOOM_PRESET_BASE) as usize]);
                    }
                    x if (menu::CMD_ZOOM_STEP_BASE..menu::CMD_ZOOM_STEP_BASE + 4).contains(&x) => {
                        a.settings.zoom_step = ZOOM_STEPS[(x - menu::CMD_ZOOM_STEP_BASE) as usize];
                        a.settings.save(false, false, false);
                        a.sync_menu_checks();
                    }
                    menu::CMD_ADD_FAVORITE => { a.execute_shortcut_id("Favorite"); }
                    x if x >= menu::CMD_FAV_BASE && (x - menu::CMD_FAV_BASE) < 500 => {
                        let i = (x - menu::CMD_FAV_BASE) as usize;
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
                    let tree_ctx = with_app(|a| a.tree.context_menu_node(h).map(|d| (d, a.settings.dual_pane))).flatten();
                    let act = tree_ctx.and_then(|(data, dual)| FolderTree::show_context_menu_for(hwnd, &data, pt, dual));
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
                                    a.groups[g].add_tab(p, select, sc, sa);
                                    if select { a.activate_tab(g); }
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
            let mut pending_archive_drag: Option<ArchiveDrag> = None;
            let mut pending_remote_drag: Option<RemoteDrag> = None;
            let mut pending_rename: Option<(usize, String, String)> = None;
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
                                a.queue_status_update(g);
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
                            LVN_BEGINLABELEDITW => {
                                // F2 / 右クリックからの開始のみ許可し、クリック誤爆による編集開始を防ぐ
                                let allow = a.groups[g].pane.renaming.is_some();
                                result_override = Some(LRESULT(if allow { 0 } else { 1 }));
                            }
                            LVN_ENDLABELEDITW => {
                                let disp = unsafe { &*(lparam.0 as *const NMLVDISPINFOW) };
                                // 編集中に延ばしていた更新は on_timer が行う
                                if let Some(target) = a.groups[g].pane.renaming.take()
                                    && !disp.item.pszText.0.is_null()
                                {
                                    let new_name = unsafe { crate::winutil::from_pwstr(disp.item.pszText) }.trim().to_string();
                                    if !new_name.is_empty() && new_name != target.name {
                                        pending_rename = Some((g, target.path, new_name));
                                    }
                                }
                            }
                            LVN_BEGINDRAG => {
                                let pane = &a.groups[g].pane;
                                if pane.in_remote() {
                                    pending_remote_drag = Some(RemoteDrag { pane_idx: g, paths: pane.selected_file_paths() }).filter(|d| !d.paths.is_empty());
                                } else if let Some(archive) = pane.zip_file.clone() {
                                    let inners = pane.selected_inner_paths();
                                    if !inners.is_empty() {
                                        pending_archive_drag = Some(ArchiveDrag { pane_idx: g, archive, inners });
                                    }
                                } else {
                                    pending_drag = Some(pane.selected_file_paths()).filter(|p| !p.is_empty());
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
            if let Some((g, old_path, new_name)) = pending_rename {
                let invalid = ['\\', '/', ':', '*', '?', '"', '<', '>', '|'];
                if crate::remote::is_remote(&old_path) {
                    if crate::remote::ops::valid_name(&new_name) {
                        with_app(|a| a.rename_remote(g, old_path, new_name));
                    } else {
                        msg_box(hwnd, "この名前は使えません。", "名前の変更", MB_OK | MB_ICONWARNING);
                    }
                } else if new_name.chars().any(|c| invalid.contains(&c)) {
                    msg_box(hwnd, "ファイル名に使えない文字が含まれています。", "名前の変更", MB_OK | MB_ICONWARNING);
                } else if file_ops::rename_item(hwnd, &old_path, &new_name) {
                    with_app(|a| {
                        if a.groups[g].pane.search.is_some() {
                            let p = &mut a.groups[g].pane;
                            if let Some(e) = p.all_entries.iter_mut().find(|e| path_equals(&e.full_path(), &old_path)) {
                                e.name = new_name.clone();
                                p.sorted_state = None;
                                let key = vec![e.full_path()];
                                let top = p.top_index();
                                p.rebuild_view(Some(&key), top, false);
                            }
                            return;
                        }
                        // 確認画面などの間に別の場所へ移っていたら、そのままにする
                        let dir = a.groups[g].pane.current_path.clone();
                        if parent_dir(&old_path).is_some_and(|p| path_equals(&p, &dir)) {
                            a.navigate_pane(g, &dir, false, Some(new_name), true);
                        }
                    });
                }
            }
            if let Some(paths) = pending_drag {
                start_file_drag(&paths);
            }
            if let Some(drag) = pending_archive_drag {
                drag_from_archive(drag);
            }
            if let Some(drag) = pending_remote_drag {
                drag_from_remote(drag);
            }
            if let Some(r) = result_override {
                return r;
            }
            return LRESULT(0);
        }
        WM_CLOSE => {
            // 確認画面を出している間にもう一度閉じようとしたときは、何もしない
            thread_local!(static CONFIRMING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
            if CONFIRMING.replace(true) {
                return LRESULT(0);
            }
            let close = confirm_close_edits(hwnd);
            CONFIRMING.set(false);
            if !close {
                return LRESULT(0);
            }
            let wait = with_app(|a| {
                a.save_all_on_close();
                a.wait_for_unsent_edits();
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
                a.groups[g].add_tab(p, false, sc, sa);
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
        CrumbAction::Children(path, pt) if crate::remote::is_remote(&path) => {
            // 通信を待つ間も画面を止めないよう、別スレッドで読んでからメニューを出す
            let Some(tx) = with_app(|a| a.tx.clone()) else { return };
            let main_raw = main.0 as isize;
            crate::io_pool::spawn(move || {
                let dirs = dir_reader::read_subfolders(&path, show_hidden).unwrap_or_default();
                post_ui_callback(main_raw, &tx, move || {
                    let labels: Vec<String> = dirs.iter().map(|e| e.name.clone()).collect();
                    if let Some(i) = popup_list(HWND(main_raw as *mut _), &labels, pt) {
                        open_crumb(g, &dirs[i].full_path());
                    }
                });
            });
            None
        }
        CrumbAction::Children(path, pt) => {
            let children: Vec<(String, String)> = if computer::is_computer_path(Some(&path)) {
                computer::read_drives().into_iter().map(|d| (d.name, d.root)).collect()
            } else {
                let dirs = dir_reader::read_subfolders(&path, show_hidden).unwrap_or_default();
                dirs.into_iter().map(|e| (e.name.clone(), e.full_path())).collect()
            };
            let labels: Vec<String> = children.iter().map(|(l, _)| l.clone()).collect();
            popup_list(main, &labels, pt).map(|i| children[i].1.clone())
        }
    };
    if let Some(p) = target {
        open_crumb(g, &p);
    }
}

fn open_crumb(g: usize, path: &str) {
    with_app(|a| {
        a.set_active_group(g);
        a.navigate_pane(g, path, true, None, false);
        a.groups[g].pane.focus_list();
    });
}
