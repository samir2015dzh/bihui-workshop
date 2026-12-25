//! 黑底「实时路径查看器」（网页版 `openPathViewerModal`）。

use crate::app::app;
use crate::board;
use crate::dlg::{self, CvEv, Dialog, View};
use crate::form::*;
use crate::painter::{polys_to_cmds, rgba, Painter};
use crate::rt::{call, sleep, spawn};
use bh_desk::commands_ext::{self as ext, ActiveStreamTraceResp};
use slint::SharedString;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[derive(Default)]
struct PathView {
    tr: RefCell<Option<ActiveStreamTraceResp>>,
    acked: Cell<usize>,
    /// 空移、未写直线、未写圆弧、已写。
    cmds: RefCell<[SharedString; 4]>,
    zoom: Cell<f32>,
    pan: Cell<(f32, f32)>,
    size: Cell<(f32, f32)>,
    drag: Cell<Option<(f32, f32)>>,
    busy: Cell<bool>,
    dead: Cell<bool>,
}

impl PathView {
    fn page(&self) -> (f32, f32) {
        self.tr.borrow().as_ref().map_or((210.0, 297.0), |t| (t.page_width_mm.max(10.0), t.page_height_mm.max(10.0)))
    }

    fn fit(&self) {
        let ((w, h), (pw, ph)) = (self.size.get(), self.page());
        let z = ((w - 48.0) / pw).min((h - 40.0) / ph).max(0.05);
        self.zoom.set(z);
        self.pan.set(((w - pw * z) / 2.0, (h - ph * z) / 2.0));
    }

    /// 刀路或进度变了才重拼路径，平移缩放不用。
    fn rebuild(&self) {
        let tr = self.tr.borrow();
        let ack = self.acked.get() as u32;
        let mut g: [Vec<Vec<[f32; 2]>>; 4] = Default::default();
        for s in tr.iter().flat_map(|t| &t.segs) {
            let i = if s.is_travel {
                0
            } else if s.line_no <= ack {
                3
            } else {
                1 + s.is_arc as usize
            };
            match g[i].last_mut() {
                Some(l) if l.last() == Some(&[s.x0, s.y0]) => l.push([s.x1, s.y1]),
                _ => g[i].push(vec![[s.x0, s.y0], [s.x1, s.y1]]),
            }
        }
        *self.cmds.borrow_mut() = g.map(|p| polys_to_cmds(&p));
    }

    fn paint(&self) {
        let (w, h) = self.size.get();
        let (z, (px, py), (pw, ph)) = (self.zoom.get(), self.pan.get(), self.page());
        let mut p = Painter::new(w, h);
        p.stroke_color(rgba(0x1f, 0x29, 0x37, 1.0));
        p.stroke_rect(px, py, pw * z, ph * z);
        let style = [
            (rgba(0x32, 0x32, 0x32, 1.0), 0.9),
            (rgba(255, 255, 255, 1.0), 1.25),
            (rgba(0, 255, 255, 1.0), 1.35),
            (rgba(0x21, 255, 0, 1.0), 1.5),
        ];
        for (c, (color, lw)) in self.cmds.borrow().iter().zip(style) {
            p.stroke_color(color);
            p.width(lw);
            p.stroke_world(c, px, py, z);
        }
        board::show(p, w, h);
    }

    /// 正在书写就跟实时刀路，否则取当前页预览。
    async fn fetch(self: Rc<Self>, force: bool) {
        if self.busy.replace(true) {
            return;
        }
        let a = app();
        let live = a.st.borrow().tel.as_ref().filter(|t| t.is_streaming).map(|t| (t.stream_run_id, t.acked_line));
        let (had, cur) = self.tr.borrow().as_ref().map_or((false, 0), |t| (true, if t.is_preview { 0 } else { t.run_id }));
        let need = match live {
            Some((run, _)) => run != cur,
            None => !had || cur != 0,
        };
        let mut changed = self.acked.replace(live.map_or(0, |l| l.1)) != self.acked.get();
        if need || force {
            let page = live.is_none().then(|| a.st.borrow().page);
            if let Ok(t) = call(move |s| ext::get_active_stream_trace(s, page)).await {
                *self.tr.borrow_mut() = Some(t);
                changed = true;
                if force || !had {
                    self.fit();
                }
            }
        }
        self.busy.set(false);
        if changed && !self.dead.get() {
            self.rebuild();
            if !crate::dlg::is_open(&*self) {
                return;
            }
            if crate::dlg::paint_ok(&*self) {
                self.paint();
            }
            app().touch();
        }
    }
}

impl Dialog for PathView {
    fn repaint(self: Rc<Self>) {
        self.paint();
    }
    fn view(&self) -> View {
        let stat = match &*self.tr.borrow() {
            Some(t) if !t.segs.is_empty() => {
                let pre = if t.is_preview { "离线预览".into() } else { format!("已确认行 {}", self.acked.get()) };
                format!("{pre} · 最大X：{:.1}mm · 最大Y：{:.1}mm · 节点：{}", t.max_x_mm, t.max_y_mm, t.node_count)
            }
            _ => "等待开始书写任务（或点击「刷新预览」载入当前页刀路）".into(),
        };
        View {
            title: "实时路径查看器（机器刀路与实时进度监控）".into(),
            wide: true,
            cards: vec![plain(vec![
                rowg(
                    6.0,
                    vec![
                        legend(0, "空移 (G0)"),
                        gap().w(0.0),
                        legend(1, "直线书写 (G1)"),
                        gap().w(0.0),
                        legend(2, "圆弧插补 (G2/G3)"),
                        gap().w(0.0),
                        legend(3, "已应答完成"),
                        gap(),
                        lbl(stat),
                        btn("again", "刷新预览").xs(),
                        btn("fit", "居中适应").xs(),
                    ],
                ),
                row(vec![board(410.0, true)]),
            ])],
            foot: vec![btn("ok", "关闭").st(1)],
            ..Default::default()
        }
    }

    fn act(self: Rc<Self>, id: &str, _v: &str) {
        match id {
            "again" => spawn(self.fetch(true)),
            "fit" => {
                self.fit();
                self.paint();
            }
            "ok" => dlg::close(&self),
            _ => {}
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
            CvEv::Press { x, y, .. } | CvEv::Middle(x, y) => {
                self.drag.set(Some((x, y)));
                board::cursor(2);
                return;
            }
            CvEv::Move(x, y) => {
                let Some((sx, sy)) = self.drag.get() else { return };
                let (px, py) = self.pan.get();
                self.pan.set((px + x - sx, py + y - sy));
                self.drag.set(Some((x, y)));
            }
            CvEv::Release => {
                self.drag.set(None);
                board::cursor(1);
                return;
            }
            CvEv::Wheel { x, y, dy } => {
                let (z, (px, py)) = (self.zoom.get(), self.pan.get());
                let n = (z * (-dy * 0.0018).exp()).clamp(0.2, 40.0);
                self.pan.set((x - (x - px) / z * n, y - (y - py) / z * n));
                self.zoom.set(n);
            }
            CvEv::Double(..) => return,
        }
        self.paint();
    }

    fn closed(self: Rc<Self>) {
        self.dead.set(true);
        board::clear();
    }
}

pub fn open() {
    board::clear();
    board::cursor(1);
    board::eat_wheel(true);
    let d = Rc::new(PathView { size: Cell::new((924.0, 408.0)), ..Default::default() });
    d.fit();
    dlg::open(d.clone());
    spawn(async move {
        while !d.dead.get() {
            d.clone().fetch(false).await;
            sleep(350).await;
        }
    });
}
