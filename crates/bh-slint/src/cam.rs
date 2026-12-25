//! 开着摄像头、每 80 毫秒取一帧显示：取图和「点哪写哪」共用这一套。
//!
//! 开、关、缩小画面都在后台线程做，界面线程只管把缩好的小图画上去。

use crate::app::app;
use crate::dlg::{self, Dialog};
use crate::rt::{free, spawn};
use bh_desk::grab::{self as g, Camera, Frame};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// 显示用的小图长边。
const SHOW: u32 = 960;

/// 正在关的摄像头。马上又要开的话得等它们真关完，不然会报「正被别的程序使用」。
static CLOSING: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());

/// 界面和取帧的后台共用的摄像头，关掉以后是空的。
type Shared = Arc<Mutex<Option<Camera>>>;

/// 放到后台去关：等采集线程退出最多要半秒，不能卡住界面。正在取一帧的话等它取完。
fn release(c: Shared) {
    if let Ok(mut l) = CLOSING.lock() {
        l.retain(|h| !h.is_finished());
        l.push(std::thread::spawn(move || drop(c.lock().unwrap_or_else(|e| e.into_inner()).take())));
    }
}

fn wait_closed() {
    let l = CLOSING.lock().map(|mut l| std::mem::take(&mut *l)).unwrap_or_default();
    l.into_iter().for_each(|h| drop(h.join()));
}

/// 用摄像头的窗口。
pub trait Viewer: Dialog + 'static {
    fn live(&self) -> &Live;
    /// 来了一帧：原图和显示用的小图。只在窗口开着、在最上层时调。
    fn shown(&self, full: Frame, small: Frame);
    /// 摄像头中途断了（已经关掉）。
    fn lost(&self, e: String);
}

#[derive(Default)]
pub struct Live {
    cam: RefCell<Option<Shared>>,
    names: RefCell<Vec<String>>,
    index: Cell<usize>,
    timer: RefCell<Option<slint::Timer>>,
    /// 开一次、关一次都加一：后台回来的结果对不上号就不要了。
    turn: Cell<u32>,
    /// 上一帧还在后台缩小。
    fetching: Cell<bool>,
}

impl Live {
    pub fn names(&self) -> Vec<String> {
        self.names.borrow().clone()
    }

    pub fn index(&self) -> usize {
        self.index.get()
    }

    /// 现在用的摄像头叫什么。
    pub fn name(&self) -> String {
        self.names.borrow().get(self.index.get()).cloned().unwrap_or_default()
    }

    pub fn stop(&self) {
        self.turn.set(self.turn.get().wrapping_add(1));
        self.fetching.set(false);
        self.timer.borrow_mut().take();
        if let Some(c) = self.cam.borrow_mut().take() {
            release(c);
        }
    }

    /// 打开第 `i` 个摄像头，开始一帧一帧显示。开好了返回真；开到一半窗口关了、又换了一个，返回假。
    pub async fn start<T: Viewer>(me: &Rc<T>, i: usize) -> Result<bool, String> {
        let l = me.live();
        l.stop();
        let turn = l.turn.get();
        let r = free(move |_| {
            wait_closed();
            let names = g::cameras()?;
            if names.is_empty() {
                return Err(g::NO_CAMERA.to_string());
            }
            let i = i.min(names.len() - 1);
            Ok((names, i, Arc::new(Mutex::new(Some(Camera::start(i)?)))))
        })
        .await;
        let gone = l.turn.get() != turn || !dlg::is_open(&**me);
        let (names, i, cam) = match r {
            Ok(r) => r,
            Err(_) if gone => return Ok(false),
            Err(e) => return Err(e),
        };
        if gone {
            release(cam);
            return Ok(false);
        }
        *l.names.borrow_mut() = names;
        l.index.set(i);
        *l.cam.borrow_mut() = Some(cam);
        let t = slint::Timer::default();
        let w = Rc::downgrade(me);
        t.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(80), move || {
            if let Some(me) = w.upgrade() {
                fetch(&me);
            }
        });
        *l.timer.borrow_mut() = Some(t);
        app().touch();
        Ok(true)
    }

    /// 拍一张：就是现在这一帧。
    pub fn snap(&self) -> Option<Frame> {
        let c = self.cam.borrow().clone()?;
        let f = c.lock().ok()?.as_mut()?.snap();
        f
    }
}

fn fetch<T: Viewer>(me: &Rc<T>) {
    let l = me.live();
    // 上面开着子窗口（同一块画板）：别把摄像头画面盖到子窗口上，回到最上层后下一帧接着画
    if l.fetching.get() || !dlg::paint_ok(&**me) {
        return;
    }
    let Some(cam) = l.cam.borrow().clone() else { return };
    l.fetching.set(true);
    let turn = l.turn.get();
    let me = me.clone();
    spawn(async move {
        let r = free(move |_| {
            let f = match cam.lock().map_err(|_| "摄像头锁异常")?.as_mut() {
                Some(c) => c.latest()?,
                None => None,
            };
            Ok(f.map(|f| {
                let s = g::preview(&f, SHOW);
                (f, s)
            }))
        })
        .await;
        let l = me.live();
        if l.turn.get() != turn {
            return;
        }
        l.fetching.set(false);
        match r {
            Ok(Some((f, s))) if dlg::paint_ok(&*me) => me.shown(f, s),
            Ok(_) => {}
            Err(e) => {
                l.stop();
                me.lost(e);
            }
        }
    });
}
