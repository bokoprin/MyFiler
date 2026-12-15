use super::*;

impl AppWindow {
    pub(super) fn execute_shortcut_id(&mut self, id: &str) -> bool {
        let idx = self.active_group;
        match id {
            "ZoomIn" => self.apply_zoom(self.settings.content_zoom_percent + self.settings.zoom_step),
            "ZoomOut" => self.apply_zoom(self.settings.content_zoom_percent - self.settings.zoom_step),
            "ZoomReset" => self.apply_zoom(100),
            "Undo" => self.do_undo(),
            "NewWindow" => {
                let p = self.active_pane().current_path.clone();
                let target = if p.is_empty() { FilePane::home_dir() } else { p };
                self.open_new_window(&target);
            }
            "NewTab" => {
                let p = self.active_pane().current_path.clone();
                let target = if p.is_empty() { FilePane::home_dir() } else { p };
                let (sc, sa) = (self.active_pane().sort_col, self.active_pane().sort_asc);
                self.groups[idx].add_tab(target.clone(), true, sc, sa);
                self.activate_tab(idx);
                self.groups[idx].pane.focus_list();
            }
            "CloseTab" => {
                let sel = self.groups[idx].selected;
                if idx == 1 && self.settings.dual_pane && self.groups[1].tabs.len() <= 1 {
                    // 右（下）の最後のタブなら、2画面表示の切り替えと同じく1画面にする
                    self.toggle_dual_pane();
                } else if self.groups[idx].tabs.len() <= 1 {
                    // 閉じるタブが最後の1つなら、メニューの「終了」と同じくウィンドウを閉じる
                    unsafe { let _ = PostMessageW(self.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)); }
                } else if self.groups[idx].close_tab(sel) {
                    self.activate_tab(idx);
                    self.groups[idx].pane.focus_list();
                }
            }
            "NextTab" => {
                let n = self.groups[idx].tabs.len();
                if n > 1 {
                    let next = (self.groups[idx].selected + 1) % n;
                    self.switch_tab(idx, next);
                    self.groups[idx].pane.focus_list();
                }
            }
            "PreviousTab" => {
                let n = self.groups[idx].tabs.len();
                if n > 1 {
                    let prev = (self.groups[idx].selected + n - 1) % n;
                    self.switch_tab(idx, prev);
                    self.groups[idx].pane.focus_list();
                }
            }
            "ReopenTab" => {
                if let Some(p) = self.groups[idx].closed_paths.pop() {
                    let (sc, sa) = (self.active_pane().sort_col, self.active_pane().sort_asc);
                    self.groups[idx].add_tab(p, true, sc, sa);
                    self.activate_tab(idx);
                    self.groups[idx].pane.focus_list();
                }
            }
            "OtherPane" => {
                if !self.settings.dual_pane { return false; }
                let other = 1 - idx;
                self.set_active_group(other);
                self.groups[other].pane.focus_list();
            }
            "DualPane" => self.toggle_dual_pane(),
            "Horizontal" => self.toggle_horizontal(),
            "Tree" => self.toggle_tree(),
            "Hidden" => self.toggle_hidden(),
            "Favorite" => {
                let p = self.active_pane().current_path.clone();
                self.add_favorite(&p);
            }
            "Help" => {
                let main_hwnd = self.hwnd.0 as isize;
                let tx = self.tx.clone();
                let settings = self.settings.clone();
                post_ui_callback(main_hwnd, &tx, move || {
                    dialogs::show_help_dialog(HWND(main_hwnd as *mut _), &settings);
                });
            }
            "Everything" => self.open_external_app("Everything"),
            "OpenNeovim" => self.open_external_app("Neovim"),
            "OpenTerminal" => self.open_external_app("Terminal"),
            "OpenWsl" => self.open_external_app("WSL"),
            "Back" => self.go_back(idx),
            "Forward" => self.go_forward(idx),
            "Up" | "UpList" => self.go_up(idx),
            "Refresh" => self.reload_pane(idx),
            "Address" => self.groups[idx].pane.begin_address_edit(),
            "Filter" => {
                let ed = self.groups[idx].pane.txt_filter;
                unsafe {
                    let _ = SetFocus(ed);
                    SendMessageW(ed, EM_SETSEL, WPARAM(0), LPARAM(-1));
                }
            }
            "Rename" => {
                let main_hwnd = self.hwnd.0 as isize;
                let tx = self.tx.clone();
                post_ui_callback(main_hwnd, &tx, move || begin_rename_detached(idx));
            }
            "Delete" => self.delete_selected(idx, false),
            "DeletePermanently" => self.delete_selected(idx, true),
            "Copy" => self.copy_or_cut(idx, false),
            "Cut" => self.copy_or_cut(idx, true),
            "Paste" => self.paste_into(idx),
            "SelectAll" => self.groups[idx].pane.set_item_state(-1, LVIS_SELECTED.0, LVIS_SELECTED.0),
            "NewFolder" => self.create_new_folder(idx),
            "CopyPaths" => self.copy_paths(idx),
            "CopyWslPaths" => self.copy_wsl_paths(idx),
            "Properties" => self.show_selected_properties(idx),
            _ => return false,
        }
        true
    }
}

// ---------- キーボード・ホイール・マウス前処理 ----------

pub(super) fn current_modifiers() -> i32 {
    let mut m = 0i32;
    unsafe {
        if (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 { m |= MOD_CONTROL; }
        if (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 { m |= MOD_SHIFT; }
        if (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 { m |= MOD_ALT; }
    }
    m
}

pub(super) fn handle_pre_translate_message(msg: &MSG) -> bool {
    match msg.message {
        WM_LBUTTONDOWN => {
            return with_app(|a| {
                let pt = POINT { x: msg.pt.x, y: msg.pt.y };
                for g in 0..2 {
                    if msg.hwnd == a.groups[g].tabs_hwnd {
                        a.groups[g].dragging_tab = a.groups[g].hit_test_screen(pt);
                        return false;
                    }
                }
                false
            })
            .unwrap_or(false);
        }
        WM_MOUSEMOVE => {
            return with_app(|a| {
                let pt = POINT { x: msg.pt.x, y: msg.pt.y };
                for g in 0..2 {
                    if msg.hwnd == a.groups[g].tabs_hwnd
                        && let Some(from) = a.groups[g].dragging_tab
                    {
                        if (msg.wParam.0 & 1) == 0 {
                            a.groups[g].dragging_tab = None;
                        } else if let Some(to) = a.groups[g].hit_test_screen(pt)
                            && to != from
                        {
                            a.groups[g].move_tab(from, to);
                            a.groups[g].dragging_tab = Some(to);
                        }
                        return false;
                    }
                }
                false
            })
            .unwrap_or(false);
        }
        WM_LBUTTONUP => {
            return with_app(|a| {
                for g in 0..2 {
                    a.groups[g].dragging_tab = None;
                }
                false
            })
            .unwrap_or(false);
        }
        WM_MBUTTONUP => {
            return with_app(|a| {
                let pt = POINT { x: msg.pt.x, y: msg.pt.y };
                // タブ見出し中クリック → 閉じる
                for g in 0..2 {
                    if msg.hwnd == a.groups[g].tabs_hwnd {
                        if let Some(ti) = a.groups[g].hit_test_screen(pt) {
                            if a.groups[g].close_tab(ti) {
                                a.activate_tab(g);
                            }
                            return true;
                        }
                    }
                    // フォルダー中クリック → 新しいタブ
                    if msg.hwnd == a.groups[g].pane.list {
                        if let Some(vi) = a.groups[g].pane.hit_test_screen(pt) {
                            let e = &a.groups[g].pane.all_entries[a.groups[g].pane.view[vi]];
                            if e.can_navigate() {
                                let p = e.full_path();
                                let (sc, sa) = (a.groups[g].pane.sort_col, a.groups[g].pane.sort_asc);
                                a.groups[g].add_tab(p, false, sc, sa);
                                return true;
                            }
                        }
                    }
                }
                // ツリー中クリック → 新しいタブ
                if msg.hwnd == a.tree.hwnd {
                    let h = a.tree.hit_test_screen(pt);
                    if let Some(p) = a.tree.node_path(h) {
                        let g = a.active_group;
                        let (sc, sa) = (a.groups[g].pane.sort_col, a.groups[g].pane.sort_asc);
                        a.groups[g].add_tab(p, false, sc, sa);
                        return true;
                    }
                }
                false
            })
            .unwrap_or(false);
        }
        WM_RBUTTONUP => {
            let pt = POINT { x: msg.pt.x, y: msg.pt.y };
            let hit = with_app(|a| {
                for g in 0..2 {
                    if msg.hwnd == a.groups[g].tabs_hwnd {
                        if let Some(ti) = a.groups[g].hit_test_screen(pt) {
                            let (can_close, can_reopen) = a.groups[g].tab_menu_flags();
                            return Some((a.hwnd, g, ti, can_close, can_reopen));
                        }
                    }
                }
                None
            })
            .flatten();
            if let Some((owner, g, ti, can_close, can_reopen)) = hit {
                if let Some(act) = PaneGroup::show_tab_context_menu_flags(owner, ti, pt, can_close, can_reopen) {
                    with_app(|a| match act {
                        TabMenuAction::Close(i) => {
                            if a.groups[g].close_tab(i) {
                                a.activate_tab(g);
                            }
                        }
                        TabMenuAction::CloseOthers(keep) => {
                            if keep < a.groups[g].tabs.len() {
                                let current = keep == a.groups[g].selected;
                                let keep_path = a.groups[g].tabs.remove(keep);
                                a.groups[g].tabs = vec![keep_path];
                                a.groups[g].selected = 0;
                                a.groups[g].sync_tab_headers();
                                if !current { a.activate_tab(g); }
                            }
                        }
                        TabMenuAction::Duplicate(i) => {
                            if i < a.groups[g].tabs.len() {
                                let t = &a.groups[g].tabs[i];
                                let (path, col, asc) = (t.path.clone(), t.sort_col, t.sort_asc);
                                a.groups[g].add_tab(path, true, col, asc);
                                a.activate_tab(g);
                            }
                        }
                        TabMenuAction::ReopenClosed => {
                            if let Some(p) = a.groups[g].closed_paths.pop() {
                                let (sc, sa) = (a.groups[g].pane.sort_col, a.groups[g].pane.sort_asc);
                                a.groups[g].add_tab(p, true, sc, sa);
                                a.activate_tab(g);
                            }
                        }
                    });
                }
                return true;
            }
            return false;
        }
        WM_MOUSEWHEEL => {
            let delta = ((msg.wParam.0 >> 16) as u16) as i16;
            let mods = current_modifiers();
            if mods != 0 {
                let key = (if delta > 0 { WHEEL_UP } else { WHEEL_DOWN }) | mods;
                return with_app(|a| {
                    let focused = unsafe { GetFocus() };
                    let list_focused = focused == a.groups[0].pane.list || focused == a.groups[1].pane.list;
                    for def in ALL_SHORTCUTS {
                        if def.list_only && !list_focused { continue; }
                        if shortcuts::keys_for(&a.settings, def).contains(&key) {
                            return a.execute_shortcut_id(def.id);
                        }
                    }
                    false
                })
                .unwrap_or(false);
            }
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = msg.wParam.0 as i32;
            let mods = current_modifiers();
            let key = vk | mods;
            return with_app(|a| {
                let focused = unsafe { GetFocus() };
                // インライン名前編集中はショートカットを横取りしない
                if a.groups[0].pane.renaming_index.is_some() || a.groups[1].pane.renaming_index.is_some() {
                    return false;
                }
                // アドレスバー / 絞り込みバーでの専用キー
                for g in 0..2 {
                    if focused == a.groups[g].pane.txt_address {
                        if vk == VK_RETURN {
                            let txt = get_window_text(a.groups[g].pane.txt_address);
                            a.set_active_group(g);
                            a.navigate_pane(g, &txt, true, None, false);
                            a.groups[g].pane.focus_list();
                            return true;
                        }
                        if vk == 0x1B {
                            a.groups[g].pane.end_address_edit();
                            a.groups[g].pane.focus_list();
                            return true;
                        }
                        return false;
                    }
                    if focused == a.groups[g].pane.txt_filter {
                        if vk == VK_RETURN && !get_window_text(a.groups[g].pane.txt_filter).trim().is_empty() {
                            a.groups[g].pane.filter_dirty_since = None;
                            a.groups[g].pane.incr_search_since = None;
                            a.run_search(g);
                            return true;
                        }
                        if vk == VK_RETURN || vk == VK_DOWN {
                            a.groups[g].pane.filter_dirty_since = None;
                            a.groups[g].pane.rebuild_view(None, 0, false);
                            a.groups[g].pane.focus_list();
                            return true;
                        }
                        if vk == 0x1B {
                            set_window_text(a.groups[g].pane.txt_filter, "");
                            a.groups[g].pane.filter_dirty_since = None;
                            a.groups[g].pane.incr_search_since = None;
                            a.groups[g].pane.rebuild_view(None, 0, false);
                            a.groups[g].pane.focus_list();
                            return true;
                        }
                        return false;
                    }
                }
                let list_focused = focused == a.groups[0].pane.list || focused == a.groups[1].pane.list;
                if list_focused {
                    let g = if focused == a.groups[0].pane.list { 0 } else { 1 };
                    a.set_active_group(g);
                    if vk == VK_RETURN && mods == 0 {
                        a.open_selected(g);
                        return true;
                    }
                    // Esc で選択を解除する（Neovim などを表示中のフォルダー全体で開きたいとき用）。
                    if vk == 0x1B && mods == 0 {
                        a.groups[g].pane.set_item_state(-1, 0, LVIS_SELECTED.0);
                        return true;
                    }
                }
                // メニューズーム (Ctrl+±) → コンテンツズームとしても利便性高く扱う
                let mz = shortcuts::menu_zoom_direction(key);
                if mz != 0 {
                    a.apply_zoom(a.settings.content_zoom_percent + mz * a.settings.zoom_step);
                    return true;
                }
                for def in ALL_SHORTCUTS {
                    if def.list_only && !list_focused { continue; }
                    if shortcuts::keys_for(&a.settings, def).contains(&key) {
                        return a.execute_shortcut_id(def.id);
                    }
                }
                false
            })
            .unwrap_or(false);
        }
        _ => {}
    }
    false
}
