use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use crate::format::format_size;
use crate::winutil::{path_root, tick_ms, to_wide};

const REUSE_MS: u64 = 10_000;

struct SpaceEntry {
    value: Option<(u64, u64)>,
    stamp: u64,
}

static CACHE: OnceLock<Mutex<HashMap<String, SpaceEntry>>> = OnceLock::new();

pub fn get_cached_or_read(path: &str) -> Option<(u64, u64)> {
    let root = path_root(path)?;
    let key = root.to_lowercase();
    let now = tick_ms();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(g) = cache.lock() {
        if let Some(e) = g.get(&key) {
            if now.saturating_sub(e.stamp) < REUSE_MS {
                return e.value;
            }
        }
    }
    let val = read_space(&root);
    if let Ok(mut g) = cache.lock() {
        g.insert(key, SpaceEntry { value: val, stamp: tick_ms() });
    }
    val
}

pub fn invalidate(path: &str) {
    if let Some(root) = path_root(path) {
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(mut g) = cache.lock() {
            g.remove(&root.to_lowercase());
        }
    }
}

pub fn describe(free: u64, total: u64) -> String {
    format!("空き {} / {}", format_size(free), format_size(total))
}

fn read_space(root: &str) -> Option<(u64, u64)> {
    let r = if root.ends_with('\\') { root.to_string() } else { format!("{}\\", root) };
    let w = to_wide(&r);
    let mut free = 0u64;
    let mut total = 0u64;
    let ok = unsafe { GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), Some(&mut free), Some(&mut total), None) };
    if ok.is_ok() { Some((free, total)) } else { None }
}
