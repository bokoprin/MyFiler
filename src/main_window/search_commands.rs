use super::*;

impl AppWindow {
    pub(super) fn search_options(&self) -> SearchOptions {
        SearchOptions {
            case_sensitive: self.settings.search_case_sensitive,
            regex: self.settings.search_regex,
            grep: self.settings.search_grep,
        }
    }

    /// 検索欄の文字で、今のフォルダー以下を探す。結果はもう一方のペインの「検索結果」タブに出す。
    /// 検索結果タブの中で実行したときは、そのタブで探し直す。
    pub(super) fn run_search(&mut self, src: usize) {
        let query = get_window_text(self.groups[src].pane.txt_filter).trim().to_string();
        if query.is_empty() {
            return;
        }
        let opts = self.search_options();
        if let Err(e) = Matcher::new(&query, opts) {
            self.post_msg_box(e, "検索", MB_OK | MB_ICONWARNING);
            return;
        }
        let (root, dst) = if let Some(s) = &self.groups[src].pane.search {
            (s.root.clone(), src)
        } else {
            let p = &self.groups[src].pane;
            if p.current_path.is_empty() || p.in_zip() || computer::is_computer_path(Some(&p.current_path)) {
                self.post_msg_box("この場所の中は検索できません。フォルダーを開いてから検索してください。".into(), "検索", MB_OK | MB_ICONINFORMATION);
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
    pub(super) fn incremental_search(&mut self, src: usize) {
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
    pub(super) fn start_search(&mut self, pane_idx: usize, info: SearchInfo) {
        let matcher = match Matcher::new(&info.query, info.opts) {
            Ok(m) => m,
            Err(e) => {
                self.post_msg_box(e, "検索", MB_OK | MB_ICONWARNING);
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

    /// 検索結果で選んだ項目の場所を、もう一方のペインで開く。
    pub(super) fn open_result_location(&mut self, idx: usize) {
        let Some(e) = self.groups[idx].pane.selected_entries().first().map(|e| (*e).clone()) else { return };
        let dst = if self.settings.dual_pane { 1 - idx } else { idx };
        self.navigate_pane(dst, &e.parent_path, true, Some(e.name.clone()), false);
        self.set_active_group(dst);
        self.groups[dst].pane.focus_list();
    }
}
