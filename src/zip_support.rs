use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::Storage::FileSystem::LocalFileTimeToFileTime;
use windows::Win32::System::Time::SystemTimeToFileTime;
use crate::entry::FileEntry;
use crate::winutil::{combine_path, ends_with_ignore_ascii_case, filetime_to_u64, tick_ms};

/// フォルダーのように中を開けるアーカイブの拡張子。
const ARCHIVE_EXTS: [&str; 3] = [".zip", ".7z", ".rar"];

/// 展開時の Zip Bomb 防止上限（1ファイルあたり 512 MiB、1回の展開合計 2 GiB）。
const EXTRACT_MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;
const EXTRACT_MAX_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// ZIP・7z・rar のどれか（拡張子で判定）。
pub fn is_archive(path: &str) -> bool {
    ARCHIVE_EXTS.iter().any(|e| ends_with_ignore_ascii_case(path, e))
}

/// ZIP は zip クレート、それ以外は libarchive で読む。
fn is_zip_format(path: &str) -> bool {
    ends_with_ignore_ascii_case(path, ".zip")
}

/// path がアーカイブの中（またはアーカイブそのもの）を指していれば、(archive_file, inner) に分ける。
pub fn try_split(path: &str) -> Option<(String, String)> {
    let lower = path.to_lowercase();
    if lower.len() != path.len() {
        return try_split_with(path, &path.to_ascii_lowercase());
    }
    try_split_with(path, &lower)
}

fn try_split_with(path: &str, lower: &str) -> Option<(String, String)> {
    let mut ends: Vec<usize> = Vec::new();
    for ext in ARCHIVE_EXTS {
        let mut from = 0usize;
        while from <= lower.len() {
            let Some(rel) = lower[from..].find(ext) else { break };
            let end = from + rel + ext.len();
            if path.is_char_boundary(end)
                && (end == path.len() || path.as_bytes()[end] == b'\\' || path.as_bytes()[end] == b'/')
            {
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

/// アーカイブ内の相対パスを検証・正規化する（Zip Slip / パストラバーサル / 絶対パスを拒否）。
fn sanitize_rel_path(rel_slash: &str) -> Option<String> {
    let trimmed = rel_slash.trim_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    for seg in trimmed.split('/') {
        if seg.trim_end_matches([' ', '.']).is_empty() || seg.contains(':') || seg.contains('\0') {
            return None;
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\\"))
    }
}

fn canonical_dir_prefix(dir: &Path) -> Option<String> {
    let canon = fs::canonicalize(dir).ok()?;
    let s = canon.to_string_lossy();
    let norm = s.strip_prefix(r"\\?\").unwrap_or(&s).trim_end_matches('\\').to_lowercase();
    Some(format!("{}\\", norm))
}

fn is_under_dest_root(parent: &Path, dest_root_prefix: &str) -> bool {
    let Some(cp) = canonical_dir_prefix(parent) else {
        return false;
    };
    cp.starts_with(dest_root_prefix)
}

fn decode_zip_name(raw: &[u8]) -> String {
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

/// アーカイブ内のフォルダー（inner = "" ならルート）の直下の項目を返す。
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
        if !it.name.is_char_boundary(prefix.len()) {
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
            zip_inner: Some(format!("{}{}", prefix, name)),
        });
    }
    Ok(result)
}

struct ExtractWriter {
    file: File,
    written: u64,
    remaining_total: u64,
}

impl Write for ExtractWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let next = self.written.saturating_add(data.len() as u64);
        if next > EXTRACT_MAX_FILE_BYTES {
            return Err(io::Error::other("展開後のファイルサイズが上限（512 MiB）を超えています"));
        }
        if next > self.remaining_total {
            return Err(io::Error::other("展開後の合計サイズが上限（2 GiB）を超えています"));
        }
        let n = self.file.write(data)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

fn extract_file(
    target: &Path,
    total_written: &mut u64,
    write_entry: impl FnOnce(&mut ExtractWriter) -> Result<(), String>,
) -> Result<(), String> {
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let temp = target.with_file_name(format!(
        ".myfiler-extract-{}-{}-{}.tmp",
        std::process::id(),
        tick_ms(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed),
    ));
    // 完了したファイルだけを展開先へ移動し、途中で失敗した場合は既存ファイルを保持する。
    let file = OpenOptions::new().write(true).create_new(true).open(&temp)
        .map_err(|e| e.to_string())?;
    let mut writer = ExtractWriter {
        file,
        written: 0,
        remaining_total: EXTRACT_MAX_TOTAL_BYTES.saturating_sub(*total_written),
    };
    let result = write_entry(&mut writer).and_then(|_| writer.flush().map_err(|e| e.to_string()));
    let written = writer.written;
    drop(writer);
    let result = result.and_then(|_| fs::rename(&temp, target).map_err(|e| e.to_string()));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    } else {
        *total_written += written;
    }
    result
}

/// アーカイブ内の選択項目を dest_dir へ展開し、展開したトップレベルパスのリストを返す。
pub fn extract(zip_file: &str, inner_paths: &[String], dest_dir: &str) -> Result<Vec<String>, String> {
    fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;
    let dest_root = canonical_dir_prefix(Path::new(dest_dir))
        .ok_or_else(|| "展開先フォルダーを確認できません".to_string())?;

    if !is_zip_format(zip_file) {
        return extract_libarchive(zip_file, Some(inner_paths), dest_dir, &dest_root);
    }
    let file = File::open(zip_file).map_err(|e| e.to_string())?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    let names: Vec<String> = (0..archive.len())
        .filter_map(|i| archive.by_index_raw(i).ok().map(|e| decode_zip_name(e.name_raw()).replace('\\', "/")))
        .collect();

    let mut result = Vec::new();
    let mut total_written = 0u64;
    for inner in inner_paths {
        let inner_lower = inner.to_lowercase();
        let prefix_lower = format!("{}/", inner_lower);
        let cut = inner.rfind('/').map(|i| i + 1).unwrap_or(0);
        let Some(top_rel) = sanitize_rel_path(&inner[cut..]) else {
            continue;
        };
        let top = combine_path(dest_dir, &top_rel);
        result.push(top.clone());

        for (idx, raw_name) in names.iter().enumerate() {
            let n = raw_name.trim_end_matches('/');
            let n_lower = n.to_lowercase();
            if n_lower != inner_lower && !n_lower.starts_with(&prefix_lower) {
                continue;
            }
            if cut > n.len() || !n.is_char_boundary(cut) {
                continue;
            }
            let Some(rel) = sanitize_rel_path(&n[cut..]) else {
                continue;
            };
            let target = combine_path(dest_dir, &rel);
            if raw_name.ends_with('/') {
                let _ = fs::create_dir_all(&target);
                continue;
            }
            if let Some(parent) = Path::new(&target).parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                if !is_under_dest_root(parent, &dest_root) {
                    return Err(format!("展開先が不正です: {}", raw_name));
                }
            }
            let mut entry = archive.by_index(idx).map_err(|e| e.to_string())?;
            extract_file(Path::new(&target), &mut total_written, |out| {
                io::copy(&mut entry, out).map(|_| ()).map_err(|e| e.to_string())
            })?;
        }
        if !Path::new(&top).exists() {
            let _ = fs::create_dir_all(&top);
        }
    }
    Ok(result)
}

/// アーカイブ全体を dest_dir へ展開する。
pub fn extract_all(zip_file: &str, dest_dir: &str) -> Result<(), String> {
    fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;
    let dest_root = canonical_dir_prefix(Path::new(dest_dir))
        .ok_or_else(|| "展開先フォルダーを確認できません".to_string())?;
    if !is_zip_format(zip_file) {
        return extract_libarchive(zip_file, None, dest_dir, &dest_root).map(|_| ());
    }
    let file = File::open(zip_file).map_err(|e| e.to_string())?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    let mut total_written = 0u64;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        let raw_name = decode_zip_name(entry.name_raw()).replace('\\', "/");
        let Some(rel) = sanitize_rel_path(&raw_name) else {
            continue;
        };
        let target = combine_path(dest_dir, &rel);
        if raw_name.ends_with('/') {
            let _ = fs::create_dir_all(&target);
        } else {
            if let Some(parent) = Path::new(&target).parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                if !is_under_dest_root(parent, &dest_root) {
                    return Err(format!("展開先が不正です: {}", raw_name));
                }
            }
            extract_file(Path::new(&target), &mut total_written, |out| {
                io::copy(&mut entry, out).map(|_| ()).map_err(|e| e.to_string())
            })?;
        }
    }
    Ok(())
}

/// libarchive で読む形式の展開。inner_paths が None なら全部。
fn extract_libarchive(file: &str, inner_paths: Option<&[String]>, dest_dir: &str, dest_root: &str) -> Result<Vec<String>, String> {
    let selected = inner_paths.unwrap_or(&[]);
    let picks: Vec<(String, usize)> = selected
        .iter()
        .map(|p| (p.to_lowercase(), p.rfind('/').map(|i| i + 1).unwrap_or(0)))
        .collect();
    let mut result: Vec<String> = selected
        .iter()
        .filter_map(|p| {
            let cut = p.rfind('/').map(|i| i + 1).unwrap_or(0);
            sanitize_rel_path(&p[cut..]).map(|rel| combine_path(dest_dir, &rel))
        })
        .collect();
    let mut rd = crate::libarchive::Reader::open(file)?;
    let mut first_err: Option<String> = None;
    let mut total_written = 0u64;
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
        let Some(rel) = sanitize_rel_path(&e.name[cut..]) else {
            continue;
        };
        let target = combine_path(dest_dir, &rel);
        if e.is_dir {
            let _ = fs::create_dir_all(&target);
            continue;
        }
        if let Some(parent) = Path::new(&target).parent() {
            if let Err(err) = fs::create_dir_all(parent) {
                first_err.get_or_insert(err.to_string());
                continue;
            }
            if !is_under_dest_root(parent, dest_root) {
                first_err.get_or_insert_with(|| format!("展開先が不正です: {}", e.name));
                continue;
            }
        }
        if e.size > EXTRACT_MAX_FILE_BYTES {
            first_err.get_or_insert_with(|| "展開後のファイルサイズが上限（512MB）を超えています".into());
            continue;
        }
        let remaining = EXTRACT_MAX_TOTAL_BYTES - total_written;
        if e.size > remaining {
            return Err("展開後の合計サイズが上限（2 GiB）を超えています".into());
        }
        if let Err(err) = extract_file(Path::new(&target), &mut total_written, |out| rd.copy_data(out)) {
            first_err.get_or_insert(err);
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
        assert!(!is_archive("あ"));
    }

    #[test]
    fn zip_slip_sanitization() {
        assert_eq!(sanitize_rel_path("a/b/c.txt"), Some(r"a\b\c.txt".to_string()));
        assert_eq!(sanitize_rel_path("foo..bar.txt"), Some("foo..bar.txt".to_string()));
        assert_eq!(sanitize_rel_path("../evil.txt"), None);
        assert_eq!(sanitize_rel_path(".. /evil.txt"), None);
        assert_eq!(sanitize_rel_path("a/../../evil.txt"), None);
        assert_eq!(sanitize_rel_path("C:/Windows/evil.txt"), None);
        assert_eq!(sanitize_rel_path(""), None);
        assert_eq!(sanitize_rel_path("./"), None);
    }

    #[test]
    fn failed_extract_keeps_existing_file() {
        let root = std::env::temp_dir().join(format!("myfiler-extract-test-{}-{}", std::process::id(), tick_ms()));
        fs::create_dir(&root).unwrap();
        let target = root.join("file.txt");
        fs::write(&target, b"original").unwrap();
        let mut total = EXTRACT_MAX_TOTAL_BYTES - 3;

        let failed = extract_file(&target, &mut total, |out| {
            out.write_all(b"new").map_err(|e| e.to_string())?;
            out.write_all(b"!").map_err(|e| e.to_string())
        });
        assert!(failed.is_err());
        assert_eq!(fs::read(&target).unwrap(), b"original");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        assert_eq!(total, EXTRACT_MAX_TOTAL_BYTES - 3);

        extract_file(&target, &mut total, |out| out.write_all(b"new").map_err(|e| e.to_string())).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert_eq!(total, EXTRACT_MAX_TOTAL_BYTES);
        fs::remove_file(&target).unwrap();
        fs::remove_dir(&root).unwrap();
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
            return;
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
