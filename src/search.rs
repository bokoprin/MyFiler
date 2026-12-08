//! 今のフォルダー以下をマルチスレッド並列走査（スレッドローカルスタック＋ワークシェアリング）で高速に探す。
//! 非正規表現 grep は UTF-8 / Shift_JIS ともにデコード不要のゼロコピー生バイト検索を実行する。
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use regex::{Regex, RegexBuilder};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
    FIND_FIRST_EX_LARGE_FETCH, WIN32_FIND_DATAW,
};
use crate::entry::{
    FileEntry, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_REPARSE_POINT,
    NO_FOLDER_SIZE,
};
use crate::winutil::{
    combine_path, combine_path_into, contains_ascii_ci, contains_bytes, filetime_to_u64,
    from_wide_slice, to_wide_into,
};

const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
/// これより大きいファイルは中身を調べない
pub const GREP_MAX_BYTES: u64 = 32 * 1024 * 1024;
/// 結果がこれを超えたら打ち切る
pub const MAX_RESULTS: usize = 100_000;
/// .gz を展開したときに読む上限
const GZ_MAX_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct SearchOptions {
    pub case_sensitive: bool,
    pub regex: bool,
    /// ファイルの中身を探す（名前ではなく）
    pub grep: bool,
}

/// 検索結果タブが持つ情報。
#[derive(Clone, Debug)]
pub struct SearchInfo {
    pub root: String,
    pub query: String,
    pub opts: SearchOptions,
    pub complete: bool,
    pub truncated: bool,
    pub scanned_dirs: u64,
    pub error: Option<String>,
    pub everything: bool,
}

impl SearchInfo {
    pub fn new(root: String, query: String, opts: SearchOptions) -> Self {
        Self { root, query, opts, complete: false, truncated: false, scanned_dirs: 0, error: None, everything: false }
    }

    pub fn tab_title(&self) -> String {
        let chars: Vec<char> = self.query.chars().collect();
        let q: String = if chars.len() > 16 { chars[..15].iter().collect::<String>() + "…" } else { self.query.clone() };
        if self.opts.grep { format!("中身: {}", q) } else { format!("検索: {}", q) }
    }

    pub fn status_text(&self, count: usize) -> String {
        let what = if self.opts.grep { "中身に" } else { "名前に" };
        let mut s = if let Some(e) = &self.error {
            format!("検索できません: {}", e)
        } else if self.complete {
            let via = if self.everything { "（Everything で検索）" } else { "" };
            format!("「{}」を{}含む {} 件{}", self.query, what, crate::format::with_commas(count as u64), via)
        } else if self.scanned_dirs == 0 {
            format!("検索中... {} 件", crate::format::with_commas(count as u64))
        } else {
            format!("検索中... {} 件（{} フォルダー）", crate::format::with_commas(count as u64), crate::format::with_commas(self.scanned_dirs))
        };
        if self.truncated {
            s.push_str(&format!("（{} 件で打ち切り）", crate::format::with_commas(MAX_RESULTS as u64)));
        }
        s
    }
}

pub enum Matcher {
    /// スペース区切りの AND。* ? を含む語はワイルドカード。
    Terms { terms: Vec<String>, case_sensitive: bool },
    /// 非正規表現 grep の高速リテラル検索（正規表現エンジン不使用）。
    Literal {
        utf8_bytes: Vec<u8>,
        ascii_lower: Option<Vec<u8>>,
        case_sensitive: bool,
        fallback_re: Option<Regex>,
    },
    Regex(Regex),
}

impl Matcher {
    pub fn new(query: &str, opts: SearchOptions) -> Result<Matcher, String> {
        let q = query.trim();
        if q.is_empty() {
            return Err("検索する文字を入れてください".into());
        }
        if opts.regex {
            let re = RegexBuilder::new(q)
                .case_insensitive(!opts.case_sensitive)
                .size_limit(8 * 1024 * 1024)
                .build()
                .map_err(|e| format!("正規表現が正しくありません: {}", first_line(&e.to_string())))?;
            return Ok(Matcher::Regex(re));
        }
        if opts.grep {
            let utf8_bytes = q.as_bytes().to_vec();
            let ascii_lower = (!opts.case_sensitive && q.is_ascii())
                .then(|| q.bytes().map(|b| b.to_ascii_lowercase()).collect());
            // ASCII の高速検索で見つからない場合も Unicode の大小文字を扱う。
            let fallback_re = if !opts.case_sensitive {
                let pat = regex::escape(q);
                let re = RegexBuilder::new(&pat)
                    .case_insensitive(true)
                    .size_limit(8 * 1024 * 1024)
                    .build()
                    .map_err(|e| format!("検索条件の構築に失敗しました: {}", first_line(&e.to_string())))?;
                Some(re)
            } else {
                None
            };
            return Ok(Matcher::Literal {
                utf8_bytes,
                ascii_lower,
                case_sensitive: opts.case_sensitive,
                fallback_re,
            });
        }
        let terms = q
            .split_whitespace()
            .map(|t| if opts.case_sensitive { t.to_string() } else { t.to_lowercase() })
            .collect();
        Ok(Matcher::Terms { terms, case_sensitive: opts.case_sensitive })
    }

    #[inline]
    pub fn is_match(&self, text: &str) -> bool {
        match self {
            Matcher::Regex(re) => re.is_match(text),
            Matcher::Literal { utf8_bytes, ascii_lower, case_sensitive, fallback_re, .. } => {
                if *case_sensitive {
                    contains_bytes(text.as_bytes(), utf8_bytes)
                } else {
                    if let Some(al) = ascii_lower {
                        if contains_ascii_ci(text.as_bytes(), al) {
                            return true;
                        }
                        if text.is_ascii() {
                            return false;
                        }
                    }
                    fallback_re.as_ref().is_some_and(|re| re.is_match(text))
                }
            }
            Matcher::Terms { terms, case_sensitive } => {
                if *case_sensitive {
                    terms.iter().all(|term| {
                        if term.contains('*') || term.contains('?') {
                            crate::dir_reader::wildcard_match(term, text)
                        } else {
                            text.contains(term.as_str())
                        }
                    })
                } else {
                    let owned = if text.is_ascii() {
                        text.to_ascii_lowercase()
                    } else {
                        text.to_lowercase()
                    };
                    terms.iter().all(|term| {
                        if term.contains('*') || term.contains('?') {
                            crate::dir_reader::wildcard_match(term, &owned)
                        } else {
                            owned.contains(term.as_str())
                        }
                    })
                }
            }
        }
    }

    /// UTF-8 はそのまま借用し、Shift_JIS は文字に変換して検索する。
    #[inline]
    fn match_raw_bytes(&self, body: &[u8]) -> bool {
        match std::str::from_utf8(body) {
            Ok(s) => self.is_match(s),
            Err(_) => {
                let cow = encoding_rs::SHIFT_JIS.decode(body).0;
                self.is_match(&cow)
            }
        }
    }
}

fn first_line(s: &str) -> String {
    s.lines().filter(|l| !l.trim().is_empty()).last().unwrap_or(s).trim().to_string()
}

/// ファイルを先頭 8KB でバイナリ判定しつつ、テキストであればゼロコピーで matcher に掛ける。
fn grep_file(path: &str, size: u64, matcher: &Matcher, buf: &mut Vec<u8>) -> bool {
    if size == 0 || size > GREP_MAX_BYTES {
        return false;
    }
    let Ok(mut f) = File::open(path) else { return false };
    let is_gz_ext = crate::winutil::ends_with_ignore_ascii_case(path, ".gz");

    let mut head = [0u8; 8192];
    let n = match f.read(&mut head) {
        Ok(0) => return false,
        Ok(n) => n,
        Err(_) => return false,
    };

    let is_gz = is_gz_ext && n >= 2 && head[0] == 0x1F && head[1] == 0x8B;
    let is_utf16_bom = n >= 2 && (head[..2] == [0xFF, 0xFE] || head[..2] == [0xFE, 0xFF]);

    if !is_gz && !is_utf16_bom && head[..n].contains(&0) {
        return false;
    }

    // 小さいファイル（<= 8KB）かつ非 .gz なら追加のシステムコール・コピーなしで即検索
    if !is_gz && (n as u64) >= size {
        return match_bytes(&head[..n], matcher);
    }

    buf.clear();
    let cap = (size as usize).min(GREP_MAX_BYTES as usize);
    buf.reserve(cap);
    buf.extend_from_slice(&head[..n]);
    let mut tail = f.take(GREP_MAX_BYTES.saturating_sub(n as u64));
    if tail.read_to_end(buf).is_err() {
        return false;
    }

    if is_gz {
        let Some(decompressed) = gunzip(buf) else { return false };
        return match_bytes(&decompressed, matcher);
    }
    match_bytes(buf, matcher)
}

#[inline]
fn match_bytes(bytes: &[u8], matcher: &Matcher) -> bool {
    if bytes.len() >= 2 && (bytes[..2] == [0xFF, 0xFE] || bytes[..2] == [0xFE, 0xFF]) {
        let le = bytes[0] == 0xFF;
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) })
            .collect();
        let s = String::from_utf16_lossy(&units);
        return matcher.is_match(&s);
    }
    let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if body[..body.len().min(8192)].contains(&0) {
        return false;
    }
    matcher.match_raw_bytes(body)
}

fn gunzip(bytes: &[u8]) -> Option<Vec<u8>> {
    let init_cap = bytes.len().saturating_mul(4).min(GZ_MAX_BYTES as usize);
    let mut out = Vec::with_capacity(init_cap);
    let mut dec = flate2::read::MultiGzDecoder::new(bytes).take(GZ_MAX_BYTES);
    match dec.read_to_end(&mut out) {
        Ok(_) => Some(out),
        Err(_) if !out.is_empty() => Some(out),
        Err(_) => None,
    }
}

#[cfg(test)]
pub fn decode_text(bytes: &[u8]) -> Option<String> {
    if bytes.len() >= 2 && (bytes[..2] == [0xFF, 0xFE] || bytes[..2] == [0xFE, 0xFF]) {
        let le = bytes[0] == 0xFF;
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) })
            .collect();
        return Some(String::from_utf16_lossy(&units));
    }
    let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if body[..body.len().min(8192)].contains(&0) {
        return None;
    }
    match std::str::from_utf8(body) {
        Ok(s) => Some(s.to_string()),
        Err(_) => Some(encoding_rs::SHIFT_JIS.decode(body).0.into_owned()),
    }
}

pub struct Outcome {
    pub truncated: bool,
    pub scanned_dirs: u64,
    pub everything: bool,
}

pub fn run_best(
    root: &str,
    matcher: &Matcher,
    query: &str,
    opts: SearchOptions,
    show_hidden: bool,
    cancel: &AtomicBool,
    mut on_batch: impl FnMut(Vec<FileEntry>, u64) + Send,
) -> Outcome {
    if !opts.grep {
        if let Some(truncated) = run_everything(root, matcher, query, opts, show_hidden, cancel, &mut on_batch) {
            return Outcome { truncated, scanned_dirs: 0, everything: true };
        }
    }
    let (truncated, scanned_dirs) = run(root, matcher, opts, show_hidden, cancel, on_batch);
    Outcome { truncated, scanned_dirs, everything: false }
}

fn everything_query(root: &str, query: &str, opts: SearchOptions) -> Option<String> {
    if root.contains('"') {
        return None;
    }
    let mut r = root.to_string();
    if !r.ends_with('\\') {
        r.push('\\');
    }
    let mut out = format!("\"{}\"", r);
    if opts.regex {
        if query.contains('"') {
            return None;
        }
        out.push_str(&format!(" regex:\"{}\"", query.trim()));
        return Some(out);
    }
    for term in query.split_whitespace() {
        if term.contains('"') {
            return None;
        }
        if term.chars().any(|c| "|!<>:()&".contains(c)) || term.starts_with('-') {
            out.push_str(&format!(" \"{}\"", term));
        } else {
            out.push(' ');
            out.push_str(term);
        }
    }
    Some(out)
}

fn long_path(path: &str) -> String {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let mut buf = vec![0u16; 1024];
    let n = unsafe { windows::Win32::Storage::FileSystem::GetLongPathNameW(PCWSTR(wide.as_ptr()), Some(&mut buf)) } as usize;
    if n == 0 || n >= buf.len() {
        return path.to_string();
    }
    String::from_utf16_lossy(&buf[..n])
}

#[inline]
fn file_attributes(path: &str) -> Option<u32> {
    let mut stack = [0u16; 320];
    let mut heap = Vec::new();
    let mut n = 0usize;
    for u in path.encode_utf16() {
        if n + 1 >= stack.len() {
            heap.extend(path.encode_utf16());
            heap.push(0);
            let a = unsafe { windows::Win32::Storage::FileSystem::GetFileAttributesW(PCWSTR(heap.as_ptr())) };
            return if a == u32::MAX { None } else { Some(a) };
        }
        stack[n] = u;
        n += 1;
    }
    stack[n] = 0;
    let a = unsafe { windows::Win32::Storage::FileSystem::GetFileAttributesW(PCWSTR(stack.as_ptr())) };
    if a == u32::MAX { None } else { Some(a) }
}

fn under_hidden(root_lower: &str, dir: &str, cache: &mut HashMap<String, bool>) -> bool {
    let key = dir.trim_end_matches('\\').to_lowercase();
    if key.len() <= root_lower.len() || !key.starts_with(root_lower) {
        return false;
    }
    if let Some(&v) = cache.get(&key) {
        return v;
    }
    let attrs = file_attributes(dir).unwrap_or(0);
    let own = attrs & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0;
    let trimmed = dir.trim_end_matches('\\');
    let v = own
        || match trimmed.rfind('\\') {
            Some(i) => under_hidden(root_lower, &trimmed[..i], cache),
            None => false,
        };
    cache.insert(key, v);
    v
}

fn run_everything(
    root: &str,
    matcher: &Matcher,
    query: &str,
    opts: SearchOptions,
    show_hidden: bool,
    cancel: &AtomicBool,
    on_batch: &mut impl FnMut(Vec<FileEntry>, u64),
) -> Option<bool> {
    const PAGE: u32 = 5000;
    let b = root.as_bytes();
    if !(b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' || root.starts_with("\\\\")) {
        return None;
    }
    let long_root = long_path(root);
    let search = everything_query(&long_root, query, opts)?;
    let client = crate::everything_ipc::Client::connect()?;
    let first = client.query(&search, 0, PAGE, cancel)?;
    if first.total == 0 {
        let root_q = everything_query(&long_root, "", SearchOptions::default())?;
        let probe = client.query(&root_q, 0, 1, cancel)?;
        let has_children = std::fs::read_dir(root).map(|mut d| d.next().is_some()).unwrap_or(false);
        if probe.total == 0 && has_children {
            return None;
        }
    }
    let root_lower = root.trim_end_matches('\\').to_lowercase();
    let root_trim = root.trim_end_matches('\\');
    let long_trim = long_root.trim_end_matches('\\');
    let long_lower = long_trim.to_lowercase();
    let to_root_form = |p: &str| -> String {
        let n = long_trim.len();
        if p.len() >= n && p.is_char_boundary(n) && p[..n].to_lowercase() == long_lower {
            format!("{}{}", root_trim, &p[n..])
        } else {
            p.to_string()
        }
    };
    let mut hidden_cache = HashMap::new();
    let mut parents: HashMap<String, Arc<str>> = HashMap::new();
    let mut path_buf = String::with_capacity(260);
    let mut total = 0usize;
    let mut offset = 0u32;
    let mut page = first;
    loop {
        let got = page.items.len() as u32;
        let page_total = page.total;
        let mut batch = Vec::new();
        for it in page.items {
            if !matcher.is_match(&it.name) {
                continue;
            }
            combine_path_into(&mut path_buf, &it.path, &it.name);
            let Some(attributes) = file_attributes(&path_buf) else { continue };
            let parent = parents.entry(it.path.clone()).or_insert_with(|| Arc::from(to_root_form(&it.path).as_str())).clone();
            if !show_hidden
                && (attributes & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0
                    || under_hidden(&root_lower, &parent, &mut hidden_cache))
            {
                continue;
            }
            batch.push(FileEntry {
                name: it.name,
                parent_path: parent,
                location_path: None,
                zip_inner: None,
                is_dir: it.is_dir,
                size: if it.is_dir { NO_FOLDER_SIZE } else { it.size },
                modified_ft: it.modified_ft,
            });
            total += 1;
            if total >= MAX_RESULTS {
                on_batch(batch, 0);
                return Some(true);
            }
        }
        on_batch(batch, 0);
        offset += got;
        if got == 0 || offset >= page_total || cancel.load(Ordering::Relaxed) {
            return Some(false);
        }
        match client.query(&search, offset, PAGE, cancel) {
            Some(p) => page = p,
            None => return Some(false),
        }
    }
}

#[inline]
fn is_dot_or_dotdot_u16(c: &[u16]) -> bool {
    c[0] == b'.' as u16 && (c[1] == 0 || (c[1] == b'.' as u16 && c[2] == 0))
}

struct WorkQueue {
    dirs: VecDeque<String>,
    active: usize,
    waiters: usize,
}

/// root 以下をスレッドローカルスタック＋ワークシェアリングで並列探索する。
/// グローバルロック競合を最小化し、メニーコア CPU + NVMe SSD でリニアにスケールする。
pub fn run(
    root: &str,
    matcher: &Matcher,
    opts: SearchOptions,
    show_hidden: bool,
    cancel: &AtomicBool,
    mut on_batch: impl FnMut(Vec<FileEntry>, u64) + Send,
) -> (bool, u64) {
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(2, 16);

    let queue = Mutex::new(WorkQueue {
        dirs: VecDeque::from([root.to_string()]),
        active: 0,
        waiters: 0,
    });
    let cv = Condvar::new();
    let global_waiting = AtomicUsize::new(0);
    let scanned = AtomicU64::new(0);
    let total_hits = AtomicUsize::new(0);
    let truncated = AtomicBool::new(false);
    let (res_tx, res_rx) = std::sync::mpsc::channel::<Vec<FileEntry>>();

    struct FindGuard(HANDLE);
    impl Drop for FindGuard {
        fn drop(&mut self) {
            unsafe { let _ = FindClose(self.0); }
        }
    }

    std::thread::scope(|s| {
        for _ in 0..workers {
            let tx = res_tx.clone();
            let q = &queue;
            let cv = &cv;
            let global_waiting = &global_waiting;
            let scanned = &scanned;
            let total_hits = &total_hits;
            let truncated = &truncated;

            s.spawn(move || {
                let mut local_dirs: Vec<String> = Vec::with_capacity(64);
                let mut wpat = Vec::with_capacity(320);
                let mut path_buf = String::with_capacity(320);
                let mut grep_buf = Vec::new();
                let mut local_hits = Vec::with_capacity(64);
                let mut last_flush = Instant::now();
                let mut data = WIN32_FIND_DATAW::default();
                let mut local_scanned = 0u64;

                loop {
                    // まずスレッドローカルスタックから取り出す（ロックゼロ）
                    let dir = if let Some(d) = local_dirs.pop() {
                        d
                    } else {
                        if local_scanned > 0 {
                            scanned.fetch_add(local_scanned, Ordering::Relaxed);
                            local_scanned = 0;
                        }
                        let mut g = q.lock().unwrap();
                        loop {
                            if cancel.load(Ordering::Relaxed) || truncated.load(Ordering::Relaxed) {
                                cv.notify_all();
                                if !local_hits.is_empty() {
                                    let _ = tx.send(local_hits);
                                }
                                return;
                            }
                            if let Some(d) = g.dirs.pop_front() {
                                g.active += 1;
                                break d;
                            }
                            if g.active == 0 {
                                cv.notify_all();
                                if !local_hits.is_empty() {
                                    let _ = tx.send(local_hits);
                                }
                                return;
                            }
                            g.waiters += 1;
                            global_waiting.fetch_add(1, Ordering::Relaxed);
                            g = cv.wait(g).unwrap();
                            global_waiting.fetch_sub(1, Ordering::Relaxed);
                            g.waiters -= 1;
                        }
                    };

                    // このディレクトリの処理ループ（ローカルスタックに積まれたサブディレクトリはロックなしで継続）
                    let mut cur_dir = dir;
                    loop {
                        local_scanned += 1;
                        if local_scanned >= 32 {
                            scanned.fetch_add(local_scanned, Ordering::Relaxed);
                            local_scanned = 0;
                        }
                        combine_path_into(&mut path_buf, &cur_dir, "*");
                        to_wide_into(&path_buf, &mut wpat);

                        if let Ok(handle) = unsafe {
                            FindFirstFileExW(
                                PCWSTR(wpat.as_ptr()),
                                FindExInfoBasic,
                                &mut data as *mut _ as *mut _,
                                FindExSearchNameMatch,
                                None,
                                FIND_FIRST_EX_LARGE_FETCH,
                            )
                        } {
                            if handle != INVALID_HANDLE_VALUE {
                                let _guard = FindGuard(handle);
                                let mut parent: Option<Arc<str>> = None;
                                loop {
                                    if cancel.load(Ordering::Relaxed) || truncated.load(Ordering::Relaxed) {
                                        break;
                                    }
                                    let attr = data.dwFileAttributes;
                                    if (show_hidden || (attr & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM)) == 0)
                                        && !is_dot_or_dotdot_u16(&data.cFileName)
                                    {
                                        let name = from_wide_slice(&data.cFileName);
                                        let is_dir = (attr & FILE_ATTRIBUTE_DIRECTORY) != 0;
                                        if is_dir && (attr & FILE_ATTRIBUTE_REPARSE_POINT) == 0 {
                                            local_dirs.push(combine_path(&cur_dir, &name));
                                        }
                                        let size = if is_dir {
                                            NO_FOLDER_SIZE
                                        } else {
                                            ((data.nFileSizeHigh as u64) << 32) | (data.nFileSizeLow as u64)
                                        };
                                        let hit = if opts.grep {
                                            !is_dir && {
                                                combine_path_into(&mut path_buf, &cur_dir, &name);
                                                grep_file(&path_buf, size, matcher, &mut grep_buf)
                                            }
                                        } else {
                                            matcher.is_match(&name)
                                        };
                                        if hit {
                                            let prev = total_hits.fetch_add(1, Ordering::Relaxed);
                                            if prev >= MAX_RESULTS {
                                                truncated.store(true, Ordering::Relaxed);
                                                break;
                                            }
                                            let p_arc = parent.get_or_insert_with(|| Arc::from(cur_dir.as_str()));
                                            local_hits.push(FileEntry {
                                                name,
                                                parent_path: Arc::clone(p_arc),
                                                location_path: None,
                                                zip_inner: None,
                                                is_dir,
                                                size,
                                                modified_ft: filetime_to_u64(data.ftLastWriteTime),
                                            });
                                            if local_hits.len() >= 128 || last_flush.elapsed() >= Duration::from_millis(200) {
                                                let _ = tx.send(std::mem::take(&mut local_hits));
                                                last_flush = Instant::now();
                                            }
                                        }
                                    }
                                    if unsafe { FindNextFileW(handle, &mut data) }.is_err() {
                                        break;
                                    }
                                }
                            }
                        }

                        if cancel.load(Ordering::Relaxed) || truncated.load(Ordering::Relaxed) {
                            local_dirs.clear();
                            break;
                        }

                        // 待機中ワーカーがいるときだけ、ローカルスタックの半分をグローバルキューへ逃がす
                        if local_dirs.len() >= 2 && global_waiting.load(Ordering::Relaxed) > 0 {
                            let share_n = local_dirs.len() / 2;
                            if let Ok(mut g) = q.try_lock() {
                                g.dirs.extend(local_dirs.drain(..share_n));
                                cv.notify_all();
                            }
                        }

                        if let Some(next_dir) = local_dirs.pop() {
                            cur_dir = next_dir;
                        } else {
                            break;
                        }
                    }

                    if !local_hits.is_empty() && last_flush.elapsed() >= Duration::from_millis(200) {
                        let _ = tx.send(std::mem::take(&mut local_hits));
                        last_flush = Instant::now();
                    }

                    let mut g = q.lock().unwrap();
                    g.active -= 1;
                    if g.dirs.is_empty() && g.active == 0 {
                        cv.notify_all();
                    }
                }
            });
        }
        drop(res_tx);

        let mut pending = Vec::new();
        let mut last_send = Instant::now();
        loop {
            match res_rx.recv_timeout(Duration::from_millis(100)) {
                Ok(mut chunk) => {
                    pending.append(&mut chunk);
                    if last_send.elapsed() >= Duration::from_millis(250) {
                        on_batch(std::mem::take(&mut pending), scanned.load(Ordering::Relaxed));
                        last_send = Instant::now();
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if !pending.is_empty() || last_send.elapsed() >= Duration::from_millis(300) {
                        on_batch(std::mem::take(&mut pending), scanned.load(Ordering::Relaxed));
                        last_send = Instant::now();
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        if !pending.is_empty() || !cancel.load(Ordering::Relaxed) {
            on_batch(pending, scanned.load(Ordering::Relaxed));
        }
    });

    (truncated.load(Ordering::Relaxed), scanned.load(Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_query_text() {
        let o = SearchOptions::default();
        assert_eq!(everything_query(r"C:\a", "foo *.pdf", o).unwrap(), r#""C:\a\" foo *.pdf"#);
        assert_eq!(everything_query(r"C:\", "a|b !x", o).unwrap(), r#""C:\" "a|b" "!x""#);
        let re = SearchOptions { regex: true, ..o };
        assert_eq!(everything_query(r"D:\x\", r"^\d+", re).unwrap(), r#""D:\x\" regex:"^\d+""#);
        assert!(everything_query(r"C:\a", "x\"y", o).is_none());
    }

    fn opts(case_sensitive: bool, regex: bool, grep: bool) -> SearchOptions {
        SearchOptions { case_sensitive, regex, grep }
    }

    #[test]
    fn name_terms() {
        let m = Matcher::new("rep *.txt", opts(false, false, false)).unwrap();
        assert!(m.is_match("Report.TXT"));
        assert!(!m.is_match("report.md"));
        let m = Matcher::new("Rep", opts(true, false, false)).unwrap();
        assert!(m.is_match("Report"));
        assert!(!m.is_match("report"));
    }

    #[test]
    fn regex_and_errors() {
        let m = Matcher::new(r"^a\d+\.rs$", opts(false, true, false)).unwrap();
        assert!(m.is_match("A12.rs"));
        assert!(!m.is_match("xa12.rs"));
        assert!(Matcher::new("(", opts(false, true, false)).is_err());
        assert!(Matcher::new("  ", opts(false, false, false)).is_err());
        let m = Matcher::new("a.b (c)", opts(false, false, true)).unwrap();
        assert!(m.is_match("xx A.B (C) yy"));
        assert!(!m.is_match("axb (c)"));
    }

    #[test]
    fn decode() {
        assert_eq!(decode_text("日本語".as_bytes()).unwrap(), "日本語");
        let (sjis, _, _) = encoding_rs::SHIFT_JIS.encode("会議資料");
        assert_eq!(decode_text(&sjis).unwrap(), "会議資料");
        assert!(decode_text(&[0x4D, 0x5A, 0x00, 0x01]).is_none());
        let mut u16le = vec![0xFF, 0xFE];
        for u in "検索".encode_utf16() {
            u16le.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(decode_text(&u16le).unwrap(), "検索");
    }

    #[test]
    fn content_search_respects_character_boundaries() {
        let (sjis, _, _) = encoding_rs::SHIFT_JIS.encode("ア");
        assert_eq!(sjis.as_ref(), &[0x83, b'A']);
        for case_sensitive in [false, true] {
            let options = opts(case_sensitive, false, true);
            assert!(!match_bytes(&sjis, &Matcher::new("A", options).unwrap()));
            assert!(match_bytes(&sjis, &Matcher::new("ア", options).unwrap()));
        }
        let matcher = Matcher::new("K", opts(false, false, true)).unwrap();
        assert!(match_bytes("K".as_bytes(), &matcher));
    }

    #[test]
    fn walk() {
        let root = std::env::temp_dir().join(format!("myfiler_search_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub").join("深い")).unwrap();
        std::fs::write(root.join("a.txt"), "hello world").unwrap();
        std::fs::write(root.join("sub").join("b.log"), "nothing").unwrap();
        let (sjis, _, _) = encoding_rs::SHIFT_JIS.encode("予定表 Hello");
        std::fs::write(root.join("sub").join("深い").join("c.txt"), &sjis).unwrap();
        std::fs::write(root.join("sub").join("bin.dat"), [0u8, 1, 2, b'h', b'e', b'l', b'l', b'o']).unwrap();
        let mut gz = Vec::new();
        for part in ["first line\n", "trace Hello gz\n"] {
            let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            std::io::Write::write_all(&mut e, part.as_bytes()).unwrap();
            gz.extend(e.finish().unwrap());
        }
        std::fs::write(root.join("sub").join("trace_log.3.gz"), &gz).unwrap();
        let root_s = root.to_string_lossy().into_owned();
        let cancel = AtomicBool::new(false);

        let collect = |q: &str, o: SearchOptions| {
            let m = Matcher::new(q, o).unwrap();
            let mut got = Vec::new();
            run(&root_s, &m, o, false, &cancel, |b, _| got.extend(b.into_iter().map(|e| e.full_path())));
            got.sort();
            got
        };
        let names = collect("*.txt", opts(false, false, false));
        assert_eq!(names.len(), 2);
        assert!(names.iter().any(|p| p.ends_with(r"深い\c.txt")));
        let dirs = collect("深", opts(false, false, false));
        assert_eq!(dirs.len(), 1);
        let grep = collect("hello", opts(false, false, true));
        assert_eq!(grep.len(), 3, "{:?}", grep);
        assert!(grep.iter().any(|p| p.ends_with("trace_log.3.gz")));
        let grep_cs = collect("Hello", opts(true, false, true));
        assert_eq!(grep_cs.len(), 2, "{:?}", grep_cs);
        assert!(grep_cs.iter().any(|p| p.ends_with("c.txt")));
        let _ = std::fs::remove_dir_all(&root);
    }
}
