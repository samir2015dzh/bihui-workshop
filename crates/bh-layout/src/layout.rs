//! 排版核心，逐行（表格页、文字页、笔记页共用的横排部分）。
//!
//! 所有长度在 96 dpi 像素里算（`mm2px`）；浮点运算顺序、随机数消耗的时机和次数都和 标准 一致，
//! 否则带随机的排版（多字体轮换、首字位移、Y 向抖动、随机缩放旋转）就对不上。

use std::collections::HashMap;

use bh_config::model::{FontsSetData, LineAlign, PageInfo, WordContentFormat};
use bh_gcode::{Path, Src, SrcKind};

use crate::fontlib::FontLib;
use crate::geom::{self, Rect};
use crate::jchar::{is_letter_or_digit, is_space_char, java_trim_is_empty};
use crate::morph::{self, Wave};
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

    /// 上下限相等直接返回（不抽随机数），否则在两者之间取随机值；数组不足 2 项时安全回退。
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
                // 原实现：k.put(a.get(i), fontChance[i])，下标按加载成功的列表算
                // 负的比例在加权抽签里永远抽不中，全是负数时整个字会丢；当 0 处理（和全 0 一样平均抽）
                m.insert(id, fc.get(i).copied().unwrap_or(0).max(0));
            }
            m
        });
        if let Some(m) = &chance {
            list.sort_by_key(|id| m[id]);
        }
        FontPick { list, chance, memo: HashMap::new() }
    }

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

/// 跳过换行。
///
/// 后面全是换行时返回 `text.len()`：否则文末换行正好落在页末时，下一页从这个换行开始排，
/// 多出一张什么都没有的空白页。
fn skip_newlines(text: &[u16], from: usize) -> usize {
    (from..text.len()).find(|&i| text[i] != '\r' as u16 && text[i] != '\n' as u16).unwrap_or(text.len())
}

/// 英文单词里的字：ASCII 和拉丁、希腊、西里尔字母数字。汉字、假名等不算，它们每个字之间都能断行。
///
/// 原实现用 `Character.isLetterOrDigit`，汉字也算字母，汉字和英文数字连成一个“词”，于是「，2025年全国…」
/// 整串挪到下一行、行尾留大段空白，或者「使用Python编程」里的英文被从中间拆开。
pub(crate) fn is_word_unit(c: u16) -> bool {
    c < 0x0530 && is_letter_or_digit(c)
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
    is_word_unit(a) && is_word_unit(b)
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
    let off = match fmt.first_line_align.unwrap_or(LineAlign::Left) {
        LineAlign::Left => 0.0,
        // 第一段超过一行时 used 是按整张纸宽（边距 0）排出来的，比可写宽度还宽，算出来是负数，
        // 第一行就从左边距外面开始写；下面统一夹到 [0, avail]
        LineAlign::Right => avail - used - 1.0,
        LineAlign::Center => (avail - used) / 2.0,
        LineAlign::Tab => {
            let ind: Vec<u16> = indent_paragraphs(&first, fmt.gp_num, true).encode_utf16().collect();
            if ind.is_empty() {
                return 0.0;
            }
            // 跳过开头的空白和 tab，取到第一个实字（含）为止。原实现只跳 ASCII 空格，正文用全角空格「　　」
            // 开头时取到的全是空白、排不出字形，包围盒是 NaN，整段的 x 跟着变 NaN，第一段全丢
            let mut k = 0;
            while k < ind.len() {
                let c = ind[k];
                k += 1;
                if is_space_char(c) {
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
    };
    // 首行一个字都排不出来（全是空白、字体里没有这些字）时包围盒是 NaN，不缩进
    if !off.is_finite() {
        return 0.0;
    }
    if avail.is_finite() && avail > 0.0 {
        off.clamp(0.0, avail)
    } else {
        off.max(0.0)
    }
}

/// 排版（）：字形路径放进 `out`，返回排到的字符下标（行数用完时是截断处）。
/// 行数算出来不大于 0 时返回 -1。
pub fn layout(ctx: &mut Ctx, text: &str, pi: &PageInfo, out: &mut Vec<Path>, offset: f32) -> i32 {
    let t: Vec<u16> = text.encode_utf16().collect();
    layout_utf16(ctx, &t, pi, out, offset)
}

/// 和 [`layout`] 一样排版，另外告诉调用方是不是装不下、后面有字被截掉了。
/// 截断处之后只剩空白和换行不算截断。返回 (排到的字符下标, 是否截断)。
pub fn layout_checked(ctx: &mut Ctx, text: &str, pi: &PageInfo, out: &mut Vec<Path>, offset: f32) -> (i32, bool) {
    let t: Vec<u16> = text.encode_utf16().collect();
    let used = layout_utf16(ctx, &t, pi, out, offset);
    (used, has_ink_after(&t, used))
}

/// `used` 之后还有没有要写的字（不是空白、换行）。`used` 是 -1（一行都排不下）时从头算。
pub(crate) fn has_ink_after(t: &[u16], used: i32) -> bool {
    let from = usize::try_from(used).unwrap_or(0).min(t.len());
    t[from..].iter().any(|&u| !(u == '\t' as u16 || u == '\r' as u16 || u == '\n' as u16 || is_space_char(u)))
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
    // 框宽是 NaN（元素缺 width）时 `page_w <= left + right` 是 false，查不出来，
    // 行尾界限也成了 NaN，`x + adv > limit` 永远不成立，整段排成一行冲出纸外；所以先查有限
    if line_num <= 0 || !lg.is_finite() || lg <= 0.0 || !page_w.is_finite() || !(left + right).is_finite() || page_w <= left + right {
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
    let mut wave = Wave::new(ctx, 0, lg, true);

    while idx < t.len() {
        let mut glyph: Option<Path> = None;
        let mut dx = 0.0f32;
        let mut skip_advance = false;
        let ch = t[idx];
        if ch == '\r' as u16 {
            // Windows 换行是 \r\n：\r 不占宽、不画、不抽随机数，换行交给后面的 \n。
            // 原实现把它当成一个没字形的字按空格宽排，行尾多出一个空格宽，可能因此多折一行
            size_after[idx + 1] = out.len();
            idx += 1;
            continue;
        }
        if ch == '\n' as u16 {
            line_start = idx + 1;
            hyph = 0;
            size_after[idx + 1] = out.len();
            y += lg + lgo;
            x = left + ctx.rng.jb.times(fs.random_first_pos);
            lines += 1;
            wave = Wave::new(ctx, lines, lg, true);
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
                            if fs.morph.is_some() {
                                let cur = ctx.fonts.font(fid).cursive();
                                morph::glyph(ctx, &mut p, d * s, char_kind(ch) == SrcKind::Text, cur, idx as i64);
                            }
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
                // 这次换行有没有把 idx 退到「已经留在本页的字」上（退回词首 / 连字符后，或换行落在空格上）
                let mut stepped_back = false;
                if (is_word_unit(ch) || word_joiner(t, idx))
                    && idx > bnd
                    && bnd > 0
                    && bnd - 1 > line_start
                    && bnd < t.len()
                    && is_word_unit(t[bnd])
                {
                    // 卡在英文单词中间：退回词首，整个词挪到下一行
                    out.truncate(size_after[bnd]);
                    idx = bnd - 1;
                    glyph = None;
                    skip_advance = true;
                    hyph = 0;
                    stepped_back = true;
                } else if (is_word_unit(ch) || word_joiner(t, idx)) && hyph > bnd && hyph > line_start + 1 && hyph <= idx {
                    // 超长词只能强制断：有连字符就断在连字符后
                    out.truncate(size_after[hyph]);
                    idx = hyph - 1;
                    glyph = None;
                    skip_advance = true;
                    stepped_back = true;
                } else if is_space_char(ch) {
                    // 换行落在空格上：空格留在上一行
                    skip_advance = true;
                    stepped_back = true;
                }
                x = left + ctx.rng.jb.times(fs.random_first_pos);
                y += lg + lgo;
                line_start = idx;
                lines += 1;
                wave = Wave::new(ctx, lines, lg, true);
                if lines == line_num {
                    // 退回去的那个字（词前的空格/标点、连字符、行尾空格）已经算在本页了：
                    // 本页的字形留着它（`size_after[bnd]` 含它），下一页再从它开始就会多写一遍或开头多个空格。
                    // 照没到页末时的走法（循环末尾 idx += 1）先跳过它。原实现没跳，这里有意不同
                    if stepped_back {
                        idx += 1;
                    }
                    idx = skip_newlines(t, idx);
                    break;
                }
            }

            if let Some(mut p) = glyph {
                let gx = x + dx;
                let jitter = ctx.rng.jb.float_range(-fs.random_y, fs.random_y);
                let gy = y + lg / 4.0_f32 * 3.0_f32 * fs.base_line + jitter * lg + wave.at(gx);
                geom::translate(&mut p, gx, gy);
                geom::simplify(&mut p, fs.simple);
                p.src = Src::new(char_kind(ch), idx);
                out.push(p);
            }
            size_after[idx + 1] = out.len();
            if !skip_advance {
                x += adv + sp * ctx.rand_range(&fs.random_space);
            }
            if ch == '-' as u16 && word_joiner(t, idx) {
                hyph = idx + 1;
            }
            // 不是英文单词里的字（含汉字）就记成词边界：汉字后面随时能断
            if !is_word_unit(ch) && !word_joiner(t, idx) {
                bnd = idx + 1;
                hyph = 0;
            }
        }
        idx += 1;
    }
    idx as i32
}

/// 字母、数字、汉字算文字，其余算标点符号。
pub(crate) fn char_kind(c: u16) -> SrcKind {
    match char::from_u32(c as u32) {
        Some(ch) if !ch.is_alphanumeric() => SrcKind::Punct,
        _ => SrcKind::Text,
    }
}

/// 原实现 `Math.round(float)`：`floor(x + 0.5)`，结果饱和到 int。
fn java_round(v: f32) -> i32 {
    if v.is_nan() {
        return 0;
    }
    (v + 0.5).floor() as i32
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn paragraphs_like_java() {
        assert_eq!(indent_paragraphs("a\nb\n\n", 1, false), "a\n\tb\n");
        assert_eq!(indent_paragraphs("a\n\nb", 2, false), "a\n\t\t\n\t\tb\n");
        assert_eq!(indent_paragraphs("x", 1, true), "\tx\n");
        assert_eq!(indent_paragraphs("  \n ", 1, false), "");
    }

    use crate::fontlib::FontLib;
    use crate::rng::Rngs;
    use bh_config::DefaultConfig;

    /// 方框字库下每个字正好 8mm 宽：行高 10mm、字宽 0.8 个字号、字距 0；四周无边距，宽 `w_mm`、`lines` 行。
    pub(crate) fn box_page(w_mm: f32, lines: i32) -> PageInfo {
        let mut pi = PageInfo::defaults(&DefaultConfig::default());
        pi.page_width = w_mm;
        pi.page_height = 10.0 * lines as f32;
        pi.line_num = lines;
        pi.font_size = 100.0;
        pi.space = 0.0;
        pi.font_path = Some(vec!["test.gfont".into()]);
        pi
    }

    /// 行高（像素）。
    fn lg() -> f32 {
        10.0 * 0.039_370_08 * 96.0
    }

    /// 字形所在行号（按字形底边，基线在行内 3/4 处）。
    fn row_of(p: &Path) -> i32 {
        (geom::bounds(p).d / lg()).floor() as i32
    }

    fn row_of_char(out: &[Path], ch: usize) -> i32 {
        row_of(out.iter().find(|p| p.src.ch as usize == ch).unwrap_or_else(|| panic!("第 {ch} 个字没排出来")))
    }

    fn with_ctx<R>(tag: &str, chars: &str, f: impl FnOnce(&mut Ctx) -> R) -> R {
        let dir = crate::testkit::font_dir(tag, chars);
        let mut fonts = FontLib::open(&dir).unwrap();
        let mut rng = Rngs::with_seed(7);
        let fs = FontsSetData::defaults(&DefaultConfig::default());
        let r = f(&mut Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi: 96 });
        let _ = std::fs::remove_dir_all(&dir);
        r
    }

    fn fmt(align: LineAlign, gp_num: i32) -> WordContentFormat {
        let mut f = WordContentFormat::defaults(&DefaultConfig::default());
        f.auto_gp = false;
        f.gp_num = gp_num;
        f.first_line_align = Some(align);
        f
    }

    /// 汉字后面随时能断：英文单词只和连着的英文字母数字算一个词，不把前面的汉字也拖下去，也不被从中间拆开。
    #[test]
    fn cjk_and_ascii_words_break_separately() {
        with_ctx("mixwrap", "使用Python编程甲乙丙丁，2025年", |ctx| {
            // 一行 7 个字：「使用Pytho」放得下，「n」放不下。整个 Python 挪到下一行，「使用」留在上一行
            let mut out = Vec::new();
            layout(ctx, "使用Python编程", &box_page(60.0, 3), &mut out, 0.0);
            assert_eq!(row_of_char(&out, 1), 0);
            for i in 2..8 {
                assert_eq!(row_of_char(&out, i), 1, "Python 的第 {} 个字母应在第二行", i - 1);
            }
            // 「年」放不下时只把「年」挪走，「2025」留在「，」后面
            let mut out = Vec::new();
            layout(ctx, "甲乙，2025年丙丁", &box_page(60.0, 3), &mut out, 0.0);
            for i in 0..7 {
                assert_eq!(row_of_char(&out, i), 0, "第 {i} 个字应留在第一行");
            }
            assert_eq!(row_of_char(&out, 7), 1);
        });
    }

    /// 正文用全角空格开头、首行按 Tab 对齐：缩进量是有限数，第一段照常排出来。
    #[test]
    fn tab_first_line_with_fullwidth_spaces() {
        with_ctx("tabfw", "正文内容", |ctx| {
            let pi = box_page(100.0, 3);
            let text = "\u{3000}\u{3000}正文内容";
            let off = first_line_offset(ctx, &pi, text, &fmt(LineAlign::Tab, 2));
            assert!(off.is_finite() && off > 0.0, "缩进量 {off}");
            let mut out = Vec::new();
            layout(ctx, text, &pi, &mut out, off);
            assert_eq!(out.len(), 4);
            assert!(out.iter().all(|p| p.coords.iter().all(|v| v.is_finite())));
        });
    }

    /// 首行右对齐/居中而第一段超过一行：第一行不从左边距外面开始写。
    #[test]
    fn long_first_paragraph_right_or_center_stays_on_paper() {
        with_ctx("rightlong", "甲", |ctx| {
            let mut pi = box_page(90.0, 4);
            pi.left_gap = 5.0;
            pi.right_gap = 5.0;
            let text = "甲".repeat(25);
            let left_px = ctx.mm2px(5.0);
            let avail = ctx.mm2px(80.0);
            for align in [LineAlign::Right, LineAlign::Center] {
                let off = first_line_offset(ctx, &pi, &text, &fmt(align, 2));
                assert!((0.0..=avail).contains(&off), "{align:?} 缩进量 {off}");
                let mut out = Vec::new();
                layout(ctx, &text, &pi, &mut out, off);
                let min_x = out.iter().map(|p| geom::bounds(p).a).fold(f32::MAX, f32::min);
                assert!(min_x >= left_px - 0.01, "{align:?} 最左的字在 {min_x}，左边距 {left_px}");
            }
        });
    }

    /// CRLF 里的 \r 不占宽：两字一行的「甲甲\r\n乙」，乙在第二行。
    #[test]
    fn carriage_return_takes_no_width() {
        with_ctx("crlf", "甲乙", |ctx| {
            let mut out = Vec::new();
            let used = layout(ctx, "甲甲\r\n乙", &box_page(18.0, 4), &mut out, 0.0);
            assert_eq!(used, 5);
            assert_eq!(row_of_char(&out, 4), 1);
        });
    }

    /// 页宽是 NaN（元素缺宽度）时不排（以前查不出来，整段排成一行冲出纸外）。
    #[test]
    fn nan_page_width_is_rejected() {
        with_ctx("nanw", "甲", |ctx| {
            let mut out = Vec::new();
            assert_eq!(layout(ctx, "甲甲甲", &box_page(f32::NAN, 2), &mut out, 0.0), -1);
            assert!(out.is_empty());
        });
    }

    /// 出现比例是负数时当 0 处理，字照样排出来（以前整个字丢掉）。
    #[test]
    fn negative_font_chance_still_writes() {
        with_ctx("negchance", "甲", |ctx| {
            let mut pi = box_page(50.0, 2);
            pi.font_chance = Some(vec![-5]);
            let mut out = Vec::new();
            layout(ctx, "甲甲", &pi, &mut out, 0.0);
            assert_eq!(out.len(), 2);
        });
    }

    /// 装不下时 layout_checked 报截断；只剩空白和换行不算。
    #[test]
    fn layout_checked_reports_truncation() {
        with_ctx("trunc", "甲", |ctx| {
            let mut out = Vec::new();
            assert!(layout_checked(ctx, "甲甲甲甲甲", &box_page(18.0, 2), &mut out, 0.0).1);
            out.clear();
            assert!(!layout_checked(ctx, "甲甲甲甲\n\n  ", &box_page(18.0, 2), &mut out, 0.0).1);
        });
    }
}
