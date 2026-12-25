//! 今のフォルダー以下をマルチスレッド並列走査（スレッドローカルスタック＋ワークシェアリング）で高速に探す。
//! 非正規表現 grep は UTF-8 / Shift_JIS ともにデコード不要のゼロコピー生バイト検索を実行する。
use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use regex::{Regex, RegexBuilder};
use windows::core::PCWSTR;
use crate::dir_reader::CompiledFilter;
use crate::entry::{FileEntry, FILE_ATTRIBUTE_HIDDEN, NO_FOLDER_SIZE};
use crate::wsl_search::Prefilter;
use crate::winutil::{
    combine_path_into, contains_ascii_ci, contains_bytes, filetime_to_u64, from_wide_slice,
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
    /// 途中で結果を受け取れなくなり、一部だけを表示している
    pub incomplete: bool,
    pub everything: bool,
}

impl SearchInfo {
    pub fn new(root: String, query: String, opts: SearchOptions) -> Self {
        Self { root, query, opts, complete: false, truncated: false, scanned_dirs: 0, incomplete: false, everything: false }
    }

    pub fn tab_title(&self) -> String {
        let chars: Vec<char> = self.query.chars().collect();
        let q: String = if chars.len() > 16 { chars[..15].iter().collect::<String>() + "…" } else { self.query.clone() };
        if self.opts.grep { format!("中身: {}", q) } else { format!("検索: {}", q) }
    }

    pub fn status_text(&self, count: usize) -> String {
        let what = if self.opts.grep { "中身に" } else { "名前に" };
        let mut s = if self.complete {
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
        if self.incomplete {
            s.push_str("（途中で取得できなくなったため一部のみ）");
        }
        s
    }
}

pub enum Matcher {
    /// スペース区切りの AND。* ? を含む語はワイルドカード。
    Terms(CompiledFilter),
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
                .map_err(|e| format!("正規表現が正しくありません: {}", last_line(&e.to_string())))?;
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
                    .map_err(|e| format!("検索条件の構築に失敗しました: {}", last_line(&e.to_string())))?;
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
        Ok(Matcher::Terms(CompiledFilter::with_case(q, opts.case_sensitive)))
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
            Matcher::Terms(filter) => filter.matches(text),
        }
    }

}

/// 正規表現のエラー文から、理由が書かれている最後の行を取り出す。
fn last_line(s: &str) -> String {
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

fn match_bytes(bytes: &[u8], matcher: &Matcher) -> bool {
    decode_text(bytes).is_some_and(|text| matcher.is_match(&text))
}

/// 文字コードを判定して文字列にする（UTF-8 はコピーせず借用）。バイナリなら None。
fn decode_text(bytes: &[u8]) -> Option<Cow<'_, str>> {
    let utf16: Option<(&[u8], fn([u8; 2]) -> u16)> = match bytes {
        [0xFF, 0xFE, body @ ..] => Some((body, u16::from_le_bytes)),
        [0xFE, 0xFF, body @ ..] => Some((body, u16::from_be_bytes)),
        _ => None,
    };
    if let Some((body, to_unit)) = utf16 {
        let units = body.chunks_exact(2).map(|c| to_unit([c[0], c[1]]));
        return Some(char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)).collect::<String>().into());
    }
    let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if body[..body.len().min(8192)].contains(&0) {
        return None;
    }
    Some(match std::str::from_utf8(body) {
        Ok(s) => s.into(),
        Err(_) => encoding_rs::SHIFT_JIS.decode_without_bom_handling(body).0,
    })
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

pub struct Outcome {
    pub truncated: bool,
    pub incomplete: bool,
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
    if let Some((truncated, incomplete)) = run_wsl(root, matcher, query, opts, cancel, &mut on_batch) {
        return Outcome { truncated, incomplete, scanned_dirs: 0, everything: false };
    }
    if !opts.grep {
        if let Some(end) = run_everything(root, matcher, query, opts, show_hidden, cancel, &mut on_batch) {
            return Outcome {
                truncated: matches!(end, EverythingEnd::Truncated),
                incomplete: matches!(end, EverythingEnd::Interrupted),
                scanned_dirs: 0,
                everything: true,
            };
        }
    }
    let (truncated, scanned_dirs) = run(root, matcher, opts, show_hidden, cancel, on_batch);
    Outcome { truncated, incomplete: false, scanned_dirs, everything: false }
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

enum EverythingEnd {
    Complete,
    /// 件数の上限で打ち切った
    Truncated,
    /// 途中のページを受け取れなかった
    Interrupted,
}

fn run_everything(
    root: &str,
    matcher: &Matcher,
    query: &str,
    opts: SearchOptions,
    show_hidden: bool,
    cancel: &AtomicBool,
    on_batch: &mut impl FnMut(Vec<FileEntry>, u64),
) -> Option<EverythingEnd> {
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
                return Some(EverythingEnd::Truncated);
            }
        }
        on_batch(batch, 0);
        offset += got;
        if got == 0 || offset >= page_total || cancel.load(Ordering::Relaxed) {
            return Some(EverythingEnd::Complete);
        }
        // 一時的に応答しないことがあるので 1 回だけやり直す
        match client.query(&search, offset, PAGE, cancel).or_else(|| client.query(&search, offset, PAGE, cancel)) {
            Some(p) => page = p,
            None => return Some(EverythingEnd::Interrupted),
        }
    }
}

/// 見つかった項目をため、専用スレッドから on_batch に渡す。最初の 1 件はすぐ、以後は 100ms ごと。
struct Sink {
    pending: Mutex<(Vec<FileEntry>, bool)>,
    done: Condvar,
    total: AtomicUsize,
    truncated: AtomicBool,
}

impl Sink {
    fn new() -> Self {
        Sink { pending: Mutex::new((Vec::new(), false)), done: Condvar::new(), total: AtomicUsize::new(0), truncated: AtomicBool::new(false) }
    }

    /// 上限を超えたら false（その項目は捨てる）。
    fn push(&self, e: FileEntry) -> bool {
        if self.total.fetch_add(1, Ordering::Relaxed) >= MAX_RESULTS {
            self.truncated.store(true, Ordering::Relaxed);
            return false;
        }
        self.pending.lock().unwrap().0.push(e);
        true
    }

    fn is_full(&self) -> bool {
        self.truncated.load(Ordering::Relaxed)
    }

    fn finish(&self) {
        self.pending.lock().unwrap().1 = true;
        self.done.notify_all();
    }

    fn deliver(&self, scanned: &AtomicU64, cancel: &AtomicBool, mut on_batch: impl FnMut(Vec<FileEntry>, u64)) {
        let mut sent_any = false;
        let mut last = Instant::now();
        let mut g = self.pending.lock().unwrap();
        while !g.1 {
            let wait = Duration::from_millis(if sent_any { 100 } else { 10 });
            g = self.done.wait_timeout(g, wait).unwrap().0;
            // 見つからない間も、調べたフォルダー数が進むのを見せる
            if cancel.load(Ordering::Relaxed) || (g.0.is_empty() && last.elapsed() < Duration::from_millis(250)) {
                continue;
            }
            let batch = std::mem::take(&mut g.0);
            drop(g);
            sent_any |= !batch.is_empty();
            on_batch(batch, scanned.load(Ordering::Relaxed));
            last = Instant::now();
            g = self.pending.lock().unwrap();
        }
        let rest = std::mem::take(&mut g.0);
        drop(g);
        if !cancel.load(Ordering::Relaxed) {
            on_batch(rest, scanned.load(Ordering::Relaxed));
        }
    }
}

/// 中身を調べる待ち行列。走査と別のスレッド群で処理し、1 フォルダーに多数のファイルがあっても分散させる。
struct GrepQueue {
    files: Mutex<(VecDeque<FileEntry>, bool)>,
    ready: Condvar,
}

impl GrepQueue {
    /// これ以上たまったら、走査側が自分でも調べる（メモリーを使いすぎない）
    const MAX: usize = 20_000;

    fn new() -> Self {
        GrepQueue { files: Mutex::new((VecDeque::new(), false)), ready: Condvar::new() }
    }

    fn push(&self, e: FileEntry) -> Option<FileEntry> {
        let mut g = self.files.lock().unwrap();
        if g.0.len() >= Self::MAX {
            return Some(e);
        }
        g.0.push_back(e);
        drop(g);
        self.ready.notify_one();
        None
    }

    fn close(&self) {
        self.files.lock().unwrap().1 = true;
        self.ready.notify_all();
    }

    fn work(&self, matcher: &Matcher, sink: &Sink, cancel: &AtomicBool) {
        unsafe {
            use windows::Win32::System::Threading::*;
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        }
        let mut buf = Vec::new();
        loop {
            let e = {
                let mut g = self.files.lock().unwrap();
                loop {
                    if cancel.load(Ordering::Relaxed) || sink.is_full() {
                        g.0.clear();
                        return;
                    }
                    if let Some(e) = g.0.pop_front() {
                        break e;
                    }
                    if g.1 {
                        return;
                    }
                    g = self.ready.wait_timeout(g, Duration::from_millis(100)).unwrap().0;
                }
            };
            grep_entry(e, matcher, sink, &mut buf);
        }
    }
}

fn grep_entry(e: FileEntry, matcher: &Matcher, sink: &Sink, buf: &mut Vec<u8>) {
    if grep_file(&e.full_path(), e.size, matcher, buf) {
        sink.push(e);
    }
    // 大きなファイルの後に、スレッドの数だけ領域を抱え続けない
    if buf.capacity() > 4 * 1024 * 1024 {
        *buf = Vec::new();
    }
}

/// 走査と中身検索それぞれのスレッド数。前面操作用にコアを残す。
/// これ以上増やしてもフォルダーを開く処理が頭打ちで、名前検索は速くならない。
fn io_threads() -> usize {
    crate::parallel_walk::cores().saturating_sub(1).clamp(1, 16)
}

/// 同じフォルダーが続く間、親パスを共有する。
#[derive(Default)]
struct ParentCache(Option<Arc<str>>);

impl ParentCache {
    fn get(&mut self, dir: &str) -> Arc<str> {
        match &self.0 {
            Some(p) if &**p == dir => Arc::clone(p),
            _ => Arc::clone(self.0.insert(Arc::from(dir))),
        }
    }
}

/// WSL の中は Linux 側の find / grep で候補を絞る。使えなければ None（通常の走査に任せる）。
/// 戻り値は (打ち切ったか, 途中で切れたか)。
fn run_wsl(
    root: &str,
    matcher: &Matcher,
    query: &str,
    opts: SearchOptions,
    cancel: &AtomicBool,
    on_batch: &mut (impl FnMut(Vec<FileEntry>, u64) + Send),
) -> Option<(bool, bool)> {
    crate::external_apps::try_parse_wsl_path(root)?;
    let pre = if opts.grep {
        let pattern = (!opts.regex).then(|| grep_pattern(query.trim(), opts.case_sensitive)).flatten();
        Prefilter::Contents { pattern, max_bytes: GREP_MAX_BYTES }
    } else if opts.regex {
        Prefilter::Names(String::new())
    } else {
        let q = if opts.case_sensitive { query.to_string() } else { query.to_lowercase() };
        Prefilter::Names(crate::wsl_search::name_expr(q.split_whitespace()))
    };
    let (sink, queue, scanned) = (Sink::new(), GrepQueue::new(), AtomicU64::new(0));
    let root = root.trim_end_matches('\\');
    std::thread::scope(|s| {
        s.spawn(|| sink.deliver(&scanned, cancel, on_batch));
        let greps: Vec<_> = (0..if opts.grep { io_threads() } else { 0 })
            .map(|_| s.spawn(|| queue.work(matcher, &sink, cancel)))
            .collect();
        let mut parents = ParentCache::default();
        let mut dir = String::new();
        let end = crate::wsl_search::search(root, &pre, cancel, |it| {
            if !opts.grep && !matcher.is_match(&it.name) {
                return true;
            }
            combine_path_into(&mut dir, root, &it.rel_dir);
            let mut e = FileEntry {
                name: it.name,
                parent_path: parents.get(if it.rel_dir.is_empty() { root } else { &dir }),
                location_path: None,
                zip_inner: None,
                is_dir: it.is_dir,
                size: if it.is_dir { NO_FOLDER_SIZE } else { it.size },
                modified_ft: it.modified_ft,
            };
            if !opts.grep {
                return sink.push(e);
            }
            while let Some(back) = queue.push(e) {
                if cancel.load(Ordering::Relaxed) {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(5));
                e = back;
            }
            !sink.is_full()
        });
        queue.close();
        for g in greps {
            let _ = g.join();
        }
        // 使えなかったときは何も渡さず、続けて行う通常の走査に任せる
        let end = end.map(|e| (sink.is_full(), matches!(e, crate::wsl_search::End::Interrupted)));
        sink.finish();
        end
    })
}

/// 大小文字と文字コードの違いを含めて、query を含み得る行に一致する PCRE（バイト単位）。
/// 絞り込めない語なら None。
fn grep_pattern(query: &str, case_sensitive: bool) -> Option<String> {
    use regex_syntax::hir::{ClassUnicode, ClassUnicodeRange};
    use std::fmt::Write;
    let variants: Vec<Vec<char>> = query
        .chars()
        .map(|c| {
            let mut cls = ClassUnicode::new([ClassUnicodeRange::new(c, c)]);
            if !case_sensitive {
                cls.case_fold_simple();
            }
            cls.iter().flat_map(|r| r.start()..=r.end()).collect()
        })
        .collect();
    let u16s = |c: char| c.encode_utf16(&mut [0; 2]).to_vec();
    // 行単位で調べるので、UTF-16 で改行と同じバイトを含む文字は扱えない
    if variants.iter().flatten().any(|&c| c == char::REPLACEMENT_CHARACTER || c < ' ' || u16s(c).iter().any(|u| u.to_le_bytes().contains(&b'\n'))) {
        return None;
    }
    // Shift_JIS は同じ文字に複数の番号があるので、全部の 2 バイト文字から逆引きする
    let mut sjis: HashMap<char, Vec<Vec<u8>>> = HashMap::new();
    for &c in variants.iter().flatten() {
        let s = c.to_string();
        let (b, _, bad) = encoding_rs::SHIFT_JIS.encode(&s);
        sjis.insert(c, if bad || b.len() != 1 { Vec::new() } else { vec![b.to_vec()] });
    }
    if !query.is_ascii() {
        for hi in (0x81..=0x9Fu8).chain(0xE0..=0xFC) {
            for lo in 0x40..=0xFCu8 {
                let pair = [hi, lo];
                let (s, bad) = encoding_rs::SHIFT_JIS.decode_without_bom_handling(&pair);
                let mut cs = s.chars();
                if let (false, Some(c), None) = (bad, cs.next(), cs.next()) {
                    if let Some(v) = sjis.get_mut(&c) {
                        v.push(vec![hi, lo]);
                    }
                }
            }
        }
    }
    let mut out = String::new();
    let encodings: [&dyn Fn(char) -> Vec<Vec<u8>>; 4] = [
        &|c| vec![c.encode_utf8(&mut [0; 4]).as_bytes().to_vec()],
        &|c| sjis[&c].clone(),
        &|c| vec![u16s(c).iter().flat_map(|u| u.to_le_bytes()).collect()],
        &|c| vec![u16s(c).iter().flat_map(|u| u.to_be_bytes()).collect()],
    ];
    for (i, enc) in encodings.iter().enumerate() {
        if i == 1 && query.is_ascii() {
            continue; // ASCII は UTF-8 と同じバイト
        }
        let chars: Vec<Vec<Vec<u8>>> = variants.iter().map(|v| v.iter().flat_map(|&c| enc(c)).collect()).collect();
        if chars.iter().any(|c| c.is_empty()) {
            continue; // この文字コードでは表せない
        }
        if !out.is_empty() {
            out.push('|');
        }
        for alts in chars {
            out.push_str("(?:");
            for (k, bytes) in alts.iter().enumerate() {
                if k > 0 {
                    out.push('|');
                }
                for b in bytes {
                    let _ = write!(out, r"\x{b:02x}");
                }
            }
            out.push(')');
        }
    }
    Some(out)
}

/// root 以下を共通並列走査エンジン（parallel_walk::walk_dirs）で探索する。
/// 戻り値は (打ち切ったか, 調べたフォルダー数)。
pub fn run(
    root: &str,
    matcher: &Matcher,
    opts: SearchOptions,
    show_hidden: bool,
    cancel: &AtomicBool,
    on_batch: impl FnMut(Vec<FileEntry>, u64) + Send,
) -> (bool, u64) {
    let skip_mask = if show_hidden { 0 } else { FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM };
    let (sink, queue, scanned) = (Sink::new(), GrepQueue::new(), AtomicU64::new(0));
    std::thread::scope(|s| {
        s.spawn(|| sink.deliver(&scanned, cancel, on_batch));
        let greps: Vec<_> = (0..if opts.grep { io_threads() } else { 0 })
            .map(|_| s.spawn(|| queue.work(matcher, &sink, cancel)))
            .collect();
        crate::parallel_walk::walk_dirs(
            root,
            io_threads(),
            skip_mask,
            cancel,
            &scanned,
            || (ParentCache::default(), Vec::new()),
            |(parents, buf), dir, data, is_dir| {
                if sink.is_full() {
                    return false;
                }
                if opts.grep && is_dir {
                    return true;
                }
                let name = from_wide_slice(&data.cFileName);
                if !opts.grep && !matcher.is_match(&name) {
                    return true;
                }
                let e = FileEntry {
                    name,
                    parent_path: parents.get(dir),
                    location_path: None,
                    zip_inner: None,
                    is_dir,
                    size: if is_dir { NO_FOLDER_SIZE } else { ((data.nFileSizeHigh as u64) << 32) | (data.nFileSizeLow as u64) },
                    modified_ft: filetime_to_u64(data.ftLastWriteTime),
                };
                if !opts.grep {
                    return sink.push(e);
                }
                if e.size > 0 && e.size <= GREP_MAX_BYTES {
                    if let Some(e) = queue.push(e) {
                        grep_entry(e, matcher, &sink, buf);
                    }
                }
                true
            },
            |_| {},
        );
        queue.close();
        for g in greps {
            let _ = g.join();
        }
        sink.finish();
    });
    (sink.is_full(), scanned.load(Ordering::Relaxed))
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

    /// 1 フォルダーに多数のファイルがあっても、全部調べて 1 件ずつだけ返す。
    #[test]
    fn grep_many_files_in_one_folder() {
        let root = std::env::temp_dir().join(format!("myfiler_grep_many_{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        for i in 0..500 {
            std::fs::write(root.join(format!("{i}.txt")), if i % 5 == 0 { "xx Needle yy" } else { "nothing" }).unwrap();
        }
        let o = opts(false, false, true);
        let mut got = Vec::new();
        let (truncated, dirs) = run(&root.to_string_lossy(), &Matcher::new("needle", o).unwrap(), o, true, &AtomicBool::new(false), |b, _| {
            got.extend(b.into_iter().map(|e| e.name))
        });
        got.sort();
        got.dedup();
        assert_eq!((got.len(), truncated, dirs), (100, false, 1));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn ascii_ci_search_matches_naive() {
        for hay in ["", "a", "xxQz", "Hello qZ World", "zzzzzQ", "日本qz語"] {
            for needle in ["q", "qz", "zq", "world", "h", "lo q", "zzzzzq", "zzzzzzq"] {
                let naive = hay.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle.as_bytes()));
                assert_eq!(contains_ascii_ci(hay.as_bytes(), needle.as_bytes()), naive, "{hay} / {needle}");
            }
        }
    }

    /// WSL の中の検索が、Windows 側から 1 フォルダーずつ調べた結果と一致する。
    /// 実行例: MYFILER_WSL_TEST=Ubuntu cargo test wsl_matches -- --ignored
    #[test]
    #[ignore = "WSL が必要"]
    fn wsl_matches_walk() {
        let distro = std::env::var("MYFILER_WSL_TEST").unwrap_or_else(|_| "Ubuntu".into());
        let sh = |script: &str| {
            let out = std::process::Command::new("wsl.exe").args(["-d", &distro, "--exec", "bash", "-c", script]).stdin(std::process::Stdio::null()).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        let dir = sh(r##"d=$(mktemp -d "/tmp/myfiler it's-XXXXXX"); cd "$d"
mkdir -p 'a b/c/d/e/f/g' .hid/x "q'q" 'br[1]'; echo Hello > 'a b/c/d/e/f/g/deep.txt'; echo hello > .hid/x/.dot.txt
echo 'say HELLO' > "q'q/h:i?.txt"; echo x > 'br[1]/a[b].txt'; echo hello > $'nl\nname.txt'; : > empty.txt
ln -s 'a b' ldir; ln -s 'a b/c/d/e/f/g/deep.txt' lfile.txt; ln -s nowhere lbad.txt; mkfifo ff.txt
printf '予定表 Hello' | iconv -t SHIFT_JIS > sjis.txt; echo '予定表 ＡＢＣ' > utf8予定.txt
printf '\xff\xfe' > u16.txt; printf '予定表 Hello' | iconv -t UTF-16LE >> u16.txt; echo 'gz Hello 予定表' | gzip > t.GZ
printf 'hello\0bin' > bin.dat; echo $'\u212a' > kelvin.txt; echo "$d""##);
        let root = format!(r"\\wsl.localhost\{}{}", distro, dir.replace('/', "\\"));
        let list = |f: &dyn Fn(&mut Vec<String>)| { let mut v = Vec::new(); f(&mut v); v.sort(); v };
        let row = |e: FileEntry| format!("{} {} {} {}", e.full_path(), e.is_dir, e.size, e.modified_ft);
        let mut failures = Vec::new();
        for (q, cs, re, grep) in [
            ("txt", false, false, false), ("TXT", true, false, false), ("*.txt", false, false, false), ("d* ?eep.txt", false, false, false),
            ("予定", false, false, false), ("a[b", false, false, false), ("b", false, false, false), ("'", false, false, false),
            (r"^\.", false, true, false), ("nl", false, false, false), ("zzz", false, false, false),
            ("hello", false, false, true), ("Hello", true, false, true), ("予定表", false, false, true), ("ａｂｃ", false, false, true),
            ("k", false, false, true), (r"h.llo$", false, true, true), ("zzz", false, false, true),
        ] {
            let o = opts(cs, re, grep);
            let m = Matcher::new(q, o).unwrap();
            let c = AtomicBool::new(false);
            let slow = list(&|v| { run(&root, &m, o, true, &c, |b, _| v.extend(b.into_iter().map(row))); });
            let fast = list(&|v| assert_eq!(run_wsl(&root, &m, q, o, &c, &mut |b: Vec<FileEntry>, _| v.extend(b.into_iter().map(row))), Some((false, false)), "{q}"));
            println!("{q} cs={cs} re={re} grep={grep}: {} 件", slow.len());
            if slow != fast {
                failures.push(format!("{q} grep={grep}\n  walk={slow:#?}\n  wsl={fast:#?}"));
            }
        }
        sh(&format!("rm -r '{}'", dir.replace('\'', r"'\''")));
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}
