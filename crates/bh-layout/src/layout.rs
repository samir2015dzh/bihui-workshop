//! 排版核心，逐行（表格页、文字页、笔记页共用的横排部分）。
//!
//! 所有长度在 96 dpi 像素里算（`mm2px`）；浮点运算顺序、随机数消耗的时机和次数都和 标准 一致，
//! 否则带随机的排版（多字体轮换、首字位移、Y 向抖动、随机缩放旋转）就对不上。

use std::collections::HashMap;

use bh_config::model::{FontsSetData, LineAlign, PageInfo, WordContentFormat};
use bh_gcode::Path;

use crate::fontlib::FontLib;
use crate::geom::{self, Rect};
use crate::jchar::{is_letter_or_digit, is_space_char, java_trim_is_empty};
use crate::rng::Rngs;

/// 不放到行首的标点。
const NO_LINE_START: &str = ",，;；.。!！?？>》}}]】)）、……”°%：:\n";

/// 排版环境：字体库、随机源、排版参数、dpi。
pub struct Ctx<'a> {
    pub fonts: &'a mut FontLib,
    pub rng: &'a mut Rngs,
    pub fs: &'a FontsSetData,
    pub dpi: i32,
}

impl Ctx<'_> {
    /// `Settings.mm2px`：`v * 0.03937008F * dpi`。
    pub fn mm2px(&self, v: f32) -> f32 {
        v * 0.039_370_08_f32 * self.dpi.max(1) as f32
    }

    /// `Settings.px2mm`：`v / dpi * 25.4F`。
    pub fn px2mm(&self, v: f32) -> f32 {
        v / self.dpi.max(1) as f32 * 25.4_f32
    }

    /// `g.a.a(float[])`：上下限相等直接返回（不抽随机数），否则在两者之间取随机值；数组不足 2 项时安全回退。
    pub(crate) fn rand_range(&mut self, r: &Option<Vec<f32>>) -> f32 {
        let (mut lo, mut hi) = match r.as_deref() {
            Some(&[a, b, ..]) => (a, b),
            Some(&[a]) => return a,
            _ => return 1.0,
        };
        if lo == hi {
            return lo;
        }
        if lo > hi {
            std::mem::swap(&mut lo, &mut hi);
        }
        self.rng.jb.float_range(lo, hi)
    }

    pub(crate) fn is_special(&self, c: u16) -> bool {
        self.fs.chars.as_deref().is_some_and(|s| s.encode_utf16().any(|x| x == c))
    }
}

pub(crate) fn in_set(c: u16, set: &str) -> bool {
    set.encode_utf16().any(|x| x == c)
}

/// 一次排版里的字体状态（静态字段 `a`、`b`、`c`、`k`，每次排版开头由 `a(PageInfo)` 重置）。
#[derive(Debug, Clone)]
pub(crate) struct FontPick {
    /// 加载成功的字体（按 `fontPath` 顺序；有出现比例时按比例升序稳定排序）。
    list: Vec<usize>,
    /// 出现比例（按字体 id，同一字体出现两次时后一个为准）；`None` 时走 `Math.random`。
    chance: Option<HashMap<usize, i32>>,
    /// `Math.random` 方式下每个字上次用的字体。
    memo: HashMap<u16, usize>,
}

impl FontPick {
    pub(crate) fn new(ctx: &mut Ctx, pi: &PageInfo) -> FontPick {
        let mut list = Vec::new();
        for name in pi.font_path.iter().flatten() {
            if let Some(id) = ctx.fonts.load(name) {
                list.push(id);
            }
        }
        let chance = pi.font_chance.as_ref().map(|fc| {
            let mut m = HashMap::new();
            for (i, &id) in list.iter().enumerate() {
                // k.put(a.get(i), fontChance[i])，下标按加载成功的列表算
                m.insert(id, fc.get(i).copied().unwrap_or(0));
            }
            m
        });
        if let Some(m) = &chance {
            list.sort_by_key(|id| m[id]);
        }
        FontPick { list, chance, memo: HashMap::new() }
    }

    /// 。
    pub(crate) fn pick(&mut self, ctx: &mut Ctx, ch: u16) -> Option<usize> {
        if self.list.is_empty() {
            return None;
        }
        match &self.chance {
            None => {
                // b(char)：Math.random 抽，避开上次给这个字用的字体，抽到没这个字的就再抽
                let prev = self.memo.get(&ch).copied();
                let mut pool = self.list.clone();
                let mut f;
                loop {
                    let i = (ctx.rng.math.next_double() * pool.len() as f64) as usize;
                    f = pool.remove(i);
                    if !((Some(f) == prev || !ctx.fonts.font(f).has(ch)) && !pool.is_empty()) {
                        break;
                    }
                }
                if !ctx.fonts.font(f).has(ch) {
                    if let Some(&g) = self.list.iter().find(|&&g| ctx.fonts.font(g).has(ch)) {
                        f = g;
                    }
                }
                self.memo.insert(ch, f);
                Some(f)
            }
            Some(chance) => {
                // c(char)：按比例加权，j.b 随机数
                let mut pool = self.list.clone();
                loop {
                    let max = pool.iter().map(|id| chance[id]).fold(0, |m, c| if c > m { c } else { m });
                    let th = if max != 0 { ctx.rng.jb.int_range(1, max) } else { 0 };
                    let cand: Vec<usize> = pool.iter().copied().filter(|id| chance[id] >= th).collect();
                    let chosen = if cand.is_empty() { None } else { Some(cand[ctx.rng.jb.int_range(0, cand.len() as i32 - 1) as usize]) };
                    if let Some(c) = chosen {
                        if let Some(pos) = pool.iter().position(|&x| x == c) {
                            pool.remove(pos);
                        }
                    }
                    // chosen 为 null 时这里会空指针；比例都是正数时不会发生
                    let c = chosen?;
                    if ctx.fonts.font(c).has(ch) || pool.is_empty() {
                        return Some(c);
                    }
                }
            }
        }
    }
}

/// 段落缩进。`all=false` 时第一段不缩进；每段前加 `gp_num` 个 tab，每段后加换行。
pub fn indent_paragraphs(text: &str, gp_num: i32, all: bool) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    if java_trim_is_empty(&units) {
        return String::new();
    }
    // 标准 String.split("\n")：去掉末尾的空串
    let mut parts: Vec<&str> = text.split('\n').collect();
    while parts.len() > 1 && parts.last() == Some(&"") {
        parts.pop();
    }
    let mut out = String::new();
    let mut start = 0;
    if !all {
        out.push_str(parts[0]);
        out.push('\n');
        start = 1;
    }
    for p in &parts[start..] {
        for _ in 0..gp_num.max(0) {
            out.push('\t');
        }
        out.push_str(p);
        out.push('\n');
    }
    out
}

/// 跳过换行（）。
fn skip_newlines(text: &[u16], from: usize) -> usize {
    (from..text.len()).find(|&i| text[i] != '\r' as u16 && text[i] != '\n' as u16).unwrap_or(from)
}

/// 连字符 / 撇号前后都是 ASCII 字母数字时算词的一部分。
fn word_joiner(text: &[u16], i: usize) -> bool {
    if i == 0 || i + 1 >= text.len() {
        return false;
    }
    let c = text[i];
    if c != '-' as u16 && c != '\'' as u16 && c != '’' as u16 {
        return false;
    }
    let (a, b) = (text[i - 1], text[i + 1]);
    a < 128 && is_letter_or_digit(a) && b < 128 && is_letter_or_digit(b)
}

/// 首行缩进量（）：先把首行单独排一遍（消耗随机数），再按对齐方式算。
pub fn first_line_offset(ctx: &mut Ctx, pi: &PageInfo, text: &str, fmt: &WordContentFormat) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let first: String = text.split('\n').next().unwrap_or("").to_string();
    let mut pi0 = pi.clone();
    pi0.left_gap = 0.0;
    pi0.top_gap = 0.0;
    pi0.right_gap = 0.0;
    pi0.bottom_gap = 0.0;
    let mut glyphs = Vec::new();
    layout(ctx, &first, &pi0, &mut glyphs, 0.0);
    let q = geom::bounds_all(&glyphs);
    let avail = ctx.mm2px(pi.page_width - pi.left_gap - pi.right_gap);
    let used = q.width() + q.a.max(0.0) + ctx.mm2px(pi.space);
    match fmt.first_line_align.unwrap_or(LineAlign::Left) {
        LineAlign::Left => 0.0,
        LineAlign::Right => avail - used - 1.0,
        LineAlign::Center => (avail - used) / 2.0,
        LineAlign::Tab => {
            let ind: Vec<u16> = indent_paragraphs(&first, fmt.gp_num, true).encode_utf16().collect();
            if ind.is_empty() {
                return 0.0;
            }
            // 跳过开头的空格和 tab，取到第一个实字（含）为止
            let mut k = 0;
            while k < ind.len() {
                let c = ind[k];
                k += 1;
                if c == ' ' as u16 {
                    continue;
                }
                if c != '\t' as u16 {
                    break;
                }
            }
            let end = (k + 1).min(ind.len());
            glyphs.clear();
            layout_utf16(ctx, &ind[..end], &pi0, &mut glyphs, 0.0);
            geom::bounds_all(&glyphs).a - q.a
        }
    }
}

/// 排版（）：字形路径放进 `out`，返回排到的字符下标（行数用完时是截断处）。
/// 行数算出来不大于 0 时返回 -1。
pub fn layout(ctx: &mut Ctx, text: &str, pi: &PageInfo, out: &mut Vec<Path>, offset: f32) -> i32 {
    let t: Vec<u16> = text.encode_utf16().collect();
    layout_utf16(ctx, &t, pi, out, offset)
}

pub(crate) fn layout_utf16(ctx: &mut Ctx, t: &[u16], pi: &PageInfo, out: &mut Vec<Path>, offset: f32) -> i32 {
    let mut fonts = FontPick::new(ctx, pi);
    let fs = ctx.fs;
    let left = ctx.mm2px(pi.left_gap);
    let top = ctx.mm2px(pi.top_gap);
    let right = ctx.mm2px(pi.right_gap);
    let page_w = ctx.mm2px(pi.page_width);
    let mut lg = ctx.mm2px(pi.line_gap);
    let sp = ctx.mm2px(pi.space);
    let fsz = pi.font_size;
    let page_h = ctx.mm2px(pi.page_height);
    let bottom = ctx.mm2px(pi.bottom_gap);
    let mut lgo = ctx.mm2px(pi.line_gap_offset);
    let mut line_num = pi.line_num;
    if line_num == 0 {
        let step = lg + lgo;
        if !step.is_finite() || step <= 0.0 || page_h <= top + bottom {
            return -1;
        }
        line_num = java_round((page_h - top - bottom) / step);
    } else {
        lg = (page_h - top - bottom) / line_num as f32;
        lgo = 0.0;
    }
    if line_num <= 0 || !lg.is_finite() || lg <= 0.0 || page_w <= left + right {
        return -1;
    }

    let mut x = left + offset;
    let mut y = top;
    let limit = page_w - right;
    let mut idx: usize = 0;
    let mut lines = 0;
    let mut bnd: usize = 0; // var60：最近一个词首
    let mut hyph: usize = 0; // var62：当前词里最后一个连字符之后
    let mut line_start: usize = 0;
    let mut size_after = vec![0usize; t.len() + 1];
    let space_w = lg * (fsz * 0.3_f32 / 100.0_f32);

    while idx < t.len() {
        let mut glyph: Option<Path> = None;
        let mut dx = 0.0f32;
        let mut skip_advance = false;
        let ch = t[idx];
        if ch == '\n' as u16 {
            line_start = idx + 1;
            hyph = 0;
            size_after[idx + 1] = out.len();
            y += lg + lgo;
            x = left + ctx.rng.jb.times(fs.random_first_pos);
            lines += 1;
            if lines == line_num {
                idx = skip_newlines(t, idx);
                break;
            }
        } else {
            let adv = if ch == '\t' as u16 {
                space_w + ctx.mm2px(fs.tab_width_add)
            } else {
                let mut got: Option<f32> = None;
                if !is_space_char(ch) {
                    if let Some(fid) = fonts.pick(ctx, ch) {
                        let d = ctx.fonts.font(fid).size as f32;
                        let rfs = ctx.rand_range(&fs.random_font_size);
                        let s = lg / d * rfs * (fsz / 100.0_f32);
                        if let Some(mut p) = ctx.fonts.font(fid).glyph_path(ch) {
                            let sx = s * ctx.rand_range(&fs.random_x_scale);
                            let sy = s * ctx.rand_range(&fs.random_y_scale);
                            geom::scale(&mut p, sx, sy);
                            let rot = ctx.rand_range(&fs.random_rotate);
                            geom::rotate_about(&mut p, rot, 0.0, 0.0);
                            let q: Rect = geom::bounds(&p);
                            let a = if q.width().is_nan() {
                                space_w
                            } else {
                                if q.a < 0.0 {
                                    dx = -q.a;
                                }
                                let mut a = q.width() + q.a.max(0.0);
                                if ctx.is_special(ch) {
                                    dx += ctx.mm2px(fs.width_add);
                                    a += dx;
                                }
                                a
                            };
                            glyph = Some(p);
                            got = Some(a);
                        }
                    }
                }
                match got {
                    Some(a) => a,
                    None => space_w + ctx.mm2px(fs.space_width_add),
                }
            };

            let punct = |c: u16| in_set(c, NO_LINE_START);
            if (!punct(ch) || idx > 0 && punct(t[idx - 1])) && x + adv > limit {
                if (is_letter_or_digit(ch) || word_joiner(t, idx))
                    && idx > bnd
                    && bnd > 0
                    && bnd - 1 > line_start
                    && bnd < t.len()
                    && t[bnd] < 128
                {
                    // 卡在英文单词中间：退回词首，整个词挪到下一行
                    out.truncate(size_after[bnd]);
                    idx = bnd - 1;
                    glyph = None;
                    skip_advance = true;
                    hyph = 0;
                } else if (is_letter_or_digit(ch) || word_joiner(t, idx)) && hyph > bnd && hyph > line_start + 1 && hyph <= idx {
                    // 超长词只能强制断：有连字符就断在连字符后
                    out.truncate(size_after[hyph]);
                    idx = hyph - 1;
                    glyph = None;
                    skip_advance = true;
                } else if is_space_char(ch) {
                    // 换行落在空格上：空格留在上一行
                    skip_advance = true;
                }
                x = left + ctx.rng.jb.times(fs.random_first_pos);
                y += lg + lgo;
                line_start = idx;
                lines += 1;
                if lines == line_num {
                    idx = skip_newlines(t, idx);
                    break;
                }
            }

            if let Some(mut p) = glyph {
                let gx = x + dx;
                let jitter = ctx.rng.jb.float_range(-fs.random_y, fs.random_y);
                let gy = y + lg / 4.0_f32 * 3.0_f32 * fs.base_line + jitter * lg;
                geom::translate(&mut p, gx, gy);
                geom::simplify(&mut p, fs.simple);
                out.push(p);
            }
            size_after[idx + 1] = out.len();
            if !skip_advance {
                x += adv + sp * ctx.rand_range(&fs.random_space);
            }
            if ch == '-' as u16 && word_joiner(t, idx) {
                hyph = idx + 1;
            }
            if !is_letter_or_digit(ch) && !word_joiner(t, idx) {
                bnd = idx + 1;
                hyph = 0;
            }
        }
        idx += 1;
    }
    idx as i32
}

/// `floor(x + 0.5)`，结果饱和到 int。
fn java_round(v: f32) -> i32 {
    if v.is_nan() {
        return 0;
    }
    (v + 0.5).floor() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paragraphs_like_java() {
        assert_eq!(indent_paragraphs("a\nb\n\n", 1, false), "a\n\tb\n");
        assert_eq!(indent_paragraphs("a\n\nb", 2, false), "a\n\t\t\n\t\tb\n");
        assert_eq!(indent_paragraphs("x", 1, true), "\tx\n");
        assert_eq!(indent_paragraphs("  \n ", 1, false), "");
    }
}
