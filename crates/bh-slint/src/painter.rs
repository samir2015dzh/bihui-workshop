//! 画布绘制指令：接口仿网页 Canvas 2D，产出一串 [`Op`]，由画布逐条画出来。

use std::fmt::Write as _;

use slint::{Color, SharedString};

use crate::Op;

/// 微软雅黑 UI 的上升高度（相对字号），把画布的「基线 y」换算成文字框顶边用。
const ASCENT: f32 = 1.058;

#[derive(Clone, Copy)]
pub struct Font {
    pub size: f32,
    pub weight: i32,
    pub mono: bool,
    pub center: bool,
    pub right: bool,
    pub middle: bool,
}

#[derive(Clone)]
struct State {
    m: [f32; 6],
    stroke: Color,
    fill: Color,
    alpha: f32,
    width: f32,
    dash: (f32, f32),
    round: bool,
    font: Font,
}

pub struct Painter {
    pub ops: Vec<Op>,
    s: State,
    stack: Vec<State>,
    path: String,
    view: (f32, f32),
}

pub fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color::from_argb_u8((a * 255.0).round() as u8, r, g, b)
}

impl Painter {
    pub fn new(w: f32, h: f32) -> Self {
        Painter {
            ops: Vec::new(),
            s: State {
                m: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                stroke: rgba(0, 0, 0, 1.0),
                fill: rgba(0, 0, 0, 1.0),
                alpha: 1.0,
                width: 1.0,
                dash: (0.0, 0.0),
                round: false,
                font: Font { size: 10.0, weight: 400, mono: false, center: false, right: false, middle: false },
            },
            stack: Vec::new(),
            path: String::new(),
            view: (w.max(1.0), h.max(1.0)),
        }
    }

    pub fn save(&mut self) {
        self.stack.push(self.s.clone());
    }
    pub fn restore(&mut self) {
        if let Some(s) = self.stack.pop() {
            self.s = s;
        }
    }
    pub fn translate(&mut self, x: f32, y: f32) {
        let m = &mut self.s.m;
        m[4] += m[0] * x + m[2] * y;
        m[5] += m[1] * x + m[3] * y;
    }
    /// 横向拉伸。
    pub fn stretch_x(&mut self, s: f32) {
        self.s.m[0] *= s;
        self.s.m[1] *= s;
    }
    pub fn rotate_deg(&mut self, deg: f32) {
        let (sn, cs) = deg.to_radians().sin_cos();
        let m = self.s.m;
        self.s.m = [
            m[0] * cs + m[2] * sn,
            m[1] * cs + m[3] * sn,
            m[2] * cs - m[0] * sn,
            m[3] * cs - m[1] * sn,
            m[4],
            m[5],
        ];
    }
    pub fn stroke_color(&mut self, c: Color) {
        self.s.stroke = c;
    }
    pub fn fill_color(&mut self, c: Color) {
        self.s.fill = c;
    }
    pub fn alpha(&mut self, a: f32) {
        self.s.alpha = a;
    }
    pub fn width(&mut self, w: f32) {
        self.s.width = w;
    }
    /// 虚线；界面里只备了四种（`stage.slint`），取最接近的。
    pub fn dash(&mut self, on: f32, off: f32) {
        self.s.dash = match on {
            v if v <= 0.0 => (0.0, 0.0),
            v if v < 2.5 => (2.0, 2.0),
            v if v < 3.5 => (3.0, 3.0),
            _ if off < 3.5 => (4.0, 3.0),
            _ => (4.0, 4.0),
        };
    }
    pub fn round_caps(&mut self) {
        self.s.round = true;
    }
    pub fn font(&mut self, size: f32, weight: i32) {
        self.s.font = Font { size, weight, ..self.s.font };
    }
    pub fn font_mono(&mut self, on: bool) {
        self.s.font.mono = on;
    }
    pub fn text_center(&mut self, on: bool) {
        self.text_align(on as i32);
    }
    /// 0 左对齐、2 右对齐，其余居中。
    pub fn text_align(&mut self, a: i32) {
        self.s.font.center = a != 0 && a != 2;
        self.s.font.right = a == 2;
    }
    pub fn text_middle(&mut self, on: bool) {
        self.s.font.middle = on;
    }

    fn pt(&self, x: f32, y: f32) -> (f32, f32) {
        let m = &self.s.m;
        (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
    }
    pub fn begin(&mut self) {
        self.path.clear();
    }
    pub fn move_to(&mut self, x: f32, y: f32) {
        let (x, y) = self.pt(x, y);
        let _ = write!(self.path, "M{x:.2} {y:.2}");
    }
    pub fn line_to(&mut self, x: f32, y: f32) {
        let (x, y) = self.pt(x, y);
        let _ = write!(self.path, "L{x:.2} {y:.2}");
    }
    pub fn cubic_to(&mut self, a: (f32, f32), b: (f32, f32), c: (f32, f32)) {
        let (a, b, c) = (self.pt(a.0, a.1), self.pt(b.0, b.1), self.pt(c.0, c.1));
        let _ = write!(self.path, "C{:.2} {:.2} {:.2} {:.2} {:.2} {:.2}", a.0, a.1, b.0, b.1, c.0, c.1);
    }
    pub fn close(&mut self) {
        self.path.push('Z');
    }
    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        self.move_to(x, y);
        self.line_to(x + w, y);
        self.line_to(x + w, y + h);
        self.line_to(x, y + h);
        self.close();
    }
    pub fn round_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32) {
        let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
        let k = r * (1.0 - 0.552_285);
        let (x1, y1) = (x + w, y + h);
        self.move_to(x + r, y);
        self.line_to(x1 - r, y);
        self.cubic_to((x1 - k, y), (x1, y + k), (x1, y + r));
        self.line_to(x1, y1 - r);
        self.cubic_to((x1, y1 - k), (x1 - k, y1), (x1 - r, y1));
        self.line_to(x + r, y1);
        self.cubic_to((x + k, y1), (x, y1 - k), (x, y1 - r));
        self.line_to(x, y + r);
        self.cubic_to((x, y + k), (x + k, y), (x + r, y));
        self.close();
    }
    pub fn circle(&mut self, cx: f32, cy: f32, r: f32) {
        self.round_rect(cx - r, cy - r, r * 2.0, r * 2.0, r);
    }

    fn mul(&self, c: Color) -> Color {
        c.with_alpha(c.alpha() as f32 / 255.0 * self.s.alpha)
    }
    fn push_path(&mut self, fill: bool, stroke: bool) {
        if self.path.is_empty() {
            return;
        }
        let op = Op {
            cmds: SharedString::from(self.path.as_str()),
            fill: if fill { self.mul(self.s.fill) } else { Color::default() },
            stroke: if stroke { self.mul(self.s.stroke) } else { Color::default() },
            width: if stroke { self.s.width } else { 0.0 },
            dash_on: self.s.dash.0,
            dash_off: self.s.dash.1,
            round: self.s.round,
            vw: self.view.0,
            vh: self.view.1,
            ..Default::default()
        };
        self.ops.push(op);
    }
    pub fn fill(&mut self) {
        self.push_path(true, false);
    }
    pub fn stroke(&mut self) {
        self.push_path(false, true);
    }
    pub fn fill_stroke(&mut self) {
        self.push_path(true, true);
    }
    pub fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        self.begin();
        self.rect(x, y, w, h);
        self.fill();
    }
    pub fn stroke_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        self.begin();
        self.rect(x, y, w, h);
        self.stroke();
    }

    /// 描一组以毫米为单位、预先拼好的路径；平移缩放只改视口，不用重拼字符串。`(ox, oy)` 是毫米原点的屏幕位置。
    pub fn stroke_world(&mut self, cmds: &SharedString, ox: f32, oy: f32, px_per_mm: f32) {
        if cmds.is_empty() {
            return;
        }
        let s = px_per_mm.max(0.001);
        let op = Op {
            cmds: cmds.clone(),
            stroke: self.mul(self.s.stroke),
            width: self.s.width,
            dash_on: self.s.dash.0,
            dash_off: self.s.dash.1,
            round: self.s.round,
            vx: -ox / s,
            vy: -oy / s,
            vw: self.view.0 / s,
            vh: self.view.1 / s,
            ..Default::default()
        };
        self.ops.push(op);
    }

    /// 带柔和阴影的纸面。
    pub fn paper(&mut self, x: f32, y: f32, w: f32, h: f32, color: Color, line: Color) {
        self.ops.push(Op { kind: 2, x, y, w, h, fill: color, stroke: line, ..Default::default() });
    }

    pub fn image(&mut self, img: &slint::Image, x: f32, y: f32, w: f32, h: f32, alpha: f32) {
        self.ops.push(Op { kind: 3, x, y, w, h, img: img.clone(), alpha, ..Default::default() });
    }

    pub fn text(&mut self, text: &str, x: f32, y: f32) {
        let (px, py) = self.pt(x, y);
        let f = self.s.font;
        self.ops.push(Op {
            kind: 1,
            text: text.into(),
            x: px,
            y: py,
            h: if f.middle { -1.0 } else { f.size * ASCENT },
            size: f.size,
            weight: f.weight,
            mono: f.mono,
            center: f.center,
            right: f.right,
            rot: self.s.m[1].atan2(self.s.m[0]).to_degrees(),
            fill: self.mul(self.s.fill),
            ..Default::default()
        });
    }
}

/// 后端给的双精度折线换成画图用的单精度。
pub fn polys_f64(v: &[Vec<[f64; 2]>]) -> Vec<Vec<[f32; 2]>> {
    v.iter().map(|p| p.iter().map(|q| [q[0] as f32, q[1] as f32]).collect()).collect()
}

/// 把毫米折线拼成路径字符串，供 [`Painter::stroke_world`] 反复使用。
pub fn polys_to_cmds<'a>(polys: impl IntoIterator<Item = &'a Vec<[f32; 2]>>) -> SharedString {
    let mut s = String::new();
    for p in polys {
        if p.len() < 2 {
            continue;
        }
        let _ = write!(s, "M{:.3} {:.3}", p[0][0], p[0][1]);
        for q in &p[1..] {
            let _ = write!(s, "L{:.3} {:.3}", q[0], q[1]);
        }
    }
    s.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transform_matches_canvas_order() {
        let mut p = Painter::new(100.0, 100.0);
        p.translate(10.0, 20.0);
        p.rotate_deg(90.0);
        let (x, y) = p.pt(5.0, 0.0);
        assert!((x - 10.0).abs() < 1e-3 && (y - 25.0).abs() < 1e-3, "先平移再旋转：{x},{y}");
    }

    #[test]
    fn world_stroke_maps_origin_through_viewport() {
        let mut p = Painter::new(800.0, 600.0);
        let cmds = polys_to_cmds(&[vec![[0.0, 0.0], [10.0, 0.0]], vec![[1.0, 1.0]]]);
        assert_eq!(cmds.as_str(), "M0.000 0.000L10.000 0.000", "单点折线要跳过");
        p.stroke_world(&cmds, 60.0, 30.0, 3.0);
        let op = &p.ops[0];
        assert_eq!((op.vx, op.vy, op.vw, op.vh), (-20.0, -10.0, 800.0 / 3.0, 200.0));
    }
}
