use super::*;

// ---------- ドロップ先 ----------

impl AppWindow {
    /// 一覧のその位置に落としたときの宛先（フォルダーの上ならその中、それ以外は表示中のフォルダー）。
    fn list_drop_target(&self, pane_idx: usize, pt: POINT) -> Option<String> {
        let pane = &self.groups[pane_idx].pane;
        if let Some(vi) = pane.hit_test_screen(pt) {
            let e = &pane.all_entries[pane.view[vi]];
            if e.is_dir && e.location_path.is_none() && !pane.in_zip() {
                return Some(e.full_path());
            }
        }
        pane.writable_folder().map(str::to_string)
    }

    fn tree_drop_target(&self, item: isize) -> Option<String> {
        self.tree.node_path(item).filter(|p| !computer::is_computer_path(Some(p)) && !crate::remote::is_remote(p))
    }

    fn tab_drop_target(&self, group_idx: usize, pt: POINT) -> Option<String> {
        let group = &self.groups[group_idx];
        let path = &group.tabs[group.hit_test_screen(pt)?].path;
        let unusable = path.is_empty() || computer::is_computer_path(Some(path)) || crate::remote::is_remote(path) || zip_support::try_split(path).is_some();
        (!unusable).then(|| path.clone())
    }

    /// ドロップ元の OLE 処理が終わってから、コピー・移動を始める。
    fn accept_drop(&self, dest: Option<String>, effect: u32, files: Vec<String>) {
        let Some(dest) = dest else { return };
        post_ui_callback(self.hwnd.0 as isize, &self.tx, move || {
            with_app(|a| a.start_transfer(&files, &dest, effect == DROPEFFECT_MOVE));
        });
    }
}

fn drop_effect(target: Option<String>, key_state: u32, allowed: u32, files: &[String]) -> u32 {
    target.map_or(0, |t| drop_rules::decide(key_state, allowed, files, &t))
}

pub(super) struct ListDropHandler {
    pub(super) pane_idx: usize,
}

impl DropHandler for ListDropHandler {
    fn on_drag_over(&self, pt: POINT, key_state: u32, allowed: u32, files: &[String]) -> u32 {
        with_app(|a| drop_effect(a.list_drop_target(self.pane_idx, pt), key_state, allowed, files)).unwrap_or(0)
    }

    fn on_drag_leave(&self) {}

    fn on_drop(&self, pt: POINT, effect: u32, files: Vec<String>) {
        with_app(|a| a.accept_drop(a.list_drop_target(self.pane_idx, pt), effect, files));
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
            drop_effect(a.tree_drop_target(h), key_state, allowed, files)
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
            a.accept_drop(a.tree_drop_target(h), effect, files);
        });
    }
}

pub(super) struct TabDropHandler {
    pub(super) group_idx: usize,
}

impl DropHandler for TabDropHandler {
    fn on_drag_over(&self, pt: POINT, key_state: u32, allowed: u32, files: &[String]) -> u32 {
        with_app(|a| drop_effect(a.tab_drop_target(self.group_idx, pt), key_state, allowed, files)).unwrap_or(0)
    }

    fn on_drag_leave(&self) {}

    fn on_drop(&self, pt: POINT, effect: u32, files: Vec<String>) {
        with_app(|a| a.accept_drop(a.tab_drop_target(self.group_idx, pt), effect, files));
    }
}

// ---------- アーカイブの中からのドラッグ ----------

pub(super) struct ArchiveDrag {
    pub(super) pane_idx: usize,
    pub(super) archive: String,
    pub(super) inners: Vec<String>,
}

/// ドラッグ用に展開した最後の結果。展開中にボタンを離したときも、もう一度ドラッグすればすぐ始められる。
struct DragCache {
    archive: String,
    stamp: Option<std::time::SystemTime>,
    inners: Vec<String>,
    /// 展開中・失敗なら None
    paths: Option<Vec<String>>,
    started: std::time::Instant,
}

/// サーバー上の変更には気付けないので、ドラッグし直すための短い間だけ前の結果を使う。
const REMOTE_REUSE: std::time::Duration = std::time::Duration::from_secs(120);

thread_local! {
    static DRAG_CACHE: RefCell<Option<DragCache>> = const { RefCell::new(None) };
}

/// アーカイブの項目を別スレッドで展開してからドラッグを始める。
/// 待つ間もメッセージを処理するので画面は固まらない（APP を借用していない状態で呼ぶ）。
pub(super) fn drag_from_archive(drag: ArchiveDrag) {
    let ArchiveDrag { pane_idx, archive, inners } = drag;
    let remote = crate::remote::is_remote(&archive);
    let stamp = std::fs::metadata(&archive).and_then(|m| m.modified()).ok();
    let cached = DRAG_CACHE.with_borrow(|c| {
        c.as_ref()
            .filter(|c| c.archive == archive && c.stamp == stamp && c.inners == inners)
            .filter(|c| !remote || c.started.elapsed() < REMOTE_REUSE)
            .and_then(|c| c.paths.clone())
            .filter(|paths| paths.iter().all(|p| Path::new(p).exists()))
    });
    if let Some(paths) = cached {
        if remote {
            DRAG_CACHE.set(None);
        }
        start_file_drag(&paths);
        return;
    }

    let Some((main_hwnd, tx)) = with_app(|a| {
        set_window_text(a.groups[pane_idx].pane.lbl_status, if remote { "サーバーからコピー中..." } else { "アーカイブを展開中..." });
        (a.hwnd.0 as isize, a.tx.clone())
    }) else {
        return;
    };
    DRAG_CACHE.set(Some(DragCache { archive: archive.clone(), stamp, inners: inners.clone(), paths: None, started: std::time::Instant::now() }));
    let finished = Arc::new(AtomicBool::new(false));
    let released = Arc::new(AtomicBool::new(false));
    let (finished2, released2) = (Arc::clone(&finished), Arc::clone(&released));
    std::thread::spawn(move || {
        let res = zip_support::extract(&archive, &inners, &zip_support::new_temp_dir());
        post_ui_callback(main_hwnd, &tx, move || {
            finished2.store(true, Ordering::Relaxed);
            with_app(|a| a.groups[pane_idx].pane.update_status());
            match res {
                Ok(paths) => {
                    DRAG_CACHE.with_borrow_mut(|c| {
                        if let Some(c) = c.as_mut().filter(|c| c.archive == archive && c.stamp == stamp && c.inners == inners) {
                            c.paths = Some(paths);
                        }
                    });
                    if released2.load(Ordering::Relaxed) {
                        with_app(|a| {
                            let list = a.groups[pane_idx].pane.list;
                            toast::show(a.hwnd, list, a.content_font, ToastKind::Info, if remote { "コピーの準備ができました" } else { "展開が終わりました" }, "もう一度ドラッグしてください");
                        });
                    }
                }
                Err(e) => {
                    let hwnd = HWND(main_hwnd as *mut _);
                    msg_box(hwnd, &format!("{}できませんでした:\n{}", if remote { "コピー" } else { "展開" }, e), "MyFiler", MB_OK | MB_ICONWARNING);
                }
            }
        });
    });

    while !finished.load(Ordering::Relaxed) {
        if !drag_button_down() {
            released.store(true, Ordering::Relaxed);
            return;
        }
        unsafe {
            MsgWaitForMultipleObjects(None, false, 30, QS_ALLINPUT);
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    PostQuitMessage(msg.wParam.0 as i32);
                    return;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
    let paths = DRAG_CACHE.with_borrow(|c| c.as_ref().and_then(|c| c.paths.clone()));
    if let Some(paths) = paths.filter(|_| drag_button_down()) {
        if remote {
            DRAG_CACHE.set(None);
        }
        start_file_drag(&paths);
    }
}

fn drag_button_down() -> bool {
    unsafe {
        let button = if GetSystemMetrics(SM_SWAPBUTTON) != 0 { VK_RBUTTON } else { VK_LBUTTON };
        GetAsyncKeyState(button.0 as i32) < 0
    }
}
