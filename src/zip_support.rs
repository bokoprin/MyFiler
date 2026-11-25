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

pub fn is_zip(path: &str) -> bool {
    path.len() >= 4 && path[path.len() - 4..].eq_ignore_ascii_case(".zip")
}

/// path が ZIP の中（または ZIP そのもの）を指していれば、(zip_file, inner) に分ける。
pub fn try_split(path: &str) -> Option<(String, String)> {
    let lower = path.to_lowercase();
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find(".zip") {
        let end = from + rel + 4;
        if end == path.len() || path.as_bytes()[end] == b'\\' || path.as_bytes()[end] == b'/' {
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
        from = end;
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
    let meta = fs::metadata(zip_file).map_err(|e| format!("ZIP を開けません: {}", e))?;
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
        return Err(format!("ZIP の中にフォルダーが見つかりません: {}", inner));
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
