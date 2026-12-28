//! SSH 接続先から開いたファイルを見張り、保存されたらサーバーへ送り返す。
use super::ops::{self, SendBack, Stamp};
use super::Progress;
use std::fs;
use std::sync::{Arc, Mutex, OnceLock};
use std::os::windows::fs::OpenOptionsExt;
use std::time::{Duration, Instant, SystemTime};

const POLL: Duration = Duration::from_millis(500);
/// まだ書いている途中かもしれないときに、変化がなくなってから待つ時間。
const SETTLE: Duration = Duration::from_secs(3);

/// 画面への知らせ方。見張りのスレッドから呼ぶ。
pub struct Hooks {
    /// 送り返した（サーバー上のパス）
    pub sent: Box<dyn Fn(&str) + Send>,
    /// サーバー側も変わっていた（パス、日時。消えていれば 0）。3 つ目は、前回の送信が途中で失敗していれば true。
    /// 上書きしてよければ true を返す
    pub overwrite: Box<dyn Fn(&str, u64, bool) -> bool + Send>,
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
    pending: Option<(Seen, Instant)>,
    /// 送らないと決めた、または送れなかった変更が残っている
    unsent: bool,
    /// 送信が途中で失敗し、サーバー上のファイルが不完全になっている
    broken: bool,
}

/// サーバーに送っていない変更。
pub struct Unsent {
    pub inner: String,
    pub local: String,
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
    lock().push(Session { host: host.into(), inner: inner.into(), local: local.into(), base, seen, pending: None, unsent: false, broken: false });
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
            s.unsent || !VIEW_ONLY.contains(&ext.as_str()) || look(&s.local).is_some_and(|n| n != s.seen)
        })
        .map(|s| s.inner.clone())
        .collect()
}

/// これから送り返す変更があるか。
pub fn is_sending() -> bool {
    lock().iter().any(|s| look(&s.local).is_some_and(|now| now != s.seen))
}

/// サーバーに届いていない変更。送らないと決めたものも含む。
pub fn unsent() -> Vec<Unsent> {
    lock()
        .iter()
        .filter(|s| s.unsent || look(&s.local).is_some_and(|now| now != s.seen))
        .map(|s| Unsent { inner: s.inner.clone(), local: s.local.clone() })
        .collect()
}

/// 保存し終えたとみなせるか。空や急に小さくなったとき、ほかのアプリが書き込み用に開いているときは長めに待つ。
fn settled(s: &Session, now: Seen) -> bool {
    const SHARE_READ_DELETE: u32 = 1 | 4;
    let Some((_, since)) = s.pending.filter(|(seen, _)| *seen == now) else { return false };
    if fs::File::open(&s.local).is_err() {
        return false;
    }
    let writing = fs::OpenOptions::new().read(true).share_mode(SHARE_READ_DELETE).open(&s.local).is_err();
    let suspicious = writing || now.1 == 0 || now.1 < s.seen.1 / 2;
    since.elapsed() >= if suspicious { SETTLE } else { Duration::ZERO }
}

fn poll(hooks: &Hooks) {
    let list = lock().clone();
    for s in list {
        // 保存の途中で一時的に消えるエディターもあるので、無ければ次の機会に見る
        let Some(now) = look(&s.local) else { continue };
        if now == s.seen {
            continue;
        }
        // 2 回続けて同じで、書き終わったとみなせてから送る
        if !settled(&s, now) {
            update(&s.local, |s| {
                if s.pending.is_none_or(|(seen, _)| seen != now) {
                    s.pending = Some((now, Instant::now()));
                }
            });
            continue;
        }
        let mut base = Some(s.base);
        let mut broken = s.broken;
        let sent = loop {
            match ops::send_back(&s.host, &s.inner, &s.local, base, &Arc::new(Progress::default())) {
                Ok(SendBack::Done(stamp)) => {
                    (hooks.sent)(&s.inner);
                    break Some(Some(stamp));
                }
                Ok(SendBack::Editing) => break None,
                Ok(SendBack::Changed(stamp, at)) => {
                    if !(hooks.overwrite)(&s.inner, at, broken) {
                        break Some(None);
                    }
                    // 見せた状態への上書きだけを認める。その後にまた変わっていれば、もう一度確認する
                    base = stamp;
                }
                Err(e) => {
                    broken |= e.contains(ops::INCOMPLETE);
                    if !(hooks.failed)(&s.inner, &s.local, &e) {
                        break Some(None);
                    }
                }
            }
        };
        update(&s.local, |s| {
            s.pending = None;
            // 送っている間に保存されていれば、次の見回りで送る
            let Some(done) = sent else { return };
            s.seen = now;
            s.unsent = done.is_none();
            s.broken = broken && done.is_none();
            if let Some(b) = done {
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
