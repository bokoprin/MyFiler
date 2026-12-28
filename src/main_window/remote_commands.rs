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

/// 名前を数件だけ並べた文章。サーバー上のパスでは `\` も名前の一部。
fn name_list(paths: &[String]) -> String {
    const SHOWN: usize = 8;
    let mut out: Vec<String> = paths.iter().take(SHOWN).map(|p| format!("・{}", if p.starts_with('/') { remote::base_name(p) } else { file_name(p) })).collect();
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

/// Ctrl+C だけで裏で取り出す量の上限。大きなものは、ドラッグか MyFiler の中での貼り付けを使ってもらう。
const CLIPBOARD_MAX_BYTES: u64 = 200 * 1024 * 1024;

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
        // 深いフォルダーを再帰でたどるので、スタックを大きめに取る（実際に使った分しか消費しない）
        let run = move || {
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
            let attrs_lost = std::mem::take(&mut ctx.attrs_lost);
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
                    let kept = if label == "移動" { "\n\n移動元の項目は、すべて残してあります。" } else { "" };
                    msg_box(hwnd, &format!("次の項目は扱えないため省きました（フォルダーを指すリンクなど）:\n{}{}", name_list(&omitted), kept), "MyFiler", MB_OK | MB_ICONWARNING);
                }
                if !attrs_lost.is_empty() {
                    msg_box(hwnd, &format!("次の項目は、元の権限や所有者を引き継げませんでした:\n{}", name_list(&attrs_lost)), "MyFiler", MB_OK | MB_ICONWARNING);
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
        };
        if let Err(e) = std::thread::Builder::new().stack_size(64 * 1024 * 1024).spawn(run) {
            self.active_file_ops -= 1;
            self.post_msg_box(format!("処理を始められませんでした:\n{}", e), "MyFiler", MB_OK | MB_ICONWARNING);
        }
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
                    let res = remote::download(&from, &inners, &temp, remote::DOWNLOAD_MAX_BYTES, &ctx.progress).and_then(|got| {
                        ctx.progress.done.store(0, Ordering::Relaxed);
                        ctx.omitted = got.omitted;
                        ctx.origin = got.origin;
                        ops::upload(host, &got.tops, inner, ctx)
                    });
                    let _ = std::fs::remove_dir_all(&temp);
                    res?;
                    if is_move && ctx.skipped == 0 && ctx.omitted.is_empty() && ctx.attrs_lost.is_empty() {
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
            let res = remote::download(&host, &inners, &zip_support::new_temp_dir(), CLIPBOARD_MAX_BYTES, &progress);
            post_ui_callback(main_hwnd, &tx, move || {
                with_app(|a| {
                    a.groups[idx].pane.update_status();
                    if a.clipboard_fetch.as_ref().is_some_and(|p| Arc::ptr_eq(p, &progress)) {
                        a.clipboard_fetch = None;
                    }
                    match res {
                        // 取り出す間に別のものがコピーされていたら、そちらを残す
                        Ok(got) if file_ops::clipboard_sequence() == seq => {
                            file_ops::set_clipboard_remote(a.hwnd, &paths, &got.tops, false);
                            if !got.omitted.is_empty() {
                                a.remote_toast("ほかのアプリへの貼り付けでは、一部の項目が省かれます", &format!("フォルダーを指すリンクなど {} 件", got.omitted.len()));
                            }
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
            move |ctx, hwnd| {
                let risks = ops::undo_risks(&steps);
                if !risks.is_empty() {
                    let text = format!(
                        "{} の次の項目を、今の中身ごとごみ箱へ移して元に戻します。\n後から加えられたファイルがあれば、それも一緒に移ります。よろしいですか？\n\n{}",
                        host_name(&host), name_list(&risks)
                    );
                    if !confirm_in(ctx, hwnd, &text, "元に戻す") {
                        undo_history::record_remote(RemoteSteps { label, host, steps });
                        return Err(remote::CANCELLED.into());
                    }
                }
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

    /// 送り返しが残っていれば、終わるまで閉じるのを待つ。1 分で終わらなければ、窓を戻して尋ねる。
    pub(super) fn wait_for_unsent_edits(&mut self) {
        if !edit::is_sending() {
            return;
        }
        self.active_file_ops += 1;
        let main_hwnd = self.hwnd.0 as isize;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let begun = std::time::Instant::now();
            while edit::is_sending() && begun.elapsed().as_secs() < 60 {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            post_ui_callback(main_hwnd, &tx, move || {
                // 待つ間に「送らない」と決めたものや、まだ送れていないもの
                let left = edit::unsent();
                if left.is_empty() {
                    with_app(|a| a.end_background_op());
                    return;
                }
                let hwnd = HWND(main_hwnd as *mut _);
                with_app(|a| {
                    a.close_when_ops_done = false;
                    unsafe { let _ = ShowWindow(a.hwnd, SW_SHOW); }
                });
                let quit = file_ops::confirm(hwnd, &format!("{}\n\nこのまま MyFiler を閉じてよいですか？", unsent_text(&left)), "MyFiler を閉じる");
                with_app(|a| {
                    a.close_when_ops_done = quit;
                    if quit {
                        unsafe { let _ = ShowWindow(a.hwnd, SW_HIDE); }
                    }
                    a.end_background_op();
                });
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
    let got = remote::download(&host, &inners, &temp, remote::DOWNLOAD_MAX_BYTES, &ctx.progress)?;
    let tops = got.tops;
    ctx.omitted = got.omitted;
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
    if is_move && all_moved && ctx.omitted.is_empty() { trash_sources(ctx, &host, &inners) } else { Ok(()) }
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
        overwrite: Box::new(move |inner, at, broken| {
            let what = if broken {
                "前回の送信が途中で失敗したため、サーバー上のこのファイルは不完全になっています。\n編集した内容で上書きしますか？（その後に誰かが直していた場合、その変更は失われます）".to_string()
            } else if at == 0 {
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
    let left = edit::unsent();
    if !left.is_empty() && !edit::is_sending() {
        return file_ops::confirm(hwnd, &format!("{}\n\nこのまま MyFiler を閉じてよいですか？", unsent_text(&left)), "MyFiler を閉じる");
    }
    let open = edit::open_files();
    open.is_empty()
        || file_ops::confirm(
            hwnd,
            &format!("サーバーから開いたファイルがあります。MyFiler を閉じると、この後の保存はサーバーに送られません。\n閉じてよいですか？\n\n{}", name_list(&open)),
            "MyFiler を閉じる",
        )
}

fn unsent_text(left: &[edit::Unsent]) -> String {
    const SHOWN: usize = 5;
    let mut out = String::from("次のファイルの変更は、サーバーに送られていません。閉じると送られませんが、編集した内容は PC に残っています。\n");
    for u in left.iter().take(SHOWN) {
        out.push_str(&format!("\n・{}\n　{}", u.inner, u.local));
    }
    if left.len() > SHOWN {
        out.push_str(&format!("\nほか {} 件", left.len() - SHOWN));
    }
    out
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
    let dragging = Arc::new(AtomicBool::new(true));
    let progress = Arc::new(Progress::default());
    let started = std::rc::Rc::new(std::cell::Cell::new(false));
    let fetch = {
        let (slot, dragging, progress, paths, started) = (Arc::clone(&slot), Arc::clone(&dragging), Arc::clone(&progress), paths.clone(), std::rc::Rc::clone(&started));
        std::rc::Rc::new(move || {
            if started.replace(true) {
                return;
            }
            let (slot, dragging, progress, paths, host, inners, tx) =
                (Arc::clone(&slot), Arc::clone(&dragging), Arc::clone(&progress), paths.clone(), host.clone(), inners.clone(), tx.clone());
            post_ui_callback(main_hwnd, &tx.clone(), move || {
                with_app(|a| set_window_text(a.groups[pane_idx].pane.lbl_status, "サーバーから取り出しています..."));
            });
            std::thread::spawn(move || {
                let res = remote::download(&host, &inners, &zip_support::new_temp_dir(), remote::DOWNLOAD_MAX_BYTES, &progress);
                let omitted = res.as_ref().map_or(0, |g| g.omitted.len());
                let res = res.map(|g| g.tops);
                *slot.lock().unwrap() = Some(res.clone());
                post_ui_callback(main_hwnd, &tx, move || {
                    with_app(|a| a.groups[pane_idx].pane.update_status());
                    let released = !dragging.load(Ordering::Relaxed);
                    match res {
                        Err(e) if e == remote::CANCELLED => {}
                        Err(e) => msg_box(HWND(main_hwnd as *mut _), &format!("コピーできませんでした:\n{}", e), "MyFiler", MB_OK | MB_ICONWARNING),
                        Ok(local) => {
                            if released {
                                LAST_DRAG.set(Some((paths, std::time::Instant::now(), local)));
                                with_app(|a| a.remote_toast("コピーの準備ができました", "もう一度ドラッグしてください"));
                            }
                            if omitted > 0 {
                                with_app(|a| a.remote_toast("一部の項目は省かれます", &format!("フォルダーを指すリンクなど {} 件", omitted)));
                            }
                        }
                    }
                });
            });
        })
    };
    let poll = {
        let (slot, fetch) = (Arc::clone(&slot), std::rc::Rc::clone(&fetch));
        let since = std::cell::Cell::new(None::<std::time::Instant>);
        move || {
            // 通り過ぎただけでは取り出さない
            if !over_other_app() {
                since.set(None);
            } else if since.get().is_none() {
                since.set(Some(std::time::Instant::now()));
            } else if since.get().is_some_and(|t| t.elapsed() >= HOVER) {
                fetch();
            }
            slot.lock().is_ok_and(|s| matches!(*s, Some(Ok(_))))
        }
    };
    use crate::ui_helpers::DragEnd;
    let end = crate::ui_helpers::start_remote_drag(&paths, &[], poll);
    dragging.store(false, Ordering::Relaxed);
    match end {
        DragEnd::Restart => {
            let local = slot.lock().unwrap().take();
            if let Some(Ok(local)) = local {
                crate::ui_helpers::start_remote_drag(&paths, &local, || false);
            }
        }
        // 取り出す前に他のアプリの上で離したら、もう一度ドラッグすれば渡せるように用意する
        DragEnd::Released if over_other_app() => fetch(),
        _ => progress.cancel.store(true, Ordering::Relaxed),
    }
}

/// 他のアプリの上にこれだけ留まったら、取り出し始める。
const HOVER: std::time::Duration = std::time::Duration::from_millis(300);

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
