//! 流程图编辑窗口（网页版 `openFlowModal`）。

use crate::app::{app, excel, Sel};
use crate::board;
use crate::dialogs::Vals;
use crate::dlg::{self, CvEv, Dialog, View};
use crate::flowgeo::{self as geo, Formulas, Pt};
use crate::form::*;
use crate::grab;
use crate::ocr;
use std::sync::Arc;
use crate::js::{int_or, num, num_or, show, J};
use crate::painter::{polys_f64, polys_to_cmds, rgba, Painter};
use crate::app::ok;
use crate::rt::{call, free, spawn};
use crate::CvEdit;
use bh_desk::commands_ext as ext;
use bh_layout::flow::{Diagram, Link, Node, MAX_SIZE_MM};
use serde_json::json;
use slint::SharedString;
use std::cell::{Cell, Ref, RefCell, RefMut};
use std::rc::Rc;

/// 100% 缩放时每毫米像素、画面四周留白、标尺宽度（像素）。
const PX: f64 = 3.0;
const MARGIN: f32 = 16.0;
const RULER: f32 = 26.0;
const UNDO_MAX: usize = 50;

/// 形状、按钮字。
const SHAPES: [(&str, &str); 5] =
    [("round", "+ 圆角框"), ("rect", "+ 矩形"), ("diamond", "+ 菱形"), ("ellipse", "+ 椭圆"), ("header", "+ 双格表头")];
/// 选中连线时浮出来的小工具条：动作、提示。
const TOOLS: [(&str, &str); 7] = [
    ("", "折线"),
    ("curve", "曲线"),
    ("straight", "直线"),
    ("arrow", "箭头"),
    ("dash", "虚线"),
    ("label", "改连线上的字"),
    ("del", "删除连线"),
];
const TOOL: (f32, f32) = (30.0, 26.0);
const FROM_SIDES: [&str; 4] = ["S", "E", "N", "W"];
const TO_SIDES: [&str; 4] = ["N", "W", "S", "E"];
const HINT: &str = "双击方块、连线上的字改文字 · Delete 删除 · Ctrl+Z 撤销 / Ctrl+Y 重做 · Ctrl+滚轮缩放 · 点中连线可改样式，拖圆点改走向（Alt+点删拐点）";

#[derive(Clone)]
enum Grab {
    Node,
    /// 手柄方向（含 n/s/e/w）。
    Size(&'static str),
    Bend(usize, usize),
}

struct Drag {
    grab: Grab,
    /// 按下时的位置和节点框（x、y、w、h）。
    at: Pt,
    from: [f64; 4],
    /// 按下时的整图；真拖起来才压进撤销栈。
    before: Option<Diagram>,
}

struct Edit {
    id: String,
    /// 改的是第几条连线上的字；空的是改节点。
    link: Option<usize>,
    vals: [String; 2],
}

/// 识图没把握的连线（起点、终点）。
type Check = Vec<(String, String)>;

#[derive(Default)]
struct State {
    d: Diagram,
    node: Option<String>,
    link: Option<usize>,
    connect: bool,
    /// 连线模式里已点的起点。
    start: Option<String>,
    zoom: f64,
    grid: bool,
    snap: bool,
    rulers: bool,
    write: bool,
    /// 打开时「输出框内手写字」勾没勾。
    wrote: bool,
    /// 对齐提示线：竖线的 x、横线的 y。
    guides: Vec<(bool, f64)>,
    past: Vec<(Diagram, Check)>,
    future: Vec<(Diagram, Check)>,
    /// 表单里连着改同一项只压一次栈。
    edit_key: String,
    drag: Option<Drag>,
    edit: Option<Edit>,
    status: String,
    /// 后端刀路（毫米坐标的路径字符串）。
    paths: SharedString,
    formulas: Rc<Formulas>,
    busy: bool,
    dirty: bool,
    /// 新连线沿用上次选的线型：走线、没有箭头、虚线。
    brush: (String, bool, bool),
    /// 鼠标停在小工具条的第几个上。
    hot: Option<usize>,
    /// 看得见的最上边（画面像素），工具条不放到它上面去。
    top: f32,
    /// 识图认出来但没把握的连线（起点、终点），标黄等人核对；点一下就算核对过。
    check: Check,
    /// 最近两次按下是不是点在小工具条上：连点工具条不算双击画面。
    taps: [bool; 2],
}

struct Flow {
    id: Option<usize>,
    name: String,
    pos: [f64; 3],
    v: Vals,
    s: RefCell<State>,
    view: Cell<(f32, f32)>,
    dead: Cell<bool>,
    /// 刚打开时的整体缩放。
    scale: String,
}

impl State {
    fn ppm(&self) -> f64 {
        PX * self.zoom
    }
    fn pad(&self) -> f32 {
        MARGIN + if self.rulers { RULER } else { 0.0 }
    }
    fn snap(&self, v: f64) -> f64 {
        if self.snap { v.round() } else { v }
    }
    fn at(&self, x: f32, y: f32) -> Pt {
        let f = |v: f32| (v - self.pad()) as f64 / self.ppm();
        [f(x), f(y)]
    }
    fn cur(&self) -> Option<&Node> {
        geo::node(&self.d, self.node.as_deref()?)
    }
    fn cur_mut(&mut self) -> Option<&mut Node> {
        let id = self.node.as_deref()?;
        self.d.nodes.iter_mut().find(|n| n.id == id)
    }
    fn cur_link(&self) -> Option<&Link> {
        self.d.links.get(self.link?)
    }

    fn push(&mut self, d: Diagram) {
        self.past.push((d, self.check.clone()));
        if self.past.len() > UNDO_MAX {
            self.past.remove(0);
        }
        self.future.clear();
        self.edit_key.clear();
    }
    fn push_now(&mut self) {
        self.push(self.d.clone());
    }

    /// 画面大小（毫米）：至少 210×100，内容外再留 20。
    fn extent(&self) -> Pt {
        let (mut w, mut h) = (geo::PAGE_W, 100.0f64);
        for n in &self.d.nodes {
            (w, h) = (w.max(n.x + n.w + 20.0), h.max(n.y + n.h + 20.0));
        }
        let [bw, bh] = geo::bounds(&self.d);
        if bw > geo::PAGE_W {
            w = w.max(bw + 10.0);
        }
        if bh > geo::PAGE_H {
            h = h.max(bh + 10.0);
        }
        [w, h]
    }

    fn page_px(&self) -> (f32, f32) {
        let [w, h] = self.extent();
        let f = |v: f64| ((v * self.ppm()) as f32 + self.pad() * 2.0).ceil();
        (f(w), f(h))
    }

    fn hit_node(&self, p: Pt) -> Option<&Node> {
        self.d.nodes.iter().rev().find(|n| p[0] >= n.x && p[0] <= n.x + n.w && p[1] >= n.y && p[1] <= n.y + n.h)
    }
    fn hit_link(&self, p: Pt) -> Option<usize> {
        let tol = (4.0 / self.ppm()).max(0.8);
        // 叠在一起时取画在最上面的，和点节点一样
        self.d
            .links
            .iter()
            .rposition(|l| geo::route(&self.d, l).is_some_and(|r| r.windows(2).any(|s| geo::seg_dist(p, s[0], s[1]) < tol)))
            .or_else(|| self.hit_label(p))
    }
    /// 点在哪条连线的字上。
    fn hit_label(&self, p: Pt) -> Option<usize> {
        self.d.links.iter().rposition(|l| {
            let t = l.label.trim();
            let Some(r) = geo::route(&self.d, l).filter(|_| !t.is_empty()) else { return false };
            let [x, y] = geo::label_at(&r);
            let half = bh_layout::flow::estimate_width_mm(t, geo::LABEL_MM) / 2.0 + 0.5;
            (p[0] - x).abs() <= half && (y - 1.5 - geo::LABEL_MM..=y - 0.9).contains(&p[1])
        })
    }
    /// 选中连线上离得最近的拐点。
    fn hit_bend(&self, p: Pt) -> Option<usize> {
        let b = geo::bends(&self.d, self.cur_link()?);
        let dist = |q: &Pt| (p[0] - q[0]).hypot(p[1] - q[1]);
        let (i, d) = b.iter().map(dist).enumerate().min_by(|a, b| a.1.total_cmp(&b.1))?;
        (d <= 5.0 / self.ppm()).then_some(i)
    }
    /// 小工具条左上角（画面像素）：挂在线中点上方，放不下就挪到下方。
    fn tools_at(&self) -> Option<(f32, f32)> {
        let r = geo::route(&self.d, self.cur_link()?)?;
        let (k, pad) = (self.ppm(), self.pad());
        let [mx, my] = geo::label_at(&r);
        let (w, h) = (TOOL.0 * TOOLS.len() as f32 + 8.0, TOOL.1 + 8.0);
        let (pw, _) = self.page_px();
        let (x, y) = (pad + (mx * k) as f32 - w / 2.0, pad + (my * k) as f32);
        let y = if y - h - 18.0 >= self.top { y - h - 18.0 } else { y + 18.0 };
        Some((x.clamp(pad, (pw - w - 4.0).max(pad)).round(), y.round()))
    }
    /// 点在小工具条上：`Some(None)` 是点到了边上。
    fn hit_tool(&self, x: f32, y: f32) -> Option<Option<usize>> {
        let (tx, ty) = self.tools_at()?;
        let (dx, dy) = (x - tx - 4.0, y - ty - 4.0);
        if dx < -4.0 || dy < -4.0 || dx > TOOL.0 * TOOLS.len() as f32 + 4.0 || dy > TOOL.1 + 4.0 {
            return None;
        }
        let i = (dx / TOOL.0).floor();
        Some((i >= 0.0 && (i as usize) < TOOLS.len() && (0.0..TOOL.1).contains(&dy)).then_some(i as usize))
    }
    fn use_tool(&mut self, i: usize) {
        let Some(li) = self.link.filter(|i| *i < self.d.links.len()) else { return };
        let (id, name) = TOOLS[i];
        if id == "del" {
            self.delete();
            return;
        }
        let mut l = self.d.links[li].clone();
        match id {
            "arrow" => l.no_arrow = !l.no_arrow,
            "dash" => l.dash = !l.dash,
            "label" => return,
            _ if l.line == id => return,
            _ => {
                // 几种走线的拐点含义不同，换了就从头走
                l.line = id.into();
                l.bends.clear();
            }
        }
        self.push_now();
        self.brush = (l.line.clone(), l.no_arrow, l.dash);
        self.status = match id {
            "arrow" if l.no_arrow => "连线去掉了箭头".into(),
            "arrow" => "连线加上了箭头".into(),
            "dash" if l.dash => "连线改成虚线".into(),
            "dash" => "连线改成实线".into(),
            _ => format!("连线改成{name}；新加的连线也用{name}"),
        };
        self.d.links[li] = l;
    }

    fn hit_handle(&self, p: Pt) -> Option<&'static str> {
        let tol = (7.0 / self.ppm()).max(1.8);
        handles(self.cur()?).into_iter().find(|(_, q)| (p[0] - q[0]).abs() <= tol && (p[1] - q[1]).abs() <= tol).map(|h| h.0)
    }

    /// 接着最大的 nN 编号发新编号。
    fn next_id(&self) -> String {
        let max = self.d.nodes.iter().filter_map(|n| n.id.strip_prefix('n')?.parse::<u64>().ok()).filter(|n| *n < u64::MAX).max().unwrap_or(0);
        format!("n{}", max + 1)
    }

    /// 把拖着的节点按边和中线对齐到别的节点（1.5mm 内最近的一条），并记下提示线。
    fn align(&mut self, i: usize, vertical: bool) {
        let span = |n: &Node| if vertical { [n.x, n.x + n.w / 2.0, n.x + n.w] } else { [n.y, n.y + n.h / 2.0, n.y + n.h] };
        let mine = span(&self.d.nodes[i]);
        let others = self.d.nodes.iter().enumerate().filter(|o| o.0 != i).flat_map(|o| span(o.1));
        let hit = others
            .flat_map(|b| mine.map(|a| (a, b)))
            .filter(|(a, b)| (a - b).abs() <= 1.5 && mine[0] + b - a >= 0.0)
            .min_by(|p, q| (p.0 - p.1).abs().total_cmp(&(q.0 - q.1).abs()));
        if let Some((a, b)) = hit {
            let n = &mut self.d.nodes[i];
            *(if vertical { &mut n.x } else { &mut n.y }) += b - a;
            self.guides.push((vertical, b));
        }
    }

    /// 拖到 `p`；返回这次有没有动东西。
    fn drag_to(&mut self, p: Pt) -> bool {
        let Some(mut g) = self.drag.take() else { return false };
        let (dx, dy) = (p[0] - g.at[0], p[1] - g.at[1]);
        let k = self.ppm();
        if g.before.is_some() && dx.abs() * k < 2.0 && dy.abs() * k < 2.0 {
            // 手抖不算拖
            self.drag = Some(g);
            return false;
        }
        if let Some(d) = g.before.take() {
            self.push(d);
        }
        let [x0, y0, w0, h0] = g.from;
        match g.grab.clone() {
            Grab::Size(dir) => {
                let (mut x, mut y, mut w, mut h) = (x0, y0, w0, h0);
                if dir.contains('e') {
                    w = self.snap(w0 + dx).max(10.0);
                }
                if dir.contains('s') {
                    h = self.snap(h0 + dy).max(8.0);
                }
                if dir.contains('w') {
                    x = self.snap(x0 + dx).min(x0 + w0 - 10.0).max(0.0);
                    w = x0 + w0 - x;
                }
                if dir.contains('n') {
                    y = self.snap(y0 + dy).min(y0 + h0 - 8.0).max(0.0);
                    h = y0 + h0 - y;
                }
                let Some(n) = self.cur_mut() else { return false };
                (n.x, n.y, n.w, n.h) = (x, y, w, h);
                self.status = format!("尺寸 {} × {} mm", w.round(), h.round());
            }
            Grab::Bend(li, bi) => {
                let q = [self.snap(p[0]).max(0.0), self.snap(p[1]).max(0.0)];
                let Some(auto) = self.d.links.get(li).map(|l| geo::bends(&self.d, l)) else { return false };
                // 第一次拖：自动拐点落成手工拐点
                let l = &mut self.d.links[li];
                l.bends = auto;
                let n = l.bends.len();
                let Some(b) = l.bends.get_mut(bi) else { return false };
                *b = q;
                self.status = format!("拐点 {}/{n} X:{} Y:{} mm", bi + 1, q[0].round(), q[1].round());
            }
            Grab::Node => {
                let Some(i) = self.d.nodes.iter().position(|n| Some(&n.id) == self.node.as_ref()) else { return false };
                let to = [self.snap(x0 + dx).max(0.0), self.snap(y0 + dy).max(0.0)];
                (self.d.nodes[i].x, self.d.nodes[i].y) = (to[0], to[1]);
                self.guides.clear();
                self.align(i, true);
                self.align(i, false);
                let n = &self.d.nodes[i];
                self.status = format!("X:{} Y:{} mm", n.x.round(), n.y.round());
            }
        }
        self.drag = Some(g);
        true
    }

    /// 双击连线：在最近那段上加一个拐点。
    fn add_bend(&mut self, p: Pt) -> bool {
        let Some(li) = self.hit_link(p) else { return false };
        self.push_now();
        let auto = geo::bends(&self.d, &self.d.links[li]);
        self.d.links[li].bends = auto;
        let r = geo::ctrl(&self.d, &self.d.links[li]).unwrap_or_default();
        let near = r.windows(2).map(|s| geo::seg_dist(p, s[0], s[1])).enumerate().min_by(|a, b| a.1.total_cmp(&b.1));
        let q = [self.snap(p[0]), self.snap(p[1])];
        let b = &mut self.d.links[li].bends;
        b.insert(near.map_or(0, |x| x.0).min(b.len()), q);
        self.status = format!("连线加了拐点（现在 {} 个；拖它可改位置，Alt+点可删）", b.len());
        (self.link, self.node) = (Some(li), None);
        true
    }

    fn remove_bend(&mut self, bi: usize) {
        let Some(li) = self.link.filter(|i| *i < self.d.links.len()) else { return };
        let auto = geo::bends(&self.d, &self.d.links[li]);
        if bi >= auto.len() {
            return;
        }
        self.push_now();
        let b = &mut self.d.links[li].bends;
        *b = auto;
        b.remove(bi);
        self.status = format!("删了拐点（剩 {} 个）", b.len());
    }

    /// 换成另一张图（撤销、重做、打开）。
    fn restore(&mut self, d: Diagram, check: Check) {
        (self.d, self.check) = (d, check);
        self.node = self.node.take().filter(|id| geo::node(&self.d, id).is_some());
        self.link = None;
        self.guides.clear();
        self.drag = None;
        self.edit_key.clear();
    }

    fn delete(&mut self) -> bool {
        // 正拖着拐点时删：下标会指到下一条线上
        self.drag = None;
        if let Some(i) = self.link.filter(|i| *i < self.d.links.len()) {
            self.push_now();
            self.d.links.remove(i);
            self.link = None;
            self.status = "已删除连线".into();
        } else if let Some(id) = self.cur().map(|n| n.id.clone()) {
            self.push_now();
            self.d.nodes.retain(|n| n.id != id);
            self.d.links.retain(|l| l.from != id && l.to != id);
            self.node = None;
            self.status = "已删除节点（连同它的连线）".into();
        } else {
            self.status = "先点选一个节点或一条连线".into();
            return false;
        }
        true
    }

    /// 连线模式里点了一下；返回有没有连上。
    fn connect_click(&mut self, p: Pt) -> bool {
        let Some(hit) = self.hit_node(p).map(|n| n.id.clone()) else {
            self.start = None;
            self.status = "连线模式：未点中节点，已取消起点".into();
            return false;
        };
        let Some(from) = self.start.take() else {
            self.status = format!("连线起点已选：{hit}，请点击终点节点");
            self.node = Some(hit.clone());
            self.start = Some(hit);
            return false;
        };
        let (Some(a), Some(b)) = (geo::node(&self.d, &from), geo::node(&self.d, &hit)) else { return false };
        if from == hit {
            self.status = format!("起点已经是 {hit}，请点另一个框当终点（点空白处取消）");
            self.start = Some(from);
            return false;
        }
        let (fs, ts) = geo::sides(a, b);
        self.push_now();
        self.add_link(&from, &hit, fs, ts, "");
        self.status = format!("已连接 {from} ({fs}) → {hit} ({ts})");
        true
    }

    fn add_link(&mut self, from: &str, to: &str, fs: &str, ts: &str, label: &str) {
        let s = |x: &str| x.to_string();
        let (line, no_arrow, dash) = self.brush.clone();
        self.d.links.push(Link { from: s(from), to: s(to), from_side: s(fs), to_side: s(ts), label: s(label), bends: vec![], line, no_arrow, dash });
        (self.link, self.node) = (Some(self.d.links.len() - 1), None);
    }
}

fn handles(n: &Node) -> [(&'static str, Pt); 8] {
    let (x, y, w, h) = (n.x, n.y, n.w, n.h);
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    [
        ("nw", [x, y]),
        ("n", [cx, y]),
        ("ne", [x + w, y]),
        ("e", [x + w, cy]),
        ("se", [x + w, y + h]),
        ("s", [cx, y + h]),
        ("sw", [x, y + h]),
        ("w", [x, cy]),
    ]
}

// ==================== 画面 ====================

impl State {
    fn draw(&self) -> Painter {
        let c = board::colors();
        let (w, h) = self.page_px();
        let (k, pad) = (self.ppm() as f32, self.pad());
        let [ew, eh] = self.extent();
        let at = |p: Pt| (pad + p[0] as f32 * k, pad + p[1] as f32 * k);
        let mut p = Painter::new(w, h);
        let half = |v: f32| v.round() + 0.5;
        if self.grid {
            p.stroke_color(c.line);
            p.begin();
            let (right, bottom) = at([ew, eh]);
            for i in 0..=(ew / 10.0) as i32 {
                let x = half(at([i as f64 * 10.0, 0.0]).0);
                p.move_to(x, pad);
                p.line_to(x, bottom);
            }
            for i in 0..=(eh / 10.0) as i32 {
                let y = half(at([0.0, i as f64 * 10.0]).1);
                p.move_to(pad, y);
                p.line_to(right, y);
            }
            p.stroke();
        }
        p.save();
        p.round_caps();
        p.stroke_color(c.ink);
        p.width(1.35);
        p.stroke_world(&self.paths, pad, pad, k);
        p.restore();
        if !self.write {
            self.draw_texts(&mut p, &c, at, k);
        }
        if !self.guides.is_empty() {
            p.save();
            p.stroke_color(rgba(0xe0, 0x62, 0x92, 1.0));
            p.dash(4.0, 4.0);
            p.begin();
            for (vertical, v) in &self.guides {
                let (a, b) = if *vertical { ([*v, 0.0], [*v, eh]) } else { ([0.0, *v], [ew, *v]) };
                line(&mut p, &[a, b], at);
            }
            p.stroke();
            p.restore();
        }
        self.draw_marks(&mut p, &c, at, k);
        if self.rulers {
            self.draw_rulers(&mut p, &c, at, (w, h));
        }
        p
    }

    /// 不输出手写字时后端刀路里没有文字和箭头，这里补画示意。
    fn draw_texts(&self, p: &mut Painter, c: &board::Colors, at: impl Fn(Pt) -> (f32, f32) + Copy, k: f32) {
        let size = |mm: f64| (mm as f32 * k).round().max(8.0);
        p.save();
        p.fill_color(c.ink);
        p.stroke_color(c.ink);
        for n in &self.d.nodes {
            for (b, t) in geo::texts(n) {
                if let Some(f) = geo::formula_outline(t, b, n.align, &self.formulas) {
                    p.width((0.2 * k).max(0.5));
                    p.begin();
                    for s in &f {
                        line(p, s, at);
                        p.close();
                    }
                    p.fill_stroke();
                    continue;
                }
                if let Some(m) = geo::mixed(t, b, n.align, &self.formulas) {
                    p.width((0.2 * k).max(0.5));
                    p.begin();
                    for s in &m.paths {
                        line(p, s, at);
                        p.close();
                    }
                    p.fill_stroke();
                    p.font(size(m.size_mm), 400);
                    p.text_align(0);
                    for (q, c) in &m.chars {
                        let (x, y) = at(*q);
                        p.text(c.encode_utf8(&mut [0; 4]), x, y);
                    }
                    continue;
                }
                let t = if t.is_empty() && n.shape != "header" { &n.id } else { t };
                // 和写出来的同一个排法：长字按框宽折行，装不下就缩字号（以前画面上被截断，写出来也缺字）
                let tb = geo::text_block(t, b);
                p.font(size(tb.size_mm), 400);
                p.text_align(n.align);
                for (y, t) in geo::block_baselines(b[1], b[3], &tb).zip(&tb.lines) {
                    let (x, y) = at([geo::text_x(b[0], b[2], n.align), y]);
                    p.text(t, x, y);
                }
            }
        }
        p.font(size(geo::LABEL_MM), 400);
        p.text_center(true);
        for l in &self.d.links {
            let Some(r) = geo::route(&self.d, l) else { continue };
            if let Some(a) = geo::head(l, &r) {
                p.fill_color(c.ink);
                p.begin();
                line(p, &a, at);
                p.close();
                p.fill();
            }
            if !l.label.trim().is_empty() {
                let [x, y] = geo::label_at(&r);
                let (x, y) = at([x, y - 1.0]);
                p.fill_color(c.muted);
                p.text(&l.label, x, y);
            }
        }
        p.restore();
    }

    /// 选中框、缩放手柄、连线起点、选中连线和拐点。
    fn draw_marks(&self, p: &mut Painter, c: &board::Colors, at: impl Fn(Pt) -> (f32, f32) + Copy, k: f32) {
        let frame = |p: &mut Painter, n: &Node, out: f32| {
            let (x, y) = at([n.x, n.y]);
            p.stroke_rect(x - out, y - out, n.w as f32 * k + out * 2.0, n.h as f32 * k + out * 2.0);
        };
        let square = |p: &mut Painter, x: f32, y: f32| {
            p.begin();
            p.rect(x - 3.5, y - 3.5, 7.0, 7.0);
            p.fill_stroke();
        };
        p.fill_color(c.paper);
        if let Some(n) = self.cur() {
            p.stroke_color(c.accent);
            p.width(1.4);
            p.dash(4.0, 3.0);
            frame(p, n, 2.0);
            p.dash(0.0, 0.0);
            p.width(1.3);
            for (_, q) in handles(n) {
                let (x, y) = at(q);
                square(p, x, y);
            }
        }
        if let Some(n) = self.start.as_deref().and_then(|id| geo::node(&self.d, id)) {
            p.stroke_color(rgba(0x10, 0xb9, 0x81, 1.0));
            p.width(2.0);
            frame(p, n, 3.0);
        }
        if !self.check.is_empty() {
            p.stroke_color(rgba(0xf5, 0xb4, 0x00, 0.85));
            p.width(4.0);
            for l in self.d.links.iter().filter(|l| self.check.iter().any(|(f, t)| *f == l.from && *t == l.to)) {
                if let Some(r) = geo::route(&self.d, l) {
                    p.begin();
                    line(p, &r, at);
                    p.stroke();
                }
            }
        }
        if let Some((l, r)) = self.cur_link().and_then(|l| Some((l, geo::route(&self.d, l)?))) {
            p.stroke_color(c.accent);
            p.width(2.4);
            p.begin();
            if l.dash {
                bh_layout::flow::dashes(&r).iter().for_each(|d| line(p, d, at));
            } else {
                line(p, &r, at);
            }
            p.stroke();
            p.width(1.0);
            for q in geo::bends(&self.d, l) {
                let (x, y) = at(q);
                p.begin();
                p.circle(x.round(), y.round(), 4.0);
                p.fill_stroke();
            }
            self.draw_tools(p, c, l);
        }
    }

    fn draw_tools(&self, p: &mut Painter, c: &board::Colors, l: &Link) {
        let Some((x, y)) = self.tools_at() else { return };
        p.save();
        p.begin();
        p.round_rect(x, y, TOOL.0 * TOOLS.len() as f32 + 8.0, TOOL.1 + 8.0, 8.0);
        p.fill_color(c.panel_subtle);
        p.stroke_color(c.line);
        p.width(1.0);
        p.fill_stroke();
        for (i, (id, _)) in TOOLS.iter().enumerate() {
            let (cx, cy) = (x + 4.0 + TOOL.0 * (i as f32 + 0.5), y + 4.0 + TOOL.1 / 2.0);
            let on = match *id {
                "arrow" => !l.no_arrow,
                "dash" => l.dash,
                "del" => false,
                k => l.line == k,
            };
            if on || self.hot == Some(i) {
                p.begin();
                p.round_rect(cx - TOOL.0 / 2.0 + 1.0, cy - TOOL.1 / 2.0, TOOL.0 - 2.0, TOOL.1, 5.0);
                p.fill_color(c.accent.with_alpha(if on { 0.2 } else { 0.08 }));
                p.fill();
            }
            p.stroke_color(if on { c.accent } else { c.muted });
            p.width(1.6);
            p.round_caps();
            p.begin();
            let at = |q: Pt| (cx + q[0] as f32, cy + q[1] as f32);
            match *id {
                "" => line(p, &[[-7.0, -5.0], [0.0, -5.0], [0.0, 5.0], [7.0, 5.0]], at),
                "curve" => {
                    p.move_to(cx - 7.0, cy + 5.0);
                    p.cubic_to((cx + 1.0, cy + 5.0), (cx - 1.0, cy - 5.0), (cx + 7.0, cy - 5.0));
                }
                "straight" => line(p, &[[-7.0, 5.0], [7.0, -5.0]], at),
                "arrow" => {
                    line(p, &[[-7.0, 0.0], [7.0, 0.0]], at);
                    line(p, &[[2.5, -4.5], [7.0, 0.0], [2.5, 4.5]], at);
                }
                "dash" => {
                    for d in [-8.0, -2.0, 4.0] {
                        line(p, &[[d, 0.0], [d + 3.5, 0.0]], at);
                    }
                }
                "label" => {
                    line(p, &[[-5.0, -5.0], [5.0, -5.0]], at);
                    line(p, &[[0.0, -5.0], [0.0, 5.0]], at);
                }
                _ => {
                    line(p, &[[-4.5, -4.5], [4.5, 4.5]], at);
                    line(p, &[[-4.5, 4.5], [4.5, -4.5]], at);
                }
            }
            p.stroke();
        }
        p.restore();
    }

    /// 顶边和左边的毫米标尺：10mm 短刻度，50mm 长刻度带数字。
    fn draw_rulers(&self, p: &mut Painter, c: &board::Colors, at: impl Fn(Pt) -> (f32, f32), (w, h): (f32, f32)) {
        let [ew, eh] = self.extent();
        let r = RULER;
        p.fill_color(c.panel_subtle);
        p.fill_rect(0.0, 0.0, w, r);
        p.fill_rect(0.0, 0.0, r, h);
        p.width(1.0);
        p.stroke_color(c.line);
        p.begin();
        p.move_to(r, r - 0.5);
        p.line_to(w, r - 0.5);
        p.move_to(r - 0.5, r);
        p.line_to(r - 0.5, h);
        p.stroke();
        p.stroke_color(c.muted);
        p.fill_color(c.muted);
        p.font(10.0, 400);
        p.text_align(0);
        p.begin();
        let mut labels = Vec::new();
        for i in 0..=(ew / 10.0) as i32 {
            let x = at([i as f64 * 10.0, 0.0]).0.round() + 0.5;
            let big = i % 5 == 0;
            p.move_to(x, r - if big { 10.0 } else { 5.0 });
            p.line_to(x, r);
            if big {
                labels.push((i * 10, x + 2.0, r - 12.0));
            }
        }
        for i in 0..=(eh / 10.0) as i32 {
            let y = at([0.0, i as f64 * 10.0]).1.round() + 0.5;
            let big = i % 5 == 0;
            p.move_to(r - if big { 10.0 } else { 5.0 }, y);
            p.line_to(r, y);
            if big {
                labels.push((i * 10, 2.0, y + 11.0));
            }
        }
        p.stroke();
        for (v, x, y) in labels {
            p.text(&v.to_string(), x, y);
        }
        p.fill_color(c.panel_subtle);
        p.fill_rect(0.0, 0.0, r - 1.0, r - 1.0);
    }
}

fn line(p: &mut Painter, pts: &[Pt], at: impl Fn(Pt) -> (f32, f32)) {
    for (i, q) in pts.iter().enumerate() {
        let (x, y) = at(*q);
        if i == 0 { p.move_to(x, y) } else { p.line_to(x, y) }
    }
}

// ==================== 窗口 ====================

async fn load_formulas(d: &Diagram, old: &Formulas) -> Formulas {
    let mut map = Formulas::new();
    for f in geo::formulas(d) {
        let key = geo::formula_key(&f);
        let r = match old.get(&key) {
            // 排不出来的也记着，不用每动一下就重排一次
            Some(r) => r.clone(),
            None => call(move |_| bh_desk::excel_preview_formula(f.0, f.1)).await.ok().filter(|r| !r.paths.is_empty()),
        };
        map.insert(key, r);
    }
    map
}

impl Flow {
    fn s(&self) -> Ref<'_, State> {
        self.s.borrow()
    }
    fn m(&self) -> RefMut<'_, State> {
        self.s.borrow_mut()
    }

    fn report(&self, t: impl Into<String>) {
        self.m().status = t.into();
        app().touch();
    }

    fn paint(&self) {
        if self.dead.get() {
            return;
        }
        let s = self.s();
        let (w, h) = s.page_px();
        board::show(s.draw(), w, h);
    }

    /// 重取后端刀路；拖动时请求合并，进行中只记一笔，回来再补。
    fn refresh(self: &Rc<Self>) {
        self.paint();
        {
            let mut s = self.m();
            if s.busy {
                s.dirty = true;
                return;
            }
            s.busy = true;
        }
        let me = self.clone();
        spawn(async move {
            loop {
                let (json, write) = {
                    let mut s = me.m();
                    s.dirty = false;
                    (s.d.to_json(), s.write)
                };
                let r = call(move |s| bh_desk::excel_preview_flow(s, json, Some(write))).await;
                match r {
                    Ok(r) => me.m().paths = polys_to_cmds(&polys_f64(&r.paths)),
                    // 画不出来时留着上一次的画面，别让整张图凭空没了
                    Err(e) => me.report(format!("画面没更新：{e}")),
                }
                if !write {
                    let (d, old) = (me.s().d.clone(), me.s().formulas.clone());
                    let map = load_formulas(&d, &old).await;
                    me.m().formulas = Rc::new(map);
                }
                if !me.s().dirty || me.dead.get() {
                    break;
                }
            }
            me.m().busy = false;
            if !crate::dlg::is_open(&*me) {
                return;
            }
            if crate::dlg::paint_ok(&*me) {
                me.paint();
            }
        });
    }

    /// 选中的节点变了：表单换成它的值。
    fn sync(&self) {
        let s = self.s();
        let c = s.cur();
        self.v.set("ntext", c.map_or("", |n| &n.text));
        self.v.set("nright", c.map_or("", |n| &n.right));
        self.v.set("nw", show(c.map_or(38.0, |n| n.w)));
        self.v.set("nh", show(c.map_or(14.0, |n| n.h)));
        self.v.set("ndash", if c.is_some_and(|n| n.dash) { "1" } else { "0" });
        drop(s);
        app().touch();
    }

    /// 图动过了：表单、刀路、画面一起更新。
    fn changed(self: &Rc<Self>) {
        self.sync();
        self.refresh();
    }

    fn close_edit(self: &Rc<Self>, commit: bool) {
        let Some(e) = self.m().edit.take() else { return };
        board::edits(vec![]);
        let mut s = self.m();
        if let Some(li) = e.link {
            let t = e.vals[0].replace('\n', " ").trim().to_string();
            if commit && s.d.links.get(li).is_some_and(|l| l.label != t) {
                s.push_now();
                s.d.links[li].label = t;
                s.status = "已改连线上的字".into();
                drop(s);
                self.changed();
            }
            return;
        }
        let Some(n) = s.d.nodes.iter().find(|n| n.id == e.id) else { return };
        let header = n.shape == "header";
        if !commit || (e.vals[0] == n.text && (!header || e.vals[1] == n.right)) {
            return;
        }
        s.push_now();
        if let Some(n) = s.d.nodes.iter_mut().find(|n| n.id == e.id) {
            let [a, b] = e.vals;
            n.text = a;
            if header {
                n.right = b;
            }
        }
        s.status = "已改文字".into();
        drop(s);
        self.changed();
    }

    fn open_edit(self: &Rc<Self>, id: &str) {
        self.close_edit(true);
        let mut s = self.m();
        let (k, pad) = (s.ppm(), s.pad());
        let Some(n) = geo::node(&s.d, id) else { return };
        let header = n.shape == "header";
        let boxes = geo::texts(n)
            .iter()
            .enumerate()
            .map(|(i, (b, t))| CvEdit {
                id: slint::format!("d.ed{i}"),
                x: pad + (b[0] * k) as f32,
                y: pad + (b[1] * k) as f32,
                w: ((b[2] * k) as f32).max(64.0),
                h: ((b[3] * k) as f32).max(40.0),
                text: (*t).into(),
            })
            .collect();
        let e = Edit { id: id.into(), link: None, vals: [n.text.clone(), n.right.clone()] };
        s.edit = Some(e);
        let what = if header { "改左右两格文字" } else { "改框内文字" };
        s.status = format!("{what}：回车换行，Ctrl+回车确定，Esc 取消");
        drop(s);
        board::edits(boxes);
        app().touch();
    }

    /// 就地改连线上的字（「是」「否」）。
    fn open_label(self: &Rc<Self>, li: usize) {
        self.close_edit(true);
        let mut s = self.m();
        let (k, pad) = (s.ppm(), s.pad());
        let Some(l) = s.d.links.get(li) else { return };
        let Some(r) = geo::route(&s.d, l) else { return };
        let ([x, y], text) = (geo::label_at(&r), l.label.clone());
        let (w, h) = (120.0, 28.0);
        let b = CvEdit {
            id: "d.ed0".into(),
            x: (pad + (x * k) as f32 - w / 2.0).max(0.0),
            y: (pad + (y * k) as f32 - h - 2.0).max(0.0),
            w,
            h,
            text: text.as_str().into(),
        };
        (s.link, s.node) = (Some(li), None);
        s.edit = Some(Edit { id: String::new(), link: Some(li), vals: [text, String::new()] });
        s.status = "改连线上的字：回车确定，清空就是不写字，Esc 取消".into();
        drop(s);
        self.sync();
        self.paint();
        board::edits(vec![b]);
    }

    fn set_tool(&self, connect: bool) {
        let mut s = self.m();
        s.connect = connect;
        s.start = None;
        if connect {
            s.status = "连线模式：请先点击起点节点，再点击终点节点（Esc 返回选择模式）".into();
        }
        drop(s);
        board::cursor(if connect { 5 } else { 0 });
        self.paint();
        app().touch();
    }

    /// 缩放；`at` 是画面里不动的那一点，没给就用可见区正中。
    fn set_zoom(self: &Rc<Self>, z: f64, at: Option<(f32, f32)>) {
        let (sx, sy) = board::scroll();
        let view = self.view.get();
        let (x, y) = at.unwrap_or((sx + view.0 / 2.0, sy + view.1 / 2.0));
        let (page, to) = {
            let mut s = self.m();
            let mm = s.at(x, y);
            s.zoom = z.clamp(0.5, 3.0);
            let f = |mm: f64| s.pad() + (mm * s.ppm()) as f32;
            (s.page_px(), (f(mm[0]) - (x - sx), f(mm[1]) - (y - sy)))
        };
        self.close_edit(true);
        self.paint();
        board::scroll_to(to.0, to.1, view, page);
        app().touch();
    }

    /// 编辑区里一个块都看不到（刚布局完图在纸张中间、刚加的块在上面……）就滚过去，免得以为图没了。
    /// `new` 为真时要看得见的是现在选中的那一块。
    fn reveal(&self, new: bool) {
        let view = self.view.get();
        let (sx, sy) = board::scroll();
        let s = self.s();
        let f = |mm: f64| s.pad() + (mm * s.ppm()) as f32;
        // 中心在画面里才算，只露一条边的不算
        let sees = |n: &Node| {
            let (x, y) = (f(n.x + n.w / 2.0) - sx, f(n.y + n.h / 2.0) - sy);
            x > 0.0 && x < view.0 && y > 0.0 && y < view.1
        };
        let want: Vec<&Node> = if new { s.cur().into_iter().collect() } else { s.d.nodes.iter().collect() };
        if want.is_empty() || view.1 <= 0.0 || want.iter().any(|n| sees(n)) {
            return;
        }
        let (x, y) = want.iter().fold((f64::MAX, f64::MAX), |a, n| (a.0.min(n.x), a.1.min(n.y)));
        let (to, page) = ((f(x) - 30.0, f(y) - 30.0), s.page_px());
        drop(s);
        // 横向本来就看得到的不动
        let keep = to.0 >= sx && to.0 < sx + view.0;
        board::scroll_to(if keep { sx } else { to.0 }, to.1, view, page);
    }

    fn undo(self: &Rc<Self>, back: bool) {
        self.close_edit(true);
        let mut s = self.m();
        let next = if back { s.past.pop() } else { s.future.pop() };
        let Some((d, check)) = next else {
            let t = if back { "没有可撤销的操作" } else { "没有可重做的操作" };
            s.status = t.into();
            drop(s);
            return app().toast(t);
        };
        let now = (s.d.clone(), s.check.clone());
        if back { s.future.push(now) } else { s.past.push(now) }
        s.restore(d, check);
        s.status = if back { format!("已撤销（可撤销 {} 步）", s.past.len()) } else { "已重做".into() };
        drop(s);
        self.changed();
        self.reveal(false);
    }

    fn delete(self: &Rc<Self>) {
        self.close_edit(true);
        let hit = self.m().delete();
        if hit {
            self.changed();
        } else {
            app().touch();
        }
    }

    fn layout(self: &Rc<Self>, i: i64) {
        let mut s = self.m();
        if s.d.nodes.is_empty() {
            s.status = "画布是空的，先加几个块".into();
            return;
        }
        s.push_now();
        let snap = s.snap;
        let what = match i {
            1 => geo::circular(&mut s.d),
            2 => geo::force(&mut s.d),
            _ => geo::layered(&mut s.d, |v| if snap { v.round() } else { v }),
        };
        geo::reroute(&mut s.d, !matches!(i, 1 | 2));
        s.guides.clear();
        s.status = format!("已{what}，{} 个块；Ctrl+Z 可回）", s.d.nodes.len());
        drop(s);
        self.changed();
        self.reveal(false);
    }

    fn add_node(self: &Rc<Self>, shape: &str) {
        let mut s = self.m();
        s.push_now();
        let id = s.next_id();
        let off = 20.0 + (s.d.nodes.len() % 6) as f64 * 8.0;
        let header = shape == "header";
        s.d.nodes.push(Node {
            id: id.clone(),
            shape: shape.into(),
            x: off,
            y: off,
            w: if header { 56.0 } else { 38.0 },
            h: if shape == "diamond" { 18.0 } else { 14.0 },
            text: if header { "左栏" } else { "新节点" }.into(),
            right: if header { "右栏" } else { "" }.into(),
            align: 1,
            dash: false,
        });
        s.status = format!("已加节点 {id}，双击可改文字");
        (s.node, s.link) = (Some(id), None);
        drop(s);
        self.changed();
        self.reveal(true);
    }

    /// 表单改选中节点。
    fn edit_field(self: &Rc<Self>, id: &str, v: &str) {
        self.v.set(id, v);
        let mut s = self.m();
        if s.cur().is_none() {
            return;
        }
        // 换了节点就另算一步，不然撤销时两个节点一起退
        let key = format!("{id} {}", s.node.as_deref().unwrap_or_default());
        if s.edit_key != key {
            s.push_now();
            s.edit_key = key;
        }
        let Some(n) = s.cur_mut() else { return };
        match id {
            "ntext" => n.text = v.into(),
            "nright" => n.right = v.into(),
            "ndash" => n.dash = v == "1",
            "nw" => n.w = num_or(v, 38.0).clamp(10.0, MAX_SIZE_MM),
            _ => n.h = num_or(v, 14.0).clamp(8.0, MAX_SIZE_MM),
        }
        drop(s);
        self.refresh();
    }

    /// 导出 SVG / PNG 或存 JSON。
    async fn save_file(self: Rc<Self>, kind: &'static str) {
        let (d, k) = (self.s().d.clone(), self.s().ppm());
        let (done, fail) = match kind {
            "svg" => ("已导出 SVG", "导出 SVG 失败"),
            "png" => ("已导出 PNG", "导出 PNG 失败"),
            _ => ("已保存", "保存失败"),
        };
        let content = if kind == "json" {
            Ok(d.to_json())
        } else {
            let old = self.s().formulas.clone();
            let map = load_formulas(&d, &old).await;
            if kind == "svg" { Ok(geo::to_svg(&d, &map, None)) } else { png(&geo::to_svg(&d, &map, Some(k))) }
        };
        let r = match content {
            Ok(c) => free(move |_| ext::flow_save_file(kind.into(), c)).await,
            Err(e) => Err(e),
        };
        match r {
            Ok(Some(p)) => {
                let t = format!("{done}：{p}");
                app().toast(&t);
                self.report(t);
            }
            Ok(None) => {}
            Err(e) => app().toast(&format!("{fail}：{e}")),
        }
    }

    /// 识图：拍 / 截一张流程图，认出框、连线和字，换掉现在的图（可以 Ctrl+Z 回去）。
    fn from_image(self: &Rc<Self>) {
        // 上一张还在认：再开一个取图窗口会认两遍、云端收两次钱，后到的还会把先到的盖掉
        if dlg::is_submitting(&**self) {
            return app().toast("上一张还在识别，稍等");
        }
        let me = self.clone();
        grab::open("取图：流程图识图", "下一步：识别流程图", move |gb| {
            let me = me.clone();
            spawn(async move { me.recognize(gb).await });
        });
    }

    async fn recognize(self: Rc<Self>, gb: grab::Grabbed) {
        let Some(_once) = dlg::submitting(&*self) else { return };
        let f = Arc::new(gb.frame);
        let say = |t: &str| {
            self.m().status = t.into();
            app().touch();
        };
        if !crate::dlg::is_open(&*self) {
            return;
        }
        if crate::dlg::paint_ok(&*self) {
            self.paint();
        }
        // 设置里选了本地就在本机认字，绝不发图；选了云端才问同意、要密钥，不行就只认形状和连线
        let local = call(|s| Ok(bh_desk::ocr::settings(s).engine == bh_desk::ocr::Engine::Local)).await.unwrap_or(false);
        let mut eng = None;
        if local {
            eng = Some(bh_desk::ocr::Engine::Local);
        } else if ocr::cloud_ok().await.is_some() {
            eng = Some(bh_desk::ocr::Engine::Cloud);
        }
        say(match eng {
            Some(bh_desk::ocr::Engine::Local) => "正在识别流程图（本机认字）…",
            Some(_) => "正在识别流程图（云端认字）…",
            None => "正在找框和连线（不认字）…",
        });
        let run = |eng| {
            let f = f.clone();
            ocr::waiting("正在识别流程图…", move |s, stop| {
                let (fc, _) = bh_desk::ocr::flowchart(s, &f.rgba, f.w, f.h, eng, stop)?;
                Ok(bh_desk::ocr::to_diagram(&fc, 170.0))
            })
        };
        let mut r = run(eng).await;
        if let Err(e) = &r {
            if self.dead.get() {
                return;
            }
            if e == bh_desk::ocr::HALTED {
                return say("已停止识别");
            }
            let again = if e == bh_desk::ocr::NO_KEY {
                ocr::no_key().await;
                true
            } else {
                dlg::confirm_with("没认出字", &format!("{e}\n\n先只认框和连线吗？框里的字可以自己填。"), "只认框和连线", "取消", false).await
            };
            if !again {
                return say("");
            }
            r = run(None).await;
        }
        let Some((mut d, unsure)) = ok(r) else { return say("") };
        if self.dead.get() {
            return;
        }
        if d.nodes.is_empty() {
            say("");
            return app().toast("没找到流程图的框：图要拍清楚、框线要连着");
        }
        // 开着的改字框是旧图的，先收好，不然会写进新图里同编号的框
        self.close_edit(true);
        let mut s = self.m();
        s.push_now();
        d.fonts = s.d.fonts.clone();
        let check: Check = unsure.iter().filter_map(|&i| d.links.get(i)).map(|l| (l.from.clone(), l.to.clone())).collect();
        s.status = format!(
            "识别出 {} 个框、{} 条连线{}。不对的地方直接改，Ctrl+Z 回到识图前。",
            d.nodes.len(),
            d.links.len(),
            if check.is_empty() { String::new() } else { format!("，黄色的 {} 条没把握，点一下核对", check.len()) }
        );
        s.restore(d, check);
        s.node = s.d.nodes.first().map(|n| n.id.clone());
        drop(s);
        self.changed();
    }

    async fn open_file(self: Rc<Self>) {
        let Some(p) = crate::rt::pick_open("打开流程图", &["json"], Some("flow")).await else { return };
        let r = match free(move |_| ext::flow_open_file(&p)).await {
            Ok(r) if !self.dead.get() => r,
            Ok(_) => return,
            Err(e) => return app().toast(&format!("打开失败：{e}")),
        };
        self.close_edit(true);
        let mut d = Diagram::from_json(&r.diagram_json);
        d.bring_in();
        let mut s = self.m();
        s.push_now();
        s.restore(d, Check::new());
        s.node = s.d.nodes.first().map(|n| n.id.clone());
        s.status = format!("已打开：{}（节点 {}）", r.path, r.node_count);
        drop(s);
        self.changed();
        self.reveal(false);
        app().toast(&format!("已打开：{}", r.path));
    }

    async fn submit(self: Rc<Self>) {
        let Some(_once) = crate::dlg::submitting(&*self) else { return };
        let (json, write) = (self.s().d.to_json(), self.s().write);
        let (id, name, [x, y, rot]) = (self.id, self.name.clone(), self.pos);
        let scale = self.v.n("scale", 1.0).max(0.1);
        if excel(move |s| bh_desk::excel_upsert_flow(s, id, name, json, scale, x as f32, y as f32, rot as f32, Some(write))).await {
            dlg::close(&self);
        }
    }

    /// 连线表单里选的节点下标。没选过（或选的节点删了）时：起点默认第一个，终点默认第二个，免得一上来两头是同一个。
    fn pick(&self, k: &str) -> usize {
        let id = self.v.s(k);
        let nodes = &self.s().d.nodes;
        nodes.iter().position(|n| n.id == id).unwrap_or(if k == "to" { 1.min(nodes.len().saturating_sub(1)) } else { 0 })
    }

    fn press(self: &Rc<Self>, x: f32, y: f32, alt: bool) {
        self.close_edit(true);
        let mut s = self.m();
        let p = s.at(x, y);
        let tool = s.hit_tool(x, y).filter(|_| !s.connect);
        s.taps = [s.taps[1], tool.is_some()];
        if let Some(hit) = tool {
            let Some(i) = hit else { return };
            if TOOLS[i].0 == "label" {
                let li = s.link.unwrap_or(0);
                drop(s);
                return self.open_label(li);
            }
            s.use_tool(i);
            drop(s);
            return self.changed();
        }
        if s.connect {
            let linked = s.connect_click(p);
            drop(s);
            if linked {
                return self.changed();
            }
            self.sync();
            return self.paint();
        }
        let grab = |s: &State, grab: Grab| {
            let from = s.cur().map_or([0.0; 4], |n| [n.x, n.y, n.w, n.h]);
            Some(Drag { grab, at: p, from, before: Some(s.d.clone()) })
        };
        if let Some(dir) = s.hit_handle(p) {
            s.drag = grab(&s, Grab::Size(dir));
            return;
        }
        if let Some(id) = s.hit_node(p).map(|n| n.id.clone()) {
            (s.node, s.link) = (Some(id), None);
            s.drag = grab(&s, Grab::Node);
        } else if let Some(bi) = s.hit_bend(p) {
            // 拐点就在线上，要排在选中连线前面
            if alt {
                s.remove_bend(bi);
                drop(s);
                return self.changed();
            }
            let li = s.link.unwrap_or(0);
            s.drag = grab(&s, Grab::Bend(li, bi));
            return;
        } else {
            (s.link, s.node) = (s.hit_link(p), None);
            if let Some(t) = s.cur_link().map(|l| format!("已选中连线 {} → {}（Delete 删除 · 双击连线加拐点 · 拖圆点改走向 · Alt+点拐点删）", l.from, l.to)) {
                s.status = t;
            }
        }
        drop(s);
        self.sync();
        self.paint();
    }
}

/// SVG 转成 PNG 的 data URL。
fn png(svg: &str) -> Result<String, String> {
    use base64::Engine as _;
    let img = slint::Image::load_from_svg_data(svg.as_bytes()).map_err(|_| "生成图片失败".to_string())?;
    let buf = img.to_rgba8().ok_or("生成图片失败")?;
    let mut out = std::io::Cursor::new(Vec::new());
    image::write_buffer_with_format(&mut out, buf.as_bytes(), buf.width(), buf.height(), image::ExtendedColorType::Rgba8, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(out.into_inner())))
}

impl Dialog for Flow {
    fn dirty(&self) -> bool {
        let s = self.s();
        // 正开着的改字框里打了字也算
        let typing = s.edit.as_ref().is_some_and(|e| match e.link {
            Some(li) => s.d.links.get(li).is_some_and(|l| l.label != e.vals[0].trim()),
            None => geo::node(&s.d, &e.id).is_some_and(|n| n.text != e.vals[0] || (n.shape == "header" && n.right != e.vals[1])),
        });
        typing || s.write != s.wrote || !s.past.is_empty() || self.v.s("scale") != self.scale
    }
    fn repaint(self: Rc<Self>) {
        self.paint();
    }
    fn view(&self) -> View {
        let s = self.s();
        let v = &self.v;
        let names: Vec<String> =
            s.d.nodes.iter().map(|n| format!("{} ({})", n.id, if n.text.is_empty() { &n.shape } else { &n.text })).collect();
        let mut tools = vec![
            btn("t-sel", "选择").sm().st(!s.connect as i32).tip("选择、移动节点与拖 8 角手柄缩放"),
            btn("t-con", "连线模式").sm().st(s.connect as i32).tip("连线模式：依次点击起点节点和终点节点自动连线（Esc 退出）"),
        ];
        tools.extend(SHAPES.iter().map(|(id, t)| btn(&format!("add-{id}"), *t).sm()));
        tools.extend([
            drop_btn("layout", "自动布局", &["分层（按连线方向）", "环形（均匀一圈）", "力导向（连线当弹簧）"])
                .tip("重排所有块：分层（按连线方向）/ 环形（均匀一圈）/ 力导向（连线当弹簧）—— 三种都能 Ctrl+Z 回"),
            btn("fonts", "书写字体").sm().tip(if s.d.fonts.is_empty() { "框里的字用哪些手写字体".to_string() } else { s.d.fonts.join("、") }).off(!s.write),
            gap(),
            btn("undo", "撤销").sm().ico("undo", 13.0).tip("撤销（Ctrl+Z）"),
            btn("redo", "重做").sm().ico("redo", 13.0).tip("重做（Ctrl+Y）"),
            btn("del", "删除选中").sm().st(3).ico("trash", 13.0).tip("删除选中的节点或连线（Delete）"),
        ]);
        // 左半行间隔 8、右边按钮间隔 4
        let sp = || gap().w(0.0);
        let opts = vec![
            chk("grid", "网格", s.grid).lg(),
            sp(),
            chk("snap", "吸附", s.snap).lg(),
            sp(),
            chk("rulers", "标尺", s.rulers).lg().tip("画布顶部和左侧的毫米标尺（每 10mm 一格，50mm 标数字）"),
            sp(),
            btn("zout", "缩小").sm().ico("zoomOut", 13.0).tip("缩小（也可 Ctrl+滚轮）"),
            sp(),
            para(format!("{}%", (s.zoom * 100.0).round()), 14).w(42.0),
            sp(),
            btn("zin", "放大").sm().ico("zoomIn", 13.0).tip("放大（也可 Ctrl+滚轮）"),
            sp(),
            chk("write", "输出框内手写字与公式刀路", s.write).lg(),
            gap(),
            btn("svg", "导出 SVG").sm().ico("download", 13.0),
            btn("png", "导出 PNG").sm().ico("image", 13.0),
            btn("save", "保存").sm().ico("download", 13.0).tip("把流程图存成 JSON"),
            btn("open", "打开").sm().ico("folderOpen", 13.0).tip("打开流程图 JSON（可 Ctrl+Z 回到打开前）"),
            btn("scan", "识图").sm().ico("camera", 13.0).tip("拍照、截图或打开图片，认出框、连线和字，生成能改的流程图"),
        ];
        let mut right = txt("nright", "双格右栏文字", v.s("nright")).live().off(s.cur().is_none_or(|n| n.shape != "header"));
        right.tip = "仅双格表头有效".into();
        let mut label = txt("llabel", "", v.s("llabel")).live().w(108.0);
        label.tip = "连线标签(如:是)".into();
        let nf = |id: &str, t: &str| nums(id, t, v.s(id)).live();
        let side = |id: &str, list: &[&str; 4]| {
            let name = |s: &&str| match *s {
                "S" => "下(S)",
                "E" => "右(E)",
                "N" => "上(N)",
                _ => "左(W)",
            };
            let names: Vec<&str> = list.iter().map(name).collect();
            sel(id, "", &names, int_or(&v.s(id), 0) as usize).w(72.0)
        };
        let edit = self.id.is_some();
        View {
            title: if edit { "编辑流程图" } else { "新建自动连线流程图" }.into(),
            wide: true,
            protect: true,
            cards: vec![
                plain(vec![rowg(5.0, tools)]),
                plain(vec![rowg(4.0, opts).pad(0.0)]),
                plain(vec![row(vec![board(300.0, false)]).pad(-1.0), row(vec![note(&s.status)]).pad(10.0)]),
                plain(grid(
                    6,
                    vec![
                        txt("ntext", "节点文字 (支持 $公式$)", v.s("ntext")).live(),
                        right,
                        nf("nw", "节点宽 (mm)"),
                        nf("nh", "节点高 (mm)"),
                        sel("ndash", "框线", &["实线", "虚线"], int_or(&v.s("ndash"), 0) as usize).off(s.cur().is_none()),
                        nf("scale", "整体缩放").step(0.1),
                    ],
                )),
                card(
                    "连线",
                    vec![],
                    vec![row(vec![
                        sel("from", "", &names, self.pick("from")),
                        side("fside", &FROM_SIDES),
                        para("→", 14).grow(0.0),
                        sel("to", "", &names, self.pick("to")),
                        side("tside", &TO_SIDES),
                        label,
                        btn("link", "添加连线").sm().st(1),
                        btn("unlink", "清空连线").sm(),
                    ])],
                ),
            ],
            foot: vec![btn("cancel", "取消"), btn("ok", if edit { "更新流程图" } else { "放入画布" }).st(1)],
            ..Default::default()
        }
    }

    fn act(self: Rc<Self>, id: &str, v: &str) {
        match id {
            "ed0" | "ed1" => {
                if let Some(e) = &mut self.m().edit {
                    e.vals[(id == "ed1") as usize] = v.into();
                    if e.link.is_some() && v.contains('\n') {
                        // 连线上的字只有一行，回车就是确定。输入框还在处理这次按键，等它忙完再收
                        let me = self.clone();
                        spawn(async move {
                            me.close_edit(true);
                            app().touch();
                        });
                    }
                }
                return;
            }
            "edit-esc" => return self.close_edit(false),
            "enter" | "ctrl-enter" => return,
            _ => self.close_edit(true),
        }
        let on = v == "1";
        match id {
            "t-sel" => self.set_tool(false),
            "t-con" => {
                let c = !self.s().connect;
                self.set_tool(c);
            }
            "layout" => self.layout(int_or(v, 0)),
            "undo" => self.undo(true),
            "redo" => self.undo(false),
            "del" => self.delete(),
            "grid" => {
                self.m().grid = on;
                self.paint();
            }
            "snap" => self.m().snap = on,
            "rulers" => {
                // 开关标尺会挪动纸面原点：滚动位置跟着补偿，画面内容不跳
                self.m().rulers = on;
                let (x, y) = board::scroll();
                let d = if on { RULER } else { -RULER };
                self.paint();
                let page = self.s().page_px();
                board::scroll_to(x + d, y + d, self.view.get(), page);
            }
            "zout" | "zin" => {
                let z = self.s().zoom;
                self.set_zoom(if id == "zin" { z * 1.25 } else { z / 1.25 }, None);
            }
            "write" => {
                self.m().write = on;
                self.refresh();
            }
            "fonts" => {
                let f = self.s().d.fonts.clone();
                let c = vec![20; f.len()];
                crate::fontcat::open(f, c, false, move |f, _| {
                    let mut s = self.m();
                    if s.d.fonts != f {
                        s.push_now();
                        s.d.fonts = f;
                    }
                    drop(s);
                    self.refresh();
                    app().touch();
                });
            }
            "svg" => spawn(self.save_file("svg")),
            "png" => spawn(self.save_file("png")),
            "save" => spawn(self.save_file("json")),
            "open" => spawn(self.open_file()),
            "scan" => self.from_image(),
            "ntext" | "nright" | "nw" | "nh" | "ndash" => self.edit_field(id, v),
            "from" | "to" => {
                let n = self.s().d.nodes.get(int_or(v, 0).max(0) as usize).map(|n| n.id.clone());
                self.v.set(id, n.unwrap_or_default());
            }
            "link" => {
                let pick = |k: &str| self.s().d.nodes.get(self.pick(k)).map(|n| n.id.clone());
                let (Some(f), Some(t)) = (pick("from"), pick("to")) else { return };
                if f == t {
                    self.m().status = "起点和终点是同一个框，换一个再连".into();
                    return app().touch();
                }
                let side = |k: &str, l: &[&'static str; 4]| l[self.v.i(k, 0).clamp(0, 3) as usize];
                let mut s = self.m();
                s.push_now();
                s.add_link(&f, &t, side("fside", &FROM_SIDES), side("tside", &TO_SIDES), self.v.s("llabel").trim());
                s.status = format!("已连线 {f} → {t}");
                drop(s);
                self.v.set("llabel", "");
                self.changed();
            }
            "unlink" => {
                let mut s = self.m();
                if s.d.links.is_empty() {
                    s.status = "还没有连线".into();
                    return;
                }
                s.push_now();
                s.d.links.clear();
                s.link = None;
                s.status = "已清空连线（Ctrl+Z 可回）".into();
                drop(s);
                self.refresh();
            }
            "cancel" => spawn(async move {
                dlg::quit(self).await;
            }),
            "ok" => spawn(self.submit()),
            "edit-ok" => {}
            _ => match id.strip_prefix("add-") {
                Some(shape) => self.add_node(shape),
                None => self.v.set(id, v),
            },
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
            CvEv::Press { x, y, alt } => {
                self.press(x, y, alt);
                // 点过的黄色连线算核对过
                let mut s = self.m();
                let l = s.link.and_then(|i| s.d.links.get(i)).map(|l| (l.from.clone(), l.to.clone()));
                if let Some(i) = l.and_then(|l| s.check.iter().position(|c| *c == l)) {
                    s.check.remove(i);
                    drop(s);
                    self.paint();
                }
            }
            CvEv::Move(x, y) => {
                let top = board::scroll().1;
                let mut s = self.m();
                s.top = top;
                let hot = if s.drag.is_none() { s.hit_tool(x, y).flatten() } else { None };
                if hot != s.hot {
                    s.hot = hot;
                    if let Some(i) = hot {
                        s.status = TOOLS[i].1.into();
                    }
                    drop(s);
                    app().touch();
                    self.paint();
                    return;
                }
                let p = s.at(x, y);
                if s.drag_to(p) {
                    let bend = matches!(s.drag, Some(Drag { grab: Grab::Bend(..), .. }));
                    drop(s);
                    if bend { app().touch() } else { self.sync() }
                    self.refresh();
                }
            }
            CvEv::Release => {
                let mut s = self.m();
                s.drag = None;
                if !s.guides.is_empty() {
                    s.guides.clear();
                    drop(s);
                    self.paint();
                }
            }
            CvEv::Double(x, y) => {
                let mut s = self.m();
                s.drag = None;
                if s.connect || s.taps != [false; 2] {
                    return;
                }
                let p = s.at(x, y);
                if let Some(id) = s.hit_node(p).map(|n| n.id.clone()) {
                    (s.node, s.link) = (Some(id.clone()), None);
                    drop(s);
                    self.sync();
                    self.paint();
                    self.open_edit(&id);
                } else if let Some(li) = s.hit_label(p) {
                    drop(s);
                    self.open_label(li);
                } else if s.add_bend(p) {
                    drop(s);
                    self.changed();
                }
            }
            CvEv::Middle(..) => {}
            CvEv::Wheel { x, y, dy } => {
                let z = self.s().zoom;
                self.set_zoom(if dy < 0.0 { z * 1.1 } else { z / 1.1 }, Some((x, y)));
            }
        }
    }

    fn key(self: Rc<Self>, k: &str, ctrl: bool, shift: bool) -> bool {
        let connect = self.s().connect;
        match (ctrl, k.to_lowercase().as_str()) {
            (true, "z") => self.undo(!shift),
            (true, "y") => self.undo(false),
            (false, "\u{7f}") => self.delete(),
            (false, "\u{1b}") if connect => {
                self.set_tool(false);
                self.report("已退出连线模式，返回选择模式");
            }
            _ => return false,
        }
        true
    }

    fn closed(self: Rc<Self>) {
        self.dead.set(true);
        board::clear();
    }
}

/// 新建（`None`）或修改流程图。
pub fn open(el: Option<Sel>) {
    board::clear();
    let raw = el.as_ref().map(|e| (*e.raw).clone()).unwrap_or_default();
    let saved = raw.s("diagram");
    let mut d = if saved.is_empty() {
        let n = |id: &str, shape: &str, [x, y, w, h]: [f64; 4], text: &str| json!({"id":id,"shape":shape,"x":x,"y":y,"w":w,"h":h,"text":text});
        let j = json!({
            "nodes": [
                n("n1", "round", [10.0, 8.0, 38.0, 14.0], "开始"),
                n("n2", "diamond", [11.0, 34.0, 36.0, 18.0], "条件判断"),
                n("n3", "rect", [72.0, 36.0, 38.0, 14.0], "执行处理"),
            ],
            "links": [
                {"from":"n1","to":"n2","fromSide":"S","toSide":"N"},
                {"from":"n2","to":"n3","fromSide":"E","toSide":"W","label":"是"},
            ],
        });
        Diagram::from_json(&j.to_string())
    } else {
        let mut d = Diagram::from_json(&saved);
        d.bring_in();
        d
    };
    if el.is_none() {
        let a = app();
        let st = a.st.borrow();
        d.fonts = st.profile.get("fontsDialog").map(|f| f.strs("fontsName")).unwrap_or_default();
    }
    let write = el.is_none() || raw.b("writeText");
    let s = State {
        node: d.nodes.first().map(|n| n.id.clone()),
        d,
        zoom: 1.0,
        grid: true,
        snap: true,
        rulers: true,
        write,
        wrote: write,
        status: HINT.into(),
        ..Default::default()
    };
    let f = Rc::new(Flow {
        scale: crate::js::show(raw.n("scale", 1.0)),
        id: el.as_ref().map(|e| e.id),
        name: el.as_ref().map(|e| e.name.clone()).filter(|n| !n.is_empty()).unwrap_or("流程图".into()),
        pos: el.as_ref().map_or([20.0, 25.0, 0.0], |e| [e.x, e.y, e.rot]),
        v: Vals::new(json!({"scale": num(raw.n("scale", 1.0)), "fside": "0", "tside": "0"})),
        s: RefCell::new(s),
        view: Cell::new((924.0, 298.0)),
        dead: Cell::new(false),
    });
    dlg::open(f.clone());
    f.changed();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> State {
        State { d: geo::tests::sample(), zoom: 1.0, snap: true, rulers: true, ..Default::default() }
    }

    #[test]
    fn drag_moves_node_and_is_undoable() {
        let mut s = state();
        let before = s.d.clone();
        s.node = Some("n3".into());
        s.drag = Some(Drag { grab: Grab::Node, at: [80.0, 40.0], from: [72.0, 36.0, 38.0, 14.0], before: Some(before.clone()) });
        assert!(!s.drag_to([80.3, 40.0]), "不到两像素不算拖");
        assert!(s.past.is_empty());
        assert!(s.drag_to([110.4, 90.2]));
        assert_eq!((s.d.nodes[2].x, s.d.nodes[2].y), (102.0, 86.0));
        assert_eq!(s.past, vec![(before, Check::new())]);
    }

    #[test]
    fn resize_from_top_left_keeps_other_corner() {
        let mut s = state();
        s.node = Some("n3".into());
        s.drag = Some(Drag { grab: Grab::Size("nw"), at: [72.0, 36.0], from: [72.0, 36.0, 38.0, 14.0], before: Some(s.d.clone()) });
        assert!(s.drag_to([200.0, 30.0]));
        let n = &s.d.nodes[2];
        assert_eq!((n.x, n.y, n.w, n.h), (100.0, 30.0, 10.0, 20.0), "最窄 10");
    }

    #[test]
    fn bends_can_be_added_and_removed() {
        let mut s = state();
        assert!(s.add_bend([29.0, 28.0]), "点在 n1 → n2 的竖线上");
        assert_eq!(s.link, Some(0));
        let n = s.d.links[0].bends.len();
        s.remove_bend(0);
        assert_eq!(s.d.links[0].bends.len(), n - 1);
        assert_eq!(s.past.len(), 2);
        assert!(!s.add_bend([200.0, 200.0]));
    }

    #[test]
    fn connect_mode_links_two_nodes() {
        let mut s = state();
        assert!(!s.connect_click([20.0, 15.0]));
        assert_eq!(s.start.as_deref(), Some("n1"));
        assert!(s.connect_click([90.0, 40.0]));
        let l = s.d.links.last().unwrap();
        assert_eq!((l.from.as_str(), l.to.as_str(), l.from_side.as_str(), l.to_side.as_str()), ("n1", "n3", "E", "W"));
    }

    #[test]
    fn dragging_snaps_to_the_nearest_line_only() {
        let mut s = state();
        // n3 左边在 72：放到离 n1 左边（10）差 1.2、离 n2 左边（11）差 0.2 的地方
        s.node = Some("n3".into());
        s.drag = Some(Drag { grab: Grab::Node, at: [80.0, 40.0], from: [72.0, 36.0, 38.0, 14.0], before: None });
        s.snap = false;
        assert!(s.drag_to([19.2, 104.0]));
        assert_eq!(s.d.nodes[2].x, 11.0);
        assert_eq!(s.guides, [(true, 11.0)]);
    }

    #[test]
    fn clicking_the_start_again_keeps_it() {
        let mut s = state();
        s.connect_click([20.0, 15.0]);
        assert!(!s.connect_click([20.0, 15.0]));
        assert_eq!(s.start.as_deref(), Some("n1"));
        assert!(s.connect_click([90.0, 40.0]));
    }

    #[test]
    fn label_text_can_be_hit() {
        let mut s = state();
        let r = geo::route(&s.d, &s.d.links[1]).unwrap();
        let [x, y] = geo::label_at(&r);
        assert_eq!((s.hit_label([x, y - 2.0]), s.hit_link([x, y - 2.0])), (Some(1), Some(1)));
        assert_eq!(s.hit_label([x, y]), None, "点在线上还是点线");
        s.d.links[1].label.clear();
        assert_eq!(s.hit_label([x, y - 2.0]), None);
    }

    #[test]
    fn restoring_brings_back_its_own_yellow_marks() {
        let mut s = state();
        s.check = vec![("n1".into(), "n2".into())];
        s.push_now();
        let (d, c) = s.past.pop().unwrap();
        s.restore(Diagram::default(), Check::new());
        assert!(s.check.is_empty());
        s.restore(d, c);
        assert_eq!(s.check.len(), 1);
    }

    #[test]
    fn deleting_node_drops_its_links() {
        let mut s = state();
        s.node = Some("n2".into());
        assert!(s.delete());
        assert_eq!((s.d.nodes.len(), s.d.links.len()), (2, 0));
        assert_eq!(s.next_id(), "n4");
    }
}
