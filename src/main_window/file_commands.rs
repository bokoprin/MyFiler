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
        // ファイルを開く（アーカイブの中なら一時展開してから開く）。
        // 開くアプリの確認画面などが出ることがあるので、APP の借用を外してから行う。
        if self.groups[pane_idx].pane.in_remote() {
            self.open_remote_files(pane_idx);
        } else if self.groups[pane_idx].pane.in_zip() {
            self.extract_selection(pane_idx, |hwnd, paths| {
                for p in paths {
                    file_ops::open(hwnd, &p);
                }
            });
        } else {
            let main_hwnd = self.hwnd.0 as isize;
            let paths: Vec<String> = entries.iter().map(|e| e.full_path()).collect();
            post_ui_callback(main_hwnd, &self.tx, move || {
                for p in paths {
                    file_ops::open(HWND(main_hwnd as *mut _), &p);
                }
            });
        }
    }

    /// アーカイブの中の選択項目を別スレッドで一時フォルダーへ展開し、UI スレッドで `ready` に渡す。
    fn extract_selection(&self, pane_idx: usize, ready: impl FnOnce(HWND, Vec<String>) + Send + 'static) {
        let pane = &self.groups[pane_idx].pane;
        let Some(archive) = pane.zip_file.clone() else { return };
        let inners = pane.selected_inner_paths();
        let main_hwnd = self.hwnd.0 as isize;
        let tx = self.tx.clone();
        set_window_text(pane.lbl_status, "アーカイブを展開中...");
        std::thread::spawn(move || {
            let res = zip_support::extract(&archive, &inners, &zip_support::new_temp_dir());
            post_ui_callback(main_hwnd, &tx, move || {
                let hwnd = HWND(main_hwnd as *mut _);
                with_app(|a| a.groups[pane_idx].pane.update_status());
                match res {
                    Ok(paths) => ready(hwnd, paths),
                    Err(e) => msg_box(hwnd, &format!("展開できませんでした:\n{}", e), "MyFiler", MB_OK | MB_ICONWARNING),
                }
            });
        });
    }

    pub(super) fn open_external_app(&self, kind: &'static str) {
        let pane = self.active_pane();
        if pane.in_remote() {
            self.open_remote_app(kind);
            return;
        }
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
        if !undo_history::can_undo() || self.undo_remote() {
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
    /// 元に戻す履歴もそのスレッドで記録し、終わったら UI スレッドで `after` を呼ぶ。
    pub(super) fn start_file_op(&mut self, op: Option<file_ops::PlannedOp>, after: impl FnOnce(&mut AppWindow, bool) + Send + 'static) {
        let Some(op) = op else { return };
        self.active_file_ops += 1;
        let main_hwnd = self.hwnd.0 as isize;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            unsafe { let _ = windows::Win32::System::Ole::OleInitialize(None); }
            let out = file_ops::execute(HWND(main_hwnd as *mut _), &op);
            file_ops::record(&out);
            post_ui_callback(main_hwnd, &tx, move || {
                // 表示中も一覧の描画や通知を処理できるよう、APP の借用の外で出す
                file_ops::show_error(HWND(main_hwnd as *mut _), &out);
                with_app(|a| {
                    if !a.close_when_ops_done {
                        after(a, out.ok);
                    }
                    a.end_background_op();
                });
            });
            unsafe { windows::Win32::System::Ole::OleUninitialize(); }
        });
    }

    /// 裏の処理が 1 つ終わった。閉じる予約中なら、最後の処理が終わったところで閉じる。
    pub(super) fn end_background_op(&mut self) {
        self.active_file_ops = self.active_file_ops.saturating_sub(1);
        if self.close_when_ops_done && self.active_file_ops == 0 {
            unsafe { let _ = DestroyWindow(self.hwnd); }
        }
    }

    /// ファイルを dest へコピーまたは移動し、終わったら一覧を更新する。
    pub(super) fn start_transfer(&mut self, files: &[String], dest: &str, is_move: bool) {
        if crate::remote::is_remote(dest) || files.iter().any(|f| crate::remote::is_remote(f)) {
            self.start_remote_transfer(files.to_vec(), dest.to_string(), is_move, |_, _| {});
            return;
        }
        let op = if is_move { file_ops::plan_move(files, dest) } else { file_ops::plan_copy(files, dest) };
        self.start_file_op(op, |a, ok| if ok { a.reload_visible_panes(); });
    }

    pub(super) fn copy_or_cut(&mut self, idx: usize, cut: bool) {
        if self.groups[idx].pane.in_remote() {
            self.copy_or_cut_remote(idx, cut);
            return;
        }
        self.stop_clipboard_fetch();
        let pane = &self.groups[idx].pane;
        if pane.in_zip() {
            if cut || pane.selected_entries().is_empty() {
                return;
            }
            let seq = file_ops::clipboard_sequence();
            self.extract_selection(idx, move |hwnd, paths| {
                // 展開中に別のものがコピーされていたら、そちらを残す
                if file_ops::clipboard_sequence() == seq {
                    file_ops::set_clipboard_files(hwnd, &paths, false);
                }
            });
            return;
        }
        let paths = pane.selected_file_paths();
        if !paths.is_empty() {
            file_ops::set_clipboard_files(self.hwnd, &paths, cut);
            self.refresh_cut_paths();
        }
    }

    pub(super) fn paste_into(&mut self, idx: usize) {
        let Some(dest) = self.groups[idx].pane.writable_folder().map(|s| s.to_string()) else { return };
        let seq = file_ops::clipboard_sequence();
        let Some((files, cut)) = file_ops::get_clipboard_files(self.hwnd) else { return };
        if files.is_empty() {
            return;
        }
        let done = move |a: &mut AppWindow, ok: bool| {
            if ok && cut {
                file_ops::clear_clipboard_if_unchanged(a.hwnd, seq);
            }
            a.refresh_cut_paths();
        };
        if crate::remote::is_remote(&dest) || files.iter().any(|f| crate::remote::is_remote(f)) {
            // MyFiler の中へ貼り付けるなら、ほかのアプリ用に取り出すのは無駄になる
            self.stop_clipboard_fetch();
            self.start_remote_transfer(files, dest, cut, done);
            return;
        }
        let op = if cut { file_ops::plan_move(&files, &dest) } else { file_ops::plan_copy(&files, &dest) };
        self.start_file_op(op, move |a, ok| {
            done(a, ok);
            a.reload_visible_panes();
        });
    }

    pub(super) fn delete_selected(&mut self, idx: usize, permanent: bool) {
        if self.groups[idx].pane.in_remote() {
            self.delete_remote(idx, permanent);
            return;
        }
        if self.groups[idx].pane.in_zip() {
            return;
        }
        let paths = self.groups[idx].pane.selected_file_paths();
        if paths.is_empty() {
            return;
        }
        let op = file_ops::plan_delete(&paths, permanent);
        self.start_file_op(op, |a, ok| if ok { a.reload_visible_panes(); });
    }

    pub(super) fn create_new_folder(&mut self, idx: usize) {
        let Some(dir) = self.groups[idx].pane.writable_folder().map(|s| s.to_string()) else { return };
        if crate::remote::is_remote(&dir) {
            self.create_remote(idx, true);
            return;
        }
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

    /// 選択項目（なければ現在のフォルダー）のパス。
    fn paths_to_copy(&self, idx: usize) -> Vec<String> {
        let pane = &self.groups[idx].pane;
        let sel = pane.selected_entries();
        if !sel.is_empty() {
            sel.into_iter().map(|e| e.full_path()).collect()
        } else if !pane.current_path.is_empty() {
            vec![pane.current_path.clone()]
        } else {
            Vec::new()
        }
    }

    pub(super) fn copy_paths(&self, idx: usize) {
        let paths = self.paths_to_copy(idx);
        if paths.is_empty() {
            return;
        }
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
        let paths = self.paths_to_copy(idx);
        if paths.is_empty() {
            return;
        }
        let mut lines = Vec::with_capacity(paths.len());
        let mut wsl_paths = Vec::with_capacity(paths.len());
        for p in &paths {
            match external_apps::to_wsl_path(p) {
                Some(w) => {
                    lines.push(quote_for_shell(&w));
                    wsl_paths.push(w);
                }
                None => {
                    self.post_msg_box(format!("WSL 形式に変換できません:\n{}", p), "MyFiler", MB_OK | MB_ICONWARNING);
                    return;
                }
            }
        }
        let ok = file_ops::set_clipboard_text(self.hwnd, &lines.join("\n"));
        self.notify_copied(idx, ok, "WSL 形式のパスをコピーしました", &wsl_paths);
    }

    pub(super) fn show_selected_properties(&self, idx: usize) {
        if self.groups[idx].pane.in_remote() {
            return;
        }
        let target = self.groups[idx]
            .pane
            .selected_entries()
            .first()
            .map(|e| e.full_path())
            .unwrap_or_else(|| self.groups[idx].pane.current_path.clone());
        if !target.is_empty() {
            let main_hwnd = self.hwnd.0 as isize;
            post_ui_callback(main_hwnd, &self.tx, move || file_ops::show_properties(HWND(main_hwnd as *mut _), &target));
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
                    if e.is_dir && let Some(&sz) = sizes.get(&e.full_path()) {
                        e.set_computed_folder_size(sz);
                    }
                }
                if p.sort_col == crate::entry::COL_SIZE {
                    p.sorted_state = None;
                    p.refresh_view_in_place();
                }
                p.folder_size_status = Some(format!("合計サイズ: {}", format_size(grand)));
                p.update_status();
                unsafe { let _ = InvalidateRect(p.list, None, false); }
            });
        });
    }

    /// 切り取り中のファイルを別スレッドで読み取り、両ペインの表示に反映する。
    /// クリップボードの読み取りはコピー元の応答待ちで数秒止まることがあるため UI スレッドでは行わない。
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
