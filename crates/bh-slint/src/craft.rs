//! 造字：逐字手写录入（24）、手机扫码录字、拍照造字（25）、整理笔画和笔顺（26），补全整套字库（27）。
//!
//! 写的字边写边存成 `app/gcodeFonts/<字库名>.gfont`，和别的字体一样能马上拿来排版、输出。

use crate::app::{app, ok};
use crate::board;
use crate::dlg::{self, CvEv, Dialog, View};
use crate::form::*;
use crate::grab::{self, Grabbed};
use crate::js::int_or;
use crate::painter::{rgba, Painter};
use crate::rt::{call, free, pick_dir, spawn};
use bh_desk::craft::{self as k, cr, Prefs, Strokes, Style};
use bh_desk::lan::{self, Lan, Msg, Shared};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;

type P = [f32; 2];

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Write,
    /// 整理当前这个字的笔画。
    Edit,
}

struct Win {
    prefs: RefCell<Prefs>,
    fonts: RefCell<Vec<(String, usize)>>,
    chars: RefCell<Vec<char>>,
    done: RefCell<HashMap<char, Strokes>>,
    cur: Cell<usize>,
    ink: RefCell<Strokes>,
    pen: RefCell<Option<Vec<P>>>,
    refr: RefCell<Option<Strokes>>,
    past: RefCell<Vec<Strokes>>,
    mode: Cell<Mode>,
    sel: Cell<Option<usize>>,
    view: Cell<(f32, f32)>,
    scroll: Cell<f32>,
    lan: RefCell<Option<Lan>>,
    poll: RefCell<Option<slint::Timer>>,
    qr: RefCell<Vec<Vec<bool>>>,
    msg: RefCell<String>,
    busy: Cell<bool>,
    /// 有新写、改过的字还没让排版用上。
    dirty: Cell<bool>,
    has_med: Cell<bool>,
}

const BOX: [f32; 3] = [0.62, 0.8, 0.96];
const CELL: f32 = 38.0;

fn ink_color() -> slint::Color {
    rgba(0x1c, 0x23, 0x40, 1.0)
}

/// 画一组方格里的笔画。
fn draw(p: &mut Painter, st: &Strokes, r: [f32; 3]) {
    p.begin();
    for l in st {
        for (i, q) in l.iter().enumerate() {
            let (x, y) = (r[0] + q[0] * r[2], r[1] + q[1] * r[2]);
            if i == 0 {
                p.move_to(x, y);
            } else {
                p.line_to(x, y);
            }
        }
        if l.len() == 1 {
            let (x, y) = (r[0] + l[0][0] * r[2], r[1] + l[0][1] * r[2]);
            p.line_to(x + 0.5, y);
        }
    }
    p.stroke();
}

/// 编号和方向箭头（一眼看出笔顺和每笔往哪走）。
fn numbered(p: &mut Painter, st: &Strokes, r: [f32; 3], sel: Option<usize>) {
    let hue = |i: usize| {
        const C: [(u8, u8, u8); 6] = [(0x2f, 0x6f, 0xed), (0x16, 0xa3, 0x4a), (0xd9, 0x77, 0x06), (0x93, 0x33, 0xea), (0x08, 0x91, 0xb2), (0xdb, 0x27, 0x77)];
        let c = C[i % C.len()];
        rgba(c.0, c.1, c.2, 1.0)
    };
    let v = |q: P| [r[0] + q[0] * r[2], r[1] + q[1] * r[2]];
    for (i, l) in st.iter().enumerate() {
        let c = if sel == Some(i) { rgba(0xe5, 0x48, 0x4d, 1.0) } else { hue(i) };
        p.stroke_color(c);
        p.width(if sel == Some(i) { 6.0 } else { 3.5 });
        draw(p, &vec![l.clone()], r);
        // 箭头：最后一段的方向
        if l.len() >= 2 {
            let e = v(l[l.len() - 1]);
            let mut j = l.len() - 2;
            while j > 0 && (v(l[j])[0] - e[0]).hypot(v(l[j])[1] - e[1]) < 10.0 {
                j -= 1;
            }
            let b = v(l[j]);
            let (dx, dy) = (e[0] - b[0], e[1] - b[1]);
            let len = dx.hypot(dy).max(1e-3);
            let (ux, uy) = (dx / len, dy / len);
            p.width(2.5);
            p.begin();
            p.move_to(e[0] - ux * 11.0 - uy * 6.0, e[1] - uy * 11.0 + ux * 6.0);
            p.line_to(e[0], e[1]);
            p.line_to(e[0] - ux * 11.0 + uy * 6.0, e[1] - uy * 11.0 - ux * 6.0);
            p.stroke();
        }
        // 起笔处的编号
        let s = v(l[0]);
        p.fill_color(c);
        p.begin();
        p.circle(s[0], s[1], 10.0);
        p.fill();
        p.fill_color(rgba(255, 255, 255, 1.0));
        p.font(11.0, 700);
        p.text_center(true);
        p.text_middle(true);
        p.text(&(i + 1).to_string(), s[0], s[1]);
        p.text_center(false);
        p.text_middle(false);
    }
}

fn near(st: &Strokes, q: P) -> Option<usize> {
    st.iter()
        .enumerate()
        .map(|(i, l)| (i, l.windows(2).map(|w| seg_dist(q, w[0], w[1])).fold(l.first().map_or(f32::MAX, |a| (a[0] - q[0]).hypot(a[1] - q[1])), f32::min)))
        .filter(|x| x.1 < 0.05)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|x| x.0)
}

fn seg_dist(p: P, a: P, b: P) -> f32 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let l2 = dx * dx + dy * dy;
    let t = if l2 > 0.0 { (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l2).clamp(0.0, 1.0) } else { 0.0 };
    (p[0] - a[0] - dx * t).hypot(p[1] - a[1] - dy * t)
}

async fn fonts_changed() {
    let a = app();
    if let Some(f) = ok(call(bh_desk::commands_ext::reload_engine_fonts).await) {
        a.clone().load_catalog().await;
        a.fonts_reloaded(f);
    }
}

impl Win {
    fn say(&self, m: impl Into<String>) {
        *self.msg.borrow_mut() = m.into();
        app().touch();
    }

    fn ch(&self) -> Option<char> {
        self.chars.borrow().get(self.cur.get()).copied()
    }

    /// 写字框在画布上的位置：左上角和边长。
    fn box_rect(&self) -> [f32; 3] {
        let (_, h) = self.view.get();
        let s = (h - 16.0) * BOX[self.prefs.borrow().boxsize.min(2)];
        [8.0 + ((h - 16.0) - s) / 2.0, 8.0 + ((h - 16.0) - s) / 2.0, s]
    }

    fn grid_x(&self) -> f32 {
        let (_, h) = self.view.get();
        h + 12.0
    }

    fn cols(&self) -> usize {
        let (w, _) = self.view.get();
        (((w - self.grid_x() - 8.0) / CELL) as usize).max(1)
    }

    fn go(self: &Rc<Self>, i: usize) {
        let n = self.chars.borrow().len();
        if n == 0 {
            return;
        }
        self.cur.set(i.min(n - 1));
        self.mode.set(Mode::Write);
        self.sel.set(None);
        self.past.borrow_mut().clear();
        self.pen.borrow_mut().take();
        let ch = self.ch();
        *self.ink.borrow_mut() = ch.and_then(|c| self.done.borrow().get(&c).cloned()).unwrap_or_default();
        // 网格滚到能看见当前字
        let (_, h) = self.view.get();
        let row = (self.cur.get() / self.cols()) as f32 * CELL;
        let s = self.scroll.get();
        if row < s || row + CELL > s + h - 30.0 {
            self.scroll.set((row - CELL * 2.0).max(0.0));
        }
        let me = self.clone();
        spawn(async move {
            let r = match ch {
                Some(c) => ok(call(move |s| Ok(k::reference(s, c))).await).flatten(),
                None => None,
            };
            *me.refr.borrow_mut() = r;
            me.share();
            if !crate::dlg::is_open(&*me) {
                return;
            }
            if crate::dlg::paint_ok(&*me) {
                me.paint();
            }
            app().touch();
        });
    }

    /// 下一个还没写的字（从当前往后找，到头再从头找）。
    fn next_open(&self) -> usize {
        let chars = self.chars.borrow();
        let done = self.done.borrow();
        let n = chars.len();
        (1..=n).map(|d| (self.cur.get() + d) % n.max(1)).find(|&i| !done.contains_key(&chars[i])).unwrap_or(self.cur.get())
    }

    fn written(&self) -> usize {
        let done = self.done.borrow();
        self.chars.borrow().iter().filter(|c| done.contains_key(c)).count()
    }

    fn paint(&self) {
        let (w, h) = self.view.get();
        let mut p = Painter::new(w, h);
        let r = self.box_rect();
        // 田字格
        p.fill_color(rgba(255, 255, 255, 1.0));
        p.fill_rect(r[0], r[1], r[2], r[2]);
        p.stroke_color(rgba(0xd9, 0x7a, 0x6c, 0.9));
        p.width(1.5);
        p.stroke_rect(r[0], r[1], r[2], r[2]);
        p.width(1.0);
        p.dash(6.0, 5.0);
        p.begin();
        p.move_to(r[0] + r[2] / 2.0, r[1]);
        p.line_to(r[0] + r[2] / 2.0, r[1] + r[2]);
        p.move_to(r[0], r[1] + r[2] / 2.0);
        p.line_to(r[0] + r[2], r[1] + r[2] / 2.0);
        p.stroke();
        p.dash(0.0, 0.0);
        p.round_caps();
        if self.prefs.borrow().refer == 0 {
            if let Some(rf) = self.refr.borrow().as_ref() {
                p.stroke_color(rgba(0xd9, 0xdb, 0xe0, 1.0));
                p.width(r[2] * 0.055);
                draw(&mut p, rf, r);
            } else if let Some(c) = self.ch() {
                // 没有标准笔画的字（标点、英文……）就印个淡字
                p.fill_color(rgba(0xd9, 0xdb, 0xe0, 1.0));
                p.font(r[2] * 0.7, 400);
                p.text_center(true);
                p.text_middle(true);
                p.text(&c.to_string(), r[0] + r[2] / 2.0, r[1] + r[2] / 2.0);
                p.text_center(false);
                p.text_middle(false);
            }
        }
        let ink = self.ink.borrow();
        if self.mode.get() == Mode::Edit {
            numbered(&mut p, &ink, r, self.sel.get());
        } else {
            p.stroke_color(ink_color());
            p.width((r[2] * 0.014).max(3.0));
            draw(&mut p, &ink, r);
            if let Some(l) = self.pen.borrow().as_ref() {
                draw(&mut p, &vec![l.clone()], r);
            }
        }
        // 右边：手机录字时是二维码，平时是字表
        let gx = self.grid_x();
        let qr = self.qr.borrow();
        if !qr.is_empty() {
            let n = qr.len() as f32;
            let side = (h - 80.0).min(w - gx - 16.0);
            let m = (side / (n + 8.0)).floor().max(1.0);
            let s0 = m * (n + 8.0);
            let (x0, y0) = (gx + ((w - gx) - s0) / 2.0, 10.0);
            p.fill_color(rgba(255, 255, 255, 1.0));
            p.fill_rect(x0, y0, s0, s0);
            p.fill_color(rgba(0, 0, 0, 1.0));
            for (y, rowv) in qr.iter().enumerate() {
                for (x, on) in rowv.iter().enumerate() {
                    if *on {
                        p.fill_rect(x0 + (x as f32 + 4.0) * m, y0 + (y as f32 + 4.0) * m, m, m);
                    }
                }
            }
            let c = board::colors();
            p.fill_color(c.ink);
            p.font(14.0, 600);
            p.text_center(true);
            p.text("用手机扫码，在手机上写", x0 + s0 / 2.0, y0 + s0 + 12.0);
            p.font(12.0, 400);
            p.fill_color(c.muted);
            p.text("手机和电脑要连同一个 Wi-Fi", x0 + s0 / 2.0, y0 + s0 + 34.0);
            p.text_center(false);
        } else {
            let c = board::colors();
            let cols = self.cols();
            let chars = self.chars.borrow();
            let done = self.done.borrow();
            let s = self.scroll.get();
            p.font(18.0, 400);
            p.text_center(true);
            p.text_middle(true);
            for (i, ch) in chars.iter().enumerate() {
                let (x, y) = (gx + (i % cols) as f32 * CELL, 8.0 + (i / cols) as f32 * CELL - s);
                if y < -CELL || y > h {
                    continue;
                }
                if done.contains_key(ch) {
                    p.fill_color(rgba(0x16, 0xa3, 0x4a, 0.18));
                    p.fill_rect(x + 2.0, y + 2.0, CELL - 4.0, CELL - 4.0);
                }
                if i == self.cur.get() {
                    p.stroke_color(rgba(0x2f, 0x6f, 0xed, 1.0));
                    p.width(2.0);
                    p.stroke_rect(x + 2.0, y + 2.0, CELL - 4.0, CELL - 4.0);
                }
                p.fill_color(if done.contains_key(ch) { c.ink } else { c.muted });
                p.text(&ch.to_string(), x + CELL / 2.0, y + CELL / 2.0);
            }
            p.text_center(false);
            p.text_middle(false);
        }
        board::show(p, w, h);
    }

    fn to_unit(&self, x: f32, y: f32) -> Option<P> {
        let r = self.box_rect();
        let q = [(x - r[0]) / r[2], (y - r[1]) / r[2]];
        (q[0] >= -0.05 && q[1] >= -0.05 && q[0] <= 1.05 && q[1] <= 1.05).then_some(q)
    }

    fn grid_hit(&self, x: f32, y: f32) -> Option<usize> {
        if !self.qr.borrow().is_empty() {
            return None;
        }
        let gx = self.grid_x();
        if x < gx {
            return None;
        }
        let cols = self.cols();
        let c = ((x - gx) / CELL) as usize;
        let r = ((y - 8.0 + self.scroll.get()) / CELL).floor();
        if c >= cols || r < 0.0 {
            return None;
        }
        let i = r as usize * cols + c;
        (i < self.chars.borrow().len()).then_some(i)
    }

    fn remember(&self) {
        let ink = self.ink.borrow().clone();
        self.past.borrow_mut().push(ink);
    }

    /// 存一个字，返回成功没有。
    async fn save(self: &Rc<Self>, ch: char, st: Strokes) -> bool {
        let name = self.prefs.borrow().name.clone();
        let s2 = st.clone();
        let r = ok(call(move |s| k::put(s, &name, ch, s2)).await);
        if r.is_none() {
            return false;
        }
        let first = self.done.borrow().is_empty() && !st.is_empty();
        if st.is_empty() {
            self.done.borrow_mut().remove(&ch);
        } else {
            self.done.borrow_mut().insert(ch, st);
        }
        self.dirty.set(true);
        // 第一个字存下来时字库才出现，扫一遍字体；窗口已经关了就没人再扫，也在这里扫
        if first || !dlg::is_open(&**self) {
            self.dirty.set(false);
            // 扫字体目录要一会儿，放后台：等它扫完再切下一字的话，这段时间写的笔画会被清掉
            let me = self.clone();
            spawn(async move {
                fonts_changed().await;
                me.load_fonts().await;
                app().touch();
            });
        }
        true
    }

    async fn load_fonts(self: &Rc<Self>) {
        let f = ok(call(|s| Ok(k::mine(s))).await).unwrap_or_default();
        *self.fonts.borrow_mut() = f;
    }

    /// 格子里写了还没点「完成」的字：换别的字、换字库、关窗口之前先存上。
    fn keep(self: &Rc<Self>) {
        let Some(ch) = self.ch() else { return };
        let ink = self.ink.borrow().clone();
        let old = self.done.borrow().get(&ch).cloned();
        if ink.is_empty() || self.busy.get() || old.as_ref() == Some(&ink) {
            return;
        }
        let (first, name) = (self.done.borrow().is_empty(), self.prefs.borrow().name.clone());
        self.done.borrow_mut().insert(ch, ink.clone());
        self.dirty.set(true);
        let n2 = name.clone();
        let put = call(move |s| k::put(s, &n2, ch, ink));
        let me = self.clone();
        spawn(async move {
            if ok(put.await).is_some() {
                app().toast(&format!("「{ch}」还没点完成，已顺手存进字库"));
                if first {
                    fonts_changed().await;
                    me.load_fonts().await;
                }
            } else if me.prefs.borrow().name == name {
                match old {
                    Some(o) => me.done.borrow_mut().insert(ch, o),
                    None => me.done.borrow_mut().remove(&ch),
                };
            }
        });
    }

    async fn finish(self: Rc<Self>) {
        let Some(ch) = self.ch() else { return };
        let ink = self.ink.borrow().clone();
        if ink.is_empty() {
            return app().toast("还没写");
        }
        // 双击「完成 · 下一字」：第二下会把同一个字再存一遍，还跳过下一个字
        let Some(_once) = dlg::submitting(&*self) else { return };
        self.busy.set(true);
        app().touch();
        let saved = self.save(ch, ink).await;
        self.busy.set(false);
        app().touch();
        if saved {
            let n = self.written();
            let total = self.chars.borrow().len();
            self.say(format!("已保存「{ch}」，写好 {n} / {total} 个。"));
            self.go(self.next_open());
        }
    }

    /// 跳过就是不要这个字（电脑、手机上点的都一样）：不替用户存，但说一声。
    fn skip(self: &Rc<Self>) {
        if let Some(c) = self.ch().filter(|c| !self.ink.borrow().is_empty() && self.done.borrow().get(c) != Some(&*self.ink.borrow())) {
            app().toast(&format!("「{c}」跳过了，刚写的没存"));
        }
        self.go((self.cur.get() + 1) % self.chars.borrow().len().max(1));
    }

    fn set_prefs(self: &Rc<Self>, f: impl FnOnce(&mut Prefs)) {
        f(&mut self.prefs.borrow_mut());
        let p = self.prefs.borrow().clone();
        spawn(async move {
            if ok(call(move |s| k::set_prefs(s, &p)).await).is_some() {
                app().keep_extra(&["craft"]);
            }
        });
    }

    /// 换字库或字表后重读已写的字。
    fn reload(self: &Rc<Self>) {
        let p = self.prefs.borrow().clone();
        *self.chars.borrow_mut() = k::char_list(&p.chars);
        let me = self.clone();
        spawn(async move {
            let name = p.name.clone();
            let g = ok(call(move |s| k::glyphs(s, &name)).await).unwrap_or_default();
            *me.done.borrow_mut() = g.into_iter().collect();
            me.load_fonts().await;
            me.scroll.set(0.0);
            let start = {
                let chars = me.chars.borrow();
                let done = me.done.borrow();
                chars.iter().position(|c| !done.contains_key(c)).unwrap_or(0)
            };
            me.go(start);
        });
    }

    // ---------- 手机录字 ----------

    fn shared(&self) -> Shared {
        let g = {
            let done = self.done.borrow();
            lan::grid_of(&self.chars.borrow(), |c| done.contains_key(&c), self.cur.get())
        };
        Shared {
            ch: self.ch().map(|c| c.to_string()).unwrap_or_default(),
            refr: if self.prefs.borrow().refer == 0 { self.refr.borrow().clone().unwrap_or_default() } else { Vec::new() },
            i: self.cur.get(),
            n: self.chars.borrow().len(),
            done: self.written(),
            grid: g.0,
            grid_from: g.1,
        }
    }

    fn share(&self) {
        if let Some(l) = self.lan.borrow().as_ref() {
            if let Ok(mut s) = l.state.lock() {
                *s = self.shared();
            }
        }
    }

    fn phone_on(self: &Rc<Self>) {
        // 探针里只开本机，不往局域网上开端口
        match lan::start(self.shared(), std::env::var_os("BH_PROBE").is_some()) {
            Ok(l) => {
                *self.qr.borrow_mut() = bh_desk::qr::encode(&l.url).unwrap_or_default();
                self.say(format!("手机录字已打开：{}　手机扫右边的二维码就能写，写好一个字电脑这边马上存。用完点「停止手机录字」，15 分钟没人用也会自己关。", l.url));
                *self.lan.borrow_mut() = Some(l);
                let t = slint::Timer::default();
                let w = Rc::downgrade(self);
                t.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(300), move || {
                    if let Some(me) = w.upgrade() {
                        me.poll_phone();
                    }
                });
                *self.poll.borrow_mut() = Some(t);
            }
            Err(e) => app().toast(&e),
        }
        self.paint();
    }

    fn phone_off(&self) {
        self.poll.borrow_mut().take();
        if let Some(l) = self.lan.borrow_mut().take() {
            l.stop();
        }
        self.qr.borrow_mut().clear();
    }

    fn poll_phone(self: &Rc<Self>) {
        let (msgs, alive) = match self.lan.borrow().as_ref() {
            Some(l) => (l.rx.try_iter().collect::<Vec<_>>(), l.alive()),
            None => return,
        };
        if !alive {
            self.phone_off();
            self.say("手机录字 15 分钟没人用，已经自动关了。");
            self.paint();
            return;
        }
        for m in msgs {
            let me = self.clone();
            match m {
                Msg::Put { ch, strokes, ack } => {
                    let Some(c) = ch.chars().next() else { continue };
                    spawn(async move {
                        let st: Strokes = strokes.into_iter().map(|l| cr::smooth(&l, 1)).collect();
                        let saved = me.save(c, st).await;
                        ack.done(saved);
                        if saved {
                            me.say(format!("手机写的「{c}」已保存，写好 {} / {} 个。", me.written(), me.chars.borrow().len()));
                            if me.ch() == Some(c) {
                                me.go(me.next_open());
                            } else {
                                me.share();
                                if !crate::dlg::is_open(&*me) {
                                    return;
                                }
                                if crate::dlg::paint_ok(&*me) {
                                    me.paint();
                                }
                            }
                        }
                    });
                }
                Msg::Goto { ch } => {
                    let i = ch.chars().next().and_then(|c| me.chars.borrow().iter().position(|x| *x == c));
                    if let Some(i) = i {
                        // 电脑这边写了一半的字先存上，和在电脑上点字表一样
                        if i != me.cur.get() {
                            me.keep();
                        }
                        me.go(i);
                    }
                }
                Msg::Skip { ch } => {
                    if me.ch().map(|c| c.to_string()) == Some(ch) {
                        me.skip();
                    }
                }
            }
        }
    }

    // ---------- 拍照造字 ----------

    fn photo(self: &Rc<Self>, kind: usize) {
        let me = self.clone();
        let (title, next) = if kind == 0 { ("取图：拍模板纸", "下一步：切字") } else { ("取图：拍手稿或白纸", "下一步：识别切字") };
        grab::open(title, next, move |gb| {
            let me = me.clone();
            spawn(async move { me.cut(kind, gb).await });
        });
    }

    async fn cut(self: Rc<Self>, kind: usize, gb: Grabbed) {
        let f = gb.frame;
        let chars = self.chars.borrow().clone();
        // 切字要好几秒：字库名现在就定下（期间换了字库也存进原来那个），也别同时再切一张
        let name = self.prefs.borrow().name.clone();
        let Some(_once) = dlg::submitting(&*self) else { return };
        let (got, mut head) = if kind == 0 {
            let f = Arc::new(f);
            let (f2, c2) = (f.clone(), chars.clone());
            let at = match crate::ocr::waiting("正在看是第几页模板纸、纸是怎么放的…", move |s, stop| k::find_sheet(s, &f2.rgba, f2.w, f2.h, &c2, stop)).await {
                Ok(g) => g,
                Err(e) => return app().toast(&e),
            };
            let pages = k::pages(chars.len());
            let at = if pages > 1 && !at.sure {
                let Some(s) = dlg::prompt(&format!("没看出这是第几页模板纸，请填一下（共 {pages} 页，页码印在纸的最上面）"), &(at.page + 1).to_string()).await else { return };
                at.on_page((int_or(&s, 1).clamp(1, pages as i64) - 1) as usize)
            } else {
                at
            };
            let mut head = if pages > 1 { format!("第 {} 页模板纸。", at.page + 1) } else { String::new() };
            if at.turn > 0 {
                head += "纸是转着拍的，已经转正。";
            }
            match crate::ocr::waiting("正在切字、取笔画…", move |s, stop| k::cut_sheet(s, &f.rgba, f.w, f.h, &chars, &at, stop)).await {
                Ok(g) => (g, head),
                Err(e) => return app().toast(&e),
            }
        } else {
            let cloud = ok(call(|s| Ok(bh_desk::ocr::settings(s).engine)).await) == Some(bh_desk::ocr::Engine::Cloud);
            if cloud && crate::ocr::cloud_ok().await.is_none() {
                return;
            }
            if !dlg::is_open(&*self) {
                return;
            }
            let r = crate::ocr::waiting("正在认字、切字…", move |s, stop| {
                let d = bh_desk::ocr::recognize(s, &f.rgba, f.w, f.h, None, stop)?;
                Ok((k::cut_ocr(s, &f.rgba, f.w, f.h, &d, stop)?, crate::ocr::cautions(&d)))
            })
            .await;
            match r {
                Ok(g) => g,
                Err(e) if e == bh_desk::ocr::NO_KEY => return crate::ocr::no_key().await,
                Err(e) => return app().toast(&e),
            }
        };
        if !dlg::is_open(&*self) {
            return;
        }
        if got.is_empty() {
            return self.say(if kind == 0 { "没切出字来：格子里都是空的，或者拍得太暗、太糊。" } else { "没认出字来。换一张清楚点的照片试试。" });
        }
        // 先看再存：写过的默认留着原来的，没把握的默认不存
        let had: Vec<bool> = got.iter().map(|c| self.done.borrow().contains_key(&c.ch)).collect();
        head += &format!("一共切出 {} 个字。", got.len());
        let Some(got) = crate::craftcheck::check(got, had.clone(), head).await else { return };
        let n = got.len();
        let items = got.clone();
        if ok(call(move |s| k::put_many(s, &name, items)).await).is_none() {
            return;
        }
        let first = self.done.borrow().is_empty();
        self.dirty.set(true);
        let mut extra = String::new();
        {
            let mut chars = self.chars.borrow_mut();
            let mut done = self.done.borrow_mut();
            let (mut added, mut swapped) = (0, 0);
            for (c, s) in got {
                if !chars.contains(&c) {
                    chars.push(c);
                    added += 1;
                }
                swapped += usize::from(done.insert(c, s).is_some());
            }
            if added > 0 {
                extra = format!("其中 {added} 个不在字表里，已加到字表最后。");
            }
            if swapped > 0 {
                extra += &format!("换掉了 {swapped} 个写过的字，换之前的字库在 app/gcodeFonts 里另存了一份（文件名多个 .bak）。");
            }
        }
        let list: String = self.chars.borrow().iter().collect();
        self.set_prefs(|p| p.chars = list);
        if first || !dlg::is_open(&*self) {
            self.dirty.set(false);
            fonts_changed().await;
        }
        self.load_fonts().await;
        self.say(format!("{n} 个字已存进字库。{extra}哪个不满意，在右边字表里点开，点「整理笔画」改，或者清除重写。"));
        // 切字时你在格子里正写着字：别把它清掉
        if self.ink.borrow().is_empty() {
            self.go(self.cur.get());
        } else {
            self.paint();
            app().touch();
        }
    }

    async fn print_sheets(self: Rc<Self>) {
        let chars = self.chars.borrow().clone();
        if chars.is_empty() {
            return app().toast("字表是空的");
        }
        let Some(dir) = pick_dir("模板纸存到哪个文件夹", None).await else { return };
        let pages = k::pages(chars.len());
        let font = self.prefs.borrow().name.clone();
        let msg = format!("正在画模板纸，共 {pages} 页…");
        let r = crate::ocr::waiting_n(&msg, pages, move |s, stop, step| {
            let mut out = Vec::new();
            for i in 0..pages {
                if stop() {
                    return Err(format!("已停止，前 {i} 页已经存好了"));
                }
                step(i);
                let png = k::sheet_png(s, &chars, i)?;
                let p = std::path::Path::new(&dir).join(k::sheet_name(&font, i));
                bh_desk::write_file_atomic(&p, png).map_err(|e| format!("存不了模板纸：{e}"))?;
                out.push(p);
            }
            Ok(out)
        })
        .await;
        if let Some(files) = ok(r) {
            self.say(format!(
                "模板纸存好了，共 {} 页（每页 {} 个字），在「{}」。用 A4 纸按「实际大小」打印，不要缩放；每格照上面的小字写一个，写完整张拍下来，点「拍照造字 → 模板纸」。",
                files.len(),
                k::sheet::PER_PAGE,
                files.first().and_then(|f| f.parent()).map(|d| d.display().to_string()).unwrap_or_default()
            ));
        }
    }
}

impl Dialog for Win {
    fn repaint(self: Rc<Self>) {
        self.paint();
    }
    fn view(&self) -> View {
        let p = self.prefs.borrow().clone();
        let n = self.chars.borrow().len();
        let w = self.written();
        let ch = self.ch().map(|c| c.to_string()).unwrap_or_default();
        let busy = self.busy.get();
        let edit = self.mode.get() == Mode::Edit;
        let phone = self.lan.borrow().is_some();
        let mut names: Vec<String> = self.fonts.borrow().iter().map(|f| format!("{}（{} 字）", f.0, f.1)).collect();
        let fi = self.fonts.borrow().iter().position(|f| f.0 == p.name);
        if fi.is_none() {
            names.insert(0, format!("{}（新）", p.name));
        }
        names.push("新建字库…".into());
        let pct = if n == 0 { 0.0 } else { w as f64 * 100.0 / n as f64 };
        let mut rows = vec![
            row(vec![
                sel("font", "字库", &names, fi.unwrap_or(0)).w(220.0),
                drop_btn("list", "字表", &["常用 300 字（推荐先写）", "自己输入要写的字…", "GB2312 一级常用字（3755 字）"]),
                C { s: 1.0, ..para(format!("正在写「{ch}」　·　已写 {w} / {n}"), 0) },
                C { s: 0.6, ..bar(pct) },
            ]),
            row(vec![board(430.0, false)]).pad(-1.0),
        ];
        let msg = self.msg.borrow().clone();
        if !msg.is_empty() {
            rows.push(row(vec![note(msg)]));
        }
        if !self.has_med.get() {
            rows.push(row(vec![C { style: 3, ..note("没找到标准笔顺数据 config/hanzi/medians.bin：照样能录字，但没有模板字、不能自动排笔顺、不能补全字库。") }]));
        }
        if edit {
            let s = self.sel.get();
            let none = s.is_none();
            let k = self.ink.borrow().len();
            rows.push(row(vec![
                para(match s {
                    Some(i) => format!("选中第 {} 笔", i + 1),
                    None => "点一笔选中它".into(),
                }, 0),
                btn("e-del", "删掉这笔").sm().off(none),
                btn("e-join", "和下一笔接上").sm().off(none || s == Some(k.saturating_sub(1))),
                btn("e-up", "往前挪").sm().off(none || s == Some(0)),
                btn("e-down", "往后挪").sm().off(none || s == Some(k.saturating_sub(1))),
                btn("e-rev", "反过来写").sm().off(none),
                C { s: 1.0, ..gap() },
                btn("e-undo", "撤销").sm().off(self.past.borrow().is_empty()),
            ]));
            rows.push(row(vec![
                btn("e-smooth", "平滑全部").sm(),
                btn("e-specks", "删杂线").sm(),
                btn("e-order", "按标准笔顺排").sm().off(self.refr.borrow().is_none()).tip("对照标准笔顺数据，把笔画排成正确的先后顺序、方向摆正"),
                btn("e-tidy", "一键整理").sm().st(1).tip("删杂线、接断笔、按标准笔顺排好"),
                C { s: 1.0, ..para("数字是第几笔，箭头是往哪写。", 0) },
                btn("e-cancel", "不改了").sm(),
                btn("e-save", "保存").sm().st(1),
            ]));
        } else {
            rows.push(row(vec![
                seg("refer", "参照", &["框内", "不显示"], p.refer),
                seg("box", "框", &["小", "中", "大"], p.boxsize),
                C { s: 1.0, ..gap() },
                btn("undo", "撤销").sm().off(self.ink.borrow().is_empty()),
                btn("clear", "清除").sm().off(self.ink.borrow().is_empty()),
                btn("skip", "跳过").sm(),
                btn("next", "完成 · 下一字").st(1).off(busy),
            ]));
            rows.push(row(vec![
                btn("edit", "整理笔画").sm().off(self.ink.borrow().is_empty()).tip("删杂线、接断笔、调笔顺和方向、平滑"),
                btn("phone", if phone { "停止手机录字" } else { "手机录字" }).sm().st(if phone { 2 } else { 0 }).tip("在局域网上临时开一个录字网页，手机扫码就能写"),
                drop_btn("photo", "拍照造字", &["模板纸（最准）", "以前的手稿", "白纸写一页"]),
                btn("sheet", "印模板纸…").sm(),
                C { s: 1.0, ..gap() },
                btn("fill", "补全整套字库…").sm().off(w == 0 || !self.has_med.get()).tip("照你写的字的风格，把没写过的常用字都补出来，存成一款新字体"),
            ]));
        }
        View {
            title: "造字 · 我的手写".into(),
            wide: true,
            protect: true,
            cards: vec![plain(rows)],
            foot: vec![btn("close", "关闭")],
            ..Default::default()
        }
    }

    fn act(self: Rc<Self>, id: &str, v: &str) {
        match id {
            "font" => {
                let i = int_or(v, 0).max(0) as usize;
                let fonts = self.fonts.borrow().clone();
                let has_new = !fonts.iter().any(|f| f.0 == self.prefs.borrow().name);
                let j = if has_new { i.checked_sub(1) } else { Some(i) };
                match j.and_then(|j| fonts.get(j)) {
                    Some(f) => {
                        let name = f.0.clone();
                        self.keep();
                        self.set_prefs(|p| p.name = name);
                        self.reload();
                    }
                    None if i == fonts.len() + usize::from(has_new) => spawn(async move {
                        let Some(n) = dlg::prompt("新字库叫什么名字？", "我的手写2").await else { return app().touch() };
                        let n = n.trim().to_string();
                        if n.is_empty() {
                            return;
                        }
                        self.keep();
                        self.set_prefs(|p| p.name = n);
                        self.reload();
                    }),
                    None => {}
                }
            }
            "list" => match int_or(v, -1) {
                0 => {
                    self.keep();
                    self.set_prefs(|p| p.chars = k::COMMON.into());
                    self.reload();
                }
                1 => spawn(async move {
                    let cur: String = self.chars.borrow().iter().collect();
                    let Some(s) = dlg::prompt("要写哪些字？（直接打字或粘贴，重复的、空格会去掉）", &cur).await else { return };
                    if k::char_list(&s).is_empty() {
                        return;
                    }
                    self.keep();
                    self.set_prefs(|p| p.chars = s);
                    self.reload();
                }),
                2 => {
                    let s: String = k::common_3755().into_iter().collect();
                    self.keep();
                    self.set_prefs(|p| p.chars = s);
                    self.reload();
                }
                _ => {}
            },
            "refer" => {
                self.set_prefs(|p| p.refer = int_or(v, 0).clamp(0, 1) as usize);
                self.share();
                self.paint();
            }
            "box" => {
                self.set_prefs(|p| p.boxsize = int_or(v, 1).clamp(0, 2) as usize);
                self.paint();
            }
            "undo" => {
                self.ink.borrow_mut().pop();
                self.paint();
                app().touch();
            }
            "clear" => {
                self.ink.borrow_mut().clear();
                self.paint();
                app().touch();
            }
            "skip" => self.skip(),
            "next" => spawn(self.finish()),
            "edit" => {
                self.past.borrow_mut().clear();
                self.sel.set(None);
                self.mode.set(Mode::Edit);
                self.paint();
                app().touch();
            }
            "e-del" | "e-join" | "e-up" | "e-down" | "e-rev" | "e-smooth" | "e-specks" | "e-order" | "e-tidy" => {
                let s = self.sel.get();
                self.remember();
                let refr = self.refr.borrow().clone();
                let mut ink = self.ink.borrow_mut();
                let mut said = String::new();
                match (id, s) {
                    ("e-del", Some(i)) if i < ink.len() => {
                        ink.remove(i);
                        self.sel.set(None);
                    }
                    ("e-join", Some(i)) if i + 1 < ink.len() => {
                        cr::merge(&mut ink, i, i + 1);
                    }
                    ("e-up", Some(i)) if i > 0 && i < ink.len() => {
                        ink.swap(i, i - 1);
                        self.sel.set(Some(i - 1));
                    }
                    ("e-down", Some(i)) if i + 1 < ink.len() => {
                        ink.swap(i, i + 1);
                        self.sel.set(Some(i + 1));
                    }
                    ("e-rev", Some(i)) if i < ink.len() => ink[i].reverse(),
                    ("e-smooth", _) => {
                        *ink = ink.iter().map(|l| cr::smooth(l, 2)).collect();
                    }
                    ("e-specks", _) => {
                        let bad = cr::specks(&ink, 0.03);
                        said = format!("删了 {} 处杂线。", bad.len());
                        for i in bad.into_iter().rev() {
                            ink.remove(i);
                        }
                        self.sel.set(None);
                    }
                    ("e-order", _) => {
                        if let Some(r) = refr.as_ref() {
                            *ink = cr::auto_order(&ink, r);
                            said = "按标准笔顺排好了。".into();
                        }
                        self.sel.set(None);
                    }
                    ("e-tidy", _) => {
                        let (v, rm, j) = cr::tidy(&ink, refr.as_ref(), 0.03, false);
                        *ink = v;
                        said = format!(
                            "删了 {rm} 处杂线，接上 {j} 处断笔{}，现在 {} 笔{}。",
                            if refr.is_some() { "，按标准笔顺排好了" } else { "（这个字没有标准笔画，没排笔顺）" },
                            ink.len(),
                            refr.as_ref().map_or(String::new(), |r| format!("（标准是 {} 笔）", r.len()))
                        );
                        self.sel.set(None);
                    }
                    _ => {
                        drop(ink);
                        self.past.borrow_mut().pop();
                        return;
                    }
                }
                drop(ink);
                if !said.is_empty() {
                    self.say(said);
                }
                self.paint();
                app().touch();
            }
            "e-undo" => {
                if let Some(v) = self.past.borrow_mut().pop() {
                    *self.ink.borrow_mut() = v;
                    self.sel.set(None);
                }
                self.paint();
                app().touch();
            }
            // 只退掉整理时的改动，刚写好还没存的笔画留着
            "e-cancel" => {
                if let Some(v) = std::mem::take(&mut *self.past.borrow_mut()).into_iter().next() {
                    *self.ink.borrow_mut() = v;
                }
                self.sel.set(None);
                self.mode.set(Mode::Write);
                self.paint();
                app().touch();
            }
            "e-save" => spawn(async move {
                let Some(ch) = self.ch() else { return };
                let Some(_once) = dlg::submitting(&*self) else { return };
                let ink = self.ink.borrow().clone();
                if self.save(ch, ink).await {
                    self.say(format!("「{ch}」整理好了，已保存。"));
                    self.go(self.cur.get());
                }
            }),
            "phone" => {
                if self.lan.borrow().is_some() {
                    self.phone_off();
                    self.say("手机录字已停止。");
                    if !crate::dlg::is_open(&*self) {
                        return;
                    }
                    if crate::dlg::paint_ok(&*self) {
                        self.paint();
                    }
                } else {
                    self.phone_on();
                }
            }
            "photo" => {
                let i = int_or(v, -1);
                if (0..=2).contains(&i) {
                    self.photo(i as usize);
                }
            }
            "sheet" => spawn(self.print_sheets()),
            "fill" => {
                let name = self.prefs.borrow().name.clone();
                dlg::close(&self);
                open_fill(name);
            }
            "close" => dlg::close(&self),
            _ => {}
        }
    }

    fn blur(self: Rc<Self>) {
        self.canvas(CvEv::Release);
    }

    fn canvas(self: Rc<Self>, e: CvEv) {
        match e {
            CvEv::Size(w, h) => {
                self.view.set((w, h));
                self.paint();
            }
            CvEv::Press { x, y, .. } => {
                if let Some(i) = self.grid_hit(x, y) {
                    if i != self.cur.get() {
                        self.keep();
                    }
                    return self.go(i);
                }
                let Some(q) = self.to_unit(x, y) else { return };
                if self.mode.get() == Mode::Edit {
                    let s = near(&self.ink.borrow(), q);
                    self.sel.set(s);
                    self.paint();
                    app().touch();
                } else {
                    *self.pen.borrow_mut() = Some(vec![q]);
                    self.paint();
                }
            }
            CvEv::Move(x, y) => {
                let r = self.box_rect();
                let mut pen = self.pen.borrow_mut();
                let Some(l) = pen.as_mut() else { return };
                let q = [((x - r[0]) / r[2]).clamp(-0.05, 1.05), ((y - r[1]) / r[2]).clamp(-0.05, 1.05)];
                if let Some(last) = l.last() {
                    if (q[0] - last[0]).hypot(q[1] - last[1]) * r[2] < 1.5 {
                        return;
                    }
                }
                l.push(q);
                drop(pen);
                self.paint();
            }
            CvEv::Release => {
                let taken = self.pen.borrow_mut().take();
                if let Some(mut l) = taken {
                    if l.len() == 1 {
                        l.push([l[0][0] + 0.002, l[0][1]]);
                    }
                    self.ink.borrow_mut().push(l);
                    self.paint();
                    app().touch();
                }
            }
            CvEv::Wheel { x, dy, .. } if x > self.grid_x() => {
                let (_, h) = self.view.get();
                let rows = self.chars.borrow().len().div_ceil(self.cols()) as f32;
                let max = (rows * CELL + 16.0 - h).max(0.0);
                self.scroll.set((self.scroll.get() + dy).clamp(0.0, max));
                self.paint();
            }
            _ => {}
        }
    }

    fn closed(self: Rc<Self>) {
        self.phone_off();
        self.keep();
        // 排版里的字体是打开时读的：关窗口时重读一遍，刚写、刚改的字才用得上
        if self.dirty.take() {
            spawn(fonts_changed());
        }
        board::eat_wheel(false);
        board::clear();
    }
}

pub fn open() {
    spawn(async {
        let (p, has) = ok(call(|s| Ok((k::prefs(s), k::medians(s).is_some()))).await).unwrap_or_default();
        board::clear();
        board::cursor(1);
        board::eat_wheel(true);
        let w = Rc::new(Win {
            prefs: RefCell::new(p),
            fonts: RefCell::default(),
            chars: RefCell::default(),
            done: RefCell::default(),
            cur: Cell::new(0),
            ink: RefCell::default(),
            pen: RefCell::default(),
            refr: RefCell::default(),
            past: RefCell::default(),
            mode: Cell::new(Mode::Write),
            sel: Cell::new(None),
            view: Cell::new((924.0, 430.0)),
            scroll: Cell::new(0.0),
            lan: RefCell::default(),
            poll: RefCell::default(),
            qr: RefCell::default(),
            msg: RefCell::new("用鼠标、手写板或触屏在田字格里写，写好点「完成 · 下一字」，马上存进字库。淡灰的是模板字，只是参照，照自己的习惯写就行。".into()),
            busy: Cell::new(false),
            dirty: Cell::new(false),
            has_med: Cell::new(has),
        });
        dlg::open(w.clone());
        w.reload();
    });
}

// ---------------- 补全整套字库 ----------------

struct Fill {
    src: String,
    out: RefCell<String>,
    mine: Vec<(char, Strokes)>,
    style: Cell<Style>,
    /// 第二步训练好的网络；`fine` 为真就用它。
    net: RefCell<Option<Arc<k::Net>>>,
    /// 后台训练完了（不管训没训出来）。
    learned: Cell<bool>,
    fine: Cell<bool>,
    link: Cell<usize>,
    samples: RefCell<Vec<(char, Strokes)>>,
    round: Cell<usize>,
    /// 已经同意换掉同名的字体。
    replace: Cell<bool>,
    view: Cell<(f32, f32)>,
    msg: RefCell<String>,
    /// 窗口关了，后台训练就停。
    shut: Arc<std::sync::atomic::AtomicBool>,
    seq: Cell<u32>,
}

/// 看效果用的字：常用、结构各不相同。
const SAMPLE: &str = "我们写字时间学校朋友明天快乐谢谢请问";

impl Fill {
    fn style_now(&self) -> Style {
        let mut s = self.style.get();
        s.link = [0.0, s.link, 0.3, 0.55, 0.85][self.link.get().min(4)];
        s
    }

    /// 现在用不用第二步的网络。
    fn net_now(&self) -> Option<Arc<k::Net>> {
        self.net.borrow().clone().filter(|n| self.fine.get() && n.useful())
    }

    fn make_samples(self: &Rc<Self>) {
        // 先不连，画的时候再标出连笔处
        let st = Style { link: 0.0, ..self.style_now() };
        let net = self.net_now();
        let mine = self.mine.clone();
        let me = self.clone();
        let round = self.round.get();
        // 连点「换一批」、开关细学时，只认最后一次的结果
        let seq = self.seq.get() + 1;
        self.seq.set(seq);
        spawn(async move {
            let v = ok(call(move |s| {
                // 第一批是固定的常用字，之后每批从 3755 个常用字里跳着取 18 个
                let pick: Vec<char> = if round == 0 {
                    SAMPLE.chars().collect()
                } else {
                    let all = k::common_3755();
                    (0..18).map(|i| all[(round * 997 + i * 211) % all.len()]).collect()
                };
                Ok(pick
                    .into_iter()
                    .filter_map(|c| match mine.iter().find(|m| m.0 == c) {
                        Some(m) => Some(m.clone()),
                        None => k::sample_glyph(s, c, &st, net.as_deref(), &mine).map(|g| (c, g)),
                    })
                    .collect::<Vec<_>>())
            })
            .await)
            .unwrap_or_default();
            if me.seq.get() != seq || me.shut.load(Ordering::Relaxed) {
                return;
            }
            *me.samples.borrow_mut() = v;
            if !crate::dlg::is_open(&*me) {
                return;
            }
            if crate::dlg::paint_ok(&*me) {
                me.paint();
            }
        });
    }

    fn paint(&self) {
        let (w, h) = self.view.get();
        let mut p = Painter::new(w, h);
        let cols = 9usize;
        let side = ((w - 16.0) / cols as f32).min((h - 16.0) / 2.0) - 8.0;
        p.round_caps();
        let link = self.style_now().link;
        for (i, (c, st)) in self.samples.borrow().iter().enumerate() {
            let (x, y) = (8.0 + (i % cols) as f32 * (side + 8.0), 8.0 + (i / cols) as f32 * (side + 8.0));
            p.fill_color(rgba(255, 255, 255, 1.0));
            p.fill_rect(x, y, side, side);
            let mine = self.mine.iter().any(|m| m.0 == *c);
            p.stroke_color(if mine { rgba(0x16, 0xa3, 0x4a, 1.0) } else { ink_color() });
            p.width(2.4);
            draw(&mut p, st, [x, y, side]);
            // 红色是连笔处：前一笔收笔直接带到下一笔起笔
            if !mine {
                p.stroke_color(rgba(0xe5, 0x48, 0x4d, 1.0));
                let j = cr::joins(*c, st, link);
                let links: Strokes = (1..st.len()).filter(|&k| j[k]).map(|k| vec![st[k - 1][st[k - 1].len() - 1], st[k][0]]).collect();
                draw(&mut p, &links, [x, y, side]);
            }
        }
        board::show(p, w, h);
    }
}

impl Dialog for Fill {
    fn repaint(self: Rc<Self>) {
        self.paint();
    }
    fn view(&self) -> View {
        let s = self.style.get();
        let mut rows = vec![
            row(vec![para(
                format!(
                    "照「{}」里你写的 {} 个字补出其余常用字。学到的风格：往右倾 {:.0}°，宽窄是标准字的 {:.0}%，连笔 {:.0}%（{} 个字能拿来学）。能拆出偏旁的字，优先用你写过的偏旁。",
                    self.src,
                    self.mine.len(),
                    s.slant_deg(),
                    s.aspect() * 100.0,
                    s.link * 100.0,
                    s.chars
                ),
                0,
            )]),
            row(vec![
                chk("fine", "细学每一笔（第二步）", self.fine.get()).off(self.net.borrow().as_ref().is_none_or(|n| !n.useful())),
                C { s: 1.0, ..note(match self.net.borrow().as_ref() {
                    None if s.chars < 30 => format!("能拿来学的字有 {} 个，到 30 个以上才能细学每一笔的写法。", s.chars),
                    None if self.learned.get() => "这些字学不出每一笔的写法（笔画数和标准一样的字太少），照整体风格补。".to_string(),
                    None => "正在细学你每一笔的写法…".to_string(),
                    Some(n) if n.useful() => format!("学了 {} 个字、拿另外 {} 个没参加学习的字来考：和你真写的差距从 {:.1}% 降到 {:.1}%。", n.train_chars, n.test_chars, n.base_err * 100.0, n.net_err * 100.0),
                    Some(n) => format!("细学没比整体风格强多少（{:.1}% → {:.1}%），照整体风格补；多写些字再试。", n.base_err * 100.0, n.net_err * 100.0),
                }) },
            ]),
            row(vec![board(250.0, false)]).pad(-1.0),
            row(vec![note("绿色是你写的，深色是补出来的，红色是连笔处（前一笔收笔不抬笔，直接带到下一笔）。生成以后还能在「手写与变形」里换连笔风格。")]),
            row(vec![
                seg("link", "连笔", &["不连", "照你的习惯", "少连", "中连", "多连"], self.link.get()),
                txt("out", "新字体名", self.out.borrow().clone()).w(220.0),
                C { s: 1.0, ..gap() },
                btn("again", "换一批看看").sm(),
            ]),
        ];
        let msg = self.msg.borrow().clone();
        if !msg.is_empty() {
            rows.push(row(vec![note(msg)]));
        }
        View {
            title: "补全整套字库".into(),
            wide: true,
            cards: vec![plain(rows)],
            foot: vec![btn("back", "返回录字"), btn("go", "生成 3755 个常用字").st(1)],
            ..Default::default()
        }
    }

    fn act(self: Rc<Self>, id: &str, v: &str) {
        match id {
            "link" => {
                self.link.set(int_or(v, 1).clamp(0, 4) as usize);
                self.paint();
                app().touch();
            }
            "out" | "in.out" => *self.out.borrow_mut() = v.to_string(),
            "fine" => {
                self.fine.set(v == "true" || v == "1");
                self.make_samples();
                app().touch();
            }
            "again" => {
                self.round.set(self.round.get() + 1);
                self.make_samples();
            }
            "back" => {
                dlg::close(&self);
                open();
            }
            "go" => {
                let out = self.out.borrow().trim().to_string();
                if out.is_empty() || out == self.src {
                    return app().toast("新字体换个名字，别和录字的字库同名");
                }
                if k::exists(&crate::rt::shared(), &out) && !self.replace.replace(false) {
                    let me = self.clone();
                    return spawn(async move {
                        let msg = format!("字体「{out}」已经有了，重新生成会换掉它（原来的留一份 .bak 备份在字体目录里）。");
                        if dlg::confirm_with("换掉已有的字体", &msg, "换掉", "取消", true).await {
                            me.replace.set(true);
                            me.act("go", "");
                        }
                    });
                }
                let chars = k::common_3755();
                self.msg.borrow_mut().clear();
                let (src, st, net) = (self.src.clone(), self.style_now(), self.net_now());
                spawn(async move {
                    let msg = format!("正在补全字库「{out}」…");
                    let r = crate::ocr::waiting_n(&msg, chars.len(), move |s, stop, step| k::complete(s, &src, &out, &chars, &st, net.as_deref(), stop, step)).await;
                    match r {
                        Ok(d) => {
                            fonts_changed().await;
                            let miss = if d.missing.is_empty() { String::new() } else { format!("有 {} 个字没有标准笔画，没补：{}。", d.missing.len(), d.missing.iter().take(20).collect::<String>()) };
                            *self.msg.borrow_mut() = format!("生成好了：{}（你写的 {} 个，补出来 {} 个）。{miss}在字体列表里就能选它排版。", d.file, d.written, d.made);
                        }
                        Err(e) if e == bh_desk::ocr::HALTED => *self.msg.borrow_mut() = "已停止，没有生成字库。".into(),
                        Err(e) => app().toast(&e),
                    }
                    app().touch();
                });
            }
            _ => {}
        }
    }

    fn canvas(self: Rc<Self>, e: CvEv) {
        if let CvEv::Size(w, h) = e {
            self.view.set((w, h));
            self.paint();
        }
    }

    fn closed(self: Rc<Self>) {
        self.shut.store(true, Ordering::Relaxed);
        board::clear();
    }
}

/// 补全设置里记着的那个字库。
pub fn open_fill_current() {
    spawn(async {
        let p = ok(call(|s| Ok(k::prefs(s))).await).unwrap_or_default();
        open_fill(p.name);
    });
}

pub fn open_fill(src: String) {
    spawn(async move {
        let s2 = src.clone();
        let Some((mine, style)) = ok(call(move |s| {
            let m = k::glyphs(s, &s2)?;
            let st = k::style_of(s, &m);
            Ok((m, st))
        })
        .await) else { return };
        if mine.is_empty() {
            return app().toast("这个字库里还没有字，先录几十个字");
        }
        board::clear();
        let f = Rc::new(Fill {
            out: RefCell::new(format!("{src}（补全）")),
            src,
            mine,
            style: Cell::new(style),
            net: RefCell::new(None),
            learned: Cell::new(false),
            fine: Cell::new(true),
            link: Cell::new(1),
            samples: RefCell::default(),
            round: Cell::new(0),
            replace: Cell::new(false),
            view: Cell::new((924.0, 250.0)),
            shut: Arc::default(),
            seq: Cell::new(0),
            msg: RefCell::new(if style.chars < 20 { format!("能拿来学风格的字只有 {} 个（笔数和标准一样的才算），写到 50～300 个会更像。", style.chars) } else { String::new() }),
        });
        dlg::open(f.clone());
        f.make_samples();
        // 第二步在后台训练，训好了再换一批样字
        if style.chars >= 30 {
            let (mine, me) = (f.mine.clone(), f.clone());
            let shut = f.shut.clone();
            let r = ok(free(move |s| Ok(k::train_net(s, &mine, &style, &|| shut.load(Ordering::Relaxed)))).await).flatten();
            // 窗口已经关了：别再往画板上画（会盖掉别的窗口的画）
            if me.shut.load(Ordering::Relaxed) {
                return;
            }
            me.learned.set(true);
            if let Some(n) = r {
                *me.net.borrow_mut() = Some(Arc::new(n));
                me.make_samples();
            }
            app().touch();
        }
    });
}
