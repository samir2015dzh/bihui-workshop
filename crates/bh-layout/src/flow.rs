//! 流程图：节点外形 + 正交连线 → 折线（毫米）。
//! 框里的文字和箭头不出刀路。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::shapes::{self, Seg};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub id: String,
    pub shape: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub right: String,
    #[serde(default = "default_align")]
    pub align: i32,
}

fn default_align() -> i32 {
    1
}

impl Node {
    fn cx(&self) -> f64 {
        self.x + self.w / 2.0
    }

    fn cy(&self) -> f64 {
        self.y + self.h / 2.0
    }

    /// 边锚点：N/E/S/W 的边中点；认不出的边按 W 算。
    fn anchor(&self, side: &str) -> [f64; 2] {
        match side {
            "N" => [self.cx(), self.y],
            "S" => [self.cx(), self.y + self.h],
            "E" => [self.x + self.w, self.cy()],
            _ => [self.x, self.cy()],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Link {
    pub from: String,
    pub to: String,
    pub from_side: String,
    pub to_side: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub bends: Vec<[f64; 2]>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Diagram {
    pub nodes: Vec<Node>,
    pub links: Vec<Link>,
}

fn num(v: &Value, k: &str, def: f64) -> f64 {
    // Gson：缺键保留字段初值；null 对原始类型也保留初值
    v.get(k).and_then(Value::as_f64).unwrap_or(def)
}

fn text(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_string)
}

impl Diagram {
    /// Gson 读进来再清理（去掉坐标不合法、没有 id、id 重复的节点；宽高不合法按 40×14；
    /// 去掉两端节点不存在的连线和不合法的拐点）。
    pub fn from_json(s: &str) -> Diagram {
        let Ok(v) = serde_json::from_str::<Value>(s) else { return Diagram::default() };
        let mut d = Diagram::default();
        let mut ids = std::collections::HashSet::new();
        for n in v.get("nodes").and_then(Value::as_array).into_iter().flatten() {
            if n.is_null() {
                continue;
            }
            let (x, y) = (num(n, "x", 0.0), num(n, "y", 0.0));
            let Some(id) = text(n, "id").filter(|s| !s.is_empty()) else { continue };
            if !x.is_finite() || !y.is_finite() || !ids.insert(id.clone()) {
                continue;
            }
            let mut w = num(n, "w", 40.0);
            let mut h = num(n, "h", 14.0);
            if !w.is_finite() || w <= 0.0 {
                w = 40.0;
            }
            if !h.is_finite() || h <= 0.0 {
                h = 14.0;
            }
            let shape = text(n, "shape").unwrap_or_else(|| "round".into());
            let node_text = text(n, "text").unwrap_or_default();
            let right = text(n, "right").unwrap_or_default();
            let align = n.get("align").and_then(Value::as_i64).map_or(1, |v| v as i32);
            d.nodes.push(Node { id, shape, x, y, w, h, text: node_text, right, align });
        }
        for l in v.get("links").and_then(Value::as_array).into_iter().flatten() {
            let (Some(from), Some(to)) = (text(l, "from"), text(l, "to")) else { continue };
            if !ids.contains(&from) || !ids.contains(&to) {
                continue;
            }
            let bends = l
                .get("bends")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|p| {
                    let a = p.as_array()?;
                    let (x, y) = (a.first()?.as_f64()?, a.get(1)?.as_f64()?);
                    (x.is_finite() && y.is_finite()).then_some([x, y])
                })
                .collect();
            d.links.push(Link {
                from,
                to,
                from_side: text(l, "fromSide").unwrap_or_else(|| "S".into()),
                to_side: text(l, "toSide").unwrap_or_else(|| "N".into()),
                label: text(l, "label").unwrap_or_default(),
                bends,
            });
        }
        d
    }

    /// 序列化为与 等价的格式化 JSON 字符串。
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{\"nodes\":[],\"links\":[]}".into())
    }

    /// 最小 `[210.0, 297.0]`，按 `n.x + n.w + 10` 取上整。
    pub fn bounds(&self) -> [f64; 2] {
        let mut w = 210.0_f64;
        let mut h = 297.0_f64;
        for n in &self.nodes {
            w = w.max(n.x + n.w + 10.0);
            h = h.max(n.y + n.h + 10.0);
        }
        [w.ceil(), h.ceil()]
    }

    /// 紧凑几何外接框（毫米，含连线拐点与 2mm 留白，供桌面端新建紧凑流程图元素定框高宽）。
    pub fn tight_bounds(&self) -> [f64; 2] {
        let mut max_x = 10.0_f64;
        let mut max_y = 10.0_f64;
        for n in &self.nodes {
            max_x = max_x.max(n.x + n.w + 2.0);
            max_y = max_y.max(n.y + n.h + 2.0);
        }
        for p in self.to_paths() {
            for pt in p {
                max_x = max_x.max(pt[0] + 2.0);
                max_y = max_y.max(pt[1] + 2.0);
            }
        }
        [max_x, max_y]
    }

    fn node(&self, id: &str) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }

    /// 。
    fn parts(n: &Node) -> Vec<Vec<Seg>> {
        match n.shape.as_str() {
            "header" => vec![shapes::rect(n.x, n.y, n.w, n.h), shapes::rect(n.x + n.w / 2.0 - 0.1, n.y, 0.2, n.h)],
            "rect" => vec![shapes::rect(n.x, n.y, n.w, n.h)],
            "ellipse" => vec![shapes::ellipse(n.x, n.y, n.w, n.h)],
            "diamond" => {
                // GeneralPath（Path2D.Float）：坐标先转 float 存
                let f = |v: f64| v as f32 as f64;
                vec![vec![
                    Seg::Move(f(n.cx()), f(n.y)),
                    Seg::Line(f(n.x + n.w), f(n.cy())),
                    Seg::Line(f(n.cx()), f(n.y + n.h)),
                    Seg::Line(f(n.x), f(n.cy())),
                    Seg::Close,
                ]]
            }
            _ => vec![shapes::round_rect(n.x, n.y, n.w, n.h, 3.0, 3.0)],
        }
    }

    /// 正交折线。
    fn route(a: &Node, sa: &str, b: &Node, sb: &str) -> Vec<[f64; 2]> {
        let p = a.anchor(sa);
        let q = b.anchor(sb);
        let is_h = |s: &str| s == "E" || s == "W";
        if sa == "E" && sb == "W" && p[0] >= q[0] {
            let right = (a.x + a.w).max(b.x + b.w) + 3.0;
            let left = a.x.min(b.x) - 3.0;
            let top = a.y.min(b.y) - 3.0;
            return vec![p, [right, p[1]], [right, top], [left, top], [left, q[1]], q];
        }
        if sa == "W" && sb == "E" && p[0] <= q[0] {
            let left = a.x.min(b.x) - 3.0;
            let right = (a.x + a.w).max(b.x + b.w) + 3.0;
            let top = a.y.min(b.y) - 3.0;
            return vec![p, [left, p[1]], [left, top], [right, top], [right, q[1]], q];
        }
        let mut pts = vec![p];
        if is_h(sa) && is_h(sb) {
            let mx = (p[0] + q[0]) / 2.0;
            pts.push([mx, p[1]]);
            pts.push([mx, q[1]]);
        } else if !is_h(sa) && !is_h(sb) {
            let my = (p[1] + q[1]) / 2.0;
            pts.push([p[0], my]);
            pts.push([q[0], my]);
        } else if is_h(sa) {
            pts.push([q[0], p[1]]);
        } else {
            pts.push([p[0], q[1]]);
        }
        pts.push(q);
        pts
    }

    /// 有手工拐点时用它们当中间点。
    fn route_link(l: &Link, a: &Node, b: &Node) -> Vec<[f64; 2]> {
        let auto = Self::route(a, &l.from_side, b, &l.to_side);
        if l.bends.is_empty() || auto.len() < 2 {
            return auto;
        }
        let mut pts = vec![auto[0]];
        pts.extend(l.bends.iter().copied());
        pts.push(auto[auto.len() - 1]);
        pts
    }

    /// 每个节点外形按 0.3mm 展平（至少 2 个点才要），再加每条连线（毫米）。
    pub fn to_paths(&self) -> Vec<Vec<[f64; 2]>> {
        let mut out = Vec::new();
        for n in &self.nodes {
            for s in Self::parts(n) {
                let pts: Vec<[f64; 2]> = shapes::flatten(&s, 0.3).into_iter().map(|(x, y)| [x, y]).collect();
                if pts.len() >= 2 {
                    out.push(pts);
                }
            }
        }
        for l in &self.links {
            if let (Some(a), Some(b)) = (self.node(&l.from), self.node(&l.to)) {
                out.push(Self::route_link(l, a, b));
            }
        }
        out
    }

    /// 完整带文字、双格表头 `right`、连线 `label`、连线终点箭头与 `$LaTeX$` 内嵌公式的毫米折线刀路。
    pub fn to_rich_paths(&self, ctx: &mut crate::layout::Ctx) -> Vec<Vec<[f64; 2]>> {
        let mut out = self.to_paths();
        let default_font: Vec<String> = ctx.fonts.file_names().next().into_iter().collect();

        // 1. 连线箭头与连线标签
        for l in &self.links {
            if let (Some(a), Some(b)) = (self.node(&l.from), self.node(&l.to)) {
                let pts = Self::route_link(l, a, b);
                if pts.len() >= 2 {
                    if let Some(arrow) = Self::arrow_head_for_polyline(&pts) {
                        out.push(arrow);
                    }
                    if !l.label.trim().is_empty() {
                        let mid = pts.len() / 2;
                        let p0 = pts[mid - 1];
                        let p1 = pts[mid];
                        let mx = (p0[0] + p1[0]) * 0.5;
                        let my = (p0[1] + p1[1]) * 0.5;
                        if mx.is_finite() && my.is_finite() {
                            Self::emit_box_text(ctx, &default_font, &l.label, mx - 12.0, my - 5.0, 24.0, 4.5, 1, &mut out);
                        }
                    }
                }
            }
        }

        // 2. 节点框内文字（含双格表头 `header` 右格 `right` 与 `$...$` 公式）
        for n in &self.nodes {
            if n.shape == "header" {
                Self::emit_box_text(ctx, &default_font, &n.text, n.x, n.y, n.w * 0.5, n.h, n.align, &mut out);
                Self::emit_box_text(ctx, &default_font, &n.right, n.x + n.w * 0.5, n.y, n.w * 0.5, n.h, n.align, &mut out);
            } else {
                Self::emit_box_text(ctx, &default_font, &n.text, n.x, n.y, n.w, n.h, n.align, &mut out);
            }
        }
        out
    }

    fn arrow_head_for_polyline(pts: &[[f64; 2]]) -> Option<Vec<[f64; 2]>> {
        let p1 = *pts.last()?;
        if !p1[0].is_finite() || !p1[1].is_finite() {
            return None;
        }
        for &p0 in pts[..pts.len() - 1].iter().rev() {
            if !p0[0].is_finite() || !p0[1].is_finite() {
                continue;
            }
            let dx = p1[0] - p0[0];
            let dy = p1[1] - p0[1];
            let len = dx.hypot(dy);
            if len.is_finite() && len >= 0.2 {
                let (ux, uy) = (dx / len, dy / len);
                let (nx, ny) = (-uy, ux);
                let al = 2.2_f64.min(len * 0.6);
                let aw = 0.95_f64;
                return Some(vec![
                    [p1[0] - ux * al + nx * aw, p1[1] - uy * al + ny * aw],
                    p1,
                    [p1[0] - ux * al - nx * aw, p1[1] - uy * al - ny * aw],
                ]);
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_box_text(
        ctx: &mut crate::layout::Ctx,
        default_font: &[String],
        body: &str,
        bx: f64,
        by: f64,
        bw: f64,
        bh: f64,
        align: i32,
        out: &mut Vec<Vec<[f64; 2]>>,
    ) {
        let t = body.trim();
        if t.is_empty() || !bx.is_finite() || !by.is_finite() || !bw.is_finite() || !bh.is_finite() || bw <= 2.0 || bh <= 2.0 {
            return;
        }
        // 支持整段 `$$...$$` 或单对 `$...$`（内部不含额外 `$`）公式直接渲染为矢量刀路
        let pure_latex = if let Some(inner) = t.strip_prefix("$$").and_then(|s| s.strip_suffix("$$")) {
            let trimmed = inner.trim();
            (!trimmed.is_empty() && !trimmed.contains('$')).then_some(trimmed)
        } else if let Some(inner) = t.strip_prefix('$').and_then(|s| s.strip_suffix('$')) {
            let trimmed = inner.trim();
            (!trimmed.is_empty() && !trimmed.contains('$')).then_some(trimmed)
        } else {
            None
        };
        if let Some(latex) = pure_latex {
            let sz = (bh * 0.48).clamp(2.8, 7.0);
            if let Ok(f) = bh_formula::outline_mm(latex, sz) {
                let scale = ((bw - 2.0).max(0.5) / f.width.max(0.1)).min((bh - 1.5).max(0.5) / f.height.max(0.1)).min(1.0);
                let fw = f.width * scale;
                let fh = f.height * scale;
                let ox = match align {
                    0 => bx + 1.5,
                    2 => bx + (bw - fw - 1.5).max(0.5),
                    _ => bx + (bw - fw) * 0.5,
                };
                let oy = by + (bh - fh) * 0.5;
                for poly in f.paths {
                    if poly.len() >= 2 {
                        out.push(poly.into_iter().map(|[x, y]| [ox + x * scale, oy + y * scale]).collect());
                    }
                }
                return;
            }
        }

        // 若含内嵌多段 `$...$`（如 "$a$ + $b$" 或 "设 $x^2$"），且整段去掉 `$` 后可作为单行混合片段排版
        if t.contains('$')
            && !t.contains('\n')
            && Self::emit_inline_mixed_math(ctx, default_font, t, bx, by, bw, bh, align, out)
        {
            return;
        }

        if default_font.is_empty() {
            return;
        }
        let plain_clean: String = t.chars().filter(|&c| c != '$').collect();
        let text_to_draw = if plain_clean.trim().is_empty() { t } else { plain_clean.as_str() };
        let line_cnt = text_to_draw.lines().count().max(1) as f32;
        let d = bh_config::DefaultConfig::default();
        let mut pi = bh_config::model::PageInfo::defaults(&d);
        pi.page_width = (bw as f32 - 1.6).max(1.0);
        pi.page_height = (bh as f32 - 0.8).max(1.5);
        let fit_gap = ((bh as f32 - 1.0).max(2.0) / line_cnt - 0.5).clamp(2.2, 5.5);
        pi.line_gap = ((bh as f32) * 0.42).clamp(2.5, 5.5).min(fit_gap);
        pi.line_gap_offset = 0.4;
        pi.space = 0.4;
        pi.font_size = 100.0;
        pi.font_path = Some(default_font.to_vec());
        pi.font_chance = Some(vec![1; default_font.len()]);

        let mut gl = Vec::new();
        crate::layout::layout(ctx, text_to_draw, &pi, &mut gl, 0.0);
        if gl.is_empty() {
            return;
        }
        let b = crate::geom::bounds_all(&gl);
        if !b.a.is_finite() || !b.c.is_finite() {
            return;
        }
        let tw_mm = ctx.px2mm(b.c - b.a) as f64;
        let th_mm = ctx.px2mm(b.d - b.b) as f64;
        let ox = match align {
            0 => bx + 1.5 - ctx.px2mm(b.a) as f64,
            2 => bx + bw - 1.5 - tw_mm - ctx.px2mm(b.a) as f64,
            _ => bx + (bw - tw_mm) * 0.5 - ctx.px2mm(b.a) as f64,
        };
        let oy = by + (bh - th_mm) * 0.5 - ctx.px2mm(b.b) as f64;

        for p in &gl {
            let mut cur_seg: Vec<[f64; 2]> = Vec::new();
            for (ty, px_x, px_y) in p.iter() {
                let pt = [ox + ctx.px2mm(px_x) as f64, oy + ctx.px2mm(px_y) as f64];
                if ty == bh_gcode::MOVE {
                    if cur_seg.len() >= 2 {
                        out.push(std::mem::take(&mut cur_seg));
                    } else {
                        cur_seg.clear();
                    }
                    cur_seg.push(pt);
                } else if ty == bh_gcode::LINE {
                    cur_seg.push(pt);
                }
            }
            if cur_seg.len() >= 2 {
                out.push(cur_seg);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_inline_mixed_math(
        ctx: &mut crate::layout::Ctx,
        default_font: &[String],
        t: &str,
        bx: f64,
        by: f64,
        bw: f64,
        bh: f64,
        align: i32,
        out: &mut Vec<Vec<[f64; 2]>>,
    ) -> bool {
        let mut seg_polys: Vec<InlineRunSeg> = Vec::new();
        let sz = (bh * 0.44).clamp(2.6, 6.0);
        let mut rest = t;
        let mut found_math = false;
        while !rest.is_empty() {
            if let Some(start) = rest.find('$') {
                let before = &rest[..start];
                if !before.is_empty() {
                    if let Some(tp) = Self::measure_plain_run(ctx, default_font, before, sz) {
                        seg_polys.push(tp);
                    }
                }
                let after_first = &rest[start + 1..];
                let is_double = after_first.starts_with('$');
                let after_open = if is_double { &after_first[1..] } else { after_first };
                let delim = if is_double { "$$" } else { "$" };
                if let Some(end) = after_open.find(delim) {
                    let math_src = after_open[..end].trim();
                    if !math_src.is_empty() {
                        if let Ok(f) = bh_formula::outline_mm(math_src, sz) {
                            found_math = true;
                            seg_polys.push((f.width.max(0.5), f.height.max(0.5), f.paths));
                        }
                    }
                    rest = &after_open[end + delim.len()..];
                } else {
                    if let Some(tp) = Self::measure_plain_run(ctx, default_font, after_open, sz) {
                        seg_polys.push(tp);
                    }
                    break;
                }
            } else {
                if let Some(tp) = Self::measure_plain_run(ctx, default_font, rest, sz) {
                    seg_polys.push(tp);
                }
                break;
            }
        }
        if !found_math || seg_polys.is_empty() {
            return false;
        }
        let gap = 0.8_f64;
        let total_w: f64 = seg_polys.iter().map(|s| s.0).sum::<f64>() + gap * (seg_polys.len().saturating_sub(1) as f64);
        let max_h: f64 = seg_polys.iter().map(|s| s.1).fold(0.5_f64, f64::max);
        let scale = ((bw - 2.0).max(0.5) / total_w.max(0.1)).min((bh - 1.2).max(0.5) / max_h.max(0.1)).min(1.0);
        let scaled_w = total_w * scale;
        let mut cur_x = match align {
            0 => bx + 1.5,
            2 => bx + (bw - scaled_w - 1.5).max(0.5),
            _ => bx + (bw - scaled_w) * 0.5,
        };
        for (sw, sh, polys) in seg_polys {
            let oy = by + (bh - sh * scale) * 0.5;
            for poly in polys {
                if poly.len() >= 2 {
                    out.push(poly.into_iter().map(|[x, y]| [cur_x + x * scale, oy + y * scale]).collect());
                }
            }
            cur_x += (sw + gap) * scale;
        }
        true
    }

    fn measure_plain_run(
        ctx: &mut crate::layout::Ctx,
        default_font: &[String],
        text: &str,
        sz_mm: f64,
    ) -> Option<InlineRunSeg> {
        if text.trim().is_empty() {
            return Some((sz_mm * 0.45 * text.chars().count() as f64, sz_mm, Vec::new()));
        }
        if default_font.is_empty() {
            return None;
        }
        let d = bh_config::DefaultConfig::default();
        let mut pi = bh_config::model::PageInfo::defaults(&d);
        pi.page_width = 500.0;
        pi.page_height = 50.0;
        pi.line_gap = sz_mm as f32;
        pi.line_gap_offset = 0.5;
        pi.space = 0.4;
        pi.font_size = 100.0;
        pi.font_path = Some(default_font.to_vec());
        pi.font_chance = Some(vec![1; default_font.len()]);
        let mut gl = Vec::new();
        crate::layout::layout(ctx, text, &pi, &mut gl, 0.0);
        if gl.is_empty() {
            return Some((sz_mm * 0.5, sz_mm, Vec::new()));
        }
        let b = crate::geom::bounds_all(&gl);
        if !b.a.is_finite() || !b.c.is_finite() {
            return None;
        }
        let w_mm = (ctx.px2mm(b.c - b.a) as f64).max(0.3);
        let h_mm = (ctx.px2mm(b.d - b.b) as f64).max(0.3);
        let mut polys = Vec::new();
        for p in &gl {
            let mut cur_seg = Vec::new();
            for (ty, px_x, px_y) in p.iter() {
                let pt = [ctx.px2mm(px_x - b.a) as f64, ctx.px2mm(px_y - b.b) as f64];
                if ty == bh_gcode::MOVE {
                    if cur_seg.len() >= 2 {
                        polys.push(std::mem::take(&mut cur_seg));
                    } else {
                        cur_seg.clear();
                    }
                    cur_seg.push(pt);
                } else if ty == bh_gcode::LINE {
                    cur_seg.push(pt);
                }
            }
            if cur_seg.len() >= 2 {
                polys.push(cur_seg);
            }
        }
        Some((w_mm, h_mm, polys))
    }
}

type InlineRunSeg = (f64, f64, Vec<Vec<[f64; 2]>>);
