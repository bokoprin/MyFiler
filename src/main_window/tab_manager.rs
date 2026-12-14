use super::*;

impl AppWindow {
    pub(super) fn restore_group2(&mut self) {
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
            vec![PaneState {
                path: Some(home.clone()),
                sort_column: 0,
                sort_ascending: true,
            }]
        };
        let idx2 = self.settings.tab_index2.max(0) as usize;
        self.groups[1].restore_tabs(&tabs2, idx2, &home);
    }

    /// 選んでいるタブの中身を表示する（検索結果タブなら、残っている結果を出すか検索し直す）。
    pub(super) fn show_selected_tab(&mut self, group_idx: usize) {
        let g = &mut self.groups[group_idx];
        let Some(session) = g.tabs.get_mut(g.selected) else {
            return;
        };
        let cached = session.entries.is_some();
        g.pane.apply_session_immediate(session);
        if let Some(info) = session.search.clone() {
            if !cached || !info.complete {
                self.start_search(group_idx, SearchInfo::new(info.root, info.query, info.opts));
            } else {
                g.pane.update_status();
            }
            return;
        }
        let path = session.path.clone();
        self.navigate_pane(group_idx, &path, false, None, true);
    }

    pub(super) fn switch_tab(&mut self, group_idx: usize, new_tab: usize) {
        if new_tab >= self.groups[group_idx].tabs.len() {
            return;
        }
        // 追加・削除で選択済みの場合、旧ペインを新しいタブに保存しない。
        if self.groups[group_idx].selected == new_tab {
            return;
        }
        self.groups[group_idx].save_current_tab();
        self.groups[group_idx].selected = new_tab;
        self.activate_tab(group_idx);
    }

    pub(super) fn activate_tab(&mut self, group_idx: usize) {
        let new_tab = self.groups[group_idx].selected;
        unsafe {
            SendMessageW(
                self.groups[group_idx].tabs_hwnd,
                TCM_SETCURSEL,
                WPARAM(new_tab),
                LPARAM(0),
            );
            let _ = InvalidateRect(self.groups[group_idx].tabs_hwnd, None, false);
        }
        self.show_selected_tab(group_idx);
        if group_idx == self.active_group {
            self.update_title();
            self.sync_tree();
        }
    }
}
