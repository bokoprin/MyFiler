use std::sync::mpsc::{self, SyncSender};
use std::sync::OnceLock;
use windows::Win32::System::Ole::OleInitialize;

type Job = Box<dyn FnOnce() + Send + 'static>;

static SENDER: OnceLock<SyncSender<Job>> = OnceLock::new();

fn sender() -> &'static SyncSender<Job> {
    SENDER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Job>(512);
        std::thread::Builder::new()
            .name("MyFiler shell metadata".into())
            .spawn(move || {
                unsafe { let _ = OleInitialize(None); }
                while let Ok(job) = rx.recv() {
                    job();
                }
            })
            .expect("failed to spawn shell worker");
        tx
    })
}

/// 専用 STA COM スレッドで処理を直列実行する（キュー満杯時は false）。
pub fn post<F: FnOnce() + Send + 'static>(job: F) -> bool {
    sender().try_send(Box::new(job)).is_ok()
}
