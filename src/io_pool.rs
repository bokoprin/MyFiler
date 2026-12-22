//! 短命な非同期 I/O タスク（ディレクトリ読み込み・空き容量取得・ツリー展開・展開処理等）用の
//! 常駐ワーカースレッドプール。毎回の CreateThread / DLL_THREAD_ATTACH コストを排除する。
use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, OnceLock};

type Job = Box<dyn FnOnce() + Send + 'static>;

struct Pool {
    queue: Mutex<VecDeque<Job>>,
    cv: Condvar,
}

static POOL: OnceLock<&'static Pool> = OnceLock::new();

fn pool() -> &'static Pool {
    POOL.get_or_init(|| {
        let p: &'static Pool = Box::leak(Box::new(Pool { queue: Mutex::new(VecDeque::new()), cv: Condvar::new() }));
        let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 6);
        for i in 0..workers {
            let _ = std::thread::Builder::new()
                .name(format!("MyFiler io-{}", i))
                .spawn(move || loop {
                    let mut g = p.queue.lock().unwrap();
                    let job = loop {
                        match g.pop_front() {
                            Some(job) => break job,
                            None => g = p.cv.wait(g).unwrap(),
                        }
                    };
                    drop(g);
                    job();
                });
        }
        p
    })
}

/// バックグラウンド I/O プールへタスクを投入する（スレッド生成オーバーヘッドゼロ）。
pub fn spawn<F: FnOnce() + Send + 'static>(job: F) {
    let p = pool();
    if let Ok(mut g) = p.queue.lock() {
        g.push_back(Box::new(job));
        p.cv.notify_one();
    }
}
