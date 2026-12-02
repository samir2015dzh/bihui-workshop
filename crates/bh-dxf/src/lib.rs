//! 纯 Rust 的 CAD DXF 解析与路径生成模块。
//!
//! 覆盖：
//! - ASCII DXF 与 Binary DXF（`AutoCAD Binary DXF\r\n\x1a\0`，完整支持 8 字节 `160..=169` 与二进制块 `1004`）双格式组码读取，支持 UTF-8 / GBK 自动探测。
//! - `HEADER` 段 `$INSUNITS` 单位自动换算毫米（无单位或 `0` 按用户既定口径视为 `1.0 mm`；米/千米等大单位自动预缩放到毫米精度）。
//! - `BLOCKS` 段块定义解析与 `INSERT` 块引用递归展开（含插入点、缩放、旋转后的局部轴行列阵列、循环块防护、总图元上限与 OCS `230 < 0` 镜像）。
//! - 实体：`LINE`、`CIRCLE`、`ARC`（含 180° 半圆弧精度保护）、`LWPOLYLINE`（含 `bulge` 凸度圆弧段与闭合标志）、
//!   传统 `POLYLINE` + `VERTEX` + `SEQEND`、`ELLIPSE`、`SPLINE`（De Boor 任意阶 B 样条求值）、
//!   `SOLID` / `TRACE` / `3DFACE`、`POINT`、`TEXT` / `MTEXT`（清洗 `\U+XXXX`、段落/字体控制码并通过 `bh-svg` 系统字体转轮廓）。

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use bh_svg::{Axes, FontLibrary};

const MAX_EMITTED_ENTITIES: usize = 200_000;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("DXF 解析失败：{0}")]
    Parse(String),
    #[error("DXF 转 SVG 路径失败：{0}")]
    Svg(#[from] bh_svg::Error),
}

/// DXF 文本编码选项（对齐界面 `UTF-8` / `GBK` 下拉框，默认自动探测）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DxfEncoding {
    #[default]
    Auto,
    Utf8,
    Gbk,
}

/// DXF 页签转换参数。
#[derive(Debug, Clone)]
pub struct Options {
    pub dpi: i32,
    /// 路径简化滑块 `0..=100`（`0` 为关闭）。
    pub simplify_slider: i32,
    /// 界面缩放比例（默认 `1.0`）。
    pub scale: f32,
    /// 内部额外缩放（默认 `1.0`）。
    pub internal_scale: f32,
    /// `DxfTab` 默认 `true`（把 SVG 向下 Y 翻回向上再进 `to_generator_paths`）。
    pub reverse_y: bool,
    pub encoding: DxfEncoding,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            dpi: 96,
            simplify_slider: 0,
            scale: 1.0,
            internal_scale: 1.0,
            reverse_y: true,
            encoding: DxfEncoding::Auto,
        }
    }
}

/// 按 `$INSUNITS` 组码 70 返回每 1 DXF 单位对应的毫米数。
pub fn insunits_to_mm(code: i32) -> f32 {
    match code {
        1 => 25.4,
        2 => 304.8,
        4 => 1.0,
        5 => 10.0,
        6 => 1000.0,
        7 => 1_000_000.0,
        8 => 0.000_025_4,
        9 => 0.0254,
        10 => 914.4,
        12 => 1.0e-6,
        13 => 0.001,
        14 => 100.0,
        _ => 1.0, // 0（无单位）或未覆盖单位统一按 1mm
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PolyVertex {
    pub x: f64,
    pub y: f64,
    pub bulge: f64,
}

#[derive(Debug, Clone)]
pub enum Entity {
    Line { x1: f64, y1: f64, x2: f64, y2: f64, ocs_flip_x: bool },
    Circle { cx: f64, cy: f64, r: f64, ocs_flip_x: bool },
    Arc { cx: f64, cy: f64, r: f64, start_deg: f64, end_deg: f64, ocs_flip_x: bool },
    Polyline { vertices: Vec<PolyVertex>, closed: bool, ocs_flip_x: bool },
    Ellipse { cx: f64, cy: f64, mx: f64, my: f64, ratio: f64, start_param: f64, end_param: f64 },
    Spline { degree: usize, knots: Vec<f64>, controls: Vec<[f64; 2]>, weights: Vec<f64>, fits: Vec<[f64; 2]>, closed: bool },
    Solid { pts: Vec<[f64; 2]>, ocs_flip_x: bool },
    Point { x: f64, y: f64 },
    Text { x: f64, y: f64, height: f64, rotation_deg: f64, text: String, ocs_flip_x: bool },
    Insert {
        block: String,
        x: f64,
        y: f64,
        sx: f64,
        sy: f64,
        rotation_deg: f64,
        cols: usize,
        rows: usize,
        col_spacing: f64,
        row_spacing: f64,
        ocs_flip_x: bool,
    },
}

#[derive(Debug, Clone, Default)]
pub struct BlockDef {
    pub base_x: f64,
    pub base_y: f64,
    pub entities: Vec<Entity>,
}

#[derive(Debug, Clone, Default)]
pub struct DxfDocument {
    pub insunits: i32,
    pub blocks: HashMap<String, BlockDef>,
    pub entities: Vec<Entity>,
}

impl DxfDocument {
    pub fn unit_mm(&self) -> f32 {
        insunits_to_mm(self.insunits)
    }

    pub fn parse(bytes: &[u8], encoding: DxfEncoding) -> Result<Self, Error> {
        let pairs = if bytes.starts_with(b"AutoCAD Binary DXF\r\n\x1a\0") {
            read_binary_pairs(&bytes[22..], encoding)?
        } else {
            let text = decode_bytes(bytes, encoding);
            read_ascii_pairs(&text)?
        };
        parse_pairs(&pairs)
    }

    /// 导出为与 Kabeja `SVGGenerator` 坐标系一致的 SVG（外层 `scale(1,-1)` 翻转 CAD 的向上 Y 轴）。
    pub fn to_svg(&self) -> String {
        self.to_svg_with_prescale(1.0)
    }

    pub fn to_svg_with_prescale(&self, prescale: f64) -> String {
        let mut s = String::with_capacity(4096);
        if (prescale - 1.0).abs() > 1e-9 {
            let _ = write!(s, "<svg xmlns=\"http://www.w3.org/2000/svg\"><g transform=\"scale({prescale},{})\">", -prescale);
        } else {
            s.push_str("<svg xmlns=\"http://www.w3.org/2000/svg\"><g transform=\"scale(1,-1)\">");
        }
        let mut visiting = HashSet::new();
        let mut emitted = 0usize;
        for e in &self.entities {
            self.write_entity(&mut s, e, 0, &mut visiting, &mut emitted);
        }
        s.push_str("</g></svg>");
        s
    }

    fn write_entity<'a>(
        &'a self,
        out: &mut String,
        e: &'a Entity,
        depth: usize,
        visiting: &mut HashSet<&'a str>,
        emitted: &mut usize,
    ) {
        if depth > 12 || *emitted >= MAX_EMITTED_ENTITIES {
            return;
        }
        *emitted += 1;
        match e {
            Entity::Line { x1, y1, x2, y2, ocs_flip_x } if all_sane(&[*x1, *y1, *x2, *y2]) => {
                let sgn = if *ocs_flip_x { -1.0 } else { 1.0 };
                let _ = write!(
                    out,
                    "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\"/>",
                    svg_num(sgn * x1),
                    svg_num(*y1),
                    svg_num(sgn * x2),
                    svg_num(*y2)
                );
            }
            Entity::Circle { cx, cy, r, ocs_flip_x } if *r > 0.0 && all_sane(&[*cx, *cy, *r]) => {
                let sgn = if *ocs_flip_x { -1.0 } else { 1.0 };
                let _ = write!(out, "<circle cx=\"{}\" cy=\"{}\" r=\"{}\"/>", svg_num(sgn * cx), svg_num(*cy), svg_num(*r));
            }
            Entity::Arc { cx, cy, r, start_deg, end_deg, ocs_flip_x }
                if *r > 0.0 && all_sane(&[*cx, *cy, *r]) && start_deg.is_finite() && end_deg.is_finite() =>
            {
                let sweep_deg = if *end_deg - *start_deg >= 359.999_9 {
                    360.0
                } else {
                    let rem = (*end_deg - *start_deg).rem_euclid(360.0);
                    if rem <= 1e-9 { 360.0 } else { rem }
                };
                if *ocs_flip_x {
                    out.push_str("<g transform=\"scale(-1,1)\">");
                }
                if sweep_deg >= 359.999_9 {
                    let _ = write!(out, "<circle cx=\"{}\" cy=\"{}\" r=\"{}\"/>", svg_num(*cx), svg_num(*cy), svg_num(*r));
                } else {
                    let a0 = start_deg.rem_euclid(360.0).to_radians();
                    let a1 = (start_deg.rem_euclid(360.0) + sweep_deg).to_radians();
                    let (x0, y0) = (cx + r * a0.cos(), cy + r * a0.sin());
                    let (x1, y1) = (cx + r * a1.cos(), cy + r * a1.sin());
                    let chord = (x1 - x0).hypot(y1 - y0);
                    // 防止 180° 半圆弧在 f64 -> 文本 -> f32 转换时向下舍入 1 ULP 触发 jpath sqrt(-ε) = NaN 退化成直线
                    let r_safe = r.max(0.5 * chord * (1.0 + 2.0e-6));
                    let large = i32::from(sweep_deg > 180.0);
                    let _ = write!(
                        out,
                        "<path d=\"M {} {} A {} {} 0 {large} 1 {} {}\"/>",
                        svg_num(x0),
                        svg_num(y0),
                        svg_num(r_safe),
                        svg_num(r_safe),
                        svg_num(x1),
                        svg_num(y1)
                    );
                }
                if *ocs_flip_x {
                    out.push_str("</g>");
                }
            }
            Entity::Polyline { vertices, closed, ocs_flip_x }
                if vertices.len() >= 2 && vertices.iter().all(|v| all_sane(&[v.x, v.y])) =>
            {
                if *ocs_flip_x {
                    out.push_str("<g transform=\"scale(-1,1)\">");
                }
                out.push_str("<path d=\"");
                let v0 = vertices[0];
                let _ = write!(out, "M {} {}", svg_num(v0.x), svg_num(v0.y));
                let seg_count = if *closed { vertices.len() } else { vertices.len() - 1 };
                for i in 0..seg_count {
                    let a = vertices[i];
                    let b = vertices[(i + 1) % vertices.len()];
                    append_bulge_seg(out, a, b);
                }
                out.push_str("\"/>");
                if *ocs_flip_x {
                    out.push_str("</g>");
                }
            }
            Entity::Ellipse { cx, cy, mx, my, ratio, start_param, end_param }
                if all_sane(&[*cx, *cy, *mx, *my, *ratio]) && start_param.is_finite() && end_param.is_finite() =>
            {
                let major = mx.hypot(*my);
                if major > 1e-9 && *ratio > 0.0 {
                    let minor = major * ratio;
                    let rot = my.atan2(*mx);
                    let (cos_r, sin_r) = (rot.cos(), rot.sin());
                    let span = if *end_param - *start_param >= std::f64::consts::TAU - 1e-9 {
                        std::f64::consts::TAU
                    } else {
                        let rem = (*end_param - *start_param).rem_euclid(std::f64::consts::TAU);
                        if rem <= 1e-9 { std::f64::consts::TAU } else { rem }
                    };
                    let t0 = start_param.rem_euclid(std::f64::consts::TAU);
                    let steps = ((span / std::f64::consts::TAU * 128.0).ceil() as usize).clamp(16, 256);
                    out.push_str("<path d=\"");
                    for i in 0..=steps {
                        let t = t0 + span * (i as f64 / steps as f64);
                        let (lx, ly) = (major * t.cos(), minor * t.sin());
                        let x = cx + lx * cos_r - ly * sin_r;
                        let y = cy + lx * sin_r + ly * cos_r;
                        let cmd = if i == 0 { 'M' } else { 'L' };
                        if i > 0 {
                            out.push(' ');
                        }
                        let _ = write!(out, "{cmd} {} {}", svg_num(x), svg_num(y));
                    }
                    out.push_str("\"/>");
                }
            }
            Entity::Spline { degree, knots, controls, weights, fits, closed } => {
                let pts = eval_spline(*degree, knots, controls, weights, fits, *closed);
                if pts.len() >= 2 && pts.iter().all(|p| all_sane(p)) {
                    out.push_str("<path d=\"");
                    for (i, [x, y]) in pts.iter().enumerate() {
                        let cmd = if i == 0 { 'M' } else { 'L' };
                        if i > 0 {
                            out.push(' ');
                        }
                        let _ = write!(out, "{cmd} {} {}", svg_num(*x), svg_num(*y));
                    }
                    if *closed {
                        out.push_str(" Z");
                    }
                    out.push_str("\"/>");
                }
            }
            Entity::Solid { pts, ocs_flip_x } if pts.len() >= 3 && pts.iter().all(|p| all_sane(p)) => {
                let sgn = if *ocs_flip_x { -1.0 } else { 1.0 };
                out.push_str("<path d=\"");
                let order: &[usize] = if pts.len() >= 4 { &[0, 1, 3, 2] } else { &[0, 1, 2] };
                for (k, &idx) in order.iter().enumerate() {
                    let [x, y] = pts[idx];
                    let cmd = if k == 0 { 'M' } else { 'L' };
                    if k > 0 {
                        out.push(' ');
                    }
                    let _ = write!(out, "{cmd} {} {}", svg_num(sgn * x), svg_num(y));
                }
                out.push_str(" Z\"/>");
            }
            Entity::Point { x, y } if all_sane(&[*x, *y]) => {
                let _ = write!(
                    out,
                    "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\"/>",
                    svg_num(*x),
                    svg_num(*y),
                    svg_num(*x + 0.05),
                    svg_num(*y)
                );
            }
            Entity::Text { x, y, height, rotation_deg, text, ocs_flip_x }
                if !text.trim().is_empty() && *height > 0.0 && *height <= 1e6 && all_sane(&[*x, *y, *height, *rotation_deg]) =>
            {
                let sgn = if *ocs_flip_x { -1.0 } else { 1.0 };
                let esc = xml_escape(text);
                let mut cur_y = *y;
                let tx = svg_num(sgn * x);
                let rot = svg_num(*rotation_deg);
                let h_clean = svg_num(*height);
                for line in esc.split('\n') {
                    if !line.is_empty() {
                        let cy = svg_num(cur_y);
                        let _ = write!(
                            out,
                            "<g transform=\"translate({tx},{cy}) rotate({rot}) scale(1,-1)\"><text x=\"0\" y=\"0\" font-size=\"{h_clean}\">{line}</text></g>"
                        );
                    }
                    cur_y -= height * 1.35;
                }
            }
            Entity::Insert { block, x, y, sx, sy, rotation_deg, cols, rows, col_spacing, row_spacing, ocs_flip_x }
                if all_sane(&[*x, *y, *sx, *sy, *rotation_deg, *col_spacing, *row_spacing]) =>
            {
                if visiting.contains(block.as_str()) {
                    return;
                }
                if let Some(blk) = self.blocks.get(block) {
                    if blk.entities.is_empty() || !all_sane(&[blk.base_x, blk.base_y]) {
                        return;
                    }
                    visiting.insert(block.as_str());
                    let c_cnt = (*cols).clamp(1, 512);
                    let r_cnt = (*rows).clamp(1, 512);
                    let eff_sx = svg_num(if *ocs_flip_x { -*sx } else { *sx });
                    let eff_x = svg_num(if *ocs_flip_x { -*x } else { *x });
                    let eff_y = svg_num(*y);
                    let eff_rot = svg_num(*rotation_deg);
                    let eff_sy = svg_num(*sy);
                    let bx = svg_num(-blk.base_x);
                    let by = svg_num(-blk.base_y);
                    let mut empty_block_instance = false;
                    for r in 0..r_cnt {
                        if empty_block_instance {
                            break;
                        }
                        for c in 0..c_cnt {
                            if r > 0 || c > 0 {
                                if *emitted >= MAX_EMITTED_ENTITIES {
                                    break;
                                }
                                *emitted += 1;
                            } else if *emitted >= MAX_EMITTED_ENTITIES {
                                break;
                            }
                            let lx = svg_num(c as f64 * col_spacing);
                            let ly = svg_num(r as f64 * row_spacing);
                            let mark = out.len();
                            // 按 DXF 规范：先移至插入点并旋转，再沿局部旋转轴做阵列偏移，最后缩放并减基点
                            let _ = write!(
                                out,
                                "<g transform=\"translate({eff_x},{eff_y}) rotate({eff_rot}) translate({lx},{ly}) scale({eff_sx},{eff_sy}) translate({bx},{by})\">"
                            );
                            let after_open = out.len();
                            for child in &blk.entities {
                                self.write_entity(out, child, depth + 1, visiting, emitted);
                            }
                            if out.len() == after_open {
                                out.truncate(mark);
                                empty_block_instance = true;
                                break;
                            }
                            out.push_str("</g>");
                        }
                    }
                    visiting.remove(block.as_str());
                }
            }
            _ => {}
        }
    }
}

#[inline]
fn all_sane(vals: &[f64]) -> bool {
    vals.iter().all(|v| v.is_finite() && v.abs() <= 1e30)
}

/// 清理 CAD 常见的 `< 1e-45` 亚正规/近零残差，避免 `bh_svg::numparse` 按 `f32` 指数下限判为非法数字。
#[inline]
fn svg_num(v: f64) -> f64 {
    if v.abs() < 1e-30 {
        0.0
    } else {
        v
    }
}

fn append_bulge_seg(out: &mut String, a: PolyVertex, b: PolyVertex) {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let chord = dx.hypot(dy);
    if chord <= 1e-12 {
        return;
    }
    if !a.bulge.is_finite() || a.bulge.abs() <= 1e-9 || a.bulge.abs() > 1e6 {
        let _ = write!(out, " L {} {}", svg_num(b.x), svg_num(b.y));
    } else {
        let bg = a.bulge;
        let r = (chord * (1.0 + bg * bg) / (4.0 * bg.abs())).max(0.5 * chord * (1.0 + 2.0e-6));
        if !r.is_finite() || r > 1e9 {
            let _ = write!(out, " L {} {}", svg_num(b.x), svg_num(b.y));
            return;
        }
        let large = i32::from(bg.abs() > 1.0);
        let sweep = i32::from(bg > 0.0);
        let _ = write!(
            out,
            " A {} {} 0 {large} {sweep} {} {}",
            svg_num(r),
            svg_num(r),
            svg_num(b.x),
            svg_num(b.y)
        );
    }
}

fn eval_spline(
    degree: usize,
    knots: &[f64],
    controls: &[[f64; 2]],
    weights: &[f64],
    fits: &[[f64; 2]],
    closed: bool,
) -> Vec<[f64; 2]> {
    if controls.len() >= 2 && controls.iter().all(|c| all_sane(c)) {
        let n = controls.len();
        let p = degree.clamp(1, n - 1);
        let knots_valid = knots.len() == n + p + 1
            && knots.iter().all(|k| k.is_finite())
            && knots.windows(2).all(|w| w[1] >= w[0]);
        let kv: Vec<f64> = if knots_valid {
            knots.to_vec()
        } else {
            let mut u = vec![0.0; p + 1];
            let interior = n - 1 - p;
            for i in 1..=interior {
                u.push(i as f64 / (interior + 1) as f64);
            }
            u.resize(n + p + 1, 1.0);
            u
        };
        let t_min = kv[p];
        let t_max = kv[n];
        if t_max > t_min {
            let has_weights = weights.len() == n
                && weights.iter().any(|&w| w.is_finite() && w > 1e-9 && (w - 1.0).abs() > 1e-9);
            let steps = (n * 16).clamp(24, 512);
            let mut pts = Vec::with_capacity(steps + 1);
            for s in 0..=steps {
                let t = if s == steps {
                    t_max
                } else {
                    t_min + (t_max - t_min) * (s as f64 / steps as f64)
                };
                let pt = if has_weights {
                    de_boor_rational(p, &kv, controls, weights, t)
                } else {
                    de_boor(p, &kv, controls, t)
                };
                pts.push(pt);
            }
            if closed && pts.first() != pts.last() {
                if let Some(&first) = pts.first() {
                    pts.push(first);
                }
            }
            return pts;
        }
    }
    fits.iter().copied().filter(|p| all_sane(p)).collect()
}

fn find_knot_span(p: usize, n: usize, knots: &[f64], t: f64) -> usize {
    if t >= knots[n] {
        for i in (p..n).rev() {
            if knots[i] < knots[i + 1] {
                return i;
            }
        }
        return n.saturating_sub(1).max(p);
    }
    let mut k = p;
    for i in p..n {
        if t >= knots[i] && t < knots[i + 1] {
            k = i;
            break;
        }
    }
    k
}

fn de_boor(p: usize, knots: &[f64], ctrl: &[[f64; 2]], t: f64) -> [f64; 2] {
    let n = ctrl.len();
    let k = find_knot_span(p, n, knots, t);
    let mut d: Vec<[f64; 2]> = (0..=p).map(|j| ctrl[(j + k - p).min(n - 1)]).collect();
    for r in 1..=p {
        for j in (r..=p).rev() {
            let idx = j + k - p;
            let denom = knots.get(idx + p + 1 - r).copied().unwrap_or(1.0) - knots.get(idx).copied().unwrap_or(0.0);
            let alpha = if denom.abs() > 1e-30 { ((t - knots[idx]) / denom).clamp(0.0, 1.0) } else { 0.0 };
            d[j][0] = (1.0 - alpha) * d[j - 1][0] + alpha * d[j][0];
            d[j][1] = (1.0 - alpha) * d[j - 1][1] + alpha * d[j][1];
        }
    }
    d[p]
}

fn de_boor_rational(p: usize, knots: &[f64], ctrl: &[[f64; 2]], weights: &[f64], t: f64) -> [f64; 2] {
    let n = ctrl.len();
    let k = find_knot_span(p, n, knots, t);
    let mut d: Vec<[f64; 3]> = (0..=p)
        .map(|j| {
            let ci = (j + k - p).min(n - 1);
            let w = weights.get(ci).copied().filter(|w| w.is_finite() && *w > 1e-9).unwrap_or(1.0);
            [ctrl[ci][0] * w, ctrl[ci][1] * w, w]
        })
        .collect();
    for r in 1..=p {
        for j in (r..=p).rev() {
            let idx = j + k - p;
            let denom = knots.get(idx + p + 1 - r).copied().unwrap_or(1.0) - knots.get(idx).copied().unwrap_or(0.0);
            let alpha = if denom.abs() > 1e-30 { ((t - knots[idx]) / denom).clamp(0.0, 1.0) } else { 0.0 };
            d[j][0] = (1.0 - alpha) * d[j - 1][0] + alpha * d[j][0];
            d[j][1] = (1.0 - alpha) * d[j - 1][1] + alpha * d[j][1];
            d[j][2] = (1.0 - alpha) * d[j - 1][2] + alpha * d[j][2];
        }
    }
    let w = d[p][2];
    if w.abs() > 1e-18 {
        [d[p][0] / w, d[p][1] / w]
    } else {
        ctrl[k.min(n - 1)]
    }
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => {}
            _ => out.push(c),
        }
    }
    out
}

fn clean_dxf_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.peek().copied() {
                Some('P') => {
                    chars.next();
                    out.push('\n');
                }
                Some('~') => {
                    chars.next();
                    out.push(' ');
                }
                Some('U' | 'u') => {
                    chars.next();
                    if chars.peek() == Some(&'+') {
                        chars.next();
                        let mut hex = String::with_capacity(4);
                        for _ in 0..4 {
                            if let Some(&hc) = chars.peek() {
                                if hc.is_ascii_hexdigit() {
                                    hex.push(hc);
                                    chars.next();
                                } else {
                                    break;
                                }
                            }
                        }
                        if let Some(ch) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                            out.push(ch);
                        }
                    }
                }
                Some('S' | 's') => {
                    chars.next();
                    let mut stack_txt = String::new();
                    for ch in chars.by_ref() {
                        if ch == ';' {
                            break;
                        }
                        stack_txt.push(if matches!(ch, '^' | '#') { '/' } else { ch });
                    }
                    out.push_str(stack_txt.trim());
                }
                Some('p' | 'f' | 'F' | 'h' | 'H' | 'w' | 'W' | 'c' | 'C' | 'q' | 'Q' | 't' | 'T' | 'a' | 'A') => {
                    chars.next();
                    for ch in chars.by_ref() {
                        if ch == ';' {
                            break;
                        }
                    }
                }
                Some('\\' | '{' | '}') => {
                    out.push(chars.next().unwrap());
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
        } else if c != '{' && c != '}' {
            out.push(c);
        }
    }
    out.replace("%%%", "\x01")
        .replace("%%c", "⌀")
        .replace("%%C", "⌀")
        .replace("%%d", "°")
        .replace("%%D", "°")
        .replace("%%p", "±")
        .replace("%%P", "±")
        .replace("%%u", "")
        .replace("%%U", "")
        .replace("%%o", "")
        .replace("%%O", "")
        .replace('\x01', "%")
}

fn decode_bytes(bytes: &[u8], encoding: DxfEncoding) -> String {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    match encoding {
        DxfEncoding::Utf8 => String::from_utf8_lossy(bytes).into_owned(),
        DxfEncoding::Gbk => encoding_rs::GBK.decode(bytes).0.into_owned(),
        DxfEncoding::Auto => match std::str::from_utf8(bytes) {
            Ok(s) => s.to_string(),
            Err(_) => encoding_rs::GBK.decode(bytes).0.into_owned(),
        },
    }
}

fn read_ascii_pairs(text: &str) -> Result<Vec<(i32, String)>, Error> {
    let mut lines = text.lines();
    let mut out = Vec::new();
    while let Some(code_line) = lines.next() {
        let trimmed = code_line.trim();
        if trimmed.is_empty() && out.is_empty() {
            continue;
        }
        let Some(val_line) = lines.next() else {
            break;
        };
        let code: i32 = trimmed.parse().map_err(|_| Error::Parse(format!("非法 DXF 组码：{trimmed:?}")))?;
        let raw_val = val_line.strip_suffix('\r').unwrap_or(val_line);
        // 对文本组码（1、3）保留首尾空格以防跨 250 字节 MTEXT 分块丢空格
        let val = if matches!(code, 1 | 3) { raw_val.to_string() } else { raw_val.trim().to_string() };
        let is_eof = code == 0 && val.eq_ignore_ascii_case("EOF");
        out.push((code, val));
        if is_eof {
            break;
        }
    }
    if out.is_empty() {
        return Err(Error::Parse("空的 DXF 文件".into()));
    }
    Ok(out)
}

fn detect_utf16_binary_dxf(mut buf: &[u8]) -> bool {
    const UTF16_SECTION: [u8; 18] = [
        0x00, 0x00, b'S', 0, b'E', 0, b'C', 0, b'T', 0, b'I', 0, b'O', 0, b'N', 0, 0, 0,
    ];
    // 跳过可选的前导 999 注释（UTF-16LE 下为 `0xE7 0x03` + 双字节 NUL 结尾宽串）
    let mut guards = 0usize;
    while buf.len() >= 4 && buf[0] == 0xE7 && buf[1] == 0x03 && guards < 16 {
        guards += 1;
        let mut p = 2usize;
        let mut found_term = false;
        while p + 2 <= buf.len() {
            let u = u16::from_le_bytes([buf[p], buf[p + 1]]);
            p += 2;
            if u == 0 {
                found_term = true;
                break;
            }
        }
        if !found_term {
            return false;
        }
        buf = &buf[p..];
    }
    buf.starts_with(&UTF16_SECTION)
}

fn read_binary_pairs(mut data: &[u8], encoding: DxfEncoding) -> Result<Vec<(i32, String)>, Error> {
    let mut out = Vec::new();
    // AutoCAD R12 首组码为 1 字节 `0` 紧跟 `"SECTION\0"`；R13+ 统一使用 2 字节小端组码（即便首条是 999 注释）
    let is_r12 = data.len() >= 9 && data[0] == 0 && &data[1..9] == b"SECTION\0";
    let two_byte = !is_r12;
    let mut is_utf16 = two_byte && detect_utf16_binary_dxf(data);
    let mut prev_was_acadver = false;
    while !data.is_empty() {
        let code: i32 = if two_byte {
            if data.len() < 2 {
                break;
            }
            let c = i16::from_le_bytes([data[0], data[1]]) as i32;
            data = &data[2..];
            c
        } else {
            let b = data[0];
            data = &data[1..];
            if b == 255 {
                if data.len() < 2 {
                    break;
                }
                let c = i16::from_le_bytes([data[0], data[1]]) as i32;
                data = &data[2..];
                c
            } else {
                b as i32
            }
        };
        let val = match code {
            0..=9
            | 100..=102
            | 105
            | 300..=309
            | 320..=369
            | 390..=399
            | 410..=419
            | 430..=439
            | 470..=481
            | 999..=1003
            | 1005..=1009 => {
                let raw_s = if is_utf16 {
                    let mut u16s = Vec::new();
                    let mut pos = 0usize;
                    while pos + 2 <= data.len() {
                        let u = u16::from_le_bytes([data[pos], data[pos + 1]]);
                        pos += 2;
                        if u == 0 {
                            break;
                        }
                        u16s.push(u);
                    }
                    data = &data[pos.min(data.len())..];
                    String::from_utf16_lossy(&u16s)
                } else {
                    let nul = data.iter().position(|&b| b == 0).unwrap_or(data.len());
                    let decoded = decode_bytes(&data[..nul], encoding);
                    data = &data[(nul + 1).min(data.len())..];
                    decoded
                };
                let s = if matches!(code, 1 | 3) { raw_s } else { raw_s.trim().to_string() };
                if code == 9 && s.eq_ignore_ascii_case("$ACADVER") {
                    prev_was_acadver = true;
                } else if prev_was_acadver && code == 1 {
                    prev_was_acadver = false;
                    if two_byte
                        && s.trim()
                            .to_ascii_uppercase()
                            .strip_prefix("AC")
                            .and_then(|v| v.parse::<u32>().ok())
                            .is_some_and(|n| n >= 1021)
                    {
                        is_utf16 = true;
                    }
                } else {
                    prev_was_acadver = false;
                }
                s
            }
            10..=59 | 110..=149 | 210..=239 | 460..=469 | 1010..=1059 => {
                if data.len() < 8 {
                    break;
                }
                let f = f64::from_le_bytes(data[..8].try_into().unwrap());
                data = &data[8..];
                f.to_string()
            }
            60..=79 | 170..=179 | 270..=289 | 370..=389 | 400..=409 | 1060..=1070 => {
                if data.len() < 2 {
                    break;
                }
                let v = i16::from_le_bytes([data[0], data[1]]);
                data = &data[2..];
                v.to_string()
            }
            90..=99 | 420..=429 | 440..=459 | 1071 => {
                if data.len() < 4 {
                    break;
                }
                let v = i32::from_le_bytes(data[..4].try_into().unwrap());
                data = &data[4..];
                v.to_string()
            }
            160..=169 => {
                if data.len() < 8 {
                    break;
                }
                let v = i64::from_le_bytes(data[..8].try_into().unwrap());
                data = &data[8..];
                v.to_string()
            }
            290..=299 => {
                if data.is_empty() {
                    break;
                }
                let v = data[0];
                data = &data[1..];
                v.to_string()
            }
            310..=319 | 1004 => {
                if data.is_empty() {
                    break;
                }
                let n = data[0] as usize;
                data = &data[(1 + n).min(data.len())..];
                String::new()
            }
            _ => {
                if data.len() < 2 {
                    break;
                }
                data = &data[2..];
                String::new()
            }
        };
        let is_eof = code == 0 && val.eq_ignore_ascii_case("EOF");
        out.push((code, val));
        if is_eof {
            break;
        }
    }
    if out.is_empty() {
        return Err(Error::Parse("空的 DXF 文件".into()));
    }
    Ok(out)
}

fn parse_pairs(pairs: &[(i32, String)]) -> Result<DxfDocument, Error> {
    let mut doc = DxfDocument::default();
    let has_sections = pairs.iter().any(|(c, v)| *c == 0 && v.eq_ignore_ascii_case("SECTION"));
    if !has_sections {
        doc.entities = parse_entity_stream(pairs);
        return Ok(doc);
    }

    let mut i = 0;
    while i < pairs.len() {
        if pairs[i].0 == 0 && pairs[i].1.eq_ignore_ascii_case("SECTION") {
            i += 1;
            let mut sec_name = String::new();
            if i < pairs.len() && pairs[i].0 == 2 {
                sec_name = pairs[i].1.to_ascii_uppercase();
                i += 1;
            }
            let start = i;
            while i < pairs.len() && !(pairs[i].0 == 0 && pairs[i].1.eq_ignore_ascii_case("ENDSEC")) {
                i += 1;
            }
            let slice = &pairs[start..i];
            match sec_name.as_str() {
                "HEADER" => parse_header(slice, &mut doc),
                "BLOCKS" => parse_blocks(slice, &mut doc),
                "ENTITIES" => doc.entities = parse_entity_stream(slice),
                _ => {}
            }
        }
        i += 1;
    }
    Ok(doc)
}

fn parse_header(slice: &[(i32, String)], doc: &mut DxfDocument) {
    let mut i = 0;
    while i < slice.len() {
        if slice[i].0 == 9 && slice[i].1 == "$INSUNITS" {
            if let Some((_, val)) = slice.get(i + 1).filter(|(c, _)| *c == 70) {
                doc.insunits = val.parse().unwrap_or(0);
            }
        }
        i += 1;
    }
}

fn parse_blocks(slice: &[(i32, String)], doc: &mut DxfDocument) {
    let mut i = 0;
    while i < slice.len() {
        if slice[i].0 == 0 && slice[i].1.eq_ignore_ascii_case("BLOCK") {
            i += 1;
            let head_start = i;
            while i < slice.len() && slice[i].0 != 0 {
                i += 1;
            }
            let head = &slice[head_start..i];
            let name = prop_str(head, 2).unwrap_or("").to_string();
            let base_x = prop_f64(head, 10, 0.0);
            let base_y = prop_f64(head, 20, 0.0);
            let ent_start = i;
            while i < slice.len() && !(slice[i].0 == 0 && slice[i].1.eq_ignore_ascii_case("ENDBLK")) {
                i += 1;
            }
            if !name.is_empty() && !name.starts_with('*') {
                let entities = parse_entity_stream(&slice[ent_start..i]);
                doc.blocks.insert(name, BlockDef { base_x, base_y, entities });
            }
        }
        i += 1;
    }
}

fn parse_entity_stream(slice: &[(i32, String)]) -> Vec<Entity> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < slice.len() {
        if slice[i].0 != 0 {
            i += 1;
            continue;
        }
        let kind = slice[i].1.to_ascii_uppercase();
        i += 1;
        let props_start = i;
        while i < slice.len() && slice[i].0 != 0 {
            i += 1;
        }
        let props = &slice[props_start..i];
        if prop_i32(props, 67).unwrap_or(0) == 1 {
            continue;
        }
        let ocs_flip_x = prop_f64(props, 230, 1.0) < 0.0;
        match kind.as_str() {
            "LINE" => {
                out.push(Entity::Line {
                    x1: prop_f64(props, 10, 0.0),
                    y1: prop_f64(props, 20, 0.0),
                    x2: prop_f64(props, 11, 0.0),
                    y2: prop_f64(props, 21, 0.0),
                    ocs_flip_x: false,
                });
            }
            "CIRCLE" => {
                out.push(Entity::Circle {
                    cx: prop_f64(props, 10, 0.0),
                    cy: prop_f64(props, 20, 0.0),
                    r: prop_f64(props, 40, 0.0),
                    ocs_flip_x,
                });
            }
            "ARC" => {
                out.push(Entity::Arc {
                    cx: prop_f64(props, 10, 0.0),
                    cy: prop_f64(props, 20, 0.0),
                    r: prop_f64(props, 40, 0.0),
                    start_deg: prop_f64(props, 50, 0.0),
                    end_deg: prop_f64(props, 51, 360.0),
                    ocs_flip_x,
                });
            }
            "LWPOLYLINE" => {
                let closed = (prop_i32(props, 70).unwrap_or(0) & 1) != 0;
                let mut vertices: Vec<PolyVertex> = Vec::new();
                for (c, v) in props {
                    match *c {
                        10 => vertices.push(PolyVertex { x: v.parse().unwrap_or(0.0), y: 0.0, bulge: 0.0 }),
                        20 => {
                            if let Some(last) = vertices.last_mut() {
                                last.y = v.parse().unwrap_or(0.0);
                            }
                        }
                        42 => {
                            if let Some(last) = vertices.last_mut() {
                                last.bulge = v.parse().unwrap_or(0.0);
                            }
                        }
                        _ => {}
                    }
                }
                if vertices.len() >= 2 {
                    out.push(Entity::Polyline { vertices, closed, ocs_flip_x });
                }
            }
            "POLYLINE" => {
                let closed = (prop_i32(props, 70).unwrap_or(0) & 1) != 0;
                let mut vertices = Vec::new();
                while i < slice.len() {
                    if slice[i].0 == 0 {
                        let sub = slice[i].1.to_ascii_uppercase();
                        i += 1;
                        let sub_start = i;
                        while i < slice.len() && slice[i].0 != 0 {
                            i += 1;
                        }
                        let sub_props = &slice[sub_start..i];
                        if sub == "SEQEND" {
                            break;
                        }
                        if sub == "VERTEX" {
                            let vflags = prop_i32(sub_props, 70).unwrap_or(0);
                            if (vflags & 16) == 0 {
                                vertices.push(PolyVertex {
                                    x: prop_f64(sub_props, 10, 0.0),
                                    y: prop_f64(sub_props, 20, 0.0),
                                    bulge: prop_f64(sub_props, 42, 0.0),
                                });
                            }
                        }
                    } else {
                        i += 1;
                    }
                }
                if vertices.len() >= 2 {
                    out.push(Entity::Polyline { vertices, closed, ocs_flip_x });
                }
            }
            "ELLIPSE" => {
                out.push(Entity::Ellipse {
                    cx: prop_f64(props, 10, 0.0),
                    cy: prop_f64(props, 20, 0.0),
                    mx: prop_f64(props, 11, 1.0),
                    my: prop_f64(props, 21, 0.0),
                    ratio: prop_f64(props, 40, 1.0),
                    start_param: prop_f64(props, 41, 0.0),
                    end_param: prop_f64(props, 42, std::f64::consts::TAU),
                });
            }
            "SPLINE" => {
                let closed = (prop_i32(props, 70).unwrap_or(0) & 1) != 0;
                let degree = prop_i32(props, 71).unwrap_or(3).max(1) as usize;
                let mut knots = Vec::new();
                let mut controls: Vec<[f64; 2]> = Vec::new();
                let mut weights: Vec<f64> = Vec::new();
                let mut fits: Vec<[f64; 2]> = Vec::new();
                for (c, v) in props {
                    match *c {
                        40 => knots.push(v.parse().unwrap_or(0.0)),
                        41 => weights.push(v.parse().unwrap_or(1.0)),
                        10 => controls.push([v.parse().unwrap_or(0.0), 0.0]),
                        20 => {
                            if let Some(last) = controls.last_mut() {
                                last[1] = v.parse().unwrap_or(0.0);
                            }
                        }
                        11 => fits.push([v.parse().unwrap_or(0.0), 0.0]),
                        21 => {
                            if let Some(last) = fits.last_mut() {
                                last[1] = v.parse().unwrap_or(0.0);
                            }
                        }
                        _ => {}
                    }
                }
                out.push(Entity::Spline { degree, knots, controls, weights, fits, closed });
            }
            "SOLID" | "TRACE" | "3DFACE" => {
                let mut pts = vec![
                    [prop_f64(props, 10, 0.0), prop_f64(props, 20, 0.0)],
                    [prop_f64(props, 11, 0.0), prop_f64(props, 21, 0.0)],
                    [prop_f64(props, 12, 0.0), prop_f64(props, 22, 0.0)],
                ];
                if props.iter().any(|(c, _)| *c == 13) {
                    let p3 = [prop_f64(props, 13, pts[2][0]), prop_f64(props, 23, pts[2][1])];
                    if p3 != pts[2] {
                        pts.push(p3);
                    }
                }
                out.push(Entity::Solid { pts, ocs_flip_x });
            }
            "POINT" => {
                out.push(Entity::Point { x: prop_f64(props, 10, 0.0), y: prop_f64(props, 20, 0.0) });
            }
            "TEXT" | "MTEXT" => {
                let mut raw = String::new();
                for (c, v) in props {
                    if *c == 3 || *c == 1 {
                        raw.push_str(v);
                    }
                }
                let height = prop_f64(props, 40, 2.5);
                let rot = prop_f64(props, 50, 0.0);
                out.push(Entity::Text {
                    x: prop_f64(props, 10, 0.0),
                    y: prop_f64(props, 20, 0.0),
                    height,
                    rotation_deg: rot,
                    text: clean_dxf_text(&raw),
                    ocs_flip_x,
                });
            }
            "INSERT" => {
                if let Some(block) = prop_str(props, 2) {
                    out.push(Entity::Insert {
                        block: block.to_string(),
                        x: prop_f64(props, 10, 0.0),
                        y: prop_f64(props, 20, 0.0),
                        sx: prop_f64(props, 41, 1.0),
                        sy: prop_f64(props, 42, 1.0),
                        rotation_deg: prop_f64(props, 50, 0.0),
                        cols: prop_i32(props, 70).unwrap_or(1).max(1) as usize,
                        rows: prop_i32(props, 71).unwrap_or(1).max(1) as usize,
                        col_spacing: prop_f64(props, 44, 0.0),
                        row_spacing: prop_f64(props, 45, 0.0),
                        ocs_flip_x,
                    });
                }
            }
            _ => {}
        }
    }
    out
}

fn prop_f64(props: &[(i32, String)], code: i32, def: f64) -> f64 {
    props.iter().find(|(c, _)| *c == code).and_then(|(_, v)| v.trim().parse().ok()).unwrap_or(def)
}

fn prop_i32(props: &[(i32, String)], code: i32) -> Option<i32> {
    props.iter().find(|(c, _)| *c == code).and_then(|(_, v)| v.trim().parse().ok())
}

fn prop_str(props: &[(i32, String)], code: i32) -> Option<&str> {
    props.iter().find(|(c, _)| *c == code).map(|(_, v)| v.as_str())
}

/// DXF 文件内容 → 毫米路径（对齐 `DxfTab.processSVG` 交给画布的列表）。
pub fn dxf_tab_paths(bytes: &[u8], opts: &Options, fonts: &FontLibrary) -> Result<Vec<bh_svg::Path>, Error> {
    let doc = DxfDocument::parse(bytes, opts.encoding)?;
    let unit = doc.unit_mm();
    // 对米/千米等大单位（`unit >= 100.0`）先在 SVG 层缩放到毫米，避免 0.005m 字高被字号下限 1.0 截断失真；
    // 常规毫米/厘米/英寸保持 `prescale = 1.0`，确保与 基准 100% 一致。
    let prescale = if unit >= 100.0 { unit as f64 } else { 1.0 };
    let svg = doc.to_svg_with_prescale(prescale);
    let mut paths = bh_svg::svg_pixel_paths(&svg, opts.dpi, bh_svg::simplify_from_slider(opts.simplify_slider), fonts)?;
    let post_unit = if unit >= 100.0 { 1.0 } else { unit };
    let k = post_unit * opts.scale * opts.internal_scale;
    for p in &mut paths {
        p.scale(k, if opts.reverse_y { -k } else { k });
    }
    Ok(paths)
}

/// 将 `bh_svg::Path` 转为 `bh_gcode::Path`。
pub fn svg_paths_to_gcode(paths: &[bh_svg::Path]) -> Vec<bh_gcode::Path> {
    paths
        .iter()
        .map(|p| bh_gcode::Path { coords: p.xy.clone(), types: p.kinds.clone() })
        .collect()
}

/// 一步到位：DXF 文件内容 → 交给 G-code 生成器的路径（毫米，已按坐标系变换）。
pub fn dxf_to_generator_paths(bytes: &[u8], opts: &Options, axes: &Axes, fonts: &FontLibrary) -> Result<Vec<bh_gcode::Path>, Error> {
    let paths = dxf_tab_paths(bytes, opts, fonts)?;
    let gen = bh_svg::to_generator_paths(paths, axes);
    Ok(svg_paths_to_gcode(&gen))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semicircle_arc_and_bulge_one_stay_curved() {
        let dxf = "\
0\nSECTION\n2\nENTITIES\n\
0\nARC\n10\n20\n20\n0\n40\n10\n50\n0\n51\n180\n\
0\nLWPOLYLINE\n70\n0\n10\n0\n20\n50\n42\n1.0\n10\n20\n20\n50\n42\n0\n\
0\nENDSEC\n0\nEOF\n";
        let fonts = FontLibrary::new(&[]);
        let paths = dxf_tab_paths(dxf.as_bytes(), &Options::default(), &fonts).expect("dxf_tab_paths");
        assert_eq!(paths.len(), 2);
        // 180 度半圆不应因浮点精度 `r^2 - (d/2)^2 < 0` 退化为 2 点直线
        assert!(paths[0].kinds.len() > 8, "ARC 180 deg should tessellate into arc points, got {}", paths[0].kinds.len());
        assert!(paths[1].kinds.len() > 8, "LWPOLYLINE bulge=1.0 should tessellate into arc points, got {}", paths[1].kinds.len());
    }

    #[test]
    fn clean_dxf_mtext_unicode_and_paragraph_breaks() {
        let raw = r"{\fSimHei|b0|i0;\U+4E2D\U+6587}\P\pxi-2,l2;100%%d \S+0.02^-0.01; %%c20";
        let cleaned = clean_dxf_text(raw);
        assert_eq!(cleaned, "中文\n100° +0.02/-0.01 ⌀20");
    }

    #[test]
    fn binary_dxf_code_160_and_recursive_insert_guard() {
        let mut bin = b"AutoCAD Binary DXF\r\n\x1a\x00".to_vec();
        // code 160 (8-byte i64) + code 0 "EOF"
        bin.extend_from_slice(&160u16.to_le_bytes());
        bin.extend_from_slice(&42i64.to_le_bytes());
        bin.extend_from_slice(&0u16.to_le_bytes());
        bin.extend_from_slice(b"EOF\0");
        let pairs = read_binary_pairs(&bin[22..], DxfEncoding::Auto).expect("binary pairs");
        assert_eq!(pairs[0], (160, "42".into()));

        // 自引用 BLOCKS 不会无限递归崩溃
        let cyclic = "\
0\nSECTION\n2\nBLOCKS\n\
0\nBLOCK\n2\nSELF\n10\n0\n20\n0\n0\nINSERT\n2\nSELF\n10\n1\n20\n1\n0\nLINE\n10\n0\n20\n0\n11\n10\n21\n0\n0\nENDBLK\n\
0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n0\nINSERT\n2\nSELF\n10\n0\n20\n0\n0\nENDSEC\n0\nEOF\n";
        let doc = DxfDocument::parse(cyclic.as_bytes(), DxfEncoding::Auto).expect("cyclic parse");
        let svg = doc.to_svg();
        assert!(svg.contains("<line"));
    }

    #[test]
    fn extreme_arc_angle_tiny_float_and_empty_array_insert_are_safe() {
        let dxf = "\
0\nSECTION\n2\nBLOCKS\n\
0\nBLOCK\n2\nEMPTY\n10\n0\n20\n0\n0\nENDBLK\n\
0\nBLOCK\n2\nWRAP\n10\n0\n20\n0\n0\nINSERT\n2\nEMPTY\n70\n512\n71\n512\n0\nENDBLK\n\
0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n\
0\nINSERT\n2\nWRAP\n70\n512\n71\n512\n\
0\nLINE\n10\n1e-50\n20\n0\n11\n50\n21\n20\n\
0\nARC\n10\n0\n20\n0\n40\n10\n50\n1e20\n51\n0\n\
0\nENDSEC\n0\nEOF\n";
        let fonts = FontLibrary::new(&[]);
        let paths = dxf_tab_paths(dxf.as_bytes(), &Options::default(), &fonts).expect("dxf_tab_paths");
        assert_eq!(paths.len(), 2);
    }
}
