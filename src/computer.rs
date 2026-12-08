use std::sync::{Mutex, OnceLock};
use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{
    GetDriveTypeW, GetLogicalDriveStringsW, GetVolumeInformationW,
};
use crate::winutil::{from_wide_slice, tick_ms, to_wide};

pub const COMPUTER_PATH: &str = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
pub const COMPUTER_NAME: &str = "PC";

pub const DRIVE_FIXED: u32 = 3;
pub const DRIVE_REMOTE: u32 = 4;
pub const DRIVE_REMOVABLE: u32 = 2;
pub const DRIVE_CDROM: u32 = 5;

#[derive(Clone, Debug)]
pub struct DriveSnapshot {
    pub name: String,
    pub root: String,
    pub drive_type: u32,
}

pub fn is_computer_path(path: Option<&str>) -> bool {
    match path {
        Some(p) => p.eq_ignore_ascii_case(COMPUTER_PATH),
        None => false,
    }
}

pub fn display_path(path: &str) -> &str {
    if is_computer_path(Some(path)) {
        COMPUTER_NAME
    } else {
        path
    }
}

pub fn read_drives() -> Vec<DriveSnapshot> {
    let mut buf = vec![0u16; 512];
    let len = unsafe { GetLogicalDriveStringsW(Some(&mut buf)) } as usize;
    if len == 0 {
        return Vec::new();
    }
    let mut result = Vec::new();
    let mut start = 0usize;
    while start < len && buf[start] != 0 {
        let mut end = start;
        while end < len && buf[end] != 0 {
            end += 1;
        }
        let root = String::from_utf16_lossy(&buf[start..end]);
        let wroot = to_wide(&root);
        let dtype = unsafe { GetDriveTypeW(PCWSTR(wroot.as_ptr())) };
        let label = match dtype {
            DRIVE_FIXED => {
                let vol = volume_label(&wroot);
                if vol.is_empty() { "ローカル ディスク".to_string() } else { vol }
            }
            DRIVE_REMOTE => "ネットワーク ドライブ".to_string(),
            DRIVE_REMOVABLE => "リムーバブル ディスク".to_string(),
            DRIVE_CDROM => "DVD ドライブ".to_string(),
            _ => "ドライブ".to_string(),
        };
        let display = format!("{} ({})", label, root.trim_end_matches('\\'));
        result.push(DriveSnapshot {
            name: display,
            root,
            drive_type: dtype,
        });
        start = end + 1;
    }
    result
}

fn volume_label(wroot: &[u16]) -> String {
    let mut name_buf = [0u16; 261];
    let ok = unsafe {
        GetVolumeInformationW(
            PCWSTR(wroot.as_ptr()),
            Some(&mut name_buf),
            None,
            None,
            None,
            None,
        )
    };
    if ok.is_ok() {
        from_wide_slice(&name_buf)
    } else {
        String::new()
    }
}

struct PrefetchedDrives {
    stamp: u64,
    handle: Option<std::thread::JoinHandle<Vec<DriveSnapshot>>>,
    ready: Option<Vec<DriveSnapshot>>,
}

static PREFETCHED_DRIVES: OnceLock<Mutex<Option<PrefetchedDrives>>> = OnceLock::new();

pub fn prefetch_drives() {
    let m = PREFETCHED_DRIVES.get_or_init(|| Mutex::new(None));
    let handle = std::thread::spawn(read_drives);
    if let Ok(mut guard) = m.lock() {
        *guard = Some(PrefetchedDrives {
            stamp: tick_ms(),
            handle: Some(handle),
            ready: None,
        });
    }
}

/// 先読みが終わっていれば結果を取り出す。まだ読み込み中なら待たずに None を返し、先読みは残す
/// （スリープ中のディスクなどでボリューム情報の取得に数秒かかることがあるため、UI スレッドでは待たない）。
pub fn take_prefetched_drives_if_ready() -> Option<Vec<DriveSnapshot>> {
    let m = PREFETCHED_DRIVES.get_or_init(|| Mutex::new(None));
    let mut guard = m.lock().ok()?;
    let finished = match guard.as_ref() {
        Some(item) => item.ready.is_some() || item.handle.as_ref().map(|h| h.is_finished()).unwrap_or(false),
        None => false,
    };
    if !finished {
        return None;
    }
    let item = guard.take()?;
    drop(guard);
    if tick_ms().saturating_sub(item.stamp) > 5000 {
        return None;
    }
    if let Some(v) = item.ready {
        return Some(v);
    }
    item.handle.and_then(|h| h.join().ok())
}

pub fn take_prefetched_drives() -> Option<Vec<DriveSnapshot>> {
    let m = PREFETCHED_DRIVES.get_or_init(|| Mutex::new(None));
    let item = m.lock().ok()?.take()?;
    if tick_ms().saturating_sub(item.stamp) > 5000 {
        return None;
    }
    if let Some(v) = item.ready {
        return Some(v);
    }
    item.handle.and_then(|h| h.join().ok())
}
