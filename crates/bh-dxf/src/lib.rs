//! 纯 Rust 的 CAD DXF 解析与路径生成模块。
//!
//! 覆盖：
//! - ASCII DXF 与 Binary DXF（`AutoCAD Binary DXF\r\n\x1a\0`，完整支持 8 字节 `160..=169` 与二进制块 `1004`）双格式组码读取，支持 UTF-8 / GBK 自动探测。
//! - `HEADER` 段 `$INSUNITS` 单位自动换算毫米（无单位或 `0` 按用户既定口径视为 `1.0 mm`）：写 SVG 时坐标、半径、字高直接用 f64
//!   换算成毫米并平移到原点附近（大坐标不再丢精度，小字号不再被字体层钳到 1）。
//! - `BLOCKS` 段块定义解析与 `INSERT` 块引用递归展开（含插入点、缩放、旋转后的局部轴行列阵列、循环块防护、总图元上限与 OCS `230 < 0` 镜像）。
//! - 实体：`LINE`、`CIRCLE`、`ARC`（含 180° 半圆弧精度保护）、`LWPOLYLINE`（含 `bulge` 凸度圆弧段与闭合标志）、
//!   传统 `POLYLINE` + `VERTEX` + `SEQEND`、`ELLIPSE`、`SPLINE`（De Boor 任意阶 B 样条求值）、
//!   `SOLID` / `TRACE` / `3DFACE`、`POINT`、`TEXT` / `MTEXT`（清洗 `\U+XXXX`、段落/字体控制码并通过 `bh-svg` 系统字体转轮廓）。

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use bh_svg::{Axes, FontLibrary};

const MAX_EMITTED_ENTITIES: usize = 200_000;
/// 写出去的点数上限：块里一条很长的曲线再阵列几万份，图形个数没超，内存先撑爆了
const MAX_POINTS: usize = 3_000_000;
/// SPLINE 阶数上限（AutoCAD 实际最多 11 阶，这里放宽）
const MAX_SPLINE_DEGREE: usize = 25;
/// SPLINE 控制点/拟合点个数上限
const MAX_SPLINE_POINTS: usize = 100_000;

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
    /// `ocs_flip_x`：拉伸方向 230 < 0，短轴（N × 长轴）反向。
    Ellipse { cx: f64, cy: f64, mx: f64, my: f64, ratio: f64, start_param: f64, end_param: f64, ocs_flip_x: bool },
    Spline { degree: usize, knots: Vec<f64>, controls: Vec<[f64; 2]>, weights: Vec<f64>, fits: Vec<[f64; 2]>, closed: bool },
    Solid { pts: Vec<[f64; 2]>, ocs_flip_x: bool },
    Point { x: f64, y: f64 },
    /// `attach`：0 = TEXT（插入点是首行基线左端）；1..=9 = MTEXT 组码 71 附着点
    /// （1 左上 2 中上 3 右上 4 左中 5 正中 6 右中 7 左下 8 中下 9 右下）。
    /// `line_spacing`：行距 = 字高 × 这个系数。
    /// 单行文字的底对齐另外用 11..=13（插入点在字的最低处，比基线低一截）。
    /// `width` 是宽度因子（组码 41，长仿宋常用 0.7）。
    Text { x: f64, y: f64, height: f64, width: f64, rotation_deg: f64, text: String, ocs_flip_x: bool, attach: u8, line_spacing: f64, fit: Fit },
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

/// 文字要不要按给定的宽度摆（图纸单位）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Fit {
    Free,
    /// 多行文字：超过这么宽就换行。
    Wrap(f64),
    /// 单行文字「布满」：字高不变，压扁或拉宽到这么宽。
    Squeeze(f64),
    /// 单行文字「对齐」：整体放大缩小到这么宽。
    Scale(f64),
}

/// 写出去时每个字的宽度（字号为 1 时），和字体层实际用的字体一致；没给字体就粗估。
struct Measure(Option<bh_svg::ResolvedFont>);

impl Measure {
    fn width(&self, s: &str) -> f64 {
        match &self.0 {
            Some(f) => bh_svg::ResolvedFont::logical_width(&f.layout(s, 100.0)) / 100.0,
            None => s.chars().map(|c| if c.is_ascii() { 0.55 } else { 1.0 }).sum(),
        }
    }
}

/// 按宽度 `max`（字号的倍数）换行：中文逐字断，英文按词断，句读不放到行首。一个词比整行还宽就让它单独一行。
fn wrap_text(text: &str, max: f64, m: &Measure) -> String {
    let word = |c: char| c.is_ascii_graphic() || ('\u{c0}'..='\u{24f}').contains(&c) || matches!(c, '°' | '±');
    let stick = |c: char| "，。、；：？！）》」』】”’％…·,.;:?!)]}%".contains(c);
    let mut out: Vec<String> = Vec::new();
    for para in text.split('\n') {
        let mut line = String::new();
        let (mut w, mut gap) = (0.0, String::new());
        let mut rest = para.chars().peekable();
        while let Some(c) = rest.next() {
            if c.is_whitespace() {
                gap.push(c);
                continue;
            }
            let mut piece = String::from(c);
            if word(c) {
                while let Some(n) = rest.next_if(|n| word(*n)) {
                    piece.push(n);
                }
            }
            while let Some(n) = rest.next_if(|n| stick(*n)) {
                piece.push(n);
            }
            let (pw, gw) = (m.width(&piece), m.width(&gap));
            // 留一点余量：字体和画图时的不完全一样宽
            if !line.trim().is_empty() && w + gw + pw > max * 1.03 {
                out.push(std::mem::take(&mut line));
                (w, gap) = (0.0, String::new());
            }
            w += m.width(&gap) + pw;
            line.push_str(&std::mem::take(&mut gap));
            line.push_str(&piece);
        }
        out.push(line);
    }
    out.join("\n")
}

#[derive(Debug, Clone, Default)]
pub struct BlockDef {
    pub base_x: f64,
    pub base_y: f64,
    pub entities: Vec<Entity>,
    /// 块里有、但画不出来的东西；这个块真的插进图里才提醒。
    pub skipped: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct DxfDocument {
    pub insunits: i32,
    pub blocks: HashMap<String, BlockDef>,
    pub entities: Vec<Entity>,
    /// 图里有、但画不出来的东西（中文名，不重复）。
    pub skipped: Vec<String>,
    /// 有图形因为图层关掉、冻结，或者自己标了隐藏而没画。
    pub hidden_layers: bool,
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

    /// 导出 SVG：坐标直接换算成毫米（`$INSUNITS`），并整体减掉图形左下角挪到原点附近；
    /// 外层只剩 `scale(1,-1)` 翻转 CAD 的向上 Y 轴。
    ///
    /// 为什么不在外层 `<g>` 上缩放：bh-svg 按 f32 读数，3.5e6 量级的大坐标步长 0.25；文字字号
    /// 小于 1 个用户单位会被字体层钳到 1（米制图纸文字放大约 1000 倍），展平精度、简化阈值也都
    /// 按用户单位算。所以所有换算（单位、平移、块插入的变换）先用 f64 算好再写出来。
    /// 导出后的位置从原点附近开始；画布和刀路都会按包围盒重新摆放，用户看到的结果不变。
    pub fn to_svg(&self) -> String {
        self.to_svg_full(None).0
    }

    /// 顺带说图元是不是太多（块阵列展开后超过 20 万个，或者点太多），后面的画不下；还有插进来的块里画不出来的东西。
    fn to_svg_full(&self, fonts: Option<&FontLibrary>) -> (String, bool, Vec<String>) {
        let measure = Measure(fonts.and_then(|f| f.resolve("Microsoft YaHei").or_else(|| f.resolve("Dialog"))));
        let unit = self.unit_mm() as f64;
        // 第一遍量出世界坐标（毫米）里的左下角，第二遍减掉它再写
        let probe = Writer::run(self, Xf::scale(unit, unit), true, &measure);
        let (ox, oy) = if probe.lo[0].is_finite() && probe.lo[1].is_finite() { (probe.lo[0], probe.lo[1]) } else { (0.0, 0.0) };
        let w = Writer::run(self, Xf::translate(-ox, -oy).then(&Xf::scale(unit, unit)), false, &measure);
        let mut s = String::with_capacity(w.out.text.len() + 128);
        s.push_str("<svg xmlns=\"http://www.w3.org/2000/svg\"><g transform=\"scale(1,-1)\">");
        s.push_str(&w.out.text);
        s.push_str("</g></svg>");
        let mut skipped = self.skipped.clone();
        for x in w.skipped {
            note(&mut skipped, x);
        }
        (s, w.emitted >= MAX_EMITTED_ENTITIES || w.points >= MAX_POINTS, skipped)
    }
}

/// 二维仿射 `(x, y) → (a·x + c·y + e, b·x + d·y + f)`（和 SVG `matrix(a b c d e f)` 同序）。
#[derive(Debug, Clone, Copy, PartialEq)]
struct Xf {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
}

impl Xf {
    fn translate(x: f64, y: f64) -> Xf {
        Xf { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: x, f: y }
    }

    fn scale(sx: f64, sy: f64) -> Xf {
        Xf { a: sx, b: 0.0, c: 0.0, d: sy, e: 0.0, f: 0.0 }
    }

    fn rotate_deg(deg: f64) -> Xf {
        let (s, c) = deg.to_radians().sin_cos();
        Xf { a: c, b: s, c: -s, d: c, e: 0.0, f: 0.0 }
    }

    /// `self ∘ o`：先做 `o` 再做 `self`。
    fn then(&self, o: &Xf) -> Xf {
        Xf {
            a: self.a * o.a + self.c * o.b,
            b: self.b * o.a + self.d * o.b,
            c: self.a * o.c + self.c * o.d,
            d: self.b * o.c + self.d * o.d,
            e: self.a * o.e + self.c * o.f + self.e,
            f: self.b * o.e + self.d * o.f + self.f,
        }
    }

    fn apply(&self, x: f64, y: f64) -> [f64; 2] {
        [self.a * x + self.c * y + self.e, self.b * x + self.d * y + self.f]
    }
}

/// 一个图元在 SVG 里的写法：内部坐标 `q' = s·(q − r0)`，外面再套 `matrix(L/s)`（是单位阵就不套）。
/// `s = √|det L|`，`r0` 是映到世界原点的那个局部点，所以写出来的数都在图形尺寸量级，
/// 平移量全在 f64 里消掉了；单位、等比缩放直接乘进坐标和字高。
struct Frame {
    m: Xf,
    s: f64,
    r0: [f64; 2],
    wrap: Option<[f64; 4]>,
}

impl Frame {
    fn new(m: &Xf) -> Option<Frame> {
        let det = m.a * m.d - m.b * m.c;
        if !det.is_finite() || det.abs() < 1e-200 || !m.e.is_finite() || !m.f.is_finite() {
            // 缩放为 0 的块插入：整块压成一个点/一条线，不画
            return None;
        }
        let s = det.abs().sqrt();
        let r0 = [-(m.d * m.e - m.c * m.f) / det, -(m.a * m.f - m.b * m.e) / det];
        let l = [m.a / s, m.b / s, m.c / s, m.d / s];
        let ident = (l[0] - 1.0).abs() < 1e-12 && l[1].abs() < 1e-12 && l[2].abs() < 1e-12 && (l[3] - 1.0).abs() < 1e-12;
        if !all_sane(&[s, r0[0], r0[1]]) {
            return None;
        }
        Some(Frame { m: *m, s, r0, wrap: if ident { None } else { Some(l) } })
    }

    fn len(&self, v: f64) -> f64 {
        self.s * v
    }
}

/// 写 SVG 的地方。`dry` 时只量不写：第一遍只为找左下角，把几十万个数排成字再扔掉太浪费。
struct Out {
    text: String,
    dry: bool,
    /// 写过几次（只量不写时也数），块里有没有画出东西看它
    writes: usize,
}

impl Out {
    fn new(dry: bool) -> Out {
        Out { text: String::new(), dry, writes: 0 }
    }

    /// `write!` 走的是这里；只量不写时连排字都省了。
    fn write_fmt(&mut self, a: std::fmt::Arguments) {
        self.writes += 1;
        if !self.dry {
            let _ = self.text.write_fmt(a);
        }
    }

    fn push_str(&mut self, s: &str) {
        self.writes += 1;
        if !self.dry {
            self.text.push_str(s);
        }
    }
}

struct Writer<'a> {
    doc: &'a DxfDocument,
    out: Out,
    measure: &'a Measure,
    emitted: usize,
    /// 写出去多少个点（弧、字按展平后的大概数算）
    points: usize,
    skipped: Vec<&'a str>,
    visiting: HashSet<&'a str>,
    /// 写过的点在世界坐标（毫米）里的最小 x、y
    lo: [f64; 2],
}

impl<'a> Writer<'a> {
    fn full(&self) -> bool {
        self.emitted >= MAX_EMITTED_ENTITIES || self.points >= MAX_POINTS
    }

    fn run(doc: &'a DxfDocument, m: Xf, dry: bool, measure: &'a Measure) -> Writer<'a> {
        let mut w = Writer { doc, out: Out::new(dry), measure, emitted: 0, points: 0, skipped: Vec::new(), visiting: HashSet::new(), lo: [f64::INFINITY; 2] };
        for e in &doc.entities {
            w.entity(e, &m, 0);
        }
        w
    }

    /// 局部点 → 内部坐标，同时记下它的世界坐标。
    fn pt(&mut self, f: &Frame, x: f64, y: f64) -> (f64, f64) {
        self.points += 1;
        let [wx, wy] = f.m.apply(x, y);
        if wx.is_finite() && wy.is_finite() {
            self.lo[0] = self.lo[0].min(wx);
            self.lo[1] = self.lo[1].min(wy);
        }
        (svg_num(f.s * (x - f.r0[0])), svg_num(f.s * (y - f.r0[1])))
    }

    fn open(&mut self, f: &Frame) {
        if let Some(l) = f.wrap {
            write!(self.out, "<g transform=\"matrix({} {} {} {} 0 0)\">", svg_num(l[0]), svg_num(l[1]), svg_num(l[2]), svg_num(l[3]));
        }
    }

    fn close(&mut self, f: &Frame) {
        if f.wrap.is_some() {
            self.out.push_str("</g>");
        }
    }

    /// 图元自己的变换：OCS 拉伸方向朝下（230 < 0）时局部 X 轴是世界的 −X。
    fn frame(m: &Xf, ocs_flip_x: bool) -> Option<Frame> {
        if ocs_flip_x {
            Frame::new(&m.then(&Xf::scale(-1.0, 1.0)))
        } else {
            Frame::new(m)
        }
    }

    fn entity(&mut self, e: &'a Entity, m: &Xf, depth: usize) {
        if depth > 12 || self.full() {
            return;
        }
        self.emitted += 1;
        // 弧、圆、字展平以后点更多
        self.points += match e {
            Entity::Circle { .. } | Entity::Arc { .. } => 60,
            Entity::Polyline { vertices, .. } => vertices.iter().filter(|v| v.bulge != 0.0).count() * 30,
            Entity::Text { text, .. } => text.len() * 20,
            _ => 0,
        };
        match e {
            Entity::Line { x1, y1, x2, y2, ocs_flip_x } if all_sane(&[*x1, *y1, *x2, *y2]) => {
                let Some(f) = Self::frame(m, *ocs_flip_x) else { return };
                let (ax, ay) = self.pt(&f, *x1, *y1);
                let (bx, by) = self.pt(&f, *x2, *y2);
                self.open(&f);
                write!(self.out, "<line x1=\"{ax}\" y1=\"{ay}\" x2=\"{bx}\" y2=\"{by}\"/>");
                self.close(&f);
            }
            Entity::Circle { cx, cy, r, ocs_flip_x } if *r > 0.0 && all_sane(&[*cx, *cy, *r]) => {
                let Some(f) = Self::frame(m, *ocs_flip_x) else { return };
                let (x, y) = self.pt(&f, *cx, *cy);
                self.open(&f);
                write!(self.out, "<circle cx=\"{x}\" cy=\"{y}\" r=\"{}\"/>", svg_num(f.len(*r)));
                self.close(&f);
            }
            Entity::Arc { cx, cy, r, start_deg, end_deg, ocs_flip_x }
                if *r > 0.0 && all_sane(&[*cx, *cy, *r]) && start_deg.is_finite() && end_deg.is_finite() =>
            {
                let Some(f) = Self::frame(m, *ocs_flip_x) else { return };
                let sweep_deg = if *end_deg - *start_deg >= 359.999_9 {
                    360.0
                } else {
                    let rem = (*end_deg - *start_deg).rem_euclid(360.0);
                    if rem <= 1e-9 { 360.0 } else { rem }
                };
                if sweep_deg >= 359.999_9 {
                    let (x, y) = self.pt(&f, *cx, *cy);
                    self.open(&f);
                    write!(self.out, "<circle cx=\"{x}\" cy=\"{y}\" r=\"{}\"/>", svg_num(f.len(*r)));
                    self.close(&f);
                } else {
                    let a0 = start_deg.rem_euclid(360.0).to_radians();
                    let a1 = (start_deg.rem_euclid(360.0) + sweep_deg).to_radians();
                    let (x0, y0) = self.pt(&f, cx + r * a0.cos(), cy + r * a0.sin());
                    let (x1, y1) = self.pt(&f, cx + r * a1.cos(), cy + r * a1.sin());
                    let rr = f.len(*r);
                    let chord = (x1 - x0).hypot(y1 - y0);
                    // 防止 180° 半圆弧在 f64 -> 文本 -> f32 转换时向下舍入 1 ULP（bh-svg 现在会按规范放大半径，这里多留一点余量）
                    let r_safe = rr.max(0.5 * chord * (1.0 + 2.0e-6));
                    let large = i32::from(sweep_deg > 180.0);
                    self.open(&f);
                    write!(self.out, "<path d=\"M {x0} {y0} A {0} {0} 0 {large} 1 {x1} {y1}\"/>", svg_num(r_safe));
                    self.close(&f);
                }
            }
            Entity::Polyline { vertices, closed, ocs_flip_x }
                if vertices.len() >= 2 && vertices.iter().all(|v| all_sane(&[v.x, v.y])) =>
            {
                let Some(f) = Self::frame(m, *ocs_flip_x) else { return };
                // 凸度与缩放无关，顶点换成内部坐标后照常算圆弧
                let vs: Vec<PolyVertex> = vertices
                    .iter()
                    .map(|v| {
                        let (x, y) = self.pt(&f, v.x, v.y);
                        PolyVertex { x, y, bulge: v.bulge }
                    })
                    .collect();
                self.open(&f);
                self.out.push_str("<path d=\"");
                write!(self.out, "M {} {}", vs[0].x, vs[0].y);
                let seg_count = if *closed { vs.len() } else { vs.len() - 1 };
                for i in 0..seg_count {
                    append_bulge_seg(&mut self.out, vs[i], vs[(i + 1) % vs.len()]);
                }
                self.out.push_str("\"/>");
                self.close(&f);
            }
            Entity::Ellipse { cx, cy, mx, my, ratio, start_param, end_param, ocs_flip_x }
                if all_sane(&[*cx, *cy, *mx, *my, *ratio]) && start_param.is_finite() && end_param.is_finite() =>
            {
                let major = mx.hypot(*my);
                if major > 1e-9 && *ratio > 0.0 {
                    // ELLIPSE 的圆心、长轴都是世界坐标，拉伸方向只决定短轴方向 = N × 长轴：
                    // 230 < 0 时短轴反向（参数方向反过来，起止参数画出来的那一段跟着变）
                    let Some(f) = Frame::new(m) else { return };
                    let minor = major * ratio * if *ocs_flip_x { -1.0 } else { 1.0 };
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
                    let mut d = Out::new(self.out.dry);
                    for i in 0..=steps {
                        let t = t0 + span * (i as f64 / steps as f64);
                        let (lx, ly) = (major * t.cos(), minor * t.sin());
                        let (x, y) = self.pt(&f, cx + lx * cos_r - ly * sin_r, cy + lx * sin_r + ly * cos_r);
                        let cmd = if i == 0 { 'M' } else { 'L' };
                        if i > 0 {
                            d.push_str(" ");
                        }
                        write!(d, "{cmd} {x} {y}");
                    }
                    self.open(&f);
                    write!(self.out, "<path d=\"{}\"/>", d.text);
                    self.close(&f);
                }
            }
            Entity::Spline { degree, knots, controls, weights, fits, closed } => {
                let pts = eval_spline(*degree, knots, controls, weights, fits, *closed);
                if pts.len() >= 2 && pts.iter().all(|p| all_sane(p)) {
                    let Some(f) = Frame::new(m) else { return };
                    let mut d = Out::new(self.out.dry);
                    for (i, [x, y]) in pts.iter().enumerate() {
                        let (x, y) = self.pt(&f, *x, *y);
                        let cmd = if i == 0 { 'M' } else { 'L' };
                        if i > 0 {
                            d.push_str(" ");
                        }
                        write!(d, "{cmd} {x} {y}");
                    }
                    if *closed {
                        d.push_str(" Z");
                    }
                    self.open(&f);
                    write!(self.out, "<path d=\"{}\"/>", d.text);
                    self.close(&f);
                }
            }
            Entity::Solid { pts, ocs_flip_x } if pts.len() >= 3 && pts.iter().all(|p| all_sane(p)) => {
                let Some(f) = Self::frame(m, *ocs_flip_x) else { return };
                let order: &[usize] = if pts.len() >= 4 { &[0, 1, 3, 2] } else { &[0, 1, 2] };
                let mut d = Out::new(self.out.dry);
                for (k, &idx) in order.iter().enumerate() {
                    let [x, y] = pts[idx];
                    let (x, y) = self.pt(&f, x, y);
                    let cmd = if k == 0 { 'M' } else { 'L' };
                    if k > 0 {
                        d.push_str(" ");
                    }
                    write!(d, "{cmd} {x} {y}");
                }
                self.open(&f);
                write!(self.out, "<path d=\"{} Z\"/>", d.text);
                self.close(&f);
            }
            Entity::Point { x, y } if all_sane(&[*x, *y]) => {
                let Some(f) = Frame::new(m) else { return };
                let (px, py) = self.pt(&f, *x, *y);
                // 点画成 0.05 毫米的一小段（内部坐标已经是毫米）；原实现是 0.05 个图纸单位，米制图纸上成了 5 厘米
                self.open(&f);
                write!(self.out, "<line x1=\"{px}\" y1=\"{py}\" x2=\"{}\" y2=\"{py}\"/>", svg_num(px + 0.05));
                self.close(&f);
            }
            Entity::Text { x, y, height, width, rotation_deg, text, ocs_flip_x, attach, line_spacing, fit }
                if !text.trim().is_empty() && *height > 0.0 && all_sane(&[*x, *y, *height, *width, *rotation_deg, *line_spacing]) =>
            {
                // 字形不跟着 OCS 镜像（沿用原来的口径），只镜像插入点
                let Some(f) = Frame::new(m) else { return };
                let sgn = if *ocs_flip_x { -1.0 } else { 1.0 };
                let (px, py) = self.pt(&f, sgn * x, *y);
                let mut h = f.len(*height);
                let mut width = *width;
                let mut wrapped = None;
                match *fit {
                    Fit::Wrap(w) => wrapped = Some(wrap_text(text, w / height, self.measure)),
                    Fit::Squeeze(w) | Fit::Scale(w) => {
                        let now = self.measure.width(text) * height * width;
                        let k = w / now;
                        if k.is_finite() && k > 1e-3 && k < 1e3 {
                            match fit {
                                Fit::Scale(_) => h *= k,
                                _ => width *= k,
                            }
                        }
                    }
                    Fit::Free => {}
                }
                let text = wrapped.as_ref().unwrap_or(text);
                if !(h > 0.0 && h <= 1e6) {
                    return;
                }
                // 字号放大 K 倍再整体缩回 1/K：字体层把小于 1 的字号钳到 1，轮廓展平精度（0.25 用户单位）
                // 和坐标保留两位小数也都按用户单位算，小字直接写毫米会严重失真
                let mut kf = 1.0f64;
                while h * kf < 50.0 && kf < 1e12 {
                    kf *= 10.0;
                }
                let esc = xml_escape(text);
                let lines: Vec<&str> = esc.split('\n').collect();
                let n = lines.len() as f64;
                let step = h * line_spacing;
                let box_h = h + (n - 1.0) * step;
                // 第一行基线相对插入点的位置（文字自己的坐标系，Y 向上）。TEXT 插入点就是首行基线左端；
                // MTEXT 按 71 附着点：上/中/下对齐文字框，左/中/右对齐每一行
                let first_base = match attach {
                    1..=3 => -h,
                    4..=6 => -h + box_h / 2.0,
                    7..=9 => -h + box_h,
                    11..=13 => h * 0.25,
                    _ => 0.0,
                };
                let anchor = match attach {
                    2 | 5 | 8 | 12 => " text-anchor=\"middle\"",
                    3 | 6 | 9 | 13 => " text-anchor=\"end\"",
                    _ => "",
                };
                self.open(&f);
                write!(
                    self.out,
                    "<g transform=\"translate({px},{py}) rotate({}) scale({},{})\">",
                    svg_num(*rotation_deg),
                    width / kf,
                    -1.0 / kf
                );
                let size = svg_num(h * kf);
                for (i, line) in lines.iter().enumerate() {
                    if line.is_empty() {
                        continue;
                    }
                    // 多行沿文字自己的坐标系往下排（跟着旋转），不再是世界坐标里竖直往下
                    let ty = svg_num(-(first_base - i as f64 * step) * kf);
                    write!(self.out, "<text x=\"0\" y=\"{ty}\" font-size=\"{size}\"{anchor}>{line}</text>");
                }
                self.out.push_str("</g>");
                self.close(&f);
            }
            Entity::Insert { block, x, y, sx, sy, rotation_deg, cols, rows, col_spacing, row_spacing, ocs_flip_x }
                if all_sane(&[*x, *y, *sx, *sy, *rotation_deg, *col_spacing, *row_spacing]) =>
            {
                if self.visiting.contains(block.as_str()) {
                    return;
                }
                let doc = self.doc;
                let Some(blk) = doc.blocks.get(block) else { return };
                for x in &blk.skipped {
                    if !self.skipped.contains(&x.as_str()) {
                        self.skipped.push(x);
                    }
                }
                if blk.entities.is_empty() || !all_sane(&[blk.base_x, blk.base_y]) {
                    return;
                }
                self.visiting.insert(block.as_str());
                // 总数另有上限（画满了会提醒），这里不再截成 512
                let c_cnt = (*cols).max(1);
                let r_cnt = (*rows).max(1);
                // 插入点、旋转、阵列偏移都在 INSERT 的 OCS 里；230 < 0 时整个 OCS 变换外面再左乘一个
                // X 镜像（等价于插入点 X、旋转角、阵列 X 偏移、X 缩放一起取反，原实现只翻了插入点和缩放）
                let outer = if *ocs_flip_x { m.then(&Xf::scale(-1.0, 1.0)) } else { *m };
                let mut empty_block_instance = false;
                'rows: for r in 0..r_cnt {
                    for c in 0..c_cnt {
                        if r > 0 || c > 0 {
                            if self.full() {
                                break 'rows;
                            }
                            self.emitted += 1;
                        } else if self.full() {
                            break 'rows;
                        }
                        // 按 DXF 规范：先移至插入点并旋转，再沿局部旋转轴做阵列偏移，最后缩放并减基点
                        let t = Xf::translate(*x, *y)
                            .then(&Xf::rotate_deg(*rotation_deg))
                            .then(&Xf::translate(c as f64 * col_spacing, r as f64 * row_spacing))
                            .then(&Xf::scale(*sx, *sy))
                            .then(&Xf::translate(-blk.base_x, -blk.base_y));
                        let child_m = outer.then(&t);
                        let before = self.out.writes;
                        for child in &blk.entities {
                            self.entity(child, &child_m, depth + 1);
                        }
                        if self.out.writes == before {
                            empty_block_instance = true;
                            break;
                        }
                    }
                    if empty_block_instance {
                        break;
                    }
                }
                self.visiting.remove(block.as_str());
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

fn append_bulge_seg(out: &mut Out, a: PolyVertex, b: PolyVertex) {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let chord = dx.hypot(dy);
    if chord <= 1e-12 {
        return;
    }
    if !a.bulge.is_finite() || a.bulge.abs() <= 1e-9 || a.bulge.abs() > 1e6 {
        write!(out, " L {} {}", svg_num(b.x), svg_num(b.y));
    } else {
        let bg = a.bulge;
        let r = (chord * (1.0 + bg * bg) / (4.0 * bg.abs())).max(0.5 * chord * (1.0 + 2.0e-6));
        if !r.is_finite() || r > 1e9 {
            write!(out, " L {} {}", svg_num(b.x), svg_num(b.y));
            return;
        }
        let large = i32::from(bg.abs() > 1.0);
        let sweep = i32::from(bg > 0.0);
        write!(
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
        let p = degree.clamp(1, n - 1).min(MAX_SPLINE_DEGREE);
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
            // 控制点再多，每一段也有 16 个点：以前总共最多 512 段，描图转出来的长曲线全是棱角
            let steps = (n * 16).max(24);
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
    knots[..n].partition_point(|k| *k <= t).saturating_sub(1).max(p)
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

/// 单行文字（TEXT、块属性）：反斜杠、花括号就是字，只认 `\U+XXXX` 和 `%%` 开头的符号。
fn clean_plain_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(i) = rest.find("\\U+") {
        out.push_str(&rest[..i]);
        rest = &rest[i + 3..];
        let hex = rest.get(..4).filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()));
        match hex.and_then(|h| u32::from_str_radix(h, 16).ok()).and_then(char::from_u32) {
            Some(c) => {
                out.push(c);
                rest = &rest[4..];
            }
            None => out.push_str("\\U+"),
        }
    }
    out.push_str(rest);
    percent_codes(&out)
}

/// 直径符号换成 `Ø`：雅黑、宋体、Arial 都没有 `⌀`（U+2300），`∅`（U+2205，CAD 导出时常用它写直径）也不全。
fn percent_codes(s: &str) -> String {
    s.replace("%%%", "\x01")
        .replace("%%c", "Ø")
        .replace("%%C", "Ø")
        .replace("%%d", "°")
        .replace("%%D", "°")
        .replace("%%p", "±")
        .replace("%%P", "±")
        .replace("%%u", "")
        .replace("%%U", "")
        .replace("%%o", "")
        .replace("%%O", "")
        .replace('\x01', "%")
        .replace(['⌀', '∅'], "Ø")
}

/// 多行文字（MTEXT）：带格式码。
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
    percent_codes(&out)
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
        doc.entities = parse_entity_stream(pairs, &off_layers(pairs), false, &mut doc.hidden_layers, &mut doc.skipped);
        return Ok(doc);
    }

    let off = off_layers(pairs);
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
                "BLOCKS" => parse_blocks(slice, &off, &mut doc),
                "ENTITIES" => {
                    doc.entities = parse_entity_stream(slice, &off, false, &mut doc.hidden_layers, &mut doc.skipped);
                }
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

fn parse_blocks(slice: &[(i32, String)], off: &OffLayers, doc: &mut DxfDocument) {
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
            // 只跳过模型空间/图纸空间布局块；*U…（匿名块，动态块、组都会生成）、*D… 等照常收进来，
            // INSERT 引用它们时才能展开
            let lower = name.to_ascii_lowercase();
            let is_layout = lower == "*model_space" || lower.starts_with("*paper_space");
            let body = &slice[ent_start..i];
            if lower.starts_with("*paper_space") {
                let mut sink = (false, Vec::new());
                if !parse_entity_stream(body, off, true, &mut sink.0, &mut sink.1).is_empty() || !sink.1.is_empty() {
                    note(&mut doc.skipped, IN_LAYOUT);
                }
            }
            if !name.is_empty() && !is_layout {
                let mut skipped = Vec::new();
                // 70 的 4、8 是外部参照：内容在另一个文件里
                if prop_i32(head, 70).unwrap_or(0) & 12 != 0 {
                    note(&mut skipped, "外部参照");
                }
                let entities = parse_entity_stream(body, off, true, &mut doc.hidden_layers, &mut skipped);
                doc.blocks.insert(name, BlockDef { base_x, base_y, entities, skipped });
            }
        }
        i += 1;
    }
}

fn note(out: &mut Vec<String>, name: &str) {
    if !out.iter().any(|x| x == name) {
        out.push(name.to_string());
    }
}

const IN_LAYOUT: &str = "布局（图纸空间）里的内容";

/// 记下画不出来的种类。
fn note_skipped(kind: &str, out: &mut Vec<String>) {
    let unknown;
    {
        let name = match kind {
            "HATCH" | "MPOLYGON" => "填充图案",
            "IMAGE" | "WIPEOUT" | "OLE2FRAME" | "OLEFRAME" | "PDFUNDERLAY" | "DWFUNDERLAY" | "DGNUNDERLAY" => "图片",
            "MULTILEADER" | "MLEADER" => "多重引线",
            "ACAD_TABLE" => "表格",
            "TOLERANCE" => "形位公差",
            "MLINE" => "多线",
            "RAY" | "XLINE" => "无限长的构造线",
            "3DSOLID" | "BODY" | "REGION" | "SURFACE" | "MESH" => "三维实体和面域",
            "ACAD_PROXY_ENTITY" => "别的软件（天正等）画的专用对象",
            // 本来就不是图形，或者跟着别的图元一起处理了
            "VERTEX" | "SEQEND" | "ATTDEF" | "ATTRIB" | "VIEWPORT" | "ENDBLK" | "ENDSEC" | "EOF" | "SECTION" | "LIGHT" | "SUN" | "CAMERA" | "SECTIONOBJECT" => return,
            other => {
                unknown = format!("不认识的对象（{}）", other.chars().take(40).collect::<String>());
                &unknown
            }
        };
        note(out, name);
    }
}

/// 关掉、冻结、不打印的图层（小写）。
type OffLayers = std::collections::HashSet<String>;

fn off_layers(pairs: &[(i32, String)]) -> OffLayers {
    // 标注的定义点都放在这一层，CAD 从来不打印它
    let mut out = OffLayers::from(["defpoints".to_string()]);
    let mut i = 0;
    while i < pairs.len() {
        i += 1;
        if pairs[i - 1].0 != 0 || !pairs[i - 1].1.eq_ignore_ascii_case("LAYER") {
            continue;
        }
        let from = i;
        while i < pairs.len() && pairs[i].0 != 0 {
            i += 1;
        }
        let p = &pairs[from..i];
        // 62 颜色是负的 = 关闭；70 的第 1 位 = 冻结；290 是 0 = 不打印
        if prop_i32(p, 62).unwrap_or(7) < 0 || prop_i32(p, 70).unwrap_or(0) & 1 != 0 || prop_i32(p, 290) == Some(0) {
            if let Some(n) = prop_str(p, 2) {
                out.insert(n.trim().to_lowercase());
            }
        }
    }
    out
}

/// CAD 里看不见的图元：自己标了不可见（60），或者在关掉、冻结的图层上。
/// 块里 0 层的东西跟着插入它的图层走，不按 0 层自己算。
fn unseen(props: &[(i32, String)], off: &OffLayers, in_block: bool) -> bool {
    if prop_i32(props, 60) == Some(1) {
        return true;
    }
    if off.is_empty() {
        return false;
    }
    let l = prop_str(props, 8).unwrap_or("0").trim().to_lowercase();
    !(in_block && l == "0") && off.contains(&l)
}

fn parse_entity_stream(slice: &[(i32, String)], off: &OffLayers, in_block: bool, hidden: &mut bool, skipped: &mut Vec<String>) -> Vec<Entity> {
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
        // 2018 格式的多行文字后面跟着一份内嵌对象（101 开头），里面同样的组码是别的意思（11 是插入点，不是文字方向）
        let end = slice[props_start..i].iter().position(|p| p.0 == 101).map_or(i, |n| props_start + n);
        let props = &slice[props_start..end];
        if prop_i32(props, 67).unwrap_or(0) == 1 {
            if !in_block && !matches!(kind.as_str(), "VIEWPORT" | "VERTEX" | "SEQEND") {
                note(skipped, IN_LAYOUT);
            }
            continue;
        }
        let ocs_flip_x = prop_f64(props, 230, 1.0) < 0.0;
        if unseen(props, off, in_block) {
            *hidden |= matches!(kind.as_str(), "LINE" | "CIRCLE" | "ARC" | "LWPOLYLINE" | "POLYLINE" | "ELLIPSE" | "SPLINE" | "TEXT" | "MTEXT" | "INSERT" | "DIMENSION");
            // POLYLINE 后面跟着的 VERTEX、SEQEND 单独一条也不会画，不用跳
            continue;
        }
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
                            // 16 = 样条控制点；只有 128 没有 64 的是多面网格的「面记录」（存的是顶点序号，
                            // 没有坐标），原实现当成 (0,0) 顶点连进去
                            let face_record = (vflags & 128) != 0 && (vflags & 64) == 0;
                            if (vflags & 16) == 0 && !face_record {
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
                    ocs_flip_x,
                });
            }
            "SPLINE" => {
                let closed = (prop_i32(props, 70).unwrap_or(0) & 1) != 0;
                // 阶数、点数都设上限：de Boor 每个采样点 O(阶数²)，恶意文件写个 1e9 阶会卡死
                let degree = prop_i32(props, 71).unwrap_or(3).clamp(1, MAX_SPLINE_DEGREE as i32) as usize;
                let mut knots = Vec::new();
                let mut controls: Vec<[f64; 2]> = Vec::new();
                let mut weights: Vec<f64> = Vec::new();
                let mut fits: Vec<[f64; 2]> = Vec::new();
                for (c, v) in props {
                    match *c {
                        40 if knots.len() < MAX_SPLINE_POINTS + MAX_SPLINE_DEGREE + 1 => knots.push(v.parse().unwrap_or(0.0)),
                        41 if weights.len() < MAX_SPLINE_POINTS => weights.push(v.parse().unwrap_or(1.0)),
                        10 if controls.len() < MAX_SPLINE_POINTS => controls.push([v.parse().unwrap_or(0.0), 0.0]),
                        20 => {
                            if let Some(last) = controls.last_mut() {
                                last[1] = v.parse().unwrap_or(0.0);
                            }
                        }
                        11 if fits.len() < MAX_SPLINE_POINTS => fits.push([v.parse().unwrap_or(0.0), 0.0]),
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
                // 3DFACE 的角点是世界坐标，不受拉伸方向影响
                let ocs_flip_x = ocs_flip_x && kind != "3DFACE";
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
            // 标注：AutoCAD 把画好的尺寸线、箭头、数字存成一个匿名块（*D1……），坐标就是图上的位置
            "DIMENSION" | "ARC_DIMENSION" | "LARGE_RADIAL_DIMENSION" => {
                if let Some(block) = prop_str(props, 2) {
                    out.push(Entity::Insert {
                        block: block.to_string(),
                        x: prop_f64(props, 12, 0.0),
                        y: prop_f64(props, 22, 0.0),
                        sx: 1.0,
                        sy: 1.0,
                        rotation_deg: 0.0,
                        cols: 1,
                        rows: 1,
                        col_spacing: 0.0,
                        row_spacing: 0.0,
                        ocs_flip_x: false,
                    });
                }
            }
            "LEADER" => {
                let mut vertices: Vec<PolyVertex> = Vec::new();
                for (c, v) in props {
                    match *c {
                        10 => vertices.push(PolyVertex { x: v.trim().parse().unwrap_or(0.0), y: 0.0, bulge: 0.0 }),
                        20 => {
                            if let Some(last) = vertices.last_mut() {
                                last.y = v.trim().parse().unwrap_or(0.0);
                            }
                        }
                        _ => {}
                    }
                }
                if vertices.len() >= 2 {
                    out.push(Entity::Polyline { vertices, closed: false, ocs_flip_x: false });
                }
            }
            // 块的属性文字（图签里的图名、编号）跟在 INSERT 后面单独一条；70 的第 1 位是「不显示」
            "ATTRIB" if prop_i32(props, 70).unwrap_or(0) & 1 != 0 => {}
            "TEXT" | "MTEXT" | "ATTRIB" => {
                let mut raw = String::new();
                for (c, v) in props {
                    if *c == 3 || *c == 1 {
                        raw.push_str(v);
                    }
                }
                let height = prop_f64(props, 40, 2.5);
                let mtext = kind == "MTEXT";
                let text = if mtext { clean_dxf_text(&raw) } else { clean_plain_text(&raw) };
                let (mut x, mut y) = (prop_f64(props, 10, 0.0), prop_f64(props, 20, 0.0));
                let mut fit = Fit::Free;
                let mut rot = prop_f64(props, 50, 0.0);
                let (attach, line_spacing) = if mtext {
                    // MTEXT 有 11/21 X 轴方向向量时以它为准（50 可能没写或过时）
                    let (dx, dy) = (prop_f64(props, 11, 0.0), prop_f64(props, 21, 0.0));
                    if props.iter().any(|(c, _)| *c == 11) && dx.is_finite() && dy.is_finite() && dx.hypot(dy) > 1e-12 {
                        rot = dy.atan2(dx).to_degrees();
                    }
                    let a = prop_i32(props, 71).filter(|a| (1..=9).contains(a)).unwrap_or(1) as u8;
                    let f = prop_f64(props, 44, 1.0);
                    let f = if f.is_finite() && f > 0.0 { f.clamp(0.25, 4.0) } else { 1.0 };
                    // 41 是文字框的宽。43 是在 CAD 里排出来的总高：看得出本来就没换过行的，字体宽一点也不换
                    let w = prop_f64(props, 41, 0.0);
                    let rows = ((prop_f64(props, 43, 0.0) / height - 1.0) / (5.0 / 3.0 * f)).round() + 1.0;
                    let kept = prop_f64(props, 43, 0.0) > 0.0 && rows <= text.trim_end().split('\n').count() as f64;
                    if w.is_finite() && w > 0.0 && height > 0.0 && !kept {
                        fit = Fit::Wrap(w);
                    }
                    (a, 1.35 * f)
                } else {
                    // 72 横向、73 竖向（块属性的竖向在 74）；不是默认的左边基线时，位置看第二个点
                    let hor = prop_i32(props, 72).unwrap_or(0);
                    let ver = prop_i32(props, if kind == "ATTRIB" { 74 } else { 73 }).unwrap_or(0);
                    let p2 = props.iter().any(|(c, _)| *c == 11).then(|| (prop_f64(props, 11, 0.0), prop_f64(props, 21, 0.0)));
                    let mut attach = 0;
                    match (hor, p2) {
                        (3 | 5, Some((x2, y2))) => {
                            let (dx, dy) = (x2 - x, y2 - y);
                            let d = dx.hypot(dy);
                            if d.is_finite() && d > 1e-9 {
                                rot = dy.atan2(dx).to_degrees();
                                fit = if hor == 3 { Fit::Scale(d) } else { Fit::Squeeze(d) };
                            }
                        }
                        (4, Some(p)) => {
                            (x, y) = p;
                            attach = 5;
                        }
                        (0..=2, Some(p)) if hor != 0 || ver != 0 => {
                            (x, y) = p;
                            // 基线、底、中、顶
                            attach = match ver {
                                1 => 11,
                                2 => 4,
                                3 => 1,
                                // 一行字时「下对齐」就是基线
                                _ => 7,
                            } + hor as u8;
                        }
                        _ => {}
                    }
                    (attach, 1.35)
                };
                out.push(Entity::Text {
                    x,
                    y,
                    height,
                    // MTEXT 的 41 是文字框的宽，不是宽度因子
                    width: if mtext { 1.0 } else { Some(prop_f64(props, 41, 1.0)).filter(|w| (0.01..=100.0).contains(w)).unwrap_or(1.0) },
                    rotation_deg: rot,
                    text,
                    // MTEXT 的插入点是世界坐标；TEXT 的在 OCS 里
                    ocs_flip_x: ocs_flip_x && !mtext,
                    attach,
                    line_spacing,
                    fit,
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
            other => note_skipped(other, skipped),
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

/// 打开的一份图纸：毫米路径（没简化、没缩放），外加没画出来的东西。
pub struct Drawing {
    pub paths: Vec<bh_svg::Path>,
    /// 图里有、但画不出来的东西（中文名，不重复）。
    pub skipped: Vec<String>,
    /// 有图形因为图层关掉、冻结，或者自己标了隐藏而没画。
    pub hidden_layers: bool,
    /// 图形太多，超过上限的没画。
    pub too_many: bool,
}

pub fn open(bytes: &[u8], encoding: DxfEncoding, dpi: i32, fonts: &FontLibrary) -> Result<Drawing, Error> {
    let doc = DxfDocument::parse(bytes, encoding)?;
    // SVG 里已经是毫米（单位换算在 f64 里做完），简化阈值、展平精度也就都按毫米算
    let (svg, too_many, skipped) = doc.to_svg_full(Some(fonts));
    let paths = bh_svg::svg_pixel_paths(&svg, dpi, 0.0, fonts)?;
    Ok(Drawing { paths, skipped, hidden_layers: doc.hidden_layers, too_many })
}

/// DXF 文件内容 → 毫米路径（对齐 `DxfTab.processSVG` 交给画布的列表）。
pub fn dxf_tab_paths(bytes: &[u8], opts: &Options, fonts: &FontLibrary) -> Result<Vec<bh_svg::Path>, Error> {
    let mut paths = open(bytes, opts.encoding, opts.dpi, fonts)?.paths;
    bh_svg::finish_tab(&mut paths, opts.simplify_slider, opts.scale * opts.internal_scale, opts.reverse_y);
    Ok(paths)
}

/// 将 `bh_svg::Path` 转为 `bh_gcode::Path`。
pub fn svg_paths_to_gcode(paths: Vec<bh_svg::Path>) -> Vec<bh_gcode::Path> {
    paths.into_iter().map(|p| bh_gcode::Path { coords: p.xy, types: p.kinds, ..Default::default() }).collect()
}

/// 一步到位：DXF 文件内容 → 交给 G-code 生成器的路径（毫米，已按坐标系变换）。
pub fn dxf_to_generator_paths(bytes: &[u8], opts: &Options, axes: &Axes, fonts: &FontLibrary) -> Result<Vec<bh_gcode::Path>, Error> {
    Ok(svg_paths_to_gcode(bh_svg::to_generator_paths(dxf_tab_paths(bytes, opts, fonts)?, axes)))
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
        assert_eq!(cleaned, "中文\n100° +0.02/-0.01 Ø20");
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

    fn tab(dxf: &str, fonts: &FontLibrary) -> Vec<bh_svg::Path> {
        dxf_tab_paths(dxf.as_bytes(), &Options::default(), fonts).expect("dxf_tab_paths")
    }

    fn entities(units: i32, body: &str) -> String {
        format!("0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n{units}\n0\nENDSEC\n0\nSECTION\n2\nENTITIES\n{body}0\nENDSEC\n0\nEOF\n")
    }

    #[test]
    fn dimensions_and_attributes_are_drawn_and_hatches_reported() {
        let dxf = "0\nSECTION\n2\nBLOCKS\n0\nBLOCK\n2\n*D1\n10\n0\n20\n0\n0\nLINE\n10\n5\n20\n5\n11\n25\n21\n5\n0\nENDBLK\n0\nENDSEC\n0\nSECTION\n2\nENTITIES\n0\nDIMENSION\n2\n*D1\n10\n9\n20\n9\n0\nATTRIB\n10\n1\n20\n1\n40\n3\n1\n图号\n70\n0\n0\nATTRIB\n10\n1\n20\n1\n40\n3\n1\n看不见\n70\n1\n0\nHATCH\n2\nANSI31\n0\nHATCH\n2\nANSI31\n0\nENDSEC\n0\nEOF\n";
        let d = DxfDocument::parse(dxf.as_bytes(), DxfEncoding::Utf8).unwrap();
        assert!(matches!(&d.entities[0], Entity::Insert { block, x, .. } if block == "*D1" && *x == 0.0));
        assert!(matches!(&d.entities[1], Entity::Text { text, .. } if text == "图号"));
        assert_eq!(d.entities.len(), 2, "标成不显示的属性不画");
        assert_eq!(d.skipped, ["填充图案"]);
    }

    fn size(paths: &[bh_svg::Path]) -> (f32, f32) {
        let b = bh_svg::jpath::bounds_of(paths);
        (b[2] - b[0], b[3] - b[1])
    }

    /// 从 SVG 里取第一个 `name="数"`。
    fn svg_attr(svg: &str, name: &str) -> f64 {
        let k = format!("{name}=\"");
        let i = svg.find(&k).unwrap_or_else(|| panic!("没有 {name}：{svg}")) + k.len();
        svg[i..].split('"').next().unwrap().parse().unwrap()
    }

    #[test]
    fn meter_drawing_small_text_keeps_its_size() {
        // 米制图纸里 5 毫米高的字（0.005 m）：原来字号写 0.005 被字体层钳到 1，再放大 1000 倍成了 1 米高
        let dxf = entities(6, "0\nTEXT\n10\n100\n20\n200\n40\n0.005\n1\nAB\n");
        let doc = DxfDocument::parse(dxf.as_bytes(), DxfEncoding::Auto).unwrap();
        let svg = doc.to_svg();
        let fs = svg_attr(&svg, "font-size");
        assert!(fs >= 50.0, "写出去的字号应放大到 ≥ 50 再缩回：{svg}");
        // 写出的字号 × 缩回系数 = 5 毫米
        let k: f64 = svg.split("scale(").nth(2).unwrap().split(',').next().unwrap().parse().unwrap();
        assert!((fs * k - 5.0).abs() < 1e-9, "{svg}");
        // 外层不再有缩放
        assert!(svg.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\"><g transform=\"scale(1,-1)\">"));
        let paths = tab(&dxf, FontLibrary::system());
        if !paths.is_empty() {
            let (_, h) = size(&paths);
            assert!(h > 2.0 && h < 8.0, "5 毫米字的轮廓高度应在几毫米，得到 {h}");
        }
    }

    #[test]
    fn huge_coordinates_keep_precision() {
        // 3.5e6 量级的坐标，f32 步长 0.25；先在 f64 里平移到原点附近再写，0.1 毫米长的线不丢
        let dxf = entities(4, "0\nLINE\n10\n3500000.0\n20\n2000000.0\n11\n3500000.1\n21\n2000000.0\n0\nLINE\n10\n3500000.0\n20\n2000000.3\n11\n3500000.0\n21\n2000000.35\n");
        let paths = tab(&dxf, &FontLibrary::new(&[]));
        assert_eq!(paths.len(), 2);
        let (w, _) = size(&paths[..1]);
        assert!((w - 0.1).abs() < 1e-4, "线长应为 0.1，得到 {w}");
        let (_, h) = size(&paths[1..]);
        assert!((h - 0.05).abs() < 1e-4, "线长应为 0.05，得到 {h}");
    }

    #[test]
    fn anonymous_blocks_are_kept() {
        let dxf = "\
0\nSECTION\n2\nBLOCKS\n\
0\nBLOCK\n2\n*Model_Space\n10\n0\n20\n0\n0\nLINE\n10\n0\n20\n0\n11\n99\n21\n0\n0\nENDBLK\n\
0\nBLOCK\n2\n*U12\n10\n0\n20\n0\n0\nLINE\n10\n0\n20\n0\n11\n10\n21\n0\n0\nENDBLK\n\
0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n0\nINSERT\n2\n*U12\n10\n5\n20\n5\n0\nENDSEC\n0\nEOF\n";
        let doc = DxfDocument::parse(dxf.as_bytes(), DxfEncoding::Auto).unwrap();
        assert!(doc.blocks.contains_key("*U12"));
        assert!(!doc.blocks.contains_key("*Model_Space"));
        let paths = tab(dxf, &FontLibrary::new(&[]));
        assert_eq!(paths.len(), 1);
        assert!((size(&paths).0 - 10.0).abs() < 1e-4);
    }

    #[test]
    fn mtext_attachment_rotation_and_line_offsets() {
        // 71=5 正中；11/21 方向向量 (0,1) → 旋转 90°；两行
        let dxf = entities(4, "0\nMTEXT\n10\n0\n20\n0\n40\n10\n71\n5\n11\n0\n21\n1\n1\nAB\\PCD\n");
        let doc = DxfDocument::parse(dxf.as_bytes(), DxfEncoding::Auto).unwrap();
        let svg = doc.to_svg();
        assert!(svg.contains("rotate(90)"), "{svg}");
        assert!(svg.contains("text-anchor=\"middle\""), "{svg}");
        // 两行都在同一个旋转过的组里，行偏移沿文字自己的坐标系
        assert_eq!(svg.matches("<g transform=\"translate(").count(), 1, "{svg}");
        let ys: Vec<f64> = svg
            .split("<text x=\"0\" y=\"")
            .skip(1)
            .map(|t| t.split('"').next().unwrap().parse().unwrap())
            .collect();
        let fs = svg_attr(&svg, "font-size");
        let k = fs / 10.0;
        // 框高 H = 10 + 13.5；正中对齐：首行基线 = -10 + H/2 = 1.75（Y 向上），第二行再往下 13.5
        assert!((ys[0] / k - (-1.75)).abs() < 1e-9, "{ys:?}");
        assert!((ys[1] / k - 11.75).abs() < 1e-9, "{ys:?}");
        // 默认左上对齐：首行基线在插入点下方一个字高
        let tl = DxfDocument::parse(entities(4, "0\nMTEXT\n10\n0\n20\n0\n40\n10\n1\nAB\n").as_bytes(), DxfEncoding::Auto).unwrap().to_svg();
        let y0 = svg_attr(&tl, "y");
        assert!((y0 / (svg_attr(&tl, "font-size") / 10.0) - 10.0).abs() < 1e-9, "{tl}");
    }

    #[test]
    fn point_is_tiny_in_millimetres() {
        // 米制图纸：原来画成 0.05 m = 50 毫米长
        let paths = tab(&entities(6, "0\nPOINT\n10\n1\n20\n1\n"), &FontLibrary::new(&[]));
        assert_eq!(paths.len(), 1);
        assert!((size(&paths).0 - 0.05).abs() < 1e-5, "{:?}", size(&paths));
    }

    #[test]
    fn ellipse_negative_extrusion_flips_minor_axis() {
        // 四分之一椭圆：长轴 (10,0)、短轴比 0.5，参数 0..π/2。正常从 (10,0) 走到 (0,5)；230=-1 时到 (0,-5)
        let body = |ext: &str| format!("0\nELLIPSE\n10\n0\n20\n0\n11\n10\n21\n0\n40\n0.5\n41\n0\n42\n1.5707963267948966\n{ext}");
        let fonts = FontLibrary::new(&[]);
        let up = tab(&entities(4, &body("")), &fonts);
        let down = tab(&entities(4, &body("230\n-1\n")), &fonts);
        let dy = |p: &bh_svg::Path| p.xy[p.xy.len() - 1] - p.xy[1];
        assert!((dy(&up[0]) - 5.0).abs() < 1e-3, "{}", dy(&up[0]));
        assert!((dy(&down[0]) + 5.0).abs() < 1e-3, "{}", dy(&down[0]));
    }

    #[test]
    fn insert_negative_extrusion_mirrors_rotation_and_array() {
        // 块里一条 (0,0)-(10,0) 的线，旋转 90° 插入。OCS 里朝 +Y，X 镜像后还是朝 +Y；
        // 原实现只翻了插入点和缩放、没翻旋转角，画成朝 -Y
        let dxf = |ext: &str| {
            format!(
                "0\nSECTION\n2\nBLOCKS\n0\nBLOCK\n2\nB\n10\n0\n20\n0\n0\nLINE\n10\n0\n20\n0\n11\n10\n21\n0\n0\nENDBLK\n0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n0\nINSERT\n2\nB\n10\n0\n20\n0\n50\n90\n{ext}0\nENDSEC\n0\nEOF\n"
            )
        };
        let fonts = FontLibrary::new(&[]);
        for ext in ["", "230\n-1\n"] {
            let p = tab(&dxf(ext), &fonts);
            let d = (p[0].xy[2] - p[0].xy[0], p[0].xy[3] - p[0].xy[1]);
            assert!(d.0.abs() < 1e-4 && (d.1 - 10.0).abs() < 1e-4, "{ext:?}: {d:?}");
        }
        // 阵列：两列、列距 20、旋转 0。镜像后第二列在 -X 方向
        let arr = |ext: &str| {
            format!(
                "0\nSECTION\n2\nBLOCKS\n0\nBLOCK\n2\nB\n10\n0\n20\n0\n0\nLINE\n10\n0\n20\n0\n11\n0\n21\n5\n0\nENDBLK\n0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n0\nINSERT\n2\nB\n10\n100\n20\n0\n70\n2\n44\n20\n{ext}0\nENDSEC\n0\nEOF\n"
            )
        };
        for (ext, sign) in [("", 1.0f32), ("230\n-1\n", -1.0)] {
            let p = tab(&arr(ext), &fonts);
            assert_eq!(p.len(), 2);
            assert!((p[1].xy[0] - p[0].xy[0] - 20.0 * sign).abs() < 1e-4, "{ext:?}");
        }
    }

    #[test]
    fn spline_huge_degree_is_clamped() {
        let dxf = entities(4, "0\nSPLINE\n70\n0\n71\n1000000000\n10\n0\n20\n0\n10\n2\n20\n4\n10\n6\n20\n4\n10\n10\n20\n0\n");
        let doc = DxfDocument::parse(dxf.as_bytes(), DxfEncoding::Auto).unwrap();
        match &doc.entities[0] {
            Entity::Spline { degree, .. } => assert_eq!(*degree, MAX_SPLINE_DEGREE),
            e => panic!("{e:?}"),
        }
        assert_eq!(tab(&dxf, &FontLibrary::new(&[])).len(), 1);
    }

    #[test]
    fn polyface_face_records_are_not_vertices() {
        // 多面网格：192 = 坐标顶点，128 = 面记录（71..74 是顶点序号，没有坐标）
        let dxf = entities(
            4,
            "0\nPOLYLINE\n66\n1\n70\n64\n0\nVERTEX\n10\n10\n20\n10\n70\n192\n0\nVERTEX\n10\n20\n20\n10\n70\n192\n0\nVERTEX\n10\n20\n20\n20\n70\n192\n0\nVERTEX\n10\n0\n20\n0\n70\n128\n71\n1\n72\n2\n73\n3\n0\nSEQEND\n",
        );
        let paths = tab(&dxf, &FontLibrary::new(&[]));
        assert_eq!(paths.len(), 1);
        let (w, h) = size(&paths);
        assert!((w - 10.0).abs() < 1e-4 && (h - 10.0).abs() < 1e-4, "不应连到 (0,0)：{w} × {h}");
    }

    #[test]
    fn hidden_layers_and_entities_are_skipped() {
        let dxf = "0\nSECTION\n2\nTABLES\n0\nLAYER\n2\nOFF\n70\n0\n62\n-7\n0\nLAYER\n2\nFrozen\n70\n1\n62\n7\n0\nLAYER\n2\nOK\n70\n0\n62\n7\n0\nENDSEC\n\
            0\nSECTION\n2\nENTITIES\n0\nLINE\n8\noff\n10\n0\n20\n0\n11\n9\n21\n0\n0\nLINE\n8\nFROZEN\n10\n0\n20\n0\n11\n9\n21\n0\n\
            0\nLINE\n8\nOK\n60\n1\n10\n0\n20\n0\n11\n9\n21\n0\n0\nLINE\n8\nOK\n10\n0\n20\n0\n11\n3\n21\n0\n0\nENDSEC\n0\nEOF\n";
        let doc = DxfDocument::parse(dxf.as_bytes(), DxfEncoding::Auto).unwrap();
        assert_eq!(doc.entities.len(), 1);
        assert!(doc.hidden_layers);
    }

    #[test]
    fn long_spline_keeps_sixteen_points_a_span() {
        let mut s = String::from("0\nSPLINE\n70\n0\n71\n3\n");
        for i in 0..200 {
            s.push_str(&format!("10\n{i}\n20\n{}\n", i % 2));
        }
        let doc = DxfDocument::parse(entities(4, &s).as_bytes(), DxfEncoding::Auto).unwrap();
        let Entity::Spline { degree, knots, controls, weights, fits, closed } = &doc.entities[0] else { panic!() };
        assert_eq!(eval_spline(*degree, knots, controls, weights, fits, *closed).len(), 3201);
    }

    #[test]
    fn knot_span_matches_a_plain_scan() {
        let k = [0.0, 0.0, 0.0, 0.0, 1.0, 2.0, 2.0, 3.0, 4.0, 4.0, 4.0, 4.0];
        for i in 0..=80 {
            let t = i as f64 / 20.0;
            let want = if t >= 4.0 { 7 } else { (3..8).find(|&i| t >= k[i] && t < k[i + 1]).unwrap() };
            assert_eq!(find_knot_span(3, 8, &k, t), want, "{t}");
        }
    }

    #[test]
    fn single_line_text_keeps_braces_and_backslashes() {
        let t = |s: &str| {
            let d = DxfDocument::parse(entities(4, &format!("0\nTEXT\n40\n5\n1\n{s}\n")).as_bytes(), DxfEncoding::Utf8).unwrap();
            let Entity::Text { text, .. } = &d.entities[0] else { panic!() };
            text.clone()
        };
        for s in [r"D:\files", r"A\B", "{1,2}", r"a\U+12"] {
            assert_eq!(t(s), s);
        }
        assert_eq!(t(r"%%c20 \U+4E2D 50%%% ⌀8 \U+22055"), "Ø20 中 50% Ø8 Ø5");
    }

    /// 单行文字的各种对齐：位置、锚点、压扁放大。
    #[test]
    fn text_alignment_uses_the_second_point() {
        let t = |more: &str| {
            let d = DxfDocument::parse(entities(4, &format!("0\nTEXT\n10\n1\n20\n2\n40\n10\n1\nABCD\n{more}")).as_bytes(), DxfEncoding::Utf8).unwrap();
            let Entity::Text { x, y, attach, .. } = d.entities[0] else { panic!() };
            (x, y, attach)
        };
        let p = "11\n50\n21\n60\n";
        assert_eq!(t(p), (1.0, 2.0, 0), "左边基线看第一个点");
        for (h, v, a) in [(1, 0, 8), (2, 0, 9), (0, 1, 11), (1, 1, 12), (0, 2, 4), (2, 2, 6), (1, 3, 2), (4, 0, 5)] {
            assert_eq!(t(&format!("72\n{h}\n73\n{v}\n{p}")), (50.0, 60.0, a), "{h} {v}");
        }
        let lib = FontLibrary::system();
        if lib.resolve("Microsoft YaHei").is_none() {
            return;
        }
        let of = |more: &str| {
            let b = bh_svg::jpath::bounds_of(&tab(&entities(4, &format!("0\nTEXT\n10\n0\n20\n0\n40\n10\n1\nABCD\n{more}0\nLINE\n10\n-100\n20\n-100\n11\n-100.1\n21\n-100\n")), lib));
            (b[2], b[3])
        };
        // 右端：从左边那条短线（-100.1）量起
        let (w, h) = of("");
        let (fit, fh) = of("72\n5\n11\n80\n21\n0\n");
        assert!((fit - 180.1).abs() < 1.5 && (fh - h).abs() < 0.1, "布满到 80：{fit} {fh} {h}");
        let (al, ah) = of("72\n3\n11\n80\n21\n0\n");
        assert!((al - 180.1).abs() < 1.5, "对齐到 80：{al}");
        let k = (al - 100.1) / (w - 100.1);
        assert!(((ah - 100.0) / (h - 100.0) - k).abs() < 0.05, "高也跟着变");
        let (r, _) = of("72\n2\n11\n80\n21\n0\n");
        assert!((r - 180.1).abs() < 1.5, "右对齐到 80：{r}");
    }

    #[test]
    fn long_paragraphs_wrap_inside_their_box() {
        let m = Measure(None);
        assert_eq!(wrap_text("技术要求：未注圆角。", 4.0, &m), "技术要\n求：未注\n圆角。");
        assert_eq!(wrap_text("all dims in mm", 5.0, &m), "all dims\nin mm");
        assert_eq!(wrap_text("一\n\n二", 1.0, &m), "一\n\n二");
        let of = |more: &str| {
            let s = "未注倒角一毫米，锐边倒钝。".repeat(6);
            let dxf = entities(4, &format!("0\nMTEXT\n10\n0\n20\n0\n40\n5\n41\n80\n1\n{s}\n{more}"));
            let d = DxfDocument::parse(dxf.as_bytes(), DxfEncoding::Utf8).unwrap();
            (d.to_svg().matches("<text").count(), size(&tab(&dxf, FontLibrary::system())).0)
        };
        let (rows, w) = of("");
        assert!(rows >= 5 && w < 83.0, "{rows} 行，宽 {w}");
        assert_eq!(of("42\n70\n43\n5\n").0, 1, "CAD 里就是一行的不换");
    }

    #[test]
    fn unplotted_layers_and_defpoints_are_not_drawn() {
        let dxf = "0\nSECTION\n2\nTABLES\n0\nLAYER\n2\n辅助\n70\n0\n62\n7\n290\n0\n0\nLAYER\n2\n轮廓\n70\n0\n62\n7\n290\n1\n0\nENDSEC\n\
            0\nSECTION\n2\nENTITIES\n0\nPOINT\n8\nDefpoints\n10\n5\n20\n5\n0\nLINE\n8\n轮廓\n10\n0\n20\n0\n11\n3\n21\n0\n";
        let doc = DxfDocument::parse(format!("{dxf}0\nENDSEC\n0\nEOF\n").as_bytes(), DxfEncoding::Utf8).unwrap();
        assert_eq!((doc.entities.len(), doc.hidden_layers), (1, false), "定义点不值得提醒");
        let doc = DxfDocument::parse(format!("{dxf}0\nLINE\n8\n辅助\n10\n0\n20\n0\n11\n9\n21\n0\n0\nENDSEC\n0\nEOF\n").as_bytes(), DxfEncoding::Utf8).unwrap();
        assert_eq!((doc.entities.len(), doc.hidden_layers), (1, true));
    }

    /// 一条很长的曲线阵列几十万份：点数到上限就停，不把内存撑爆。
    #[test]
    fn long_arrays_are_drawn_in_full_and_embedded_objects_are_ignored() {
        let dxf = "0\nSECTION\n2\nBLOCKS\n0\nBLOCK\n2\nB\n0\nLINE\n10\n0\n20\n0\n11\n1\n21\n0\n0\nENDBLK\n0\nENDSEC\n\
            0\nSECTION\n2\nENTITIES\n0\nINSERT\n2\nB\n70\n800\n71\n1\n44\n2\n0\nENDSEC\n0\nEOF\n";
        assert_eq!(tab(dxf, &FontLibrary::new(&[])).len(), 800, "以前只画 512 个，也不说");
        // 2018 格式的多行文字：101 后面是内嵌对象，那里的 11/21 是插入点，1 是同一段文字
        let dxf = entities(4, "0\nMTEXT\n10\n0\n20\n0\n40\n10\n1\nAB\n101\nEmbedded Object\n11\n0\n21\n50\n1\nAB\n");
        let svg = DxfDocument::parse(dxf.as_bytes(), DxfEncoding::Auto).unwrap().to_svg();
        assert!(!svg.contains("rotate(90)") && svg.matches("AB").count() == 1, "{svg}");
    }

    #[test]
    fn huge_arrays_stop_at_the_point_limit() {
        let mut b = String::from("0\nSECTION\n2\nBLOCKS\n0\nBLOCK\n2\nB\n10\n0\n20\n0\n0\nSPLINE\n70\n0\n71\n3\n");
        for i in 0..2000 {
            b.push_str(&format!("10\n{i}\n20\n{}\n", i % 7));
        }
        b.push_str("0\nENDBLK\n0\nENDSEC\n0\nSECTION\n2\nENTITIES\n0\nINSERT\n2\nB\n10\n0\n20\n0\n70\n512\n71\n512\n44\n5\n45\n5\n0\nENDSEC\n0\nEOF\n");
        let doc = DxfDocument::parse(b.as_bytes(), DxfEncoding::Utf8).unwrap();
        let (svg, many, _) = doc.to_svg_full(None);
        assert!(many && svg.len() < 200_000_000, "{} {many}", svg.len());
        assert!(!DxfDocument::parse(entities(4, "0\nLINE\n11\n5\n").as_bytes(), DxfEncoding::Utf8).unwrap().to_svg_full(None).1);
    }

    /// 画不出来的都说一声：块里的只算真的插进图里的。
    #[test]
    fn everything_left_out_is_reported() {
        let of = |blocks: &str, body: &str| {
            let dxf = format!("0\nSECTION\n2\nBLOCKS\n{blocks}0\nENDSEC\n0\nSECTION\n2\nENTITIES\n{body}0\nENDSEC\n0\nEOF\n");
            open(dxf.as_bytes(), DxfEncoding::Utf8, 96, &FontLibrary::new(&[])).unwrap().skipped
        };
        let line = "0\nLINE\n10\n0\n20\n0\n11\n9\n21\n0\n";
        let block = format!("0\nBLOCK\n2\nA\n{line}0\nHATCH\n2\nX\n0\nIMAGE\n10\n0\n0\nATTDEF\n1\nx\n0\nENDBLK\n0\nBLOCK\n2\nX\n70\n4\n1\nother.dwg\n0\nENDBLK\n");
        assert!(of(&block, line).is_empty(), "没插进来的不提");
        assert_eq!(of(&block, &format!("{line}0\nINSERT\n2\nA\n")), ["填充图案", "图片"]);
        assert_eq!(of(&block, &format!("{line}0\nINSERT\n2\nX\n")), ["外部参照"]);
        assert_eq!(of("", &format!("{line}0\nACAD_PROXY_ENTITY\n0\nFOO\n")), ["别的软件（天正等）画的专用对象", "不认识的对象（FOO）"]);
        assert_eq!(of("", &format!("{line}0\nLINE\n67\n1\n11\n5\n")), [IN_LAYOUT]);
        assert_eq!(of("", &format!("{line}0\nVIEWPORT\n67\n1\n")), Vec::<String>::new());
        assert_eq!(of(&format!("0\nBLOCK\n2\n*Paper_Space0\n0\nVIEWPORT\n69\n1\n{line}0\nENDBLK\n"), line), [IN_LAYOUT]);
        assert!(of("0\nBLOCK\n2\n*Paper_Space\n0\nVIEWPORT\n69\n1\n0\nENDBLK\n", line).is_empty());
    }

    #[test]
    fn text_width_factor_is_used() {
        let lib = FontLibrary::system();
        if lib.resolve("Dialog").is_none() {
            return;
        }
        let of = |more: &str| size(&tab(&entities(4, &format!("0\nTEXT\n10\n0\n20\n0\n40\n10\n1\nABC\n{more}")), lib));
        let (a, b) = (of(""), of("41\n0.5\n"));
        assert!((b.0 / a.0 - 0.5).abs() < 0.02 && (a.1 - b.1).abs() < 0.1, "{a:?} {b:?}");
    }
}
