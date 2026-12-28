use super::*;

/// 検索欄の右の ▾ ボタン：検索の設定メニュー（APP 借用外で TrackPopupMenuEx を実行）。
pub(super) fn show_search_options_menu_detached(idx: usize) {
    let Some((owner, btn, has_text, in_search, cs, re, grep)) = with_app(|a| {
        let p = &a.groups[idx].pane;
        (
            a.hwnd,
            p.btn_search_opts,
            !get_window_text(p.txt_filter).trim().is_empty(),
            p.search.is_some(),
            a.settings.search_case_sensitive,
            a.settings.search_regex,
            a.settings.search_grep,
        )
    }) else {
        return;
    };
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
    let label = if in_search { "この条件で探し直す\tEnter" } else { "このフォルダー以下を検索\tEnter" };
    unsafe {
        let w = to_wide(label);
        let f = if has_text { MF_STRING } else { MF_STRING | MF_GRAYED };
        let _ = AppendMenuW(hmenu, f, 1, PCWSTR(w.as_ptr()));
    }
    add(0, "-", false);
    add(2, "大文字と小文字を区別する", cs);
    add(3, "正規表現を使う", re);
    add(4, "ファイルの中身を検索する（grep）", grep);
    let mut rc = RECT::default();
    unsafe {
        let _ = GetWindowRect(btn, &mut rc);
        let _ = SetForegroundWindow(owner);
    }
    let cmd = unsafe {
        TrackPopupMenuEx(hmenu, (TPM_RETURNCMD | TPM_RIGHTALIGN).0, rc.right, rc.bottom, owner, None).0 as u32
    };
    unsafe { let _ = DestroyMenu(hmenu); }
    with_app(|a| {
        match cmd {
            1 => a.run_search(idx),
            2 => a.settings.search_case_sensitive = !a.settings.search_case_sensitive,
            3 => a.settings.search_regex = !a.settings.search_regex,
            4 => {
                a.settings.search_grep = !a.settings.search_grep;
                for g in 0..2 {
                    a.groups[g].pane.grep_mode = a.settings.search_grep;
                    a.groups[g].pane.update_shortcut_hints(&a.settings);
                    a.groups[g].pane.refresh_view_in_place();
                }
            }
            _ => {}
        }
        if cmd >= 2 {
            unsafe { let _ = SetFocus(a.groups[idx].pane.txt_filter); }
        }
    });
}

/// APP 借用を外した状態で LVM_EDITLABELW を送信し、仮想リストの LVN_GETDISPINFOW / LVN_BEGINLABELEDITW 再入を安全に通す。
pub(super) fn begin_rename_detached(pane_idx: usize) {
    let Some((list, vi, sel_end)) = with_app(|a| a.groups[pane_idx].pane.prepare_rename()).flatten() else {
        return;
    };
    unsafe {
        let _ = SetFocus(list);
        let edit = HWND(SendMessageW(list, LVM_EDITLABELW, WPARAM(vi), LPARAM(0)).0 as *mut _);
        if edit.is_invalid() {
            with_app(|a| a.groups[pane_idx].pane.renaming = None);
            return;
        }
        if let Some(utf16_len) = sel_end {
            SendMessageW(edit, EM_SETSEL, WPARAM(0), LPARAM(utf16_len as isize));
        }
    }
}

pub(super) fn show_custom_pane_menu_detached(owner: HWND, idx: usize, screen_pt: POINT) {
    let Some((has_sel, sel_len, first_can_nav, in_zip, in_search, writable, remote, in_trash, trash_view, other_dir)) = with_app(|a| {
        let pane = &a.groups[idx].pane;
        let sel = pane.selected_entries();
        (
            !sel.is_empty(),
            sel.len(),
            sel.first().map(|e| e.can_navigate()).unwrap_or(false),
            pane.in_zip(),
            pane.search.is_some(),
            pane.writable_folder().is_some(),
            pane.in_remote(),
            crate::remote::ops::in_trash(&pane.current_path),
            crate::remote::ops::is_trash_view(&pane.current_path),
            a.other_pane_idx(idx).and_then(|o| a.groups[o].pane.writable_folder().map(str::to_string)),
        )
    }) else {
        return;
    };
    // SSH 接続先では、ごみ箱の中を除いて通常のフォルダーと同じ操作ができる
    let in_zip = in_zip && !remote;
    let Ok(hmenu) = (unsafe { CreatePopupMenu() }) else { return };
    let add = |id: usize, text: &str, enabled: bool| unsafe {
        if text == "-" {
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        } else {
            let w = to_wide(text);
            let f = if enabled { MF_STRING } else { MF_STRING | MF_GRAYED };
            let _ = AppendMenuW(hmenu, f, id, PCWSTR(w.as_ptr()));
        }
    };
    if has_sel {
        add(1, "開く", true);
        if in_search {
            add(14, "ファイルの場所を開く", sel_len == 1);
        }
        if first_can_nav {
            add(2, "新しいタブで開く", true);
            add(3, "新しいウィンドウで開く", true);
        }
        add(0, "-", true);
        if trash_view {
            add(16, "元の場所に戻す", true);
        }
        add(4, "コピー", true);
        if !in_zip {
            add(5, "切り取り", true);
            if !in_trash {
                add(6, "削除", true);
            }
            if remote {
                add(17, "完全に削除", true);
            }
            add(7, "名前の変更", sel_len == 1 && !in_trash);
        }
        if remote && other_dir.is_some() {
            add(18, "もう一方のペインへコピー", true);
            add(19, "もう一方のペインへ移動", true);
        }
        if remote {
            add(0, "-", true);
        }
    }
    if !in_zip && !in_search {
        add(8, "貼り付け", writable);
        add(9, "新しいフォルダー", writable);
        if remote {
            add(20, "新しいファイル", writable);
        }
        add(0, "-", true);
        if !remote {
            add(10, "フォルダーのサイズを計算", true);
        }
    }
    if remote {
        add(21, "VS Code で開く", !in_trash);
        add(22, "Neovim で開く", !in_trash);
        add(23, "ターミナルで開く", !in_trash);
        add(0, "-", true);
        if !in_trash {
            add(24, "サーバーのごみ箱を開く", true);
        }
        if trash_view {
            add(25, "ごみ箱を空にする", true);
        }
    }
    add(11, "パスをコピー", true);
    if !remote {
        add(15, "WSL形式のパスをコピー", true);
    }
    add(12, "最新の情報に更新", true);
    if !in_zip && !remote {
        add(13, "プロパティ", true);
    }

    unsafe { let _ = SetForegroundWindow(owner); }
    let cmd = unsafe { TrackPopupMenuEx(hmenu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, screen_pt.x, screen_pt.y, owner, None).0 as u32 };
    unsafe { let _ = DestroyMenu(hmenu); }

    if cmd == 7 {
        begin_rename_detached(idx);
        return;
    }
    with_app(|a| match cmd {
        1 => a.open_selected(idx),
        2 => {
            if let Some(e) = a.groups[idx].pane.selected_entries().first().filter(|e| e.can_navigate()) {
                let p = e.full_path();
                let (sc, sa) = (a.groups[idx].pane.sort_col, a.groups[idx].pane.sort_asc);
                a.groups[idx].add_tab(p, false, sc, sa);
            }
        }
        3 => {
            if let Some(e) = a.groups[idx].pane.selected_entries().first().filter(|e| e.can_navigate()) {
                let p = e.full_path();
                a.open_new_window(&p);
            }
        }
        4 => a.copy_or_cut(idx, false),
        5 => a.copy_or_cut(idx, true),
        6 => a.delete_selected(idx, false),
        8 => a.paste_into(idx),
        9 => a.create_new_folder(idx),
        10 => a.start_folder_size_calc(idx),
        11 => a.copy_paths(idx),
        15 => a.copy_wsl_paths(idx),
        12 => a.reload_pane(idx),
        13 => a.show_selected_properties(idx),
        14 => a.open_result_location(idx),
        16 => a.restore_from_trash(idx),
        17 => a.delete_selected(idx, true),
        18 | 19 => {
            if let Some(dir) = &other_dir {
                let files = a.groups[idx].pane.selected_file_paths();
                a.start_transfer(&files, dir, cmd == 19);
            }
        }
        20 => a.create_remote(idx, false),
        21 => a.open_external_app("VS Code"),
        22 => a.open_external_app("Neovim"),
        23 => a.open_external_app("Terminal"),
        24 => a.open_remote_trash(idx),
        25 => a.empty_remote_trash(idx),
        _ => {}
    });
}

pub(super) fn show_pane_context_menu_detached(owner: HWND, idx: usize, screen_pt: POINT, extended: bool) {
    let prep = with_app(|a| a.prepare_pane_context_menu(idx, extended)).flatten();
    let Some((folder, sel, in_search, use_explorer, other_dir, writable)) = prep else {
        show_custom_pane_menu_detached(owner, idx, screen_pt);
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
                        a.start_transfer(&paths, &od, false);
                    });
                }));
                extras.push(MenuExtra::item("もう一方のペインへ移動", !p2.is_empty(), move || {
                    with_app(|a| {
                        a.start_transfer(&p2, &od2, true);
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
                    let main_hwnd = a.hwnd.0 as isize;
                    let tx = a.tx.clone();
                    set_window_text(a.groups[idx].pane.lbl_status, "アーカイブを展開中...");
                    std::thread::spawn(move || {
                        let res = zip_support::extract_to_new_folder(&zf, &parent, &base_name);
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
        if writable && file_ops::clipboard_has_remote() {
            extras.push(MenuExtra::item("サーバーからコピーした項目を貼り付け", true, move || {
                with_app(|a| a.paste_into(idx));
            }));
        }
        extras.push(MenuExtra::item("新しいフォルダー", writable, move || {
            with_app(|a| a.create_new_folder(idx));
        }));
        extras.push(MenuExtra::item("パスをコピー", true, move || {
            with_app(|a| a.copy_paths(idx));
        }));
        extras.push(MenuExtra::item("WSL形式のパスをコピー", true, move || {
            with_app(|a| a.copy_wsl_paths(idx));
        }));
        let fav_target = sel.first().filter(|e| e.is_dir).map(|e| e.full_path()).unwrap_or_else(|| folder.clone());
        extras.push(MenuExtra::item("お気に入りに追加", !computer::is_computer_path(Some(&fav_target)), move || {
            with_app(|a| a.add_favorite(&fav_target));
        }));

        let mut intercepted = None::<String>;
        let shown = shell_menu::show(owner, &folder, &items, screen_pt, extended, extras, |verb| {
            let v = verb.to_lowercase();
            let ours = match v.as_str() {
                "open" => sel.len() == 1 && (sel[0].can_navigate() || zip_support::is_archive(&sel[0].full_path())),
                "opennewtab" | "opennewwindow" | "opennewprocess" | "rename" => true,
                _ => false,
            };
            if ours {
                intercepted = Some(v);
            }
            ours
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
                "rename" => {
                    let main_hwnd = a.hwnd.0 as isize;
                    let tx = a.tx.clone();
                    post_ui_callback(main_hwnd, &tx, move || begin_rename_detached(idx));
                }
                _ => {}
            });
        }
        if shown {
            return;
        }
    }

    show_custom_pane_menu_detached(owner, idx, screen_pt);
}
