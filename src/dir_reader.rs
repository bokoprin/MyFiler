use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
use crate::computer::{self, is_computer_path, COMPUTER_NAME, COMPUTER_PATH};
use crate::entry::{FileEntry, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, NO_FOLDER_SIZE};
use crate::find::{is_dot_entry, Find};
use crate::winutil::{cmp_logical, combine_path, contains_ascii_ci, contains_bytes, desktop_dir, filetime_to_u64, from_wide_slice, path_equals, tick_ms, to_wide, trim_end_sep};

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
    let find = Find::open(&wpat, &mut data).map_err(|e| format!("フォルダーを開けません: {}", e.message()))?;

    let parent: Arc<str> = Arc::from(full.as_str());
    let mut result = Vec::with_capacity(128);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let attr = data.dwFileAttributes;
        if (show_hidden || (attr & FILE_ATTRIBUTE_HIDDEN) == 0) && !is_dot_entry(&data) {
            let name = from_wide_slice(&data.cFileName);
            let is_dir = (attr & FILE_ATTRIBUTE_DIRECTORY) != 0;
            let size = if is_dir {
                NO_FOLDER_SIZE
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
        if !find.next(&mut data).map_err(|e| format!("読み込みエラー: {}", e.message()))? {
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

/// フォルダー直下のフォルダーを名前順で返す（ツリーとパンくずのメニュー用）。
pub fn read_subfolders(path: &str, show_hidden: bool) -> Result<Vec<FileEntry>, String> {
    let cancel = AtomicBool::new(false);
    let mut dirs = if crate::remote::is_remote(path) {
        crate::remote::read_folder(path, show_hidden, &cancel)?
    } else {
        read_directory(path, show_hidden, &cancel)?
    };
    dirs.retain(|e| e.is_dir && e.location_path.is_none());
    dirs.sort_by(|a, b| cmp_logical(&a.name, &b.name));
    Ok(dirs)
}

enum FilterTerm {
    /// ASCII だけの語（名前を小文字化せずに比べられる）
    AsciiSubstr(Vec<u8>),
    Substr(String),
    Wildcard { chars: Vec<char>, ascii: Option<Vec<u8>> },
}

/// 事前コンパイル済みの名前フィルター（スペース区切りの AND、* ? はワイルドカード）。
/// 絞り込みと名前検索で使う。名前が ASCII ならヒープ確保なしで判定する。
pub struct CompiledFilter {
    terms: Vec<FilterTerm>,
    case_sensitive: bool,
}

impl CompiledFilter {
    pub fn new(filter: &str) -> Self {
        Self::with_case(filter, false)
    }

    pub fn with_case(filter: &str, case_sensitive: bool) -> Self {
        let terms = filter
            .split_whitespace()
            .map(|raw| {
                let term = if case_sensitive { raw.to_string() } else { raw.to_lowercase() };
                if term.contains(['*', '?']) {
                    FilterTerm::Wildcard {
                        chars: term.chars().collect(),
                        ascii: term.is_ascii().then(|| term.into_bytes()),
                    }
                } else if term.is_ascii() && !case_sensitive {
                    FilterTerm::AsciiSubstr(term.into_bytes())
                } else {
                    FilterTerm::Substr(term)
                }
            })
            .collect();
        Self { terms, case_sensitive }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    #[inline]
    pub fn matches(&self, name: &str) -> bool {
        let name_ascii = name.is_ascii();
        let mut lower_cache: Option<String> = None;
        let mut folded = || -> String { if self.case_sensitive { name.to_string() } else { name.to_lowercase() } };
        self.terms.iter().all(|term| match term {
            FilterTerm::AsciiSubstr(needle) => {
                contains_ascii_ci(name.as_bytes(), needle)
                    || (!name_ascii && contains_bytes(lower_cache.get_or_insert_with(&mut folded).as_bytes(), needle))
            }
            FilterTerm::Substr(needle) if self.case_sensitive => name.contains(needle.as_str()),
            FilterTerm::Substr(needle) => {
                !name_ascii && lower_cache.get_or_insert_with(&mut folded).contains(needle.as_str())
            }
            FilterTerm::Wildcard { ascii: Some(pat), .. } if name_ascii => {
                let ci = !self.case_sensitive;
                wildcard_match(pat, name.as_bytes(), b'*', |p, c| {
                    p == b'?' || p == if ci { c.to_ascii_lowercase() } else { c }
                })
            }
            FilterTerm::Wildcard { chars, .. } => {
                let text: Vec<char> = lower_cache.get_or_insert_with(&mut folded).chars().collect();
                wildcard_match(chars, &text, '*', |p, c| p == '?' || p == c)
            }
        })
    }
}

/// ワイルドカード照合。same は「?」の扱いも含めて 1 文字が合うかを返す。
#[inline]
fn wildcard_match<T: Copy + PartialEq>(p: &[T], t: &[T], star: T, same: impl Fn(T, T) -> bool) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None::<usize>, 0usize);
    while ti < t.len() {
        if pi < p.len() && p[pi] == star {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if pi < p.len() && same(p[pi], t[ti]) {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == star)
}

// ---------- 起動時の先読み ----------

pub use crate::directory_watch::DirectoryWatch;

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
    if path.is_empty() || crate::remote::is_remote(path) || { let l = path.to_lowercase(); l.contains(".zip") || l.contains(".7z") || l.contains(".rar") } {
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
            assert!(watch.poll(tick_ms() + 500).is_none());
            (entries, watch)
        };
        let wait = |mut watch: DirectoryWatch| {
            for _ in 0..100 {
                if matches!(watch.poll(tick_ms()), Some(crate::directory_watch::Changes::Names(_))) { return; }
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
        assert!(entries.iter().any(|e| e.is_dir && e.name == "folder" && e.computed_folder_size().is_none()));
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
        assert!(CompiledFilter::new("k*").matches("\u{212A}.txt"));
        assert!(CompiledFilter::new("会議").matches("2026_会議.pdf"));
        assert!(!CompiledFilter::new("会議").matches("report.pdf"));
        assert!(CompiledFilter::with_case("Rep *.TXT", true).matches("Report.TXT"));
        assert!(!CompiledFilter::with_case("rep", true).matches("Report.TXT"));
        assert!(!CompiledFilter::with_case("*.txt", true).matches("Report.TXT"));
        assert!(CompiledFilter::new("K").matches("K.txt"));
    }
}
