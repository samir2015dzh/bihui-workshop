//! 拍照造字：存进字库之前先看一眼切出来的字，点哪个换哪个存不存。

use crate::app::app;
use crate::board;
use crate::dlg::{self, CvEv, Dialog, View};
use crate::form::*;
use crate::painter::{rgba, Painter};
use crate::rt::{oneshot, Tx};
use bh_desk::craft::{Cut, Strokes};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

type Out = Option<Vec<(char, Strokes)>>;

struct Check {
    items: Vec<Cut>,
    /// 字库里已经有这个字。
    had: Vec<bool>,
    keep: RefCell<Vec<bool>>,
    head: String,
    view: Cell<(f32, f32)>,
    scroll: Cell<f32>,
    tx: Tx<Out>,
}

const W: f32 = 76.0;
const H: f32 = 94.0;

impl Check {
    fn cols(&self) -> usize {
        ((self.view.get().0 / W) as usize).max(1)
    }

    fn paint(&self) {
        let (w, h) = self.view.get();
        let c = board::colors();
        let mut p = Painter::new(w, h);
        let cols = self.cols();
        let keep = self.keep.borrow();
        for (i, it) in self.items.iter().enumerate() {
            let (x, y) = ((i % cols) as f32 * W + 4.0, (i / cols) as f32 * H + 4.0 - self.scroll.get());
            if y < -H || y > h {
                continue;
            }
            let on = keep[i];
            let r = [x, y, W - 8.0];
            p.fill_color(rgba(255, 255, 255, 1.0));
            p.fill_rect(r[0], r[1], r[2], r[2]);
            // 存：绿框；存了会换掉写过的：橙框；不存：灰框、字也变淡
            p.stroke_color(match (on, self.had[i]) {
                (true, true) => rgba(0xf5, 0x9e, 0x0b, 1.0),
                (true, false) => rgba(0x16, 0xa3, 0x4a, 1.0),
                _ => c.line,
            });
            p.width(if on { 2.5 } else { 1.0 });
            p.stroke_rect(r[0], r[1], r[2], r[2]);
            p.round_caps();
            p.stroke_color(rgba(0x1c, 0x23, 0x40, if on { 1.0 } else { 0.3 }));
            p.width(1.8);
            for s in &it.strokes {
                p.begin();
                for (k, q) in s.iter().enumerate() {
                    let q = (r[0] + q[0] * r[2], r[1] + q[1] * r[2]);
                    if k == 0 {
                        p.move_to(q.0, q.1);
                    } else {
                        p.line_to(q.0, q.1);
                    }
                }
                p.stroke();
            }
            p.font(13.0, 600);
            p.fill_color(if it.sure { c.ink } else { rgba(0xe5, 0x48, 0x4d, 1.0) });
            let tail = match (it.sure, self.had[i]) {
                (false, _) => " 存疑",
                (true, true) => " 写过",
                _ => "",
            };
            p.text(&format!("{}{tail}", it.ch), r[0] + 2.0, r[1] + r[2] + 14.0);
        }
        board::show(p, w, h);
    }

    fn set(&self, f: impl Fn(usize) -> bool) {
        for (i, k) in self.keep.borrow_mut().iter_mut().enumerate() {
            *k = f(i);
        }
        self.paint();
        app().touch();
    }
}

impl Dialog for Check {
    fn repaint(self: Rc<Self>) {
        self.paint();
    }

    fn view(&self) -> View {
        let keep = self.keep.borrow();
        let n = keep.iter().filter(|k| **k).count();
        let old = self.had.iter().filter(|h| **h).count();
        let bad = self.items.iter().filter(|c| !c.sure).count();
        let mut s = self.head.clone();
        if old > 0 {
            s += &format!("{old} 个以前写过，默认留着原来的。");
        }
        if bad > 0 {
            s += &format!("{bad} 个和这个字不太像（标红「存疑」），默认不存。");
        }
        s += "彩色框的会存进字库，点一下换存 / 不存；橙框的会换掉以前写的。";
        View {
            title: "看一眼切出来的字".into(),
            wide: true,
            protect: true,
            cards: vec![plain(vec![
                row(vec![para(s, 0)]),
                row(vec![board(400.0, false)]).pad(-1.0),
                row(vec![
                    btn("new", "只存没写过的").sm(),
                    btn("sure", "写过的也换成照片的").sm().off(old == 0),
                    btn("all", "全存").sm(),
                    btn("none", "全不存").sm(),
                ]),
            ])],
            foot: vec![btn("cancel", "都不要"), btn("ok", format!("存进字库（{n} 个字）").as_str()).st(1).off(n == 0)],
            ..Default::default()
        }
    }

    fn act(self: Rc<Self>, id: &str, _v: &str) {
        match id {
            "new" => self.set(|i| self.items[i].sure && !self.had[i]),
            "sure" => self.set(|i| self.items[i].sure),
            "all" => self.set(|_| true),
            "none" => self.set(|_| false),
            "ok" => {
                let v = self.items.iter().zip(self.keep.borrow().iter()).filter(|(_, k)| **k).map(|(c, _)| (c.ch, c.strokes.clone())).collect();
                self.tx.send(Some(v));
                dlg::close(&self);
            }
            "cancel" => dlg::close(&self),
            _ => {}
        }
    }

    fn canvas(self: Rc<Self>, e: CvEv) {
        match e {
            CvEv::Size(w, h) => {
                self.view.set((w, h));
                board::eat_wheel(true);
                self.paint();
            }
            CvEv::Press { x, y, .. } => {
                let c = (x / W) as usize;
                let i = ((y + self.scroll.get()) / H) as usize * self.cols() + c;
                if c < self.cols() && i < self.items.len() {
                    {
                        let mut k = self.keep.borrow_mut();
                        k[i] = !k[i];
                    }
                    self.paint();
                    app().touch();
                }
            }
            CvEv::Wheel { dy, .. } => {
                let max = (self.items.len().div_ceil(self.cols()) as f32 * H + 8.0 - self.view.get().1).max(0.0);
                self.scroll.set((self.scroll.get() + dy).clamp(0.0, max));
                self.paint();
            }
            _ => {}
        }
    }

    fn closed(self: Rc<Self>) {
        // 已经送过结果的话这一次不算数
        self.tx.send(None);
        board::clear();
    }
}

/// 让人挑哪些要存；点「都不要」或关掉返回 `None`。`had` 是字库里已经有的。
pub async fn check(items: Vec<Cut>, had: Vec<bool>, head: String) -> Out {
    let (tx, fut) = oneshot();
    let keep = items.iter().zip(&had).map(|(c, h)| c.sure && !h).collect();
    let d = Rc::new(Check { items, had, keep: RefCell::new(keep), head, view: Cell::new((924.0, 400.0)), scroll: Cell::new(0.0), tx });
    // 先开再清：开的时候会记下底下那个窗口的画面
    dlg::open(d.clone());
    board::clear();
    board::eat_wheel(true);
    d.paint();
    fut.await
}
