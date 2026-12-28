use super::*;
use crate::remote::ops::{self, Conflict, Ctx};
use crate::remote::{self, edit, is_remote, split, Progress};
use crate::undo_history::RemoteSteps;

/// サーバー上の項目（`ssh://接続先/…`）を接続先とサーバー上のパスに分ける。
fn split_all(paths: &[String]) -> Result<(String, Vec<String>), String> {
    let host = paths.first().and_then(|p| split(p)).map(|(h, _)| h.to_string()).ok_or("SSH のパスではありません")?;
    let inners: Option<Vec<String>> = paths.iter().map(|p| split(p).filter(|(h, _)| *h == host).map(|(_, i)| i.to_string())).collect();
    Ok((host, inners.ok_or("複数の接続先の項目を同時には扱えません")?))
}

fn host_name(host: &str) -> &str {
    host.strip_prefix(remote::SCHEME).unwrap_or(host)
}

/// 名前を数件だけ並べた文章。
fn name_list(paths: &[String]) -> String {
    const SHOWN: usize = 8;
    let mut out: Vec<String> = paths.iter().take(SHOWN).map(|p| format!("・{}", file_name(p))).collect();
    if paths.len() > SHOWN {
        out.push(format!("ほか {} 件", paths.len() - SHOWN));
    }
    out.join("\n")
}

/// 確認画面を出す間は進み具合の画面を出さない。
fn confirm_in(ctx: &Ctx, owner: HWND, text: &str, title: &str) -> bool {
    ctx.progress.asking.store(true, Ordering::Relaxed);
    let yes = file_ops::confirm(owner, text, title);
    ctx.progress.asking.store(false, Ordering::Relaxed);
    yes
}

impl AppWindow {
    /// SSH 接続先への操作を別スレッドで行う。元に戻す記録・エラー表示・一覧の更新もここでまとめて行い、
    /// 終わったら UI スレッドで `after`（失敗・中止なら None）を呼ぶ。
    fn start_remote_op<T: Send + 'static>(
        &mut self,
        label: &'static str,
        host: String,
        work: impl FnOnce(&mut Ctx, HWND) -> Result<T, String> + Send + 'static,
        after: impl FnOnce(&mut AppWindow, Option<T>) + Send + 'static,
    ) {
        self.active_file_ops += 1;
        let main_hwnd = self.hwnd.0 as isize;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            unsafe { let _ = windows::Win32::System::Ole::OleInitialize(None); }
            let hwnd = HWND(main_hwnd as *mut _);
            let progress = Arc::new(Progress::default());
            let dialog = crate::progress_dialog::start(main_hwnd, &format!("{} - {}", label, host_name(&host)), &progress);
            let mut ask = |c: &Conflict| dialogs::ask_overwrite(hwnd, c);
            let mut ctx = Ctx::new(progress, &mut ask);
            let res = work(&mut ctx, hwnd);
            drop(dialog);
            if ctx.irreversible {
                undo_history::barrier("サーバー上での上書き・削除など");
            } else {
                undo_history::record_remote(RemoteSteps { label: format!("{}（{}）", label, host_name(&host)), host, steps: std::mem::take(&mut ctx.steps) });
            }
            let omitted = std::mem::take(&mut ctx.omitted);
            post_ui_callback(main_hwnd, &tx, move || {
                let hwnd = HWND(main_hwnd as *mut _);
                // 表示中も一覧の描画や通知を処理できるよう、APP の借用の外で出す
                let value = match res {
                    Ok(v) => Some(v),
                    Err(e) => {
                        if e != remote::CANCELLED {
                            log_error(&format!("Remote {}: {}", label, e));
                            msg_box(hwnd, &format!("「{}」に失敗しました。\n\n{}", label, e), "MyFiler", MB_OK | MB_ICONWARNING);
                        }
                        None
                    }
                };
                if !omitted.is_empty() {
                    msg_box(hwnd, &format!("次の項目は扱えないため省きました（フォルダーを指すリンクなど）:\n{}", name_list(&omitted)), "MyFiler", MB_OK | MB_ICONWARNING);
                }
                with_app(|a| {
                    if !a.close_when_ops_done {
                        a.reload_visible_panes();
                        after(a, value);
                    }
                    a.end_background_op();
                });
            });
            unsafe { windows::Win32::System::Ole::OleUninitialize(); }
        });
    }

    fn remote_toast(&self, title: &str, detail: &str) {
        let list = self.active_pane().list;
        toast::show(self.hwnd, list, self.content_font, ToastKind::Info, title, detail);
    }

    /// 少なくとも一方が SSH 接続先のコピー・移動。
    pub(super) fn start_remote_transfer(
        &mut self,
        files: Vec<String>,
        dest: String,
        is_move: bool,
        after: impl FnOnce(&mut AppWindow, bool) + Send + 'static,
    ) {
        let label = if is_move { "移動" } else { "コピー" };
        let host = match split(&dest).or_else(|| files.first().and_then(|f| split(f))) {
            Some((h, _)) => h.to_string(),
            None => return,
        };
        self.start_remote_op(
            label,
            host,
            move |ctx, hwnd| match (files.iter().any(|f| is_remote(f)), split(&dest)) {
                (false, Some((host, inner))) => upload(ctx, hwnd, host, inner, &files, is_move),
                (true, Some((host, inner))) => {
                    let (from, inners) = split_all(&files)?;
                    if from == host {
                        return ops::transfer(host, &inners, inner, is_move, ctx);
                    }
                    // 別のサーバーへは PC を経由する。移動なら、元はごみ箱に残す
                    let temp = zip_support::new_temp_dir();
                    let res = remote::download_with(&from, &inners, &temp, &ctx.progress).and_then(|tops| {
                        ctx.progress.done.store(0, Ordering::Relaxed);
                        ops::upload(host, &tops, inner, ctx)
                    });
                    let _ = std::fs::remove_dir_all(&temp);
                    res?;
                    if is_move && ctx.skipped == 0 {
                        trash_sources(ctx, &from, &inners)?;
                    }
                    Ok(())
                }
                _ => download_into(ctx, hwnd, &files, &dest, is_move),
            },
            |a, done| after(a, done.is_some()),
        );
    }

    /// Ctrl+C / Ctrl+X。MyFiler の中ではすぐ貼り付けられ、コピーなら裏で PC にも取り出して
    /// エクスプローラーなどにも貼り付けられるようにする。
    pub(super) fn copy_or_cut_remote(&mut self, idx: usize, cut: bool) {
        let paths = self.groups[idx].pane.selected_file_paths();
        let Ok((host, inners)) = split_all(&paths) else { return };
        if !file_ops::set_clipboard_remote(self.hwnd, &paths, &[], cut) {
            return;
        }
        self.stop_clipboard_fetch();
        self.refresh_cut_paths();
        if cut {
            return;
        }
        let progress = Arc::new(Progress::default());
        self.clipboard_fetch = Some(Arc::clone(&progress));
        let seq = file_ops::clipboard_sequence();
        let main_hwnd = self.hwnd.0 as isize;
        let tx = self.tx.clone();
        set_window_text(self.groups[idx].pane.lbl_status, "ほかのアプリにも貼り付けられるよう、サーバーから取り出しています...");
        std::thread::spawn(move || {
            let res = remote::download_with(&host, &inners, &zip_support::new_temp_dir(), &progress);
            post_ui_callback(main_hwnd, &tx, move || {
                with_app(|a| {
                    a.groups[idx].pane.update_status();
                    if a.clipboard_fetch.as_ref().is_some_and(|p| Arc::ptr_eq(p, &progress)) {
                        a.clipboard_fetch = None;
                    }
                    match res {
                        // 取り出す間に別のものがコピーされていたら、そちらを残す
                        Ok(local) if file_ops::clipboard_sequence() == seq => {
                            file_ops::set_clipboard_remote(a.hwnd, &paths, &local, false);
                        }
                        Err(e) if e != remote::CANCELLED => {
                            a.remote_toast("ほかのアプリへは貼り付けられません（MyFiler の中では貼り付けられます）", e.lines().last().unwrap_or_default());
                        }
                        _ => {}
                    }
                });
            });
        });
    }

    /// 貼り付け用に取り出している途中なら、やめる。
    pub(super) fn stop_clipboard_fetch(&mut self) {
        if let Some(p) = self.clipboard_fetch.take() {
            p.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub(super) fn delete_remote(&mut self, idx: usize, permanent: bool) {
        let pane = &self.groups[idx].pane;
        let Ok((host, inners)) = split_all(&pane.selected_file_paths()) else { return };
        let permanent = permanent || ops::in_trash(&pane.current_path);
        self.start_remote_op(
            "削除",
            host.clone(),
            move |ctx, hwnd| {
                if permanent {
                    let text = format!("{} の {} 件を完全に削除しますか？\nこの操作は元に戻せません。\n\n{}", host_name(&host), inners.len(), name_list(&inners));
                    if !confirm_in(ctx, hwnd, &text, "完全に削除") {
                        return Err(remote::CANCELLED.into());
                    }
                    return ops::delete_permanently(&host, &inners, ctx);
                }
                let left = ops::trash(&host, &inners, ctx)?;
                if left.is_empty() {
                    return Ok(());
                }
                let text = format!(
                    "{} の次の {} 件は、別のディスクにあるなどの理由でごみ箱へ移せませんでした。\n完全に削除しますか？ この操作は元に戻せません。\n\n{}",
                    host_name(&host), left.len(), name_list(&left)
                );
                if confirm_in(ctx, hwnd, &text, "完全に削除") { ops::delete_permanently(&host, &left, ctx) } else { Ok(()) }
            },
            |_, _| {},
        );
    }

    pub(super) fn rename_remote(&mut self, g: usize, path: String, new_name: String) {
        let Some((host, inner)) = split(&path).map(|(h, i)| (h.to_string(), i.to_string())) else { return };
        let dir = parent_dir(&path).unwrap_or_default();
        let name = new_name.clone();
        self.start_remote_op(
            "名前の変更",
            host.clone(),
            move |ctx, _| ops::rename(&host, &inner, &new_name, ctx),
            move |a, done| a.select_created(g, &dir, name, done.is_some()),
        );
    }

    /// 作った・名前を変えた項目を選ぶ。待つ間に別の場所へ移っていたら何もしない。
    fn select_created(&mut self, g: usize, dir: &str, name: String, done: bool) {
        if done && path_equals(&self.groups[g].pane.current_path, dir) {
            self.navigate_pane(g, dir, false, Some(name), true);
        }
    }

    /// 名前を尋ねて、空のフォルダーかファイルをサーバーに作る。
    pub(super) fn create_remote(&mut self, idx: usize, folder: bool) {
        let Some(dir) = self.groups[idx].pane.writable_folder().filter(|d| is_remote(d)).map(str::to_string) else { return };
        let main_hwnd = self.hwnd.0 as isize;
        post_ui_callback(main_hwnd, &self.tx, move || {
            let hwnd = HWND(main_hwnd as *mut _);
            let (title, prompt, initial) = if folder {
                ("新しいフォルダー", "フォルダー名:", "新しいフォルダー")
            } else {
                ("新しいファイル", "ファイル名:", "新しいファイル.txt")
            };
            let Some(name) = dialogs::show_input_dialog(hwnd, title, prompt, initial) else { return };
            let name = name.trim().to_string();
            if name.is_empty() {
                return;
            }
            if !ops::valid_name(&name) {
                msg_box(hwnd, "この名前は使えません。", title, MB_OK | MB_ICONWARNING);
                return;
            }
            let full = combine_path(&dir, &name);
            let Some((host, inner)) = split(&full).map(|(h, i)| (h.to_string(), i.to_string())) else { return };
            with_app(|a| {
                a.start_remote_op(
                    "作成",
                    host.clone(),
                    move |ctx, _| ops::create(&host, &inner, folder, ctx),
                    move |a, done| a.select_created(idx, &dir, name, done.is_some()),
                );
            });
        });
    }

    /// 直前の操作が SSH 接続先のものなら元に戻す。
    pub(super) fn undo_remote(&mut self) -> bool {
        let Some(RemoteSteps { label, host, steps }) = undo_history::take_remote() else { return false };
        self.start_remote_op(
            "元に戻す",
            host.clone(),
            move |ctx, _| {
                ops::undo(&host, steps, ctx).map_err(|(steps, e)| {
                    undo_history::record_remote(RemoteSteps { label, host: host.clone(), steps });
                    e
                })
            },
            |_, _| {},
        );
        true
    }

    // ---------- ごみ箱 ----------

    pub(super) fn open_remote_trash(&mut self, idx: usize) {
        let Some((host, _)) = split(&self.groups[idx].pane.current_path).map(|(h, i)| (h.to_string(), i.to_string())) else { return };
        self.start_remote_op(
            "ごみ箱を開く",
            host.clone(),
            move |_, _| ops::trash_folder(&host),
            move |a, path| {
                if let Some(p) = path {
                    a.navigate_pane(idx, &p, true, None, false);
                }
            },
        );
    }

    pub(super) fn restore_from_trash(&mut self, idx: usize) {
        let Ok((host, inners)) = split_all(&self.groups[idx].pane.selected_file_paths()) else { return };
        self.start_remote_op(
            "元の場所に戻す",
            host.clone(),
            move |ctx, _| ops::restore(&host, &inners, ctx),
            |a, done| match done.as_deref() {
                Some([one]) => a.remote_toast("元の場所に戻しました", one),
                Some([first, rest @ ..]) => a.remote_toast("元の場所に戻しました", &format!("{} ほか {} 件", first, rest.len())),
                _ => {}
            },
        );
    }

    pub(super) fn empty_remote_trash(&mut self, idx: usize) {
        let Some((host, _)) = split(&self.groups[idx].pane.current_path).map(|(h, i)| (h.to_string(), i.to_string())) else { return };
        self.start_remote_op(
            "ごみ箱を空にする",
            host.clone(),
            move |ctx, hwnd| {
                let items = ops::trash_items(&host)?;
                if items.is_empty() {
                    return Ok(0);
                }
                let text = format!("{} のごみ箱にある {} 件を完全に削除しますか？\nこの操作は元に戻せません。\n\n{}", host_name(&host), items.len(), name_list(&items));
                if !confirm_in(ctx, hwnd, &text, "ごみ箱を空にする") {
                    return Err(remote::CANCELLED.into());
                }
                ops::delete_permanently(&host, &items, ctx).map(|_| items.len())
            },
            |a, n| match n {
                Some(0) => a.remote_toast("ごみ箱は空です", ""),
                Some(n) => a.remote_toast("ごみ箱を空にしました", &format!("{} 件", n)),
                None => {}
            },
        );
    }

    // ---------- 開いて編集 ----------

    /// 選んだファイルを取り出して開き、保存されたらサーバーへ送り返す。
    pub(super) fn open_remote_files(&mut self, idx: usize) {
        let pane = &self.groups[idx].pane;
        let files: Vec<String> = pane.selected_entries().iter().filter(|e| !e.is_dir).map(|e| e.full_path()).collect();
        let Ok((host, inners)) = split_all(&files) else { return };
        let main_hwnd = self.hwnd.0 as isize;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let progress = Arc::new(Progress::default());
            let mut opened = Vec::new();
            let mut failed = None;
            {
                let _dialog = crate::progress_dialog::start(main_hwnd, "サーバーから開く", &progress);
                for inner in inners {
                    progress.done.store(0, Ordering::Relaxed);
                    match ops::fetch(&host, &inner, &zip_support::new_edit_dir(), &progress) {
                        Ok((local, stamp)) => {
                            let tx = tx.clone();
                            edit::watch(&host, &inner, &local, stamp, move || edit_hooks(main_hwnd, tx));
                            opened.push(local);
                        }
                        Err(e) => {
                            failed = Some(e);
                            break;
                        }
                    }
                }
            }
            post_ui_callback(main_hwnd, &tx, move || {
                let hwnd = HWND(main_hwnd as *mut _);
                for p in &opened {
                    file_ops::open(hwnd, p);
                }
                if let Some(e) = failed.filter(|e| e != remote::CANCELLED) {
                    msg_box(hwnd, &format!("開けませんでした。\n\n{}", e), "MyFiler", MB_OK | MB_ICONWARNING);
                }
            });
        });
    }

    /// 送り返しが残っていれば、終わるまで（最長 1 分）閉じるのを待つ。
    pub(super) fn wait_for_unsent_edits(&mut self) {
        if !edit::has_unsent() {
            return;
        }
        self.active_file_ops += 1;
        let main_hwnd = self.hwnd.0 as isize;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let begun = std::time::Instant::now();
            while edit::has_unsent() && begun.elapsed().as_secs() < 60 {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            post_ui_callback(main_hwnd, &tx, || {
                with_app(|a| a.end_background_op());
            });
        });
    }

    // ---------- 外部アプリ ----------

    /// 選んだフォルダー（なければ表示中のフォルダー）をサーバー上のアプリで開く。
    pub(super) fn open_remote_app(&self, kind: &'static str) {
        let pane = self.active_pane();
        let sel = pane.selected_entries();
        let folder = match sel.as_slice() {
            [e] if e.is_dir => e.full_path(),
            _ => pane.current_path.clone(),
        };
        let Some((host, inner)) = split(&folder) else { return };
        let res = match kind {
            "Neovim" => external_apps::open_remote_neovim(host, inner),
            "Terminal" => external_apps::open_remote_terminal(host, inner),
            "VS Code" => {
                let mut items: Vec<(String, bool)> = sel.iter().filter_map(|e| Some((split(&e.full_path())?.1.to_string(), e.is_dir))).collect();
                if items.is_empty() {
                    items.push((inner.to_string(), true));
                }
                external_apps::open_remote_vscode(host, &items)
            }
            _ => Err("SSH 接続先のフォルダーは開けません。通常のフォルダーに移動してください。".into()),
        };
        if let Err(e) = res {
            self.post_msg_box(e, kind, MB_OK | MB_ICONWARNING);
        }
    }
}

fn upload(ctx: &mut Ctx, hwnd: HWND, host: &str, dest: &str, files: &[String], is_move: bool) -> Result<(), String> {
    ops::upload(host, files, dest, ctx)?;
    if is_move && ctx.skipped == 0 && ctx.omitted.is_empty() {
        // 送り終えた元のファイルは、PC のごみ箱へ移す
        if let Some(op) = file_ops::plan_delete(files, false) {
            let out = file_ops::execute(hwnd, &op);
            ctx.irreversible = true;
            if let Some(e) = out.err {
                return Err(format!("サーバーへは送りましたが、元のファイルを削除できませんでした:\n{}", e));
            }
        }
    }
    Ok(())
}

fn trash_sources(ctx: &mut Ctx, host: &str, inners: &[String]) -> Result<(), String> {
    // 既にごみ箱の中にあるものは、そのまま残す
    let inners: Vec<String> = inners.iter().filter(|i| !ops::in_trash(&format!("{}{}", host, i))).cloned().collect();
    let left = ops::trash(host, &inners, ctx)?;
    ctx.irreversible = true;
    if left.is_empty() { Ok(()) } else { Err(format!("コピーはできましたが、サーバー上の元の項目をごみ箱へ移せませんでした:\n{}", name_list(&left))) }
}

/// サーバーから取り出し、エクスプローラーと同じ確認画面を使って dest に置く。
fn download_into(ctx: &mut Ctx, hwnd: HWND, files: &[String], dest: &str, is_move: bool) -> Result<(), String> {
    let (host, inners) = split_all(files)?;
    let temp = zip_support::new_temp_dir();
    let tops = remote::download_with(&host, &inners, &temp, &ctx.progress)?;
    let Some(op) = file_ops::plan_move(&tops, dest) else { return Ok(()) };
    ctx.progress.asking.store(true, Ordering::Relaxed);
    let mut out = file_ops::execute(hwnd, &op);
    ctx.progress.asking.store(false, Ordering::Relaxed);
    // スキップしたものは一時フォルダーに残っている
    let all_moved = out.ok && tops.iter().all(|t| !Path::new(t).exists());
    let _ = std::fs::remove_dir_all(&temp);
    // 利用者から見ればコピーなので、元に戻すときは置いたものを消す
    out.func = file_ops::FO_COPY;
    file_ops::record(&out);
    if let Some(e) = out.err {
        return Err(e);
    }
    if is_move && all_moved { trash_sources(ctx, &host, &inners) } else { Ok(()) }
}

fn edit_hooks(main_hwnd: isize, tx: mpsc::Sender<Box<dyn FnOnce() + Send>>) -> edit::Hooks {
    edit::Hooks {
        sent: Box::new(move |inner| {
            let inner = inner.to_string();
            post_ui_callback(main_hwnd, &tx, move || {
                with_app(|a| {
                    if !a.close_when_ops_done {
                        a.remote_toast("サーバーに保存しました", &inner);
                        a.reload_visible_panes();
                    }
                });
            });
        }),
        overwrite: Box::new(move |inner, at| {
            let what = if at == 0 {
                "開いている間に、サーバー上のこのファイルは削除されたか、名前が変わっています。\n編集した内容で作り直しますか？".to_string()
            } else {
                let mut when = String::new();
                crate::winutil::write_filetime_local(&mut when, at);
                format!("開いている間に、サーバー上のこのファイルが変更されています（{}）。\n編集した内容で上書きしますか？ 相手の変更は失われます。", when)
            };
            let text = format!("{}\n\n{}\n\n「いいえ」なら送りません（次に保存したときに、もう一度確認します）。", inner, what);
            file_ops::confirm(HWND(main_hwnd as *mut _), &text, "サーバーへの保存")
        }),
        failed: Box::new(move |inner, local, e| {
            let text = format!("サーバーに保存できませんでした。もう一度試しますか？\n\n{}\n{}\n\n編集した内容は、次の場所に残っています:\n{}", inner, e, local);
            file_ops::confirm(HWND(main_hwnd as *mut _), &text, "サーバーへの保存")
        }),
    }
}

/// 閉じてよいか。サーバーから開いたファイルがあると、閉じた後の保存は送られないため確認する。
pub(super) fn confirm_close_edits(hwnd: HWND) -> bool {
    let open = edit::open_files();
    open.is_empty()
        || file_ops::confirm(
            hwnd,
            &format!("サーバーから開いたファイルがあります。MyFiler を閉じると、この後の保存はサーバーに送られません。\n閉じてよいですか？\n\n{}", name_list(&open)),
            "MyFiler を閉じる",
        )
}

// ---------- ドラッグ ----------

pub(super) struct RemoteDrag {
    pub(super) pane_idx: usize,
    pub(super) paths: Vec<String>,
}

type Fetched = Arc<std::sync::Mutex<Option<Result<Vec<String>, String>>>>;

thread_local! {
    /// 最後に取り出したもの。取り出し終わる前にボタンを離しても、もう一度ドラッグすればすぐ渡せる。
    static LAST_DRAG: RefCell<Option<(Vec<String>, std::time::Instant, Vec<String>)>> = const { RefCell::new(None) };
}

/// サーバー上の変更には気付けないので、ドラッグし直すための短い間だけ前の結果を使う。
const REUSE: std::time::Duration = std::time::Duration::from_secs(120);

/// SSH 接続先の項目をドラッグする（APP を借用していない状態で呼ぶ）。MyFiler の中へはそのまま落とせる。
/// 他のアプリの上に来たら PC へ取り出し始め、終わったところでファイルとしてドラッグし直す。
pub(super) fn drag_from_remote(drag: RemoteDrag) {
    let RemoteDrag { pane_idx, paths } = drag;
    let Ok((host, inners)) = split_all(&paths) else { return };
    let Some((main_hwnd, tx)) = with_app(|a| (a.hwnd.0 as isize, a.tx.clone())) else { return };
    let cached = LAST_DRAG.with_borrow_mut(|c| {
        let ok = c.as_ref().is_some_and(|(p, at, local)| *p == paths && at.elapsed() < REUSE && local.iter().all(|l| Path::new(l).exists()));
        c.take().filter(|_| ok).map(|c| c.2)
    });
    if let Some(local) = cached {
        crate::ui_helpers::start_remote_drag(&paths, &local, || false);
        return;
    }
    let slot: Fetched = Default::default();
    let started = std::rc::Rc::new(std::cell::Cell::new(false));
    let dragging = Arc::new(AtomicBool::new(true));
    let poll = {
        let (slot, started, paths, dragging) = (Arc::clone(&slot), started, paths.clone(), Arc::clone(&dragging));
        move || {
            if !started.get() && over_other_app() {
                started.set(true);
                let (slot, host, inners, tx, paths, dragging) =
                    (Arc::clone(&slot), host.clone(), inners.clone(), tx.clone(), paths.clone(), Arc::clone(&dragging));
                post_ui_callback(main_hwnd, &tx.clone(), move || {
                    with_app(|a| set_window_text(a.groups[pane_idx].pane.lbl_status, "サーバーから取り出しています..."));
                });
                std::thread::spawn(move || {
                    let res = remote::download(&host, &inners, &zip_support::new_temp_dir());
                    let local = res.as_ref().ok().cloned();
                    let error = res.as_ref().err().cloned();
                    *slot.lock().unwrap() = Some(res);
                    post_ui_callback(main_hwnd, &tx, move || {
                        with_app(|a| a.groups[pane_idx].pane.update_status());
                        let released = !dragging.load(Ordering::Relaxed);
                        if let Some(e) = error {
                            msg_box(HWND(main_hwnd as *mut _), &format!("コピーできませんでした:\n{}", e), "MyFiler", MB_OK | MB_ICONWARNING);
                        } else if let Some(local) = local.filter(|_| released) {
                            LAST_DRAG.set(Some((paths, std::time::Instant::now(), local)));
                            with_app(|a| a.remote_toast("コピーの準備ができました", "もう一度ドラッグしてください"));
                        }
                    });
                });
            }
            slot.lock().is_ok_and(|s| matches!(*s, Some(Ok(_))))
        }
    };
    let restart = crate::ui_helpers::start_remote_drag(&paths, &[], poll);
    dragging.store(false, Ordering::Relaxed);
    if restart {
        let local = slot.lock().unwrap().take();
        if let Some(Ok(local)) = local {
            crate::ui_helpers::start_remote_drag(&paths, &local, || false);
        }
    }
}

/// マウスが MyFiler 以外のウィンドウの上にあるか。
fn over_other_app() -> bool {
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() {
            return false;
        }
        let top = GetAncestor(WindowFromPoint(pt), GA_ROOT);
        let mut pid = 0;
        GetWindowThreadProcessId(top, Some(&mut pid));
        let mut cls = [0u16; 32];
        let n = GetClassNameW(top, &mut cls) as usize;
        pid != 0 && pid != std::process::id() && String::from_utf16_lossy(&cls[..n]) != "MyFilerMainWindow"
    }
}
