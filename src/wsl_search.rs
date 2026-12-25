//! \\wsl.localhost\... の中の検索を、WSL の中の find / grep に任せる。
//! Windows 側から 1 フォルダーずつ問い合わせる（9P）と数万フォルダーで数十秒かかるため。
//! Linux 側では「一致し得る候補」を広めに拾い、最終判定は呼び出し側の Matcher で行う。
use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use crate::external_apps::{try_parse_wsl_path, wsl_exe_path};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// 起動しておいた sh を使わずに置いておく時間
const WARM_TTL: Duration = Duration::from_secs(60);
const END_MARK: &[u8] = b"END";

/// 検索欄に入ったときに起動しておく sh（wsl.exe の起動に毎回 0.7 秒ほどかかるため）。
struct Warm {
    distro: String,
    child: Child,
    born: Instant,
}

static WARM: Mutex<Option<Warm>> = Mutex::new(None);

fn spawn_shell(distro: &str) -> Option<Child> {
    Command::new(wsl_exe_path())
        .args(["-d", distro, "--exec", "sh", "-s"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

/// root が WSL の中なら、次の検索のために sh を起動しておく。UI スレッドから呼んでよい。
pub fn prewarm(root: &str) {
    let Some((distro, _)) = try_parse_wsl_path(root) else { return };
    std::thread::spawn(move || {
        {
            let mut slot = WARM.lock().unwrap();
            if let Some(w) = slot.as_mut().filter(|w| w.distro == distro) {
                if matches!(w.child.try_wait(), Ok(None)) {
                    w.born = Instant::now();
                    return;
                }
            }
            let Some(child) = spawn_shell(&distro) else { return };
            // 前の sh は標準入力が閉じて終わる
            *slot = Some(Warm { distro, child, born: Instant::now() });
        }
        loop {
            std::thread::sleep(Duration::from_secs(5));
            let mut slot = WARM.lock().unwrap();
            match slot.as_ref() {
                Some(w) if w.born.elapsed() < WARM_TTL => {}
                _ => {
                    *slot = None;
                    return;
                }
            }
        }
    });
}

fn take_shell(distro: &str) -> Option<Child> {
    let warm = WARM.lock().unwrap().take_if(|w| w.distro == distro);
    if let Some(mut w) = warm {
        if matches!(w.child.try_wait(), Ok(None)) {
            return Some(w.child);
        }
    }
    spawn_shell(distro)
}

/// Linux 側で候補を絞る条件。
pub enum Prefilter {
    /// find の条件式（空なら全項目）
    Names(String),
    /// 中身を grep -P で絞る。None なら空でない全ファイル。
    Contents { pattern: Option<String>, max_bytes: u64 },
}

/// 見つかった候補 1 件。
pub struct Item {
    pub is_dir: bool,
    pub size: u64,
    pub modified_ft: u64,
    /// root からの Windows 形式の相対フォルダー（直下なら空）
    pub rel_dir: String,
    pub name: String,
}

pub enum End {
    Complete,
    /// 途中で WSL との接続が切れた
    Interrupted,
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Windows で使えない文字は、\\wsl.localhost では U+F000 台に置き換わって見える。
fn to_windows_name(s: &str) -> String {
    s.chars()
        .map(|c| if (c as u32) < 0x20 || r#"\:*?"<>|"#.contains(c) { char::from_u32(0xF000 + c as u32).unwrap() } else { c })
        .collect()
}

fn to_linux_path(s: &str) -> String {
    s.chars()
        .map(|c| match c as u32 {
            u @ 0xF001..=0xF07F => {
                let o = char::from_u32(u - 0xF000).unwrap();
                if u < 0xF020 || r#"\:*?"<>|"#.contains(o) { o } else { c }
            }
            _ => c,
        })
        .collect()
}

/// 名前検索の条件を find の式にする。ASCII 以外を含む名前は常に候補に残し、正確な判定は後で行う。
pub fn name_expr<'a>(terms: impl Iterator<Item = &'a str>) -> String {
    const NON_ASCII: &str = "-name '*[! -~]*'";
    let mut out = String::new();
    for term in terms {
        if !out.is_empty() {
            out.push(' ');
        }
        if !term.is_ascii() {
            out.push_str(NON_ASCII);
            continue;
        }
        let glob: String = term.chars().flat_map(|c| r"\[]".contains(c).then_some('\\').into_iter().chain(Some(c))).collect();
        let glob = if term.contains(['*', '?']) { glob } else { format!("*{}*", glob) };
        out.push_str(&format!(r"\( -iname {} -o {} \)", sh_quote(&glob), NON_ASCII));
    }
    out
}

/// search.rs の grep_file と同じ基準で、テキストと .gz の名前だけを通す perl。
const TEXT_ONLY: &str = r#"for (@ARGV) { print "$_\0" if open(F, "<", $_) && sysread(F, $b, 8192)
&& (index($b, "\0") < 0 || $b =~ /^(?:\xff\xfe|\xfe\xff)/ || (/\.gz$/i && $b =~ /^\x1f\x8b/)) }"#;

/// 引数の .gz のうち、展開した中身が $PAT に一致するものの名前を出す。
const GREP_GZ: &str = r#"for f do
gzip -dc <"$f" | head -c 268435456 | grep -qaP -e "$PAT" && printf '%s\0' "$f"
done"#;

/// 走査のスクリプト。使えない道具があるときは END を出さずに終わる（呼び出し側が通常の走査に戻す）。
/// - 名前と日時だけなら、浅い 4 階層を 1 つの find で、その下のフォルダーを束ねて並列の find で調べる。
/// - 中身も調べるときは、重いフォルダーに偏らないようファイルを束ねて並列に調べる。展開が要る .gz は別に細かく分ける。
fn script(linux_root: &str, pre: &Prefilter) -> String {
    // 1 件ごとに 1 回で書き出す（4096 バイト以下なら並列でも混ざらない）
    const PRINT: &str = r"-printf '%y\t%s\t%T@\t%p\0\n'";
    // Windows のドライブと仮想的なファイルシステムには入らない
    const PRUNE: &str =
        r"-type d \( -fstype 9p -o -fstype drvfs -o -fstype virtiofs -o -fstype proc -o -fstype sysfs \) -prune -o";
    let files = |max: &u64| format!("-xtype f -size +0 -size -{}c", max + 1);
    let by_folder = |cond: String| {
        let job = format!("exec stdbuf -oL find \"$@\" -mindepth 1 $DEPTH {PRUNE} {cond} {PRINT}");
        format!(
            r#"export JOB={}
DEPTH='-maxdepth 4' sh -c "$JOB" x .
export DEPTH=
find . -maxdepth 4 {PRUNE} -type d -path './*/*/*/*' -print0 | xargs -0 -r -n 16 -P "$P" sh -c "$JOB" x"#,
            sh_quote(&job)
        )
    };
    let work = match pre {
        Prefilter::Names(expr) => by_folder(expr.clone()),
        Prefilter::Contents { pattern: None, max_bytes } => by_folder(files(max_bytes)),
        Prefilter::Contents { pattern: Some(p), max_bytes } => {
            // バイナリは先頭 8KB だけ見て外し、中身が一致した名前を find に戻してサイズと日時を付ける
            let job = |grep: &str| {
                sh_quote(&format!(
                    "if command -v perl >/dev/null; then perl -e {} -- \"$@\"; else printf '%s\\0' \"$@\"; fi \
| xargs -0 -r {grep} | xargs -0 -r sh -c {} x",
                    sh_quote(TEXT_ONLY),
                    sh_quote(&format!("exec stdbuf -oL find \"$@\" -maxdepth 0 {PRINT}")),
                ))
            };
            format!(
                r#"export PAT={pat}
find . -mindepth 1 {PRUNE} {files} ! -iname '*.gz' -print0 | xargs -0 -r -n 256 -P "$P" sh -c {text} x &
a=$!
find . -mindepth 1 {PRUNE} {files} -iname '*.gz' -print0 | xargs -0 -r -n 2 -P "$P" sh -c {gz} x &
wait $a $!"#,
                pat = sh_quote(p),
                files = files(max_bytes),
                text = job("grep -lZaP -e \"$PAT\" --"),
                gz = job(&format!("sh -c {} x", sh_quote(GREP_GZ))),
            )
        }
    };
    format!(
        r#"exec 3<&0
export LC_ALL=C
( cat >/dev/null; kill 0 ) <&3 &
cd -- {root} && find . -maxdepth 0 -printf '' && stdbuf -oL true && echo a | grep -qaP a || kill 0
P=$(nproc || echo 4)
{{
{work}
}} </dev/null
printf 'END\0\n'
kill 0
"#,
        root = sh_quote(linux_root),
    )
}

fn parse(rec: &[u8]) -> Option<Item> {
    let mut f = rec.splitn(4, |&b| b == b'\t');
    let kind = f.next()?;
    let size = std::str::from_utf8(f.next()?).ok()?.parse().ok()?;
    let time = std::str::from_utf8(f.next()?).ok()?;
    let path = String::from_utf8_lossy(f.next()?);
    let path = path.strip_prefix("./")?;
    let (sec, frac) = time.split_once('.').unwrap_or((time, ""));
    // 100ns 未満は切り上げ（\\wsl.localhost が返す日時と同じ）
    let up = frac.bytes().skip(7).any(|b| b != b'0') as i64;
    let ticks = format!("{:0<7.7}", frac).parse::<i64>().ok()? + up;
    let ft = (sec.parse::<i64>().ok()? + 11_644_473_600) * 10_000_000 + ticks;
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    Some(Item {
        is_dir: kind == b"d",
        size,
        modified_ft: ft.max(0) as u64,
        rel_dir: dir.split('/').map(to_windows_name).collect::<Vec<_>>().join("\\"),
        name: to_windows_name(name),
    })
}

/// root 以下の候補を on_item に渡す。WSL の中の道具が使えないときは None（1 件も渡していない）。
/// on_item が false を返すか cancel が立つと、Linux 側の走査も止める。
pub fn search(root: &str, pre: &Prefilter, cancel: &AtomicBool, mut on_item: impl FnMut(Item) -> bool) -> Option<End> {
    let (distro, linux) = try_parse_wsl_path(root)?;
    let mut child = take_shell(&distro)?;
    let mut stdin = child.stdin.take()?;
    let stdout = child.stdout.take()?;
    if stdin.write_all(script(&to_linux_path(&linux), pre).as_bytes()).is_err() {
        return None;
    }
    let done = AtomicBool::new(false);
    let mut any = false;
    let mut finished = false;
    std::thread::scope(|s| {
        let done = &done;
        let child = &mut child;
        s.spawn(move || {
            while !done.load(Ordering::Relaxed) {
                if cancel.load(Ordering::Relaxed) {
                    // 標準入力を閉じると Linux 側が終わる。wsl.exe はその後に止める
                    drop(stdin);
                    std::thread::sleep(Duration::from_millis(100));
                    let _ = child.kill();
                    return;
                }
                std::thread::park_timeout(Duration::from_millis(30));
            }
        });
        let mut r = BufReader::with_capacity(1 << 16, stdout);
        let mut rec = Vec::new();
        loop {
            match r.read_until(b'\n', &mut rec) {
                Ok(n) if n > 0 => {}
                _ => break,
            }
            let Some(body) = rec.strip_suffix(b"\0\n") else { continue }; // 名前に改行がある
            if body == END_MARK {
                finished = true;
                break;
            }
            if let Some(item) = parse(body) {
                any = true;
                if !on_item(item) {
                    finished = true;
                    break;
                }
            }
            rec.clear();
        }
        done.store(true, Ordering::Relaxed);
    });
    if finished || cancel.load(Ordering::Relaxed) {
        Some(End::Complete)
    } else if any {
        Some(End::Interrupted)
    } else {
        None
    }
}
