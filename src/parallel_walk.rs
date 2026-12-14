//! 共通のマルチスレッド並列ディレクトリ走査エンジン。
//! スレッドローカルスタック＋ワークシェアリング＋FindFirstFileExW (FIND_FIRST_EX_LARGE_FETCH)
//! により、検索（search.rs）とフォルダーサイズ計算（file_pane.rs）の両方でロック競合を極小化する。
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
    FIND_FIRST_EX_LARGE_FETCH, WIN32_FIND_DATAW,
};
use crate::entry::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT};
use crate::winutil::{combine_path, combine_path_into, from_wide_slice, to_wide_into, trim_end_sep};

#[inline]
pub fn is_dot_or_dotdot_u16(c: &[u16]) -> bool {
    c[0] == b'.' as u16 && (c[1] == 0 || (c[1] == b'.' as u16 && c[2] == 0))
}

struct FindGuard(HANDLE);
impl Drop for FindGuard {
    fn drop(&mut self) {
        unsafe { let _ = FindClose(self.0); }
    }
}

struct DirQueue {
    dirs: VecDeque<String>,
    active: usize,
}

/// root 以下を並列走査する汎用エンジン。
/// - `skip_attr_mask`: このマスクのいずれかの属性ビットが立っている項目をスキップ（例: HIDDEN | SYSTEM）。
/// - `make_state`: 各ワーカースレッドごとのローカル状態を作るクロージャ。
/// - `on_entry`: 各ファイル／ディレクトリごとに呼ばれるコールバック（false を返すとそのワーカーを早期終了）。
/// - `on_finish`: 各ワーカー終了時にローカル状態を集約・フラッシュするコールバック。
/// 戻り値は走査したディレクトリ総数。
pub fn walk_dirs<S, FInit, FEntry, FFinish>(
    root: &str,
    max_workers: usize,
    skip_attr_mask: u32,
    cancel: &AtomicBool,
    scanned: &AtomicU64,
    make_state: FInit,
    on_entry: FEntry,
    on_finish: FFinish,
) -> u64
where
    FInit: Fn() -> S + Sync,
    FEntry: Fn(&mut S, &str, &WIN32_FIND_DATAW, bool) -> bool + Sync,
    FFinish: Fn(S) + Sync,
{
    // 前面操作用にコアを残し、共有フォルダーや同時走査では並列度を抑える。
    static ACTIVE: AtomicUsize = AtomicUsize::new(0);
    struct WalkGuard;
    impl Drop for WalkGuard {
        fn drop(&mut self) { ACTIVE.fetch_sub(1, Ordering::Relaxed); }
    }
    let active = ACTIVE.fetch_add(1, Ordering::Relaxed) + 1;
    let _guard = WalkGuard;
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let limit = if root.starts_with(r"\\") { 3 } else { max_workers };
    let workers = (cores.saturating_sub(1) / active).clamp(1, limit.max(1));

    let queue = Mutex::new(DirQueue {
        dirs: VecDeque::from([trim_end_sep(root).to_string()]),
        active: 0,
    });
    let cv = Condvar::new();
    let global_waiting = AtomicUsize::new(0);

    std::thread::scope(|scope| {
        for _ in 0..workers {
            let q = &queue;
            let cv = &cv;
            let global_waiting = &global_waiting;
            let make_state = &make_state;
            let on_entry = &on_entry;
            let on_finish = &on_finish;

            scope.spawn(move || {
                unsafe {
                    use windows::Win32::System::Threading::*;
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                }
                let mut state = make_state();
                let mut local_dirs: Vec<String> = Vec::with_capacity(64);
                let mut path_buf = String::with_capacity(320);
                let mut wpat = Vec::with_capacity(320);
                let mut data = WIN32_FIND_DATAW::default();
                let mut local_scanned = 0u64;

                loop {
                    if local_scanned > 0 {
                        scanned.fetch_add(local_scanned, Ordering::Relaxed);
                        local_scanned = 0;
                    }
                    let mut cur_dir = {
                        let mut g = q.lock().unwrap();
                        loop {
                            if cancel.load(Ordering::Relaxed) {
                                cv.notify_all();
                                on_finish(state);
                                return;
                            }
                            if let Some(d) = g.dirs.pop_front() {
                                g.active += 1;
                                break d;
                            }
                            if g.active == 0 {
                                cv.notify_all();
                                on_finish(state);
                                return;
                            }
                            global_waiting.fetch_add(1, Ordering::Relaxed);
                            g = cv.wait(g).unwrap();
                            global_waiting.fetch_sub(1, Ordering::Relaxed);
                        }
                    };

                    let mut aborted = false;
                    loop {
                        local_scanned += 1;
                        if local_scanned >= 32 {
                            scanned.fetch_add(local_scanned, Ordering::Relaxed);
                            local_scanned = 0;
                        }
                        combine_path_into(&mut path_buf, &cur_dir, "*");
                        to_wide_into(&path_buf, &mut wpat);

                        if let Ok(handle) = unsafe {
                            FindFirstFileExW(
                                PCWSTR(wpat.as_ptr()),
                                FindExInfoBasic,
                                &mut data as *mut _ as *mut _,
                                FindExSearchNameMatch,
                                None,
                                FIND_FIRST_EX_LARGE_FETCH,
                            )
                        } {
                            if handle != INVALID_HANDLE_VALUE {
                                let _guard = FindGuard(handle);
                                loop {
                                    if cancel.load(Ordering::Relaxed) {
                                        aborted = true;
                                        break;
                                    }
                                    let attr = data.dwFileAttributes;
                                    if (attr & skip_attr_mask) == 0 && !is_dot_or_dotdot_u16(&data.cFileName) {
                                        let is_dir = (attr & FILE_ATTRIBUTE_DIRECTORY) != 0;
                                        if is_dir && (attr & FILE_ATTRIBUTE_REPARSE_POINT) == 0 {
                                            let name = from_wide_slice(&data.cFileName);
                                            local_dirs.push(combine_path(&cur_dir, &name));
                                        }
                                        if !on_entry(&mut state, &cur_dir, &data, is_dir) {
                                            aborted = true;
                                            break;
                                        }
                                    }
                                    if unsafe { FindNextFileW(handle, &mut data) }.is_err() {
                                        break;
                                    }
                                }
                            }
                        }

                        if aborted || cancel.load(Ordering::Relaxed) {
                            local_dirs.clear();
                            break;
                        }

                        if local_dirs.len() >= 2 && global_waiting.load(Ordering::Relaxed) > 0 {
                            let share_n = local_dirs.len() / 2;
                            if let Ok(mut g) = q.try_lock() {
                                g.dirs.extend(local_dirs.drain(..share_n));
                                cv.notify_all();
                            }
                        }

                        if let Some(next_dir) = local_dirs.pop() {
                            cur_dir = next_dir;
                        } else {
                            break;
                        }
                    }

                    let mut g = q.lock().unwrap();
                    g.active -= 1;
                    if g.dirs.is_empty() && g.active == 0 {
                        cv.notify_all();
                    }
                }
            });
        }
    });

    scanned.load(Ordering::Relaxed)
}
