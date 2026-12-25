//! 点哪写哪：看着摄像头画面点一下，笔尖抬着移到纸上同一处；也能把画布内容叠在画面上，对准了再写。

use crate::app::{app, ok};
use crate::board;
use crate::cam::{Live, Viewer};
use crate::dlg::{self, CvEv, Dialog, View};
use crate::form::*;
use crate::js::{num_or, show};
use crate::painter::{rgba, Painter};
use crate::rt::{call, free, spawn};
use bh_desk::aim::{self as a, Aim, Map, Pt, Still};
use bh_desk::grab::{self as g, Frame};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Use,
    /// 标定中：机器在第几个点上方，等你点笔尖。
    Calib,
    /// 笔回到零点了，等你点笔尖。
    Anchor,
}

struct Win {
    live: Live,
    watch: RefCell<Option<slint::Timer>>,
    frame: RefCell<Option<Frame>>,
    img: RefCell<Option<slint::Image>>,
    view: Cell<(f32, f32)>,
    aim: RefCell<Aim>,
    map: Cell<Option<Map>>,
    base: RefCell<Option<Vec<u8>>>,
    mode: Cell<Mode>,
    targets: RefCell<Vec<Pt>>,
    got: RefCell<Vec<[f32; 4]>>,
    inset: Cell<f32>,
    overlay: Cell<bool>,
    content: RefCell<Vec<Vec<Pt>>>,
    /// 叠加内容拖动了多少（机器毫米）。
    delta: Cell<Pt>,
    /// 按下的位置（画面），按下时的 delta，拖过没有。
    drag: Cell<Option<(Pt, Pt, bool)>>,
    /// 最近一次让笔去的地方（机器毫米）。
    mark: Cell<Option<Pt>>,
    msg: RefCell<String>,
    warn: RefCell<String>,
    err: RefCell<String>,
    busy: Cell<bool>,
    /// 笔不在零点上（在这个窗口里让它走开过）。
    away: Cell<bool>,
}

fn to_image(f: &Frame) -> slint::Image {
    slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(&f.rgba, f.w, f.h))
}

fn online() -> bool {
    app().st.borrow().tel.as_ref().is_some_and(|t| t.port_open)
}

impl Win {
    fn say(&self, m: impl Into<String>) {
        *self.msg.borrow_mut() = m.into();
        app().touch();
    }

    fn set_aim(&self, x: Aim) {
        self.map.set(x.map());
        *self.base.borrow_mut() = x.thumb_px();
        *self.aim.borrow_mut() = x;
        self.warn.borrow_mut().clear();
    }

    fn stop_cam(&self) {
        self.live.stop();
        self.watch.borrow_mut().take();
    }

    fn start_cam(self: &Rc<Self>, i: usize) {
        self.stop_cam();
        self.busy.set(true);
        self.err.borrow_mut().clear();
        app().touch();
        let me = self.clone();
        spawn(async move {
            let r = Live::start(&me, i).await;
            me.busy.set(false);
            match r {
                Ok(true) => {
                    let t = slint::Timer::default();
                    let w = Rc::downgrade(&me);
                    t.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(2500), move || {
                        if let Some(me) = w.upgrade() {
                            me.check_still();
                        }
                    });
                    *me.watch.borrow_mut() = Some(t);
                }
                Ok(false) => {}
                Err(e) => *me.err.borrow_mut() = e,
            }
            app().touch();
        });
    }

    /// 摄像头还在不在标定时的位置。
    fn check_still(self: &Rc<Self>) {
        let Some(base) = self.base.borrow().clone() else { return };
        let Some(f) = self.frame.borrow().clone() else { return };
        if self.mode.get() != Mode::Use {
            return;
        }
        let size = self.aim.borrow().size;
        let me = self.clone();
        spawn(async move {
            let w = if size != [f.w, f.h] {
                "画面大小和标定时不一样（换了摄像头或分辨率），点哪写哪会不准，请重新标定。".to_string()
            } else {
                let s = free(move |_| Ok(a::still(&base, &a::thumb(&f.rgba, f.w, f.h)))).await.unwrap_or(Still::Yes);
                match s {
                    Still::Yes => String::new(),
                    Still::Shifted(..) => "摄像头好像动过了，画面和标定时错开了，点哪写哪会不准，请重新标定。".into(),
                    Still::Lost => "画面和标定时对不上（摄像头转了、被挡住或换了地方），请重新标定。".into(),
                }
            };
            if *me.warn.borrow() != w {
                *me.warn.borrow_mut() = w;
                app().touch();
            }
        });
    }

    /// 画面像素在窗口里的位置和缩放。
    fn fit(&self) -> Option<([f32; 4], f32)> {
        let f = self.frame.borrow();
        let f = f.as_ref()?;
        let (w, h) = self.view.get();
        let s = ((w - 16.0) / f.w as f32).min((h - 16.0) / f.h as f32).max(0.01);
        let (iw, ih) = (f.w as f32 * s, f.h as f32 * s);
        Some(([(w - iw) / 2.0, (h - ih) / 2.0, iw, ih], s))
    }

    fn to_px(&self, x: f32, y: f32) -> Option<Pt> {
        let (r, s) = self.fit()?;
        let p = [(x - r[0]) / s, (y - r[1]) / s];
        let f = self.frame.borrow();
        let f = f.as_ref()?;
        (p[0] >= 0.0 && p[1] >= 0.0 && p[0] <= f.w as f32 && p[1] <= f.h as f32).then_some(p)
    }

    fn paint(&self) {
        let (w, h) = self.view.get();
        let mut p = Painter::new(w, h);
        let Some((r, s)) = self.fit() else {
            board::show(p, w, h);
            return;
        };
        if let Some(img) = self.img.borrow().as_ref() {
            p.image(img, r[0], r[1], r[2], r[3], 1.0);
        }
        let v = |q: Pt| [r[0] + q[0] * s, r[1] + q[1] * s];
        let mode = self.mode.get();
        let map = self.map.get();
        // 标定范围
        if let (Some(m), Mode::Use) = (map, mode) {
            let ar = m.area;
            let corners = [[ar[0], ar[1]], [ar[2], ar[1]], [ar[2], ar[3]], [ar[0], ar[3]]];
            p.stroke_color(rgba(0x3d, 0xd6, 0x8c, 0.8));
            p.width(1.2);
            p.dash(6.0, 4.0);
            p.begin();
            for (i, c) in corners.iter().enumerate() {
                let q = v(a::apply(&m.to_c, *c));
                if i == 0 {
                    p.move_to(q[0], q[1]);
                } else {
                    p.line_to(q[0], q[1]);
                }
            }
            p.close();
            p.stroke();
            p.dash(0.0, 0.0);
        }
        // 叠上画布内容
        if let (Some(m), true, Mode::Use) = (map, self.overlay.get(), mode) {
            let d = self.delta.get();
            p.stroke_color(rgba(0x2f, 0x9b, 0xff, 0.9));
            p.width(1.4);
            p.begin();
            for l in self.content.borrow().iter() {
                for (i, q) in l.iter().enumerate() {
                    let q = v(a::apply(&m.to_c, [q[0] + d[0], q[1] + d[1]]));
                    if i == 0 {
                        p.move_to(q[0], q[1]);
                    } else {
                        p.line_to(q[0], q[1]);
                    }
                }
            }
            p.stroke();
        }
        // 标定点
        if mode == Mode::Calib {
            let got = self.got.borrow();
            p.font(12.0, 700);
            for (i, g) in got.iter().enumerate() {
                let q = v([g[0], g[1]]);
                cross(&mut p, q, rgba(0x3d, 0xd6, 0x8c, 1.0));
                p.fill_color(rgba(0x3d, 0xd6, 0x8c, 1.0));
                p.text(&(i + 1).to_string(), q[0] + 8.0, q[1] - 8.0);
            }
        }
        // 刚去过的地方
        if let (Some(m), Some(t), Mode::Use) = (map, self.mark.get(), mode) {
            let q = v(a::apply(&m.to_c, t));
            let red = rgba(0xe5, 0x48, 0x4d, 1.0);
            p.stroke_color(red);
            p.width(2.0);
            p.begin();
            p.circle(q[0], q[1], 9.0);
            p.stroke();
            cross(&mut p, q, red);
        }
        board::show(p, w, h);
    }

    async fn tel(self: &Rc<Self>, f: impl FnOnce(&bh_desk::SharedState) -> Result<bh_desk::serial_mgr::TelemetrySnapshot, String> + Send + 'static) -> bool {
        if self.busy.replace(true) {
            return false;
        }
        let r = ok(free(f).await);
        self.busy.set(false);
        app().touch();
        match r {
            Some(t) => {
                self.away.set(true);
                app().apply_tel(t);
                true
            }
            None => false,
        }
    }

    /// 点过画面、笔现在停在那里。
    fn spot(&self) -> Option<Pt> {
        self.mark.get().filter(|m| self.away.get() && m[0].abs() + m[1].abs() > 0.05)
    }

    fn calib_step(self: &Rc<Self>) {
        if self.busy.get() {
            return;
        }
        let k = self.got.borrow().len();
        let t = self.targets.borrow().get(k).copied();
        let Some(t) = t else { return };
        let n = self.targets.borrow().len();
        let me = self.clone();
        spawn(async move {
            let moved = me.tel(move |s| a::visit(s, t)).await;
            me.mark.set(None);
            // 走的路上点了「取消标定」：别再把提示改回「标定第几点」
            if me.mode.get() != Mode::Calib {
                return;
            }
            if moved {
                me.say(format!("标定第 {} / {n} 点：笔抬着移到 ({:.0}, {:.0}) 毫米上方，停稳后在画面上点笔尖（尽量点准笔尖正下方）。", k + 1, t[0], t[1]));
            } else {
                me.mode.set(Mode::Use);
                me.say("机器没动，标定停了。");
            }
            if !crate::dlg::is_open(&*me) {
                return;
            }
            if crate::dlg::paint_ok(&*me) {
                me.paint();
            }
        });
    }

    fn calib_done(self: &Rc<Self>) {
        let got = self.got.borrow().clone();
        let f = self.frame.borrow().clone();
        let Some(f) = f else { return };
        let name = self.live.name();
        let x = a::make(&name, [f.w, f.h], got, &f.rgba);
        self.mode.set(Mode::Use);
        let Some(m) = x.map() else {
            self.say("这几个点算不出对应关系（可能点到同一处或点歪了），请重新标定。");
            self.paint();
            return;
        };
        let e = m.err.unwrap_or(0.0);
        self.set_aim(x.clone());
        let me = self.clone();
        spawn(async move {
            if ok(call(move |s| a::save(s, &x)).await).is_some() {
                app().keep_extra(&["aim"]);
            }
            me.say(if e > 1.5 {
                format!("标定好了，但偏差约 {e:.1} 毫米，偏大。建议重新标定，点的时候看准笔尖。")
            } else {
                format!("标定好了，偏差约 {e:.1} 毫米。现在在画面上点一下，笔就移过去。")
            });
            if !crate::dlg::is_open(&*me) {
                return;
            }
            if crate::dlg::paint_ok(&*me) {
                me.paint();
            }
        });
    }

    fn click(self: &Rc<Self>, px: Pt) {
        match self.mode.get() {
            Mode::Calib => {
                let k = self.got.borrow().len();
                let Some(t) = self.targets.borrow().get(k).copied() else { return };
                if self.busy.get() {
                    return app().toast("等机器停稳再点");
                }
                self.got.borrow_mut().push([px[0], px[1], t[0], t[1]]);
                if k + 1 >= self.targets.borrow().len() {
                    self.calib_done();
                } else {
                    self.calib_step();
                }
                self.paint();
            }
            Mode::Anchor => {
                self.mode.set(Mode::Use);
                let me = self.clone();
                spawn(async move {
                    if let Some(z) = ok(call(move |s| a::reanchor(s, px)).await) {
                        app().keep_extra(&["aim"]);
                        let x = ok(call(|s| Ok(a::load(s))).await).unwrap_or_default();
                        me.set_aim(x);
                        me.mark.set(Some([0.0, 0.0]));
                        me.say(format!("对好了：零点比标定时挪了 ({:.1}, {:.1}) 毫米。", z[0], z[1]));
                    }
                    if !crate::dlg::is_open(&*me) {
                        return;
                    }
                    if crate::dlg::paint_ok(&*me) {
                        me.paint();
                    }
                });
            }
            Mode::Use => {
                let Some(m) = self.map.get() else {
                    return app().toast("先点「标定」，让画面和机器对上");
                };
                let t = a::apply(&m.to_m, px);
                if !m.inside(t) {
                    return app().toast("点的地方超出了标定范围，机器不去");
                }
                let me = self.clone();
                spawn(async move {
                    if me.tel(move |s| a::goto(s, t, false)).await {
                        me.mark.set(Some(t));
                        me.say(format!("笔抬着移到 ({:.1}, {:.1}) 毫米。", t[0], t[1]));
                    }
                    if !crate::dlg::is_open(&*me) {
                        return;
                    }
                    if crate::dlg::paint_ok(&*me) {
                        me.paint();
                    }
                });
            }
        }
    }

    fn load_content(self: &Rc<Self>) {
        let page = app().st.borrow().page;
        let me = self.clone();
        spawn(async move {
            let c = ok(call(move |s| Ok(a::content(s, page))).await).unwrap_or_default();
            if c.is_empty() {
                app().toast("画布这一页还没有要写的内容");
            }
            *me.content.borrow_mut() = c;
            if !crate::dlg::is_open(&*me) {
                return;
            }
            if crate::dlg::paint_ok(&*me) {
                me.paint();
            }
        });
    }
}

fn cross(p: &mut Painter, q: Pt, c: slint::Color) {
    p.stroke_color(c);
    p.width(1.6);
    p.begin();
    p.move_to(q[0] - 7.0, q[1]);
    p.line_to(q[0] + 7.0, q[1]);
    p.move_to(q[0], q[1] - 7.0);
    p.line_to(q[0], q[1] + 7.0);
    p.stroke();
}

impl Viewer for Win {
    fn live(&self) -> &Live {
        &self.live
    }
    fn shown(&self, full: Frame, small: Frame) {
        *self.img.borrow_mut() = Some(to_image(&small));
        *self.frame.borrow_mut() = Some(full);
        self.paint();
    }
    fn lost(&self, e: String) {
        self.stop_cam();
        *self.err.borrow_mut() = e;
        app().touch();
    }
}

impl Dialog for Win {
    fn repaint(self: Rc<Self>) {
        self.paint();
    }
    fn view(&self) -> View {
        let names = self.live.names();
        let mode = self.mode.get();
        let map = self.map.get();
        let busy = self.busy.get();
        let on = online();
        let mut head = vec![C { s: 1.0, ..para(self.msg.borrow().clone(), 0) }];
        if names.len() > 1 {
            head.push(sel("cam", "", &names, self.live.index()).w(200.0));
        }
        let mut rows = vec![row(head), row(vec![board(430.0, true)]).pad(-1.0)];
        let err = self.err.borrow().clone();
        if !err.is_empty() {
            rows.push(row(vec![C { style: 3, ..note(err) }]));
        }
        let warn = self.warn.borrow().clone();
        if !warn.is_empty() {
            rows.push(row(vec![C { style: 3, ..note(warn) }]));
        }
        if !on {
            rows.push(row(vec![note("写字机还没连接。先在主窗口连好机器（练习可以选 MOCK 模拟端口），再标定、点哪写哪。")]));
        }
        match mode {
            Mode::Calib => {
                let (k, n) = (self.got.borrow().len(), self.targets.borrow().len());
                rows.push(row(vec![
                    // 带标签的输入框和平时那一排一样高
                    nums("inset", "标定点离纸边 (mm)", show(self.inset.get() as f64)).off(true).w(130.0),
                    para(format!("已点 {k} / {n} 个点"), 0),
                    C { s: 1.0, ..gap() },
                    btn("redo", "上一个点重来").sm().off(k == 0 || busy),
                    btn("stopcal", "取消标定").sm(),
                ]));
                // 和平时一样高，窗口不跳，画面不挪
                rows.push(row(vec![para("每个点都要等笔停稳再点。点错了点「上一个点重来」，机器会回到上一个点。点完 9 个点自动算好并保存。", 0)]));
            }
            _ => {
                let info = match map {
                    None => "还没标定。".to_string(),
                    Some(m) => match m.err {
                        Some(e) => format!("已标定（{} 个点，偏差约 {e:.1} 毫米）。", self.aim.borrow().pts.len()),
                        None => format!("已标定（{} 个点）。", self.aim.borrow().pts.len()),
                    },
                };
                let d = self.delta.get();
                let moved = d[0].abs() + d[1].abs() > 0.05;
                rows.push(row(vec![
                    btn("calib", if map.is_some() { "重新标定" } else { "标定" }).st(if map.is_some() { 0 } else { 1 }).sm().off(!on || busy).tip("机器抬笔依次走到纸上 9 个点，每到一个点你在画面上点一下笔尖"),
                    nums("inset", "标定点离纸边 (mm)", show(self.inset.get() as f64)).step(5.0).lim(5.0, 100.0, 1.0).w(130.0),
                    btn("anchor", "对一下原点").sm().off(!on || busy || map.is_none()).tip("重新连接过或在别处设过零点时用：笔回零点，你在画面上点一下笔尖，标定就对回来了"),
                    C { s: 1.0, ..gap() },
                    chk("overlay", "叠上画布内容", self.overlay.get()).off(map.is_none()),
                    btn("here", if moved || self.spot().is_none() { "就按这样写" } else { "从笔这里写" }).sm().st(if moved || self.spot().is_some() { 1 } else { 0 }).off(map.is_none() || busy || !on).tip("拖过蓝线：写在拖好的位置；点过画面：页面的零点放到笔现在的地方；都没有：笔回零点，按原来的位置写。然后回主窗口点「开始书写」"),
                    btn("back0", "复位").sm().off(!moved),
                ]));
                let tip = if map.is_none() {
                    "标定时机器抬笔依次走到纸上 9 个点（纸面往里收一点的 3×3），每到一个点你在画面上点一下笔尖。"
                } else if self.overlay.get() {
                    "蓝线是画布这一页要写的内容在纸上的位置。拖蓝线对准纸，再点「就按这样写」；不拖、直接点一下还是让笔移过去，想从那里开始写就点「从笔这里写」。"
                } else {
                    "在画面上点一下，笔先抬起来再移过去（不会落笔）。想从那里开始写点「从笔这里写」；直接关窗口，笔会回零点。绿色虚线以外是标定范围外，机器不去；正在书写时不能用。"
                };
                rows.push(row(vec![para(format!("{info}{tip}"), 0)]));
            }
        }
        View {
            title: "点哪写哪".into(),
            wide: true,
            cards: vec![plain(rows)],
            foot: vec![btn("close", "关闭")],
            ..Default::default()
        }
    }

    fn act(self: Rc<Self>, id: &str, v: &str) {
        match id {
            // 正在开、或者机器正在动：先不换
            "cam" if self.busy.get() => app().touch(),
            "cam" => self.start_cam(num_or(v, 0.0).max(0.0) as usize),
            "inset" | "in.inset" => self.inset.set(num_or(v, 20.0).clamp(5.0, 100.0) as f32),
            "calib" => {
                if !online() {
                    return app().toast("请先连接写字机");
                }
                if self.frame.borrow().is_none() {
                    return app().toast("摄像头还没有画面");
                }
                // 机器正在动（上一下「标定」还没走完）：双击别再起一轮
                if self.busy.get() || self.mode.get() == Mode::Calib {
                    return;
                }
                let inset = self.inset.get();
                spawn(async move {
                    let Some(t) = ok(call(move |s| a::targets(s, inset)).await) else { return };
                    *self.targets.borrow_mut() = t;
                    self.got.borrow_mut().clear();
                    self.mode.set(Mode::Calib);
                    self.warn.borrow_mut().clear();
                    self.calib_step();
                });
            }
            "redo" => {
                self.got.borrow_mut().pop();
                self.calib_step();
            }
            "stopcal" => {
                self.mode.set(Mode::Use);
                self.say(if self.map.get().is_some() { "标定取消了，还用原来的标定。" } else { "标定取消了。" });
                self.paint();
            }
            "anchor" => spawn(async move {
                if self.tel(a::home).await {
                    self.away.set(false);
                    self.mode.set(Mode::Anchor);
                    self.say("笔抬着回零点了。停稳后在画面上点一下笔尖。");
                }
            }),
            "overlay" => {
                self.overlay.set(v == "1");
                if v == "1" {
                    self.load_content();
                }
                if !crate::dlg::is_open(&*self) {
                    return;
                }
                if crate::dlg::paint_ok(&*self) {
                    self.paint();
                }
            }
            "back0" => {
                self.delta.set([0.0, 0.0]);
                self.paint();
            }
            "here" => {
                let d0 = self.delta.get();
                let moved = d0[0].abs() + d0[1].abs() > 0.05;
                let d = if moved { d0 } else { self.spot().unwrap_or([0.0, 0.0]) };
                spawn(async move {
                    if self.tel(move |s| a::goto(s, d, true)).await {
                        self.away.set(false);
                        app().keep_extra(&["aim"]);
                        let x = ok(call(|s| Ok(a::load(s))).await).unwrap_or_default();
                        self.set_aim(x);
                        self.delta.set([0.0, 0.0]);
                        self.mark.set(Some([0.0, 0.0]));
                        self.say(if moved { "零点挪好了。回主窗口点「开始书写」，就写在蓝线的位置。" } else { "零点就在笔现在的地方。回主窗口点「开始书写」，从这里写。" });
                    }
                    if !crate::dlg::is_open(&*self) {
                        return;
                    }
                    if crate::dlg::paint_ok(&*self) {
                        self.paint();
                    }
                });
            }
            "close" => dlg::close(&self),
            _ => {}
        }
    }

    fn blur(self: Rc<Self>) {
        if self.drag.take().is_some() {
            board::cursor(1);
        }
    }

    fn canvas(self: Rc<Self>, e: CvEv) {
        match e {
            CvEv::Size(w, h) => {
                self.view.set((w, h));
                self.paint();
            }
            CvEv::Press { x, y, .. } => self.drag.set(Some(([x, y], self.delta.get(), false))),
            CvEv::Move(x, y) => {
                let Some((s, d0, moved)) = self.drag.get() else { return };
                if !self.overlay.get() || self.mode.get() != Mode::Use {
                    return;
                }
                if !moved && (x - s[0]).hypot(y - s[1]) < 4.0 {
                    return;
                }
                let (Some(m), Some(a0), Some(a1)) = (self.map.get(), self.to_px(s[0], s[1]), self.to_px(x, y)) else { return };
                let (p0, p1) = (a::apply(&m.to_m, a0), a::apply(&m.to_m, a1));
                self.delta.set([d0[0] + p1[0] - p0[0], d0[1] + p1[1] - p0[1]]);
                self.drag.set(Some((s, d0, true)));
                board::cursor(2);
                self.paint();
            }
            CvEv::Release => {
                board::cursor(1);
                match self.drag.take() {
                    Some((s, _, false)) => {
                        if let Some(px) = self.to_px(s[0], s[1]) {
                            self.click(px);
                        }
                    }
                    Some((_, _, true)) => app().touch(),
                    None => {}
                }
            }
            _ => {}
        }
    }

    fn closed(self: Rc<Self>) {
        self.stop_cam();
        // 笔还停在点过的地方：回零点。不回的话接着点「开始书写」，自动设零点会把那里当成零点，整页写偏
        if self.away.replace(false) && online() {
            spawn(async {
                if let Ok(t) = call(a::home).await {
                    app().apply_tel(t);
                    app().toast("笔抬着回零点了");
                }
            });
        }
        board::clear();
    }
}

pub fn open() {
    spawn(async {
        let x = ok(call(|s| Ok(a::load(s))).await).unwrap_or_default();
        board::clear();
        board::cursor(1);
        let w = Rc::new(Win {
            live: Live::default(),
            watch: RefCell::default(),
            frame: RefCell::default(),
            img: RefCell::default(),
            view: Cell::new((924.0, 430.0)),
            aim: RefCell::default(),
            map: Cell::new(None),
            base: RefCell::default(),
            mode: Cell::new(Mode::Use),
            targets: RefCell::default(),
            got: RefCell::default(),
            inset: Cell::new(20.0),
            overlay: Cell::new(false),
            content: RefCell::default(),
            delta: Cell::new([0.0, 0.0]),
            drag: Cell::new(None),
            mark: Cell::new(None),
            msg: RefCell::new(String::new()),
            warn: RefCell::default(),
            err: RefCell::default(),
            busy: Cell::new(false),
            away: Cell::new(false),
        });
        let want = x.cam.clone();
        let has = x.map().is_some();
        w.set_aim(x);
        w.say(if has {
            "在画面上点一下，笔尖就抬着移到纸上同一处。".to_string()
        } else {
            "摄像头要固定在机器上方、能看到整张纸。第一次用先点「标定」。".to_string()
        });
        dlg::open(w.clone());
        // 用标定时的那个摄像头
        let i = ok(free(|_| g::cameras()).await).and_then(|n| n.iter().position(|c| *c == want)).unwrap_or(0);
        if dlg::is_open(&*w) {
            w.start_cam(i);
        }
    });
}
