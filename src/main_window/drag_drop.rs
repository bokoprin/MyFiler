use super::*;

// ---------- DropHandler 実装 ----------

pub(super) struct ListDropHandler {
    pub(super) pane_idx: usize,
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

pub(super) struct TreeDropHandler;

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

pub(super) struct TabDropHandler {
    pub(super) group_idx: usize,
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
