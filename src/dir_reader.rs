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
use crate::entry::{FileEntry, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, NO_FOLDER_SIZE};
use crate::winutil::{combine_path, contains_ascii_ci, desktop_dir, filetime_to_u64, from_wide_slice, path_equals, tick_ms, to_wide, trim_end_sep};

#[inline]
fn is_dot_or_dotdot_u16(c: &[u16]) -> bool {
    c[0] == b'.' as u16 && (c[1] == 0 || (c[1] == b'.' as u16 && c[2] == 0))
}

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
                location_path: Some(d.root.into_boxed_str()),
                zip_inner: None,
                is_dir: true,
                size: NO_FOLDER_SIZE,
                modified_ft: 0,
            });
        }
        return Ok(out);
    }

    let full = trim_end_sep(path).to_string();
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
        let attr = data.dwFileAttributes;
        if (show_hidden || (attr & FILE_ATTRIBUTE_HIDDEN) == 0) && !is_dot_or_dotdot_u16(&data.cFileName) {
            let name = from_wide_slice(&data.cFileName);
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
                zip_inner: None,
                is_dir,
                size,
                modified_ft: filetime_to_u64(data.ftLastWriteTime),
            });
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
            location_path: Some(COMPUTER_PATH.into()),
            zip_inner: None,
            is_dir: false,
            size: NO_FOLDER_SIZE,
            modified_ft: 0,
        });
    }
    Ok(result)
}

enum FilterTerm {
    AsciiSubstr(Vec<u8>),
    UnicodeSubstr(String),
    AsciiWildcard(Vec<u8>),
    UnicodeWildcard(Vec<char>),
}

/// 事前コンパイル済み絞り込みフィルタ（大量エントリに対してゼロアロケーションで高速判定）。
pub struct CompiledFilter {
    terms: Vec<FilterTerm>,
}

impl CompiledFilter {
    pub fn new(filter: &str) -> Self {
        let mut terms = Vec::new();
        for raw in filter.split_whitespace() {
            let has_wild = raw.contains('*') || raw.contains('?');
            if raw.is_ascii() {
                let lower: Vec<u8> = raw.bytes().map(|b| b.to_ascii_lowercase()).collect();
                if has_wild {
                    terms.push(FilterTerm::AsciiWildcard(lower));
                } else {
                    terms.push(FilterTerm::AsciiSubstr(lower));
                }
            } else {
                let lower = raw.to_lowercase();
                if has_wild {
                    terms.push(FilterTerm::UnicodeWildcard(lower.chars().collect()));
                } else {
                    terms.push(FilterTerm::UnicodeSubstr(lower));
                }
            }
        }
        Self { terms }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    #[inline]
    pub fn matches(&self, name: &str) -> bool {
        if self.terms.is_empty() {
            return true;
        }
        let mut lower_cache: Option<String> = None;
        for term in &self.terms {
            match term {
                FilterTerm::AsciiSubstr(needle) => {
                    if !contains_ascii_ci(name.as_bytes(), needle) {
                        if name.is_ascii() {
                            return false;
                        }
                        let lc = lower_cache.get_or_insert_with(|| name.to_lowercase());
                        if !crate::winutil::contains_bytes(lc.as_bytes(), needle) {
                            return false;
                        }
                    }
                }
                FilterTerm::AsciiWildcard(pat) => {
                    if name.is_ascii() {
                        if !wildcard_match_ascii_ci(pat, name.as_bytes()) {
                            return false;
                        }
                    } else {
                        let lc = lower_cache.get_or_insert_with(|| name.to_lowercase());
                        let p: Vec<char> = pat.iter().map(|&b| b as char).collect();
                        if !wildcard_match_chars(&p, lc) {
                            return false;
                        }
                    }
                }
                FilterTerm::UnicodeSubstr(needle) => {
                    let lc = lower_cache.get_or_insert_with(|| name.to_lowercase());
                    if !lc.contains(needle.as_str()) {
                        return false;
                    }
                }
                FilterTerm::UnicodeWildcard(pat) => {
                    let lc = lower_cache.get_or_insert_with(|| name.to_lowercase());
                    if !wildcard_match_chars(pat, lc) {
                        return false;
                    }
                }
            }
        }
        true
    }
}

#[inline]
fn wildcard_match_ascii_ci(p: &[u8], t: &[u8]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None::<usize>, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi] == t[ti].to_ascii_lowercase()) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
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
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

fn wildcard_match_chars(p: &[char], text: &str) -> bool {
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

pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    wildcard_match_chars(&p, text)
}

// ---------- 起動時の先読み ----------

// 列挙前に監視を開始し、次の一覧が届くまで通知を保持する。
pub struct DirectoryWatch {
    handle: Option<isize>,
    next_check: u64,
}

impl DirectoryWatch {
    fn new(path: &str) -> Self {
        use windows::Win32::Storage::FileSystem::*;
        let filter = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME
            | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_LAST_WRITE
            | FILE_NOTIFY_CHANGE_ATTRIBUTES | FILE_NOTIFY_CHANGE_CREATION;
        let handle = unsafe {
            FindFirstChangeNotificationW(PCWSTR(to_wide(path).as_ptr()), false, filter)
        }.ok().map(|h| h.0 as isize);
        Self { handle, next_check: tick_ms() + if handle.is_some() { 200 } else { 3000 } }
    }

    pub fn due(&mut self, now: u64) -> bool {
        use windows::Win32::Foundation::WAIT_TIMEOUT;
        use windows::Win32::System::Threading::WaitForSingleObject;
        if now < self.next_check {
            return false;
        }
        if let Some(raw) = self.handle {
            if unsafe { WaitForSingleObject(HANDLE(raw as *mut _), 0) } == WAIT_TIMEOUT {
                return false;
            }
        }
        // 通知非対応の共有フォルダーや再読み込み失敗時は間隔を空けて再試行。
        self.next_check = now + 3000;
        true
    }
}

impl Drop for DirectoryWatch {
    fn drop(&mut self) {
        if let Some(raw) = self.handle {
            unsafe {
                let _ = windows::Win32::Storage::FileSystem::FindCloseChangeNotification(HANDLE(raw as *mut _));
            }
        }
    }
}

type WatchedDirectory = Result<(Vec<FileEntry>, Option<DirectoryWatch>), String>;

pub fn read_watched(path: &str, show_hidden: bool, cancel: &AtomicBool) -> WatchedDirectory {
    let watch = (!is_computer_path(Some(path))).then(|| DirectoryWatch::new(path));
    read_directory(path, show_hidden, cancel).map(|entries| (entries, watch))
}

struct PrefetchedItem {
    show_hidden: bool,
    stamp: u64,
    handle: Option<std::thread::JoinHandle<WatchedDirectory>>,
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
    let handle = std::thread::spawn(move || {
        if !is_computer_path(Some(&p_owned)) && !Path::new(&p_owned).exists() {
            return Err("not found".to_string());
        }
        let cancel = AtomicBool::new(false);
        read_watched(&p_owned, show_hidden, &cancel)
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

pub fn take_prefetched(path: &str, show_hidden: bool) -> Option<WatchedDirectory> {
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
    fn watch_tracks_changes_across_snapshots() {
        use std::{fs, thread, time::Duration};
        let dir = std::env::temp_dir().join(format!("MyFiler-watch-{}-{}", std::process::id(), tick_ms()));
        fs::create_dir(&dir).unwrap();
        let file = dir.join("test.txt");
        let renamed = dir.join("renamed.txt");
        let folder = dir.join("folder");
        let cancel = AtomicBool::new(false);
        let snapshot = || {
            let (entries, watch) = read_watched(dir.to_str().unwrap(), true, &cancel).unwrap();
            let mut watch = watch.unwrap();
            assert!(watch.handle.is_some());
            assert!(!watch.due(tick_ms() + 500));
            (entries, watch)
        };
        let wait = |mut watch: DirectoryWatch| {
            for _ in 0..100 {
                if watch.due(tick_ms()) { return; }
                thread::sleep(Duration::from_millis(20));
            }
            panic!("change notification timed out");
        };
        let (_, watch) = snapshot();
        fs::write(&file, b"a").unwrap();
        wait(watch);
        let (entries, watch) = snapshot();
        assert_eq!(entries[0].size, 1);
        fs::write(&file, b"changed").unwrap();
        wait(watch);
        let (entries, watch) = snapshot();
        assert_eq!(entries[0].size, 7);
        fs::rename(&file, &renamed).unwrap();
        wait(watch);
        let (entries, watch) = snapshot();
        assert_eq!(entries[0].name, "renamed.txt");
        fs::create_dir(&folder).unwrap();
        wait(watch);
        let (entries, watch) = snapshot();
        assert!(entries.iter().any(|e| e.is_dir && e.name == "folder"));
        fs::remove_file(renamed).unwrap();
        fs::remove_dir(folder).unwrap();
        wait(watch);
        assert!(snapshot().0.is_empty());
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn filter_matching() {
        assert!(CompiledFilter::new("").matches("report_2026.pdf"));
        assert!(CompiledFilter::new("rep 2026").matches("report_2026.pdf"));
        assert!(!CompiledFilter::new("rep 2025").matches("report_2026.pdf"));
        assert!(CompiledFilter::new("*.pdf").matches("report_2026.pdf"));
        assert!(!CompiledFilter::new("*.pdf").matches("report_2026.txt"));
        assert!(CompiledFilter::new("a?c.*").matches("abc.txt"));
        assert!(CompiledFilter::new("会議 *.pdf").matches("2026_会議資料.PDF"));
        assert!(CompiledFilter::new("K").matches("K.txt"));
    }
}
