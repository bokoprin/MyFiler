//! 短命な非同期 I/O タスク（ディレクトリ読み込み・空き容量取得・ツリー展開・展開処理等）用の
//! 常駐ワーカースレッドプール。毎回の CreateThread / DLL_THREAD_ATTACH コストを排除する。
use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, OnceLock};

type Job = Box<dyn FnOnce() + Send + 'static>;

struct Pool {
    queue: Mutex<VecDeque<Job>>,
    cv: Condvar,
}

static POOL: OnceLock<Pool> = OnceLock::new();

fn pool() -> &'static Pool {
    POOL.get_or_init(|| {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(2, 6);
        let p = Pool {
            queue: Mutex::new(VecDeque::with_capacity(64)),
            cv: Condvar::new(),
        };
        // 静的参照は初期化後に取り出すため、ワーカー起動は初回 spawn 時に行う
        let _ = workers;
        p
    })
}

static STARTED: OnceLock<()> = OnceLock::new();

fn ensure_started() {
    STARTED.get_or_init(|| {
        let p = pool();
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(2, 6);
        for i in 0..workers {
            let _ = std::thread::Builder::new()
                .name(format!("MyFiler io-{}", i))
                .spawn(move || loop {
                    let job = {
                        let mut g = p.queue.lock().unwrap();
                        while g.is_empty() {
                            g = p.cv.wait(g).unwrap();
                        }
                        g.pop_front()
                    };
                    if let Some(job) = job {
                        job();
                    }
                });
        }
    });
}

/// バックグラウンド I/O プールへタスクを投入する（スレッド生成オーバーヘッドゼロ）。
pub fn spawn<F: FnOnce() + Send + 'static>(job: F) {
    ensure_started();
    let p = pool();
    if let Ok(mut g) = p.queue.lock() {
        g.push_back(Box::new(job));
        p.cv.notify_one();
    }
}
