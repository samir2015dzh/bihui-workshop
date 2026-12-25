//! 界面线程上的小型异步工具：业务调用放后台线程，结果回到界面线程继续，写法和网页版的 `await invoke(…)` 一一对应。

use bh_desk::SharedState;
use std::cell::OnceCell;
use std::future::Future;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::pin::Pin;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

type Job = Box<dyn FnOnce() + Send>;

thread_local! {
    /// 业务状态、顺序线程、心跳线程。
    static ENV: OnceCell<(SharedState, Sender<Job>, Sender<Job>)> = const { OnceCell::new() };
}

fn worker() -> Sender<Job> {
    let (tx, rx) = channel::<Job>();
    std::thread::spawn(move || {
        for job in rx {
            job();
        }
    });
    tx
}

/// 记下业务状态，起顺序执行的后台线程和心跳专用线程。只在界面线程调一次。
pub fn init(shared: SharedState) {
    let (seq, beat) = (worker(), worker());
    ENV.with(|e| {
        let _ = e.set((shared, seq, beat));
    });
}

pub fn shared() -> SharedState {
    ENV.with(|e| e.get().expect("rt 未初始化").0.clone())
}

struct Slot<T> {
    v: Option<T>,
    w: Option<Waker>,
}

/// 只等一次的结果。
pub struct Fut<T>(Arc<Mutex<Slot<T>>>);
/// [`Fut`] 的发送端。
pub struct Tx<T>(Arc<Mutex<Slot<T>>>);

impl<T> Clone for Tx<T> {
    fn clone(&self) -> Self {
        Tx(self.0.clone())
    }
}

pub fn oneshot<T>() -> (Tx<T>, Fut<T>) {
    let s = Arc::new(Mutex::new(Slot { v: None, w: None }));
    (Tx(s.clone()), Fut(s))
}

impl<T> Tx<T> {
    /// 送出结果；已经送过就忽略。
    pub fn send(&self, v: T) {
        let Ok(mut s) = self.0.lock() else { return };
        if s.v.is_none() {
            s.v = Some(v);
            if let Some(w) = s.w.take() {
                w.wake();
            }
        }
    }
}

impl<T> Future for Fut<T> {
    type Output = T;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        let mut s = self.0.lock().expect("结果槽锁异常");
        match s.v.take() {
            Some(v) => Poll::Ready(v),
            None => {
                s.w = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

fn job<R: Send + 'static>(
    f: impl FnOnce(&SharedState) -> Result<R, String> + Send + 'static,
) -> (Job, Fut<Result<R, String>>) {
    let (tx, fut) = oneshot();
    let sh = shared();
    let run = move || {
        let r = catch_unwind(AssertUnwindSafe(|| f(&sh))).unwrap_or_else(|_| {
            // 出错时拿着的锁会中毒，之后所有操作都回「状态锁异常」：解开
            sh.heal();
            Err("内部错误，详情见 logs 文件夹".into())
        });
        tx.send(r);
    };
    (Box::new(run), fut)
}

/// 在顺序后台线程里跑业务调用（先来先做，画布和排版类都走这里）。
pub fn call<R: Send + 'static>(
    f: impl FnOnce(&SharedState) -> Result<R, String> + Send + 'static,
) -> impl Future<Output = Result<R, String>> {
    // 调试探针：排队的活超过 30 毫秒就记一笔，找卡顿用
    #[cfg(debug_assertions)]
    let f = move |s: &SharedState| {
        let t = std::time::Instant::now();
        let r = f(s);
        if t.elapsed().as_millis() >= 30 {
            crate::probe::log(&format!("后台 {} 毫秒 {}", t.elapsed().as_millis(), std::any::type_name::<R>()));
        }
        r
    };
    let (j, fut) = job(f);
    ENV.with(|e| {
        let _ = e.get().expect("rt 未初始化").1.send(j);
    });
    fut
}

/// 在心跳专用的常驻线程里跑（每 300ms 一次的遥测）：不用每次新开系统线程，
/// 也不排在顺序线程的长任务（重排、识别、读图）后面。只放很快就回来的调用。
pub fn beat_call<R: Send + 'static>(
    f: impl FnOnce(&SharedState) -> Result<R, String> + Send + 'static,
) -> impl Future<Output = Result<R, String>> {
    let (j, fut) = job(f);
    ENV.with(|e| {
        let _ = e.get().expect("rt 未初始化").2.send(j);
    });
    fut
}

/// 单独开线程跑（串口、系统文件框这类会等很久的）。
pub fn free<R: Send + 'static>(
    f: impl FnOnce(&SharedState) -> Result<R, String> + Send + 'static,
) -> impl Future<Output = Result<R, String>> {
    let (j, fut) = job(f);
    std::thread::spawn(j);
    fut
}

pub fn sleep(ms: u64) -> Fut<()> {
    let (tx, fut) = oneshot();
    slint::Timer::single_shot(Duration::from_millis(ms), move || tx.send(()));
    fut
}

pub fn spawn(f: impl Future<Output = ()> + 'static) {
    let _ = slint::spawn_local(f);
}

pub async fn pick_open(title: &str, exts: &[&str], purpose: Option<&str>) -> Option<String> {
    #[cfg(debug_assertions)]
    if let Some(p) = crate::probe::picked(title) {
        return Some(p);
    }
    let (t, e, p) = (title.to_string(), exts.iter().map(|s| s.to_string()).collect(), purpose.map(String::from));
    free(move |s| Ok(bh_desk::pick_open_file(s, t, e, p))).await.ok().flatten()
}

pub async fn pick_open_many(title: &str, exts: &[&str], purpose: Option<&str>) -> Vec<String> {
    #[cfg(debug_assertions)]
    if let Some(p) = crate::probe::picked(title) {
        return vec![p];
    }
    let (t, e, p) = (title.to_string(), exts.iter().map(|s| s.to_string()).collect(), purpose.map(String::from));
    free(move |s| Ok(bh_desk::pick_open_files(s, t, e, p))).await.unwrap_or_default()
}

pub async fn pick_save(title: &str, name: &str, ext: &str, purpose: Option<&str>) -> Option<String> {
    #[cfg(debug_assertions)]
    if let Some(p) = crate::probe::picked(title) {
        return Some(p);
    }
    let (t, n, e, p) = (title.to_string(), name.to_string(), ext.to_string(), purpose.map(String::from));
    free(move |s| Ok(bh_desk::pick_save_file(s, t, n, e, p))).await.ok().flatten()
}

pub async fn pick_dir(title: &str, purpose: Option<&str>) -> Option<String> {
    #[cfg(debug_assertions)]
    if let Some(p) = crate::probe::picked(title) {
        return Some(p);
    }
    let (t, p) = (title.to_string(), purpose.map(String::from));
    free(move |s| Ok(bh_desk::pick_directory(s, t, p))).await.ok().flatten()
}

pub fn clip_get() -> Option<String> {
    arboard::Clipboard::new().ok()?.get_text().ok()
}

pub fn clip_set(text: &str) -> bool {
    arboard::Clipboard::new().and_then(|mut c| c.set_text(text)).is_ok()
}
