//! TeX 式数学排版（OpenType MATH 的做法）。长度单位是 em（1 = 公式字号），y 向上、基线为 0。

use ttf_parser::GlyphId;

use crate::font::{FontId, Fonts};
use crate::parse::{Accent, CancelKind, Class, Node, Style};

/// 排好的一个图元。
#[derive(Debug, Clone)]
pub enum Kind {
    /// 字形：按 `scale` 缩放，横向/竖向再乘 `sx`、`sy`（只在拉伸定界符/箭头/花括号时不为 1）。
    Glyph { font: FontId, gid: GlyphId, scale: f64, sx: f64, sy: f64 },
    /// 实心矩形（分数线、根号横线、上划线、边框），左下角在 (x, y)。
    Rule { w: f64, h: f64 },
    /// 单笔线段（如 `\cancel` 斜线），相对图元 (x, y) 从 (0, 0) 到 (dx, dy)。
    Line { dx: f64, dy: f64 },
    /// 一个完整的字符（拼接的括号、箭头也算一个），手写时整个换成单线笔画。
    Char { c: char, items: Vec<Item> },
}

#[derive(Debug, Clone)]
pub struct Item {
    pub kind: Kind,
    pub x: f64,
    pub y: f64,
}

/// 盒子：宽、基线以上高、基线以下深、斜体修正，以及里面的图元（相对盒子原点）。
#[derive(Debug, Clone, Default)]
pub struct MBox {
    pub w: f64,
    pub h: f64,
    pub d: f64,
    pub italic: f64,
    pub items: Vec<Item>,
}

impl MBox {
    fn place(&mut self, b: &MBox, dx: f64, dy: f64) {
        for it in &b.items {
            self.items.push(Item { kind: it.kind.clone(), x: it.x + dx, y: it.y + dy });
        }
    }

    fn shift_y(&mut self, dy: f64) {
        for it in &mut self.items {
            it.y += dy;
        }
        self.h += dy;
        self.d -= dy;
    }

    fn rule(x: f64, y: f64, w: f64, h: f64) -> Item {
        Item { kind: Kind::Rule { w, h }, x, y }
    }

    /// 标上这是哪个字符。
    fn of(mut self, c: char) -> MBox {
        self.items = vec![Item { kind: Kind::Char { c, items: self.items }, x: 0.0, y: 0.0 }];
        self
    }

    fn line(x1: f64, y1: f64, x2: f64, y2: f64) -> Item {
        Item { kind: Kind::Line { dx: x2 - x1, dy: y2 - y1 }, x: x1, y: y1 }
    }
}

pub type Result<T> = std::result::Result<T, String>;

pub struct Layout<'a> {
    pub f: &'a Fonts,
}

fn script_style(s: Style) -> Style {
    match s {
        Style::D | Style::T => Style::S,
        _ => Style::SS,
    }
}

fn frac_style(s: Style) -> Style {
    match s {
        Style::D => Style::T,
        Style::T => Style::S,
        _ => Style::SS,
    }
}

/// TeX 原子间距表（单位：3/4/5 mu 的档位；负数表示只在 D/T 样式下才有）。
fn spacing(l: Class, r: Class) -> i32 {
    use Class::*;
    let idx = |c: Class| match c {
        Ord => 0,
        Op => 1,
        Bin => 2,
        Rel => 3,
        Open => 4,
        Close => 5,
        Punct => 6,
        Inner => 7,
    };
    const T: [[i32; 8]; 8] = [
        [0, 1, -2, -3, 0, 0, 0, -1],
        [1, 1, 0, -3, 0, 0, 0, -1],
        [-2, -2, 0, 0, -2, 0, 0, -2],
        [-3, -3, 0, 0, -3, 0, 0, -3],
        [0, 0, 0, 0, 0, 0, 0, 0],
        [0, 1, -2, -3, 0, 0, 0, -1],
        [-1, -1, 0, -1, -1, -1, -1, -1],
        [-1, 1, -2, -3, -1, 0, -1, -1],
    ];
    T[idx(l)][idx(r)]
}

enum Entry {
    Atom(Class, MBox),
    Glue(f64),
}

impl Layout<'_> {
    fn sc(&self, s: Style) -> f64 {
        match s {
            Style::D | Style::T => 1.0,
            Style::S => self.f.script_scale(),
            Style::SS => self.f.script_script_scale(),
        }
    }

    fn glyph_box(&self, font: FontId, gid: GlyphId, scale: f64) -> MBox {
        let (w, h, d) = self.f.metrics(font, gid);
        MBox {
            w: w * scale,
            h: h * scale,
            d: d * scale,
            italic: self.f.italic(font, gid) * scale,
            items: vec![Item { kind: Kind::Glyph { font, gid, scale, sx: 1.0, sy: 1.0 }, x: 0.0, y: 0.0 }],
        }
    }

    fn char_box(&self, c: char, style: Style) -> Result<MBox> {
        let (font, gid) = self.f.lookup(c).ok_or_else(|| format!("字体里没有字符 {c}"))?;
        Ok(self.glyph_box(font, gid, self.sc(style)).of(c))
    }

    fn text_box(&self, s: &str, style: Style) -> Result<MBox> {
        let sc = self.sc(style);
        let mut out = MBox::default();
        for c in s.chars() {
            if c == ' ' {
                let w = self.f.lookup(' ').map(|(f, g)| self.f.metrics(f, g).0).unwrap_or(0.25);
                out.w += w * sc;
                continue;
            }
            let b = self.char_box(c, style)?;
            out.place(&b, out.w, 0.0);
            out.h = out.h.max(b.h);
            out.d = out.d.max(b.d);
            out.w += b.w;
            out.italic = b.italic;
        }
        Ok(out)
    }

    /// 一串节点横排（原子间距、二元符降级）。
    pub fn list(&self, nodes: &[Node], style: Style, cramped: bool) -> Result<MBox> {
        let mut style = style;
        let mut entries: Vec<Entry> = Vec::new();
        let mut styles: Vec<Style> = Vec::new();
        for n in nodes {
            match n {
                Node::Style(s) => {
                    style = *s;
                    continue;
                }
                Node::Space { amount, mu } => {
                    let sc = self.sc(style);
                    entries.push(Entry::Glue(if *mu { amount / 18.0 * sc } else { amount * sc }));
                }
                _ => {
                    let (c, b) = self.atom(n, style, cramped)?;
                    entries.push(Entry::Atom(c, b));
                }
            }
            styles.push(style);
        }
        // TeX 规则 5/6：二元符前面不是能接它的原子、或后面紧跟关系符/右括号/标点时，当普通符号
        let atom_idx: Vec<usize> = entries.iter().enumerate().filter(|(_, e)| matches!(e, Entry::Atom(..))).map(|(i, _)| i).collect();
        let class_of = |e: &Entry| match e {
            Entry::Atom(c, _) => *c,
            _ => Class::Ord,
        };
        let mut classes: Vec<Class> = atom_idx.iter().map(|&i| class_of(&entries[i])).collect();
        for k in 0..classes.len() {
            if classes[k] == Class::Bin {
                let prev = if k == 0 { None } else { Some(classes[k - 1]) };
                if matches!(prev, None | Some(Class::Bin | Class::Op | Class::Rel | Class::Open | Class::Punct)) {
                    classes[k] = Class::Ord;
                }
            }
            if k > 0 && classes[k - 1] == Class::Bin && matches!(classes[k], Class::Rel | Class::Close | Class::Punct) {
                classes[k - 1] = Class::Ord;
            }
        }
        if classes.last() == Some(&Class::Bin) {
            *classes.last_mut().unwrap() = Class::Ord;
        }
        // 横排
        let mut out = MBox::default();
        let mut prev: Option<Class> = None;
        let mut ai = 0;
        for (i, e) in entries.iter().enumerate() {
            match e {
                Entry::Glue(g) => out.w += g,
                Entry::Atom(_, b) => {
                    let c = classes[ai];
                    ai += 1;
                    let st = styles[i];
                    if let Some(p) = prev {
                        let s = spacing(p, c);
                        if s > 0 || (s < 0 && st <= Style::T) {
                            let mu = [0.0, 3.0, 4.0, 5.0][s.unsigned_abs() as usize];
                            out.w += mu / 18.0 * self.sc(st);
                        }
                    }
                    out.place(b, out.w, 0.0);
                    out.w += b.w;
                    out.h = out.h.max(b.h);
                    out.d = out.d.max(b.d);
                    out.italic = b.italic;
                    prev = Some(c);
                }
            }
        }
        Ok(out)
    }

    fn atom(&self, n: &Node, style: Style, cramped: bool) -> Result<(Class, MBox)> {
        Ok(match n {
            Node::Char { c, class } => (*class, self.char_box(*c, style)?),
            Node::Text(s) => (Class::Ord, self.text_box(s, style)?),
            Node::Group(v) => (Class::Ord, self.list(v, style, cramped)?),
            Node::Frac { num, den, style: fs } => (Class::Inner, self.frac(num, den, fs.unwrap_or(style), cramped)?),
            Node::Binom { num, den, left, right, style: bs } => {
                let st = bs.unwrap_or(style);
                let inner = self.stack(num, den, st, cramped)?;
                if left.is_some() || right.is_some() {
                    (Class::Ord, self.wrap_delims(inner, *left, *right, st)?)
                } else {
                    (Class::Ord, inner)
                }
            }
            Node::Sqrt { index, body } => (Class::Ord, self.sqrt(index.as_deref(), body, style)?),
            Node::BigOp { c, .. } => (Class::Op, self.big_op(*c, style)?),
            Node::OpName { name, .. } => (Class::Op, self.text_box(name, style)?),
            Node::Scripts { base, sup, sub } => self.scripts(base, sup.as_deref(), sub.as_deref(), style, cramped)?,
            Node::LeftRight { left, body, right } => {
                let b = self.list(body, style, cramped)?;
                (Class::Inner, self.wrap_delims(b, *left, *right, style)?)
            }
            Node::BigDelim { ch, em, class } => (*class, self.big_delim(*ch, *em, style)?),
            Node::Accent { kind, body } => (Class::Ord, self.accent(kind, body, style)?),
            Node::XArrow { arrow, sub, sup } => (Class::Rel, self.xarrow(*arrow, sub.as_deref(), sup, style)?),
            Node::OverUnderBrace { over, body } => (Class::Op, self.over_under_brace(*over, body, style, cramped)?),
            Node::OverUnder { over, label, base, class } => (*class, self.over_under(*over, label, base, style, cramped)?),
            Node::Substack(rows) => (Class::Ord, self.substack(rows, style)?),
            Node::Boxed(body) => (Class::Ord, self.boxed(body, style, cramped)?),
            Node::Cancel { kind, body } => (Class::Ord, self.cancel(*kind, body, style, cramped)?),
            Node::Phantom(body) => {
                let mut b = self.list(body, style, cramped)?;
                b.items.clear();
                (Class::Ord, b)
            }
            Node::Matrix { rows, left, right, array, gaps, cols } => {
                let m = self.matrix(rows, *array, gaps, cols, style)?;
                if left.is_some() || right.is_some() {
                    (Class::Inner, self.wrap_delims(m, *left, *right, style)?)
                } else {
                    (Class::Ord, m)
                }
            }
            Node::Space { .. } | Node::Style(_) => (Class::Ord, MBox::default()),
        })
    }

    fn frac(&self, num: &[Node], den: &[Node], style: Style, cramped: bool) -> Result<MBox> {
        let f = self.f;
        let sc = self.sc(style);
        let disp = style == Style::D;
        let n = self.list(num, frac_style(style), cramped)?;
        let d = self.list(den, frac_style(style), true)?;
        let axis = f.c(|c| c.axis_height()) * sc;
        let t = f.c(|c| c.fraction_rule_thickness()) * sc;
        let mut u = if disp { f.c(|c| c.fraction_numerator_display_style_shift_up()) } else { f.c(|c| c.fraction_numerator_shift_up()) } * sc;
        let mut v = if disp { f.c(|c| c.fraction_denominator_display_style_shift_down()) } else { f.c(|c| c.fraction_denominator_shift_down()) } * sc;
        let ng = if disp { f.c(|c| c.fraction_num_display_style_gap_min()) } else { f.c(|c| c.fraction_numerator_gap_min()) } * sc;
        let dg = if disp { f.c(|c| c.fraction_denom_display_style_gap_min()) } else { f.c(|c| c.fraction_denominator_gap_min()) } * sc;
        if (u - n.d) - (axis + t / 2.0) < ng {
            u = axis + t / 2.0 + ng + n.d;
        }
        if (axis - t / 2.0) - (d.h - v) < dg {
            v = d.h - axis + t / 2.0 + dg;
        }
        let pad = 0.12 * sc; // \nulldelimiterspace
        let w = n.w.max(d.w);
        let mut out = MBox { w: w + 2.0 * pad, h: u + n.h, d: v + d.d, ..Default::default() };
        out.place(&n, pad + (w - n.w) / 2.0, u);
        out.place(&d, pad + (w - d.w) / 2.0, -v);
        out.items.push(MBox::rule(pad, axis - t / 2.0, w, t));
        Ok(out)
    }

    /// 无分数线双层堆叠（OpenType MATH Stack 常数，用于 `\binom`）。
    fn stack(&self, num: &[Node], den: &[Node], style: Style, cramped: bool) -> Result<MBox> {
        let f = self.f;
        let sc = self.sc(style);
        let disp = style == Style::D;
        let n = self.list(num, frac_style(style), cramped)?;
        let d = self.list(den, frac_style(style), true)?;
        let mut u = if disp { f.c(|c| c.stack_top_display_style_shift_up()) } else { f.c(|c| c.stack_top_shift_up()) } * sc;
        let mut v = if disp { f.c(|c| c.stack_bottom_display_style_shift_down()) } else { f.c(|c| c.stack_bottom_shift_down()) } * sc;
        let gap_min = if disp { f.c(|c| c.stack_display_style_gap_min()) } else { f.c(|c| c.stack_gap_min()) } * sc;
        let gap = (u - n.d) - (d.h - v);
        if gap < gap_min {
            let add = (gap_min - gap) / 2.0;
            u += add;
            v += add;
        }
        let pad = 0.06 * sc;
        let w = n.w.max(d.w);
        let mut out = MBox { w: w + 2.0 * pad, h: u + n.h, d: v + d.d, ..Default::default() };
        out.place(&n, pad + (w - n.w) / 2.0, u);
        out.place(&d, pad + (w - d.w) / 2.0, -v);
        Ok(out)
    }

    /// 竖向可伸缩字形：先挑够高的变体，不够就拼接，都不行就把最大的变体拉高。
    fn stretchy(&self, c: char, target: f64, style: Style) -> Result<MBox> {
        Ok(self.stretchy_raw(c, target, style)?.of(c))
    }

    fn stretchy_raw(&self, c: char, target: f64, style: Style) -> Result<MBox> {
        let sc = self.sc(style);
        let (font, gid) = self.f.lookup(c).ok_or_else(|| format!("字体里没有字符 {c}"))?;
        if font != FontId::Math {
            return Ok(self.glyph_box(font, gid, sc));
        }
        let base = self.glyph_box(font, gid, sc);
        if base.h + base.d >= target {
            return Ok(base);
        }
        if let Some(v) = self.f.variant(gid, target / sc, true) {
            return Ok(self.glyph_box(font, v, sc));
        }
        if let Some((parts, len)) = self.f.assemble(gid, target / sc) {
            let mut out = MBox { w: 0.0, h: len * sc, d: 0.0, ..Default::default() };
            for (g, y0) in parts {
                let pb = self.glyph_box(font, g, sc);
                out.place(&pb, 0.0, y0 * sc + pb.d);
                out.w = out.w.max(pb.w);
            }
            return Ok(out);
        }
        let lv = self.f.largest_variant(gid, true);
        let mut b = self.glyph_box(font, lv, sc);
        let total = b.h + b.d;
        if total > 0.0 {
            let sy = target / total;
            for it in &mut b.items {
                if let Kind::Glyph { sy: s, .. } = &mut it.kind {
                    *s = sy;
                }
            }
            b.h *= sy;
            b.d *= sy;
        }
        Ok(b)
    }

    /// 横向可伸缩字形（用于 `\xrightarrow`、`\overbrace`、`\underbrace`、`\overrightarrow`）。
    fn stretchy_horiz(&self, c: char, target: f64, style: Style) -> Result<MBox> {
        Ok(self.stretchy_horiz_raw(c, target, style)?.of(c))
    }

    fn stretchy_horiz_raw(&self, c: char, target: f64, style: Style) -> Result<MBox> {
        let sc = self.sc(style);
        let (font, gid) = self.f.lookup(c).ok_or_else(|| format!("字体里没有字符 {c}"))?;
        if font != FontId::Math {
            return Ok(self.glyph_box(font, gid, sc));
        }
        let base = self.glyph_box(font, gid, sc);
        if base.w >= target {
            return Ok(base);
        }
        if let Some(v) = self.f.variant(gid, target / sc, false) {
            return Ok(self.glyph_box(font, v, sc));
        }
        if let Some((parts, len)) = self.f.assemble_horiz(gid, target / sc) {
            let mut out = MBox { w: len * sc, h: f64::NEG_INFINITY, d: f64::NEG_INFINITY, ..Default::default() };
            for (g, x0) in parts {
                let pb = self.glyph_box(font, g, sc);
                out.place(&pb, x0 * sc, 0.0);
                out.h = out.h.max(pb.h);
                out.d = out.d.max(pb.d);
            }
            if !out.h.is_finite() {
                out.h = 0.0;
            }
            if !out.d.is_finite() {
                out.d = 0.0;
            }
            return Ok(out);
        }
        let lv = self.f.largest_variant(gid, false);
        let mut b = self.glyph_box(font, lv, sc);
        if b.w > 0.0 {
            let sx = target / b.w;
            for it in &mut b.items {
                if let Kind::Glyph { sx: s, .. } = &mut it.kind {
                    *s = sx;
                }
            }
            b.w = target;
        }
        Ok(b)
    }

    fn big_delim(&self, ch: char, em: f64, style: Style) -> Result<MBox> {
        let sc = self.sc(style);
        let axis = self.f.c(|c| c.axis_height()) * sc;
        let mut g = self.stretchy(ch, em * sc, style)?;
        let shift = (g.h - g.d) / 2.0 - axis;
        g.shift_y(-shift);
        Ok(g)
    }

    /// 定界符包住内容，按轴居中（TeX：至少覆盖 90.1%，最多短 0.5em）。
    fn wrap_delims(&self, body: MBox, left: Option<char>, right: Option<char>, style: Style) -> Result<MBox> {
        let sc = self.sc(style);
        let axis = self.f.c(|c| c.axis_height()) * sc;
        let half = (body.h - axis).max(body.d + axis);
        let target = (2.0 * half * 0.901).max(2.0 * half - 0.5 * sc).max(self.f.cu(|c| c.delimited_sub_formula_min_height()) * sc);
        let mut out = MBox::default();
        let put = |out: &mut MBox, d: Option<char>| -> Result<()> {
            match d {
                None => out.w += 0.12 * sc,
                Some(c) => {
                    let mut g = self.stretchy(c, target, style)?;
                    let shift = (g.h - g.d) / 2.0 - axis;
                    g.shift_y(-shift);
                    out.place(&g, out.w, 0.0);
                    out.w += g.w;
                    out.h = out.h.max(g.h);
                    out.d = out.d.max(g.d);
                }
            }
            Ok(())
        };
        put(&mut out, left)?;
        out.place(&body, out.w, 0.0);
        out.w += body.w;
        out.h = out.h.max(body.h);
        out.d = out.d.max(body.d);
        put(&mut out, right)?;
        Ok(out)
    }

    fn sqrt(&self, index: Option<&[Node]>, body: &[Node], style: Style) -> Result<MBox> {
        let f = self.f;
        let sc = self.sc(style);
        let b = self.list(body, style, true)?;
        let t = f.c(|c| c.radical_rule_thickness()) * sc;
        let mut gap = if style == Style::D { f.c(|c| c.radical_display_style_vertical_gap()) } else { f.c(|c| c.radical_vertical_gap()) } * sc;
        let target = b.h + b.d + gap + t;
        let mut r = self.stretchy('√', target, style)?;
        let rh = r.h + r.d;
        if rh > target {
            gap += (rh - target) / 2.0;
        }
        let top = b.h + gap + t;
        r.shift_y(top - r.h);
        let extra = f.c(|c| c.radical_extra_ascender()) * sc;
        // 根指数
        let mut lead = 0.0;
        let mut idx_box = None;
        if let Some(ix) = index {
            let ib = self.list(ix, Style::SS, false)?;
            let before = f.c(|c| c.radical_kern_before_degree()) * sc;
            let after = f.c(|c| c.radical_kern_after_degree()) * sc;
            let raise = f.constants().map(|c| c.radical_degree_bottom_raise_percent() as f64 / 100.0).unwrap_or(0.6);
            let bottom = -r.d;
            let iy = bottom + raise * (r.h + r.d) + ib.d;
            lead = (before + ib.w + after).max(0.0);
            idx_box = Some((ib, before, iy));
        }
        let mut out = MBox { w: lead + r.w + b.w, h: (top + extra).max(r.h), d: b.d.max(r.d), ..Default::default() };
        if let Some((ib, before, iy)) = idx_box {
            out.h = out.h.max(iy + ib.h);
            out.d = out.d.max(ib.d - iy);
            out.place(&ib, before, iy);
        }
        out.place(&r, lead, 0.0);
        out.items.push(MBox::rule(lead + r.w, top - t, b.w, t));
        out.place(&b, lead + r.w, 0.0);
        Ok(out)
    }

    fn big_op(&self, c: char, style: Style) -> Result<MBox> {
        let sc = self.sc(style);
        let (font, gid) = self.f.lookup(c).ok_or_else(|| format!("字体里没有字符 {c}"))?;
        let g = if style == Style::D && font == FontId::Math {
            let mut min = self.f.cu(|c| c.display_operator_min_height());
            // 积分号：Cambria Math 的陈列最小高度只有约 1.2em，TeX/原实现的陈列积分约 2.2em，按后者取，外观才接近原实现
            if matches!(c, '∫' | '∬' | '∭' | '∮') {
                min = min.max(2.0);
            }
            self.f.variant(gid, min, true).unwrap_or_else(|| self.f.largest_variant(gid, true))
        } else {
            gid
        };
        let mut b = self.glyph_box(font, g, sc).of(c);
        let axis = self.f.c(|c| c.axis_height()) * sc;
        let shift = (b.h - b.d) / 2.0 - axis;
        b.shift_y(-shift);
        Ok(b)
    }

    fn scripts(&self, base: &Node, sup: Option<&[Node]>, sub: Option<&[Node]>, style: Style, cramped: bool) -> Result<(Class, MBox)> {
        let f = self.f;
        let sc = self.sc(style);
        let (class, b) = self.atom(base, style, cramped)?;
        let ss = script_style(style);
        let sup_b = sup.map(|v| self.list(v, ss, cramped)).transpose()?;
        let sub_b = sub.map(|v| self.list(v, ss, true)).transpose()?;
        let is_brace = matches!(base, Node::OverUnderBrace { .. });
        let limits = is_brace || (matches!(base, Node::BigOp { limits: true, .. } | Node::OpName { limits: true, .. }) && style == Style::D);
        let is_op = matches!(base, Node::BigOp { .. } | Node::OpName { .. });
        let is_char = matches!(base, Node::Char { .. });

        if limits {
            let w = b.w.max(sup_b.as_ref().map_or(0.0, |x| x.w)).max(sub_b.as_ref().map_or(0.0, |x| x.w));
            let mut out = MBox { w, h: b.h, d: b.d, ..Default::default() };
            out.place(&b, (w - b.w) / 2.0, 0.0);
            if let Some(s) = &sup_b {
                let rise = (f.c(|c| c.upper_limit_gap_min()) * sc + s.d).max(if is_brace { 0.1 * sc + s.d } else { f.c(|c| c.upper_limit_baseline_rise_min()) * sc });
                let y = b.h + rise;
                out.place(s, (w - s.w) / 2.0 + b.italic / 2.0, y);
                out.h = y + s.h;
            }
            if let Some(s) = &sub_b {
                let drop = (f.c(|c| c.lower_limit_gap_min()) * sc + s.h).max(if is_brace { 0.1 * sc + s.h } else { f.c(|c| c.lower_limit_baseline_drop_min()) * sc });
                let y = -(b.d + drop);
                out.place(s, (w - s.w) / 2.0 - b.italic / 2.0, y);
                out.d = -y + s.d;
            }
            return Ok((if is_brace { Class::Ord } else { class }, out));
        }

        let mut u = if cramped { f.c(|c| c.superscript_shift_up_cramped()) } else { f.c(|c| c.superscript_shift_up()) } * sc;
        let mut v = f.c(|c| c.subscript_shift_down()) * sc;
        if !is_char {
            u = u.max(b.h - f.c(|c| c.superscript_baseline_drop_max()) * sc);
            v = v.max(b.d + f.c(|c| c.subscript_baseline_drop_min()) * sc);
        }
        if let Some(s) = &sup_b {
            u = u.max(f.c(|c| c.superscript_bottom_min()) * sc + s.d);
        }
        if let Some(s) = &sub_b {
            v = v.max(s.h - f.c(|c| c.subscript_top_max()) * sc);
        }
        if let (Some(p), Some(q)) = (&sup_b, &sub_b) {
            let gap = (u - p.d) - (q.h - v);
            let min = f.c(|c| c.sub_superscript_gap_min()) * sc;
            if gap < min {
                v += min - gap;
                let lim = f.c(|c| c.superscript_bottom_max_with_subscript()) * sc;
                let diff = lim - (u - p.d);
                if diff > 0.0 {
                    u += diff;
                    v -= diff;
                }
            }
        }
        let after = f.c(|c| c.space_after_script()) * sc;
        let mut out = MBox { w: b.w, h: b.h, d: b.d, ..Default::default() };
        out.place(&b, 0.0, 0.0);
        let mut right: f64 = b.w;
        if let Some(s) = &sup_b {
            let x = if is_op { b.w } else { b.w + b.italic };
            out.place(s, x, u);
            out.h = out.h.max(u + s.h);
            right = right.max(x + s.w);
        }
        if let Some(s) = &sub_b {
            let x = if is_op { b.w - b.italic } else { b.w };
            out.place(s, x, -v);
            out.d = out.d.max(v + s.d);
            right = right.max(x + s.w);
        }
        out.w = right + after;
        Ok((class, out))
    }

    fn accent(&self, kind: &Accent, body: &[Node], style: Style) -> Result<MBox> {
        let f = self.f;
        let sc = self.sc(style);
        let b = self.list(body, style, true)?;
        let mut out = MBox { w: b.w, h: b.h, d: b.d, italic: b.italic, ..Default::default() };
        out.place(&b, 0.0, 0.0);
        match kind {
            Accent::Overline => {
                let gap = f.c(|c| c.overbar_vertical_gap()) * sc;
                let t = f.c(|c| c.overbar_rule_thickness()) * sc;
                let extra = f.c(|c| c.overbar_extra_ascender()) * sc;
                out.items.push(MBox::rule(0.0, b.h + gap, b.w, t));
                out.h = b.h + gap + t + extra;
            }
            Accent::Underline => {
                let gap = f.c(|c| c.underbar_vertical_gap()) * sc;
                let t = f.c(|c| c.underbar_rule_thickness()) * sc;
                let extra = f.c(|c| c.underbar_extra_descender()) * sc;
                out.items.push(MBox::rule(0.0, -(b.d + gap + t), b.w, t));
                out.d = b.d + gap + t + extra;
            }
            Accent::OverArrow(ch) => {
                let arr = self.stretchy_horiz(*ch, b.w.max(0.5 * sc), style)?;
                let gap = 0.08 * sc;
                let w = b.w.max(arr.w);
                let mut res = MBox { w, h: b.h, d: b.d, italic: b.italic, ..Default::default() };
                res.place(&b, (w - b.w) / 2.0, 0.0);
                let y = b.h + gap + arr.d;
                res.place(&arr, (w - arr.w) / 2.0, y);
                res.h = y + arr.h;
                return Ok(res);
            }
            Accent::Glyph(c, wide) => {
                let (font, mut gid) = f.lookup(*c).ok_or_else(|| format!("字体里没有重音 {c}"))?;
                if *wide && font == FontId::Math {
                    if let Some(v) = f.variant(gid, b.w / sc, false) {
                        gid = v;
                    }
                }
                let a = self.glyph_box(font, gid, sc).of(*c);
                let acc_attach = f.top_accent(font, gid) * sc;
                let base_attach = match body {
                    [Node::Char { c: bc, .. }] => f.lookup(*bc).map(|(bf, bg)| f.top_accent(bf, bg) * sc).unwrap_or(b.w / 2.0),
                    _ => b.w / 2.0,
                };
                let abh = f.c(|c| c.accent_base_height()) * sc;
                let y = (b.h - abh).max(0.0);
                out.place(&a, base_attach - acc_attach, y);
                out.h = out.h.max(y + a.h);
            }
        }
        Ok(out)
    }

    fn xarrow(&self, arrow: char, sub: Option<&[Node]>, sup: &[Node], style: Style) -> Result<MBox> {
        let sc = self.sc(style);
        let ss = script_style(style);
        let sup_b = self.list(sup, ss, false)?;
        let sub_b = sub.map(|v| self.list(v, ss, true)).transpose()?;
        let label_w = sup_b.w.max(sub_b.as_ref().map_or(0.0, |s| s.w));
        let target_w = (label_w + 0.6 * sc).max(1.2 * sc);
        let mut arr = self.stretchy_horiz(arrow, target_w, style)?;
        let axis = self.f.c(|c| c.axis_height()) * sc;
        let shift = (arr.h - arr.d) / 2.0 - axis;
        arr.shift_y(-shift);

        let w = arr.w.max(target_w);
        let mut out = MBox { w, h: arr.h, d: arr.d, ..Default::default() };
        out.place(&arr, (w - arr.w) / 2.0, 0.0);
        if sup_b.w > 0.0 || !sup_b.items.is_empty() {
            let y = arr.h + 0.1 * sc + sup_b.d;
            out.place(&sup_b, (w - sup_b.w) / 2.0, y);
            out.h = out.h.max(y + sup_b.h);
        }
        if let Some(sb) = sub_b {
            if sb.w > 0.0 || !sb.items.is_empty() {
                let y = -(arr.d + 0.1 * sc + sb.h);
                out.place(&sb, (w - sb.w) / 2.0, y);
                out.d = out.d.max(-y + sb.d);
            }
        }
        Ok(out)
    }

    fn over_under_brace(&self, over: bool, body: &[Node], style: Style, cramped: bool) -> Result<MBox> {
        let sc = self.sc(style);
        let b = self.list(body, style, cramped)?;
        let brace_ch = if over { '⏞' } else { '⏟' };
        let br = self.stretchy_horiz(brace_ch, b.w.max(0.6 * sc), style)?;
        let w = b.w.max(br.w);
        let gap = 0.08 * sc;
        let mut out = MBox { w, h: b.h, d: b.d, ..Default::default() };
        out.place(&b, (w - b.w) / 2.0, 0.0);
        if over {
            let y = b.h + gap + br.d;
            out.place(&br, (w - br.w) / 2.0, y);
            out.h = y + br.h;
        } else {
            let y = -(b.d + gap + br.h);
            out.place(&br, (w - br.w) / 2.0, y);
            out.d = -y + br.d;
        }
        Ok(out)
    }

    fn over_under(&self, over: bool, label: &[Node], base: &[Node], style: Style, cramped: bool) -> Result<MBox> {
        let sc = self.sc(style);
        let b = self.list(base, style, cramped)?;
        let lb = self.list(label, script_style(style), !over)?;
        let w = b.w.max(lb.w);
        let gap = 0.1 * sc;
        let mut out = MBox { w, h: b.h, d: b.d, ..Default::default() };
        out.place(&b, (w - b.w) / 2.0, 0.0);
        if over {
            let y = b.h + gap + lb.d;
            out.place(&lb, (w - lb.w) / 2.0, y);
            out.h = y + lb.h;
        } else {
            let y = -(b.d + gap + lb.h);
            out.place(&lb, (w - lb.w) / 2.0, y);
            out.d = -y + lb.d;
        }
        Ok(out)
    }

    fn substack(&self, rows: &[Vec<Node>], style: Style) -> Result<MBox> {
        let rs = script_style(style);
        let sc = self.sc(rs);
        let boxes: Vec<MBox> = rows.iter().map(|r| self.list(r, rs, false)).collect::<Result<_>>()?;
        let w = boxes.iter().map(|b| b.w).fold(0.0, f64::max);
        let gap = 0.2 * sc;
        let mut out = MBox { w, ..Default::default() };
        let mut y = 0.0;
        for (i, b) in boxes.iter().enumerate() {
            if i == 0 {
                y -= b.h;
            } else {
                y -= b.h + gap;
            }
            out.place(b, (w - b.w) / 2.0, y);
            y -= b.d;
        }
        let total_h = -y;
        let axis = self.f.c(|c| c.axis_height()) * sc;
        let shift = axis + total_h / 2.0;
        out.shift_y(shift);
        out.h = shift;
        out.d = total_h - shift;
        Ok(out)
    }

    fn boxed(&self, body: &[Node], style: Style, cramped: bool) -> Result<MBox> {
        let sc = self.sc(style);
        let b = self.list(body, style, cramped)?;
        let pad = 0.18 * sc;
        let t = self.f.c(|c| c.fraction_rule_thickness()).max(0.04) * sc;
        let w = b.w + 2.0 * (pad + t);
        let h = b.h + pad + t;
        let d = b.d + pad + t;
        let mut out = MBox { w, h, d, ..Default::default() };
        out.place(&b, pad + t, 0.0);
        out.items.push(MBox::rule(0.0, h - t, w, t));
        out.items.push(MBox::rule(0.0, -d, w, t));
        out.items.push(MBox::rule(0.0, -d, t, h + d));
        out.items.push(MBox::rule(w - t, -d, t, h + d));
        Ok(out)
    }

    fn cancel(&self, kind: CancelKind, body: &[Node], style: Style, cramped: bool) -> Result<MBox> {
        let sc = self.sc(style);
        let b = self.list(body, style, cramped)?;
        let pad = 0.06 * sc;
        let mut out = MBox { w: b.w + 2.0 * pad, h: b.h + pad, d: b.d + pad, ..Default::default() };
        out.place(&b, pad, 0.0);
        let (x0, y0, x1, y1) = (0.0, -out.d, out.w, out.h);
        match kind {
            CancelKind::Forward => out.items.push(MBox::line(x0, y0, x1, y1)),
            CancelKind::Backward => out.items.push(MBox::line(x0, y1, x1, y0)),
            CancelKind::Cross => {
                out.items.push(MBox::line(x0, y0, x1, y1));
                out.items.push(MBox::line(x0, y1, x1, y0));
            }
        }
        Ok(out)
    }

    fn matrix(&self, rows: &[Vec<Vec<Node>>], array: bool, gaps: &[f64], lines: &crate::parse::Columns, style: Style) -> Result<MBox> {
        let cs = match style {
            Style::D | Style::T if lines.display => Style::D,
            Style::D => Style::T,
            s => s,
        };
        let sc = self.sc(style);
        let cells: Vec<Vec<MBox>> = rows.iter().map(|r| r.iter().map(|c| self.list(c, cs, false)).collect::<Result<Vec<_>>>()).collect::<Result<_>>()?;
        let ncol = cells.iter().map(Vec::len).max().unwrap_or(0);
        let mut colw = vec![0.0f64; ncol];
        for r in &cells {
            for (j, c) in r.iter().enumerate() {
                colw[j] = colw[j].max(c.w);
            }
        }
        // 支柱：行距 1.2em 的 70% / 30%
        let (sh, sd) = (0.84 * sc, 0.36 * sc);
        // 第 `j` 列前面空多少：`aligned` 只在一对和一对之间留
        let sep = |j: usize| if lines.pairs && j % 2 == 1 { 0.0 } else { sc };
        let left = |n: usize| (1..n).map(sep).sum::<f64>();
        let jot = if lines.display { 0.3 * sc } else { 0.0 };
        let outer = if array { 0.5 * sc } else { 0.0 };
        let total_w = outer * 2.0 + colw.iter().sum::<f64>() + left(ncol);
        let mut out = MBox { w: total_w, ..Default::default() };
        let mut y = 0.0;
        // 每一行的上边在哪；最后再加一条底边
        let mut tops = Vec::new();
        for (ri, r) in cells.iter().enumerate() {
            tops.push(y);
            if ri > 0 {
                // 上一行后面 `\\[2mm]` 写的额外行距
                y -= gaps.get(ri - 1).copied().unwrap_or(0.0) * sc + jot;
            }
            let h = r.iter().map(|c| c.h).fold(sh, f64::max);
            let d = r.iter().map(|c| c.d).fold(sd, f64::max);
            y -= h;
            let mut x = outer;
            for (j, c) in r.iter().enumerate() {
                let a = lines.align.get(j).copied().unwrap_or('c');
                let dx = match a {
                    'l' => 0.0,
                    'r' => colw[j] - c.w,
                    _ => (colw[j] - c.w) / 2.0,
                };
                out.place(c, x + dx, y);
                x += colw[j] + sep(j + 1);
            }
            y -= d;
        }
        tops.push(y);
        let t = self.f.c(|c| c.fraction_rule_thickness()) * sc;
        for &j in &lines.cols {
            // 列中间的线画在两列的空当正中，两头的贴着边
            let x = if j == 0 { 0.0 } else if j >= ncol { total_w - t } else { outer + colw[..j].iter().sum::<f64>() + left(j) + sep(j) / 2.0 - t / 2.0 };
            out.items.push(MBox::rule(x, y, t, -y));
        }
        for &i in &lines.rows {
            let at = tops[i.min(tops.len() - 1)];
            out.items.push(MBox::rule(0.0, at - t / 2.0, total_w, t));
        }
        // 整体按轴居中
        let axis = self.f.c(|c| c.axis_height()) * sc;
        let total_h = -y;
        let shift = axis + total_h / 2.0;
        for it in &mut out.items {
            it.y += shift;
        }
        out.h = shift;
        out.d = total_h - shift;
        Ok(out)
    }
}
