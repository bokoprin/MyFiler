use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use windows::core::{implement, Interface, HRESULT, PCWSTR};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::Com::{
    CoCreateInstance, CoTaskMemFree, IPersistFile, CLSCTX_ALL, CLSCTX_INPROC_SERVER, STGM_READ,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT};
use windows::Win32::System::Ole::CF_HDROP;
use windows::Win32::UI::Shell::{
    DragQueryFileW, FileOperation, IFileOperation, IFileOperationProgressSink,
    IFileOperationProgressSink_Impl, IShellItem, IShellLinkW, SHCreateItemFromParsingName,
    ShellExecuteExW, ShellLink, DROPFILES, FOF_ALLOWUNDO, FOF_NOCONFIRMATION,
    FOF_RENAMEONCOLLISION, FOF_WANTNUKEWARNING, FOFX_RECYCLEONDELETE, SEE_MASK_INVOKEIDLIST,
    SHELLEXECUTEINFOW, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH, SLGP_RAWPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING, MB_OK, SW_SHOWNORMAL};
use crate::undo_history;
use crate::winutil::{combine_path, expand_env_vars, file_name, from_pwstr, from_wide_slice, log_error, parent_dir, path_equals, to_wide};

pub const FO_MOVE: u32 = 1;
pub const FO_COPY: u32 = 2;
pub const FO_DELETE: u32 = 3;
pub const FO_RENAME: u32 = 4;

#[derive(Clone, Debug)]
pub struct OpResult {
    pub source: String,
    pub destination: Option<String>,
    pub shell_path: Option<String>,
}

pub fn msg_box(owner: HWND, text: &str, title: &str, flags: windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_STYLE) {
    let wt = to_wide(text);
    let wc = to_wide(title);
    unsafe {
        MessageBoxW(owner, PCWSTR(wt.as_ptr()), PCWSTR(wc.as_ptr()), flags);
    }
}

pub fn open(owner: HWND, path: &str) {
    let wpath = to_wide(path);
    let dir = parent_dir(path).unwrap_or_default();
    let wdir = to_wide(&dir);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        hwnd: owner,
        lpFile: PCWSTR(wpath.as_ptr()),
        lpDirectory: if dir.is_empty() { PCWSTR::null() } else { PCWSTR(wdir.as_ptr()) },
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    let ok = unsafe { ShellExecuteExW(&mut info) };
    if let Err(e) = ok {
        // ERROR_CANCELLED (1223) はユーザーキャンセルなので無視
        if (e.code().0 as u32 & 0xFFFF) != 1223 {
            msg_box(owner, &format!("開けませんでした:\n{}\n\n{}", path, e.message()), "MyFiler", MB_OK | MB_ICONWARNING);
        }
    }
}

pub fn show_properties(owner: HWND, path: &str) {
    let wverb = to_wide("properties");
    let wpath = to_wide(path);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST,
        hwnd: owner,
        lpVerb: PCWSTR(wverb.as_ptr()),
        lpFile: PCWSTR(wpath.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { let _ = ShellExecuteExW(&mut info); }
}

/// ショートカット (.lnk) のリンク先を取得（COM IShellLinkW）。
pub fn resolve_shortcut(lnk_path: &str) -> Option<String> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let pf: IPersistFile = link.cast().ok()?;
        let w = to_wide(lnk_path);
        pf.Load(PCWSTR(w.as_ptr()), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        link.GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32).ok()?;
        // SLGP_RAWPATH は %USERPROFILE% などをそのまま返すので展開する
        let target = expand_env_vars(&from_wide_slice(&buf));
        if target.is_empty() { None } else { Some(target) }
    }
}

/// バックグラウンドで実行できるファイル操作の内容。
#[derive(Clone, Debug)]
pub struct PlannedOp {
    pub func: u32,
    pub sources: Vec<String>,
    pub dest: Option<String>,
    pub flags: u32,
}

/// 実行結果（`record` で元に戻す履歴に残し、`show_error` で失敗を知らせる）。
pub struct OpOutcome {
    pub func: u32,
    pub flags: u32,
    pub ok: bool,
    pub completed: Vec<OpResult>,
    pub err: Option<String>,
    pub collision: bool,
}

pub fn plan_copy(sources: &[String], dest_dir: &str) -> Option<PlannedOp> {
    if sources.is_empty() {
        return None;
    }
    let same_dir = sources.iter().all(|s| parent_dir(s).map(|p| path_equals(&p, dest_dir)).unwrap_or(false));
    let mut flags = FOF_ALLOWUNDO.0 as u32;
    if same_dir {
        flags |= FOF_RENAMEONCOLLISION.0 as u32;
    }
    Some(PlannedOp { func: FO_COPY, sources: sources.to_vec(), dest: Some(dest_dir.to_string()), flags })
}

pub fn plan_move(sources: &[String], dest_dir: &str) -> Option<PlannedOp> {
    let list: Vec<String> = sources
        .iter()
        .filter(|s| !parent_dir(s).map(|p| path_equals(&p, dest_dir)).unwrap_or(false))
        .cloned()
        .collect();
    if list.is_empty() {
        return None;
    }
    Some(PlannedOp { func: FO_MOVE, sources: list, dest: Some(dest_dir.to_string()), flags: FOF_ALLOWUNDO.0 as u32 })
}

pub fn plan_delete(paths: &[String], permanent: bool) -> Option<PlannedOp> {
    if paths.is_empty() {
        return None;
    }
    let flags = if permanent {
        FOF_WANTNUKEWARNING.0 as u32
    } else {
        (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_WANTNUKEWARNING.0) as u32 | FOFX_RECYCLEONDELETE.0
    };
    Some(PlannedOp { func: FO_DELETE, sources: paths.to_vec(), dest: None, flags })
}

pub fn rename_item(owner: HWND, path: &str, new_name: &str) -> bool {
    let dir = parent_dir(path).unwrap_or_default();
    let dest = combine_path(&dir, new_name);
    let op = PlannedOp { func: FO_RENAME, sources: vec![path.to_string()], dest: Some(dest), flags: FOF_ALLOWUNDO.0 as u32 };
    run_sync(owner, &op)
}

fn run_sync(owner: HWND, op: &PlannedOp) -> bool {
    let out = execute(owner, op);
    record(&out);
    show_error(owner, &out);
    out.ok
}

/// 実際のファイル操作を行う（どのスレッドからでも可。COM 初期化済みであること）。
pub fn execute(owner: HWND, op: &PlannedOp) -> OpOutcome {
    let func = op.func;
    let flags = op.flags;
    let sources = &op.sources;
    let dest = op.dest.as_deref();
    let collision = if func == FO_RENAME {
        dest.map(|to| !path_equals(&sources[0], to) && Path::new(to).exists()).unwrap_or(false)
    } else if let Some(to) = dest {
        let rename_on_col = func == FO_COPY && (flags & FOF_RENAMEONCOLLISION.0 as u32) != 0;
        !rename_on_col && sources.iter().any(|s| Path::new(&combine_path(to, file_name(s))).exists())
    } else {
        false
    };
    let (ok, completed, err) = run_shell_file_op(owner, func, sources, dest, flags);
    OpOutcome { func, flags, ok, completed, err, collision }
}

/// 元に戻す履歴に記録する。変更後の項目を最大 1 万件調べるので、UI スレッドの外で呼ぶとよい。
pub fn record(out: &OpOutcome) {
    if out.func == FO_DELETE && (out.flags & FOF_ALLOWUNDO.0 as u32) == 0 && !out.completed.is_empty() {
        undo_history::barrier("完全削除");
    } else {
        undo_history::record(out.func, &out.completed, out.collision);
    }
    if let Some(msg) = &out.err {
        log_error(&format!("FileOps: {}", msg));
    }
}

/// 失敗していればメッセージを出す（APP を借用していない状態で呼ぶ）。
pub fn show_error(owner: HWND, out: &OpOutcome) {
    if let Some(msg) = &out.err {
        msg_box(owner, &format!("ファイル操作に失敗しました。\n{}", msg), "MyFiler", MB_OK | MB_ICONWARNING);
    }
}

fn item_display_name(item: Option<&IShellItem>, sigdn: windows::Win32::UI::Shell::SIGDN) -> Option<String> {
    let item = item?;
    unsafe {
        let pw = item.GetDisplayName(sigdn).ok()?;
        let s = from_pwstr(pw);
        CoTaskMemFree(Some(pw.0 as *const _));
        if s.is_empty() { None } else { Some(s) }
    }
}

#[implement(IFileOperationProgressSink)]
struct OpSink {
    targets: HashSet<String>,
    completed: Arc<Mutex<Vec<OpResult>>>,
}

impl OpSink {
    fn done(&self, item: Option<&IShellItem>, hr: HRESULT, created: Option<&IShellItem>) {
        if hr.is_err() {
            return;
        }
        let Some(src) = item_display_name(item, SIGDN_FILESYSPATH) else { return };
        if !self.targets.contains(&src.to_lowercase()) {
            return;
        }
        if created.is_some() || !Path::new(&src).exists() {
            let dst = item_display_name(created, SIGDN_FILESYSPATH);
            let shell = item_display_name(created, SIGDN_DESKTOPABSOLUTEPARSING);
            if let Ok(mut g) = self.completed.lock() {
                g.push(OpResult { source: src, destination: dst, shell_path: shell });
            }
        }
    }
}

impl IFileOperationProgressSink_Impl for OpSink_Impl {
    fn StartOperations(&self) -> windows::core::Result<()> { Ok(()) }
    fn FinishOperations(&self, _hr: HRESULT) -> windows::core::Result<()> { Ok(()) }
    fn PreRenameItem(&self, _flags: u32, _item: Option<&IShellItem>, _newname: &PCWSTR) -> windows::core::Result<()> { Ok(()) }
    fn PostRenameItem(&self, _flags: u32, item: Option<&IShellItem>, _newname: &PCWSTR, hr: HRESULT, created: Option<&IShellItem>) -> windows::core::Result<()> {
        self.done(item, hr, created);
        Ok(())
    }
    fn PreMoveItem(&self, _flags: u32, _item: Option<&IShellItem>, _dest: Option<&IShellItem>, _newname: &PCWSTR) -> windows::core::Result<()> { Ok(()) }
    fn PostMoveItem(&self, _flags: u32, item: Option<&IShellItem>, _dest: Option<&IShellItem>, _newname: &PCWSTR, hr: HRESULT, created: Option<&IShellItem>) -> windows::core::Result<()> {
        self.done(item, hr, created);
        Ok(())
    }
    fn PreCopyItem(&self, _flags: u32, _item: Option<&IShellItem>, _dest: Option<&IShellItem>, _newname: &PCWSTR) -> windows::core::Result<()> { Ok(()) }
    fn PostCopyItem(&self, _flags: u32, item: Option<&IShellItem>, _dest: Option<&IShellItem>, _newname: &PCWSTR, hr: HRESULT, created: Option<&IShellItem>) -> windows::core::Result<()> {
        self.done(item, hr, created);
        Ok(())
    }
    fn PreDeleteItem(&self, _flags: u32, _item: Option<&IShellItem>) -> windows::core::Result<()> { Ok(()) }
    fn PostDeleteItem(&self, _flags: u32, item: Option<&IShellItem>, hr: HRESULT, created: Option<&IShellItem>) -> windows::core::Result<()> {
        self.done(item, hr, created);
        Ok(())
    }
    fn PreNewItem(&self, _flags: u32, _dest: Option<&IShellItem>, _newname: &PCWSTR) -> windows::core::Result<()> { Ok(()) }
    fn PostNewItem(&self, _flags: u32, _dest: Option<&IShellItem>, _newname: &PCWSTR, _template: &PCWSTR, _attr: u32, _hr: HRESULT, _created: Option<&IShellItem>) -> windows::core::Result<()> { Ok(()) }
    fn UpdateProgress(&self, _total: u32, _done: u32) -> windows::core::Result<()> { Ok(()) }
    fn ResetTimer(&self) -> windows::core::Result<()> { Ok(()) }
    fn PauseTimer(&self) -> windows::core::Result<()> { Ok(()) }
    fn ResumeTimer(&self) -> windows::core::Result<()> { Ok(()) }
}

pub fn run_shell_file_op(
    owner: HWND,
    kind: u32,
    sources: &[String],
    destination: Option<&str>,
    flags: u32,
) -> (bool, Vec<OpResult>, Option<String>) {
    let completed = Arc::new(Mutex::new(Vec::new()));
    let targets: HashSet<String> = sources.iter().map(|s| s.to_lowercase()).collect();
    let sink: IFileOperationProgressSink = OpSink { targets, completed: Arc::clone(&completed) }.into();

    let res: Result<bool, windows::core::Error> = unsafe {
        (|| {
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            if !owner.is_invalid() {
                op.SetOwnerWindow(owner)?;
            }
            op.SetOperationFlags(windows::Win32::UI::Shell::FILEOPERATION_FLAGS(flags))?;
            let folder_item: Option<IShellItem> = if let Some(dest) = destination {
                let target_dir = if kind == FO_RENAME {
                    parent_dir(dest).unwrap_or_else(|| dest.to_string())
                } else {
                    dest.to_string()
                };
                let w = to_wide(&target_dir);
                Some(SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None)?)
            } else {
                None
            };

            for src in sources {
                let wsrc = to_wide(src);
                let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wsrc.as_ptr()), None)?;
                match kind {
                    FO_COPY => op.CopyItem(&item, folder_item.as_ref().unwrap(), PCWSTR::null(), &sink)?,
                    FO_MOVE => op.MoveItem(&item, folder_item.as_ref().unwrap(), PCWSTR::null(), &sink)?,
                    FO_DELETE => op.DeleteItem(&item, &sink)?,
                    FO_RENAME => {
                        let dest = destination.unwrap();
                        let new_name = to_wide(file_name(dest));
                        let same_parent = match (parent_dir(src), parent_dir(dest)) {
                            (Some(a), Some(b)) => path_equals(&a, &b),
                            _ => false,
                        };
                        if same_parent {
                            op.RenameItem(&item, PCWSTR(new_name.as_ptr()), &sink)?;
                        } else {
                            op.MoveItem(&item, folder_item.as_ref().unwrap(), PCWSTR(new_name.as_ptr()), &sink)?;
                        }
                    }
                    _ => {}
                }
            }
            let hr = op.PerformOperations();
            let aborted = op.GetAnyOperationsAborted().map(|b| b.as_bool()).unwrap_or(false);
            Ok(hr.is_ok() && !aborted)
        })()
    };

    let list = completed.lock().map(|g| g.clone()).unwrap_or_default();
    match res {
        Ok(ok) => (ok, list, None),
        Err(e) => (false, list, Some(e.message())),
    }
}

// ---------- クリップボード（CF_HDROP + Preferred DropEffect） ----------

fn preferred_drop_effect_fmt() -> u32 {
    let w = to_wide("Preferred DropEffect");
    unsafe { RegisterClipboardFormatW(PCWSTR(w.as_ptr())) }
}

pub fn set_clipboard_files(owner: HWND, paths: &[String], cut: bool) {
    if paths.is_empty() {
        return;
    }
    let mut wide_list: Vec<u16> = Vec::new();
    for p in paths {
        wide_list.extend(p.encode_utf16());
        wide_list.push(0);
    }
    wide_list.push(0);

    let header_size = std::mem::size_of::<DROPFILES>();
    let total_bytes = header_size + wide_list.len() * 2;
    unsafe {
        if !open_clipboard_retry(owner) {
            return;
        }
        let _ = EmptyClipboard();

        if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, total_bytes) {
            let ptr = GlobalLock(hmem) as *mut u8;
            if !ptr.is_null() {
                let df = ptr as *mut DROPFILES;
                (*df).pFiles = header_size as u32;
                (*df).fWide = true.into();
                std::ptr::copy_nonoverlapping(wide_list.as_ptr() as *const u8, ptr.add(header_size), wide_list.len() * 2);
                let _ = GlobalUnlock(hmem);
                if SetClipboardData(CF_HDROP.0 as u32, HANDLE(hmem.0)).is_err() {
                    let _ = GlobalFree(hmem);
                }
            } else {
                let _ = GlobalFree(hmem);
            }
        }

        let fmt = preferred_drop_effect_fmt();
        if fmt != 0 {
            if let Ok(heff) = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, 4) {
                let ptr = GlobalLock(heff) as *mut u32;
                if !ptr.is_null() {
                    *ptr = if cut { 2 } else { 5 }; // DROPEFFECT_MOVE or COPY|LINK
                    let _ = GlobalUnlock(heff);
                    if SetClipboardData(fmt, HANDLE(heff.0)).is_err() {
                        let _ = GlobalFree(heff);
                    }
                } else {
                    let _ = GlobalFree(heff);
                }
            }
        }
        let _ = CloseClipboard();
    }
}

/// クリップボードの内容が変わるたびに変わる番号。
pub fn clipboard_sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// クリップボードの内容が seq の時点から変わっていなければ空にする。
pub fn clear_clipboard_if_unchanged(owner: HWND, seq: u32) {
    if clipboard_sequence() != seq || !open_clipboard_retry(owner) {
        return;
    }
    unsafe {
        if clipboard_sequence() == seq {
            let _ = EmptyClipboard();
        }
        let _ = CloseClipboard();
    }
}

/// クリップボードを開く。切り取り表示の更新スレッドなどがほんの少しのあいだ開いていることがあるので、
/// 失敗したら短く待って何度かやり直す。
fn open_clipboard_retry(owner: HWND) -> bool {
    for i in 0..10 {
        if unsafe { OpenClipboard(owner) }.is_ok() {
            return true;
        }
        if i < 9 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    false
}

/// クリップボード上のファイルが「切り取り」なら、そのパス（末尾の区切りを除き小文字化）を返す。
/// コピー元がデータを後から作る（遅延レンダリング）場合、コピー元の応答を待って止まることがあるため、
/// UI スレッドからは呼ばず、別スレッドで呼ぶこと。
pub fn read_cut_paths() -> HashSet<String> {
    let mut out = HashSet::new();
    // ファイルが無ければクリップボードを開かずに済ませる
    if unsafe { IsClipboardFormatAvailable(CF_HDROP.0 as u32) }.is_err() {
        return out;
    }
    if let Some((files, true)) = get_clipboard_files(HWND::default()) {
        for f in files {
            out.insert(crate::winutil::trim_end_sep(&f).to_lowercase());
        }
    }
    out
}

pub fn get_clipboard_files(owner: HWND) -> Option<(Vec<String>, bool)> {
    unsafe {
        if !open_clipboard_retry(owner) {
            return None;
        }
        let mut files = Vec::new();
        let mut cut = false;
        if let Ok(hdrop_handle) = GetClipboardData(CF_HDROP.0 as u32) {
            let hdrop = windows::Win32::UI::Shell::HDROP(hdrop_handle.0);
            let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, None);
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None) as usize;
                if len > 0 {
                    let mut buf = vec![0u16; len + 1];
                    DragQueryFileW(hdrop, i, Some(&mut buf));
                    files.push(from_wide_slice(&buf));
                }
            }
            let fmt = preferred_drop_effect_fmt();
            if fmt != 0 {
                if let Ok(heff) = GetClipboardData(fmt) {
                    let ptr = GlobalLock(HGLOBAL(heff.0)) as *const u32;
                    if !ptr.is_null() {
                        cut = (*ptr & 2) != 0;
                        let _ = GlobalUnlock(HGLOBAL(heff.0));
                    }
                }
            }
        }
        let _ = CloseClipboard();
        Some((files, cut))
    }
}

/// クリップボードに文字列を入れる。入れられたら true。
pub fn set_clipboard_text(owner: HWND, text: &str) -> bool {
    let w = to_wide(text);
    let bytes = w.len() * 2;
    unsafe {
        if !open_clipboard_retry(owner) {
            return false;
        }
        let mut ok = false;
        let _ = EmptyClipboard();
        if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) {
            let ptr = GlobalLock(hmem) as *mut u16;
            if !ptr.is_null() {
                std::ptr::copy_nonoverlapping(w.as_ptr(), ptr, w.len());
                let _ = GlobalUnlock(hmem);
                // CF_UNICODETEXT = 13
                if SetClipboardData(13, HANDLE(hmem.0)).is_err() {
                    let _ = GlobalFree(hmem);
                } else {
                    ok = true;
                }
            } else {
                let _ = GlobalFree(hmem);
            }
        }
        let _ = CloseClipboard();
        ok
    }
}
