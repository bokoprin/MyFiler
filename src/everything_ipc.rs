//! Everything（voidtools）が起動していれば、その索引にファイル名の検索を問い合わせる。
//! Everything の公開 IPC（WM_COPYDATA / EVERYTHING_IPC_QUERY2W）を直接使うので、DLL は要らない。
//! 問い合わせは呼び出したスレッドで行い、返事はそのスレッドに作った受け取り用ウィンドウで受ける。
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

const COPYDATA_QUERY2W: usize = 18;
const IPC_IS_DB_LOADED: usize = 401;
const REPLY_ID: u32 = 0x4D46_5345;

const REQ_NAME: u32 = 0x1;
const REQ_PATH: u32 = 0x2;
const REQ_SIZE: u32 = 0x10;
const REQ_DATE_MODIFIED: u32 = 0x40;
const REQ_ATTRIBUTES: u32 = 0x100;
const REQUEST: u32 = REQ_NAME | REQ_PATH | REQ_SIZE | REQ_DATE_MODIFIED;
const ITEM_FOLDER: u32 = 0x1;
const SORT_NAME_ASCENDING: u32 = 1;
const REPLY_TIMEOUT: Duration = Duration::from_secs(30);
const SEND_TIMEOUT_MS: u32 = 2000;

pub struct Item {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified_ft: u64,
}

pub struct Page {
    pub total: u32,
    pub items: Vec<Item>,
}

thread_local! {
    static REPLY: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
}

fn find_everything() -> Option<HWND> {
    for cls in [w!("EVERYTHING_TASKBAR_NOTIFICATION"), w!("EVERYTHING_TASKBAR_NOTIFICATION_(1.5a)")] {
        if let Ok(h) = unsafe { FindWindowW(cls, PCWSTR::null()) } {
            if !h.is_invalid() {
                return Some(h);
            }
        }
    }
    None
}

unsafe extern "system" fn reply_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_COPYDATA && lp.0 != 0 {
        let cds = unsafe { &*(lp.0 as *const COPYDATASTRUCT) };
        if cds.dwData == REPLY_ID as usize {
            let bytes = if cds.lpData.is_null() || cds.cbData == 0 {
                Vec::new()
            } else {
                unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) }.to_vec()
            };
            REPLY.with(|r| *r.borrow_mut() = Some(bytes));
            return LRESULT(1);
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// Everything への接続（1回の検索の間だけ使う。作ったスレッドで使うこと）。
pub struct Client {
    everything: HWND,
    reply: HWND,
}

impl Client {
    /// Everything が起動していて索引の読み込みが済んでいれば接続する。
    pub fn connect() -> Option<Client> {
        let everything = find_everything()?;
        let mut loaded: usize = 0;
        let ok = unsafe {
            SendMessageTimeoutW(
                everything,
                WM_USER,
                WPARAM(IPC_IS_DB_LOADED),
                LPARAM(0),
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                SEND_TIMEOUT_MS,
                Some(&mut loaded),
            )
        };
        if ok.0 == 0 || loaded == 0 {
            return None;
        }
        unsafe {
            let hinst = GetModuleHandleW(None).ok()?;
            let cls = w!("MyFilerEverythingReply");
            let wc = WNDCLASSW { lpfnWndProc: Some(reply_proc), hInstance: hinst.into(), lpszClassName: cls, ..Default::default() };
            RegisterClassW(&wc);
            let reply = CreateWindowExW(
                WINDOW_EX_STYLE(0), cls, PCWSTR::null(), WINDOW_STYLE(0),
                0, 0, 0, 0, HWND_MESSAGE, None, hinst, None,
            ).ok()?;
            Some(Client { everything, reply })
        }
    }

    /// 検索文字列 search で offset 件目から最大 max 件を名前順で受け取る。失敗・中止なら None。
    pub fn query(&self, search: &str, offset: u32, max: u32, cancel: &AtomicBool) -> Option<Page> {
        let mut buf: Vec<u8> = Vec::with_capacity(28 + search.len() * 2 + 2);
        for v in [self.reply.0 as usize as u32, REPLY_ID, 0, offset, max, REQUEST, SORT_NAME_ASCENDING] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        for u in search.encode_utf16().chain(std::iter::once(0)) {
            buf.extend_from_slice(&u.to_le_bytes());
        }
        let cds = COPYDATASTRUCT { dwData: COPYDATA_QUERY2W, cbData: buf.len() as u32, lpData: buf.as_ptr() as *mut _ };
        REPLY.with(|r| *r.borrow_mut() = None);
        let mut res: usize = 0;
        let sent = unsafe {
            SendMessageTimeoutW(
                self.everything,
                WM_COPYDATA,
                WPARAM(self.reply.0 as usize),
                LPARAM(&cds as *const _ as isize),
                SMTO_ABORTIFHUNG,
                SEND_TIMEOUT_MS,
                Some(&mut res),
            )
        };
        if sent.0 == 0 || res == 0 {
            return None;
        }
        let start = Instant::now();
        loop {
            if let Some(bytes) = REPLY.with(|r| r.borrow_mut().take()) {
                return parse(&bytes);
            }
            if cancel.load(Ordering::Relaxed) || start.elapsed() > REPLY_TIMEOUT {
                return None;
            }
            unsafe {
                MsgWaitForMultipleObjects(None, false, 50, QS_ALLINPUT);
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        unsafe { let _ = DestroyWindow(self.reply); }
    }
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    let end = at.checked_add(4)?;
    b.get(at..end).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    let end = at.checked_add(8)?;
    b.get(at..end).map(|s| u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
}

/// 文字列（文字数 DWORD + UTF-16 + 終端 NUL）を読み、次の位置を返す。
fn str_at(b: &[u8], at: usize) -> Option<(String, usize)> {
    let len = u32_at(b, at)? as usize;
    let s = at.checked_add(4)?;
    let byte_len = len.checked_mul(2)?;
    let end = s.checked_add(byte_len)?;
    let next = end.checked_add(2)?;
    let bytes = b.get(s..end)?;
    let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    Some((String::from_utf16_lossy(&units), next))
}

/// EVERYTHING_IPC_LIST2 を読む。
fn parse(b: &[u8]) -> Option<Page> {
    let total = u32_at(b, 0)?;
    let num = u32_at(b, 4)? as usize;
    let request = u32_at(b, 12)?;
    if request & (REQ_NAME | REQ_PATH) != (REQ_NAME | REQ_PATH) {
        return None;
    }
    let mut items = Vec::with_capacity(num.min(100_000));
    for i in 0..num {
        let entry_off = 20usize.checked_add(i.checked_mul(8)?)?;
        let flags = u32_at(b, entry_off)?;
        let mut p = u32_at(b, entry_off.checked_add(4)?)? as usize;
        let (name, n) = str_at(b, p)?;
        p = n;
        let (path, n) = str_at(b, p)?;
        p = n;
        let mut size = 0u64;
        let mut modified_ft = 0u64;
        if request & REQ_SIZE != 0 {
            size = u64_at(b, p)?;
            p = p.checked_add(8)?;
        }
        if request & REQ_DATE_MODIFIED != 0 {
            modified_ft = u64_at(b, p)?;
            p = p.checked_add(8)?;
        }
        if request & REQ_ATTRIBUTES != 0 {
            let _ = u32_at(b, p)?;
        }
        let is_dir = flags & ITEM_FOLDER != 0;
        items.push(Item {
            name,
            path,
            is_dir,
            size: if is_dir || size == u64::MAX { 0 } else { size },
            modified_ft: if modified_ft == u64::MAX { 0 } else { modified_ft },
        });
    }
    Some(Page { total, items })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_str(b: &mut Vec<u8>, s: &str) {
        let u: Vec<u16> = s.encode_utf16().collect();
        b.extend_from_slice(&(u.len() as u32).to_le_bytes());
        for x in u.iter().chain(std::iter::once(&0u16)) {
            b.extend_from_slice(&x.to_le_bytes());
        }
    }

    #[test]
    fn parses_list2() {
        let mut b = Vec::new();
        for v in [5u32, 2, 0, REQUEST, 1] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        let data_start = 20 + 2 * 8;
        let mut data = Vec::new();
        let off1 = data_start + data.len();
        push_str(&mut data, "a.txt");
        push_str(&mut data, r"C:\x");
        data.extend_from_slice(&123u64.to_le_bytes());
        data.extend_from_slice(&456u64.to_le_bytes());
        let off2 = data_start + data.len();
        push_str(&mut data, "日本語");
        push_str(&mut data, r"C:\x\y");
        data.extend_from_slice(&u64::MAX.to_le_bytes());
        data.extend_from_slice(&789u64.to_le_bytes());
        for (f, o) in [(0u32, off1), (ITEM_FOLDER, off2)] {
            b.extend_from_slice(&f.to_le_bytes());
            b.extend_from_slice(&(o as u32).to_le_bytes());
        }
        b.extend_from_slice(&data);
        let page = parse(&b).unwrap();
        assert_eq!(page.total, 5);
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].name, "a.txt");
        assert_eq!(page.items[0].path, r"C:\x");
        assert_eq!(page.items[0].size, 123);
        assert_eq!(page.items[0].modified_ft, 456);
        assert_eq!(page.items[1].name, "日本語");
        assert!(page.items[1].is_dir);
        assert_eq!(page.items[1].size, 0);
        assert!(parse(&b[..b.len() - 3]).is_none());
    }
}
