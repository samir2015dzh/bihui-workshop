//! 数学字体：Cambria Math（Windows 自带，带 OpenType MATH 表）提供数学符号、排版常数、放大变体；
//! 它没有的字（中文等）从宋体取。字体文件读一次后常驻（`Box::leak`），整个进程共用。

use std::sync::OnceLock;

use ttf_parser::{math, Face, GlyphId, OutlineBuilder};

/// 用到的字体。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontId {
    Math,
    Text,
}

pub struct Fonts {
    pub math: Face<'static>,
    pub text: Option<Face<'static>>,
}

fn load_face(path: &str, want_math: bool) -> Option<Face<'static>> {
    let data: &'static [u8] = Box::leak(std::fs::read(path).ok()?.into_boxed_slice());
    let n = ttf_parser::fonts_in_collection(data).unwrap_or(1);
    (0..n).filter_map(|i| Face::parse(data, i).ok()).find(|f| !want_math || f.tables().math.is_some())
}

fn fonts_dir() -> String {
    std::env::var("WINDIR").map(|w| format!("{w}\\Fonts")).unwrap_or_else(|_| "C:\\Windows\\Fonts".into())
}

static FONTS: OnceLock<Option<Fonts>> = OnceLock::new();

/// 取字体；系统里没有 Cambria Math 时返回 `None`。
pub fn fonts() -> Option<&'static Fonts> {
    FONTS
        .get_or_init(|| {
            let dir = fonts_dir();
            let math = load_face(&format!("{dir}\\cambria.ttc"), true)?;
            let text = load_face(&format!("{dir}\\simsun.ttc"), false).or_else(|| load_face(&format!("{dir}\\msyh.ttc"), false));
            Some(Fonts { math, text })
        })
        .as_ref()
}

impl Fonts {
    pub fn face(&self, id: FontId) -> &Face<'static> {
        match id {
            FontId::Math => &self.math,
            FontId::Text => self.text.as_ref().unwrap_or(&self.math),
        }
    }

    /// 字符 → (字体, 字形)。先查数学字体，没有再查宋体。
    pub fn lookup(&self, c: char) -> Option<(FontId, GlyphId)> {
        if let Some(g) = self.math.glyph_index(c) {
            return Some((FontId::Math, g));
        }
        let t = self.text.as_ref()?;
        t.glyph_index(c).map(|g| (FontId::Text, g))
    }

    fn upem(&self, id: FontId) -> f64 {
        (self.face(id).units_per_em().max(1)) as f64
    }

    /// 字形度量（em）：宽（步进）、高（基线以上）、深（基线以下）。
    pub fn metrics(&self, id: FontId, g: GlyphId) -> (f64, f64, f64) {
        let f = self.face(id);
        let u = self.upem(id);
        let adv = f.glyph_hor_advance(g).unwrap_or(0) as f64 / u;
        match f.glyph_bounding_box(g) {
            Some(b) => (adv, b.y_max as f64 / u, -(b.y_min as f64) / u),
            None => (adv, 0.0, 0.0),
        }
    }

    /// 斜体修正（em），只有数学字体有。
    pub fn italic(&self, id: FontId, g: GlyphId) -> f64 {
        if id != FontId::Math {
            return 0.0;
        }
        let v = self
            .math
            .tables()
            .math
            .and_then(|m| m.glyph_info)
            .and_then(|gi| gi.italic_corrections)
            .and_then(|ic| ic.get(g))
            .map(|v| v.value as f64)
            .unwrap_or(0.0);
        v / self.upem(FontId::Math)
    }

    /// 重音挂点（em），没有时取字宽一半。
    pub fn top_accent(&self, id: FontId, g: GlyphId) -> f64 {
        let (w, _, _) = self.metrics(id, g);
        if id != FontId::Math {
            return w / 2.0;
        }
        self.math
            .tables()
            .math
            .and_then(|m| m.glyph_info)
            .and_then(|gi| gi.top_accent_attachments)
            .and_then(|t| t.get(g))
            .map(|v| v.value as f64 / self.upem(FontId::Math))
            .unwrap_or(w / 2.0)
    }

    pub fn constants(&self) -> Option<math::Constants<'static>> {
        self.math.tables().math.and_then(|m| m.constants)
    }

    /// 排版常数（em）。
    pub fn c(&self, f: impl Fn(&math::Constants<'static>) -> math::MathValue<'static>) -> f64 {
        self.constants().map(|c| f(&c).value as f64 / self.upem(FontId::Math)).unwrap_or(0.0)
    }

    /// 无单位的排版常数（em）。
    pub fn cu(&self, f: impl Fn(&math::Constants<'static>) -> u16) -> f64 {
        self.constants().map(|c| f(&c) as f64 / self.upem(FontId::Math)).unwrap_or(0.0)
    }

    pub fn script_scale(&self) -> f64 {
        self.constants().map(|c| c.script_percent_scale_down() as f64 / 100.0).filter(|v| *v > 0.0).unwrap_or(0.7)
    }

    pub fn script_script_scale(&self) -> f64 {
        self.constants().map(|c| c.script_script_percent_scale_down() as f64 / 100.0).filter(|v| *v > 0.0).unwrap_or(0.5)
    }

    fn construction(&self, g: GlyphId, vertical: bool) -> Option<math::GlyphConstruction<'static>> {
        let v = self.math.tables().math?.variants?;
        if vertical {
            v.vertical_constructions.get(g)
        } else {
            v.horizontal_constructions.get(g)
        }
    }

    /// 放大变体：返回第一个尺寸不小于 `size`（em）的变体；都不够大时返回 `None`（调用方改用拼接）。
    pub fn variant(&self, g: GlyphId, size: f64, vertical: bool) -> Option<GlyphId> {
        let u = self.upem(FontId::Math);
        let c = self.construction(g, vertical)?;
        c.variants.into_iter().find(|v| v.advance_measurement as f64 / u >= size).map(|v| v.variant_glyph)
    }

    /// 最大的那个变体。
    pub fn largest_variant(&self, g: GlyphId, vertical: bool) -> GlyphId {
        self.construction(g, vertical).and_then(|c| c.variants.into_iter().last()).map(|v| v.variant_glyph).unwrap_or(g)
    }

    /// 字形拼接（竖向）：返回拼出至少 `size`（em）所需的各段 (字形, 从底部起的偏移 em)，以及总长。
    pub fn assemble(&self, g: GlyphId, size: f64) -> Option<(Vec<(GlyphId, f64)>, f64)> {
        self.assemble_dir(g, size, true)
    }

    /// 字形拼接（横向）：返回拼出至少 `size`（em）所需的各段 (字形, 从左侧起的偏移 em)，以及总宽。
    pub fn assemble_horiz(&self, g: GlyphId, size: f64) -> Option<(Vec<(GlyphId, f64)>, f64)> {
        self.assemble_dir(g, size, false)
    }

    fn assemble_dir(&self, g: GlyphId, size: f64, vertical: bool) -> Option<(Vec<(GlyphId, f64)>, f64)> {
        let u = self.upem(FontId::Math);
        let asm = self.construction(g, vertical)?.assembly?;
        let parts: Vec<math::GlyphPart> = asm.parts.into_iter().collect();
        if parts.is_empty() {
            return None;
        }
        let overlap = self.math.tables().math?.variants?.min_connector_overlap as f64 / u;
        // 扩展段重复 n 次，直到总长够
        for n in 0..64usize {
            let seq: Vec<&math::GlyphPart> = parts.iter().flat_map(|p| std::iter::repeat_n(p, if p.part_flags.extender() { n } else { 1 })).collect();
            if seq.is_empty() {
                continue;
            }
            let total: f64 = seq.iter().map(|p| p.full_advance as f64 / u).sum::<f64>() - overlap * (seq.len() as f64 - 1.0);
            if total >= size || n == 63 {
                // 把多出来的长度分摊到各个接缝里（接缝重叠不少于 min_connector_overlap，且不超过相邻连接器允许上限）
                let joints = (seq.len() as f64 - 1.0).max(1.0);
                let extra_want = ((total - size) / joints).max(0.0);
                let mut out = Vec::with_capacity(seq.len());
                let mut pos = 0.0;
                for (i, p) in seq.iter().enumerate() {
                    out.push((p.glyph_id, pos));
                    if i + 1 < seq.len() {
                        let max_conn = (p.end_connector_length.min(seq[i + 1].start_connector_length) as f64) / u;
                        let max_extra = (max_conn - overlap).max(0.0);
                        pos += p.full_advance as f64 / u - overlap - extra_want.min(max_extra);
                    }
                }
                let last = seq.last().unwrap();
                let len = pos + last.full_advance as f64 / u;
                return Some((out, len));
            }
        }
        None
    }

    /// 字形轮廓（em，y 向上），每段是一个闭合轮廓的控制点序列。
    pub fn outline(&self, id: FontId, g: GlyphId) -> Vec<Vec<Seg>> {
        let u = self.upem(id);
        let mut b = Collect { u, cur: Vec::new(), out: Vec::new() };
        self.face(id).outline_glyph(g, &mut b);
        if !b.cur.is_empty() {
            b.out.push(std::mem::take(&mut b.cur));
        }
        b.out
    }
}

/// 轮廓段（em，y 向上）。
#[derive(Debug, Clone, Copy)]
pub enum Seg {
    Move(f64, f64),
    Line(f64, f64),
    Quad(f64, f64, f64, f64),
    Cubic(f64, f64, f64, f64, f64, f64),
}

struct Collect {
    u: f64,
    cur: Vec<Seg>,
    out: Vec<Vec<Seg>>,
}

impl OutlineBuilder for Collect {
    fn move_to(&mut self, x: f32, y: f32) {
        if !self.cur.is_empty() {
            self.out.push(std::mem::take(&mut self.cur));
        }
        self.cur.push(Seg::Move(x as f64 / self.u, y as f64 / self.u));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.cur.push(Seg::Line(x as f64 / self.u, y as f64 / self.u));
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let u = self.u;
        self.cur.push(Seg::Quad(x1 as f64 / u, y1 as f64 / u, x as f64 / u, y as f64 / u));
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let u = self.u;
        self.cur.push(Seg::Cubic(x1 as f64 / u, y1 as f64 / u, x2 as f64 / u, y2 as f64 / u, x as f64 / u, y as f64 / u));
    }
    fn close(&mut self) {
        if !self.cur.is_empty() {
            self.out.push(std::mem::take(&mut self.cur));
        }
    }
}
