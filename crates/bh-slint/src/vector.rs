//! 图形画板窗口（网页版 `openVectorModal`）。

use crate::app::{app, excel, Sel};
use crate::board;
use crate::dialogs::Vals;
use crate::dlg::{self, CvEv, Dialog, View};
use crate::form::*;
use crate::js::{int_or, num, J};
use crate::painter::{rgba, Painter};
use crate::rt::spawn;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::f64::consts::PI;
use std::rc::Rc;

/// 每毫米像素和毫米原点（画板坐标）。
const K: f64 = 3.2;
const OX: f64 = 24.0;
const OY: f64 = 18.0;
/// 画板坐标的总宽，横向拉伸到窗口实际宽度。
const W: f32 = 780.0;

const TOOLS: [(&str, &str); 5] = [
    ("折线点绘", "折线点绘：在网格画板上依次单击添加顶点（每格 10mm）"),
    ("自由手绘", "自由手绘：按住鼠标左键在画板上自由书写或勾勒线条"),
    ("拖拽矩形", "拖拽矩形：按住左键拖拽拉出任意尺寸矩形"),
    ("拖拽椭圆", "拖拽椭圆：按住左键拖拽拉出椭圆或正圆"),
    ("拖拽直线", "拖拽直线：按住左键从起点拖向终点生成直线段"),
];

type Pts = Vec<[f64; 2]>;

/// 一步撤销要记的：导入的图形、顶点、闭合没有、图形种类。
#[derive(Clone, PartialEq)]
struct Step {
    polys: Option<Vec<Pts>>,
    pts: Pts,
    closed: bool,
    shape: String,
}

struct Vector {
    id: Option<usize>,
    rot: f64,
    raw: Value,
    v: Vals,
    tool: Cell<usize>,
    closed: Cell<bool>,
    /// 多子路径图形（导入的 SVG）：只能整体保留或清空重绘。
    polys: RefCell<Option<Vec<Pts>>>,
    pts: RefCell<Pts>,
    shape: RefCell<String>,
    drag: Cell<Option<[f64; 2]>>,
    size: Cell<(f32, f32)>,
    past: RefCell<Vec<Step>>,
    /// 刚打开时表单里的值。
    start: String,
}

fn read_pts(v: &Value) -> Pts {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| Some([p.get(0)?.as_f64()?, p.get(1)?.as_f64()?]))
        .collect()
}

/// 画板像素 → 毫米，取半毫米；`s` 是横向拉伸。
fn to_mm(x: f32, y: f32, s: f32) -> [f64; 2] {
    let f = |v: f32, o: f64| (((v as f64 - o) / K * 2.0).round() / 2.0).max(0.0);
    [f(x / s, OX), f(y, OY)]
}

fn ellipse(a: [f64; 2], b: [f64; 2]) -> Pts {
    let (cx, cy) = ((a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0);
    let (rx, ry) = (((b[0] - a[0]).abs() / 2.0).max(1.0), ((b[1] - a[1]).abs() / 2.0).max(1.0));
    (0..48)
        .map(|i| {
            let t = i as f64 / 48.0 * PI * 2.0;
            [cx + rx * t.cos(), cy + ry * t.sin()]
        })
        .collect()
}

fn star() -> Pts {
    (0..10)
        .map(|i| {
            let r = if i % 2 == 0 { 26.0 } else { 11.0 };
            let a = -PI / 2.0 + i as f64 * PI / 5.0;
            [30.0 + r * a.cos(), 28.0 + r * a.sin()]
        })
        .collect()
}

impl Vector {
    fn paint(&self) {
        let (full, h) = self.size.get();
        let mut p = Painter::new(full, h);
        let (w, s) = (W, full / W);
        p.stretch_x(s);
        let (kx, ox, oy) = (K as f32, OX as f32, OY as f32);
        p.stroke_color(rgba(120, 140, 170, 0.18));
        p.begin();
        let mut x = ox;
        while x < w {
            p.move_to(x, 0.0);
            p.line_to(x, h);
            x += 10.0 * kx;
        }
        let mut y = oy;
        while y < h {
            p.move_to(0.0, y);
            p.line_to(w, y);
            y += 10.0 * kx;
        }
        p.stroke();
        let accent = board::colors().accent;
        p.stroke_color(accent);
        p.round_caps();
        if let Some(polys) = &*self.polys.borrow() {
            let (mut mx, mut my) = (1.0f64, 1.0f64);
            for q in polys.iter().flatten() {
                (mx, my) = (mx.max(q[0]), my.max(q[1]));
            }
            let k = ((w - 48.0) / mx as f32).min((h - 36.0) / my as f32);
            p.width(1.6);
            p.begin();
            for q in polys {
                for (i, q) in q.iter().enumerate() {
                    let (x, y) = (ox + q[0] as f32 * k, oy + q[1] as f32 * k);
                    if i == 0 { p.move_to(x, y) } else { p.line_to(x, y) }
                }
            }
            p.stroke();
            return board::show(p, full, h);
        }
        let pts = self.pts.borrow();
        if let Some(first) = pts.first() {
            let at = |q: &[f64; 2]| (ox + q[0] as f32 * kx, oy + q[1] as f32 * kx);
            p.width(2.0);
            p.begin();
            let (x, y) = at(first);
            p.move_to(x, y);
            for q in &pts[1..] {
                let (x, y) = at(q);
                p.line_to(x, y);
            }
            if self.closed.get() && pts.len() >= 3 {
                p.close();
            }
            p.stroke();
            if pts.len() <= 24 {
                p.fill_color(rgba(255, 255, 255, 1.0));
                for q in pts.iter() {
                    let (x, y) = at(q);
                    p.begin();
                    p.circle(x, y, 3.8);
                    p.fill_stroke();
                }
            }
        }
        board::show(p, full, h);
    }

    fn step(&self) -> Step {
        Step { polys: self.polys.borrow().clone(), pts: self.pts.borrow().clone(), closed: self.closed.get(), shape: self.shape.borrow().clone() }
    }

    /// 要改图了：先记下现在的样子。
    fn remember(&self) {
        let mut p = self.past.borrow_mut();
        p.push(self.step());
        if p.len() > 200 {
            p.remove(0);
        }
    }

    fn undo(&self) {
        self.drag.set(None);
        let Some(s) = self.past.borrow_mut().pop() else { return };
        *self.polys.borrow_mut() = s.polys;
        *self.pts.borrow_mut() = s.pts;
        *self.shape.borrow_mut() = s.shape;
        self.closed.set(s.closed);
        self.paint();
    }

    /// 换掉全部顶点并重画。
    fn put(&self, pts: Pts, closed: bool) {
        self.remember();
        *self.polys.borrow_mut() = None;
        *self.pts.borrow_mut() = pts;
        self.closed.set(closed);
        self.paint();
    }

    async fn submit(self: Rc<Self>) {
        let Some(_g) = dlg::submitting(&*self) else { return };
        let polys = self.polys.borrow().clone();
        let pts = self.pts.borrow().clone();
        if polys.is_none() && pts.len() < 2 {
            return app().toast("请至少绘制 2 个顶点");
        }
        let raw_shape = |d: &str| Some(self.raw.s("shape")).filter(|s| !s.is_empty()).unwrap_or(d.into());
        let (shape, closed, pts, polys) = match polys {
            Some(p) => (raw_shape("svg"), self.raw.b("closed"), vec![], p),
            None => {
                let x0 = pts.iter().map(|p| p[0]).fold(f64::MAX, f64::min);
                let y0 = pts.iter().map(|p| p[1]).fold(f64::MAX, f64::min);
                let pts = pts.iter().map(|p| [p[0] - x0, p[1] - y0]).collect();
                (self.shape.borrow().clone(), self.closed.get(), pts, vec![])
            }
        };
        let v = &self.v;
        let name = Some(v.s("name").trim().to_string()).filter(|s| !s.is_empty()).unwrap_or("画板图形".into());
        let (id, lw, rot) = (self.id, v.n("lw", 0.4).max(0.1), self.rot as f32);
        let (x, y) = (v.n("x", 25.0) as f32, v.n("y", 30.0) as f32);
        if excel(move |s| bh_desk::excel_upsert_vector(s, id, name, shape, closed, lw, pts, polys, x, y, rot)).await {
            dlg::close(&self);
        }
    }
}

impl Dialog for Vector {
    fn dirty(&self) -> bool {
        !self.past.borrow().is_empty() || self.v.mark() != self.start
    }
    fn key(self: Rc<Self>, k: &str, ctrl: bool, shift: bool) -> bool {
        let z = ctrl && !shift && k.eq_ignore_ascii_case("z");
        if z {
            self.undo();
            app().touch();
        }
        z
    }
    fn view(&self) -> View {
        let v = &self.v;
        let names: Vec<&str> = TOOLS.iter().map(|t| t.0).collect();
        let hint = match &*self.polys.borrow() {
            Some(p) => {
                format!("已载入多子路径图形（共 {} 条子路径）；可直接保存或点「清空重绘」开启交互式绘制。", p.len())
            }
            None => TOOLS[self.tool.get()].1.into(),
        };
        let nf = |id: &str, label: &str, step: f64| nums(id, label, v.s(id)).step(step).live();
        let edit = self.id.is_some();
        View {
            title: if edit { "编辑矢量画板图形" } else { "新建矢量画板图形" }.into(),
            // 画到一半点到窗口外面、按 Esc 别直接丢了
            protect: true,
            cards: vec![
                plain(vec![rowg(
                    5.0,
                    vec![
                        segmini("tool", &names, self.tool.get()),
                        gap(),
                        btn("tri", "正三角").xs(),
                        btn("star", "五角星").xs(),
                        btn("undo", "撤销").xs().ico("undo", 12.0).tip("撤销上一步（Ctrl+Z）").off(self.past.borrow().is_empty()),
                        btn("back", "退回一点").xs(),
                        btn("clear", "清空重绘").xs(),
                        gap(),
                        chk("closed", "闭合首尾", self.closed.get()),
                    ],
                )]),
                plain(vec![row(vec![para(hint, 0)])]),
                plain(vec![row(vec![board(230.0, false)])]),
                plain(grid(
                    4,
                    vec![
                        txt("name", "元素名称", v.s("name")).live(),
                        nf("x", "坐标 X (mm)", 1.0),
                        nf("y", "坐标 Y (mm)", 1.0),
                        nf("lw", "线宽 (mm)", 0.1),
                    ],
                )),
            ],
            foot: vec![btn("cancel", "取消"), btn("ok", if edit { "更新图形" } else { "放入画布" }).st(1)],
            ..Default::default()
        }
    }

    fn act(self: Rc<Self>, id: &str, v: &str) {
        match id {
            "tool" => self.tool.set(int_or(v, 0).clamp(0, 4) as usize),
            "closed" => {
                self.remember();
                self.closed.set(v == "1");
                self.paint();
            }
            "tri" => self.put(vec![[30.0, 2.0], [58.0, 50.0], [2.0, 50.0]], true),
            "star" => self.put(star(), true),
            "back" => {
                if self.polys.borrow().is_none() && !self.pts.borrow().is_empty() {
                    self.remember();
                    self.pts.borrow_mut().pop();
                    self.paint();
                }
            }
            "clear" => self.put(vec![], self.closed.get()),
            "undo" => self.undo(),
            "cancel" => spawn(async move {
                dlg::quit(self).await;
            }),
            "ok" => spawn(self.submit()),
            "enter" => {}
            _ => self.v.set(id, v),
        }
    }

    fn blur(self: Rc<Self>) {
        self.canvas(CvEv::Release);
    }

    fn canvas(self: Rc<Self>, e: CvEv) {
        match e {
            CvEv::Size(w, h) => {
                self.size.set((w, h));
                self.paint();
            }
            CvEv::Press { x, y, .. } => {
                let m = to_mm(x, y, self.size.get().0 / W);
                // 导入的图形不能接着画：随手点一下就全没了，要重画先点「清空重绘」
                if self.polys.borrow().is_some() {
                    return app().toast("这是导入的图形，要重新画请先点「清空重绘」");
                }
                let tool = self.tool.get();
                self.remember();
                *self.shape.borrow_mut() = ["polyline", "polyline", "rect", "ellipse", "line"][tool].into();
                match tool {
                    0 => self.pts.borrow_mut().push(m),
                    1 => {
                        *self.pts.borrow_mut() = vec![m];
                        self.closed.set(false);
                        self.drag.set(Some(m));
                    }
                    _ => self.drag.set(Some(m)),
                }
                self.paint();
                app().touch();
            }
            CvEv::Move(x, y) => {
                let Some(s) = self.drag.get() else { return };
                let m = to_mm(x, y, self.size.get().0 / W);
                let close = match self.tool.get() {
                    1 => {
                        let mut p = self.pts.borrow_mut();
                        if p.last().is_none_or(|l| (m[0] - l[0]).hypot(m[1] - l[1]) >= 0.8) {
                            p.push(m);
                        }
                        false
                    }
                    2 => {
                        *self.pts.borrow_mut() = vec![s, [m[0], s[1]], m, [s[0], m[1]]];
                        true
                    }
                    3 => {
                        *self.pts.borrow_mut() = ellipse(s, m);
                        true
                    }
                    _ => {
                        *self.pts.borrow_mut() = vec![s, m];
                        false
                    }
                };
                if self.closed.replace(close) != close {
                    app().touch();
                }
                self.paint();
            }
            CvEv::Release => {
                // 拖拽类工具只点了一下、没拖开：图没变，不算一步
                if self.drag.take().is_some() {
                    let now = self.step();
                    let same = self.past.borrow().last().is_some_and(|l| l.pts == now.pts && l.closed == now.closed && l.polys == now.polys);
                    if same {
                        self.undo();
                        app().touch();
                    }
                }
            }
            _ => {}
        }
    }

    fn closed(self: Rc<Self>) {
        board::clear();
    }
}

/// 新建（`None`）或修改画板图形。
pub fn open(el: Option<Sel>) {
    board::clear();
    board::cursor(5);
    let raw = el.as_ref().map(|e| (*e.raw).clone()).unwrap_or_default();
    let polys: Vec<Pts> = raw.list("polys").iter().map(read_pts).collect();
    let own = raw.get("pts").map(read_pts).unwrap_or_default();
    let polys = (!polys.is_empty() && own.is_empty()).then_some(polys);
    let g = |k: fn(&Sel) -> f64, d: f64| num(el.as_ref().map_or(d, k));
    let v = json!({
        "name": el.as_ref().map_or(if polys.is_some() { "SVG图形" } else { "画板图形" }, |e| e.name.as_str()),
        "x": g(|e| e.x, 25.0), "y": g(|e| e.y, 30.0), "lw": num(raw.n("lineWidth", 0.4)),
    });
    let pts = match (&polys, own.len()) {
        (Some(_), _) => vec![],
        (_, 2..) => own,
        _ => vec![[0.0, 0.0], [60.0, 0.0], [60.0, 35.0], [0.0, 35.0]],
    };
    let v = Vals::new(v);
    dlg::open(Rc::new(Vector {
        past: RefCell::default(),
        start: v.mark(),
        id: el.as_ref().map(|e| e.id),
        rot: el.as_ref().map_or(0.0, |e| e.rot),
        v,
        tool: Cell::new(0),
        closed: Cell::new(raw.b("closed") || (el.is_none() && polys.is_none())),
        polys: RefCell::new(polys),
        pts: RefCell::new(pts),
        shape: RefCell::new(Some(raw.s("shape")).filter(|s| !s.is_empty()).unwrap_or("polyline".into())),
        drag: Cell::new(None),
        size: Cell::new((804.0, 228.0)),
        raw,
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn board_pixels_snap_to_half_mm() {
        assert_eq!(to_mm(24.0, 18.0, 1.0), [0.0, 0.0]);
        assert_eq!(to_mm((24.0 + 32.0) * 1.2, 18.0 + 3.3, 1.2), [10.0, 1.0]);
        assert_eq!(to_mm(0.0, 0.0, 1.0), [0.0, 0.0], "原点左上方都算 0");
    }

    #[test]
    fn shapes_have_expected_size() {
        let e = ellipse([0.0, 0.0], [40.0, 20.0]);
        assert_eq!(e.len(), 48);
        assert!((e[0][0] - 40.0).abs() < 1e-9 && (e[12][1] - 20.0).abs() < 1e-9);
        assert_eq!(star().len(), 10);
    }
}
