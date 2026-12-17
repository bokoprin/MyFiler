use super::*;

impl AppWindow {
    pub(super) fn open_selected(&mut self, pane_idx: usize) {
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
            crate::io_pool::spawn(move || {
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

    pub(super) fn open_external_app(&self, kind: &'static str) {
        let pane = self.active_pane();
        if pane.in_zip() {
            self.post_msg_box("ZIP内のフォルダーは開けません。通常のフォルダーに移動してください。".into(), kind, MB_OK | MB_ICONWARNING);
            return;
        }
        // フォルダーを1つだけ選んでいれば、そのフォルダーを開く。それ以外は表示中のフォルダーを開く。
        let selected_dir = match pane.selected_entries().as_slice() {
            [e] if e.is_dir && e.zip_inner.is_none() => Some(e.full_path()).filter(|p| Path::new(p).is_dir()),
            _ => None,
        };
        let folder = selected_dir.as_deref().unwrap_or(&pane.current_path);
        if !Path::new(folder).is_dir() {
            self.post_msg_box("開くフォルダーが読み込まれていません。".into(), kind, MB_OK | MB_ICONWARNING);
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
            self.post_msg_box(e, kind, MB_OK | MB_ICONWARNING);
        }
    }

    pub(super) fn do_undo(&mut self) {
        if !undo_history::can_undo() {
            return;
        }
        let main_hwnd = self.hwnd.0 as isize;
        let tx = self.tx.clone();
        post_ui_callback(main_hwnd, &tx, move || {
            let hwnd = HWND(main_hwnd as *mut _);
            if let Err(err) = undo_history::try_undo(hwnd) {
                msg_box(hwnd, &err, "元に戻す", MB_OK | MB_ICONWARNING);
            }
            with_app(|a| a.reload_visible_panes());
        });
    }

    /// コピー・移動・削除を別スレッドで実行する（進捗ダイアログは出るが、その間もウィンドウを操作できる）。
    /// 終わったら UI スレッドで元に戻す履歴を記録し、`after` を呼ぶ。
    pub(super) fn start_file_op(&mut self, op: Option<file_ops::PlannedOp>, after: impl FnOnce(&mut AppWindow, bool) + Send + 'static) {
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

    pub(super) fn copy_or_cut(&mut self, idx: usize, cut: bool) {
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

    pub(super) fn paste_into(&mut self, idx: usize) {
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

    pub(super) fn delete_selected(&mut self, idx: usize, permanent: bool) {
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

    pub(super) fn create_new_folder(&mut self, idx: usize) {
        let Some(dir) = self.groups[idx].pane.writable_folder().map(|s| s.to_string()) else { return };
        let main_hwnd = self.hwnd.0 as isize;
        let tx = self.tx.clone();
        post_ui_callback(main_hwnd, &tx, move || {
            let hwnd = HWND(main_hwnd as *mut _);
            let Some(name) = dialogs::show_input_dialog(hwnd, "新しいフォルダー", "フォルダー名:", "新しいフォルダー") else { return };
            let name = name.trim().to_string();
            if name.is_empty() {
                return;
            }
            let full = combine_path(&dir, &name);
            match std::fs::create_dir(&full) {
                Ok(()) => {
                    undo_history::record_created_folder(&full);
                    with_app(|a| a.navigate_pane(idx, &dir, false, Some(name), true));
                }
                Err(e) => msg_box(hwnd, &format!("作成できませんでした:\n{}", e), "MyFiler", MB_OK | MB_ICONWARNING),
            }
        });
    }

    pub(super) fn copy_paths(&self, idx: usize) {
        let pane = &self.groups[idx].pane;
        let sel = pane.selected_entries();
        let paths: Vec<String> = if sel.is_empty() {
            if pane.current_path.is_empty() {
                return;
            }
            vec![pane.current_path.clone()]
        } else {
            sel.into_iter().map(|e| e.full_path()).collect()
        };
        let text = paths.iter().map(|p| format!("\"{}\"", p)).collect::<Vec<_>>().join("\r\n");
        let ok = file_ops::set_clipboard_text(self.hwnd, &text);
        self.notify_copied(idx, ok, "パスをコピーしました", &paths);
    }

    /// パスをコピーした結果を、そのペインの一覧の上に短時間だけ通知する。
    fn notify_copied(&self, idx: usize, ok: bool, title: &str, shown: &[String]) {
        let list = self.groups[idx].pane.list;
        if !ok {
            toast::show(self.hwnd, list, self.content_font, ToastKind::Error, "コピーできませんでした", "クリップボードを開けませんでした");
            return;
        }
        let title = if shown.len() > 1 { format!("{}（{} 件）", title, shown.len()) } else { title.to_string() };
        let detail = match shown {
            [] => String::new(),
            [one] => one.clone(),
            [first, rest @ ..] => format!("{} ほか {} 件", first, rest.len()),
        };
        toast::show(self.hwnd, list, self.content_font, ToastKind::Info, &title, &detail);
    }

    /// 選択項目（なければ現在のフォルダー）のパスを WSL 形式でコピーする（例: /home/me/tools、/mnt/c/work）。
    /// 空白などを含むパスだけシェルで使えるよう単一引用符で囲む。
    pub(super) fn copy_wsl_paths(&self, idx: usize) {
        let pane = &self.groups[idx].pane;
        let sel = pane.selected_entries();
        let paths: Vec<String> = if sel.is_empty() {
            if pane.current_path.is_empty() {
                return;
            }
            vec![pane.current_path.clone()]
        } else {
            sel.into_iter().map(|e| e.full_path()).collect()
        };
        let mut lines = Vec::with_capacity(paths.len());
        let mut wsl_paths = Vec::with_capacity(paths.len());
        for p in &paths {
            match external_apps::to_wsl_path(p) {
                Some(w) => {
                    lines.push(quote_for_shell(&w));
                    wsl_paths.push(w);
                }
                None => {
                    msg_box(self.hwnd, &format!("WSL 形式に変換できません:\n{}", p), "MyFiler", MB_OK | MB_ICONWARNING);
                    return;
                }
            }
        }
        let ok = file_ops::set_clipboard_text(self.hwnd, &lines.join("\n"));
        self.notify_copied(idx, ok, "WSL 形式のパスをコピーしました", &wsl_paths);
    }

    pub(super) fn show_selected_properties(&self, idx: usize) {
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

    pub(super) fn prepare_pane_context_menu(&self, idx: usize, extended: bool) -> Option<(String, Vec<FileEntry>, bool, bool, Option<String>, bool)> {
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
    pub(super) fn start_folder_size_calc(&mut self, idx: usize) {
        let tx = self.tx.clone();
        self.groups[idx].pane.calculate_folder_sizes(&tx, move |results, grand| {
            with_app(|a| {
                let p = &mut a.groups[idx].pane;
                p.folder_size_cancel = None;
                let sizes: std::collections::HashMap<_, _> = results.into_iter().collect();
                for e in &mut p.all_entries {
                    if e.is_dir && let Some(&sz) = sizes.get(&e.name) {
                        e.set_computed_folder_size(sz);
                    }
                }
                if p.sort_col == crate::entry::COL_SIZE {
                    p.sorted_state = None;
                    p.refresh_view(&p.selected_keys(), p.focus_key().as_deref());
                }
                p.folder_size_status = Some(format!("合計サイズ: {}", format_size(grand)));
                p.update_status();
                unsafe { let _ = InvalidateRect(p.list, None, false); }
            });
        });
    }

    pub(super) fn refresh_cut_paths(&mut self) {
        if self.cut_read_running {
            self.cut_read_again = true;
            return;
        }
        self.cut_read_running = true;
        self.cut_read_again = false;
        let main_hwnd = self.hwnd.0 as isize;
        let tx = self.tx.clone();
        crate::io_pool::spawn(move || {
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
}

/// シェルでそのまま使えるよう、必要なときだけ単一引用符で囲む。
fn quote_for_shell(s: &str) -> String {
    let plain = s.chars().all(|c| c.is_alphanumeric() || "/._-+,:@%=~".contains(c));
    if plain {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}
