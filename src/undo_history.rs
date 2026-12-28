use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use windows::Win32::Foundation::HWND;
use windows::Win32::Storage::FileSystem::{GetFileAttributesExW, GetFileExInfoStandard, WIN32_FILE_ATTRIBUTE_DATA};
use windows::Win32::UI::Shell::{FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOFX_RECYCLEONDELETE};
use windows::core::PCWSTR;
use crate::entry::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT};
use crate::file_ops::{self, OpResult, FO_COPY, FO_DELETE, FO_MOVE, FO_RENAME};
use crate::remote::ops;
use crate::winutil::{combine_path, file_name, filetime_to_u64, log_error, parent_dir, path_equals, to_wide};

#[derive(Clone)]
struct Step {
    path: String,
    restore_to: Option<String>,
    /// 操作直後の内容（名前・属性・サイズ・更新日時）のハッシュ。この起動中だけで比べる。
    fingerprint: u64,
    shell_path: Option<String>,
}

#[derive(Clone)]
struct Entry {
    label: String,
    steps: Vec<Step>,
    /// SSH 接続先での操作なら、接続先と行ったこと
    remote: Option<RemoteSteps>,
    reason: Option<String>,
}

#[derive(Clone)]
pub struct RemoteSteps {
    pub label: String,
    pub host: String,
    pub steps: Vec<ops::Step>,
}

static HISTORY: OnceLock<Mutex<Vec<Entry>>> = OnceLock::new();

fn history() -> &'static Mutex<Vec<Entry>> {
    HISTORY.get_or_init(|| Mutex::new(Vec::new()))
}

pub fn can_undo() -> bool {
    let g = history().lock().unwrap();
    g.last().map(|e| e.reason.is_none()).unwrap_or(false)
}

pub fn description() -> String {
    let g = history().lock().unwrap();
    match g.last() {
        None => "元に戻す".to_string(),
        Some(e) => match &e.reason {
            Some(r) => format!("元に戻せません（{}）", r),
            None => format!("元に戻す：{}", e.label),
        },
    }
}

fn estimate(entry: &Entry) -> usize {
    128 + entry
        .steps
        .iter()
        .map(|s| {
            160 + 2 * (s.path.len()
                + s.restore_to.as_ref().map(|x| x.len()).unwrap_or(0)
                + s.shell_path.as_ref().map(|x| x.len()).unwrap_or(0))
        })
        .sum::<usize>()
        + entry.remote.as_ref().map_or(0, |r| {
            r.steps
                .iter()
                .map(|s| match s {
                    ops::Step::Created { path: p, .. } | ops::Step::Trashed(p) => 120 + p.len(),
                    ops::Step::Moved { from, to, .. } => 120 + from.len() + to.len(),
                })
                .sum()
        })
}

/// SSH 接続先での操作を記録する。
pub fn record_remote(r: RemoteSteps) {
    if !r.steps.is_empty() {
        push_entry(Entry { label: r.label.clone(), steps: Vec::new(), remote: Some(r), reason: None });
    }
}

/// 次に元に戻す操作が SSH 接続先のものなら、履歴から取り出す。
pub fn take_remote() -> Option<RemoteSteps> {
    let mut g = history().lock().unwrap();
    g.last()?.remote.as_ref()?;
    g.pop()?.remote
}

fn push_entry(entry: Entry) {
    const BUDGET: usize = 2 * 1024 * 1024;
    let mut g = history().lock().unwrap();
    if estimate(&entry) > BUDGET {
        g.clear();
        g.push(Entry { label: String::new(), steps: Vec::new(), remote: None, reason: Some("履歴サイズの上限".into()) });
        return;
    }
    g.push(entry);
    while g.len() > 20 || g.iter().map(estimate).sum::<usize>() > BUDGET {
        g.remove(0);
    }
}

pub fn barrier(reason: &str) {
    let mut g = history().lock().unwrap();
    g.clear();
    g.push(Entry { label: String::new(), steps: Vec::new(), remote: None, reason: Some(reason.to_string()) });
}

pub fn record(kind: u32, results: &[OpResult], collision: bool) {
    if results.is_empty() {
        return;
    }
    if collision {
        barrier("上書き・フォルダーの結合");
        return;
    }
    if results.len() > 10_000 {
        barrier("履歴の確認範囲を超えた操作");
        return;
    }
    let mut steps = Vec::with_capacity(results.len());
    let mut remaining = 10_000usize;
    for r in results {
        let Some(dst) = &r.destination else {
            barrier("復元先を取得できない操作");
            return;
        };
        match fingerprint(dst, remaining) {
            Ok((fp, used)) => {
                remaining = remaining.saturating_sub(used);
                steps.push(Step {
                    path: dst.clone(),
                    restore_to: if kind == FO_COPY { None } else { Some(r.source.clone()) },
                    fingerprint: fp,
                    shell_path: r.shell_path.clone(),
                });
            }
            Err(e) => {
                log_error(&format!("UndoHistory.record: {}", e));
                barrier("履歴の確認範囲を超えた操作");
                return;
            }
        }
    }
    let label = match kind {
        FO_COPY => "コピー",
        FO_MOVE => "移動",
        FO_DELETE => "削除",
        _ => "名前の変更",
    };
    push_entry(Entry { label: label.into(), steps, remote: None, reason: None });
}

pub fn record_created_folder(path: &str) {
    match fingerprint(path, 10_000) {
        Ok((fp, _)) => push_entry(Entry {
            label: "フォルダーの作成".into(),
            steps: vec![Step { path: path.to_string(), restore_to: None, fingerprint: fp, shell_path: None }],
            remote: None,
            reason: None,
        }),
        Err(e) => {
            log_error(&format!("UndoHistory.record_created_folder: {}", e));
            barrier("履歴を記録できない操作");
        }
    }
}

fn fingerprint(path: &str, max_items: usize) -> Result<(u64, usize), String> {
    let mut hasher = DefaultHasher::new();
    let mut count = 0usize;
    fn walk(item: &str, rel: &str, depth: usize, max_items: usize, count: &mut usize, hasher: &mut DefaultHasher) -> Result<(), String> {
        if depth > 128 {
            return Err("履歴の確認範囲を超えました。".into());
        }
        *count += 1;
        if *count > max_items {
            return Err("履歴の確認は1操作あたり1万項目までです。".into());
        }
        let w = to_wide(item);
        let mut data = WIN32_FILE_ATTRIBUTE_DATA::default();
        let ok = unsafe { GetFileAttributesExW(PCWSTR(w.as_ptr()), GetFileExInfoStandard, &mut data as *mut _ as *mut _) };
        if ok.is_err() {
            return Err(format!("項目が見つかりません: {}", item));
        }
        let attr = data.dwFileAttributes;
        let is_dir = (attr & FILE_ATTRIBUTE_DIRECTORY) != 0;
        let len = if is_dir { 0u64 } else { ((data.nFileSizeHigh as u64) << 32) | (data.nFileSizeLow as u64) };
        let ft = filetime_to_u64(data.ftLastWriteTime);
        (rel, attr, len, ft).hash(hasher);
        if is_dir && (attr & FILE_ATTRIBUTE_REPARSE_POINT) == 0 {
            let rd = fs::read_dir(item).map_err(|e| e.to_string())?;
            let mut children: Vec<String> = Vec::new();
            for entry in rd {
                let entry = entry.map_err(|e| e.to_string())?;
                children.push(entry.path().to_string_lossy().into_owned());
                if children.len() + *count > max_items {
                    return Err("履歴の確認範囲を超えました。".into());
                }
            }
            children.sort_by_cached_key(|c| c.to_lowercase());
            for child in children {
                let child_rel = if rel.is_empty() {
                    file_name(&child).to_string()
                } else {
                    combine_path(rel, file_name(&child))
                };
                walk(&child, &child_rel, depth + 1, max_items, count, hasher)?;
            }
        }
        Ok(())
    }
    walk(path, "", 0, max_items, &mut count, &mut hasher)?;
    Ok((hasher.finish(), count))
}

fn remove_restored_metadata(recycled: &str, target: &str) {
    let name = file_name(recycled);
    if !name.starts_with("$R") || Path::new(recycled).exists() {
        return;
    }
    let Some(dir) = parent_dir(recycled) else { return };
    let info_path = combine_path(&dir, &format!("$I{}", &name[2..]));
    let Ok(meta) = fs::metadata(&info_path) else { return };
    if meta.len() > 128 * 1024 {
        return;
    }
    let Ok(bytes) = fs::read(&info_path) else { return };
    if bytes.len() < 28 {
        return;
    }
    let version = u64::from_le_bytes(bytes[0..8].try_into().unwrap());
    let offset = match version {
        1 => 24usize,
        2 => 28usize,
        _ => return,
    };
    if (bytes.len() - offset) % 2 != 0 {
        return;
    }
    let u16s: Vec<u16> = bytes[offset..]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let orig = String::from_utf16_lossy(&u16s).trim_end_matches('\0').to_string();
    if path_equals(&orig, target) {
        let _ = fs::remove_file(&info_path);
    }
}

pub fn try_undo(owner: HWND) -> Result<(), String> {
    let mut entry = {
        let mut g = history().lock().unwrap();
        let Some(last) = g.last() else {
            return Err("元に戻す".into());
        };
        if let Some(reason) = &last.reason {
            return Err(format!("元に戻せません（{}）", reason));
        }
        g.pop().unwrap()
    };

    // 全項目を先に検証
    let mut remaining = 10_000usize;
    for step in &entry.steps {
        match fingerprint(&step.path, remaining) {
            Ok((fp, used)) => {
                remaining = remaining.saturating_sub(used);
                if fp != step.fingerprint {
                    let msg = format!("操作後に変更されています。元に戻す処理を中止しました。\n{}", step.path);
                    history().lock().unwrap().push(entry);
                    return Err(msg);
                }
            }
            Err(e) => {
                history().lock().unwrap().push(entry);
                return Err(e);
            }
        }
        if let Some(target) = &step.restore_to {
            if !path_equals(target, &step.path) && Path::new(target).exists() {
                let msg = format!("元の場所に同名の項目があります。上書きせず中止しました。\n{}", target);
                history().lock().unwrap().push(entry);
                return Err(msg);
            }
            if let Some(dest_dir) = parent_dir(target) {
                if !Path::new(&dest_dir).is_dir() {
                    let msg = format!("元のフォルダーが見つかりません。\n{}", target);
                    history().lock().unwrap().push(entry);
                    return Err(msg);
                }
            }
        }
    }

    while let Some(step) = entry.steps.pop() {
        let ok = if let Some(target) = &step.restore_to {
            let src = step.shell_path.as_deref().unwrap_or(&step.path);
            let (moved, _, _) = file_ops::run_shell_file_op(owner, FO_RENAME, &[src.to_string()], Some(target), FOF_ALLOWUNDO.0 as u32);
            if moved && step.path.to_lowercase().contains(r"\$recycle.bin\") {
                remove_restored_metadata(&step.path, target);
            }
            moved
        } else {
            let flags = FOFX_RECYCLEONDELETE.0 | (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0) as u32;
            let (deleted, _, _) = file_ops::run_shell_file_op(owner, FO_DELETE, &[step.path.clone()], None, flags);
            deleted
        };
        if !ok {
            entry.steps.push(step);
            history().lock().unwrap().push(entry);
            return Err("元に戻す処理が中断されました。残りの項目は再実行できます。".into());
        }
    }
    Ok(())
}
