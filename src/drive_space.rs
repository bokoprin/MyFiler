use crate::format::format_size;
use crate::winutil::{path_root, tick_ms, to_wide};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::core::PCWSTR;

const REUSE_MS: u64 = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Space {
    available: u64,
    used: u64,
    total: u64,
}

impl Space {
    pub fn describe(self) -> String {
        format!(
            "空き {} / 使用中 {} / 合計 {}",
            format_size(self.available),
            format_size(self.used),
            format_size(self.total)
        )
    }
}

struct SpaceEntry {
    value: Option<Space>,
    stamp: u64,
}

static CACHE: OnceLock<Mutex<HashMap<String, SpaceEntry>>> = OnceLock::new();

pub fn get_cached_or_read(path: &str) -> Option<Space> {
    let root = path_root(path)?;
    let wsl = wsl_path(path);
    let key = cache_key(path, &root);
    let now = tick_ms();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(g) = cache.lock() {
        if let Some(e) = g.get(&key) {
            if now.saturating_sub(e.stamp) < REUSE_MS {
                return e.value;
            }
        }
    }
    let val = match wsl {
        Some((distro, linux_path)) => read_wsl(distro, &linux_path),
        None => read_space(&root),
    };
    if let Ok(mut g) = cache.lock() {
        g.retain(|_, e| now.saturating_sub(e.stamp) < REUSE_MS);
        g.insert(
            key,
            SpaceEntry {
                value: val,
                stamp: tick_ms(),
            },
        );
    }
    val
}

pub fn invalidate(path: &str) {
    if let Some(root) = path_root(path) {
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(mut g) = cache.lock() {
            g.remove(&cache_key(path, &root));
        }
    }
}

fn cache_key(path: &str, root: &str) -> String {
    if wsl_path(path).is_some() {
        path.to_owned()
    } else {
        root.to_lowercase()
    }
}

fn wsl_path(path: &str) -> Option<(&str, String)> {
    let mut parts = path.strip_prefix(r"\\")?.splitn(3, '\\');
    let host = parts.next()?;
    if !host.eq_ignore_ascii_case("wsl.localhost") && !host.eq_ignore_ascii_case("wsl$") {
        return None;
    }
    let distro = parts.next()?;
    if distro.is_empty() {
        return None;
    }
    Some((
        distro,
        format!("/{}", parts.next().unwrap_or("").replace('\\', "/")),
    ))
}

fn parse_df(output: &str) -> Option<Space> {
    let mut columns = output.lines().last()?.split_whitespace();
    let total = columns.next()?.parse().ok()?;
    let used = columns.next()?.parse().ok()?;
    let available = columns.next()?.parse().ok()?;
    Some(Space {
        available,
        used,
        total,
    })
}

// 共有ルートの空きには予約ブロックが含まれる。/mnt/c などの別マウントも
// 正しく扱うため、シェルを介さず表示中のディレクトリを df に渡す。
fn read_wsl(distro: &str, path: &str) -> Option<Space> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let exe = std::path::PathBuf::from(std::env::var_os("SystemRoot")?).join("System32/wsl.exe");
    let mut child = Command::new(exe)
        .args([
            "-d",
            distro,
            "--exec",
            "/usr/bin/df",
            "-B1",
            "--output=size,used,avail",
            "--",
            path,
        ])
        .creation_flags(0x08000000)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return None,
            Ok(None) if start.elapsed() < Duration::from_secs(4) => {
                std::thread::sleep(Duration::from_millis(20))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    parse_df(&String::from_utf8_lossy(
        &child.wait_with_output().ok()?.stdout,
    ))
}

fn read_space(root: &str) -> Option<Space> {
    let r = if root.ends_with('\\') {
        root.to_string()
    } else {
        format!("{}\\", root)
    };
    let w = to_wide(&r);
    let mut free = 0u64;
    let mut total = 0u64;
    let ok =
        unsafe { GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), Some(&mut free), Some(&mut total), None) };
    if ok.is_ok() {
        Some(Space {
            available: free,
            used: total.saturating_sub(free),
            total,
        })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wsl_mount_and_reserved_space() {
        assert_eq!(
            wsl_path(r"\\wsl.localhost\Ubuntu\mnt\c\a b"),
            Some(("Ubuntu", "/mnt/c/a b".into()))
        );
        assert_eq!(wsl_path(r"\\WSL$\Ubuntu"), Some(("Ubuntu", "/".into())));
        assert!(wsl_path(r"\\nas\share").is_none());
        assert_eq!(
            parse_df("size used avail\n1000 100 850\n"),
            Some(Space {
                total: 1000,
                used: 100,
                available: 850
            })
        );
    }
}
