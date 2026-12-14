//! フォルダー直下の変更をまとめる。UI は非ブロッキングで差分を受け取る。
use crate::winutil::{tick_ms, to_wide};
use std::collections::HashSet;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{Arc, Mutex, mpsc};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::*;
use windows::core::PCWSTR;

const LIMIT: usize = 64;

#[derive(Default)]
struct Pending {
    names: HashSet<String>,
    full: bool,
    failed: bool,
    retry: u64,
}

pub enum Changes {
    Full,
    Names(HashSet<String>),
}

pub struct DirectoryWatch {
    stop: Option<Arc<OwnedHandle>>,
    pending: Arc<Mutex<Pending>>,
    next: u64,
}

fn event() -> Option<OwnedHandle> {
    unsafe {
        let h = CreateEventW(None, true, false, None).ok()?;
        Some(OwnedHandle::from_raw_handle(h.0))
    }
}

impl DirectoryWatch {
    pub fn new(path: &str) -> Self {
        let pending = Arc::new(Mutex::new(Pending::default()));
        let stop = event().map(Arc::new);
        let mut watching = false;
        if let Some(stop) = stop.clone() {
            let (tx, rx) = mpsc::sync_channel(1);
            let shared = pending.clone();
            let path = path.to_owned();
            let worker = std::thread::Builder::new()
                .name("MyFiler watch".into())
                .spawn(move || {
                    if monitor(&path, &stop, &shared, tx).is_none() {
                        let mut state = shared.lock().unwrap();
                        state.failed = true;
                        state.retry = tick_ms() + 3000;
                    }
                });
            // 先読みも含めて、最初の監視要求を発行してから列挙する。
            watching = worker.is_ok()
                && rx
                    .recv_timeout(std::time::Duration::from_millis(500))
                    .is_ok();
        }
        if !watching {
            pending.lock().unwrap().failed = true;
        }
        Self {
            stop,
            pending,
            next: tick_ms() + if watching { 150 } else { 3000 },
        }
    }

    pub fn poll(&mut self, now: u64) -> Option<Changes> {
        if now < self.next {
            return None;
        }
        let mut p = self.pending.try_lock().ok()?;
        if p.failed && now < p.retry {
            return None;
        }
        if p.failed || p.full {
            self.next = now + 3000;
            return Some(Changes::Full);
        }
        if p.names.is_empty() {
            return None;
        }
        self.next = now + 150;
        Some(Changes::Names(std::mem::take(&mut p.names)))
    }

    pub fn rescan(&mut self) {
        self.pending.lock().unwrap().full = true;
    }
}

impl Drop for DirectoryWatch {
    fn drop(&mut self) {
        if let Some(stop) = &self.stop {
            unsafe {
                let _ = SetEvent(HANDLE(stop.as_raw_handle()));
            }
        }
    }
}

fn monitor(
    path: &str,
    stop: &OwnedHandle,
    pending: &Mutex<Pending>,
    ready: mpsc::SyncSender<()>,
) -> Option<()> {
    let dir = unsafe {
        let h = CreateFileW(
            PCWSTR(to_wide(path).as_ptr()),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
            None,
        )
        .ok()?;
        OwnedHandle::from_raw_handle(h.0)
    };
    let done = event()?;
    let h = HANDLE(dir.as_raw_handle());
    let events = [HANDLE(stop.as_raw_handle()), HANDLE(done.as_raw_handle())];
    let filter = FILE_NOTIFY_CHANGE_FILE_NAME
        | FILE_NOTIFY_CHANGE_DIR_NAME
        | FILE_NOTIFY_CHANGE_SIZE
        | FILE_NOTIFY_CHANGE_LAST_WRITE
        | FILE_NOTIFY_CHANGE_ATTRIBUTES
        | FILE_NOTIFY_CHANGE_CREATION;
    let mut buf = vec![0u32; 8192];
    let mut ready = Some(ready);
    loop {
        let mut io = OVERLAPPED {
            hEvent: events[1],
            ..Default::default()
        };
        let mut bytes = 0;
        // 完了またはキャンセル完了までバッファと OVERLAPPED を保持する。
        unsafe {
            ResetEvent(events[1]).ok()?;
            ReadDirectoryChangesW(
                h,
                buf.as_mut_ptr().cast(),
                (buf.len() * 4) as u32,
                false,
                filter,
                None,
                Some(&mut io),
                None,
            )
            .ok()?;
            if let Some(tx) = ready.take() {
                let _ = tx.send(());
            }
            let wait = WaitForMultipleObjects(&events, false, INFINITE);
            if wait.0 != WAIT_OBJECT_0.0 + 1 {
                let _ = CancelIoEx(h, Some(&io));
                let _ = GetOverlappedResult(h, &io, &mut bytes, true);
                return (wait == WAIT_OBJECT_0).then_some(());
            }
            GetOverlappedResult(h, &io, &mut bytes, true).ok()?;
        }
        let mut p = pending.lock().unwrap();
        if bytes == 0
            || !collect(
                &buf[..(bytes as usize).div_ceil(4)],
                bytes as usize,
                &mut p.names,
            )
        {
            p.full = true;
            return Some(());
        }
    }
}

// FILE_NOTIFY_INFORMATION の長さ・オフセットはバイト単位。
fn collect(mut words: &[u32], mut len: usize, names: &mut HashSet<String>) -> bool {
    loop {
        if len < 12 || len > words.len() * 4 {
            return false;
        }
        let next = words[0] as usize;
        let size = words[2] as usize;
        if size == 0 || size % 2 != 0 || size > len - 12 {
            return false;
        }
        let utf16 =
            unsafe { std::slice::from_raw_parts(words[3..].as_ptr().cast::<u16>(), size / 2) };
        let Ok(name) = String::from_utf16(utf16) else {
            return false;
        };
        if name == "." || name == ".." || name.contains(['/', '\\', ':', '*', '?', '\0']) {
            return false;
        }
        names.insert(name);
        if names.len() > LIMIT {
            return false;
        }
        if next == 0 {
            return true;
        }
        if next < 12 + size || next >= len || next % 4 != 0 {
            return false;
        }
        words = &words[next / 4..];
        len -= next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn notifications_are_bounded_and_deduplicated() {
        let mut names = HashSet::new();
        assert!(collect(&[16, 1, 2, 65, 0, 3, 2, 65], 30, &mut names));
        assert_eq!(names.len(), 1);
        assert!(!collect(&[0, 1, 80, 65], 16, &mut names));
        for c in 100..164 {
            collect(&[0, 1, 2, c], 16, &mut names);
        }
        assert!(!collect(&[0, 1, 2, 300], 16, &mut names));
    }
}
