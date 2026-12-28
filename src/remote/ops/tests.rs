use super::*;

#[test]
fn trash_info_round_trip() {
    let p = "/home/me/報告 書%20 #1.txt";
    let text = format!("[Trash Info]\nPath={}\nDeletionDate=2026-12-28T10:00:00\n", percent_encode(p));
    assert!(text.is_ascii());
    assert_eq!(original_path(&text).as_deref(), Some(p));
    for bad in ["", "Path=relative", "Path=/", "Path=/a/../../etc/x", "Path=/a%00b", "Path=/a%zz", "Path=/a%"] {
        assert_eq!(original_path(bad), None, "{bad}");
    }
}

#[test]
fn trash_paths() {
    assert!(is_trash_view("ssh://dev/home/me/.local/share/Trash/files"));
    assert!(!is_trash_view("ssh://dev/home/me/.local/share/Trash/files/a"));
    assert!(in_trash("ssh://dev/home/me/.local/share/Trash/files/a"));
    assert!(!in_trash("ssh://dev/home/me/.local/share/Trash2"));
    assert_eq!(info_path("/h/.local/share/Trash/files/a.txt").as_deref(), Some("/h/.local/share/Trash/info/a.txt.trashinfo"));
    assert_eq!(info_path("/h/.local/share/Trash/files/a/b.txt"), None);
    assert_eq!(info_path("/h/files/a.txt"), None);
}

#[test]
fn protected_folders() {
    for bad in ["/home/me", "/home/me/", "/home", "/", "", "home/me/a", "/home/me/a/../../me"] {
        assert!(check_deletable("/home/me", bad).is_err(), "{bad}");
    }
    for ok in ["/home/me/a", "/home/me2", "/srv/x"] {
        assert!(check_deletable("/home/me", ok).is_ok(), "{ok}");
    }
    let root = "/home/me/.local/share/Trash";
    for bad in [root, "/home/me/.local", "/home/me", "/"] {
        assert!(check_trashable(root, bad).is_err(), "{bad}");
    }
    assert!(check_trashable(root, "/home/me/.config").is_ok());
}

#[test]
fn names() {
    assert_eq!(copy_name("a.txt", 1), "a - コピー.txt");
    assert_eq!(copy_name("a.txt", 2), "a - コピー (2).txt");
    assert!(is_within("/a/b", "/a") && is_within("/a", "/a") && is_within("/a", "/") && !is_within("/ab", "/a"));
    assert_eq!(cut("日本語", 7), "日本");
    assert!(valid_name("a:b*?.txt") && !valid_name("..") && !valid_name("a/b") && !valid_name(""));
    assert_eq!(split_last("/a"), ("/", "a"));
}

// ---------- メモリー上のサーバーを使うテスト ----------

/// テストごとに別のサーバーを使う。pc は PC 側の作業フォルダー。
struct Env {
    host: String,
    root: String,
    pc: String,
}

struct Out {
    steps: Vec<Step>,
    irreversible: bool,
    skipped: usize,
    asked: usize,
    attrs_lost: Vec<String>,
}

fn with_ctx<T>(answer: Choice, all: bool, f: impl FnOnce(&mut Ctx) -> T) -> (T, Out) {
    let mut asked = 0;
    let mut ask = |_: &Conflict| {
        asked += 1;
        (answer, all)
    };
    let mut ctx = Ctx::new(Default::default(), &mut ask);
    let r = f(&mut ctx);
    let (steps, irreversible, skipped, attrs_lost) = (std::mem::take(&mut ctx.steps), ctx.irreversible, ctx.skipped, std::mem::take(&mut ctx.attrs_lost));
    (r, Out { steps, irreversible, skipped, asked, attrs_lost })
}

/// 同名のものは無いはずの操作。
fn plain<T>(f: impl FnOnce(&mut Ctx) -> Result<T, String>) -> (T, Out) {
    let (r, o) = with_ctx(Choice::Cancel, false, f);
    assert_eq!(o.asked, 0);
    (r.unwrap(), o)
}

impl Env {
    fn new(name: &str) -> Self {
        let pc = std::env::temp_dir().join(format!("myfiler-ops-{}-{}", name, std::process::id()));
        fs::create_dir_all(&pc).unwrap();
        Env { host: format!("ssh://{}{}", fake_server::HOST, name), root: "/work".into(), pc: pc.to_string_lossy().into_owned() }
    }
    fn go<T>(&self, f: impl FnMut(&mut Conn) -> Res<T>) -> T {
        with_conn(&self.host, f).map_err(Error::message).unwrap()
    }
    fn at(&self, p: &str) -> String {
        join(&self.root, p)
    }
    fn local(&self, p: &str, data: &[u8]) -> String {
        let path = Path::new(&self.pc).join(p);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, data).unwrap();
        path.to_string_lossy().into_owned()
    }
    fn local_dir(&self, p: &str) -> String {
        Path::new(&self.pc).join(p).to_string_lossy().into_owned()
    }
    fn put(&self, files: &[String], dest: &str) {
        plain(|c| upload(&self.host, files, dest, c));
    }
    fn read(&self, p: &str) -> String {
        self.go(|c| read_small(c, &self.at(p)))
    }
    fn exists(&self, p: &str) -> bool {
        self.go(|c| c.lstat(&self.at(p))).is_some()
    }
    fn names(&self, p: &str) -> Vec<String> {
        let mut v: Vec<String> = self.go(|c| c.list_raw(&self.at(p), &AtomicBool::new(false))).into_iter().map(|x| x.0).collect();
        v.sort();
        v
    }
    fn chmod(&self, p: &str, mode: u32) {
        self.go(|c| {
            c.status(SETSTAT, |b| {
                put_bytes(b, self.at(p).as_bytes());
                put_attrs(b, Some(mode), None);
            })
        })
    }
    fn mode(&self, p: &str) -> u32 {
        self.go(|c| c.stat(&self.at(p))).mode & 0o7777
    }
    fn link(&self, target: &str, p: &str) {
        self.go(|c| {
            c.status(SYMLINK, |b| {
                put_bytes(b, target.as_bytes());
                put_bytes(b, self.at(p).as_bytes());
            })
        })
    }
    fn is_link(&self, p: &str) -> bool {
        self.go(|c| c.lstat(&self.at(p))).unwrap().is(S_IFLNK)
    }
    fn undo(&self, steps: Vec<Step>) -> Result<(), (Vec<Step>, String)> {
        with_ctx(Choice::Cancel, false, |c| undo(&self.host, steps, c)).0
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.pc);
    }
}

fn get(e: &Env, p: &str) -> Result<Downloaded, String> {
    download(&e.host, &[e.at(p)], &e.local_dir("back"), DOWNLOAD_MAX_BYTES, &Default::default())
}

fn upload_and_conflicts(name: &str) {
    let e = Env::new(name);
    let big: Vec<u8> = (0..5_000_000u32).map(|i| (i * 7 + i / 251) as u8).collect();
    e.local("d/大きい.bin", &big);
    e.local("d/sub/空.txt", b"");
    e.local("d/sub/a.txt", b"one");
    let d = [e.local_dir("d")];
    let (_, o) = plain(|c| upload(&e.host, &d, &e.root, c));
    assert!(matches!(&o.steps[..], [Step::Created { path, mark: Some(_) }] if *path == e.at("d")));
    assert_eq!(e.names("d"), ["sub", "大きい.bin"]);
    // 往復して同じ内容か
    let tops = get(&e, "d/大きい.bin").unwrap().tops;
    assert!(fs::read(&tops[0]).unwrap() == big);
    // 更新日時も保つ
    let secs = unix_secs(&fs::metadata(Path::new(&d[0]).join("sub/a.txt")).unwrap());
    assert_eq!(Some(e.go(|c| c.stat(&e.at("d/sub/a.txt"))).mtime), secs);

    // スキップと中止では変わらず、上書きでは権限を保つ
    e.local("d/sub/a.txt", b"two");
    let (r, o) = with_ctx(Choice::Skip, false, |c| upload(&e.host, &d, &e.root, c));
    r.unwrap();
    assert_eq!((o.asked, o.skipped, e.read("d/sub/a.txt").as_str()), (3, 3, "one"));
    assert_eq!(with_ctx(Choice::Cancel, false, |c| upload(&e.host, &d, &e.root, c)).0.unwrap_err(), CANCELLED);
    assert_eq!(e.read("d/sub/a.txt"), "one");
    e.chmod("d/sub/a.txt", 0o750);
    let (r, o) = with_ctx(Choice::Overwrite, true, |c| upload(&e.host, &d, &e.root, c));
    r.unwrap();
    assert_eq!((o.asked, o.irreversible, e.read("d/sub/a.txt").as_str()), (1, true, "two"));
    assert_eq!(e.mode("d/sub/a.txt"), 0o750);
    // 一時ファイルを残さない
    assert_eq!(e.names("d/sub"), ["a.txt", "空.txt"]);

    // リンクへの上書きは、リンクを残して中身を変える
    e.link("d/sub/a.txt", "link.txt");
    let l = [e.local("link.txt", b"three")];
    with_ctx(Choice::Overwrite, false, |c| upload(&e.host, &l, &e.root, c)).0.unwrap();
    assert_eq!(e.read("d/sub/a.txt"), "three");
    assert!(e.is_link("link.txt"));

    // 種類が違えば壊さず断る
    let f = [e.local("x/d", b"file")];
    assert!(with_ctx(Choice::Overwrite, true, |c| upload(&e.host, &f, &e.root, c)).0.unwrap_err().contains("フォルダーがある"));
    assert_eq!(e.names("d"), ["sub", "大きい.bin"]);
    // 書けないフォルダーには新しく置けないが、中の書けるファイルは上書きできる
    let f = [e.local("p.txt", b"p")];
    e.chmod("d/sub", 0o500);
    assert!(with_ctx(Choice::Cancel, false, |c| upload(&e.host, &f, &e.at("d/sub"), c)).0.unwrap_err().contains("権限"));
    let a = [e.local("a.txt", b"four")];
    with_ctx(Choice::Overwrite, false, |c| upload(&e.host, &a, &e.at("d/sub"), c)).0.unwrap();
    assert_eq!(e.read("d/sub/a.txt"), "four");

    // 中止したら何も残さない
    let progress = Arc::new(Progress::default());
    progress.cancel.store(true, Ordering::Relaxed);
    let mut ask = |_: &Conflict| (Choice::Cancel, false);
    assert_eq!(upload(&e.host, &f, &e.root, &mut Ctx::new(progress, &mut ask)).unwrap_err(), CANCELLED);
    assert_eq!(e.names(""), ["d", "link.txt"]);
}

#[test]
fn server_upload_and_conflicts() {
    upload_and_conflicts("up");
}

#[test]
fn server_upload_without_extensions() {
    upload_and_conflicts("up-old");
}

/// 途中で中止したら、書きかけを残さず、既にあるファイルも変えない。
#[test]
fn server_cancel_midway() {
    let e = Env::new("cancel");
    e.put(&[e.local("a/big.bin", b"old")], &e.root);
    let big = [e.local("b/big.bin", &vec![7u8; 8_000_000])];
    for name in ["big.bin", "new.bin"] {
        let progress = Arc::new(Progress::default());
        let p2 = Arc::clone(&progress);
        let mut sent = 0;
        let res = with_conn_once(&e.host, &progress, |c| {
            let data = fs::read(&big[0]).unwrap();
            let mut src = data.chunks(100_000).flat_map(|c| {
                sent += 1;
                if sent == 30 {
                    p2.cancel.store(true, Ordering::Relaxed);
                }
                c.iter().copied()
            });
            let mut reader = FromIter(&mut src);
            put_file(c, &e.at(name), &Put { overwrite: name == "big.bin", follow: true, ..Default::default() }, &mut |c, h| c.write_from(h, &mut reader)).map(|_| ())
        });
        assert_eq!(res.unwrap_err().message(), CANCELLED);
    }
    assert_eq!((e.names(""), e.read("big.bin").as_str()), (vec!["big.bin".to_string()], "old"));
}

struct FromIter<'a>(&'a mut dyn Iterator<Item = u8>);

impl Read for FromIter<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut n = 0;
        while n < buf.len()
            && let Some(b) = self.0.next()
        {
            buf[n] = b;
            n += 1;
        }
        Ok(n)
    }
}

fn move_copy_rename_undo(name: &str) {
    let e = Env::new(name);
    let a = e.local("a.txt", b"A");
    e.local("dir/in.txt", b"in");
    e.put(&[a, e.local_dir("dir")], &e.root);
    e.chmod("a.txt", 0o640);
    e.link("in.txt", "dir/ln");

    // 同じ場所へのコピーは別名になる。リンクと権限を保つ
    plain(|c| transfer(&e.host, &[e.at("a.txt")], &e.root, false, c));
    assert_eq!((e.read("a - コピー.txt").as_str(), e.mode("a - コピー.txt")), ("A", 0o640));
    let (_, o) = plain(|c| transfer(&e.host, &[e.at("dir")], &e.root, false, c));
    assert_eq!(e.names("dir - コピー"), ["in.txt", "ln"]);
    assert!(e.is_link("dir - コピー/ln"));
    // 元に戻すと、コピーしたものだけがごみ箱へ移る
    e.undo(o.steps).unwrap();
    assert!(!e.exists("dir - コピー") && e.exists("dir/in.txt"));

    // 自分の中へは移せない。リンクを通しても見破る
    e.link("dir", "alias");
    for (to, mv) in [("dir", true), ("dir", false), ("alias", true)] {
        assert!(with_ctx(Choice::Cancel, false, |c| transfer(&e.host, &[e.at("dir")], &e.at(to), mv, c)).0.unwrap_err().contains("それ自身"));
    }
    // 移動して元に戻す
    let (_, o) = plain(|c| transfer(&e.host, &[e.at("a.txt")], &e.at("dir"), true, c));
    assert!(!e.exists("a.txt") && e.exists("dir/a.txt"));
    e.undo(o.steps.clone()).unwrap();
    assert!(e.exists("a.txt") && !e.exists("dir/a.txt"));
    // もう一度は戻せず、記録は残る
    assert_eq!(e.undo(o.steps.clone()).unwrap_err().0, o.steps);

    // 同名があるときの移動
    e.put(&[e.local("y/a.txt", b"B")], &e.at("dir"));
    let (r, o) = with_ctx(Choice::Skip, false, |c| transfer(&e.host, &[e.at("a.txt")], &e.at("dir"), true, c));
    r.unwrap();
    assert_eq!((o.skipped, e.read("a.txt").as_str(), e.read("dir/a.txt").as_str()), (1, "A", "B"));
    with_ctx(Choice::Overwrite, false, |c| transfer(&e.host, &[e.at("a.txt")], &e.at("dir"), true, c)).0.unwrap();
    assert_eq!((e.exists("a.txt"), e.read("dir/a.txt").as_str()), (false, "A"));

    // フォルダーどうしは中身を合わせる。スキップした分は元に残る
    e.local("z/dir/new.txt", b"N");
    e.local("z/dir/in.txt", b"other");
    e.put(&[e.local_dir("z")], &e.root);
    with_ctx(Choice::Skip, false, |c| transfer(&e.host, &[e.at("z/dir")], &e.root, true, c)).0.unwrap();
    assert_eq!(e.names("dir"), ["a.txt", "in.txt", "ln", "new.txt"]);
    assert_eq!((e.names("z/dir"), e.read("dir/in.txt").as_str()), (vec!["in.txt".to_string()], "in"));

    // 名前の変更は上書きしない。大文字と小文字だけの変更はできる
    assert!(with_ctx(Choice::Cancel, false, |c| rename(&e.host, &e.at("dir/a.txt"), "in.txt", c)).0.unwrap_err().contains("既にあります"));
    plain(|c| rename(&e.host, &e.at("dir"), "DIR", c));
    assert_eq!(e.read("DIR/in.txt"), "in");
    plain(|c| create(&e.host, &e.at("新規.txt"), false, c));
    plain(|c| create(&e.host, &e.at("新規"), true, c));
    assert!(with_ctx(Choice::Cancel, false, |c| create(&e.host, &e.at("新規.txt"), false, c)).0.is_err());

    // 別のディスクへは、写してから元を消す
    let (_, o) = plain(|c| transfer(&e.host, &[e.at("DIR")], "/far", true, c));
    assert!(o.irreversible && !e.exists("DIR"));
    assert_eq!(e.go(|c| read_small(c, "/far/DIR/ln")), "in");
    // 別のディスクからはごみ箱へ移せない。消さずに残し、記録も残さない
    let far = vec!["/far/DIR".to_string()];
    let before = e.go(|c| c.list_raw(&format!("{}/{}/info", fake_server::HOME, TRASH), &AtomicBool::new(false))).len();
    let (left, o) = plain(|c| trash(&e.host, &far, c));
    assert_eq!((left, o.steps.len()), (far, 0));
    assert!(e.go(|c| c.lstat("/far/DIR/in.txt")).is_some());
    assert_eq!(e.go(|c| c.list_raw(&format!("{}/{}/info", fake_server::HOME, TRASH), &AtomicBool::new(false))).len(), before);
}

#[test]
fn server_move_copy_rename_undo() {
    move_copy_rename_undo("mv");
}

#[test]
fn server_move_without_extensions() {
    move_copy_rename_undo("mv-old");
}

/// 他人のファイルは、持ち主を変えないよう中身だけを書き換える。名前の変更はできる。
#[test]
fn server_other_owner() {
    let e = Env::new("owner");
    e.put(&[e.local("a.txt", b"old text")], &e.root);
    let host = split(&e.host).unwrap().0.strip_prefix(SCHEME).unwrap();
    fake_server::chown(host, "/work/a.txt", 0);
    e.local("a.txt", b"new");
    with_ctx(Choice::Overwrite, false, |c| upload(&e.host, &[e.local_dir("a.txt")], &e.root, c)).0.unwrap();
    assert_eq!((e.read("a.txt").as_str(), e.go(|c| c.stat("/work/a.txt")).uid), ("new", 0));
    plain(|c| rename(&e.host, "/work/a.txt", "b.txt", c));
    assert_eq!(e.names(""), ["b.txt"]);
}

#[test]
fn server_trash() {
    let e = Env::new("tr");
    let f = e.local("報告 1.txt", b"X");
    e.local("dir/in.txt", b"in");
    let files = [f, e.local_dir("dir")];
    let both = [e.at("報告 1.txt"), e.at("dir")];

    // 同じ名前を 2 回捨てても両方残り、Ctrl+Z で戻る
    e.put(&files, &e.root);
    let (left, first) = plain(|c| trash(&e.host, &both, c));
    assert!(left.is_empty() && e.names("").is_empty());
    e.put(&files, &e.root);
    let (_, second) = plain(|c| trash(&e.host, &both, c));
    assert!(first.steps != second.steps && second.steps.len() == 2);
    let paths: Vec<String> = first.steps.iter().map(|s| if let Step::Trashed(p) = s { p.clone() } else { panic!() }).collect();
    let note = e.go(|c| read_small(c, &info_path(&paths[0]).unwrap()));
    assert!(note.starts_with("[Trash Info]\nPath=/work/%E5%A0%B1%E5%91%8A%201.txt\nDeletionDate=20"), "{note}");
    e.undo(second.steps).unwrap();
    assert_eq!((e.read("報告 1.txt").as_str(), e.read("dir/in.txt").as_str()), ("X", "in"));

    // 元の場所に同名があれば戻さず、ごみ箱に残す
    assert!(with_ctx(Choice::Cancel, false, |c| restore(&e.host, &paths, c)).0.unwrap_err().contains("同じ名前"));
    assert!(paths.iter().all(|p| trash_items(&e.host).unwrap().contains(p)));
    // 元のフォルダーが無くなっていれば作って戻す
    let sub = [e.at("dir/in.txt")];
    let (_, o) = plain(|c| trash(&e.host, &sub, c));
    let Step::Trashed(t) = &o.steps[0] else { panic!() };
    plain(|c| delete_permanently(&e.host, &[e.at("dir")], c));
    assert_eq!(plain(|c| restore(&e.host, std::slice::from_ref(t), c)).0, sub);
    assert_eq!(e.read("dir/in.txt"), "in");

    // ごみ箱の中を完全に削除すると、記録も消える
    plain(|c| delete_permanently(&e.host, &paths, c));
    assert!(trash_items(&e.host).unwrap().is_empty());
    assert!(e.go(|c| c.list_raw(&format!("{}/{}/info", fake_server::HOME, TRASH), &AtomicBool::new(false))).is_empty());

    // ごみ箱から切り取りで取り出しても、記録は残らない
    let (_, o) = plain(|c| trash(&e.host, &[e.at("報告 1.txt")], c));
    let Step::Trashed(t) = &o.steps[0] else { panic!() };
    plain(|c| transfer(&e.host, std::slice::from_ref(t), &e.at("dir"), true, c));
    assert!(e.exists("dir/報告 1.txt") && e.go(|c| c.lstat(&info_path(t).unwrap())).is_none());

    // リンクを消しても、指す先は消えない
    e.link("dir", "ln");
    plain(|c| delete_permanently(&e.host, &[e.at("ln")], c));
    assert!(e.exists("dir/in.txt") && !e.exists("ln"));
}

#[test]
fn server_send_back() {
    let e = Env::new("ed");
    e.put(&[e.local("n.txt", b"v1")], &e.root);
    let p = Arc::new(Progress::default());
    let (local, stamp) = fetch(&e.host, &e.at("n.txt"), &e.local_dir("edit"), &p).unwrap();
    fs::write(&local, b"v2!").unwrap();
    let SendBack::Done(stamp) = send_back(&e.host, &e.at("n.txt"), &local, Some(stamp), &p).unwrap() else { panic!() };
    assert_eq!(e.read("n.txt"), "v2!");
    // 誰かがサーバー側を変えた
    with_ctx(Choice::Overwrite, false, |c| upload(&e.host, &[e.local("o/n.txt", b"other person")], &e.root, c)).0.unwrap();
    fs::write(&local, b"v3").unwrap();
    let again = |base| send_back(&e.host, &e.at("n.txt"), &local, base, &p).unwrap();
    let SendBack::Changed(Some(seen), t) = again(Some(stamp)) else { panic!() };
    assert!(t > 0);
    assert_eq!(e.read("n.txt"), "other person");
    // 上書きを承知した後にまた変わっていれば、もう一度確認する
    fake_server::write(e.name(), "/work/n.txt", b"one more", 1_800_000_000);
    let SendBack::Changed(seen2, _) = again(Some(seen)) else { panic!() };
    assert_eq!(e.read("n.txt"), "one more");
    assert!(matches!(again(seen2), SendBack::Done(_)));
    assert_eq!(e.read("n.txt"), "v3");
    // 消えていれば知らせ、承知のうえなら作り直す
    plain(|c| delete_permanently(&e.host, &[e.at("n.txt")], c));
    assert!(matches!(again(Some(stamp)), SendBack::Changed(None, 0)));
    let SendBack::Done(stamp) = again(None) else { panic!() };
    assert_eq!(e.read("n.txt"), "v3");

    // 送っている間に誰かが保存したら、置き換えずにやめる
    let opt = Put { overwrite: true, follow: true, expect: Some(stamp), ..Default::default() };
    let res = with_conn_once(&e.host, &p, |c| {
        put_file(c, "/work/n.txt", &opt, &mut |c, h| {
            fake_server::write(e.name(), "/work/n.txt", b"saved meanwhile", 1_800_000_001);
            c.write_from(h, &mut &b"mine"[..])
        })
    });
    assert_eq!(res.err().unwrap().message(), STALE);
    assert_eq!((e.read("n.txt").as_str(), e.names("").len()), ("saved meanwhile", 1));
}

impl Env {
    fn name(&self) -> &str {
        self.host.strip_prefix(SCHEME).unwrap()
    }
    fn owned_by_other(&self, p: &str) {
        fake_server::chown(self.name(), &self.at(p), 0);
    }
}

/// コピー元と同じファイルを指すリンクへの上書きで、唯一の中身を失わない。
fn links_to_source(name: &str) {
    let e = Env::new(name);
    e.put(&[e.local("a/x", b"only"), e.local("a/y", b"only y")], &e.root);
    plain(|c| create(&e.host, &e.at("b"), true, c));
    e.link("/work/x", "b/x");
    e.owned_by_other("x");
    let copy = |src: &str, dest: &str, mv| with_ctx(Choice::Overwrite, true, |c| transfer(&e.host, &[e.at(src)], dest, mv, c)).0;
    // リンクへ、指す先のファイルをコピー
    assert!(copy("x", "/work/b", false).unwrap_err().contains("同じファイル"));
    // リンクを、指す先のファイルの場所へコピー・移動
    assert!(copy("b/x", "/work", false).unwrap_err().contains("同じファイル"));
    assert!(copy("b/x", "/work", true).unwrap_err().contains("同じファイル"));
    assert_eq!((e.read("x").as_str(), e.is_link("b/x")), ("only", true));
    // 別のディスクにあるリンクへの移動は、リンクを実体で置き換える
    e.go(|c| c.status(SYMLINK, |b| { put_bytes(b, b"/work/y"); put_bytes(b, b"/far/y"); }));
    copy("y", "/far", true).unwrap();
    assert!(!e.exists("y"));
    assert_eq!(e.go(|c| read_small(c, "/far/y")), "only y");
    assert!(e.go(|c| c.lstat("/far/y")).unwrap().is(S_IFREG));

    // 行き先のフォルダーが、コピー元の中を指すリンク
    e.local("t/dir/in/f.txt", b"f");
    e.put(&[e.local_dir("t/dir")], &e.root);
    e.link("/work/dir/in", "b/dir");
    for mv in [false, true] {
        assert!(copy("dir", "/work/b", mv).unwrap_err().contains("それ自身"));
    }
    assert_eq!(e.names("dir/in"), ["f.txt"]);
}

#[test]
fn server_links_to_source() {
    links_to_source("same");
}

#[test]
fn server_links_to_source_without_extensions() {
    links_to_source("same-old");
}

/// 直接書き込むしかないファイルで失敗したら、不完全なことと、送った内容の場所を伝える。
#[test]
fn server_failed_write_in_place() {
    let e = Env::new("place");
    e.put(&[e.local("a.txt", b"old text")], &e.root);
    e.owned_by_other("a.txt");
    let new = [e.local("n/a.txt", b"new")];
    let send = || with_ctx(Choice::Overwrite, false, |c| upload(&e.host, &new, &e.root, c)).0;

    // 中止しても、書き始める前なら元のまま
    let progress = Arc::new(Progress::default());
    let opt = Put { overwrite: true, follow: true, ..Default::default() };
    let res = with_conn_once(&e.host, &progress, |c| {
        put_file(c, "/work/a.txt", &opt, &mut |c, _| {
            progress.cancel.store(true, Ordering::Relaxed);
            c.check_cancel()
        })
    });
    assert_eq!(res.err().unwrap().message(), CANCELLED);
    assert_eq!((e.read("a.txt").as_str(), e.names("").len()), ("old text", 1));

    // 送り終えた後の中止では、壊さないよう最後まで書く
    progress.cancel.store(false, Ordering::Relaxed);
    with_conn_once(&e.host, &progress, |c| {
        put_file(c, "/work/a.txt", &opt, &mut |c, h| {
            c.write_from(h, &mut &b"whole"[..])?;
            progress.cancel.store(true, Ordering::Relaxed);
            Ok(())
        })
    })
    .map_err(Error::message)
    .unwrap();
    assert_eq!((e.read("a.txt").as_str(), e.names("").len()), ("whole", 1));

    fake_server::set_full(e.name(), "/work/a.txt", true);
    let m = send().unwrap_err();
    assert!(m.contains(INCOMPLETE), "{m}");
    let kept: Vec<String> = e.names("").into_iter().filter(|n| n.ends_with(PART)).collect();
    assert!(kept.len() == 1 && m.contains(&kept[0]) && e.read(&kept[0]) == "new", "{m}");
    fake_server::set_full(e.name(), "/work/a.txt", false);
    send().unwrap();
    assert_eq!(e.read("a.txt"), "new");
}

/// ハードリンクのあるファイルは、置き換えずに中身を書き換える。
#[test]
fn hard_link_count() {
    assert_eq!(link_count(b"-rw-r--r--    2 me       me              1 Dec 28 10:00 a"), 2);
    assert_eq!(link_count("-rw-r--r--    1 日本 me 1 Dec 28 10:00 a".as_bytes()), 1);
    for odd in [&b""[..], b"long", b"-rw-r--r-- ? me me"] {
        assert_eq!(link_count(odd), 1);
    }
    let e = Env::new("hl");
    e.put(&[e.local("hard.txt", b"a"), e.local("soft.txt", b"a")], &e.root);
    let linked = |n: &str| e.go(|c| c.is_hard_linked(&e.at(n)));
    assert!(linked("hard.txt") && !linked("soft.txt"));
}

/// 別のディスクへの移動で、写した後に変わったもの・持ち主を保てないものは、元を消さない。
#[test]
fn server_move_across_disks_keeps_changes() {
    let e = Env::new("across");
    e.local("d/a.txt", b"a");
    e.local("d/sub/b.txt", b"b");
    e.put(&[e.local_dir("d")], &e.root);
    e.owned_by_other("d/a.txt");
    let mv = |src: &str| with_ctx(Choice::Cancel, false, |c| transfer(&e.host, &[e.at(src)], "/far", true, c));
    let (r, o) = mv("d");
    assert!(r.unwrap_err().contains("所有者"));
    assert_eq!((o.attrs_lost, e.names("d").len()), (vec!["/far/d/a.txt".to_string()], 2));

    e.put(&[e.local("c/one.txt", b"1"), e.local("c/two.txt", b"2")], &e.root);
    plain(|c| create(&e.host, &e.at("c"), true, c));
    plain(|c| transfer(&e.host, &[e.at("one.txt"), e.at("two.txt")], &e.at("c"), true, c));
    // 1 つ目を写した後に、誰かが書き足して、別のファイルも作る
    let mut copied = Copied::new();
    let mut ask = |_: &Conflict| (Choice::Cancel, false);
    let mut ctx = Ctx::new(Default::default(), &mut ask);
    e.go(|c| {
        let a = c.lstat("/work/c")?.unwrap();
        copy_item(c, "/work/c", &a, "/far/c", false, Some(&mut copied), &mut ctx)
    });
    fake_server::write(e.name(), "/work/c/one.txt", b"1 and more", 1_800_000_000);
    fake_server::write(e.name(), "/work/c/three.txt", b"3", 1_800_000_000);
    let left = e.go(|c| remove_copied(c, std::mem::take(&mut copied)));
    assert_eq!(left, ["/work/c/one.txt", "/work/c"]);
    assert_eq!(e.names("c"), ["one.txt", "three.txt"]);
}

/// 秘密のファイルは、書いている間もほかのユーザーに読ませない。
#[test]
fn server_private_while_copying() {
    let e = Env::new("priv");
    let mut modes = Vec::new();
    let opt = Put { mode: Some(0o640), ..Default::default() };
    e.go(|c| {
        put_file(c, "/work/key", &opt, &mut |c, h| {
            for (n, a, _) in c.list_raw("/work", &AtomicBool::new(false))? {
                modes.push((n.ends_with(PART), a.mode & 0o777));
            }
            c.write_from(h, &mut &b"secret"[..])
        })
    });
    assert_eq!(modes, [(true, 0o600)]);
    assert_eq!(e.mode("key"), 0o640);
}

/// リンクを通ったパスでも、ホームフォルダーは消させない。
#[test]
fn server_home_through_link() {
    let e = Env::new("home");
    e.link("/home", "alias");
    for p in ["/work/alias/me", "/home/me"] {
        assert!(with_ctx(Choice::Cancel, false, |c| delete_permanently(&e.host, &[p.into()], c)).0.unwrap_err().contains("ホームフォルダー"));
    }
    assert!(e.go(|c| c.lstat(fake_server::HOME)).is_some());
    // リンクそのものは消せる
    plain(|c| delete_permanently(&e.host, &[e.at("alias")], c));
    assert!(!e.exists("alias"));
}

/// 後から変わったものは、元に戻さない。
#[test]
fn server_undo_checks_changes() {
    let e = Env::new("undo");
    e.local("d/a.txt", b"a");
    let (_, o) = plain(|c| upload(&e.host, &[e.local("f.txt", b"f"), e.local_dir("d")], &e.root, c));
    assert_eq!(undo_risks(&o.steps), ["/work/d"]);
    fake_server::write(e.name(), "/work/f.txt", b"edited", 1_800_000_000);
    let (left, m) = e.undo(o.steps).unwrap_err();
    assert!(m.contains("後から変更") && left.len() == 1 && e.read("f.txt") == "edited" && !e.exists("d"));
}

/// サーバーから取り出して別のサーバーへ送っても、Windows で使えない名前と権限を保つ。省いたものは伝える。
#[test]
fn server_to_server() {
    let e = Env::new("from");
    e.put(&[e.local("n.txt", b"x")], &e.root);
    plain(|c| create(&e.host, &e.at("d"), true, c));
    for (n, m) in [("a:b.sh", 0o755), ("App.py", 0o644), ("app.py", 0o600)] {
        fake_server::write(e.name(), &e.at(&format!("d/{}", n)), n.as_bytes(), 1_700_000_000);
        e.chmod(&format!("d/{}", n), m);
    }
    e.chmod("d", 0o700);
    e.link("/home", "d/dirlink");
    e.link("/no/such", "d/broken");
    let got = get(&e, "d").unwrap();
    let mut omitted = got.omitted.clone();
    omitted.sort();
    assert_eq!(omitted, ["/work/d/broken", "/work/d/dirlink"]);
    let to = Env::new("dest");
    plain(|c| {
        c.origin = got.origin;
        upload(&to.host, &got.tops, &to.root, c)
    });
    assert_eq!(to.names("d"), ["App.py", "a:b.sh", "app.py"]);
    assert_eq!((to.read("d/app.py").as_str(), to.mode("d/a:b.sh"), to.mode("d/app.py"), to.mode("d")), ("app.py", 0o755, 0o600, 0o700));
    // 上限を超えたらやめる
    let small = download(&e.host, &[e.at("d")], &e.local_dir("small"), 5, &Default::default());
    assert_eq!(small.err().unwrap().lines().last(), Some(TOO_LARGE));
    assert_eq!(base_name(r"/a/foo\bar/"), r"foo\bar");
}
