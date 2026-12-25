//! 断点续写窗口：整页画出来，写过的黑、没写的蓝，点一笔就从那一笔接着写。

use crate::app::{app, ok};
use crate::board;
use crate::dlg::{self, CvEv, Dialog, View};
use crate::form::*;
use crate::painter::{polys_to_cmds, rgba, Painter};
use crate::rt::{call, free, spawn};
use bh_desk::resume::{ResumeCmd, ResumeView};
use slint::SharedString;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

struct Resume {
    v: ResumeView,
    /// 从哪一笔接着写。
    k: Cell<usize>,
    /// 笔已经停在这一笔的起点上方。
    there: Cell<Option<usize>>,
    /// 「笔已经放在原点」勾上了。
    origin: Cell<bool>,
    lost: Cell<bool>,
    ran: Cell<bool>,
    busy: Cell<bool>,
    /// 窗口已经关了（「抬笔移到起点」还在路上时关的，移完要补发回原点）。
    gone: Cell<bool>,
    /// 写过的、要写的。
    cmds: RefCell<[SharedString; 2]>,
    zoom: Cell<f32>,
    pan: Cell<(f32, f32)>,
    size: Cell<(f32, f32)>,
    drag: Cell<Option<(f32, f32, bool)>>,
}

impl Resume {
    fn fit(&self) {
        let ((w, h), (pw, ph)) = (self.size.get(), self.v.page_mm);
        let (pw, ph) = (pw.max(10.0), ph.max(10.0));
        let z = ((w - 40.0) / pw).min((h - 24.0) / ph).max(0.05);
        self.zoom.set(z);
        self.pan.set(((w - pw * z) / 2.0, (h - ph * z) / 2.0));
    }

    /// 放大到断点附近。
    fn near(&self) {
        let Some(s) = self.start() else { return };
        let (w, h) = self.size.get();
        let z = (w / 90.0).max(self.zoom.get());
        self.zoom.set(z);
        self.pan.set((w / 2.0 - s[0] * z, h / 2.0 - s[1] * z));
    }

    fn start(&self) -> Option<[f32; 2]> {
        self.v.strokes[self.k.get()..].iter().find_map(|s| s.first().copied())
    }

    fn set(&self, k: usize) {
        self.k.set(k.min(self.v.strokes.len() - 1));
        let (a, b) = self.v.strokes.split_at(self.k.get());
        *self.cmds.borrow_mut() = [polys_to_cmds(a), polys_to_cmds(b)];
        self.paint();
    }

    fn paint(&self) {
        let (w, h) = self.size.get();
        let (z, (px, py), (pw, ph)) = (self.zoom.get(), self.pan.get(), self.v.page_mm);
        let c = board::colors();
        let mut p = Painter::new(w, h);
        p.fill_color(c.paper);
        p.fill_rect(px, py, pw * z, ph * z);
        p.stroke_color(c.line);
        p.stroke_rect(px, py, pw * z, ph * z);
        let blue = rgba(0x2f, 0x6f, 0xed, 1.0);
        for (i, (cmd, color)) in self.cmds.borrow().iter().zip([c.ink, blue]).enumerate() {
            p.stroke_color(color);
            p.width(if i == 0 { 1.2 } else { 1.4 });
            p.stroke_world(cmd, px, py, z);
        }
        if let Some([x, y]) = self.start() {
            let (x, y) = (px + x * z, py + y * z);
            let red = rgba(0xe5, 0x48, 0x4d, 1.0);
            p.stroke_color(red);
            p.width(1.0);
            p.dash(6.0, 4.0);
            p.begin();
            p.move_to(px, y);
            p.line_to(px + pw * z, y);
            p.stroke();
            p.dash(0.0, 0.0);
            p.fill_color(red);
            p.begin();
            p.circle(x, y, 5.5);
            p.fill();
            p.fill_color(rgba(255, 255, 255, 1.0));
            p.begin();
            p.circle(x, y, 2.2);
            p.fill();
        }
        board::show(p, w, h);
    }

    /// 离鼠标最近的一笔。
    fn hit(&self, x: f32, y: f32) -> Option<usize> {
        let (z, (px, py)) = (self.zoom.get(), self.pan.get());
        let (x, y) = ((x - px) / z, (y - py) / z);
        let d = |s: &Vec<[f32; 2]>| {
            let seg = |a: [f32; 2], b: [f32; 2]| {
                let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
                let l = dx * dx + dy * dy;
                let t = if l > 0.0 { (((x - a[0]) * dx + (y - a[1]) * dy) / l).clamp(0.0, 1.0) } else { 0.0 };
                (a[0] + dx * t - x).hypot(a[1] + dy * t - y)
            };
            s.windows(2).map(|w| seg(w[0], w[1])).fold(f32::MAX, f32::min)
        };
        let (i, m) = self.v.strokes.iter().map(d).enumerate().min_by(|a, b| a.1.total_cmp(&b.1))?;
        (m * z < 14.0).then_some(i)
    }

    async fn run(self: Rc<Self>, cmd: ResumeCmd) -> bool {
        if self.busy.replace(true) {
            return false;
        }
        let r = ok(free(move |s| bh_desk::resume::resume_action(s, cmd)).await);
        self.busy.set(false);
        let Some(t) = r else { return false };
        app().apply_tel(t);
        true
    }
}

impl Dialog for Resume {
    fn view(&self) -> View {
        let (k, n) = (self.k.get(), self.v.strokes.len());
        let here = self.there.get() == Some(k);
        let online = app().st.borrow().tel.as_ref().is_some_and(|t| t.port_open);
        let off = self.busy.get();
        let mut cards = vec![plain(vec![
            row(vec![
                C { s: 1.0, ..para(format!("{}，停在 {}。黑色写过了，蓝色接下来写；点一笔就从那一笔开始，滚轮缩放，拖动平移。", self.v.label, self.v.time), 0) },
                btn("near", "看断点").xs(),
                btn("fit", "看整页").xs(),
            ]),
            row(vec![board(390.0, false)]),
            row(vec![
                para(format!("从第 {} 笔开始（共 {n} 笔）", k + 1), 0),
                gap(),
                btn("k-20", "往前 20 笔").xs().off(k == 0),
                btn("k-1", "往前一笔").xs().off(k == 0),
                btn("k1", "往后一笔").xs().off(k + 1 >= n),
                btn("k20", "往后 20 笔").xs().off(k + 1 >= n),
                btn("auto", "自动定位").xs().off(k == self.v.suggest),
            ]),
        ])];
        let why = "机器收到指令会先存着再写，记下的进度比笔尖快一点，所以默认往回退几笔。请对着纸看一眼，起点不对就自己点。";
        let mut rows = vec![row(vec![para(why, 0)])];
        if self.lost.get() {
            rows.push(row(vec![note("连接断开过、报过警或者改过原点，机器已经不知道笔在哪。请先用「手动控制」把笔抬离纸面，再移到这张纸当初的原点上方，纸不要动，然后勾选下面这项。笔一定要抬起来：程序会把现在的高度当成抬笔高度，笔要是还压着纸，下一笔会往下扎。「抬笔」没反应就点「Z+」往上抬。")]));
            rows.push(row(vec![chk("origin", "笔已经抬起，停在原点上方，纸没有动过", self.origin.get()).st(5), gap()]));
        }
        if !online {
            rows.push(row(vec![note("写字机还没连接。可以先关掉这个窗口去连接，断点不会丢，右下角「接着上次写」随时能再打开。")]));
        }
        cards.push(card("落笔之前", vec![], rows));
        View {
            title: "断点续写".into(),
            wide: true,
            cards,
            foot: vec![
                btn("drop", "不要这个断点了").st(3),
                btn("goto", if here { "再移一次" } else { "① 抬笔移到起点上方" }).st(if here { 0 } else { 1 }).off(off || !online || (self.lost.get() && !self.origin.get())),
                btn("run", "② 位置对了，接着写").st(i32::from(here)).off(off || !here),
            ],
            ..Default::default()
        }
    }

    fn act(self: Rc<Self>, id: &str, v: &str) {
        let k = self.k.get() as i64;
        match id {
            "near" => {
                self.near();
                self.paint();
            }
            "fit" => {
                self.fit();
                self.paint();
            }
            "auto" => self.set(self.v.suggest),
            "origin" => self.origin.set(v == "1"),
            "drop" => spawn(async move {
                if !dlg::confirm_with("丢掉断点", "丢掉以后就不能从断点接着写了，只能整页重写。确定不要了吗？", "丢掉", "取消", true).await {
                    return;
                }
                // 笔已经移到起点上方了：先送回原点再丢。不送的话下一页会从半路开始写
                let online = app().st.borrow().tel.as_ref().is_some_and(|t| t.port_open);
                if online && self.there.get().is_some() {
                    self.clone().run(ResumeCmd::Back).await;
                }
                self.there.set(None);
                if self.clone().run(ResumeCmd::Drop).await {
                    dlg::close(&self);
                }
            }),
            "goto" => {
                let stroke = self.k.get();
                let zero = self.lost.get();
                spawn(async move {
                    if self.clone().run(ResumeCmd::Goto { stroke, zero }).await {
                        self.lost.set(false);
                        self.there.set(Some(stroke));
                        if self.gone.get() {
                            // 移的途中关了窗口：关的时候还没移到，没发回原点，现在补上
                            self.run(ResumeCmd::Back).await;
                            return;
                        }
                        app().touch();
                        app().toast("笔正在移到起点上方，停稳后看看位置对不对");
                    }
                });
            }
            "run" => {
                let stroke = self.k.get();
                spawn(async move {
                    if self.clone().run(ResumeCmd::Run { stroke }).await {
                        self.ran.set(true);
                        dlg::close(&self);
                    }
                });
            }
            _ => {
                if let Some(d) = id.strip_prefix('k').and_then(|d| d.parse::<i64>().ok()) {
                    self.set((k + d).max(0) as usize);
                }
            }
        }
    }

    fn blur(self: Rc<Self>) {
        self.drag.set(None);
        board::cursor(1);
    }

    fn canvas(self: Rc<Self>, e: CvEv) {
        match e {
            CvEv::Size(w, h) => {
                self.size.set((w, h));
                self.fit();
            }
            CvEv::Press { x, y, .. } => {
                self.drag.set(Some((x, y, false)));
                return;
            }
            CvEv::Middle(x, y) => {
                self.drag.set(Some((x, y, true)));
                return;
            }
            CvEv::Move(x, y) => {
                let Some((sx, sy, moved)) = self.drag.get() else { return };
                if !moved && (x - sx).hypot(y - sy) < 4.0 {
                    return;
                }
                let (px, py) = self.pan.get();
                self.pan.set((px + x - sx, py + y - sy));
                self.drag.set(Some((x, y, true)));
                board::cursor(2);
            }
            CvEv::Release => {
                board::cursor(1);
                if let Some((x, y, false)) = self.drag.take() {
                    if let Some(i) = self.hit(x, y) {
                        self.set(i);
                        app().touch();
                    }
                }
                return;
            }
            CvEv::Wheel { x, y, dy } => {
                let (z, (px, py)) = (self.zoom.get(), self.pan.get());
                let n = (z * (-dy * 0.0018).exp()).clamp(0.2, 60.0);
                self.pan.set((x - (x - px) / z * n, y - (y - py) / z * n));
                self.zoom.set(n);
            }
            CvEv::Double(..) => return,
        }
        self.paint();
    }

    fn closed(self: Rc<Self>) {
        board::clear();
        self.gone.set(true);
        // 还在移（busy）：等移完那边补发；这时发会因为 busy 被吞掉
        if self.there.get().is_some() && !self.ran.get() && !self.busy.get() {
            // 移过去了又不写，把笔送回原点
            spawn(async move {
                self.run(ResumeCmd::Back).await;
            });
        }
    }
}

pub fn open() {
    spawn(async {
        let Some(v) = ok(call(bh_desk::resume::resume_view).await) else { return };
        if v.strokes.is_empty() {
            return;
        }
        board::clear();
        board::cursor(1);
        board::eat_wheel(true);
        let d = Rc::new(Resume {
            k: Cell::new(v.suggest),
            there: Cell::new(None),
            origin: Cell::new(false),
            lost: Cell::new(v.lost),
            ran: Cell::new(false),
            busy: Cell::new(false),
            gone: Cell::new(false),
            cmds: Default::default(),
            zoom: Cell::new(1.0),
            pan: Cell::new((0.0, 0.0)),
            size: Cell::new((924.0, 388.0)),
            drag: Cell::new(None),
            v,
        });
        d.fit();
        dlg::open(d.clone());
        d.set(d.k.get());
    });
}
