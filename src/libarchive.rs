//! Windows 標準の archiveint.dll（libarchive）で 7z・rar などを読む。
//! DLL は実行時に読み込むので、無い環境では「開けません」になるだけで起動には影響しない。
use std::ffi::c_void;
use std::sync::OnceLock;
use windows::core::{s, w};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

type Arch = *mut c_void;
type Ent = *mut c_void;

#[allow(non_snake_case)]
struct Api {
    read_new: unsafe extern "C" fn() -> Arch,
    support_format_all: unsafe extern "C" fn(Arch) -> i32,
    support_filter_all: unsafe extern "C" fn(Arch) -> i32,
    open_filename_w: unsafe extern "C" fn(Arch, *const u16, usize) -> i32,
    next_header: unsafe extern "C" fn(Arch, *mut Ent) -> i32,
    pathname_w: unsafe extern "C" fn(Ent) -> *const u16,
    pathname_utf8: unsafe extern "C" fn(Ent) -> *const u8,
    pathname: unsafe extern "C" fn(Ent) -> *const u8,
    entry_size: unsafe extern "C" fn(Ent) -> i64,
    entry_mtime: unsafe extern "C" fn(Ent) -> i64,
    entry_filetype: unsafe extern "C" fn(Ent) -> u32,
    entry_is_encrypted: unsafe extern "C" fn(Ent) -> i32,
    read_data: unsafe extern "C" fn(Arch, *mut c_void, usize) -> isize,
    read_free: unsafe extern "C" fn(Arch) -> i32,
    error_string: unsafe extern "C" fn(Arch) -> *const u8,
}

unsafe impl Send for Api {}
unsafe impl Sync for Api {}

const ARCHIVE_EOF: i32 = 1;
const ARCHIVE_WARN: i32 = -20;
const AE_IFMT: u32 = 0o170000;
const AE_IFDIR: u32 = 0o040000;

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let h = LoadLibraryExW(w!("archiveint.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        macro_rules! f {
            ($name:expr) => {
                std::mem::transmute(GetProcAddress(h, $name)?)
            };
        }
        Some(Api {
            read_new: f!(s!("archive_read_new")),
            support_format_all: f!(s!("archive_read_support_format_all")),
            support_filter_all: f!(s!("archive_read_support_filter_all")),
            open_filename_w: f!(s!("archive_read_open_filename_w")),
            next_header: f!(s!("archive_read_next_header")),
            pathname_w: f!(s!("archive_entry_pathname_w")),
            pathname_utf8: f!(s!("archive_entry_pathname_utf8")),
            pathname: f!(s!("archive_entry_pathname")),
            entry_size: f!(s!("archive_entry_size")),
            entry_mtime: f!(s!("archive_entry_mtime")),
            entry_filetype: f!(s!("archive_entry_filetype")),
            entry_is_encrypted: f!(s!("archive_entry_is_encrypted")),
            read_data: f!(s!("archive_read_data")),
            read_free: f!(s!("archive_read_free")),
            error_string: f!(s!("archive_error_string")),
        })
    })
    .as_ref()
}

/// アーカイブ内の 1 項目。
pub struct Entry {
    /// 区切りは "/"、前後の "/" は取り除いたもの
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    /// FILETIME（UTC, 100ns 単位）
    pub modified_ft: u64,
    pub encrypted: bool,
}

pub struct Reader {
    api: &'static Api,
    a: Arch,
}

impl Drop for Reader {
    fn drop(&mut self) {
        unsafe { (self.api.read_free)(self.a); }
    }
}

unsafe fn cstr_bytes<'a>(p: *const u8) -> Option<&'a [u8]> {
    if p.is_null() {
        return None;
    }
    let mut n = 0;
    while unsafe { *p.add(n) } != 0 {
        n += 1;
    }
    Some(unsafe { std::slice::from_raw_parts(p, n) })
}

impl Reader {
    pub fn open(path: &str) -> Result<Reader, String> {
        let api = api().ok_or_else(|| "この Windows では 7z・rar を開けません（archiveint.dll がありません）".to_string())?;
        unsafe {
            let a = (api.read_new)();
            if a.is_null() {
                return Err("アーカイブを開けません".into());
            }
            let r = Reader { api, a };
            (api.support_format_all)(a);
            (api.support_filter_all)(a);
            let wp = crate::winutil::to_wide(path);
            if (api.open_filename_w)(a, wp.as_ptr(), 1 << 16) < ARCHIVE_WARN {
                return Err(format!("アーカイブを開けません: {}", r.error()));
            }
            Ok(r)
        }
    }

    fn error(&self) -> String {
        unsafe {
            cstr_bytes((self.api.error_string)(self.a))
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default()
        }
    }

    /// 次の項目。終わりなら None。
    pub fn next(&mut self) -> Option<Result<Entry, String>> {
        unsafe {
            let mut e: Ent = std::ptr::null_mut();
            let r = (self.api.next_header)(self.a, &mut e);
            if r == ARCHIVE_EOF {
                return None;
            }
            if r < ARCHIVE_WARN || e.is_null() {
                let msg = self.error();
                return Some(Err(if msg.to_lowercase().contains("encrypt") || msg.to_lowercase().contains("passphrase") {
                    "パスワード付きのアーカイブは開けません".to_string()
                } else {
                    format!("アーカイブの読み込みに失敗: {}", msg)
                }));
            }
            let pw = (self.api.pathname_w)(e);
            let raw = if !pw.is_null() {
                let mut n = 0;
                while *pw.add(n) != 0 {
                    n += 1;
                }
                String::from_utf16_lossy(std::slice::from_raw_parts(pw, n))
            } else if let Some(b) = cstr_bytes((self.api.pathname_utf8)(e)) {
                String::from_utf8_lossy(b).into_owned()
            } else if let Some(b) = cstr_bytes((self.api.pathname)(e)) {
                match std::str::from_utf8(b) {
                    Ok(s) => s.to_string(),
                    Err(_) => encoding_rs::SHIFT_JIS.decode(b).0.into_owned(),
                }
            } else {
                String::new()
            };
            let raw = raw.replace('\\', "/");
            let is_dir = ((self.api.entry_filetype)(e) & AE_IFMT) == AE_IFDIR || raw.ends_with('/');
            let mtime = (self.api.entry_mtime)(e);
            let modified_ft = if mtime > 0 { (mtime as u64 + 11_644_473_600) * 10_000_000 } else { 0 };
            Some(Ok(Entry {
                name: raw.trim_matches('/').to_string(),
                is_dir,
                size: (self.api.entry_size)(e).max(0) as u64,
                modified_ft,
                encrypted: (self.api.entry_is_encrypted)(e) > 0,
            }))
        }
    }

    /// 今の項目の中身を out に書き出す。
    pub fn copy_data(&mut self, out: &mut impl std::io::Write) -> Result<(), String> {
        let mut buf = vec![0u8; 1 << 16];
        loop {
            let n = unsafe { (self.api.read_data)(self.a, buf.as_mut_ptr() as *mut c_void, buf.len()) };
            if n == 0 {
                return Ok(());
            }
            if n < 0 {
                let msg = self.error();
                return Err(if msg.to_lowercase().contains("encrypt") || msg.to_lowercase().contains("passphrase") {
                    "パスワード付きのファイルは展開できません".to_string()
                } else {
                    format!("展開に失敗: {}", msg)
                });
            }
            out.write_all(&buf[..n as usize]).map_err(|e| e.to_string())?;
        }
    }
}
