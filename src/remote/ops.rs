//! SSH 接続先への書き込み（送信・移動・コピー・名前の変更・削除・ごみ箱）。
//! 削除は freedesktop.org の規格のごみ箱（~/.local/share/Trash）への移動で行うので、
//! Ubuntu のファイルアプリや trash-cli からも見える。
use super::*;
use windows::Win32::System::SystemInformation::GetLocalTime;

const TRASH: &str = ".local/share/Trash";
/// 送信中・コピー中の一時ファイルの目印。
const PART: &str = ".myfiler-part";
/// 既にあるファイルへの書き込みが途中で失敗したことを示す文。
pub const INCOMPLETE: &str = "サーバー上のファイルへの書き込みが途中で失敗し、内容が不完全になっています";
/// 送り返しを途中でやめた理由（画面には出さない）。
const STALE: &str = "stale";
const EDITING: &str = "editing";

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
    Created { path: String, mark: Option<Mark> },
    Moved { from: String, to: String, mark: Option<Mark> },
    /// ごみ箱の中のパス
    Trashed(String),
}

/// 操作直後の項目の状態。元に戻す前に、後から変わっていないか比べる。
#[derive(Clone, Copy, Debug)]
pub struct Mark(Attrs);

impl PartialEq for Mark {
    fn eq(&self, o: &Self) -> bool {
        let (a, b) = (&self.0, &o.0);
        // フォルダーの日時は中身を元に戻すだけでも変わるので、種類だけを比べる
        a.mode & S_IFMT == b.mode & S_IFMT && (a.is(S_IFDIR) || (a.size, a.mtime) == (b.size, b.mtime))
    }
}

impl Step {
    fn created(path: &str) -> Self {
        Step::Created { path: path.into(), mark: None }
    }
}

/// 元に戻すと、後から加わったものまで一緒にごみ箱へ移るおそれがある項目（フォルダーなど）。
pub fn undo_risks(steps: &[Step]) -> Vec<String> {
    steps
        .iter()
        .filter_map(|s| match s {
            Step::Created { path, mark } if mark.is_none_or(|m| m.0.is(S_IFDIR)) => Some(path.clone()),
            _ => None,
        })
        .collect()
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
    /// 権限や所有者を引き継げなかった項目
    pub attrs_lost: Vec<String>,
    /// PC に取り出したものを別のサーバーへ送るときの、元の名前と権限（キーは PC のパス）
    pub origin: HashMap<String, (String, u32)>,
}

impl<'a> Ctx<'a> {
    pub fn new(progress: Arc<Progress>, ask: &'a mut Ask<'a>) -> Self {
        Self { progress, ask, always: None, steps: Vec::new(), irreversible: false, skipped: 0, omitted: Vec::new(), attrs_lost: Vec::new(), origin: HashMap::new() }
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

    /// 一時ファイル temp を、既にある target と入れ替える。
    fn swap_in(&mut self, temp: &str, target: &str) -> Res<()> {
        if self.posix_rename {
            return self.rename_over(temp, target);
        }
        // 古いサーバーは上書きできないので、元のファイルをよけてから置く
        let aside = part_name(target);
        self.rename_new(target, &aside)?;
        match self.rename_new(temp, target) {
            Ok(()) => self.path_op(REMOVE, &aside),
            Err(Error::Lost(m)) => Err(Error::Lost(format!("{}\n\n元のファイルは、サーバーの次の場所に残っている可能性があります:\n{}", m, aside))),
            Err(e) => match self.rename_new(&aside, target) {
                Ok(()) => Err(e),
                Err(_) => Err(Error::Local(format!("{}\n\n元のファイルは、サーバーの次の場所にあります:\n{}", e.message(), aside))),
            },
        }
    }

    /// 別の名前（ハードリンク）でも使われているファイルか。SFTP の情報には無いので、一覧の説明文から読み取る。
    fn is_hard_linked(&mut self, path: &str) -> Res<bool> {
        let (dir, name) = split_last(path);
        if self.links.as_ref().is_none_or(|(d, _)| d != dir) {
            let mut found = HashSet::new();
            let res = self.read_dir(dir, &AtomicBool::new(false), &mut |name, long, a| {
                if a.is(S_IFREG) && link_count(long) > 1 {
                    found.insert(name);
                }
            });
            if let Err(e @ Error::Lost(_)) = res {
                return Err(e);
            }
            self.links = Some((dir.to_string(), found));
        }
        Ok(self.links.as_ref().is_some_and(|(_, found)| found.contains(name)))
    }

    /// リンクをたどると同じファイルになるか。たどれなければ別のものとみなす。
    fn same_file(&mut self, a: &str, b: &str) -> Res<bool> {
        let mut real = [None, None];
        for (out, p) in real.iter_mut().zip([a, b]) {
            *out = match self.realpath(p) {
                Err(e @ Error::Lost(_)) => return Err(e),
                r => r.ok(),
            };
        }
        Ok(real[0].is_some() && real[0] == real[1])
    }

    /// src の中身を dst のフォルダーに合わせてよいか。リンクを通って自分の中へ写すと終わらなくなる。
    fn check_merge(&mut self, src: &str, dst: &str) -> Res<()> {
        let (s, d) = (self.realpath(src)?, self.realpath(dst)?);
        if is_within(&d, &s) { err(src, INTO_ITSELF) } else { Ok(()) }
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
    put_all_attrs(b, None, mode, mtime);
}

fn put_all_attrs(b: &mut Vec<u8>, owner: Option<(u32, u32)>, mode: Option<u32>, mtime: Option<u32>) {
    let flags = if owner.is_some() { 2u32 } else { 0 } | if mode.is_some() { 4 } else { 0 } | if mtime.is_some() { 8 } else { 0 };
    b.extend_from_slice(&flags.to_be_bytes());
    if let Some((uid, gid)) = owner {
        b.extend_from_slice(&uid.to_be_bytes());
        b.extend_from_slice(&gid.to_be_bytes());
    }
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

/// put_file での置き方。
#[derive(Default)]
struct Put {
    overwrite: bool,
    /// dst がリンクなら、リンクを残して指す先の中身を書き換える（移動のときは、リンクそのものを置き換える）
    follow: bool,
    /// 新しく置くファイルの権限・日時・所有者
    mode: Option<u32>,
    mtime: Option<u32>,
    owner: Option<(u32, u32)>,
    /// 置き換える直前に、まだこの状態であることを確かめる
    expect: Option<Stamp>,
}

#[derive(Default)]
struct Placed {
    /// 置いた直後の情報
    attrs: Attrs,
    /// 権限か所有者を引き継げなかった
    attrs_lost: bool,
}

/// ファイルを一時名で書き終えてから dst に置く。途中で失敗しても、既にあるファイルは変わらない。
/// 置き換えると所有者やハードリンクが変わってしまう場合と、フォルダーに書けない場合は、
/// 一時ファイルに全部そろえてから、既にあるファイルへ書き写す。
fn put_file(c: &mut Conn, dst: &str, opt: &Put, fill: &mut dyn FnMut(&mut Conn, &[u8]) -> Res<()>) -> Res<Placed> {
    c.check_cancel()?;
    c.show_item(dst);
    let target = if opt.overwrite && opt.follow { c.realpath(dst)? } else { dst.to_string() };
    let old = if opt.overwrite && opt.follow { Some(c.stat(&target)?) } else { None };
    // 権限を合わせ終わるまで、ほかのユーザーに読ませない
    let mode = (opt.overwrite || opt.mode.is_some()).then_some(0o600);
    let mut temp = part_name(&target);
    let mut in_place = false;
    let handle = match c.open_write(&temp, O_CREAT | O_EXCL, mode) {
        Err(Error::Server(3, _)) if old.is_some() => {
            in_place = true;
            temp = part_name(&join(&c.realpath(".")?, split_last(&target).1));
            c.open_write(&temp, O_CREAT | O_EXCL, mode).map_err(|e| match e {
                Error::Lost(m) => Error::Lost(m),
                e => Error::Local(format!("一時ファイルを置ける場所がないため、書き込めません: {}", e.message())),
            })?
        }
        r => r?,
    };
    let mut open = true;
    let res = fill_and_place(c, &target, old, &temp, &handle, &mut open, in_place, opt, fill);
    let keep = match &res {
        Ok(_) | Err(Error::Lost(_)) => true,
        // 送った内容は、一時ファイルにしか残っていない
        Err(e) => matches!(e, Error::Local(m) if m.contains(INCOMPLETE)),
    };
    if open && !matches!(res, Err(Error::Lost(_))) {
        c.close_handle(&handle)?;
    }
    if !keep {
        let _ = c.path_op(REMOVE, &temp);
    }
    res
}

#[allow(clippy::too_many_arguments)]
fn fill_and_place(
    c: &mut Conn,
    target: &str,
    old: Option<Attrs>,
    temp: &str,
    handle: &[u8],
    open: &mut bool,
    mut in_place: bool,
    opt: &Put,
    fill: &mut dyn FnMut(&mut Conn, &[u8]) -> Res<()>,
) -> Res<Placed> {
    let mut placed = Placed::default();
    if let Some(old) = &old
        && !in_place
    {
        let a = c.stat(temp)?;
        in_place = (a.uid, a.gid) != (old.uid, old.gid) || c.is_hard_linked(target)?;
    }
    fill(c, handle)?;
    if !in_place {
        if let Some(owner) = opt.owner {
            let a = c.stat(temp)?;
            placed.attrs_lost |= !set_owner(c, temp, &a, owner)?;
        }
        let mode = old.map(|o| o.mode).or(opt.mode);
        if mode.is_some() || opt.mtime.is_some() {
            let set = c.status(FSETSTAT, |b| {
                put_bytes(b, handle);
                put_attrs(b, mode, opt.mtime);
            });
            match set {
                // 上書きのときは権限を変えたくないので中止する
                Err(e) if old.is_some() => return Err(e),
                r => placed.attrs_lost |= !settle_mode(c, temp, mode, r)?,
            }
        }
    }
    *open = false;
    c.close_written(handle)?;
    let staged = c.stat(temp)?;
    if let Some(want) = opt.expect {
        let now = match c.stat(target) {
            Err(Error::Server(2, _)) => None,
            r => Some(r?.stamp()),
        };
        if now != Some(want) {
            return Err(Error::Local(STALE.into()));
        }
    }
    if in_place {
        // 書き始めたら、中止すると壊れるので最後まで進める
        c.no_cancel = true;
        let res = write_in_place(c, target, temp, staged.size, opt.mtime);
        c.no_cancel = false;
        res?;
        placed.attrs = c.stat(target)?;
        c.path_op(REMOVE, temp)?;
    } else {
        placed.attrs = staged;
        if opt.overwrite { c.swap_in(temp, target)? } else { c.rename_new(temp, target)? }
    }
    Ok(placed)
}

/// 送り終えた一時ファイル temp の内容を、既にある target へ書き写す。
fn write_in_place(c: &mut Conn, target: &str, temp: &str, size: u64, mtime: Option<u32>) -> Res<()> {
    // ここで断られたときは、target は変わっていない
    let handle = c.open_write(target, O_TRUNC, None)?;
    let broken = |e: Error| {
        let text = |m: String| format!("{}。\n{}\n\n送った内容は、サーバーの次の場所に残っています:\n{}\n\n原因: {}", INCOMPLETE, target, temp, m);
        match e {
            Error::Lost(m) => Error::Lost(text(m)),
            e => Error::Local(text(e.message())),
        }
    };
    let res = c.copy_contents(temp, size, &handle);
    if matches!(res, Err(Error::Lost(_))) {
        return res.map_err(broken);
    }
    let closed = c.close_written(&handle);
    res.and(closed).map_err(broken)?;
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

/// 所有者を合わせる。できなければ false。
fn set_owner(c: &mut Conn, path: &str, now: &Attrs, owner: (u32, u32)) -> Res<bool> {
    if (now.uid, now.gid) == owner {
        return Ok(true);
    }
    match c.status(SETSTAT, |b| {
        put_bytes(b, path.as_bytes());
        put_all_attrs(b, Some(owner), None, None);
    }) {
        Err(Error::Server(..)) => Ok(false),
        r => r.map(|_| true),
    }
}

/// 権限の設定結果を確かめる。設定できないファイルシステムもあるので、読める人が増えていなければ続ける。
fn settle_mode(c: &mut Conn, path: &str, mode: Option<u32>, set: Res<()>) -> Res<bool> {
    match (set, mode) {
        (Err(Error::Server(..)), Some(mode)) => {
            if c.stat(path)?.mode & !mode & 0o077 != 0 {
                return err(path, "権限を設定できず、ほかのユーザーにも読めてしまうため中止しました");
            }
            Ok(false)
        }
        // 日時だけなら、設定できなくても困らない
        (Err(Error::Server(..)), None) => Ok(true),
        (r, _) => r.map(|_| true),
    }
}

/// `ls -l` 形式の説明文の 2 番目にある、ハードリンクの数。読み取れなければ 1。
fn link_count(long: &[u8]) -> u32 {
    std::str::from_utf8(long.get(..40.min(long.len())).unwrap_or_default().split(|b| !b.is_ascii()).next().unwrap_or_default())
        .ok()
        .and_then(|s| s.split_whitespace().nth(1)?.parse().ok())
        .unwrap_or(1)
}

fn unix_secs(md: &fs::Metadata) -> Option<u32> {
    md.modified().ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs().min(u32::MAX as u64) as u32)
}

fn filetime(secs: Option<u32>) -> u64 {
    Attrs { mtime: secs.unwrap_or(0), ..Default::default() }.modified_ft()
}

const INTO_ITSELF: &str = "フォルダーを、それ自身の中へは移動・コピーできません";

fn check_depth(path: &str) -> Res<()> {
    if path.len() > MAX_PATH_LEN { err(cut(path, 200), "パスが長すぎます") } else { Ok(()) }
}

/// PC の項目を dst として送る。fresh なら、今作ったフォルダーの中なので同名の確認は要らない。
fn upload_item(c: &mut Conn, src: &Path, dst: &str, fresh: bool, ctx: &mut Ctx) -> Res<()> {
    c.check_cancel()?;
    check_depth(dst)?;
    let read_err = |e: io::Error| Error::Local(format!("{}\nPC のファイルを読めません: {}", src.display(), e));
    let md = fs::metadata(src).map_err(read_err)?;
    // 別のサーバーから取り出したものなら、元の権限に合わせる
    let mode = src.to_str().and_then(|s| ctx.origin.get(s)).map(|o| o.1);
    let there = if fresh { None } else { c.lstat(dst).map_err(|e| at(dst, e))? };
    if md.is_dir() {
        let made = match there {
            Some(_) if c.stat(dst).map_err(|e| at(dst, e))?.is(S_IFDIR) => false,
            Some(_) => return err(dst, "同じ名前のファイルがあるため、フォルダーを作れません"),
            None => {
                c.mkdir(dst, mode.map(|_| 0o700)).map_err(|e| at(dst, e))?;
                if !fresh {
                    ctx.steps.push(Step::created(dst));
                }
                true
            }
        };
        for entry in fs::read_dir(src).map_err(read_err)? {
            let entry = entry.map_err(read_err)?;
            let path = entry.path();
            let file_name = entry.file_name();
            let is_link = entry.file_type().map_err(read_err)?.is_symlink();
            let name = path.to_str().and_then(|p| ctx.origin.get(p)).map(|o| o.0.clone()).or_else(|| file_name.to_str().map(str::to_string));
            match name {
                // フォルダーを指すリンクは、循環することがあるので送らない
                Some(n) if !(is_link && path.is_dir()) => upload_item(c, &path, &join(dst, &n), made, ctx)?,
                _ => ctx.omitted.push(path.display().to_string()),
            }
        }
        if made && mode.is_some() {
            finish_folder(c, dst, None, mode, None, ctx)?;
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
    let opt = Put { overwrite: there.is_some(), follow: true, mode: mode.map(|m| m & !0o6000), mtime, ..Default::default() };
    let placed = put_file(c, dst, &opt, &mut |c, h| c.write_from(h, &mut file)).map_err(|e| at(dst, e))?;
    if placed.attrs_lost {
        ctx.attrs_lost.push(dst.into());
    }
    if there.is_none() && !fresh {
        ctx.steps.push(Step::created(dst));
    }
    Ok(())
}

/// 作ったフォルダーの所有者・権限・日時を合わせる。書き込めない権限のこともあるので、中身を写し終えてから呼ぶ。
fn finish_folder(c: &mut Conn, dst: &str, owner: Option<(u32, u32)>, mode: Option<u32>, mtime: Option<u32>, ctx: &mut Ctx) -> Res<()> {
    let mut run = || -> Res<bool> {
        let mut ok = true;
        if let Some(owner) = owner {
            let a = c.stat(dst)?;
            ok &= set_owner(c, dst, &a, owner)?;
        }
        let set = c.status(SETSTAT, |b| {
            put_bytes(b, dst.as_bytes());
            put_attrs(b, mode, mtime);
        });
        Ok(ok & settle_mode(c, dst, mode, set)?)
    };
    if !run().map_err(|e| at(dst, e))? {
        ctx.attrs_lost.push(dst.into());
    }
    Ok(())
}

/// 別のディスクへの移動で写し終えた項目。中身を写してから元を消すまでの間に、変わっていないか比べる。
type Copied = Vec<(String, Attrs)>;

/// サーバー上の項目 src（情報は a）を dst へ写す。リンクはリンクのまま写す。
/// 移動のために写すときは moved に記録し、所有者も引き継ぐ。
fn copy_item(c: &mut Conn, src: &str, a: &Attrs, dst: &str, fresh: bool, mut moved: Option<&mut Copied>, ctx: &mut Ctx) -> Res<()> {
    c.check_cancel()?;
    check_depth(dst)?;
    let there = if fresh { None } else { c.lstat(dst).map_err(|e| at(dst, e))? };
    let owner = moved.is_some().then_some((a.uid, a.gid));
    if a.is(S_IFDIR) {
        let made = there.is_none();
        match there {
            Some(_) if c.stat(dst).map_err(|e| at(dst, e))?.is(S_IFDIR) => c.check_merge(src, dst)?,
            Some(_) => return err(dst, "同じ名前のファイルがあるため、フォルダーを作れません"),
            None => {
                c.mkdir(dst, Some(0o700)).map_err(|e| at(dst, e))?;
                if !fresh {
                    ctx.steps.push(Step::created(dst));
                }
            }
        }
        for (name, a, _) in c.list_raw(src, &AtomicBool::new(false)).map_err(|e| at(src, e))? {
            copy_item(c, &join(src, &name), &a, &join(dst, &name), made, moved.as_deref_mut(), ctx)?;
        }
        if made {
            finish_folder(c, dst, owner, Some(a.mode), Some(a.mtime), ctx)?;
        }
        if let Some(m) = moved {
            m.push((src.into(), *a));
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
        check_replace(c, src, a, dst, old, moved.is_some())?;
        if !ctx.may_overwrite(dst, (a.size, a.modified_ft()), old)? {
            return Ok(());
        }
    }
    if a.is(S_IFLNK) {
        copy_link(c, src, dst, there.is_some()).map_err(|e| at(dst, e))?;
    } else {
        let (size, moving) = (a.size, moved.is_some());
        // 持ち主が変わるコピーで、特別な権限（setuid など）まで広げない
        let mode = if moving { a.mode } else { a.mode & !0o6000 };
        let opt = Put { overwrite: there.is_some(), follow: !moving, mode: Some(mode), mtime: Some(a.mtime), owner, expect: None };
        let placed = put_file(c, dst, &opt, &mut |c, h| c.copy_contents(src, size, h)).map_err(|e| at(src, e))?;
        if placed.attrs_lost {
            ctx.attrs_lost.push(dst.into());
        }
    }
    if let Some(m) = moved {
        m.push((src.into(), *a));
    }
    if there.is_none() && !fresh {
        ctx.steps.push(Step::created(dst));
    }
    Ok(())
}

/// リンクを写す。既にあるものは、新しいリンクを作り終えてから入れ替える。
fn copy_link(c: &mut Conn, src: &str, dst: &str, overwrite: bool) -> Res<()> {
    let p = c.call(READLINK, NAME, |b| put_bytes(b, src.as_bytes()))?;
    let mut body = Body(&p[5..]);
    body.u32()?;
    let to = body.bytes()?.to_vec();
    let made = if overwrite { part_name(dst) } else { dst.to_string() };
    // OpenSSH は規格と逆に、指す先・リンクの順で受け取る
    c.status(SYMLINK, |b| {
        put_bytes(b, &to);
        put_bytes(b, made.as_bytes());
    })?;
    if overwrite && let Err(e) = c.swap_in(&made, dst) {
        if !matches!(e, Error::Lost(_)) {
            let _ = c.path_op(REMOVE, &made);
        }
        return Err(e);
    }
    Ok(())
}

/// 上書きすると唯一の中身を失う組み合わせ（一方が他方を指すリンク）を断る。
fn check_replace(c: &mut Conn, src: &str, a: &Attrs, dst: &str, old: &Attrs, moving: bool) -> Res<()> {
    // 移動でリンクそのものを置き換えるだけなら、中身は残る
    let harmless = moving && a.is(S_IFREG) && old.is(S_IFLNK);
    if !harmless && c.same_file(src, dst)? {
        return err(dst, "コピー元と同じファイルを指しているため、上書きできません");
    }
    Ok(())
}

/// サーバーの中で移動する。同名のフォルダーがあれば中身を合わせる。
fn move_item(c: &mut Conn, src: &str, a: &Attrs, dst: &str, ctx: &mut Ctx) -> Res<()> {
    c.check_cancel()?;
    check_depth(dst)?;
    c.show_item(src);
    let Some(old) = c.lstat(dst).map_err(|e| at(dst, e))? else {
        return match c.rename_new(src, dst) {
            Ok(()) => {
                ctx.steps.push(Step::Moved { from: src.into(), to: dst.into(), mark: None });
                Ok(())
            }
            // 別のディスクへは名前の変更では移せない
            Err(Error::Server(4, _)) => move_by_copy(c, src, a, dst, ctx),
            r => r.map_err(|e| at(src, e)),
        };
    };
    if a.is(S_IFDIR) && c.stat(dst).map_err(|e| at(dst, e))?.is(S_IFDIR) {
        c.check_merge(src, dst)?;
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
    check_replace(c, src, a, dst, &old, true)?;
    if !ctx.may_overwrite(dst, (a.size, a.modified_ft()), &old)? {
        return Ok(());
    }
    match c.swap_in(src, dst) {
        Err(Error::Server(4, _)) => {
            let prev = ctx.always.replace(Choice::Overwrite);
            let res = move_by_copy(c, src, a, dst, ctx);
            ctx.always = prev;
            res
        }
        r => r.map_err(|e| at(src, e)),
    }
}

/// 写し終えてから元を消す。写せていないもの・途中で変わったものは消さない。
fn move_by_copy(c: &mut Conn, src: &str, a: &Attrs, dst: &str, ctx: &mut Ctx) -> Res<()> {
    ctx.irreversible = true;
    let lost_before = ctx.attrs_lost.len();
    let mut copied = Copied::new();
    copy_item(c, src, a, dst, false, Some(&mut copied), ctx)?;
    if ctx.attrs_lost.len() > lost_before {
        return err(src, "写しましたが、所有者か権限を引き継げなかったため、元の項目を残しました");
    }
    match remove_copied(c, copied)?.first() {
        Some(first) => err(first, "移動している間に中身が変わったため、元の項目を残しました"),
        None => Ok(()),
    }
}

/// 写し終えた項目を消す。写した後に変わったものは消さずに返す。
fn remove_copied(c: &mut Conn, copied: Copied) -> Res<Vec<String>> {
    let mut kept = Vec::new();
    let (dirs, files): (Copied, Copied) = copied.into_iter().partition(|(_, a)| a.is(S_IFDIR));
    for group in files.chunks(WINDOW) {
        c.check_cancel()?;
        let paths: Vec<String> = group.iter().map(|(p, _)| p.clone()).collect();
        let now = c.stat_many(LSTAT, &paths)?;
        let (same, changed): (Vec<_>, Vec<_>) = group.iter().zip(now).partition(|((_, a), now)| now.is_some_and(|n| Mark(n) == Mark(*a)));
        c.remove_many(&same.into_iter().map(|((p, _), _)| p.clone()).collect::<Vec<_>>())?;
        kept.extend(changed.into_iter().map(|((p, _), _)| p.clone()));
    }
    // 中のフォルダーが先に並んでいる。後から増えたものがあれば、消えずに残る
    for (p, _) in dirs {
        match c.path_op(RMDIR, &p) {
            Ok(()) => {}
            Err(e @ Error::Lost(_)) => return Err(e),
            Err(_) => kept.push(p),
        }
    }
    Ok(kept)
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
    with_conn_once(host, &progress, |c| {
        let res = f(c, ctx);
        if !matches!(res, Err(Error::Lost(_))) {
            // 失敗しても元に戻すときに確認するだけなので、結果は変えない
            let _ = mark_steps(c, &mut ctx.steps);
        }
        res
    })
    .map_err(Error::message)
}

/// 行ったことの記録に、終わった時点の状態を書き加える。
fn mark_steps(c: &mut Conn, steps: &mut [Step]) -> Res<()> {
    let mut todo: Vec<(&mut Option<Mark>, String)> = steps
        .iter_mut()
        .filter_map(|s| match s {
            Step::Created { path, mark } | Step::Moved { to: path, mark, .. } if mark.is_none() => Some((mark, path.clone())),
            _ => None,
        })
        .collect();
    let paths: Vec<String> = todo.iter().map(|(_, p)| p.clone()).collect();
    for ((mark, _), a) in todo.iter_mut().zip(c.stat_many(LSTAT, &paths)?) {
        **mark = a.map(Mark);
    }
    Ok(())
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
            let name = match ctx.origin.get(f) {
                Some((name, _)) => name.clone(),
                None => crate::winutil::file_name(f).to_string(),
            };
            if name.is_empty() || (name.contains(':') && !ctx.origin.contains_key(f)) {
                return Err(Error::Local(format!("{}\nドライブそのものは送れません", f)));
            }
            upload_item(c, Path::new(f), &join(&dest, &name), false, ctx)?;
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
                return err(&src, INTO_ITSELF);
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
                copy_item(c, &src, &a, &dst, false, None, ctx)?;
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
        ctx.steps.push(Step::Moved { from: path.into(), to, mark: None });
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
        ctx.steps.push(Step::created(path));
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
            // リンクを通ると同じ場所が別のパスに見えるので、実際の場所で確かめてから消す
            check_deletable(&home, path)?;
            let (dir, name) = split_last(path);
            let real = join(&c.realpath(dir).map_err(|e| at(dir, e))?, name);
            check_deletable(&home, &real)?;
            let Some(a) = c.lstat(&real).map_err(|e| at(path, e))? else { continue };
            delete_item(c, &real, a.is(S_IFDIR))?;
            if let Some(info) = info_path(&real) {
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
                Step::Created { path, mark } => {
                    check_unchanged(c, path, mark)?;
                    let root = trash_root(c)?;
                    match trash_one(c, &root, path) {
                        Err(Error::Server(4, _)) => return err(path, "ごみ箱へ移せないため、元に戻せません"),
                        r => r.map_err(|e| at(path, e))?,
                    };
                }
                Step::Moved { from, to, mark } => {
                    check_unchanged(c, to, mark)?;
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

fn check_unchanged(c: &mut Conn, path: &str, mark: &Option<Mark>) -> Res<()> {
    let Some(mark) = mark else { return Ok(()) };
    match c.lstat(path)? {
        Some(now) if Mark(now) != *mark => err(path, "後から変更されているため、元に戻しませんでした"),
        _ => Ok(()),
    }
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

impl Attrs {
    fn stamp(&self) -> Stamp {
        Stamp(self.size, self.mtime)
    }
}

pub enum SendBack {
    Done(Stamp),
    /// サーバー側が、開いた後に変わっている（今の状態と日時。消えていれば None と 0）
    Changed(Option<Stamp>, u64),
    /// 送っている間に PC のファイルが保存されたので、サーバー側は変えずにやめた
    Editing,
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
        copy_file(c, inner, &a, &to, &mut DOWNLOAD_MAX_BYTES.clone())?;
        Ok((to, a.stamp()))
    })
    .map_err(Error::message)
}

/// 編集したファイルをサーバーへ書き戻す。サーバー側が base（None なら無いこと）と違っていれば書かない。
pub fn send_back(host: &str, inner: &str, local: &str, base: Option<Stamp>, progress: &Arc<Progress>) -> Result<SendBack, String> {
    let changed = |now: Option<Attrs>| Ok(SendBack::Changed(now.map(|a| a.stamp()), now.map_or(0, |a| a.modified_ft())));
    with_conn_once(host, progress, |c| {
        let now = stat_opt(c, inner)?;
        if now.map(|a| a.stamp()) != base {
            return changed(now);
        }
        let read_err = |e: io::Error| Error::Local(format!("PC のファイルを読めません: {}", e));
        let look = || fs::metadata(local).and_then(|m| Ok((m.modified()?, m.len())));
        let before = look().map_err(read_err)?;
        let mut file = File::open(local).map_err(read_err)?;
        let opt = Put { overwrite: now.is_some(), follow: true, expect: base, ..Default::default() };
        let sent = put_file(c, inner, &opt, &mut |c, h| {
            c.write_from(h, &mut file)?;
            // 保存の途中の内容で置き換えない
            if look().ok() == Some(before) { Ok(()) } else { Err(Error::Local(EDITING.into())) }
        });
        match sent {
            Ok(p) => Ok(SendBack::Done(p.attrs.stamp())),
            Err(Error::Local(m)) if m == EDITING => Ok(SendBack::Editing),
            Err(Error::Local(m)) if m == STALE => changed(stat_opt(c, inner)?),
            // 作り直そうとしたら、送っている間に誰かが作っていた
            Err(Error::Server(code, m)) if now.is_none() => match stat_opt(c, inner)? {
                Some(a) => changed(Some(a)),
                None => Err(at(inner, Error::Server(code, m))),
            },
            Err(e) => Err(at(inner, e)),
        }
    })
    .map_err(Error::message)
}

fn stat_opt(c: &mut Conn, path: &str) -> Res<Option<Attrs>> {
    match c.stat(path) {
        Err(Error::Server(2, _)) => Ok(None),
        r => r.map(Some).map_err(|e| at(path, e)),
    }
}

#[cfg(test)]
pub mod fake_server;
#[cfg(test)]
mod tests;
