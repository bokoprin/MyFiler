use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_NO_MORE_FILES, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
    FIND_FIRST_EX_LARGE_FETCH, WIN32_FIND_DATAW,
};
use crate::computer::{self, is_computer_path, COMPUTER_NAME, COMPUTER_PATH};
use crate::entry::{FileEntry, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN};
use crate::winutil::{combine_path, desktop_dir, filetime_to_u64, from_wide_slice, path_equals, tick_ms, to_wide, trim_end_sep};

/// 高速ディレクトリ列挙（FindFirstFileExW + FindExInfoBasic + FIND_FIRST_EX_LARGE_FETCH）。
pub fn read_directory(path: &str, show_hidden: bool, cancel: &AtomicBool) -> Result<Vec<FileEntry>, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    if is_computer_path(Some(path)) {
        let drives = computer::read_drives();
        let parent: Arc<str> = Arc::from(COMPUTER_PATH);
        let mut out = Vec::with_capacity(drives.len());
        for d in drives {
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            out.push(FileEntry {
                name: d.name,
                parent_path: Arc::clone(&parent),
                location_path: Some(d.root),
                is_dir: true,
                size: 0,
                computed_folder_size: None,
                modified_ft: 0,
                attributes: FILE_ATTRIBUTE_DIRECTORY,
                zip_inner: None,
            });
        }
        return Ok(out);
    }

    let full = std::fs::canonicalize(path)
        .ok()
        .and_then(|p| {
            let s = p.to_string_lossy().into_owned();
            // \\?\C:\... のプレフィックスを通常のパスに戻す（\\?\UNC\server\share -> \\server\share）
            if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
                Some(format!(r"\\{}", rest))
            } else if let Some(rest) = s.strip_prefix(r"\\?\") {
                Some(rest.to_string())
            } else {
                Some(s)
            }
        })
        .unwrap_or_else(|| path.to_string());

    let pattern = combine_path(&full, "*");
    let wpat = to_wide(&pattern);
    let mut data = WIN32_FIND_DATAW::default();
    let handle: HANDLE = unsafe {
        FindFirstFileExW(
            PCWSTR(wpat.as_ptr()),
            FindExInfoBasic,
            &mut data as *mut _ as *mut _,
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    }
    .map_err(|e| format!("フォルダーを開けません: {}", e.message()))?;

    if handle == INVALID_HANDLE_VALUE {
        return Err(format!("フォルダーを開けません: {}", full));
    }

    struct FindGuard(HANDLE);
    impl Drop for FindGuard {
        fn drop(&mut self) {
            unsafe { let _ = FindClose(self.0); }
        }
    }
    let _guard = FindGuard(handle);

    let parent: Arc<str> = Arc::from(full.as_str());
    let mut result = Vec::with_capacity(128);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let name = from_wide_slice(&data.cFileName);
        if name != "." && name != ".." {
            let attr = data.dwFileAttributes;
            if show_hidden || (attr & FILE_ATTRIBUTE_HIDDEN) == 0 {
                let is_dir = (attr & FILE_ATTRIBUTE_DIRECTORY) != 0;
                let size = if is_dir {
                    0
                } else {
                    ((data.nFileSizeHigh as u64) << 32) | (data.nFileSizeLow as u64)
                };
                result.push(FileEntry {
                    name,
                    parent_path: Arc::clone(&parent),
                    location_path: None,
                    is_dir,
                    size,
                    computed_folder_size: None,
                    modified_ft: filetime_to_u64(data.ftLastWriteTime),
                    attributes: attr,
                    zip_inner: None,
                });
            }
        }
        let next = unsafe { FindNextFileW(handle, &mut data) };
        if next.is_err() {
            let err = unsafe { GetLastError() };
            if err != ERROR_NO_MORE_FILES {
                return Err(format!("読み込みエラー (code={})", err.0));
            }
            break;
        }
    }

    if !desktop_dir().is_empty() && path_equals(&full, desktop_dir()) {
        result.push(FileEntry {
            name: COMPUTER_NAME.to_string(),
            parent_path: Arc::clone(&parent),
            location_path: Some(COMPUTER_PATH.to_string()),
            is_dir: false,
            size: 0,
            computed_folder_size: None,
            modified_ft: 0,
            attributes: 0,
            zip_inner: None,
        });
    }
    Ok(result)
}

/// 絞り込みマッチャー：スペース区切りで AND、* / ? を含む語はワイルドカード、それ以外は部分一致（大文字小文字区別なし）。
pub fn matches_filter(name: &str, filter: &str) -> bool {
    let trimmed = filter.trim();
    if trimmed.is_empty() {
        return true;
    }
    let name_lower = name.to_lowercase();
    for term in trimmed.split_whitespace() {
        let t = term.to_lowercase();
        if t.contains('*') || t.contains('?') {
            if !wildcard_match(&t, &name_lower) {
                return false;
            }
        } else if !name_lower.contains(&t) {
            return false;
        }
    }
    true
}

pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None::<usize>, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

// ---------- 起動時の先読み ----------

struct PrefetchedItem {
    show_hidden: bool,
    stamp: u64,
    handle: Option<std::thread::JoinHandle<Result<Vec<FileEntry>, String>>>,
}

static PREFETCHED: OnceLock<Mutex<HashMap<String, PrefetchedItem>>> = OnceLock::new();

fn key_of(path: &str) -> String {
    if is_computer_path(Some(path)) {
        return COMPUTER_PATH.to_lowercase();
    }
    trim_end_sep(path).to_lowercase()
}

pub fn prefetch(path: &str, show_hidden: bool) {
    if path.is_empty() || { let l = path.to_lowercase(); l.contains(".zip") || l.contains(".7z") || l.contains(".rar") } {
        return;
    }
    let key = key_of(path);
    let p_owned = path.to_string();
    // 存在確認もこのスレッドで行う（起動処理はこの関数の戻りを待つため、WSL やネットワーク上のパスで待たせない）
    let handle = std::thread::spawn(move || {
        if !is_computer_path(Some(&p_owned)) && !Path::new(&p_owned).exists() {
            return Err("not found".to_string());
        }
        let cancel = AtomicBool::new(false);
        read_directory(&p_owned, show_hidden, &cancel)
    });
    let map = PREFETCHED.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(mut g) = map.lock() {
        g.insert(
            key,
            PrefetchedItem {
                show_hidden,
                stamp: tick_ms(),
                handle: Some(handle),
            },
        );
    }
}

pub fn take_prefetched(path: &str, show_hidden: bool) -> Option<Result<Vec<FileEntry>, String>> {
    let map = PREFETCHED.get_or_init(|| Mutex::new(HashMap::new()));
    let item = map.lock().ok()?.remove(&key_of(path))?;
    if item.show_hidden != show_hidden || tick_ms().saturating_sub(item.stamp) > 5000 {
        return None;
    }
    item.handle.and_then(|h| h.join().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_matching() {
        assert!(matches_filter("report_2026.pdf", ""));
        assert!(matches_filter("report_2026.pdf", "rep 2026"));
        assert!(!matches_filter("report_2026.pdf", "rep 2025"));
        assert!(matches_filter("report_2026.pdf", "*.pdf"));
        assert!(!matches_filter("report_2026.txt", "*.pdf"));
        assert!(matches_filter("abc.txt", "a?c.*"));
    }
}
