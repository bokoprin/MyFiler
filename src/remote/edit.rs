//! SSH 接続先から開いたファイルを見張り、保存されたらサーバーへ送り返す。
use super::ops::{self, SendBack, Stamp};
use super::Progress;
use std::fs;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

const POLL: Duration = Duration::from_millis(500);

/// 画面への知らせ方。見張りのスレッドから呼ぶ。
pub struct Hooks {
    /// 送り返した（サーバー上のパス）
    pub sent: Box<dyn Fn(&str) + Send>,
    /// サーバー側も変わっていた（パス、日時。消えていれば 0）。上書きしてよければ true
    pub overwrite: Box<dyn Fn(&str, u64) -> bool + Send>,
    /// 送り返せなかった（パス、PC のファイル、理由）。もう一度試すなら true
    pub failed: Box<dyn Fn(&str, &str, &str) -> bool + Send>,
}

type Seen = (SystemTime, u64);

#[derive(Clone)]
struct Session {
    host: String,
    inner: String,
    local: String,
    base: Stamp,
    /// 送り返し済み、または送らないと決めた時点のファイル
    seen: Seen,
    /// 変わったことに気付いたが、まだ書き込みが続いているかもしれない状態
    pending: Option<Seen>,
}

fn sessions() -> &'static Mutex<Vec<Session>> {
    static S: OnceLock<Mutex<Vec<Session>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

fn lock() -> std::sync::MutexGuard<'static, Vec<Session>> {
    sessions().lock().unwrap_or_else(|e| e.into_inner())
}

fn look(local: &str) -> Option<Seen> {
    let m = fs::metadata(local).ok()?;
    Some((m.modified().ok()?, m.len()))
}

/// 見張りを始める。
pub fn watch(host: &str, inner: &str, local: &str, base: Stamp, hooks: impl FnOnce() -> Hooks) {
    let Some(seen) = look(local) else { return };
    lock().push(Session { host: host.into(), inner: inner.into(), local: local.into(), base, seen, pending: None });
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let hooks = hooks();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(POLL);
                poll(&hooks);
            }
        });
    });
}

/// 見張っているファイルのうち、編集しそうなもののサーバー上のパス。
pub fn open_files() -> Vec<String> {
    const VIEW_ONLY: [&str; 16] = [
        ".png", ".jpg", ".jpeg", ".gif", ".bmp", ".webp", ".ico", ".pdf", ".mp4", ".mp3", ".wav", ".mov", ".zip", ".gz", ".7z", ".rar",
    ];
    lock()
        .iter()
        .filter(|s| {
            let ext = crate::winutil::extension(&s.local).to_ascii_lowercase();
            !VIEW_ONLY.contains(&ext.as_str()) || look(&s.local).is_some_and(|n| n != s.seen)
        })
        .map(|s| s.inner.clone())
        .collect()
}

/// まだ送り返していない変更があるか。
pub fn has_unsent() -> bool {
    lock().iter().any(|s| look(&s.local).is_some_and(|now| now != s.seen))
}

fn poll(hooks: &Hooks) {
    let list = lock().clone();
    for s in list {
        // 保存の途中で一時的に消えるエディターもあるので、無ければ次の機会に見る
        let Some(now) = look(&s.local) else { continue };
        if now == s.seen {
            continue;
        }
        // 2 回続けて同じで、開ける状態になってから送る
        let ready = s.pending == Some(now) && fs::File::open(&s.local).is_ok();
        if !ready {
            update(&s.local, |s| s.pending = Some(now));
            continue;
        }
        let mut force = false;
        let base = loop {
            match ops::send_back(&s.host, &s.inner, &s.local, s.base, force, &Arc::new(Progress::default())) {
                Ok(SendBack::Done(stamp)) => {
                    (hooks.sent)(&s.inner);
                    break Some(stamp);
                }
                Ok(SendBack::Changed(at)) => {
                    if !(hooks.overwrite)(&s.inner, at) {
                        break None;
                    }
                    force = true;
                }
                Err(e) => {
                    if !(hooks.failed)(&s.inner, &s.local, &e) {
                        break None;
                    }
                }
            }
        };
        // 送っている間に保存されていれば、次の見回りで気付く
        update(&s.local, |s| {
            s.seen = now;
            s.pending = None;
            if let Some(b) = base {
                s.base = b;
            }
        });
    }
}

fn update(local: &str, f: impl FnOnce(&mut Session)) {
    if let Some(s) = lock().iter_mut().find(|s| s.local == local) {
        f(s);
    }
}
