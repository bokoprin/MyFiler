use std::collections::HashMap;
use std::fs::{self, File};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::Storage::FileSystem::LocalFileTimeToFileTime;
use windows::Win32::System::Time::SystemTimeToFileTime;
use crate::entry::{FileEntry, FILE_ATTRIBUTE_DIRECTORY};
use crate::winutil::{combine_path, filetime_to_u64, tick_ms};

/// フォルダーのように中を開けるアーカイブの拡張子。
const ARCHIVE_EXTS: [&str; 3] = [".zip", ".7z", ".rar"];

fn ends_with_ci(path: &str, ext: &str) -> bool {
    path.len() >= ext.len()
        && path.is_char_boundary(path.len() - ext.len())
        && path[path.len() - ext.len()..].eq_ignore_ascii_case(ext)
}

/// ZIP・7z・rar のどれか（拡張子で判定）。
pub fn is_archive(path: &str) -> bool {
    ARCHIVE_EXTS.iter().any(|e| ends_with_ci(path, e))
}

/// ZIP は zip クレート、それ以外は libarchive で読む。
fn is_zip_format(path: &str) -> bool {
    ends_with_ci(path, ".zip")
}

/// path がアーカイブの中（またはアーカイブそのもの）を指していれば、(archive_file, inner) に分ける。
pub fn try_split(path: &str) -> Option<(String, String)> {
    let lower = path.to_lowercase();
    if lower.len() != path.len() {
        // 小文字化で長さが変わる文字があると位置がずれるので、そのときは ASCII だけ小文字にする
        return try_split_ascii(path);
    }
    try_split_with(path, &lower)
}

fn try_split_ascii(path: &str) -> Option<(String, String)> {
    let lower = path.to_ascii_lowercase();
    try_split_with(path, &lower)
}

fn try_split_with(path: &str, lower: &str) -> Option<(String, String)> {
    // 区切り（または末尾）の直前で拡張子が終わる位置を、短い方から順に調べる
    let mut ends: Vec<usize> = Vec::new();
    for ext in ARCHIVE_EXTS {
        let mut from = 0usize;
        while let Some(rel) = lower[from..].find(ext) {
            let end = from + rel + ext.len();
            if end == path.len() || path.as_bytes()[end] == b'\\' || path.as_bytes()[end] == b'/' {
                ends.push(end);
            }
            from = end;
        }
    }
    ends.sort_unstable();
    for end in ends {
        let candidate = &path[..end];
        if Path::new(candidate).is_file() {
            let inner = if end == path.len() {
                String::new()
            } else {
                path[end + 1..].replace('\\', "/").trim_matches('/').to_string()
            };
            return Some((candidate.to_string(), inner));
        }
    }
    None
}

fn decode_zip_name(raw: &[u8]) -> String {
    // UTF-8 として妥当ならそのまま、そうでなければ Shift_JIS (CP932) として解釈
    if let Ok(s) = std::str::from_utf8(raw) {
        s.to_string()
    } else {
        let (cow, _, _) = encoding_rs::SHIFT_JIS.decode(raw);
        cow.into_owned()
    }
}

fn zip_dt_to_filetime(dt: Option<zip::DateTime>) -> u64 {
    let Some(dt) = dt else { return 0 };
    let st = SYSTEMTIME {
        wYear: dt.year(),
        wMonth: dt.month() as u16,
        wDayOfWeek: 0,
        wDay: dt.day() as u16,
        wHour: dt.hour() as u16,
        wMinute: dt.minute() as u16,
        wSecond: dt.second() as u16,
        wMilliseconds: 0,
    };
    let mut local_ft = FILETIME::default();
    let mut utc_ft = FILETIME::default();
    unsafe {
        if SystemTimeToFileTime(&st, &mut local_ft).is_ok()
            && LocalFileTimeToFileTime(&local_ft, &mut utc_ft).is_ok()
        {
            return filetime_to_u64(utc_ft);
        }
    }
    0
}

fn system_time_to_filetime(t: SystemTime) -> u64 {
    let dur = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    // 1601-01-01 から 1970-01-01 は 11644473600 秒
    (dur.as_secs().saturating_add(11_644_473_600))
        .saturating_mul(10_000_000)
        .saturating_add((dur.subsec_nanos() / 100) as u64)
}

#[derive(Clone)]
struct ZipItem {
    name: String,
    is_dir: bool,
    size: u64,
    modified_ft: u64,
}

#[derive(Clone)]
struct ZipIndex {
    stamp: u64,
    length: u64,
    zip_time_ft: u64,
    items: Vec<ZipItem>,
    estimated_bytes: u64,
    last_use: u64,
}

const CACHE_BUDGET: u64 = 8 * 1024 * 1024;
static ZIP_CACHE: OnceLock<Mutex<(u64, HashMap<String, ZipIndex>)>> = OnceLock::new();

fn get_index(zip_file: &str, cancel: &AtomicBool) -> Result<ZipIndex, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    let meta = fs::metadata(zip_file).map_err(|e| format!("アーカイブを開けません: {}", e))?;
    let length = meta.len();
    let stamp = meta.modified().map(system_time_to_filetime).unwrap_or(0);
    let key = zip_file.to_lowercase();

    let cache = ZIP_CACHE.get_or_init(|| Mutex::new((0, HashMap::new())));
    if let Ok(mut guard) = cache.lock() {
        let (clock, map) = &mut *guard;
        if let Some(c) = map.get_mut(&key) {
            if c.stamp == stamp && c.length == length {
                *clock += 1;
                c.last_use = *clock;
                return Ok(c.clone());
            }
        }
        map.remove(&key);
    }

    let (items, estimated_bytes) = if is_zip_format(zip_file) {
        read_zip_items(zip_file, cancel)?
    } else {
        read_libarchive_items(zip_file, cancel)?
    };

    let mut index = ZipIndex {
        stamp,
        length,
        zip_time_ft: stamp,
        items,
        estimated_bytes,
        last_use: 0,
    };

    if estimated_bytes <= CACHE_BUDGET {
        if let Ok(mut guard) = cache.lock() {
            let (clock, map) = &mut *guard;
            map.remove(&key);
            while !map.is_empty()
                && (map.len() >= 8
                    || map.values().map(|v| v.estimated_bytes).sum::<u64>() + estimated_bytes > CACHE_BUDGET)
            {
                if let Some(oldest_k) = map.iter().min_by_key(|(_, v)| v.last_use).map(|(k, _)| k.clone()) {
                    map.remove(&oldest_k);
                } else {
                    break;
                }
            }
            *clock += 1;
            index.last_use = *clock;
            map.insert(key, index.clone());
        }
    }
    Ok(index)
}

fn read_libarchive_items(file: &str, cancel: &AtomicBool) -> Result<(Vec<ZipItem>, u64), String> {
    let mut rd = crate::libarchive::Reader::open(file)?;
    let mut items = Vec::new();
    let mut estimated_bytes = 0u64;
    while let Some(e) = rd.next() {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let e = e?;
        if e.name.is_empty() || e.name == "." {
            continue;
        }
        estimated_bytes += 96 + (e.name.len() as u64) * 2;
        items.push(ZipItem { name: e.name, is_dir: e.is_dir, size: e.size, modified_ft: e.modified_ft });
    }
    Ok((items, estimated_bytes))
}

fn read_zip_items(zip_file: &str, cancel: &AtomicBool) -> Result<(Vec<ZipItem>, u64), String> {
    let file = File::open(zip_file).map_err(|e| format!("ZIP を開けません: {}", e))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("ZIP の読み込みに失敗: {}", e))?;
    let mut items = Vec::with_capacity(archive.len());
    let mut estimated_bytes = 0u64;
    for i in 0..archive.len() {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let entry = archive.by_index_raw(i).map_err(|e| format!("ZIP 項目エラー: {}", e))?;
        let raw_name = decode_zip_name(entry.name_raw()).replace('\\', "/");
        let is_dir = raw_name.ends_with('/');
        let name = raw_name.trim_matches('/').to_string();
        if name.is_empty() {
            continue;
        }
        estimated_bytes += 96 + (name.len() as u64) * 2;
        items.push(ZipItem {
            name,
            is_dir,
            size: entry.size(),
            modified_ft: zip_dt_to_filetime(entry.last_modified()),
        });
    }
    Ok((items, estimated_bytes))
}

/// ZIP 内のフォルダー（inner = "" ならルート）の直下の項目を返す。
pub fn enumerate(zip_file: &str, inner: &str, cancel: &AtomicBool) -> Result<Vec<FileEntry>, String> {
    let index = get_index(zip_file, cancel)?;
    let prefix = if inner.is_empty() { String::new() } else { format!("{}/", inner) };
    let prefix_lower = prefix.to_lowercase();
    let inner_lower = inner.to_lowercase();
    let base_path: Arc<str> = if inner.is_empty() {
        Arc::from(zip_file)
    } else {
        Arc::from(format!("{}\\{}", zip_file, inner.replace('/', "\\")))
    };

    let mut dirs: HashMap<String, (String, u64, bool)> = HashMap::new();
    let mut result = Vec::new();
    let mut found = inner.is_empty();

    for it in &index.items {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let it_lower = it.name.to_lowercase();
        if !inner.is_empty() && it_lower == inner_lower && it.is_dir {
            found = true;
            continue;
        }
        if !it_lower.starts_with(&prefix_lower) {
            continue;
        }
        found = true;
        let rest = &it.name[prefix.len()..];
        if let Some(slash) = rest.find('/') {
            let dn = &rest[..slash];
            let dn_key = dn.to_lowercase();
            dirs.entry(dn_key).or_insert_with(|| (dn.to_string(), index.zip_time_ft, false));
        } else if it.is_dir {
            let dn_key = rest.to_lowercase();
            let entry = dirs.entry(dn_key).or_insert_with(|| (rest.to_string(), it.modified_ft, true));
            if !entry.2 {
                *entry = (rest.to_string(), it.modified_ft, true);
            }
        } else {
            result.push(FileEntry {
                name: rest.to_string(),
                parent_path: Arc::clone(&base_path),
                location_path: None,
                is_dir: false,
                size: it.size,
                computed_folder_size: None,
                modified_ft: it.modified_ft,
                attributes: 0x80, // FILE_ATTRIBUTE_NORMAL
                zip_inner: Some(it.name.clone()),
            });
        }
    }

    if !found {
        return Err(format!("アーカイブの中にフォルダーが見つかりません: {}", inner));
    }

    for (_, (name, ft, _)) in dirs {
        result.push(FileEntry {
            name: name.clone(),
            parent_path: Arc::clone(&base_path),
            location_path: None,
            is_dir: true,
            size: 0,
            computed_folder_size: None,
            modified_ft: ft,
            attributes: FILE_ATTRIBUTE_DIRECTORY,
            zip_inner: Some(format!("{}{}", prefix, name)),
        });
    }
    Ok(result)
}

/// ZIP 内の選択項目を dest_dir へ展開し、展開したトップレベルパスのリストを返す。
pub fn extract(zip_file: &str, inner_paths: &[String], dest_dir: &str) -> Result<Vec<String>, String> {
    fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;
    let dest_root = fs::canonicalize(dest_dir)
        .unwrap_or_else(|_| Path::new(dest_dir).to_path_buf())
        .to_string_lossy()
        .trim_end_matches('\\')
        .to_lowercase()
        + "\\";

    if !is_zip_format(zip_file) {
        return extract_libarchive(zip_file, Some(inner_paths), dest_dir, &dest_root);
    }
    let file = File::open(zip_file).map_err(|e| e.to_string())?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    let names: Vec<String> = (0..archive.len())
        .filter_map(|i| archive.by_index_raw(i).ok().map(|e| decode_zip_name(e.name_raw()).replace('\\', "/")))
        .collect();

    let mut result = Vec::new();
    for inner in inner_paths {
        let inner_lower = inner.to_lowercase();
        let prefix_lower = format!("{}/", inner_lower);
        let cut = inner.rfind('/').map(|i| i + 1).unwrap_or(0);
        let top = combine_path(dest_dir, &inner[cut..].replace('/', "\\"));
        result.push(top.clone());

        for (idx, raw_name) in names.iter().enumerate() {
            let n = raw_name.trim_end_matches('/');
            let n_lower = n.to_lowercase();
            if n_lower != inner_lower && !n_lower.starts_with(&prefix_lower) {
                continue;
            }
            let rel = n[cut..].replace('/', "\\");
            if rel.contains("..") {
                continue;
            }
            let target = combine_path(dest_dir, &rel);
            if raw_name.ends_with('/') {
                let _ = fs::create_dir_all(&target);
                continue;
            }
            if let Some(parent) = Path::new(&target).parent() {
                let _ = fs::create_dir_all(parent);
                if let Ok(canon_parent) = fs::canonicalize(parent) {
                    let cp = canon_parent.to_string_lossy().to_lowercase() + "\\";
                    if !cp.starts_with(&dest_root) && cp != dest_root {
                        continue;
                    }
                }
            }
            if let Ok(mut entry) = archive.by_index(idx) {
                if let Ok(mut out) = File::create(&target) {
                    let _ = io::copy(&mut entry, &mut out);
                }
            }
        }
        if !Path::new(&top).exists() {
            let _ = fs::create_dir_all(&top);
        }
    }
    Ok(result)
}

/// ZIP 全体を dest_dir へ展開する。
pub fn extract_all(zip_file: &str, dest_dir: &str) -> Result<(), String> {
    fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;
    if !is_zip_format(zip_file) {
        let dest_root = fs::canonicalize(dest_dir)
            .unwrap_or_else(|_| Path::new(dest_dir).to_path_buf())
            .to_string_lossy()
            .trim_end_matches('\\')
            .to_lowercase()
            + "\\";
        return extract_libarchive(zip_file, None, dest_dir, &dest_root).map(|_| ());
    }
    let file = File::open(zip_file).map_err(|e| e.to_string())?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        let raw_name = decode_zip_name(entry.name_raw()).replace('\\', "/");
        let rel = raw_name.trim_matches('/').replace('/', "\\");
        if rel.is_empty() || rel.contains("..") {
            continue;
        }
        let target = combine_path(dest_dir, &rel);
        if raw_name.ends_with('/') {
            let _ = fs::create_dir_all(&target);
        } else {
            if let Some(parent) = Path::new(&target).parent() {
                let _ = fs::create_dir_all(parent);
            }
            let mut out = File::create(&target).map_err(|e| e.to_string())?;
            io::copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// libarchive で読む形式の展開。inner_paths が None なら全部。
/// アーカイブは先頭から順にしか読めないので、1 回の読み通しで選択項目すべてを書き出す。
fn extract_libarchive(file: &str, inner_paths: Option<&[String]>, dest_dir: &str, dest_root: &str) -> Result<Vec<String>, String> {
    let selected = inner_paths.unwrap_or(&[]);
    // (選択項目の小文字, 切り取り位置)
    let picks: Vec<(String, usize)> = selected
        .iter()
        .map(|p| (p.to_lowercase(), p.rfind('/').map(|i| i + 1).unwrap_or(0)))
        .collect();
    let mut result: Vec<String> = selected
        .iter()
        .map(|p| {
            let cut = p.rfind('/').map(|i| i + 1).unwrap_or(0);
            combine_path(dest_dir, &p[cut..].replace('/', "\\"))
        })
        .collect();
    let mut rd = crate::libarchive::Reader::open(file)?;
    let mut first_err: Option<String> = None;
    while let Some(e) = rd.next() {
        let e = e?;
        let lower = e.name.to_lowercase();
        let cut = if inner_paths.is_none() {
            Some(0)
        } else {
            picks
                .iter()
                .find(|(p, _)| lower == *p || (lower.starts_with(p.as_str()) && lower.as_bytes().get(p.len()) == Some(&b'/')))
                .map(|(_, c)| *c)
        };
        let Some(cut) = cut else { continue };
        if cut > e.name.len() || !e.name.is_char_boundary(cut) {
            continue;
        }
        let rel = e.name[cut..].replace('/', "\\");
        if rel.is_empty() || rel.split('\\').any(|c| c == "..") {
            continue;
        }
        let target = combine_path(dest_dir, &rel);
        if e.is_dir {
            let _ = fs::create_dir_all(&target);
            continue;
        }
        if let Some(parent) = Path::new(&target).parent() {
            let _ = fs::create_dir_all(parent);
            if let Ok(canon_parent) = fs::canonicalize(parent) {
                let cp = canon_parent.to_string_lossy().trim_start_matches(r"\\?\").to_lowercase() + "\\";
                let root = dest_root.trim_start_matches(r"\\?\");
                if !cp.starts_with(root) && cp != root {
                    continue;
                }
            }
        }
        match File::create(&target) {
            Ok(mut out) => {
                if let Err(err) = rd.copy_data(&mut out) {
                    drop(out);
                    let _ = fs::remove_file(&target);
                    first_err.get_or_insert(err);
                }
            }
            Err(err) => {
                first_err.get_or_insert(err.to_string());
            }
        }
    }
    if let Some(err) = first_err {
        return Err(err);
    }
    for top in &result {
        if !Path::new(top).exists() {
            let _ = fs::create_dir_all(top);
        }
    }
    result.dedup();
    Ok(result)
}

fn temp_root() -> String {
    combine_path(&std::env::temp_dir().to_string_lossy(), "MyFiler")
}

pub fn new_temp_dir() -> String {
    combine_path(&temp_root(), &format!("zip-{}-{}", std::process::id(), tick_ms()))
}

/// 1日以上前の一時展開フォルダーを削除する（起動後にバックグラウンド実行）。
pub fn cleanup_temp() {
    let root = temp_root();
    let Ok(entries) = fs::read_dir(&root) else { return };
    let cutoff = SystemTime::now().checked_sub(Duration::from_secs(86_400));
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let (Some(c), Ok(meta)) = (cutoff, entry.metadata()) {
                if let Ok(mtime) = meta.modified() {
                    if mtime < c {
                        let _ = fs::remove_dir_all(&path);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_ext() {
        assert!(is_archive(r"C:\a\b.ZIP"));
        assert!(is_archive(r"C:\a\b.7z"));
        assert!(is_archive(r"C:\a\b.rar"));
        assert!(!is_archive(r"C:\a\b.tar"));
        assert!(!is_archive("z"));
    }

    /// Windows 標準の tar.exe で 7z を作り、一覧と展開ができることを確かめる。
    #[test]
    fn seven_zip_list_and_extract() {
        let root = std::env::temp_dir().join(format!("myfiler-7z-test-{}", std::process::id()));
        let src = root.join("src");
        fs::create_dir_all(src.join("sub").join("深い")).unwrap();
        fs::write(src.join("a.txt"), "hello").unwrap();
        fs::write(src.join("sub").join("深い").join("b.txt"), "日本語").unwrap();
        let arc = root.join("t.7z");
        let ok = std::process::Command::new(r"C:\Windows\System32\tar.exe")
            .args(["--format", "7zip", "-cf"])
            .arg(&arc)
            .args(["a.txt", "sub"])
            .current_dir(&src)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            let _ = fs::remove_dir_all(&root);
            return; // tar.exe が無い環境では確かめない
        }
        let arc_s = arc.to_string_lossy().to_string();
        let cancel = AtomicBool::new(false);

        let top = enumerate(&arc_s, "", &cancel).unwrap();
        let mut names: Vec<(String, bool)> = top.iter().map(|e| (e.name.clone(), e.is_dir)).collect();
        names.sort();
        assert_eq!(names, vec![("a.txt".to_string(), false), ("sub".to_string(), true)]);
        let deep = enumerate(&arc_s, "sub/深い", &cancel).unwrap();
        assert_eq!(deep.len(), 1);
        assert_eq!(deep[0].name, "b.txt");
        assert_eq!(deep[0].size, "日本語".len() as u64);

        let inner = format!(r"{}\sub", arc_s);
        assert_eq!(try_split(&inner), Some((arc_s.clone(), "sub".to_string())));

        let out = root.join("out").to_string_lossy().to_string();
        let tops = extract(&arc_s, &["sub/深い".to_string()], &out).unwrap();
        assert_eq!(tops, vec![combine_path(&out, "深い")]);
        assert_eq!(fs::read_to_string(Path::new(&out).join("深い").join("b.txt")).unwrap(), "日本語");

        let all = root.join("all").to_string_lossy().to_string();
        extract_all(&arc_s, &all).unwrap();
        assert_eq!(fs::read_to_string(Path::new(&all).join("a.txt")).unwrap(), "hello");
        assert!(Path::new(&all).join("sub").join("深い").join("b.txt").is_file());
        let _ = fs::remove_dir_all(&root);
    }
}
