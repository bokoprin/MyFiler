//! SSH 接続先のフォルダーの閲覧とコピー（書き込みは ops、開いたファイルの送り返しは edit）。パスは `ssh://接続先/絶対パス` で表す。
//! Windows 標準の ssh.exe の標準入出力で SFTP（バージョン 3）をやり取りするので、
//! ~/.ssh/config の接続先名と鍵がそのまま使え、MyFiler は認証情報を持たない。
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::os::windows::fs::FileExt;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};
use crate::entry::{FileEntry, NO_FOLDER_SIZE};
use crate::winutil::combine_path;

pub mod edit;
pub mod ops;

pub const SCHEME: &str = "ssh://";
/// ユーザーが中止したときのエラー文。表示する必要はない。
pub const CANCELLED: &str = "中止しました";

/// 別スレッドで進む処理の進み具合と、中止の指示。
#[derive(Default)]
pub struct Progress {
    pub cancel: AtomicBool,
    pub done: AtomicU64,
    /// 分からなければ 0
    pub total: AtomicU64,
    pub item: Mutex<String>,
    /// 確認画面を出している間は true
    pub asking: AtomicBool,
}

impl Progress {
    fn set_item(&self, name: &str) {
        if let Ok(mut s) = self.item.lock() {
            s.clear();
            s.push_str(name);
        }
    }
}

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// 使い終わった接続を再利用のために残す数と時間。
const MAX_IDLE: usize = 2;
const IDLE_LIMIT: Duration = Duration::from_secs(300);
/// 返事を待たずに続けて送る要求の数と、1 回に読む大きさ。
const WINDOW: usize = 64;
const CHUNK: u32 = 32 * 1024;
/// Linux で使えるパスの長さの上限。
const MAX_PATH_LEN: usize = 4096;
const MAX_PACKET: usize = 16 * 1024 * 1024;
/// 合計が上限を超えたときのエラー文。
pub const TOO_LARGE: &str = "コピーする合計サイズが大きすぎます";
/// 1 回のコピーで取得する合計の上限。
pub const DOWNLOAD_MAX_BYTES: u64 = 4 * 1024 * 1024 * 1024;

const S_IFMT: u32 = 0o170000;
const S_IFDIR: u32 = 0o040000;
const S_IFREG: u32 = 0o100000;
const S_IFLNK: u32 = 0o120000;

#[inline]
pub fn is_remote(path: &str) -> bool {
    path.starts_with(SCHEME)
}

/// (`ssh://接続先`, サーバー上のパス) に分ける。パスの指定がなければ空文字。
pub fn split(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix(SCHEME)?;
    let end = SCHEME.len() + rest.find('/').unwrap_or(rest.len());
    Some((&path[..end], &path[end..]))
}

/// 1 つ上のフォルダー。サーバーの最上位（`ssh://接続先/`）なら None。
pub fn parent(path: &str) -> Option<String> {
    let (host, inner) = split(path)?;
    let inner = inner.trim_end_matches('/');
    let cut = inner.rfind('/')?;
    Some(format!("{}{}", host, if cut == 0 { "/" } else { &inner[..cut] }))
}

// ---------- SFTP ----------

#[derive(Debug)]
enum Error {
    /// サーバーが断った（接続はそのまま使える）
    Server(u32, String),
    /// PC 側の都合で中止した（接続はそのまま使える）
    Local(String),
    /// 接続できない・切れた・応答がおかしい
    Lost(String),
}

const FX_EOF: u32 = 1;

impl Error {
    fn message(self) -> String {
        match self {
            Error::Server(2, _) => "ファイルまたはフォルダーが見つかりません".into(),
            Error::Server(3, _) => "アクセスする権限がありません".into(),
            Error::Server(_, m) => format!("サーバーのエラー: {}", m),
            Error::Local(m) | Error::Lost(m) => m,
        }
    }
}

type Res<T> = Result<T, Error>;

#[derive(Clone, Copy, Default, Debug)]
struct Attrs {
    size: u64,
    uid: u32,
    gid: u32,
    mode: u32,
    mtime: u32,
}

impl Attrs {
    fn is(&self, kind: u32) -> bool {
        self.mode & S_IFMT == kind
    }

    fn modified_ft(&self) -> u64 {
        if self.mtime == 0 { 0 } else { (self.mtime as u64 + 11_644_473_600) * 10_000_000 }
    }
}

/// 応答の中身を先頭から読む。足りなければエラーにする。
struct Body<'a>(&'a [u8]);

impl<'a> Body<'a> {
    fn take(&mut self, n: usize) -> Res<&'a [u8]> {
        if n > self.0.len() {
            return Err(Error::Lost("サーバーの応答が不正です".into()));
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }

    fn u32(&mut self) -> Res<u32> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Res<u64> {
        Ok(((self.u32()? as u64) << 32) | self.u32()? as u64)
    }

    fn bytes(&mut self) -> Res<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }

    fn text(&mut self) -> Res<String> {
        Ok(String::from_utf8_lossy(self.bytes()?).into_owned())
    }

    fn attrs(&mut self) -> Res<Attrs> {
        let flags = self.u32()?;
        let mut a = Attrs::default();
        if flags & 1 != 0 {
            a.size = self.u64()?;
        }
        if flags & 2 != 0 {
            a.uid = self.u32()?;
            a.gid = self.u32()?;
        }
        if flags & 4 != 0 {
            a.mode = self.u32()?;
        }
        if flags & 8 != 0 {
            self.u32()?;
            a.mtime = self.u32()?;
        }
        if flags & 0x8000_0000 != 0 {
            for _ in 0..self.u32()? {
                self.bytes()?;
                self.bytes()?;
            }
        }
        Ok(a)
    }
}

const INIT: u8 = 1;
const VERSION: u8 = 2;
const OPEN: u8 = 3;
const CLOSE: u8 = 4;
const READ: u8 = 5;
const WRITE: u8 = 6;
const LSTAT: u8 = 7;
const SETSTAT: u8 = 9;
const FSETSTAT: u8 = 10;
const OPENDIR: u8 = 11;
const READDIR: u8 = 12;
const REMOVE: u8 = 13;
const MKDIR: u8 = 14;
const RMDIR: u8 = 15;
const REALPATH: u8 = 16;
const STAT: u8 = 17;
const RENAME: u8 = 18;
const READLINK: u8 = 19;
const SYMLINK: u8 = 20;
const EXTENDED: u8 = 200;
const STATUS: u8 = 101;
const HANDLE: u8 = 102;
const DATA: u8 = 103;
const NAME: u8 = 104;
const ATTRS: u8 = 105;

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(&(b.len() as u32).to_be_bytes());
    out.extend_from_slice(b);
}

struct Conn {
    /// テスト用のサーバーなら None
    child: Option<Child>,
    tx: Option<Box<dyn Write + Send>>,
    rx: BufReader<Box<dyn Read + Send>>,
    stderr: Arc<Mutex<String>>,
    next_id: u32,
    /// サーバーが対応している拡張機能
    posix_rename: bool,
    copy_data: bool,
    progress: Option<Arc<Progress>>,
    /// 既にあるファイルへ直接書いている間は、途中でやめると壊れるので中止を受け付けない
    no_cancel: bool,
    /// 最後に調べたフォルダーの中の、ハードリンクの数が 2 以上のファイル
    links: Option<(String, HashSet<String>)>,
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn ssh_exe() -> String {
    let sys = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let exe = combine_path(&sys, r"System32\OpenSSH\ssh.exe");
    if Path::new(&exe).is_file() { exe } else { "ssh.exe".into() }
}

/// `ssh://[ユーザー@]接続先[:ポート]` を ssh.exe の引数にする。オプションと解釈される名前は断る。
fn destination(host: &str) -> Res<(String, Option<String>)> {
    let name = host.strip_prefix(SCHEME).unwrap_or(host);
    let (dest, port) = match name.rsplit_once(':') {
        Some((d, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => (d, Some(p.to_string())),
        _ => (name, None),
    };
    let valid = !dest.is_empty()
        && !dest.starts_with('-')
        && dest.chars().all(|c| c.is_alphanumeric() || "._-@".contains(c));
    if valid {
        Ok((dest.to_string(), port))
    } else {
        Err(Error::Local("接続先の書き方が正しくありません（例: ssh://接続先/home/ubuntu）".into()))
    }
}

/// サーバーで cmd を実行する対話用の ssh の呼び出し方。
pub fn terminal_command(host: &str, cmd: &str) -> Result<(String, Vec<String>), String> {
    let (dest, port) = destination(host).map_err(Error::message)?;
    let mut args = vec!["-t".to_string()];
    if let Some(p) = port {
        args.extend(["-p".to_string(), p]);
    }
    args.extend(["--".to_string(), dest, cmd.to_string()]);
    Ok((ssh_exe(), args))
}

impl Conn {
    fn open(host: &str) -> Res<Self> {
        let (dest, port) = destination(host)?;
        #[cfg(test)]
        if dest.starts_with(ops::fake_server::HOST) {
            let (tx, rx) = ops::fake_server::connect(&dest);
            return Self::start(None, tx, rx, Default::default(), &dest);
        }
        let mut cmd = Command::new(ssh_exe());
        // 入力待ちで止まらないよう、パスワードや確認の問い合わせはさせない
        for o in ["BatchMode=yes", "ConnectTimeout=10", "ServerAliveInterval=5", "ServerAliveCountMax=3"] {
            cmd.args(["-o", o]);
        }
        if let Some(p) = port {
            cmd.args(["-p", &p]);
        }
        let mut child = cmd
            .args(["-s", "--", &dest, "sftp"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| Error::Lost(format!("ssh.exe を起動できません: {}", e)))?;
        let (Some(tx), Some(rx), Some(mut err)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else {
            return Err(Error::Lost("ssh.exe と通信できません".into()));
        };
        let stderr = Arc::new(Mutex::new(String::new()));
        let sink = Arc::clone(&stderr);
        std::thread::spawn(move || {
            let mut buf = [0u8; 1024];
            while let Ok(n) = err.read(&mut buf) {
                if n == 0 { break; }
                if let Ok(mut s) = sink.lock()
                    && s.len() < 4096
                {
                    s.push_str(&String::from_utf8_lossy(&buf[..n]));
                }
            }
        });
        Self::start(Some(child), Box::new(tx), Box::new(rx), stderr, &dest)
    }

    /// SFTP のあいさつを交わす。
    fn start(child: Option<Child>, tx: Box<dyn Write + Send>, rx: Box<dyn Read + Send>, stderr: Arc<Mutex<String>>, dest: &str) -> Res<Self> {
        let mut conn = Conn { child, tx: Some(tx), rx: BufReader::with_capacity(64 * 1024, rx), stderr, next_id: 0, posix_rename: false, copy_data: false, progress: None, no_cancel: false, links: None };
        let hello = conn.send_raw(&[0, 0, 0, 5, INIT, 0, 0, 0, 3]).and_then(|_| conn.recv_raw());
        match hello {
            Ok(p) if p.first() == Some(&VERSION) => {
                let mut body = Body(p.get(5..).unwrap_or_default());
                while let (Ok(name), Ok(_)) = (body.text(), body.text()) {
                    match name.as_str() {
                        "posix-rename@openssh.com" => conn.posix_rename = true,
                        "copy-data" => conn.copy_data = true,
                        _ => {}
                    }
                }
                Ok(conn)
            }
            Ok(_) => Err(Error::Lost("サーバーが SFTP に対応していません".into())),
            Err(_) => Err(Error::Lost(conn.connect_error(dest))),
        }
    }

    /// つながらなかった理由（ssh.exe が出した文章）。
    fn connect_error(&mut self, dest: &str) -> String {
        for _ in 0..20 {
            if self.child.as_mut().is_none_or(|c| matches!(c.try_wait(), Ok(Some(_)))) { break; }
            std::thread::sleep(Duration::from_millis(25));
        }
        std::thread::sleep(Duration::from_millis(50));
        let detail = self.stderr.lock().map(|s| unescape(s.trim())).unwrap_or_default();
        format!("サーバーに接続できません。ターミナルで「ssh {}」を実行し、つながるか確認してください。\n\n{}", dest, detail)
    }

    fn send_raw(&mut self, data: &[u8]) -> Res<()> {
        let tx = self.tx.as_mut().ok_or_else(|| Error::Lost("サーバーとの接続が切れました".into()))?;
        tx.write_all(data).map_err(lost)
    }

    fn recv_raw(&mut self) -> Res<Vec<u8>> {
        let mut len = [0u8; 4];
        self.rx.read_exact(&mut len).map_err(lost)?;
        let len = u32::from_be_bytes(len) as usize;
        if len == 0 || len > MAX_PACKET {
            return Err(Error::Lost("サーバーの応答が不正です".into()));
        }
        let mut buf = vec![0u8; len];
        self.rx.read_exact(&mut buf).map_err(lost)?;
        Ok(buf)
    }

    fn check_cancel(&self) -> Res<()> {
        match &self.progress {
            Some(p) if !self.no_cancel && p.cancel.load(Ordering::Relaxed) => Err(Error::Local(CANCELLED.into())),
            _ => Ok(()),
        }
    }

    fn advance(&self, bytes: u64) {
        if let Some(p) = &self.progress
            && !self.no_cancel
        {
            p.done.fetch_add(bytes, Ordering::Relaxed);
        }
    }

    fn show_item(&self, path: &str) {
        if let Some(p) = &self.progress {
            p.set_item(base_name(path));
        }
    }

    /// 要求を送り、その番号を返す。
    fn send(&mut self, kind: u8, fill: impl FnOnce(&mut Vec<u8>)) -> Res<u32> {
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        let mut p = vec![0, 0, 0, 0, kind];
        p.extend_from_slice(&id.to_be_bytes());
        fill(&mut p);
        let len = (p.len() - 4) as u32;
        p[..4].copy_from_slice(&len.to_be_bytes());
        self.send_raw(&p)?;
        Ok(id)
    }

    /// 応答を 1 つ受け取る（種類, 番号, 中身）。中身は返したバッファーの 5 バイト目から。
    fn recv(&mut self) -> Res<(u8, u32, Vec<u8>)> {
        let p = self.recv_raw()?;
        let id = Body(p.get(1..).unwrap_or_default()).u32()?;
        Ok((p[0], id, p))
    }

    /// 要求を 1 つ送って応答を待つ。期待した種類でなければエラーにする。
    fn call(&mut self, kind: u8, want: u8, fill: impl FnOnce(&mut Vec<u8>)) -> Res<Vec<u8>> {
        let id = self.send(kind, fill)?;
        let (got, rid, p) = self.recv()?;
        if rid != id {
            return Err(Error::Lost("サーバーの応答が不正です".into()));
        }
        if got == want {
            return Ok(p);
        }
        Err(status_error(got, &p))
    }

    fn open_handle(&mut self, kind: u8, path: &str) -> Res<Vec<u8>> {
        let p = self.call(kind, HANDLE, |b| {
            put_bytes(b, path.as_bytes());
            if kind == OPEN {
                b.extend_from_slice(&1u32.to_be_bytes()); // 読み取り
                b.extend_from_slice(&0u32.to_be_bytes()); // 属性なし
            }
        })?;
        Ok(Body(&p[5..]).bytes()?.to_vec())
    }

    fn close_handle(&mut self, handle: &[u8]) -> Res<()> {
        match self.call(CLOSE, STATUS, |b| put_bytes(b, handle)) {
            Err(e @ Error::Lost(_)) => Err(e),
            _ => Ok(()),
        }
    }

    fn realpath(&mut self, path: &str) -> Res<String> {
        let p = self.call(REALPATH, NAME, |b| put_bytes(b, path.as_bytes()))?;
        let mut body = Body(&p[5..]);
        body.u32()?;
        body.text()
    }

    /// まとめて調べる（STAT ならリンクをたどった先、LSTAT ならリンク自体）。見つからない・読めないものは None。
    fn stat_many(&mut self, kind: u8, paths: &[String]) -> Res<Vec<Option<Attrs>>> {
        let mut out = vec![None; paths.len()];
        for (n, group) in paths.chunks(WINDOW).enumerate() {
            let mut ids = HashMap::new();
            for (i, path) in group.iter().enumerate() {
                ids.insert(self.send(kind, |b| put_bytes(b, path.as_bytes()))?, n * WINDOW + i);
            }
            for _ in group {
                let (got, id, p) = self.recv()?;
                if got == ATTRS
                    && let Some(&i) = ids.get(&id)
                {
                    out[i] = Some(Body(&p[5..]).attrs()?);
                }
            }
        }
        Ok(out)
    }

    fn stat(&mut self, path: &str) -> Res<Attrs> {
        let p = self.call(STAT, ATTRS, |b| put_bytes(b, path.as_bytes()))?;
        Body(&p[5..]).attrs()
    }

    /// フォルダー直下の項目。リンクはたどった先の情報に直し、第 3 要素を true にする。
    fn list(&mut self, dir: &str, cancel: &AtomicBool) -> Res<Vec<(String, Attrs, bool)>> {
        let mut out = self.list_raw(dir, cancel)?;
        let links: Vec<usize> = (0..out.len()).filter(|&i| out[i].2).collect();
        let paths: Vec<String> = links.iter().map(|&i| join(dir, &out[i].0)).collect();
        for (i, a) in links.into_iter().zip(self.stat_many(STAT, &paths)?) {
            if let Some(a) = a {
                out[i].1 = a;
            }
        }
        Ok(out)
    }

    /// フォルダー直下の項目。リンクはリンク自体の情報のまま返す。
    fn list_raw(&mut self, dir: &str, cancel: &AtomicBool) -> Res<Vec<(String, Attrs, bool)>> {
        let mut out = Vec::new();
        self.read_dir(dir, cancel, &mut |name, _, attrs| out.push((name, attrs, attrs.is(S_IFLNK))))?;
        Ok(out)
    }

    /// フォルダー直下の項目ごとに、名前・`ls -l` 形式の説明・情報を渡す。
    fn read_dir(&mut self, dir: &str, cancel: &AtomicBool, each: &mut dyn FnMut(String, &[u8], Attrs)) -> Res<()> {
        if dir.len() > MAX_PATH_LEN {
            // 際限なく深いフォルダーを返すサーバーで、処理が終わらなくなるのを防ぐ
            return Err(Error::Local("フォルダーが深すぎます".into()));
        }
        let handle = self.open_handle(OPENDIR, dir)?;
        let read = loop {
            if cancel.load(Ordering::Relaxed) {
                break Err(Error::Local("cancelled".into()));
            }
            let p = match self.call(READDIR, NAME, |b| put_bytes(b, &handle)) {
                Ok(p) => p,
                Err(Error::Server(FX_EOF, _)) => break Ok(()),
                Err(e) => break Err(e),
            };
            let mut body = Body(&p[5..]);
            for _ in 0..body.u32()? {
                let name = body.text()?;
                let long = body.bytes()?;
                let attrs = body.attrs()?;
                if name != "." && name != ".." && !name.contains('/') {
                    each(name, long, attrs);
                }
            }
        };
        if !matches!(read, Err(Error::Lost(_))) {
            self.close_handle(&handle)?;
        }
        read
    }

    /// ファイルを target へ書く。途中で失敗しても、送った要求の応答は受け取り切る。
    fn read_file(&mut self, path: &str, target: &File, left: &mut u64) -> Res<()> {
        let handle = self.open_handle(OPEN, path)?;
        let mut pending: HashMap<u32, (u64, u32)> = HashMap::new();
        let mut again: VecDeque<(u64, u32)> = VecDeque::new();
        let mut next = 0u64;
        let mut done = false;
        let mut failed: Option<Error> = None;
        loop {
            // 少しずつ増やし、小さなファイルで無駄な要求を送らない
            let limit = WINDOW.min(4 + (next / (CHUNK as u64)) as usize);
            while failed.is_none() && pending.len() < limit {
                let (at, len) = match again.pop_front() {
                    Some(r) => r,
                    None if done => break,
                    None => {
                        next += CHUNK as u64;
                        (next - CHUNK as u64, CHUNK)
                    }
                };
                let id = self.send(READ, |b| {
                    put_bytes(b, &handle);
                    b.extend_from_slice(&at.to_be_bytes());
                    b.extend_from_slice(&len.to_be_bytes());
                })?;
                pending.insert(id, (at, len));
            }
            if pending.is_empty() {
                break;
            }
            let (kind, id, p) = self.recv()?;
            let Some((at, len)) = pending.remove(&id) else {
                return Err(Error::Lost("サーバーの応答が不正です".into()));
            };
            if kind != DATA {
                match status_error(kind, &p) {
                    Error::Server(FX_EOF, _) => done = true,
                    e => { failed.get_or_insert(e); }
                }
                continue;
            }
            let data = Body(&p[5..]).bytes()?;
            let over = data.len() as u64 > *left;
            *left = left.saturating_sub(data.len() as u64);
            self.advance(data.len() as u64);
            if failed.is_none()
                && let Err(e) = self.check_cancel()
            {
                failed = Some(e);
            }
            if over {
                failed.get_or_insert(Error::Local(TOO_LARGE.into()));
            } else if failed.is_none()
                && let Err(e) = write_at(target, data, at)
            {
                failed = Some(Error::Local(format!("PC に書き込めません: {}", e)));
            }
            let got = data.len() as u32;
            if got == 0 {
                done = true;
            } else if got < len {
                again.push_back((at + got as u64, len - got));
            }
        }
        self.close_handle(&handle)?;
        failed.map_or(Ok(()), Err)
    }
}

/// ssh.exe は Windows の日本語メッセージ（Shift_JIS）を `\202\273` のような 8 進数で出すので、元に戻す。
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if let [b'\\', x @ b'0'..=b'3', y @ b'0'..=b'7', z @ b'0'..=b'7', ..] = &b[i..] {
            out.push((x - b'0') * 64 + (y - b'0') * 8 + (z - b'0'));
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|e| encoding_rs::SHIFT_JIS.decode(e.as_bytes()).0.into_owned())
}

fn lost(e: io::Error) -> Error {
    Error::Lost(format!("サーバーとの接続が切れました: {}", e))
}

fn status_error(kind: u8, p: &[u8]) -> Error {
    if kind != STATUS {
        return Error::Lost("サーバーの応答が不正です".into());
    }
    let mut body = Body(&p[5..]);
    match body.u32() {
        Ok(code) => Error::Server(code, body.text().unwrap_or_default()),
        Err(e) => e,
    }
}

fn write_at(f: &File, mut data: &[u8], mut at: u64) -> io::Result<()> {
    while !data.is_empty() {
        let n = f.seek_write(data, at)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        data = &data[n..];
        at += n as u64;
    }
    Ok(())
}

/// サーバー上のパスの最後の名前。`\` は名前の一部として扱う。
pub fn base_name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or_default()
}

fn join(dir: &str, name: &str) -> String {
    if dir.ends_with('/') { format!("{}{}", dir, name) } else { format!("{}/{}", dir, name) }
}

// ---------- 接続の再利用 ----------

type Idle = Mutex<HashMap<String, Vec<(Conn, Instant)>>>;

fn idle() -> &'static Idle {
    static IDLE: OnceLock<Idle> = OnceLock::new();
    IDLE.get_or_init(Default::default)
}

/// 空いている接続（なければ新しい接続）で f を実行する。
/// 残しておいた接続が切れていたときだけ、つなぎ直してもう一度実行する。
fn with_conn<T>(host: &str, mut f: impl FnMut(&mut Conn) -> Res<T>) -> Res<T> {
    let reused = {
        let mut map = idle().lock().unwrap_or_else(|e| e.into_inner());
        let list = map.entry(host.to_string()).or_default();
        let old: Vec<_> = list.extract_if(.., |(_, t)| t.elapsed() > IDLE_LIMIT).collect();
        let conn = list.pop();
        drop(map);
        drop(old);
        conn
    };
    if let Some((mut conn, _)) = reused {
        match f(&mut conn) {
            Err(Error::Lost(_)) => {
                let stale = idle().lock().unwrap_or_else(|e| e.into_inner()).remove(host);
                drop(stale);
            }
            res => {
                keep(host, conn);
                return res;
            }
        }
    }
    let mut conn = Conn::open(host)?;
    let res = f(&mut conn);
    if !matches!(res, Err(Error::Lost(_))) {
        keep(host, conn);
    }
    res
}

/// 書き込み用。途中で切れても二重に実行しないよう、f は 1 度だけ実行する。
/// 残しておいた接続は、使う前に生きているか確かめる。
fn with_conn_once<T>(host: &str, progress: &Arc<Progress>, f: impl FnOnce(&mut Conn) -> Res<T>) -> Res<T> {
    // 確認は何度実行しても害がないので、つなぎ直しは with_conn に任せる
    with_conn(host, |c| c.realpath(".").map(|_| ()))?;
    let reused = idle().lock().unwrap_or_else(|e| e.into_inner()).get_mut(host).and_then(Vec::pop);
    let mut conn = match reused {
        Some((c, _)) => c,
        None => Conn::open(host)?,
    };
    conn.progress = Some(Arc::clone(progress));
    let res = f(&mut conn);
    if !matches!(res, Err(Error::Lost(_))) {
        keep(host, conn);
    }
    res
}

fn keep(host: &str, mut conn: Conn) {
    conn.progress = None;
    conn.no_cancel = false;
    conn.links = None;
    let mut map = idle().lock().unwrap_or_else(|e| e.into_inner());
    let list = map.entry(host.to_string()).or_default();
    if list.len() < MAX_IDLE {
        list.push((conn, Instant::now()));
    }
}

// ---------- 一覧 ----------

pub enum Opened {
    /// フォルダーの正式なパスと中身
    Folder(String, Vec<FileEntry>),
    /// ファイルだったので、親フォルダーと名前
    File(String, String),
}

/// 入力されたパスを開く。パスがなければホームフォルダー、`~` もホームとして扱う。
pub fn open(path: &str, show_hidden: bool, cancel: &AtomicBool) -> Result<Opened, String> {
    let (host, raw) = split(path).ok_or("SSH のパスではありません")?;
    with_conn(host, |c| {
        let inner = resolve(c, raw)?;
        let full = format!("{}{}", host, inner);
        let items = match c.list(&inner, cancel) {
            Err(e @ Error::Server(..)) => {
                if c.stat(&inner)?.is(S_IFDIR) {
                    return Err(e);
                }
                let dir = parent(&full).unwrap_or_else(|| format!("{}/", host));
                return Ok(Opened::File(dir, base_name(&full).to_string()));
            }
            r => r?,
        };
        let base: Arc<str> = Arc::from(full.as_str());
        let entries = items
            .into_iter()
            .filter(|(name, ..)| show_hidden || !name.starts_with('.'))
            .map(|(name, a, _)| {
                let is_dir = a.is(S_IFDIR);
                FileEntry {
                    zip_inner: Some(join(&inner, &name).into_boxed_str()),
                    name,
                    parent_path: Arc::clone(&base),
                    location_path: None,
                    is_dir,
                    size: if is_dir { NO_FOLDER_SIZE } else { a.size },
                    modified_ft: a.modified_ft(),
                }
            })
            .collect();
        Ok(Opened::Folder(full, entries))
    })
    .map_err(Error::message)
}

fn resolve(c: &mut Conn, raw: &str) -> Res<String> {
    if raw.is_empty() {
        return c.realpath(".");
    }
    if raw == "/~" || raw.starts_with("/~/") {
        return c.realpath(&format!(".{}", &raw[2..]));
    }
    let parts: Vec<&str> = raw.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    let clean = format!("/{}", parts.join("/"));
    if parts.contains(&"..") { c.realpath(&clean) } else { Ok(clean) }
}

pub fn read_folder(path: &str, show_hidden: bool, cancel: &AtomicBool) -> Result<Vec<FileEntry>, String> {
    match open(path, show_hidden, cancel)? {
        Opened::Folder(_, entries) => Ok(entries),
        Opened::File(..) => Err("フォルダーではありません".into()),
    }
}

// ---------- PC へのコピー ----------

/// Windows で使えない文字を置き換えた名前。
fn local_name(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| if c.is_control() || "\\/:*?\"<>|".contains(c) { '_' } else { c })
        .collect();
    let kept = s.trim_end_matches([' ', '.']).len();
    if kept < s.len() {
        let n = s[kept..].len();
        s.truncate(kept);
        s.push_str(&"_".repeat(n));
    }
    let stem = s.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit());
    if device { format!("_{}", s) } else { s }
}

/// 同じフォルダーの中で重ならない名前（Windows は大文字と小文字を区別しない）。
fn unique_name(name: &str, used: &mut HashSet<String>) -> String {
    let base = local_name(name);
    let ext = crate::winutil::extension(&base);
    let stem = &base[..base.len() - ext.len()];
    let mut out = base.clone();
    let mut n = 2;
    while !used.insert(out.to_lowercase()) {
        out = format!("{} ({}){}", stem, n, ext);
        n += 1;
    }
    out
}

/// PC に取り出した結果。
#[derive(Default)]
pub struct Downloaded {
    /// 指定された項目を置いた、PC のパス
    pub tops: Vec<String>,
    /// 取り出せずに省いたもの（サーバー上のパス）
    pub omitted: Vec<String>,
    /// PC のパスごとの、サーバー上での名前と権限
    pub origin: HashMap<String, (String, u32)>,
}

/// サーバー上の項目を dest_dir へコピーする。合計が max バイトを超えたらやめる。
/// フォルダーの中のリンクは、ファイルを指すものだけコピーする（循環を避けるため）。
pub fn download(host: &str, inners: &[String], dest_dir: &str, max: u64, progress: &Arc<Progress>) -> Result<Downloaded, String> {
    let res = with_conn_once(host, progress, |c| {
        let mut left = max;
        let mut used = HashSet::new();
        let mut out = Downloaded::default();
        fs::create_dir_all(dest_dir).map_err(local)?;
        for inner in inners {
            let name = base_name(inner);
            let to = combine_path(dest_dir, &unique_name(name, &mut used));
            let attrs = c.stat(inner).map_err(|e| at(inner, e))?;
            if attrs.is(S_IFDIR) {
                copy_folder(c, inner, &attrs, &to, &mut left, &mut out)?;
            } else if attrs.is(S_IFREG) {
                copy_file(c, inner, &attrs, &to, &mut left)?;
                out.origin.insert(to.clone(), (name.into(), attrs.mode));
            } else {
                return Err(at(inner, Error::Local("通常のファイルではないためコピーできません".into())));
            }
            out.tops.push(to);
        }
        Ok(out)
    });
    if res.is_err() {
        let _ = fs::remove_dir_all(dest_dir);
    }
    res.map_err(Error::message)
}

fn local(e: io::Error) -> Error {
    Error::Local(format!("PC に書き込めません: {}", e))
}

/// どの項目で失敗したかを添える。
fn at(inner: &str, e: Error) -> Error {
    match e {
        Error::Lost(m) => Error::Lost(m),
        Error::Local(m) if m == CANCELLED => Error::Local(m),
        e => Error::Local(format!("{}\n{}", inner, e.message())),
    }
}

fn copy_file(c: &mut Conn, inner: &str, attrs: &Attrs, to: &str, left: &mut u64) -> Res<()> {
    c.check_cancel()?;
    c.show_item(inner);
    let f = File::create(to).map_err(local)?;
    c.read_file(inner, &f, left).map_err(|e| at(inner, e))?;
    let _ = f.set_modified(UNIX_EPOCH + Duration::from_secs(attrs.mtime as u64));
    Ok(())
}

fn copy_folder(c: &mut Conn, inner: &str, attrs: &Attrs, to: &str, left: &mut u64, out: &mut Downloaded) -> Res<()> {
    let mut queue = vec![(inner.to_string(), attrs.mode, to.to_string())];
    while let Some((dir, mode, to)) = queue.pop() {
        c.check_cancel()?;
        fs::create_dir_all(&to).map_err(local)?;
        out.origin.insert(to.clone(), (base_name(&dir).into(), mode));
        let mut used = HashSet::new();
        for (name, attrs, link) in c.list(&dir, &AtomicBool::new(false)).map_err(|e| at(&dir, e))? {
            let from = join(&dir, &name);
            if attrs.is(S_IFREG) {
                let to = combine_path(&to, &unique_name(&name, &mut used));
                copy_file(c, &from, &attrs, &to, left)?;
                out.origin.insert(to, (name, attrs.mode));
            } else if attrs.is(S_IFDIR) && !link {
                queue.push((from, attrs.mode, combine_path(&to, &unique_name(&name, &mut used))));
            } else {
                out.omitted.push(from);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_and_walks_up() {
        assert_eq!(split("ssh://dev/home/a"), Some(("ssh://dev", "/home/a")));
        assert_eq!(split("ssh://dev"), Some(("ssh://dev", "")));
        assert_eq!(split(r"C:\a"), None);
        assert_eq!(parent("ssh://dev/home/a").as_deref(), Some("ssh://dev/home"));
        assert_eq!(parent("ssh://dev/home").as_deref(), Some("ssh://dev/"));
        assert_eq!(parent("ssh://dev/"), None);
    }

    #[test]
    fn destination_rejects_options() {
        assert_eq!(destination("ssh://me@dev:2222").unwrap(), ("me@dev".into(), Some("2222".into())));
        assert_eq!(destination("ssh://dev").unwrap(), ("dev".into(), None));
        for bad in ["ssh://", "ssh://-oProxyCommand=calc", "ssh://a b", "ssh://a;b", "ssh://:22"] {
            assert!(destination(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn names_are_safe_on_windows() {
        assert_eq!(local_name("a:b?.txt"), "a_b_.txt");
        assert_eq!(local_name(r"..\evil"), ".._evil");
        assert_eq!(local_name(".."), "__");
        assert_eq!(local_name("nul.txt"), "_nul.txt");
        assert_eq!(local_name("com1"), "_com1");
        assert_eq!(local_name("日本語 .log"), "日本語 .log");
        let mut used = HashSet::new();
        assert_eq!(unique_name("App.py", &mut used), "App.py");
        assert_eq!(unique_name("app.py", &mut used), "app (2).py");
        assert_eq!(unique_name(".env", &mut used), ".env");
    }

    #[test]
    fn ssh_messages_are_readable() {
        assert_eq!(unescape(r"host: \202\273\202\314"), "host: その");
        assert_eq!(unescape(r"C:\Users\me \9"), r"C:\Users\me \9");
    }

    #[test]
    fn broken_responses_are_errors() {
        assert!(Body(&[0, 0, 0, 9, 1]).bytes().is_err());
        assert!(Body(&[0, 0, 0, 1, 0, 0]).attrs().is_err());
        assert!(matches!(status_error(STATUS, &[STATUS, 0, 0, 0, 1]), Error::Lost(_)));
    }

    /// 実際のサーバーで確かめる: `MYFILER_SSH_TEST=ssh://接続先/フォルダー cargo test remote -- --ignored`
    #[test]
    #[ignore]
    fn real_server() {
        let root = std::env::var("MYFILER_SSH_TEST").expect("MYFILER_SSH_TEST");
        let cancel = AtomicBool::new(false);
        let (host, inner) = split(&root).unwrap();
        let t = Instant::now();
        let Opened::Folder(home, _) = open(host, false, &cancel).unwrap() else { panic!() };
        println!("接続と一覧 {:?} home={}", t.elapsed(), home);
        for p in [root.as_str(), &format!("{}/usr/bin", host), &format!("{}/etc", host)] {
            let t = Instant::now();
            println!("{} {}件 {:?}", p, read_folder(p, true, &cancel).unwrap().len(), t.elapsed());
        }
        assert!(open(&format!("{}/no/such", host), false, &cancel).err().unwrap().contains("見つかりません"));
        assert!(open(&format!("{}/root", host), false, &cancel).err().unwrap().contains("権限"));
        assert!(matches!(open(&format!("{}/etc/hostname", host), false, &cancel), Ok(Opened::File(d, n)) if d == format!("{}/etc", host) && n == "hostname"));
        let dest = std::env::temp_dir().join(format!("myfiler-ssh-test-{}", std::process::id()));
        let t = Instant::now();
        let tops = download(host, &[inner.to_string()], &dest.to_string_lossy(), DOWNLOAD_MAX_BYTES, &Default::default()).unwrap().tops;
        println!("コピー {:?} {}", t.elapsed(), tops[0]);
    }
}
