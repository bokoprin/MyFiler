#![cfg_attr(not(test), windows_subsystem = "windows")]

mod breadcrumb;
mod computer;
mod dialogs;
mod dir_reader;
mod directory_update;
mod directory_watch;
mod drive_space;
mod drop_rules;
mod entry;
mod everything_ipc;
mod external_apps;
mod file_ops;
mod file_pane;
mod find;
mod folder_tree;
mod format;
mod libarchive;
mod icon_cache;
mod io_pool;
mod menu;
mod parallel_walk;
mod progress_dialog;
mod remote;
mod main_window;
mod overlay_service;
mod pane_group;
mod search;
mod settings;
mod selection;
mod shell_menu;
mod shell_worker;
mod shortcuts;
mod toast;
mod tree_sticky;
mod ui_helpers;
mod undo_history;
mod winutil;
mod wsl_search;
mod zip_support;

use windows::Win32::Foundation::RECT;
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, ICC_LISTVIEW_CLASSES, ICC_STANDARD_CLASSES, ICC_TAB_CLASSES,
    ICC_TREEVIEW_CLASSES, INITCOMMONCONTROLSEX,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

const WINDOW_BOUNDS_OPT: &str = "--new-window-bounds";

fn clean_arg(arg: &str) -> Option<String> {
    let s = arg.trim().trim_matches('"').trim();
    if s.is_empty() {
        return None;
    }
    if s.len() == 2 && s.as_bytes()[0].is_ascii_alphabetic() && s.as_bytes()[1] == b':' {
        return Some(format!("{}\\", s));
    }
    Some(s.to_string())
}

fn parse_args() -> (Option<String>, Option<RECT>) {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() >= 6 && args[0] == WINDOW_BOUNDS_OPT {
        if let (Ok(x), Ok(y), Ok(w), Ok(h)) = (
            args[1].parse::<i32>(),
            args[2].parse::<i32>(),
            args[3].parse::<i32>(),
            args[4].parse::<i32>(),
        ) {
            if w > 0 && h > 0 {
                let bounds = RECT { left: x, top: y, right: x + w, bottom: y + h };
                return (clean_arg(&args[5..].join(" ")), Some(bounds));
            }
        }
    }
    (clean_arg(&args.join(" ")), None)
}

fn main() {
    let (start_path, bounds) = parse_args();
    icon_cache::init_system_icons();

    // 設定読み込みと初期フォルダー・ドライブ一覧の先読みを UI 初期化と並行して即開始
    let sp_clone = start_path.clone();
    let startup_handle = std::thread::spawn(move || {
        let s = settings::Settings::load();
        if s.show_tree {
            computer::prefetch_drives();
        }
        let first = sp_clone
            .or_else(|| s.tabs1.as_ref().and_then(|t| t.get(s.tab_index1.max(0) as usize)).and_then(|p| p.path.clone()))
            .or_else(|| s.pane1.as_ref().and_then(|p| p.path.clone()));
        if let Some(p) = first {
            dir_reader::prefetch(&p, s.show_hidden);
        }
        if s.dual_pane {
            let second = s
                .tabs2
                .as_ref()
                .and_then(|t| t.get(s.tab_index2.max(0) as usize))
                .and_then(|p| p.path.clone())
                .or_else(|| s.pane2.as_ref().and_then(|p| p.path.clone()));
            if let Some(p) = second {
                dir_reader::prefetch(&p, s.show_hidden);
            }
        }
        s
    });

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = OleInitialize(None);
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES | ICC_TREEVIEW_CLASSES | ICC_TAB_CLASSES | ICC_STANDARD_CLASSES,
        };
        let _ = InitCommonControlsEx(&icc);
    }

    let loaded_settings = startup_handle.join().unwrap_or_default();
    main_window::run(start_path, loaded_settings, bounds);

    unsafe { OleUninitialize(); }
}
