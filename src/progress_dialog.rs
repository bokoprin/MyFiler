//! 時間のかかる処理の進み具合と「キャンセル」を、Windows 標準の進行状況ダイアログで表示する。
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::{GUID, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::IProgressDialog;
use crate::format::format_size;
use crate::remote::Progress;
use crate::winutil::to_wide;

const CLSID_PROGRESS_DIALOG: GUID = GUID::from_u128(0xf8383852_fcd3_11d1_a6b9_006097df5bd4);
/// すぐ終わる処理ではダイアログを出さない。
const DELAY: Duration = Duration::from_millis(700);
const AUTO_TIME: u32 = 0x02;
const NO_MINIMIZE: u32 = 0x08;
const MARQUEE: u32 = 0x20;

pub struct Running {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// 表示を始める。戻り値を捨てると閉じる。
pub fn start(owner: isize, title: &str, progress: &Arc<Progress>) -> Running {
    let stop = Arc::new(AtomicBool::new(false));
    let (stop2, progress, title) = (Arc::clone(&stop), Arc::clone(progress), title.to_string());
    let thread = std::thread::spawn(move || unsafe {
        let begun = Instant::now();
        while begun.elapsed() < DELAY || progress.asking.load(Ordering::Relaxed) {
            if stop2.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
            return;
        }
        show(owner, &title, &progress, &stop2);
        CoUninitialize();
    });
    Running { stop, thread: Some(thread) }
}

unsafe fn show(owner: isize, title: &str, progress: &Progress, stop: &AtomicBool) {
    unsafe {
        let Ok(dlg) = CoCreateInstance::<_, IProgressDialog>(&CLSID_PROGRESS_DIALOG, None, CLSCTX_INPROC_SERVER) else { return };
        let total = progress.total.load(Ordering::Relaxed);
        let flags = NO_MINIMIZE | if total > 0 { AUTO_TIME } else { MARQUEE };
        let w = to_wide(title);
        let _ = dlg.SetTitle(PCWSTR(w.as_ptr()));
        let w = to_wide("中止しています...");
        let _ = dlg.SetCancelMsg(PCWSTR(w.as_ptr()), None);
        if dlg.StartProgressDialog(HWND(owner as *mut _), None, flags, None).is_err() {
            return;
        }
        while !stop.load(Ordering::Relaxed) {
            let done = progress.done.load(Ordering::Relaxed);
            let item = progress.item.lock().map(|s| s.clone()).unwrap_or_default();
            let size = match (total, done) {
                (0, 0) => String::new(),
                (0, d) => format_size(d),
                (t, d) => format!("{} / {}", format_size(d.min(t)), format_size(t)),
            };
            let (w1, w2) = (to_wide(&item), to_wide(&size));
            let _ = dlg.SetLine(1, PCWSTR(w1.as_ptr()), true, None);
            let _ = dlg.SetLine(2, PCWSTR(w2.as_ptr()), false, None);
            if total > 0 {
                let _ = dlg.SetProgress64(done.min(total), total);
            }
            if dlg.HasUserCancelled().as_bool() {
                progress.cancel.store(true, Ordering::Relaxed);
            }
            std::thread::sleep(Duration::from_millis(80));
        }
        let _ = dlg.StopProgressDialog();
    }
}
