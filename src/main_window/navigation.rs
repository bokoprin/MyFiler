use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Navigation {
    Open,
    Back,
    Forward,
    Reload,
    Automatic,
}

impl Navigation {
    // 読み込みが成功した世代だけが履歴を変更できる。
    fn commit(self, back: &mut Vec<String>, forward: &mut Vec<String>, previous: String) {
        match self {
            Self::Back => {
                back.pop();
                forward.push(previous);
            }
            Self::Forward => {
                forward.pop();
                back.push(previous);
            }
            Self::Open => {
                back.push(previous);
                if back.len() > 100 {
                    back.remove(0);
                }
                forward.clear();
            }
            Self::Reload | Self::Automatic => {}
        }
    }
}

impl AppWindow {
    pub(super) fn navigate_pane(
        &mut self,
        pane_idx: usize,
        raw_path: &str,
        push_history: bool,
        select_name: Option<String>,
        quiet: bool,
    ) {
        self.load_pane(
            pane_idx,
            raw_path,
            if push_history {
                Navigation::Open
            } else {
                Navigation::Reload
            },
            select_name,
            quiet,
        );
    }

    fn load_pane(
        &mut self,
        pane_idx: usize,
        raw_path: &str,
        mode: Navigation,
        select_name: Option<String>,
        quiet: bool,
    ) {
        let auto = mode == Navigation::Automatic;
        let normalized = if auto {
            raw_path.to_owned()
        } else {
            FilePane::normalize_input_path(raw_path)
        };
        let pane = &mut self.groups[pane_idx].pane;
        if let Some(c) = pane.load_cancel.take() {
            c.store(true, Ordering::Relaxed);
        }
        pane.nav_version = pane.nav_version.wrapping_add(1);
        let ver = pane.nav_version;
        let prev = pane.current_path.clone();
        let show_hidden = pane.show_hidden;
        let sort_col = pane.sort_col;
        let sort_asc = pane.sort_asc;
        let cancel = Arc::new(AtomicBool::new(false));
        pane.load_cancel = Some(Arc::clone(&cancel));
        if !auto {
            set_window_text(pane.lbl_status, "読み込み中...");
        }

        let target = normalized.clone();
        let main_hwnd = self.hwnd.0 as isize;
        let tx = self.tx.clone();
        crate::io_pool::spawn(move || {
            let mut target = target;
            let mut opened = None;
            if crate::remote::is_remote(&target) {
                match crate::remote::open(&target, show_hidden, &cancel) {
                    Ok(crate::remote::Opened::File(dir, fname)) => {
                        if cancel.load(Ordering::Relaxed) {
                            return;
                        }
                        post_ui_callback(main_hwnd, &tx, move || {
                            with_app(|app| {
                                if app.groups[pane_idx].pane.nav_version == ver {
                                    app.load_pane(pane_idx, &dir, mode, Some(fname), quiet);
                                }
                            });
                        });
                        return;
                    }
                    Ok(crate::remote::Opened::Folder(path, entries)) => {
                        let host = crate::remote::split(&path).map(|(h, _)| h.to_string());
                        target = path;
                        opened = Some(Ok((entries, host, None)));
                    }
                    Err(e) => opened = Some(Err(e)),
                }
            }
            let is_computer = computer::is_computer_path(Some(&target));
            let exists = opened.is_none() && !is_computer && Path::new(&target).exists();
            if opened.is_none() && !is_computer && !exists && zip_support::try_split(&target).is_none() {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                post_ui_callback(main_hwnd, &tx, move || {
                    with_app(|app| app.navigate_failed(pane_idx, ver, &target, quiet));
                });
                return;
            }
            // ファイル指定なら親フォルダーを開いてそのファイルを選択
            if !auto && exists && Path::new(&target).is_file() && !zip_support::is_archive(&target)
            {
                if let Some(dir) = parent_dir(&target) {
                    let fname = file_name(&target).to_string();
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    post_ui_callback(main_hwnd, &tx, move || {
                        with_app(|app| {
                            if app.groups[pane_idx].pane.nav_version == ver {
                                app.load_pane(pane_idx, &dir, mode, Some(fname), quiet);
                            }
                        });
                    });
                    return;
                }
            }
            let mut res = opened.unwrap_or_else(|| load_entries_sync_or_zip(&target, show_hidden, &cancel));
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            // UI スレッドを止めないよう、並べ替えもここで済ませる
            let pre_sorted = res
                .as_mut()
                .ok()
                .map(|(entries, _, _)| ((sort_col, sort_asc), sort_entries(entries, sort_col, sort_asc)));
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            post_ui_callback(main_hwnd, &tx, move || {
                with_app(|app| {
                    app.finish_load(
                        pane_idx,
                        ver,
                        target,
                        prev,
                        mode,
                        select_name,
                        quiet,
                        res,
                        pre_sorted,
                    );
                });
            });
        });
    }

    /// 開こうとした場所が見つからなかったとき（読み込みスレッドでの存在確認の結果）。
    fn navigate_failed(
        &mut self,
        pane_idx: usize,
        ver: u64,
        target: &str,
        quiet: bool,
    ) {
        let pane = &mut self.groups[pane_idx].pane;
        if pane.nav_version != ver {
            return;
        }
        pane.load_cancel = None;
        if let Some(w) = &mut pane.watcher {
            w.rescan();
        }
        pane.update_status();
        if !quiet {
            self.post_msg_box(
                format!("開けません:\n{}", target),
                "MyFiler",
                MB_OK | MB_ICONWARNING,
            );
        } else if self.startup_path.as_deref() == Some(target)
            && pane.current_path.is_empty()
        {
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
        mode: Navigation,
        select_name: Option<String>,
        quiet: bool,
        res: crate::file_pane::LoadedEntries,
        pre_sorted: Option<((usize, bool), u64)>,
    ) {
        let auto = mode == Navigation::Automatic;
        let pane = &mut self.groups[pane_idx].pane;
        if pane.nav_version != ver {
            return;
        }
        pane.load_cancel = None;
        if pane.renaming.is_some() {
            if auto || path_equals(&pane.current_path, &target) {
                pane.reload_pending = true;
                return;
            }
            pane.discard_rename();
        }
        match res {
            Ok((mut entries, zip_file, watch)) => {
                pane.watcher = if pane.visible { watch } else { None };

                let was_search = pane.search.is_some();
                pane.end_search();
                let changed = was_search || !path_equals(&pane.current_path, &target);
                let deferred = pane.deferred_view.take();
                let selection = (!changed && select_name.is_none() && deferred.is_none())
                    .then(|| (pane.selected_keys(), pane.focus_key()));
                if changed && !prev.is_empty() && !path_equals(&prev, &target) {
                    mode.commit(&mut pane.back_stack, &mut pane.forward_stack, prev);
                }
                if !changed && zip_file.is_none() {
                    crate::directory_update::preserve_sizes(&pane.all_entries, &mut entries);
                }
                pane.current_path = target.clone();
                pane.zip_file = zip_file;
                pane.all_entries = entries;
                pane.reload_pending = false;
                pane.rebuild_pending = false;
                pane.sorted_state = None;
                if let Some((order, types_version)) = pre_sorted
                    && (changed || order.0 != crate::entry::COL_SIZE)
                {
                    pane.sorted_state = Some(order);
                    pane.types_version = types_version;
                }
                if changed || pane.folder_size_cancel.is_none() {
                    pane.folder_size_status = None;
                }
                pane.overlay_token = pane.overlay_token.wrapping_add(1);
                pane.overlay_gen
                    .store(pane.overlay_token, Ordering::Relaxed);
                pane.overlays.clear();
                pane.any_overlay = false;
                if changed {
                    pane.drive_space_text.clear();
                    pane.suppress_filter = true;
                    set_window_text(pane.txt_filter, "");
                    pane.suppress_filter = false;
                    if let Some(c) = pane.folder_size_cancel.take() {
                        c.store(true, Ordering::Relaxed);
                    }
                }
                if let Some((keys, focus)) = selection {
                    pane.refresh_view(&keys, focus.as_deref());
                    pane.update_buttons();
                } else if let Some(view) = deferred.filter(|_| !changed && select_name.is_none()) {
                    pane.restore_deferred_view(view);
                    pane.update_buttons();
                } else {
                    pane.set_address(&target);
                    let sel_keys = select_name.map(|n| vec![n]);
                    pane.rebuild_view(sel_keys.as_deref(), 0, changed);
                    pane.update_buttons();
                }

                self.refresh_details(pane_idx, !changed && !auto, false);
                if auto {
                    return;
                }
                self.groups[pane_idx].update_current_tab_title();
                if pane_idx == self.active_group {
                    self.update_title();
                    self.sync_tree();
                }
            }
            Err(err) => {
                if let Some(w) = &mut pane.watcher {
                    w.rescan();
                }
                pane.update_status();
                if !quiet {
                    self.post_msg_box(
                        format!("開けません:\n{}\n\n{}", target, err),
                        "MyFiler",
                        MB_OK | MB_ICONWARNING,
                    );
                } else if crate::remote::is_remote(&target) {
                    // 更新やタブの復元では確認画面を出さず、古い一覧だと分かるようにする
                    set_window_text(pane.lbl_status, "サーバーから読み込めませんでした（F5 で再試行）");
                }
            }
        }
    }

    fn refresh_details(&mut self, p_idx: usize, force: bool, missing_only: bool) {
        let pane = &mut self.groups[p_idx].pane;
        // 空き容量取得
        let tx_s = self.tx.clone();
        pane.refresh_drive_space(force, &tx_s, move |sver, desc| {
            with_app(|a| {
                let p = &mut a.groups[p_idx].pane;
                if p.drive_space_version == sver && p.drive_space_text != desc {
                    p.drive_space_text = desc;
                    p.update_status();
                }
            });
        });

        // オーバーレイ取得
        let show_ov = self.settings.show_overlays;
        let tx_o = self.tx.clone();
        pane.refresh_overlays_filtered(show_ov, missing_only, &tx_o, move |tok, list| {
            with_app(|a| a.groups[p_idx].pane.apply_overlays(tok, list));
        });
    }

    pub(super) fn reload_pane(&mut self, pane_idx: usize) {
        let pane = &mut self.groups[pane_idx].pane;
        if pane.current_path.is_empty() {
            return;
        }
        if pane.renaming.is_some() {
            pane.reload_pending = true;
            return;
        }
        if let Some(info) = pane.search.clone() {
            self.start_search(pane_idx, SearchInfo::new(info.root, info.query, info.opts));
            return;
        }
        let path = pane.current_path.clone();
        self.navigate_pane(pane_idx, &path, false, None, true);
    }

    pub(super) fn reload_visible_panes(&mut self) {
        self.reload_pane(0);
        if self.settings.dual_pane {
            self.reload_pane(1);
        }
    }

    pub(super) fn go_back(&mut self, pane_idx: usize) {
        if let Some(path) = self.groups[pane_idx].pane.back_stack.last().cloned() {
            self.load_pane(pane_idx, &path, Navigation::Back, None, false);
        }
    }

    pub(super) fn go_forward(&mut self, pane_idx: usize) {
        if let Some(path) = self.groups[pane_idx].pane.forward_stack.last().cloned() {
            self.load_pane(pane_idx, &path, Navigation::Forward, None, false);
        }
    }

    pub(super) fn go_up(&mut self, pane_idx: usize) {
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

    pub(super) fn poll_directory(&mut self, idx: usize, now: u64) {
        use crate::directory_watch::Changes;
        let pane = &mut self.groups[idx].pane;
        if !pane.visible || pane.load_cancel.is_some() || pane.renaming.is_some() {
            return;
        }
        let Some(changes) = pane.watcher.as_mut().and_then(|w| w.poll(now)) else {
            return;
        };
        let path = pane.current_path.clone();
        let Changes::Names(names) = changes else {
            self.load_pane(idx, &path, Navigation::Automatic, None, true);
            return;
        };
        let hidden = pane.show_hidden;
        let ver = pane.nav_version;
        let cancel = Arc::new(AtomicBool::new(false));
        pane.load_cancel = Some(cancel.clone());
        let tx = self.tx.clone();
        let hwnd = self.hwnd.0 as isize;
        crate::io_pool::spawn(move || {
            let delta = crate::directory_update::read(&path, names, hidden, &cancel);
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            post_ui_callback(hwnd, &tx, move || {
                with_app(|app| {
                    let pane = &mut app.groups[idx].pane;
                    if pane.nav_version != ver {
                        return;
                    }
                    pane.load_cancel = None;
                    if pane.renaming.is_some() || delta.is_none() {
                        if let Some(w) = &mut pane.watcher {
                            w.rescan();
                        }
                        return;
                    }
                    if let Some(delta) = delta {
                        pane.apply_delta(delta);
                        app.refresh_details(idx, false, true);
                    }
                });
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::Navigation;
    #[test]
    fn successful_transitions_move_one_history_item() {
        let mut back = vec!["parent".to_owned()];
        let mut forward = Vec::new();
        Navigation::Automatic.commit(&mut back, &mut forward, "child".into());
        assert_eq!(back, ["parent"]);
        Navigation::Back.commit(&mut back, &mut forward, "child".into());
        assert_eq!(forward, ["child"]);
        assert!(back.is_empty());
        Navigation::Forward.commit(&mut back, &mut forward, "parent".into());
        assert_eq!(back, ["parent"]);
        assert!(forward.is_empty());
    }
}
