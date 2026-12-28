//! テスト用の SFTP サーバー。ファイルはすべてメモリー上にあり、実際のファイルには触れない。
//! 断り方や引数の順は OpenSSH の sftp-server に合わせる。`/far` の下は別のディスクとして扱う。
use super::*;
use std::collections::BTreeMap;

/// この名前で始まる接続先を、このサーバーにつなぐ。続く文字ごとに中身は別になる。
pub const HOST: &str = "fake-";
pub const HOME: &str = "/home/me";

#[derive(Clone, Default)]
struct Node {
    mode: u32,
    data: Vec<u8>,
    mtime: u32,
    uid: u32,
}

type Tree = BTreeMap<String, Node>;

fn disks() -> &'static Mutex<HashMap<String, Arc<Mutex<Tree>>>> {
    static D: OnceLock<Mutex<HashMap<String, Arc<Mutex<Tree>>>>> = OnceLock::new();
    D.get_or_init(Default::default)
}

fn disk(host: &str) -> Arc<Mutex<Tree>> {
    let mut all = disks().lock().unwrap();
    Arc::clone(all.entry(host.into()).or_insert_with(|| {
        let dirs = ["/", "/home", HOME, "/work", "/far"];
        let node = Node { mode: S_IFDIR | 0o755, uid: 1000, ..Default::default() };
        Arc::new(Mutex::new(dirs.iter().map(|d| (d.to_string(), node.clone())).collect()))
    }))
}

/// ファイルの持ち主を変える（他人のファイルを再現する）。
pub fn chown(host: &str, path: &str, uid: u32) {
    disk(host).lock().unwrap().get_mut(path).unwrap().uid = uid;
}

/// ほかの人が書き換えたことにする。
pub fn write(host: &str, path: &str, data: &[u8], mtime: u32) {
    let d = disk(host);
    let mut t = d.lock().unwrap();
    let n = t.entry(path.into()).or_insert_with(|| Node { mode: S_IFREG | 0o644, uid: 1000, ..Default::default() });
    (n.data, n.mtime) = (data.to_vec(), mtime);
}

fn broken() -> &'static Mutex<HashSet<(String, String)>> {
    static B: OnceLock<Mutex<HashSet<(String, String)>>> = OnceLock::new();
    B.get_or_init(Default::default)
}

/// このファイルへの書き込みを、容量不足のように失敗させる。
pub fn set_full(host: &str, path: &str, full: bool) {
    let key = (host.to_string(), path.to_string());
    let mut b = broken().lock().unwrap();
    if full { b.insert(key); } else { b.remove(&key); }
}

pub fn connect(host: &str) -> (Box<dyn Write + Send>, Box<dyn Read + Send>) {
    let (in_r, in_w) = io::pipe().unwrap();
    let (out_r, out_w) = io::pipe().unwrap();
    let tree = disk(host);
    // 名前に old を含む接続先は、拡張機能の無い古いサーバー
    let old = host.contains("old");
    let host = host.to_string();
    std::thread::spawn(move || {
        let _ = serve(in_r, out_w, tree, old, &host);
    });
    (Box::new(in_w), Box::new(out_r))
}

type Fail = u32;
const NOENT: Fail = 2;
const DENIED: Fail = 3;
const FAILURE: Fail = 4;

/// リンクをたどって正式なパスにする。最後の要素は無くてもよい。
fn real(t: &Tree, path: &str, follow_last: bool, depth: u32) -> Result<String, Fail> {
    if depth > 20 {
        return Err(FAILURE);
    }
    let full = if path.starts_with('/') { path.to_string() } else { format!("{}/{}", HOME, path) };
    let parts: Vec<&str> = full.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    let mut cur = String::from("/");
    for (i, p) in parts.iter().enumerate() {
        if *p == ".." {
            cur = split_last(&cur).0.to_string();
            continue;
        }
        let next = join(&cur, p);
        let last = i + 1 == parts.len();
        match t.get(&next) {
            Some(n) if n.mode & S_IFMT == S_IFLNK && (!last || follow_last) => {
                let to = String::from_utf8(n.data.clone()).unwrap();
                let to = if to.starts_with('/') { to } else { join(&cur, &to) };
                cur = real(t, &to, true, depth + 1)?;
            }
            None if !last => return Err(NOENT),
            _ => cur = next,
        }
    }
    Ok(cur)
}

fn is_dir(t: &Tree, p: &str) -> bool {
    t.get(p).is_some_and(|n| n.mode & S_IFMT == S_IFDIR)
}

/// 親フォルダーがあり、書き込めるか。
fn writable_parent(t: &Tree, p: &str) -> Result<(), Fail> {
    let dir = t.get(split_last(p).0).ok_or(NOENT)?;
    if dir.mode & 0o200 == 0 { Err(DENIED) } else { Ok(()) }
}

fn has_children(t: &Tree, p: &str) -> bool {
    t.keys().any(|k| k != p && is_within(k, p))
}

fn rename_node(t: &mut Tree, from: &str, to: &str, over: bool) -> Result<(), Fail> {
    let (from, to) = (real(t, from, false, 0)?, real(t, to, false, 0)?);
    let src = t.get(&from).ok_or(NOENT)?.clone();
    writable_parent(t, &from)?;
    writable_parent(t, &to)?;
    if is_within(&from, "/far") != is_within(&to, "/far") || (to != from && is_within(&to, &from)) {
        return Err(FAILURE);
    }
    if !over && src.uid != 1000 && src.mode & S_IFMT == S_IFREG {
        return Err(DENIED); // ハードリンクを作れない
    }
    if t.contains_key(&to) && (!over || has_children(t, &to) || is_dir(t, &to) != is_dir(t, &from)) {
        return Err(FAILURE);
    }
    let keys: Vec<String> = t.keys().filter(|k| is_within(k, &from)).cloned().collect();
    for k in keys {
        let n = t.remove(&k).unwrap();
        t.insert(format!("{}{}", to, &k[from.len()..]), n);
    }
    Ok(())
}

enum Handle {
    File(String),
    Dir(Option<Vec<(String, Node)>>),
}

struct NewAttrs {
    owner: Option<u32>,
    mode: Option<u32>,
    mtime: Option<u32>,
}

fn read_attrs(b: &mut Body) -> NewAttrs {
    let flags = b.u32().unwrap();
    assert_eq!(flags & !14, 0, "想定外の属性");
    let owner = (flags & 2 != 0).then(|| {
        let uid = b.u32().unwrap();
        b.u32().unwrap();
        uid
    });
    let mode = (flags & 4 != 0).then(|| b.u32().unwrap());
    let mtime = (flags & 8 != 0).then(|| {
        b.u32().unwrap();
        b.u32().unwrap()
    });
    NewAttrs { owner, mode, mtime }
}

fn apply(t: &mut Tree, path: &str, a: NewAttrs) -> Result<(), Fail> {
    let n = t.get_mut(path).ok_or(NOENT)?;
    // 持ち主を変えられるのは管理者だけ
    if n.uid != 1000 || a.owner.is_some_and(|u| u != n.uid) {
        return Err(DENIED);
    }
    if let Some(m) = a.mode {
        n.mode = (n.mode & S_IFMT) | m;
    }
    if let Some(m) = a.mtime {
        n.mtime = m;
    }
    Ok(())
}

fn put_node(b: &mut Vec<u8>, n: &Node) {
    b.extend_from_slice(&15u32.to_be_bytes());
    b.extend_from_slice(&(n.data.len() as u64).to_be_bytes());
    for v in [n.uid, n.uid, n.mode, n.mtime, n.mtime] {
        b.extend_from_slice(&v.to_be_bytes());
    }
}

enum Reply {
    Ok,
    Is(u8, Vec<u8>),
}

fn serve(mut rx: io::PipeReader, mut tx: io::PipeWriter, tree: Arc<Mutex<Tree>>, old: bool, host: &str) -> io::Result<()> {
    let mut handles: HashMap<Vec<u8>, Handle> = HashMap::new();
    let mut next = 0u32;
    let mut clock = 1_700_000_000u32;
    loop {
        let mut len = [0u8; 4];
        rx.read_exact(&mut len)?;
        let mut p = vec![0u8; u32::from_be_bytes(len) as usize];
        rx.read_exact(&mut p)?;
        let mut out = Vec::new();
        if p[0] == INIT {
            out.extend([VERSION, 0, 0, 0, 3]);
            if !old {
                for (k, v) in [("posix-rename@openssh.com", "1"), ("copy-data", "1")] {
                    put_bytes(&mut out, k.as_bytes());
                    put_bytes(&mut out, v.as_bytes());
                }
            }
        } else {
            clock += 1;
            next += 1;
            let mut b = Body(&p[5..]);
            let mut t = tree.lock().unwrap();
            let res = handle(p[0], &mut b, &mut t, &mut handles, next, clock, old, host);
            assert!(b.0.is_empty(), "要求 {} に余分なデータがあります", p[0]);
            let (kind, body) = match res {
                Ok(Reply::Is(k, body)) => (k, body),
                r => {
                    let code = r.err().unwrap_or(0);
                    let mut body = code.to_be_bytes().to_vec();
                    put_bytes(&mut body, format!("status {}", code).as_bytes());
                    put_bytes(&mut body, b"");
                    (STATUS, body)
                }
            };
            out.push(kind);
            out.extend_from_slice(&p[1..5]);
            out.extend(body);
        }
        tx.write_all(&(out.len() as u32).to_be_bytes())?;
        tx.write_all(&out)?;
    }
}

#[allow(clippy::too_many_arguments)]
fn handle(kind: u8, b: &mut Body, t: &mut Tree, handles: &mut HashMap<Vec<u8>, Handle>, next: u32, clock: u32, old: bool, host: &str) -> Result<Reply, Fail> {
    let file = |handles: &HashMap<Vec<u8>, Handle>, h: &[u8]| match handles.get(h) {
        Some(Handle::File(p)) => Ok(p.clone()),
        _ => Err(FAILURE),
    };
    let mut opened = |h: Handle| {
        let key = next.to_be_bytes().to_vec();
        handles.insert(key.clone(), h);
        let mut out = Vec::new();
        put_bytes(&mut out, &key);
        Ok(Reply::Is(HANDLE, out))
    };
    match kind {
        OPEN => {
            let path = b.text().unwrap();
            let flags = b.u32().unwrap();
            let a = read_attrs(b);
            let path = real(t, &path, flags & O_EXCL == 0, 0)?;
            match t.get_mut(&path) {
                Some(_) if flags & O_EXCL != 0 => return Err(FAILURE),
                Some(n) if n.mode & S_IFMT == S_IFDIR => return Err(FAILURE),
                Some(n) => {
                    if flags & O_WRITE != 0 && n.mode & 0o200 == 0 {
                        return Err(DENIED);
                    }
                    if flags & O_TRUNC != 0 {
                        n.data.clear();
                        n.mtime = clock;
                    }
                }
                None if flags & O_CREAT != 0 => {
                    writable_parent(t, &path)?;
                    t.insert(path.clone(), Node { mode: S_IFREG | a.mode.unwrap_or(0o644), mtime: clock, uid: 1000, ..Default::default() });
                }
                None => return Err(NOENT),
            }
            opened(Handle::File(path))
        }
        OPENDIR => {
            let path = real(t, &b.text().unwrap(), true, 0)?;
            if !t.contains_key(&path) {
                return Err(NOENT);
            }
            if !is_dir(t, &path) {
                return Err(FAILURE);
            }
            let items = t.iter().filter(|(k, _)| *k != &path && split_last(k).0 == path).map(|(k, n)| (split_last(k).1.to_string(), n.clone())).collect();
            opened(Handle::Dir(Some(items)))
        }
        READDIR => {
            let Some(Handle::Dir(items)) = handles.get_mut(b.bytes().unwrap()) else { return Err(FAILURE) };
            let items = items.take().ok_or(FX_EOF)?;
            let mut out = (items.len() as u32 + 1).to_be_bytes().to_vec();
            for (name, n) in items.iter().chain([&(".".to_string(), Node::default())]) {
                put_bytes(&mut out, name.as_bytes());
                // 名前に hard を含むものは、ハードリンクが 2 つあることにする
                put_bytes(&mut out, format!("-rw-r--r--    {} me me 1 Dec 28 10:00 {}", if name.contains("hard") { 2 } else { 1 }, name).as_bytes());
                put_node(&mut out, n);
            }
            Ok(Reply::Is(NAME, out))
        }
        CLOSE => handles.remove(b.bytes().unwrap()).map(|_| Reply::Ok).ok_or(FAILURE),
        READ => {
            let path = file(handles, b.bytes().unwrap())?;
            let (at, len) = (b.u64().unwrap() as usize, b.u32().unwrap() as usize);
            let data = &t.get(&path).ok_or(FAILURE)?.data;
            if at >= data.len() {
                return Err(FX_EOF);
            }
            let mut out = Vec::new();
            put_bytes(&mut out, &data[at..data.len().min(at + len)]);
            Ok(Reply::Is(DATA, out))
        }
        WRITE => {
            let path = file(handles, b.bytes().unwrap())?;
            let at = b.u64().unwrap() as usize;
            let data = b.bytes().unwrap();
            if broken().lock().unwrap().contains(&(host.into(), path.clone())) {
                return Err(FAILURE);
            }
            let n = t.get_mut(&path).ok_or(FAILURE)?;
            if n.data.len() < at + data.len() {
                n.data.resize(at + data.len(), 0);
            }
            n.data[at..at + data.len()].copy_from_slice(data);
            n.mtime = clock;
            Ok(Reply::Ok)
        }
        STAT | LSTAT => {
            let path = real(t, &b.text().unwrap(), kind == STAT, 0)?;
            let mut out = Vec::new();
            put_node(&mut out, t.get(&path).ok_or(NOENT)?);
            Ok(Reply::Is(ATTRS, out))
        }
        SETSTAT => {
            let path = real(t, &b.text().unwrap(), true, 0)?;
            apply(t, &path, read_attrs(b)).map(|_| Reply::Ok)
        }
        FSETSTAT => {
            let path = file(handles, b.bytes().unwrap())?;
            apply(t, &path, read_attrs(b)).map(|_| Reply::Ok)
        }
        REMOVE | RMDIR => {
            let path = real(t, &b.text().unwrap(), false, 0)?;
            if !t.contains_key(&path) {
                return Err(NOENT);
            }
            writable_parent(t, &path)?;
            if is_dir(t, &path) != (kind == RMDIR) || has_children(t, &path) {
                return Err(FAILURE);
            }
            t.remove(&path);
            Ok(Reply::Ok)
        }
        MKDIR => {
            let path = real(t, &b.text().unwrap(), false, 0)?;
            let a = read_attrs(b);
            if t.contains_key(&path) {
                return Err(FAILURE);
            }
            writable_parent(t, &path)?;
            t.insert(path, Node { mode: S_IFDIR | a.mode.unwrap_or(0o755), mtime: clock, uid: 1000, ..Default::default() });
            Ok(Reply::Ok)
        }
        REALPATH | READLINK => {
            let raw = b.text().unwrap();
            let path = real(t, &raw, kind == REALPATH, 0)?;
            let name = if kind == REALPATH {
                path.into_bytes()
            } else {
                t.get(&path).filter(|n| n.mode & S_IFMT == S_IFLNK).ok_or(FAILURE)?.data.clone()
            };
            let mut out = 1u32.to_be_bytes().to_vec();
            put_bytes(&mut out, &name);
            put_bytes(&mut out, &name);
            put_node(&mut out, &Node::default());
            Ok(Reply::Is(NAME, out))
        }
        SYMLINK => {
            let to = b.bytes().unwrap().to_vec();
            let link = real(t, &b.text().unwrap(), false, 0)?;
            if t.contains_key(&link) {
                return Err(FAILURE);
            }
            writable_parent(t, &link)?;
            t.insert(link, Node { mode: S_IFLNK | 0o777, data: to, mtime: clock, uid: 1000 });
            Ok(Reply::Ok)
        }
        RENAME => {
            let (from, to) = (b.text().unwrap(), b.text().unwrap());
            rename_node(t, &from, &to, false).map(|_| Reply::Ok)
        }
        EXTENDED if !old => match b.text().unwrap().as_str() {
            "posix-rename@openssh.com" => {
                let (from, to) = (b.text().unwrap(), b.text().unwrap());
                rename_node(t, &from, &to, true).map(|_| Reply::Ok)
            }
            "copy-data" => {
                let from = file(handles, b.bytes().unwrap())?;
                let (at, len) = (b.u64().unwrap() as usize, b.u64().unwrap() as usize);
                let to = file(handles, b.bytes().unwrap())?;
                let out_at = b.u64().unwrap() as usize;
                if broken().lock().unwrap().contains(&(host.into(), to.clone())) {
                    return Err(FAILURE);
                }
                let src = t.get(&from).ok_or(FAILURE)?.data.clone();
                let end = if len == 0 { src.len() } else { src.len().min(at + len) };
                let n = t.get_mut(&to).ok_or(FAILURE)?;
                n.data.truncate(out_at);
                n.data.extend_from_slice(&src[at.min(end)..end]);
                Ok(Reply::Ok)
            }
            _ => Err(8),
        },
        _ => Err(8),
    }
}
