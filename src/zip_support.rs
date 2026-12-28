use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::Storage::FileSystem::LocalFileTimeToFileTime;
use windows::Win32::System::Time::SystemTimeToFileTime;
use crate::entry::{FileEntry, NO_FOLDER_SIZE};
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

struct ZipItem {
    name: String,
    is_dir: bool,
    size: u64,
    modified_ft: u64,
}

struct ZipIndex {
    stamp: u64,
    length: u64,
    items: Vec<ZipItem>,
    estimated_bytes: u64,
}

struct CachedIndex {
    index: Arc<ZipIndex>,
    last_use: u64,
}

const CACHE_BUDGET: u64 = 8 * 1024 * 1024;
static ZIP_CACHE: OnceLock<Mutex<(u64, HashMap<String, CachedIndex>)>> = OnceLock::new();

fn get_index(zip_file: &str, cancel: &AtomicBool) -> Result<Arc<ZipIndex>, String> {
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
        if let Some(c) = map.get_mut(&key)
            && c.index.stamp == stamp
            && c.index.length == length
        {
            *clock += 1;
            c.last_use = *clock;
            return Ok(Arc::clone(&c.index));
        }
        map.remove(&key);
    }

    let (items, estimated_bytes) = if is_zip_format(zip_file) {
        read_zip_items(zip_file, cancel)?
    } else {
        read_libarchive_items(zip_file, cancel)?
    };
    let index = Arc::new(ZipIndex { stamp, length, items, estimated_bytes });

    if estimated_bytes <= CACHE_BUDGET
        && let Ok(mut guard) = cache.lock()
    {
        let (clock, map) = &mut *guard;
        map.remove(&key);
        while map.len() >= 8
            || map.values().map(|v| v.index.estimated_bytes).sum::<u64>() + estimated_bytes > CACHE_BUDGET
        {
            let Some(oldest) = map.iter().min_by_key(|(_, v)| v.last_use).map(|(k, _)| k.clone()) else { break };
            map.remove(&oldest);
        }
        *clock += 1;
        map.insert(key, CachedIndex { index: Arc::clone(&index), last_use: *clock });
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

/// 移動しても読み込み済みの内容を捨てないリーダー。
/// zip クレートは項目ごとに短い見出しへ移動して読むので、BufReader では毎回読み直しになってしまう。
struct BlockReader<R> {
    inner: R,
    /// 次に読む位置と、inner の現在位置
    pos: u64,
    inner_pos: u64,
    /// block には block_start からの内容が入っている
    block: Vec<u8>,
    block_start: u64,
}

impl<R: Read + Seek> BlockReader<R> {
    const BLOCK: usize = 16 * 1024;

    /// inner は先頭にあること。
    fn new(inner: R) -> Self {
        Self { inner, pos: 0, inner_pos: 0, block: Vec::new(), block_start: 0 }
    }

    fn read_inner(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.inner_pos != self.pos {
            self.inner_pos = self.inner.seek(SeekFrom::Start(self.pos))?;
        }
        let n = self.inner.read(buf)?;
        self.inner_pos += n as u64;
        Ok(n)
    }
}

impl<R: Read + Seek> Read for BlockReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let cached = |r: &Self| {
            let offset = r.pos.checked_sub(r.block_start).and_then(|o| usize::try_from(o).ok());
            offset.filter(|&o| o < r.block.len())
        };
        let offset = match cached(self) {
            Some(o) => o,
            None if buf.len() >= Self::BLOCK => {
                let n = self.read_inner(buf)?;
                self.pos += n as u64;
                return Ok(n);
            }
            None => {
                let mut block = std::mem::take(&mut self.block);
                block.resize(Self::BLOCK, 0);
                let n = self.read_inner(&mut block)?;
                block.truncate(n);
                self.block = block;
                self.block_start = self.pos;
                0
            }
        };
        let n = buf.len().min(self.block.len() - offset);
        buf[..n].copy_from_slice(&self.block[offset..offset + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl<R: Read + Seek> Seek for BlockReader<R> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.pos = match to {
            SeekFrom::Start(p) => p,
            SeekFrom::Current(d) => {
                self.pos.checked_add_signed(d).ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?
            }
            SeekFrom::End(_) => {
                self.inner_pos = self.inner.seek(to)?;
                self.inner_pos
            }
        };
        Ok(self.pos)
    }
}

fn read_zip_items(zip_file: &str, cancel: &AtomicBool) -> Result<(Vec<ZipItem>, u64), String> {
    let file = File::open(zip_file).map_err(|e| format!("ZIP を開けません: {}", e))?;
    let mut archive = zip::ZipArchive::new(BlockReader::new(file)).map_err(|e| format!("ZIP の読み込みに失敗: {}", e))?;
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

/// 大文字小文字を区別せずに name が prefix で始まるか（prefix_lower は prefix を小文字化したもの）。
fn starts_with_ci(name: &str, prefix: &str, prefix_lower: &str) -> bool {
    match name.as_bytes().get(..prefix.len()) {
        None => false,
        Some(head) if head.is_ascii() && prefix.is_ascii() => head.eq_ignore_ascii_case(prefix.as_bytes()),
        _ => name.to_lowercase().starts_with(prefix_lower),
    }
}

/// アーカイブ内のフォルダー（inner = "" ならルート）の直下の項目を返す。
pub fn enumerate(zip_file: &str, inner: &str, cancel: &AtomicBool) -> Result<Vec<FileEntry>, String> {
    let index = get_index(zip_file, cancel)?;
    let prefix = if inner.is_empty() { String::new() } else { format!("{}/", inner) };
    let prefix_lower = prefix.to_lowercase();
    let base_path: Arc<str> = if inner.is_empty() {
        Arc::from(zip_file)
    } else {
        Arc::from(format!("{}\\{}", zip_file, inner.replace('/', "\\")))
    };

    let mut dirs: HashMap<String, (String, u64, bool)> = HashMap::new();
    let mut result = Vec::new();
    let mut found = inner.is_empty();
    // 同じフォルダーの項目はふつう連続しているので、直前と同じ名前なら登録を省く
    let mut last_dir = "";

    for it in &index.items {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        if it.is_dir && crate::winutil::path_equals(&it.name, inner) {
            found = true;
            continue;
        }
        if !starts_with_ci(&it.name, &prefix, &prefix_lower) || !it.name.is_char_boundary(prefix.len()) {
            continue;
        }
        found = true;
        let rest = &it.name[prefix.len()..];
        if let Some(slash) = rest.find('/') {
            let dn = &rest[..slash];
            if dn != last_dir {
                last_dir = dn;
                dirs.entry(dn.to_lowercase()).or_insert_with(|| (dn.to_string(), index.stamp, false));
            }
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
                modified_ft: it.modified_ft,
                zip_inner: Some(it.name.clone().into_boxed_str()),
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
            size: NO_FOLDER_SIZE,
            modified_ft: ft,
            zip_inner: Some(format!("{}{}", prefix, name).into_boxed_str()),
        });
    }
    Ok(result)
}

struct ExtractWriter {
    file: BufWriter<File>,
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
        file: BufWriter::with_capacity(64 * 1024, file),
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

/// 展開先フォルダー。書き込み先が必ずその中に収まることを確かめながら 1 ファイルずつ書く。
struct Dest<'a> {
    dir: &'a str,
    root_prefix: String,
    /// 直前に作成・確認した親フォルダー（同じフォルダーのファイルが続くとき確認を省く）
    checked_parent: PathBuf,
    total_written: u64,
}

impl<'a> Dest<'a> {
    fn new(dir: &'a str) -> Result<Self, String> {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let root_prefix = canonical_dir_prefix(Path::new(dir))
            .ok_or_else(|| "展開先フォルダーを確認できません".to_string())?;
        Ok(Self { dir, root_prefix, checked_parent: PathBuf::new(), total_written: 0 })
    }

    fn create_dir(&self, rel: &str) {
        let _ = fs::create_dir_all(combine_path(self.dir, rel));
    }

    fn write(&mut self, rel: &str, write_entry: impl FnOnce(&mut ExtractWriter) -> Result<(), String>) -> Result<(), String> {
        let target = PathBuf::from(combine_path(self.dir, rel));
        if let Some(parent) = target.parent()
            && parent != self.checked_parent
        {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            if !is_under_dest_root(parent, &self.root_prefix) {
                return Err(format!("展開先が不正です: {}", rel));
            }
            self.checked_parent = parent.to_path_buf();
        }
        extract_file(&target, &mut self.total_written, write_entry)
    }
}

/// 展開する項目の選択（None なら全部）。選んだ項目の名前から始まる相対パスに直す。
struct Picks(Option<HashMap<String, usize>>);

impl Picks {
    fn new(inner_paths: &[String]) -> Self {
        Self(Some(inner_paths.iter().map(|p| (p.to_lowercase(), leaf_start(p))).collect()))
    }

    /// 選ばれた項目そのものか、その中の項目なら、展開先での相対パスを返す。
    fn target_rel(&self, name: &str) -> Option<String> {
        let name = name.trim_end_matches('/');
        let cut = match &self.0 {
            None => 0,
            Some(cuts) => {
                let lower = name.to_lowercase();
                *cuts
                    .get(&lower)
                    .or_else(|| lower.match_indices('/').find_map(|(i, _)| cuts.get(&lower[..i])))?
            }
        };
        sanitize_rel_path(name.get(cut..)?)
    }
}

fn leaf_start(inner: &str) -> usize {
    inner.rfind('/').map_or(0, |i| i + 1)
}

fn extract_picked(archive_file: &str, picks: &Picks, dest_dir: &str) -> Result<(), String> {
    let mut dest = Dest::new(dest_dir)?;
    if is_zip_format(archive_file) {
        extract_zip(archive_file, picks, &mut dest)
    } else {
        extract_libarchive(archive_file, picks, &mut dest)
    }
}

/// アーカイブ内の選択項目を dest_dir へ展開し、展開したトップレベルパスのリストを返す。
pub fn extract(archive_file: &str, inner_paths: &[String], dest_dir: &str) -> Result<Vec<String>, String> {
    extract_picked(archive_file, &Picks::new(inner_paths), dest_dir)?;
    let mut tops: Vec<String> = inner_paths
        .iter()
        .filter_map(|p| sanitize_rel_path(&p[leaf_start(p)..]))
        .map(|rel| combine_path(dest_dir, &rel))
        .collect();
    tops.dedup();
    for top in &tops {
        if !Path::new(top).exists() {
            let _ = fs::create_dir_all(top);
        }
    }
    Ok(tops)
}

/// アーカイブ全体を parent の下の新しいフォルダーへ展開する。
/// 同じ名前のものが既にあれば「名前 (2)」のように番号を付け、既存のファイルには触れない。
pub fn extract_to_new_folder(archive_file: &str, parent: &str, base_name: &str) -> Result<(), String> {
    let mut n = 1u32;
    let dest = loop {
        let name = if n == 1 { base_name.to_string() } else { format!("{} ({})", base_name, n) };
        let dest = combine_path(parent, &name);
        match fs::create_dir(&dest) {
            Ok(()) => break dest,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && n < 10_000 => n += 1,
            Err(e) => return Err(e.to_string()),
        }
    };
    let result = extract_picked(archive_file, &Picks(None), &dest);
    if result.is_err() {
        // 何も展開できなかったときだけ、作ったフォルダーを消す（空でなければ失敗して残る）
        let _ = fs::remove_dir(&dest);
    }
    result
}

fn extract_zip(file: &str, picks: &Picks, dest: &mut Dest) -> Result<(), String> {
    let file = File::open(file).map_err(|e| e.to_string())?;
    let mut archive = zip::ZipArchive::new(BlockReader::new(file)).map_err(|e| e.to_string())?;
    for i in 0..archive.len() {
        let name = {
            let entry = archive.by_index_raw(i).map_err(|e| e.to_string())?;
            decode_zip_name(entry.name_raw()).replace('\\', "/")
        };
        let Some(rel) = picks.target_rel(&name) else { continue };
        if name.ends_with('/') {
            dest.create_dir(&rel);
            continue;
        }
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        dest.write(&rel, |out| io::copy(&mut entry, out).map(|_| ()).map_err(|e| e.to_string()))?;
    }
    Ok(())
}

/// libarchive で読む形式の展開。読めない項目があっても残りを展開し、最初のエラーを返す。
fn extract_libarchive(file: &str, picks: &Picks, dest: &mut Dest) -> Result<(), String> {
    let mut rd = crate::libarchive::Reader::open(file)?;
    let mut first_err: Option<String> = None;
    while let Some(e) = rd.next() {
        let e = e?;
        let Some(rel) = picks.target_rel(&e.name) else { continue };
        if e.is_dir {
            dest.create_dir(&rel);
            continue;
        }
        if e.size > EXTRACT_MAX_FILE_BYTES {
            first_err.get_or_insert_with(|| "展開後のファイルサイズが上限（512 MiB）を超えています".into());
            continue;
        }
        if e.size > EXTRACT_MAX_TOTAL_BYTES - dest.total_written {
            return Err("展開後の合計サイズが上限（2 GiB）を超えています".into());
        }
        if let Err(err) = dest.write(&rel, |out| rd.copy_data(out)) {
            first_err.get_or_insert(err);
        }
    }
    first_err.map_or(Ok(()), Err)
}

const EDIT_PREFIX: &str = "edit-";

fn temp_root() -> String {
    combine_path(&std::env::temp_dir().to_string_lossy(), "MyFiler")
}

/// SSH 接続先から開いて編集するファイルの置き場所。
pub fn new_edit_dir() -> String {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    combine_path(&temp_root(), &format!("{}{}-{}-{}", EDIT_PREFIX, std::process::id(), tick_ms(), n))
}

pub fn new_temp_dir() -> String {
    combine_path(&temp_root(), &format!("zip-{}-{}", std::process::id(), tick_ms()))
}

/// 1日以上前の一時展開フォルダーを削除する（起動後にバックグラウンド実行）。
/// 編集用のファイルは開いたままのことがあるので、30 日残す。
pub fn cleanup_temp() {
    let root = temp_root();
    let Ok(entries) = fs::read_dir(&root) else { return };
    let days_ago = |n: u64| SystemTime::now().checked_sub(Duration::from_secs(86_400 * n));
    for entry in entries.flatten() {
        let path = entry.path();
        let cutoff = days_ago(if entry.file_name().to_string_lossy().starts_with(EDIT_PREFIX) { 30 } else { 1 });
        if path.is_dir()
            && let (Some(cutoff), Ok(mtime)) = (cutoff, entry.metadata().and_then(|m| m.modified()))
            && mtime < cutoff
        {
            let _ = fs::remove_dir_all(&path);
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

    #[test]
    fn block_reader_matches_plain_reader() {
        let data: Vec<u8> = (0..100_000u32).map(|i| (i * 7 / 3) as u8).collect();
        let mut plain = io::Cursor::new(data.clone());
        let mut block = BlockReader::new(io::Cursor::new(data));
        let mut seed = 1u32;
        let mut next = |n: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 8) % n
        };
        for _ in 0..3000 {
            let to = match next(4) {
                0 => SeekFrom::Start(next(110_000) as u64),
                1 => SeekFrom::End(-(next(100_000) as i64)),
                2 => SeekFrom::Current(next(300) as i64),
                _ => SeekFrom::Current(0),
            };
            assert_eq!(plain.seek(to).unwrap(), block.seek(to).unwrap());
            let len = if next(8) == 0 { next(40_000) } else { next(200) } as u64;
            let (mut a, mut b) = (Vec::new(), Vec::new());
            Read::by_ref(&mut plain).take(len).read_to_end(&mut a).unwrap();
            Read::by_ref(&mut block).take(len).read_to_end(&mut b).unwrap();
            assert!(a == b);
        }
    }

    #[test]
    fn zip_extracts_picked_items_and_keeps_existing_folder() {
        let root = std::env::temp_dir().join(format!("myfiler-zip-test-{}-{}", std::process::id(), tick_ms()));
        fs::create_dir(&root).unwrap();
        let arc = root.join("t.zip");
        let mut zip = zip::ZipWriter::new(File::create(&arc).unwrap());
        for (name, body) in [("Docs/a.txt", "a"), ("Docs/in/b.txt", "b"), ("Docs2/c.txt", "c"), ("d.txt", "d")] {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(body.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        let arc_s = arc.to_string_lossy().to_string();
        let root_s = root.to_string_lossy().to_string();

        let list = |inner: &str| {
            let mut v: Vec<String> = enumerate(&arc_s, inner, &AtomicBool::new(false)).unwrap().into_iter().map(|e| e.name).collect();
            v.sort();
            v
        };
        assert_eq!(list(""), ["Docs", "Docs2", "d.txt"]);
        assert_eq!(list("docs"), ["a.txt", "in"]);
        assert!(enumerate(&arc_s, "none", &AtomicBool::new(false)).is_err());

        let out = root.join("out");
        let out_s = out.to_string_lossy().to_string();
        let tops = extract(&arc_s, &["Docs".to_string(), "d.txt".to_string()], &out_s).unwrap();
        assert_eq!(tops, [combine_path(&out_s, "Docs"), combine_path(&out_s, "d.txt")]);
        assert_eq!(fs::read_to_string(out.join("Docs").join("in").join("b.txt")).unwrap(), "b");
        assert!(!out.join("Docs2").exists());

        // 同名のフォルダーがあれば別の名前で展開し、中のファイルは変えない
        fs::create_dir(root.join("t")).unwrap();
        fs::write(root.join("t").join("d.txt"), b"mine").unwrap();
        extract_to_new_folder(&arc_s, &root_s, "t").unwrap();
        assert_eq!(fs::read_to_string(root.join("t").join("d.txt")).unwrap(), "mine");
        assert_eq!(fs::read_to_string(root.join("t (2)").join("d.txt")).unwrap(), "d");
        assert_eq!(fs::read_to_string(root.join("t (2)").join("Docs2").join("c.txt")).unwrap(), "c");
        fs::remove_dir_all(&root).unwrap();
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

        extract_to_new_folder(&arc_s, &root.to_string_lossy(), "all").unwrap();
        assert_eq!(fs::read_to_string(root.join("all").join("a.txt")).unwrap(), "hello");
        assert!(root.join("all").join("sub").join("深い").join("b.txt").is_file());
        let _ = fs::remove_dir_all(&root);
    }
}
