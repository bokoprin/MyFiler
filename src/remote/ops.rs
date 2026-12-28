//! SSH 接続先への書き込み（送信・移動・コピー・名前の変更・削除・ごみ箱）。
//! 削除は freedesktop.org の規格のごみ箱（~/.local/share/Trash）への移動で行うので、
//! Ubuntu のファイルアプリや trash-cli からも見える。
use super::*;
use windows::Win32::System::SystemInformation::GetLocalTime;

const TRASH: &str = ".local/share/Trash";
/// 送信中・コピー中の一時ファイルの目印。
const PART: &str = ".myfiler-part";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Choice {
    Overwrite,
    Skip,
    Cancel,
}

/// 同名のファイルがあったときに見せる情報。日時は FILETIME。
pub struct Conflict {
    pub name: String,
    pub folder: String,
    pub new: (u64, u64),
    pub old: (u64, u64),
}

/// 元に戻すときに使う、行ったことの記録（パスはサーバー上のもの）。
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Created(String),
    Moved { from: String, to: String },
    /// ごみ箱の中のパス
    Trashed(String),
}

type Ask<'a> = dyn FnMut(&Conflict) -> (Choice, bool) + 'a;

pub struct Ctx<'a> {
    pub progress: Arc<Progress>,
    /// 同名のファイルがあったときの問い合わせ。true なら以降も同じ答えにする。
    pub ask: &'a mut Ask<'a>,
    pub always: Option<Choice>,
    pub steps: Vec<Step>,
    /// 上書きなど、元に戻せない変更をした
    pub irreversible: bool,
    pub skipped: usize,
    /// 扱えずに省いた項目
    pub omitted: Vec<String>,
}

impl<'a> Ctx<'a> {
    pub fn new(progress: Arc<Progress>, ask: &'a mut Ask<'a>) -> Self {
        Self { progress, ask, always: None, steps: Vec::new(), irreversible: false, skipped: 0, omitted: Vec::new() }
    }

    /// 上書きしてよいか尋ねる。
    fn may_overwrite(&mut self, dst: &str, new: (u64, u64), old: &Attrs) -> Res<bool> {
        let choice = match self.always {
            Some(c) => c,
            None => {
                let (folder, name) = split_last(dst);
                let c = Conflict { name: name.into(), folder: folder.into(), new, old: (old.size, old.modified_ft()) };
                self.progress.asking.store(true, Ordering::Relaxed);
                let (choice, all) = (self.ask)(&c);
                self.progress.asking.store(false, Ordering::Relaxed);
                if all {
                    self.always = Some(choice);
                }
                choice
            }
        };
        match choice {
            Choice::Overwrite => {
                self.irreversible = true;
                Ok(true)
            }
            Choice::Skip => {
                self.skipped += 1;
                Ok(false)
            }
            Choice::Cancel => Err(Error::Local(CANCELLED.into())),
        }
    }
}

/// (フォルダー, 名前) に分ける。
fn split_last(path: &str) -> (&str, &str) {
    let p = path.trim_end_matches('/');
    match p.rfind('/') {
        Some(0) => ("/", &p[1..]),
        Some(i) => (&p[..i], &p[i + 1..]),
        None => ("", p),
    }
}

/// path が folder そのものか、その中にあるか。
fn is_within(path: &str, folder: &str) -> bool {
    let folder = folder.trim_end_matches('/');
    path == folder || path.strip_prefix(folder).is_some_and(|r| r.starts_with('/'))
}

fn err<T>(inner: &str, m: &str) -> Res<T> {
    Err(at(inner, Error::Local(m.into())))
}

/// サーバー上の名前として使えるか。
pub fn valid_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\0'])
}

// ---------- SFTP の書き込み ----------

const O_WRITE: u32 = 0x02;
const O_CREAT: u32 = 0x08;
const O_TRUNC: u32 = 0x10;
const O_EXCL: u32 = 0x20;

impl Conn {
    fn status(&mut self, kind: u8, fill: impl FnOnce(&mut Vec<u8>)) -> Res<()> {
        let id = self.send(kind, fill)?;
        let (got, rid, p) = self.recv()?;
        if rid != id {
            return Err(Error::Lost("サーバーの応答が不正です".into()));
        }
        match status_error(got, &p) {
            Error::Server(0, _) => Ok(()),
            e => Err(e),
        }
    }

    fn path_op(&mut self, kind: u8, path: &str) -> Res<()> {
        self.status(kind, |b| put_bytes(b, path.as_bytes()))
    }

    /// リンク自体の情報。無ければ None。
    fn lstat(&mut self, path: &str) -> Res<Option<Attrs>> {
        match self.call(LSTAT, ATTRS, |b| put_bytes(b, path.as_bytes())) {
            Ok(p) => Body(&p[5..]).attrs().map(Some),
            Err(Error::Server(2, _)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn mkdir(&mut self, path: &str, mode: Option<u32>) -> Res<()> {
        self.status(MKDIR, |b| {
            put_bytes(b, path.as_bytes());
            put_attrs(b, mode, None);
        })
    }

    fn open_write(&mut self, path: &str, flags: u32, mode: Option<u32>) -> Res<Vec<u8>> {
        let p = self.call(OPEN, HANDLE, |b| {
            put_bytes(b, path.as_bytes());
            b.extend_from_slice(&(O_WRITE | flags).to_be_bytes());
            put_attrs(b, mode, None);
        })?;
        Ok(Body(&p[5..]).bytes()?.to_vec())
    }

    /// 書き込んだファイルを閉じる。容量不足などはここで分かることもあるので、失敗も伝える。
    fn close_written(&mut self, handle: &[u8]) -> Res<()> {
        self.status(CLOSE, |b| put_bytes(b, handle))
    }

    /// 重ならない名前へ変える。変更先があれば失敗する。
    fn rename_new(&mut self, from: &str, to: &str) -> Res<()> {
        let pair = |b: &mut Vec<u8>| {
            put_bytes(b, from.as_bytes());
            put_bytes(b, to.as_bytes());
        };
        let res = self.status(RENAME, pair);
        // OpenSSH はハードリンクで上書きを防ぐので、他人のファイルなどでは失敗する。
        // その場合は変更先が無いことを確かめてから、ふつうの名前の変更を試す。
        if matches!(res, Err(Error::Server(3 | 4, _))) && self.posix_rename && self.lstat(to)?.is_none() {
            return self.rename_over(from, to);
        }
        res
    }

    /// 変更先のファイルを置き換える（posix-rename 対応のサーバーだけ）。
    fn rename_over(&mut self, from: &str, to: &str) -> Res<()> {
        self.status(EXTENDED, |b| {
            put_bytes(b, b"posix-rename@openssh.com");
            put_bytes(b, from.as_bytes());
            put_bytes(b, to.as_bytes());
        })
    }

    /// まとめて消す。最初の失敗を返すが、残りも試す。
    fn remove_many(&mut self, paths: &[String]) -> Res<()> {
        let mut failed = None;
        for group in paths.chunks(WINDOW) {
            self.check_cancel()?;
            let mut ids = HashMap::new();
            for path in group {
                ids.insert(self.send(REMOVE, |b| put_bytes(b, path.as_bytes()))?, path);
            }
            for _ in group {
                let (kind, id, p) = self.recv()?;
                match status_error(kind, &p) {
                    Error::Server(0, _) => {}
                    e @ Error::Lost(_) => return Err(e),
                    e => {
                        let path = ids.get(&id).map(|p| p.as_str()).unwrap_or_default();
                        failed.get_or_insert(at(path, e));
                    }
                }
            }
        }
        failed.map_or(Ok(()), Err)
    }

    /// read から読んだ内容を先頭から書く。途中で失敗しても、送った要求の応答は受け取り切る。
    fn write_from(&mut self, handle: &[u8], read: &mut dyn Read) -> Res<()> {
        let mut pending: HashSet<u32> = HashSet::new();
        let mut failed: Option<Error> = None;
        let mut at = 0u64;
        let mut eof = false;
        let mut buf = vec![0u8; CHUNK as usize];
        loop {
            while !eof && failed.is_none() && pending.len() < WINDOW {
                if let Err(e) = self.check_cancel() {
                    failed = Some(e);
                    break;
                }
                let mut n = 0;
                while n < buf.len() {
                    match read.read(&mut buf[n..]) {
                        Ok(0) => {
                            eof = true;
                            break;
                        }
                        Ok(k) => n += k,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                        Err(e) => {
                            failed = Some(Error::Local(format!("PC のファイルを読めません: {}", e)));
                            break;
                        }
                    }
                }
                if n == 0 || failed.is_some() {
                    break;
                }
                let id = self.send(WRITE, |b| {
                    put_bytes(b, handle);
                    b.extend_from_slice(&at.to_be_bytes());
                    put_bytes(b, &buf[..n]);
                })?;
                pending.insert(id);
                at += n as u64;
                self.advance(n as u64);
            }
            if pending.is_empty() {
                break;
            }
            let (kind, id, p) = self.recv()?;
            if !pending.remove(&id) {
                return Err(Error::Lost("サーバーの応答が不正です".into()));
            }
            match status_error(kind, &p) {
                Error::Server(0, _) => {}
                e => { failed.get_or_insert(e); }
            }
        }
        failed.map_or(Ok(()), Err)
    }

    /// サーバー上のファイルの中身を、開いてある書き込み先へ写す。
    fn copy_contents(&mut self, src: &str, size: u64, out: &[u8]) -> Res<()> {
        let from = self.open_handle(OPEN, src)?;
        let res = if self.copy_data { self.copy_inside(&from, size, out) } else { self.copy_through(&from, out) };
        if matches!(res, Err(Error::Lost(_))) {
            return res;
        }
        self.close_handle(&from)?;
        res
    }

    /// サーバーの中だけで写す。中止できるよう区切って頼む。
    fn copy_inside(&mut self, from: &[u8], size: u64, out: &[u8]) -> Res<()> {
        const STEP: u64 = 64 * 1024 * 1024;
        let mut pos = 0u64;
        loop {
            self.check_cancel()?;
            // 最後は長さ 0（終わりまで）にして、途中で伸びた分も写す
            let last = size.saturating_sub(pos) <= STEP;
            let len = if last { 0 } else { STEP };
            self.status(EXTENDED, |b| {
                put_bytes(b, b"copy-data");
                put_bytes(b, from);
                b.extend_from_slice(&pos.to_be_bytes());
                b.extend_from_slice(&len.to_be_bytes());
                put_bytes(b, out);
                b.extend_from_slice(&pos.to_be_bytes());
            })?;
            self.advance(if last { size.saturating_sub(pos) } else { STEP });
            if last {
                return Ok(());
            }
            pos += STEP;
        }
    }

    /// PC を経由して写す（古いサーバー用）。
    fn copy_through(&mut self, from: &[u8], out: &[u8]) -> Res<()> {
        let mut pos = 0u64;
        loop {
            self.check_cancel()?;
            let p = match self.call(READ, DATA, |b| {
                put_bytes(b, from);
                b.extend_from_slice(&pos.to_be_bytes());
                b.extend_from_slice(&(CHUNK * 4).to_be_bytes());
            }) {
                Ok(p) => p,
                Err(Error::Server(FX_EOF, _)) => return Ok(()),
                Err(e) => return Err(e),
            };
            let data = Body(&p[5..]).bytes()?;
            if data.is_empty() {
                return Ok(());
            }
            for part in data.chunks(CHUNK as usize) {
                self.status(WRITE, |b| {
                    put_bytes(b, out);
                    b.extend_from_slice(&pos.to_be_bytes());
                    put_bytes(b, part);
                })?;
                pos += part.len() as u64;
                self.advance(part.len() as u64);
            }
        }
    }
}

fn put_attrs(b: &mut Vec<u8>, mode: Option<u32>, mtime: Option<u32>) {
    let flags = if mode.is_some() { 4u32 } else { 0 } | if mtime.is_some() { 8 } else { 0 };
    b.extend_from_slice(&flags.to_be_bytes());
    if let Some(m) = mode {
        b.extend_from_slice(&(m & 0o7777).to_be_bytes());
    }
    if let Some(t) = mtime {
        b.extend_from_slice(&t.to_be_bytes());
        b.extend_from_slice(&t.to_be_bytes());
    }
}

// ---------- 1 項目ずつの処理 ----------

/// 長すぎない一時ファイル名。
fn part_name(dst: &str) -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let (dir, name) = split_last(dst);
    let n = N.fetch_add(1, Ordering::Relaxed);
    join(dir, &format!(".{}.{}-{}{}", cut(name, 180), std::process::id(), n, PART))
}

/// 文字の途中で切らずに、最大 max バイトにする。
fn cut(s: &str, max: usize) -> &str {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// ファイルを一時名で書き終えてから dst に置く。途中で失敗しても、既にあるファイルは変わらない。
/// 所有者が変わってしまう場合と、フォルダーに書けない場合だけ、既にあるファイルへ直接書く。
fn put_file(
    c: &mut Conn,
    dst: &str,
    overwrite: bool,
    mode: Option<u32>,
    mtime: Option<u32>,
    fill: &mut dyn FnMut(&mut Conn, &[u8]) -> Res<()>,
) -> Res<()> {
    c.check_cancel()?;
    c.show_item(dst);
    // リンクなら、リンクではなく中身のファイルを書き換える
    let target = if overwrite { c.realpath(dst)? } else { dst.to_string() };
    let old = if overwrite { Some(c.stat(&target)?) } else { None };
    let temp = part_name(&target);
    let handle = match c.open_write(&temp, O_CREAT | O_EXCL, old.map(|_| 0o600)) {
        Ok(h) => h,
        Err(Error::Server(3, _)) if overwrite => return write_in_place(c, &target, mtime, fill),
        Err(e) => return Err(e),
    };
    if let Some(old) = &old {
        let same_owner = match c.stat(&temp) {
            Ok(a) => (a.uid, a.gid) == (old.uid, old.gid),
            Err(e @ Error::Lost(_)) => return Err(e),
            Err(_) => false,
        };
        if !same_owner || !c.posix_rename {
            c.close_handle(&handle)?;
            c.path_op(REMOVE, &temp)?;
            return write_in_place(c, &target, mtime, fill);
        }
    }
    let written = fill(c, &handle);
    if matches!(written, Err(Error::Lost(_))) {
        return written;
    }
    let mode = old.map(|o| o.mode).or(mode);
    let finish = |c: &mut Conn| -> Res<()> {
        written?;
        if mode.is_some() || mtime.is_some() {
            let set = c.status(FSETSTAT, |b| {
                put_bytes(b, &handle);
                put_attrs(b, mode, mtime);
            });
            // 日時や権限を設定できないファイルシステムもある。上書きのときは権限を変えたくないので中止する
            if overwrite || matches!(set, Err(Error::Lost(_))) {
                set?;
            }
        }
        Ok(())
    };
    let res = finish(c);
    if matches!(res, Err(Error::Lost(_))) {
        return res;
    }
    let closed = c.close_written(&handle);
    let res = res.and(closed).and_then(|_| if overwrite { c.rename_over(&temp, &target) } else { c.rename_new(&temp, &target) });
    if matches!(res, Err(Error::Server(..) | Error::Local(_))) {
        let _ = c.path_op(REMOVE, &temp);
    }
    res
}

fn write_in_place(c: &mut Conn, target: &str, mtime: Option<u32>, fill: &mut dyn FnMut(&mut Conn, &[u8]) -> Res<()>) -> Res<()> {
    let handle = c.open_write(target, O_TRUNC, None)?;
    let res = fill(c, &handle);
    if matches!(res, Err(Error::Lost(_))) {
        return res;
    }
    let closed = c.close_written(&handle);
    res.and(closed)?;
    if mtime.is_some() {
        let set = c.status(SETSTAT, |b| {
            put_bytes(b, target.as_bytes());
            put_attrs(b, None, mtime);
        });
        if matches!(set, Err(Error::Lost(_))) {
            return set;
        }
    }
    Ok(())
}

fn unix_secs(md: &fs::Metadata) -> Option<u32> {
    md.modified().ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs().min(u32::MAX as u64) as u32)
}

fn filetime(secs: Option<u32>) -> u64 {
    Attrs { mtime: secs.unwrap_or(0), ..Default::default() }.modified_ft()
}

/// PC の項目を dst として送る。fresh なら、今作ったフォルダーの中なので同名の確認は要らない。
fn upload_item(c: &mut Conn, src: &Path, dst: &str, fresh: bool, ctx: &mut Ctx) -> Res<()> {
    c.check_cancel()?;
    let read_err = |e: io::Error| Error::Local(format!("{}\nPC のファイルを読めません: {}", src.display(), e));
    let md = fs::metadata(src).map_err(read_err)?;
    let there = if fresh { None } else { c.lstat(dst).map_err(|e| at(dst, e))? };
    if md.is_dir() {
        let fresh = match there {
            Some(_) if c.stat(dst).map_err(|e| at(dst, e))?.is(S_IFDIR) => false,
            Some(_) => return err(dst, "同じ名前のファイルがあるため、フォルダーを作れません"),
            None => {
                c.mkdir(dst, None).map_err(|e| at(dst, e))?;
                if !fresh {
                    ctx.steps.push(Step::Created(dst.into()));
                }
                true
            }
        };
        for entry in fs::read_dir(src).map_err(read_err)? {
            let entry = entry.map_err(read_err)?;
            let path = entry.path();
            let name = entry.file_name();
            let is_link = entry.file_type().map_err(read_err)?.is_symlink();
            match name.to_str() {
                // フォルダーを指すリンクは、循環することがあるので送らない
                Some(n) if !(is_link && path.is_dir()) => upload_item(c, &path, &join(dst, n), fresh, ctx)?,
                _ => ctx.omitted.push(path.display().to_string()),
            }
        }
        return Ok(());
    }
    let mtime = unix_secs(&md);
    if let Some(a) = &there {
        let a = if a.is(S_IFLNK) { c.stat(dst).map_err(|e| at(dst, e))? } else { *a };
        if a.is(S_IFDIR) {
            return err(dst, "同じ名前のフォルダーがあるため、ファイルを置けません");
        }
        if !ctx.may_overwrite(dst, (md.len(), filetime(mtime)), &a)? {
            c.advance(md.len());
            return Ok(());
        }
    }
    let mut file = File::open(src).map_err(read_err)?;
    put_file(c, dst, there.is_some(), None, mtime, &mut |c, h| c.write_from(h, &mut file)).map_err(|e| at(dst, e))?;
    if there.is_none() && !fresh {
        ctx.steps.push(Step::Created(dst.into()));
    }
    Ok(())
}

/// サーバー上の項目 src（情報は a）を dst へ写す。リンクはリンクのまま写す。
fn copy_item(c: &mut Conn, src: &str, a: &Attrs, dst: &str, fresh: bool, ctx: &mut Ctx) -> Res<()> {
    c.check_cancel()?;
    let there = if fresh { None } else { c.lstat(dst).map_err(|e| at(dst, e))? };
    if a.is(S_IFDIR) {
        let made = there.is_none();
        match there {
            Some(_) if c.stat(dst).map_err(|e| at(dst, e))?.is(S_IFDIR) => {}
            Some(_) => return err(dst, "同じ名前のファイルがあるため、フォルダーを作れません"),
            None => {
                c.mkdir(dst, None).map_err(|e| at(dst, e))?;
                if !fresh {
                    ctx.steps.push(Step::Created(dst.into()));
                }
            }
        }
        for (name, a, _) in c.list_raw(src, &AtomicBool::new(false)).map_err(|e| at(src, e))? {
            copy_item(c, &join(src, &name), &a, &join(dst, &name), made, ctx)?;
        }
        if made {
            // 書き込めない権限のこともあるので、中身を写し終えてから合わせる
            c.status(SETSTAT, |b| {
                put_bytes(b, dst.as_bytes());
                put_attrs(b, Some(a.mode), Some(a.mtime));
            })
            .map_err(|e| at(dst, e))?;
        }
        return Ok(());
    }
    if !a.is(S_IFREG) && !a.is(S_IFLNK) {
        return err(src, "通常のファイルではないためコピーできません");
    }
    if let Some(old) = &there {
        if old.is(S_IFDIR) {
            return err(dst, "同じ名前のフォルダーがあるため、ファイルを置けません");
        }
        if !ctx.may_overwrite(dst, (a.size, a.modified_ft()), old)? {
            return Ok(());
        }
    }
    if a.is(S_IFLNK) {
        let p = c.call(READLINK, NAME, |b| put_bytes(b, src.as_bytes())).map_err(|e| at(src, e))?;
        let mut body = Body(&p[5..]);
        body.u32()?;
        let to = body.bytes()?.to_vec();
        if there.is_some() {
            c.path_op(REMOVE, dst).map_err(|e| at(dst, e))?;
        }
        // OpenSSH は規格と逆に、指す先・リンクの順で受け取る
        c.status(SYMLINK, |b| {
            put_bytes(b, &to);
            put_bytes(b, dst.as_bytes());
        })
        .map_err(|e| at(dst, e))?;
    } else {
        let size = a.size;
        put_file(c, dst, there.is_some(), Some(a.mode), Some(a.mtime), &mut |c, h| c.copy_contents(src, size, h)).map_err(|e| at(src, e))?;
    }
    if there.is_none() && !fresh {
        ctx.steps.push(Step::Created(dst.into()));
    }
    Ok(())
}

/// サーバーの中で移動する。同名のフォルダーがあれば中身を合わせる。
fn move_item(c: &mut Conn, src: &str, a: &Attrs, dst: &str, ctx: &mut Ctx) -> Res<()> {
    c.check_cancel()?;
    c.show_item(src);
    let moved = match c.lstat(dst).map_err(|e| at(dst, e))? {
        None => match c.rename_new(src, dst) {
            Ok(()) => {
                ctx.steps.push(Step::Moved { from: src.into(), to: dst.into() });
                return Ok(());
            }
            r => r,
        },
        Some(old) => {
            let both = a.is(S_IFDIR) && c.stat(dst).map_err(|e| at(dst, e))?.is(S_IFDIR);
            if both {
                ctx.irreversible = true;
                for (name, a, _) in c.list_raw(src, &AtomicBool::new(false)).map_err(|e| at(src, e))? {
                    move_item(c, &join(src, &name), &a, &join(dst, &name), ctx)?;
                }
                // スキップした項目が残っていれば消えない
                return match c.path_op(RMDIR, src) {
                    Err(e @ Error::Lost(_)) => Err(e),
                    _ => Ok(()),
                };
            }
            if a.is(S_IFDIR) || old.is(S_IFDIR) {
                return err(dst, "ファイルとフォルダーの名前が重なっているため、移動できません");
            }
            if !ctx.may_overwrite(dst, (a.size, a.modified_ft()), &old)? {
                return Ok(());
            }
            let prev = ctx.always.replace(Choice::Overwrite);
            let res = if c.posix_rename { c.rename_over(src, dst) } else { Err(Error::Server(4, String::new())) };
            let res = match res {
                Err(Error::Server(4, _)) => copy_item(c, src, a, dst, false, ctx).and_then(|_| delete_item(c, src, false)),
                r => r.map_err(|e| at(src, e)),
            };
            ctx.always = prev;
            return res;
        }
    };
    match moved {
        // 別のディスクへは名前の変更では移せないので、写し終えてから元を消す
        Err(Error::Server(4, _)) => {
            ctx.irreversible = true;
            copy_item(c, src, a, dst, false, ctx)?;
            delete_item(c, src, a.is(S_IFDIR))
        }
        r => r.map_err(|e| at(src, e)),
    }
}

/// 中身ごと消す。リンクはたどらず、リンクだけを消す。
fn delete_item(c: &mut Conn, path: &str, is_dir: bool) -> Res<()> {
    c.check_cancel()?;
    c.show_item(path);
    if !is_dir {
        return c.path_op(REMOVE, path).map_err(|e| at(path, e));
    }
    let mut files = Vec::new();
    for (name, a, _) in c.list_raw(path, &AtomicBool::new(false)).map_err(|e| at(path, e))? {
        let child = join(path, &name);
        if a.is(S_IFDIR) {
            delete_item(c, &child, true)?;
        } else {
            files.push(child);
        }
    }
    c.remove_many(&files)?;
    c.path_op(RMDIR, path).map_err(|e| at(path, e))
}

// ---------- 外から呼ぶ操作 ----------

fn run<T>(host: &str, ctx: &mut Ctx, f: impl FnOnce(&mut Conn, &mut Ctx) -> Res<T>) -> Result<T, String> {
    let progress = Arc::clone(&ctx.progress);
    with_conn_once(host, &progress, |c| f(c, ctx)).map_err(Error::message)
}

/// 送る合計サイズ。読めない項目は、送るときに知らせる。
fn local_size(path: &Path, cancel: &AtomicBool) -> u64 {
    if cancel.load(Ordering::Relaxed) {
        return 0;
    }
    match fs::metadata(path) {
        Ok(m) if m.is_dir() => fs::read_dir(path)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| !(e.file_type().is_ok_and(|t| t.is_symlink()) && e.path().is_dir()))
            .map(|e| local_size(&e.path(), cancel))
            .sum(),
        Ok(m) => m.len(),
        Err(_) => 0,
    }
}

/// PC のファイル・フォルダーを dest（サーバー上のフォルダー）へ送る。
pub fn upload(host: &str, files: &[String], dest: &str, ctx: &mut Ctx) -> Result<(), String> {
    let total = files.iter().map(|f| local_size(Path::new(f), &ctx.progress.cancel)).sum();
    ctx.progress.total.store(total, Ordering::Relaxed);
    run(host, ctx, |c, ctx| {
        let dest = resolve(c, dest)?;
        for f in files {
            let name = crate::winutil::file_name(f);
            if name.is_empty() || name.contains(':') {
                return Err(Error::Local(format!("{}\nドライブそのものは送れません", f)));
            }
            upload_item(c, Path::new(f), &join(&dest, name), false, ctx)?;
        }
        Ok(())
    })
}

/// 「名前 - コピー」「名前 - コピー (2)」の形の候補。
fn copy_name(name: &str, n: u32) -> String {
    let ext = crate::winutil::extension(name);
    let stem = &name[..name.len() - ext.len()];
    if n == 1 { format!("{} - コピー{}", stem, ext) } else { format!("{} - コピー ({}){}", stem, n, ext) }
}

/// サーバーの中でコピーまたは移動する。
pub fn transfer(host: &str, sources: &[String], dest: &str, is_move: bool, ctx: &mut Ctx) -> Result<(), String> {
    run(host, ctx, |c, ctx| {
        let dest = resolve(c, dest)?;
        let dest = c.realpath(&dest).map_err(|e| at(&dest, e))?;
        for src in sources {
            let (dir, name) = split_last(src);
            // リンクを通ると同じ場所が別のパスに見えるので、実際の場所で比べる
            let src = join(&c.realpath(dir).map_err(|e| at(dir, e))?, name);
            let Some(a) = c.lstat(&src).map_err(|e| at(&src, e))? else {
                return Err(at(&src, Error::Server(2, String::new())));
            };
            if a.is(S_IFDIR) && is_within(&dest, &src) {
                return err(&src, "フォルダーを、それ自身の中へは移動・コピーできません");
            }
            let mut dst = join(&dest, name);
            if dst == src {
                if is_move {
                    continue;
                }
                let mut n = 1;
                while c.lstat(&dst)?.is_some() {
                    dst = join(&dest, &copy_name(name, n));
                    n += 1;
                }
            }
            if is_move {
                move_item(c, &src, &a, &dst, ctx)?;
                // ごみ箱から取り出したら、元の場所の記録も要らなくなる
                if let Some(info) = info_path(&src)
                    && c.lstat(&src)?.is_none()
                {
                    ctx.irreversible = true;
                    remove_if_exists(c, &info)?;
                }
            } else {
                copy_item(c, &src, &a, &dst, false, ctx)?;
            }
        }
        Ok(())
    })
}

pub fn rename(host: &str, path: &str, new_name: &str, ctx: &mut Ctx) -> Result<(), String> {
    run(host, ctx, |c, ctx| {
        let to = join(split_last(path).0, new_name);
        if c.lstat(&to)?.is_some() {
            return err(&to, "同じ名前の項目が既にあります");
        }
        c.rename_new(path, &to).map_err(|e| at(path, e))?;
        ctx.steps.push(Step::Moved { from: path.into(), to });
        Ok(())
    })
}

/// 空のフォルダーかファイルを作る。
pub fn create(host: &str, path: &str, folder: bool, ctx: &mut Ctx) -> Result<(), String> {
    run(host, ctx, |c, ctx| {
        if c.lstat(path)?.is_some() {
            return err(path, "同じ名前の項目が既にあります");
        }
        if folder {
            c.mkdir(path, None).map_err(|e| at(path, e))?;
        } else {
            let h = c.open_write(path, O_CREAT | O_EXCL, None).map_err(|e| at(path, e))?;
            c.close_written(&h)?;
        }
        ctx.steps.push(Step::Created(path.into()));
        Ok(())
    })
}

/// ホームフォルダーと、それを含むフォルダーは消させない。
fn check_deletable(home: &str, path: &str) -> Res<()> {
    let odd = !path.starts_with('/') || path.split('/').any(|p| p == "..");
    if odd || is_within(home, path) { err(path, "ホームフォルダーを含むため、削除できません") } else { Ok(()) }
}

/// ごみ箱そのものと、それを含むフォルダーは捨てさせない。
fn check_trashable(root: &str, path: &str) -> Res<()> {
    if is_within(root, path) { err(path, "ごみ箱を含むフォルダーは削除できません") } else { Ok(()) }
}

/// 完全に消す。ごみ箱の中のものなら、元の場所の記録も消す。
pub fn delete_permanently(host: &str, paths: &[String], ctx: &mut Ctx) -> Result<(), String> {
    ctx.irreversible = true;
    run(host, ctx, |c, _| {
        let home = c.realpath(".")?;
        for path in paths {
            check_deletable(&home, path)?;
            let Some(a) = c.lstat(path).map_err(|e| at(path, e))? else { continue };
            delete_item(c, path, a.is(S_IFDIR))?;
            if let Some(info) = info_path(path) {
                remove_if_exists(c, &info)?;
            }
        }
        Ok(())
    })
}

fn remove_if_exists(c: &mut Conn, path: &str) -> Res<()> {
    match c.path_op(REMOVE, path) {
        Err(Error::Server(2, _)) => Ok(()),
        r => r.map_err(|e| at(path, e)),
    }
}

// ---------- ごみ箱 ----------

/// ごみ箱の一覧（files フォルダー）を表すパスか。
pub fn is_trash_view(path: &str) -> bool {
    is_remote(path) && path.trim_end_matches('/').ends_with("/.local/share/Trash/files")
}

/// ごみ箱の中のパスか。
pub fn in_trash(path: &str) -> bool {
    is_remote(path) && format!("{}/", path).contains("/.local/share/Trash/")
}

/// ごみ箱の中の項目 `…/Trash/files/名前` に対応する記録 `…/Trash/info/名前.trashinfo`。
fn info_path(path: &str) -> Option<String> {
    let (dir, name) = split_last(path);
    let root = dir.strip_suffix("/files").filter(|r| r.ends_with("/.local/share/Trash"))?;
    Some(format!("{}/info/{}.trashinfo", root, name))
}

/// ごみ箱のフォルダーを用意し、その場所を返す。
fn trash_root(c: &mut Conn) -> Res<String> {
    let home = c.realpath(".")?;
    let mut dir = home;
    for part in TRASH.split('/') {
        dir = join(&dir, part);
        ensure_dir(c, &dir)?;
    }
    for sub in ["files", "info"] {
        ensure_dir(c, &join(&dir, sub))?;
    }
    Ok(dir)
}

fn ensure_dir(c: &mut Conn, dir: &str) -> Res<()> {
    match c.stat(dir) {
        Ok(a) if a.is(S_IFDIR) => Ok(()),
        Ok(_) => err(dir, "ごみ箱の場所に、フォルダーではないものがあります"),
        Err(Error::Server(2, _)) => c.mkdir(dir, Some(0o700)).map_err(|e| at(dir, e)),
        Err(e) => Err(at(dir, e)),
    }
}

/// ごみ箱を開くためのパス（なければ作る）。
pub fn trash_folder(host: &str) -> Result<String, String> {
    let progress = Arc::new(Progress::default());
    with_conn_once(host, &progress, trash_root).map(|r| format!("{}{}/files", host, r)).map_err(Error::message)
}

/// ごみ箱へ移す。別のディスクにあるなどで移せなかったものを返す。
pub fn trash(host: &str, paths: &[String], ctx: &mut Ctx) -> Result<Vec<String>, String> {
    run(host, ctx, |c, ctx| {
        let root = trash_root(c)?;
        let mut left = Vec::new();
        for path in paths {
            c.check_cancel()?;
            c.show_item(path);
            match trash_one(c, &root, path) {
                Ok(to) => ctx.steps.push(Step::Trashed(to)),
                Err(Error::Server(4, _)) => left.push(path.clone()),
                Err(e) => return Err(at(path, e)),
            }
        }
        Ok(left)
    })
}

fn trash_one(c: &mut Conn, root: &str, path: &str) -> Res<String> {
    let (dir, name) = split_last(path);
    let real = join(&c.realpath(dir)?, name);
    check_trashable(root, &real)?;
    if c.lstat(&real)?.is_none() {
        return Err(Error::Server(2, String::new()));
    }
    let t = unsafe { GetLocalTime() };
    let info = format!(
        "[Trash Info]\nPath={}\nDeletionDate={:04}-{:02}-{:02}T{:02}:{:02}:{:02}\n",
        percent_encode(&real), t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    );
    let ext = crate::winutil::extension(name);
    let ext = if ext.len() > 40 { "" } else { ext };
    let stem = cut(&name[..name.len() - ext.len()], 180);
    for n in 1..10_000 {
        let name = if n == 1 { format!("{}{}", stem, ext) } else { format!("{}_{}{}", stem, n, ext) };
        let to = format!("{}/files/{}", root, name);
        let note = format!("{}/info/{}.trashinfo", root, name);
        // 記録ファイルを先に「新規作成」できた名前だけを使う（規格で決められた、名前が重ならないための手順）
        let handle = match c.open_write(&note, O_CREAT | O_EXCL, Some(0o600)) {
            Ok(h) => h,
            Err(e @ Error::Server(..)) => {
                if c.lstat(&note)?.is_some() {
                    continue;
                }
                return Err(Error::Local(format!("ごみ箱に記録できません: {}", e.message())));
            }
            Err(e) => return Err(e),
        };
        let written = c.write_from(&handle, &mut info.as_bytes());
        if matches!(written, Err(Error::Lost(_))) {
            return written.map(|_| to);
        }
        let closed = c.close_written(&handle);
        if let Err(e) = written.and(closed) {
            remove_if_exists(c, &note)?;
            return Err(Error::Local(format!("ごみ箱に記録できません: {}", e.message())));
        }
        if c.lstat(&to)?.is_some() {
            remove_if_exists(c, &note)?;
            continue;
        }
        if let Err(e) = c.rename_new(&real, &to) {
            if !matches!(e, Error::Lost(_)) {
                remove_if_exists(c, &note)?;
            }
            return Err(e);
        }
        return Ok(to);
    }
    Err(Error::Local("ごみ箱に同じ名前の項目が多すぎます".into()))
}

/// ごみ箱の中の項目を元の場所に戻し、戻した場所を返す。
fn restore_one(c: &mut Conn, path: &str) -> Res<String> {
    let note = info_path(path).ok_or_else(|| Error::Local("ごみ箱の中の項目ではありません".into()))?;
    let text = match read_small(c, &note) {
        Err(Error::Server(2, _)) => return Err(Error::Local("元の場所の記録がないため、戻せません。切り取りと貼り付けで取り出してください".into())),
        r => r?,
    };
    let to = original_path(&text).ok_or_else(|| Error::Local("元の場所の記録を読み取れません".into()))?;
    if c.lstat(&to)?.is_some() {
        return Err(Error::Local(format!("元の場所に同じ名前の項目があるため、戻しませんでした:\n{}", to)));
    }
    let mut missing = Vec::new();
    let mut dir = split_last(&to).0.to_string();
    while dir != "/" && c.lstat(&dir)?.is_none() {
        let up = split_last(&dir).0.to_string();
        missing.push(dir);
        dir = up;
    }
    for d in missing.iter().rev() {
        c.mkdir(d, None).map_err(|e| at(d, e))?;
    }
    c.rename_new(path, &to)?;
    remove_if_exists(c, &note)?;
    Ok(to)
}

/// .trashinfo の Path。絶対パスだけを受け付ける。
fn original_path(text: &str) -> Option<String> {
    let raw = text.lines().find_map(|l| l.strip_prefix("Path="))?;
    let path = percent_decode(raw.trim_end())?;
    let ok = path.starts_with('/') && path.len() > 1 && !path.contains('\0') && !path.split('/').any(|p| p == "..");
    ok.then_some(path)
}

fn read_small(c: &mut Conn, path: &str) -> Res<String> {
    let h = c.open_handle(OPEN, path)?;
    let res = c.call(READ, DATA, |b| {
        put_bytes(b, &h);
        b.extend_from_slice(&0u64.to_be_bytes());
        b.extend_from_slice(&CHUNK.to_be_bytes());
    });
    if let Err(e @ Error::Lost(_)) = res {
        return Err(e);
    }
    c.close_handle(&h)?;
    let p = res?;
    Body(&p[5..]).text()
}

/// ごみ箱の中の項目を元に戻す。戻した場所を返す。
pub fn restore(host: &str, paths: &[String], ctx: &mut Ctx) -> Result<Vec<String>, String> {
    run(host, ctx, |c, ctx| {
        let mut out = Vec::new();
        for path in paths {
            let to = restore_one(c, path).map_err(|e| at(path, e))?;
            ctx.irreversible = true;
            out.push(to);
        }
        Ok(out)
    })
}

/// ごみ箱の中のパス（最上位の項目）。
pub fn trash_items(host: &str) -> Result<Vec<String>, String> {
    let progress = Arc::new(Progress::default());
    with_conn_once(host, &progress, |c| {
        let dir = join(&trash_root(c)?, "files");
        Ok(c.list_raw(&dir, &AtomicBool::new(false))?.into_iter().map(|(name, ..)| join(&dir, &name)).collect())
    })
    .map_err(Error::message)
}

/// 行ったことを新しいものから順に元へ戻す。失敗したら、残りの記録も返す。
pub fn undo(host: &str, mut steps: Vec<Step>, ctx: &mut Ctx) -> Result<(), (Vec<Step>, String)> {
    let res = run(host, ctx, |c, _| {
        while let Some(step) = steps.last() {
            match step {
                Step::Created(path) => {
                    let root = trash_root(c)?;
                    match trash_one(c, &root, path) {
                        Err(Error::Server(4, _)) => return err(path, "ごみ箱へ移せないため、元に戻せません"),
                        r => r.map_err(|e| at(path, e))?,
                    };
                }
                Step::Moved { from, to } => {
                    if c.lstat(from)?.is_some() {
                        return err(from, "元の場所に同じ名前の項目があるため、戻しませんでした");
                    }
                    c.rename_new(to, from).map_err(|e| at(to, e))?;
                }
                Step::Trashed(path) => {
                    restore_one(c, path).map_err(|e| at(path, e))?;
                }
            }
            steps.pop();
        }
        Ok(())
    });
    res.map_err(|m| (steps, m))
}

pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

// ---------- 開いたファイルの送り返し ----------

/// 開いた時点のサーバー側の状態（サイズと更新日時）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Stamp(u64, u32);

pub enum SendBack {
    Done(Stamp),
    /// サーバー側が、開いた後に変わっている（消えていれば日時は 0）
    Changed(u64),
}

/// 1 ファイルを dest_dir へ取り出す。
pub fn fetch(host: &str, inner: &str, dest_dir: &str, progress: &Arc<Progress>) -> Result<(String, Stamp), String> {
    with_conn_once(host, progress, |c| {
        let a = c.stat(inner).map_err(|e| at(inner, e))?;
        if !a.is(S_IFREG) {
            return err(inner, "通常のファイルではないため開けません");
        }
        progress.total.store(a.size, Ordering::Relaxed);
        fs::create_dir_all(dest_dir).map_err(local)?;
        let to = combine_path(dest_dir, &local_name(split_last(inner).1));
        copy_file(c, inner, &a, &to, &mut 0)?;
        Ok((to, Stamp(a.size, a.mtime)))
    })
    .map_err(Error::message)
}

/// 編集したファイルをサーバーへ書き戻す。base と違っていれば、force でない限り書かない。
pub fn send_back(host: &str, inner: &str, local: &str, base: Stamp, force: bool, progress: &Arc<Progress>) -> Result<SendBack, String> {
    with_conn_once(host, progress, |c| {
        let now = match c.stat(inner) {
            Ok(a) => Some(a),
            Err(Error::Server(2, _)) => None,
            Err(e) => return Err(at(inner, e)),
        };
        if !force && now.map(|a| Stamp(a.size, a.mtime)) != Some(base) {
            return Ok(SendBack::Changed(now.map_or(0, |a| a.modified_ft())));
        }
        let mut file = File::open(local).map_err(|e| Error::Local(format!("PC のファイルを読めません: {}", e)))?;
        put_file(c, inner, now.is_some(), None, None, &mut |c, h| c.write_from(h, &mut file)).map_err(|e| at(inner, e))?;
        let a = c.stat(inner)?;
        Ok(SendBack::Done(Stamp(a.size, a.mtime)))
    })
    .map_err(Error::message)
}

#[cfg(test)]
pub mod fake_server;
#[cfg(test)]
mod tests;
