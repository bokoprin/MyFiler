//! 今のフォルダー以下を探す（ファイル名、または中身）。
//! 別スレッドで動かし、見つかった分を少しずつ on_batch に渡す。
use std::collections::HashMap;
use std::os::windows::fs::MetadataExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use regex::{Regex, RegexBuilder};
use crate::entry::{FileEntry, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_REPARSE_POINT};

const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
/// これより大きいファイルは中身を調べない
pub const GREP_MAX_BYTES: u64 = 32 * 1024 * 1024;
/// 結果がこれを超えたら打ち切る
pub const MAX_RESULTS: usize = 100_000;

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
    /// 最後まで探し終えたか（途中でタブを切り替えたら false のまま）
    pub complete: bool,
    pub truncated: bool,
    pub scanned_dirs: u64,
    pub error: Option<String>,
    /// Everything の索引で探した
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
    Regex(Regex),
}

impl Matcher {
    pub fn new(query: &str, opts: SearchOptions) -> Result<Matcher, String> {
        let q = query.trim();
        if q.is_empty() {
            return Err("検索する文字を入れてください".into());
        }
        if opts.regex || opts.grep {
            // 中身の検索は、正規表現でなければ文字列そのまま（スペースも含めて）探す
            let pat = if opts.regex { q.to_string() } else { regex::escape(q) };
            let re = RegexBuilder::new(&pat)
                .case_insensitive(!opts.case_sensitive)
                .size_limit(8 * 1024 * 1024)
                .build()
                .map_err(|e| format!("正規表現が正しくありません: {}", first_line(&e.to_string())))?;
            return Ok(Matcher::Regex(re));
        }
        let terms = q
            .split_whitespace()
            .map(|t| if opts.case_sensitive { t.to_string() } else { t.to_lowercase() })
            .collect();
        Ok(Matcher::Terms { terms, case_sensitive: opts.case_sensitive })
    }

    pub fn is_match(&self, text: &str) -> bool {
        match self {
            Matcher::Regex(re) => re.is_match(text),
            Matcher::Terms { terms, case_sensitive } => {
                let owned;
                let t: &str = if *case_sensitive {
                    text
                } else {
                    owned = text.to_lowercase();
                    &owned
                };
                terms.iter().all(|term| {
                    if term.contains('*') || term.contains('?') {
                        crate::dir_reader::wildcard_match(term, t)
                    } else {
                        t.contains(term.as_str())
                    }
                })
            }
        }
    }
}

fn first_line(s: &str) -> String {
    s.lines().filter(|l| !l.trim().is_empty()).last().unwrap_or(s).trim().to_string()
}

/// .gz を展開したときに読む上限（これを超える分は探さない）
const GZ_MAX_BYTES: u64 = 256 * 1024 * 1024;

/// ファイルの中身を文字列にする。バイナリと思われるもの・大きすぎるものは None。
/// .gz は展開した中身を探す。
pub fn read_text(path: &str, size: u64) -> Option<String> {
    if size > GREP_MAX_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.starts_with(&[0x1F, 0x8B]) && path.to_ascii_lowercase().ends_with(".gz") {
        return decode_text(&gunzip(&bytes)?);
    }
    decode_text(&bytes)
}

/// gzip を展開する（複数のメンバーが続くものにも対応）。壊れていれば None。
fn gunzip(bytes: &[u8]) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::with_capacity(bytes.len() * 4);
    let mut dec = flate2::read::MultiGzDecoder::new(bytes).take(GZ_MAX_BYTES);
    match dec.read_to_end(&mut out) {
        Ok(_) => Some(out),
        // 途中で壊れていても、読めたところまでは探す
        Err(_) if !out.is_empty() => Some(out),
        Err(_) => None,
    }
}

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
    // 先頭に NUL があればバイナリとみなす
    let head = &body[..body.len().min(8192)];
    if memchr_nul(head) {
        return None;
    }
    match std::str::from_utf8(body) {
        Ok(s) => Some(s.to_string()),
        Err(_) => Some(encoding_rs::SHIFT_JIS.decode(body).0.into_owned()),
    }
}

fn memchr_nul(b: &[u8]) -> bool {
    b.contains(&0)
}

/// 検索の結果のまとめ。
pub struct Outcome {
    pub truncated: bool,
    pub scanned_dirs: u64,
    pub everything: bool,
}

/// root 以下を探す。名前の検索で Everything が使えればその索引に問い合わせ、
/// 使えなければ（起動していない・索引に無い場所・中身の検索）フォルダーを順に調べる。
pub fn run_best(
    root: &str,
    matcher: &Matcher,
    query: &str,
    opts: SearchOptions,
    show_hidden: bool,
    cancel: &AtomicBool,
    mut on_batch: impl FnMut(Vec<FileEntry>, u64),
) -> Outcome {
    if !opts.grep {
        if let Some(truncated) = run_everything(root, matcher, query, opts, show_hidden, cancel, &mut on_batch) {
            return Outcome { truncated, scanned_dirs: 0, everything: true };
        }
    }
    let (truncated, scanned_dirs) = run(root, matcher, opts, show_hidden, cancel, on_batch);
    Outcome { truncated, scanned_dirs, everything: false }
}

/// Everything に渡す検索文字列。root 以下に限る語 + 名前の条件。
/// Everything の結果は最後に自前の条件でもう一度確かめるので、ここは「漏れがない」ことだけを守る。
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
        // 演算子や関数（| ! < > : など）と解釈されないように囲む
        if term.chars().any(|c| "|!<>:()&".contains(c)) || term.starts_with('-') {
            out.push_str(&format!(" \"{}\"", term));
        } else {
            out.push(' ');
            out.push_str(term);
        }
    }
    Some(out)
}

/// 8.3 形式の短い名前を含むパスを長い名前にする（できなければそのまま）。
fn long_path(path: &str) -> String {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let mut buf = vec![0u16; 1024];
    let n = unsafe { windows::Win32::Storage::FileSystem::GetLongPathNameW(windows::core::PCWSTR(wide.as_ptr()), Some(&mut buf)) } as usize;
    if n == 0 || n >= buf.len() {
        return path.to_string();
    }
    String::from_utf16_lossy(&buf[..n])
}

/// ハンドルを開かない GetFileAttributesW で属性を軽く調べる（スタックバッファ優先でヒープ確保を回避）。無ければ None。
fn file_attributes(path: &str) -> Option<u32> {
    let mut stack = [0u16; 320];
    let mut heap = Vec::new();
    let mut n = 0usize;
    for u in path.encode_utf16() {
        if n + 1 >= stack.len() {
            heap.extend(path.encode_utf16());
            heap.push(0);
            let a = unsafe { windows::Win32::Storage::FileSystem::GetFileAttributesW(windows::core::PCWSTR(heap.as_ptr())) };
            return if a == u32::MAX { None } else { Some(a) };
        }
        stack[n] = u;
        n += 1;
    }
    stack[n] = 0;
    let a = unsafe { windows::Win32::Storage::FileSystem::GetFileAttributesW(windows::core::PCWSTR(stack.as_ptr())) };
    if a == u32::MAX { None } else { Some(a) }
}

/// root より下で、隠し・システム属性のフォルダーの中にあるか（root 自身とその上は見ない）。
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

/// Everything で探す。使えなかったときは None（そのときは何も on_batch に渡していない）。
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
    // Everything は正式な長い名前で索引を持つので、短い名前（PROGRA~1 など）は長い名前にして聞く
    // 相対パスでは Everything の結果と突き合わせられないので、絶対パスのときだけ使う
    let b = root.as_bytes();
    if !(b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' || root.starts_with("\\\\")) {
        return None;
    }
    let long_root = long_path(root);
    let search = everything_query(&long_root, query, opts)?;
    let client = crate::everything_ipc::Client::connect()?;
    let first = client.query(&search, 0, PAGE, cancel)?;
    if first.total == 0 {
        // 0 件のとき、その場所が Everything の索引に入っているかを確かめる（ネットワークドライブなど）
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
    // 結果のパスは開いているフォルダーと同じ書き方に戻す（「場所」列を相対で出すため）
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
            // 属性はこちらで調べる（索引が古くて、もう無い項目は出さない）
            let Some(attributes) = file_attributes(&crate::winutil::combine_path(&it.path, &it.name)) else { continue };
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
                is_dir: it.is_dir,
                size: it.size,
                computed_folder_size: None,
                modified_ft: it.modified_ft,
                zip_inner: None,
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

/// root 以下を探す。on_batch(見つかった分, 調べたフォルダー数) は約 0.3 秒ごとに呼ばれる。
/// 戻り値は (打ち切ったか, 調べたフォルダー数)。
pub fn run(
    root: &str,
    matcher: &Matcher,
    opts: SearchOptions,
    show_hidden: bool,
    cancel: &AtomicBool,
    mut on_batch: impl FnMut(Vec<FileEntry>, u64),
) -> (bool, u64) {
    let mut stack: Vec<String> = vec![root.to_string()];
    let mut batch: Vec<FileEntry> = Vec::new();
    let mut total = 0usize;
    let mut scanned = 0u64;
    let mut last_send = Instant::now();
    let mut truncated = false;

    'outer: while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return (false, scanned);
        }
        scanned += 1;
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let parent: Arc<str> = Arc::from(dir.as_str());
        let mut subdirs = Vec::new();
        for item in rd.flatten() {
            if cancel.load(Ordering::Relaxed) {
                return (false, scanned);
            }
            let Ok(md) = item.metadata() else { continue };
            let attrs = md.file_attributes();
            if !show_hidden && (attrs & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM)) != 0 {
                continue;
            }
            let name = item.file_name().to_string_lossy().into_owned();
            let is_dir = md.is_dir();
            if is_dir && (attrs & FILE_ATTRIBUTE_REPARSE_POINT) == 0 {
                subdirs.push(crate::winutil::combine_path(&dir, &name));
            }
            let hit = if opts.grep {
                !is_dir && {
                    let full = crate::winutil::combine_path(&dir, &name);
                    read_text(&full, md.file_size()).map(|t| matcher.is_match(&t)).unwrap_or(false)
                }
            } else {
                matcher.is_match(&name)
            };
            if hit {
                batch.push(FileEntry {
                    name,
                    parent_path: Arc::clone(&parent),
                    location_path: None,
                    is_dir,
                    size: if is_dir { 0 } else { md.file_size() },
                    computed_folder_size: None,
                    modified_ft: md.last_write_time(),
                    zip_inner: None,
                });
                total += 1;
                if total >= MAX_RESULTS {
                    truncated = true;
                    break 'outer;
                }
            }
            if last_send.elapsed() >= Duration::from_millis(300) {
                on_batch(std::mem::take(&mut batch), scanned);
                last_send = Instant::now();
            }
        }
        // 名前順に近い順で見つかるよう、逆順に積む
        subdirs.sort_by(|a, b| crate::winutil::cmp_logical(b, a));
        stack.extend(subdirs);
    }
    if !batch.is_empty() || !cancel.load(Ordering::Relaxed) {
        on_batch(batch, scanned);
    }
    (truncated, scanned)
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
        // 中身の検索では記号もそのまま探す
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
    fn walk() {
        let root = std::env::temp_dir().join(format!("myfiler_search_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub").join("深い")).unwrap();
        std::fs::write(root.join("a.txt"), "hello world").unwrap();
        std::fs::write(root.join("sub").join("b.log"), "nothing").unwrap();
        let (sjis, _, _) = encoding_rs::SHIFT_JIS.encode("予定表 Hello");
        std::fs::write(root.join("sub").join("深い").join("c.txt"), &sjis).unwrap();
        std::fs::write(root.join("sub").join("bin.dat"), [0u8, 1, 2, b'h', b'e', b'l', b'l', b'o']).unwrap();
        // .gz（2つのメンバーをつなげたもの）の中身も探す
        let mut gz = Vec::new();
        for part in ["first line
", "trace Hello gz
"] {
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
