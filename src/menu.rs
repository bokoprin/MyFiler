//! メインウィンドウのメニューバー構築・コマンド ID・状態同期をカプセル化するモジュール。
use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::*;
use crate::settings::{Settings, ZOOM_STEPS};
use crate::shortcuts;
use crate::undo_history;
use crate::winutil::to_wide;

pub const CMD_UNDO: u32 = 4001;
pub const CMD_NEW_WINDOW: u32 = 4002;
pub const CMD_NEW_TAB: u32 = 4003;
pub const CMD_CLOSE_TAB: u32 = 4004;
pub const CMD_REOPEN_TAB: u32 = 4005;
pub const CMD_EVERYTHING: u32 = 4006;
pub const CMD_NEOVIM: u32 = 4007;
pub const CMD_TERMINAL: u32 = 4008;
pub const CMD_WSL: u32 = 4009;
pub const CMD_SETTINGS_DIR: u32 = 4010;
pub const CMD_EXIT: u32 = 4011;

pub const CMD_DUAL_PANE: u32 = 4101;
pub const CMD_HORIZONTAL: u32 = 4102;
pub const CMD_TREE: u32 = 4103;
pub const CMD_HIDDEN: u32 = 4104;
pub const CMD_OVERLAYS: u32 = 4105;
pub const CMD_EXPLORER_MENU: u32 = 4106;

pub const CMD_ZOOM_IN: u32 = 4201;
pub const CMD_ZOOM_OUT: u32 = 4202;
pub const CMD_ZOOM_RESET: u32 = 4203;
pub const CMD_ZOOM_PRESET_BASE: u32 = 4210;
pub const CMD_ZOOM_STEP_BASE: u32 = 4220;

pub const CMD_ADD_FAVORITE: u32 = 4301;
pub const CMD_SHORTCUTS: u32 = 4501;
pub const CMD_ACTIVE_TAB_COLOR: u32 = 4502;
pub const CMD_HELP: u32 = 4601;
pub const CMD_FAV_BASE: u32 = 5000;

pub const ZOOM_PRESETS: [i32; 6] = [100, 125, 150, 200, 250, 300];

pub struct MainMenu {
    pub bar: HMENU,
    pub file: HMENU,
    pub view: HMENU,
    pub font: HMENU,
    pub step: HMENU,
    pub fav: HMENU,
}

impl MainMenu {
    pub fn build(settings: &Settings) -> Self {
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

            // お気に入り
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

            Self { bar, file, view, font, step, fav }
        }
    }

    pub fn replace_on(&mut self, hwnd: HWND, settings: &Settings) {
        let old_bar = self.bar;
        *self = Self::build(settings);
        self.sync_checks(settings);
        unsafe {
            let _ = SetMenu(hwnd, self.bar);
            let _ = DrawMenuBar(hwnd);
            if !old_bar.is_invalid() {
                let _ = DestroyMenu(old_bar);
            }
        }
    }

    pub fn sync_checks(&self, settings: &Settings) {
        unsafe {
            let chk = |m: HMENU, id: u32, on: bool| {
                CheckMenuItem(m, id, (MF_BYCOMMAND | if on { MF_CHECKED } else { MF_UNCHECKED }).0);
            };
            chk(self.view, CMD_DUAL_PANE, settings.dual_pane);
            chk(self.view, CMD_HORIZONTAL, settings.horizontal);
            chk(self.view, CMD_TREE, settings.show_tree);
            chk(self.view, CMD_HIDDEN, settings.show_hidden);
            chk(self.view, CMD_OVERLAYS, settings.show_overlays);
            chk(self.view, CMD_EXPLORER_MENU, settings.explorer_context_menu);
            for (i, &p) in ZOOM_PRESETS.iter().enumerate() {
                chk(self.font, CMD_ZOOM_PRESET_BASE + i as u32, settings.content_zoom_percent == p);
            }
            for (i, &st) in ZOOM_STEPS.iter().enumerate() {
                chk(self.step, CMD_ZOOM_STEP_BASE + i as u32, settings.zoom_step == st);
            }
        }
    }

    pub fn rebuild_favorites(&self, settings: &Settings) {
        unsafe {
            while GetMenuItemCount(self.fav) > 0 {
                let _ = DeleteMenu(self.fav, 0, MF_BYPOSITION);
            }
            let lbl = shortcuts::label_id(settings, "Favorite");
            let add_txt = if lbl.is_empty() {
                "現在のフォルダーを追加(&A)".to_string()
            } else {
                format!("現在のフォルダーを追加(&A)\t{}", lbl)
            };
            let wadd = to_wide(&add_txt);
            let _ = AppendMenuW(self.fav, MF_STRING, CMD_ADD_FAVORITE as usize, PCWSTR(wadd.as_ptr()));
            if !settings.favorites.is_empty() {
                let _ = AppendMenuW(self.fav, MF_SEPARATOR, 0, PCWSTR::null());
                for (i, fav) in settings.favorites.iter().take(500).enumerate() {
                    let wf = to_wide(fav);
                    let _ = AppendMenuW(self.fav, MF_STRING, (CMD_FAV_BASE + i as u32) as usize, PCWSTR(wf.as_ptr()));
                }
            }
        }
    }

    pub fn update_undo(&self, settings: &Settings) {
        let desc = undo_history::description();
        let lbl = shortcuts::label_id(settings, "Undo");
        let text = if lbl.is_empty() { desc } else { format!("{}\t{}", desc, lbl) };
        let w = to_wide(&text);
        let flags = MF_BYCOMMAND | MF_STRING | if undo_history::can_undo() { MF_ENABLED } else { MF_GRAYED };
        unsafe {
            let _ = ModifyMenuW(self.file, CMD_UNDO, flags, CMD_UNDO as usize, PCWSTR(w.as_ptr()));
        }
    }
}
