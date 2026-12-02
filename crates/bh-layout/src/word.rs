//! 文字页排版：+ `word.c` + `word.entites.{a,b,c,d,e,f,LineAlign}`。
//!
//! 文字页支持逐字字号比例/字间距/字体、左/居中/右/分散对齐、段落缩进（无 / 首行缩进 / 悬挂缩进 + 文本前后缩进）、
//! 换行符 `\n`、分页符 `\f`、制表符 `\t`，输出时奇偶行蛇形折返（偶数行从左到右，奇数行从右到左），并支持 `.word` 文件读写。

use bh_config::model::{LineAlign, PageInfo, WordContentFormat};
use bh_config::{from_value_with, DefaultConfig};
use bh_gcode::Path;
use bh_svg::affine::Affine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::geom::{self, Rect};
use crate::layout::{in_set, Ctx, FontPick};
use crate::page::Canvas;

const NO_LINE_START: &str = ",，;；.。!！?？>》}}]】)）、……”°%：:\n";

/// `word.entites.LineAlign`：文字页行对齐方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WordLineAlign {
    Left,
    Center,
    Right,
    Disperse,
}

/// `word.entites.f`：段落缩进设置。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ParagraphIndent {
    /// 特殊缩进类型：0 无，1 首行缩进，2 悬挂缩进。
    #[serde(rename = "speType")]
    pub spe_type: i32,
    /// 特殊缩进量（mm）。
    #[serde(rename = "speValue")]
    pub spe_value: f32,
    /// 文本之前缩进（mm）。
    #[serde(rename = "leftValue")]
    pub left_value: f32,
    /// 文本之后缩进（mm）。
    #[serde(rename = "rightValue")]
    pub right_value: f32,
}

impl Default for ParagraphIndent {
    fn default() -> Self {
        ParagraphIndent { spe_type: 0, spe_value: 0.0, left_value: 0.0, right_value: 0.0 }
    }
}

/// 单个字符实体（对应 `word.entites.b`）。
#[derive(Debug, Clone)]
pub struct WordChar {
    pub ch: u16,
    pub align: WordLineAlign,
    /// 字号比例（界面「大小」百分比 / 100，默认 1.0）。
    pub text_size: f32,
    /// 字符间距（像素，对应 `b.q`）。
    pub char_space_px: f32,
    /// 随机字距增量（像素，对应 `b.p`）。
    pub rand_space_px: f32,
    pub font_name: String,
    pub font_id: usize,
    /// 用户是否显式为该字符指定了专属字体（为 `true` 时整篇重排 `refresh_fonts` 不覆盖其 `font_id`，仅刷新随机微调）。
    pub custom_font: bool,
    pub line_height: f32,
    pub has_glyph: bool,
    pub local_path: Option<Path>,
    /// 字形占位宽（对应 `b.d`）。
    pub d: f32,
    /// 布局推进宽（对应 `b.o`，`\n`/`\f` 为 0）。
    pub o: f32,
    /// 行内 x 偏移（对应 `b.a` 平移矩阵的 tx）。
    pub tx: f32,
}

impl WordChar {
    fn advance(&self) -> f32 {
        (self.o + (self.char_space_px + self.rand_space_px)).max(0.0)
    }

    /// 对应 `b.a(PageInfo, float)`：更新行高、抽一次 `randomSpace` 并重算字形。
    fn update_metrics(&mut self, ctx: &mut Ctx, pi: &PageInfo, line_h: f32) {
        self.line_height = line_h;
        let sp = ctx.mm2px(pi.space);
        self.rand_space_px = sp * ctx.rand_range(&ctx.fs.random_space);
        self.rebuild_glyph(ctx);
    }

    /// 对应 `b.a(v)`：切换字体并重算字形。
    fn set_font(&mut self, ctx: &mut Ctx, fid: usize) {
        self.font_id = fid;
        self.font_name = ctx.fonts.font(fid).name.clone();
        self.has_glyph = ctx.fonts.font(fid).glyph_path(self.ch).is_some();
        self.rebuild_glyph(ctx);
    }

    /// 对应 `b.n()`。
    fn rebuild_glyph(&mut self, ctx: &mut Ctx) {
        let fs = ctx.fs;
        let baseline_y = self.line_height * 0.75_f32 * fs.base_line;
        if self.has_glyph {
            let font_d = ctx.fonts.font(self.font_id).size as f32;
            let rfs = ctx.rand_range(&fs.random_font_size);
            let scale = self.line_height / font_d * rfs * self.text_size;
            let mut p = ctx.fonts.font(self.font_id).glyph_path(self.ch).unwrap();
            let sx = scale * ctx.rand_range(&fs.random_x_scale);
            let sy = scale * ctx.rand_range(&fs.random_y_scale);
            geom::scale(&mut p, sx, sy);
            let rot = ctx.rand_range(&fs.random_rotate);
            geom::rotate_about(&mut p, rot, 0.0, 0.0);
            let q: Rect = geom::bounds(&p);
            if !q.width().is_nan() {
                let mut dx = 0.0_f32;
                if q.a < 0.0 {
                    dx = -q.a;
                }
                self.d = q.width() + q.a.max(0.0);
                if ctx.is_special(self.ch) {
                    dx += ctx.mm2px(fs.width_add);
                    self.d += dx;
                }
                let jy = ctx.rng.jb.float_range(-fs.random_y, fs.random_y);
                geom::translate(&mut p, dx, baseline_y + jy * self.line_height);
                if fs.simple > 0.0 {
                    geom::simplify(&mut p, fs.simple);
                }
                self.o = self.d;
                self.local_path = Some(p);
            } else {
                self.local_path = None;
            }
        } else {
            self.local_path = None;
            match self.ch {
                x if x == '\t' as u16 => {
                    self.d = self.line_height * self.text_size * 0.3_f32 * 2.0_f32 + fs.tab_width_add;
                    self.o = self.d;
                }
                x if x == '\n' as u16 || x == '\x0C' as u16 => {
                    self.d = self.line_height * 0.5_f32;
                    self.o = 0.0;
                }
                _ => {
                    self.d = self.line_height * self.text_size * 0.3_f32 + fs.space_width_add;
                    self.o = self.d;
                }
            }
        }
    }
}

/// 一个段落（对应 `word.entites.e`）：保存起止字符范围与缩进配置。
#[derive(Debug, Clone)]
pub struct WordParagraph {
    pub chars: Vec<usize>,
    pub indent: ParagraphIndent,
}

#[derive(Debug, Clone)]
struct WordLine {
    line_in_page: i32,
    char_indices: Vec<usize>,
    line_tx: f32,
    line_ty: f32,
}

#[derive(Debug, Clone)]
struct WordPage {
    lines: Vec<WordLine>,
    left_px: f32,
    top_px: f32,
}

/// 画布直接编辑所需的单字符毫米几何快照。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WordCharGeomMm {
    pub index: usize,
    pub ch: u16,
    pub x_mm: f32,
    pub y_mm: f32,
    pub w_mm: f32,
    pub adv_mm: f32,
    pub h_mm: f32,
    pub has_glyph: bool,
}

/// 画布直接编辑所需的单行毫米几何快照。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WordLineGeomMm {
    pub row: i32,
    pub line_tx_mm: f32,
    pub line_ty_mm: f32,
    pub align: WordLineAlign,
    pub chars: Vec<WordCharGeomMm>,
}

/// 画布直接编辑所需的单页毫米几何快照（用于绘制选区蓝底、光标竖线、换行/分页符与前端零延迟 Hit-test）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WordPageGeomMm {
    pub page_index: usize,
    pub page_w_mm: f32,
    pub page_h_mm: f32,
    pub left_gap_mm: f32,
    pub right_gap_mm: f32,
    pub top_gap_mm: f32,
    pub bottom_gap_mm: f32,
    pub line_h_mm: f32,
    pub line_num: i32,
    pub total_chars: usize,
    pub lines: Vec<WordLineGeomMm>,
}

/// 选区或光标处的样式回填摘要。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WordSelectionStyle {
    pub font_name: String,
    pub text_size_pct: f32,
    pub char_space_mm: f32,
    pub align: WordLineAlign,
    pub indent: ParagraphIndent,
}

/// 文字页文档（对应 `word.c`）。
#[derive(Debug, Clone)]
pub struct WordDoc {
    pub page_info: PageInfo,
    pub chars: Vec<WordChar>,
    pub paragraphs: Vec<WordParagraph>,
    pub current_indent: ParagraphIndent,
    pages: Vec<WordPage>,
    fonts: FontPick,
}

fn sanitize_word_page_info(ctx: &mut Ctx, page_info: &mut PageInfo) {
    let finite_or = |v: f32, def: f32| if v.is_finite() { v } else { def };
    page_info.page_width = finite_or(page_info.page_width, 210.0).clamp(20.0, 2000.0);
    page_info.page_height = finite_or(page_info.page_height, 297.0).clamp(20.0, 2000.0);
    page_info.left_gap = finite_or(page_info.left_gap, 10.0).max(0.0);
    page_info.right_gap = finite_or(page_info.right_gap, 10.0).max(0.0);
    if page_info.left_gap + page_info.right_gap > page_info.page_width - 5.0 {
        let half = ((page_info.page_width - 5.0) * 0.5).max(0.0);
        page_info.left_gap = page_info.left_gap.min(half);
        page_info.right_gap = page_info.right_gap.min(half);
    }
    page_info.top_gap = finite_or(page_info.top_gap, 10.0).max(0.0);
    page_info.bottom_gap = finite_or(page_info.bottom_gap, 10.0).max(0.0);
    if page_info.top_gap + page_info.bottom_gap > page_info.page_height - 5.0 {
        let half = ((page_info.page_height - 5.0) * 0.5).max(0.0);
        page_info.top_gap = page_info.top_gap.min(half);
        page_info.bottom_gap = page_info.bottom_gap.min(half);
    }
    page_info.line_num = page_info.line_num.clamp(1, 1000);
    page_info.space = finite_or(page_info.space, 1.0).clamp(-20.0, 200.0);

    let resolved = page_info
        .font_path
        .as_ref()
        .map(|fp| ctx.fonts.resolve_missing(fp))
        .unwrap_or_default();
    if !resolved.is_empty() {
        let old_chances = page_info.font_chance.clone().unwrap_or_default();
        let chances: Vec<i32> = (0..resolved.len())
            .map(|i| old_chances.get(i).copied().unwrap_or(20).max(0))
            .collect();
        page_info.font_path = Some(resolved);
        page_info.font_chance = Some(chances);
    } else if let Some(first) = ctx.fonts.file_names().next() {
        page_info.font_path = Some(vec![first]);
        page_info.font_chance = Some(vec![20]);
    } else {
        page_info.font_path = Some(Vec::new());
        page_info.font_chance = Some(Vec::new());
    }
}

fn sanitize_paragraph_indent(ind: ParagraphIndent) -> ParagraphIndent {
    let finite_clamp = |v: f32| if v.is_finite() { v.clamp(-500.0, 500.0) } else { 0.0 };
    ParagraphIndent {
        spe_type: ind.spe_type.clamp(0, 2),
        spe_value: finite_clamp(ind.spe_value),
        left_value: finite_clamp(ind.left_value),
        right_value: finite_clamp(ind.right_value),
    }
}

impl WordDoc {
    /// 新建空白文字页文档（对应 `new word.c` + `a(PageInfo)`）。
    pub fn new(ctx: &mut Ctx, mut page_info: PageInfo) -> WordDoc {
        sanitize_word_page_info(ctx, &mut page_info);
        let fonts = FontPick::new(ctx, &page_info);
        let left_px = ctx.mm2px(page_info.left_gap);
        let top_px = ctx.mm2px(page_info.top_gap);
        WordDoc {
            page_info,
            chars: Vec::new(),
            paragraphs: Vec::new(),
            current_indent: ParagraphIndent::default(),
            pages: vec![WordPage { lines: Vec::new(), left_px, top_px }],
            fonts,
        }
    }

    pub fn line_height_px(&self, ctx: &Ctx) -> f32 {
        let n = self.page_info.line_num.max(1) as f32;
        (ctx.mm2px(self.page_info.page_height) - ctx.mm2px(self.page_info.top_gap) - ctx.mm2px(self.page_info.bottom_gap)) / n
    }

    /// 在末尾（或指定下标）插入文本并排版（对应 `word.c.a(String, int, float, float, LineAlign[])`）。
    /// `char_space_mm` 默认为 `1.0`，`text_size_ratio` 默认为 `1.0`（即 100%）。
    pub fn insert_text(
        &mut self,
        ctx: &mut Ctx,
        pos: usize,
        text: &str,
        char_space_mm: f32,
        text_size_ratio: f32,
        align_overrides: Option<&[WordLineAlign]>,
    ) {
        let clean = text.replace('\r', "");
        let pos = pos.min(self.chars.len());
        let base_align = self.chars.get(pos).map_or(WordLineAlign::Left, |c| c.align);
        let line_h = self.line_height_px(ctx);
        if !line_h.is_finite() || line_h <= 0.0 || self.page_info.page_width <= self.page_info.left_gap + self.page_info.right_gap {
            return;
        }
        let pi = self.page_info.clone();

        let mut added = Vec::new();
        for (i, ch) in clean.encode_utf16().enumerate() {
            let Some(fid) = self.fonts.pick(ctx, ch) else {
                continue;
            };
            // 严格照 标准 word.c 第 263~266 行调用顺序以对齐 RNG 消耗：
            // (new b(ch)).a(text_size) -> .c(char_space) -> .a(pi, line_h) -> .a(font)
            let mut wc = WordChar {
                ch,
                align: align_overrides.and_then(|a| a.get(i).copied()).unwrap_or(base_align),
                text_size: text_size_ratio,
                char_space_px: ctx.mm2px(char_space_mm),
                rand_space_px: 0.0,
                font_name: String::new(),
                font_id: fid,
                custom_font: false,
                line_height: 0.0,
                has_glyph: false,
                local_path: None,
                d: 0.0,
                o: 0.0,
                tx: 0.0,
            };
            wc.update_metrics(ctx, &pi, line_h);
            wc.set_font(ctx, fid);
            added.push(wc);
        }

        let count = added.len();
        if count == 0 {
            return;
        }
        let old_len = self.chars.len();
        let mut char_indent = vec![self.current_indent; old_len];
        for para in &self.paragraphs {
            for &idx in &para.chars {
                if idx < old_len {
                    char_indent[idx] = para.indent;
                }
            }
        }
        let inherit_indent = if pos < old_len {
            char_indent[pos]
        } else if pos > 0 && self.chars[pos - 1].ch != '\n' as u16 && self.chars[pos - 1].ch != '\x0C' as u16 {
            char_indent[pos - 1]
        } else {
            self.current_indent
        };

        self.chars.splice(pos..pos, added);
        char_indent.splice(pos..pos, std::iter::repeat_n(inherit_indent, count));
        self.rebuild_paragraphs_from_char_indents(&char_indent);
        self.relayout(ctx, 0, false);
    }

    fn rebuild_paragraphs_from_char_indents(&mut self, char_indent: &[ParagraphIndent]) {
        let mut new_paras: Vec<WordParagraph> = Vec::new();
        let mut cur_para: Option<WordParagraph> = None;
        for (idx, wc) in self.chars.iter().enumerate() {
            let ind = char_indent.get(idx).copied().unwrap_or(self.current_indent);
            let p = cur_para.get_or_insert_with(|| WordParagraph {
                chars: Vec::new(),
                indent: ind,
            });
            p.chars.push(idx);
            if wc.ch == '\n' as u16 || wc.ch == '\x0C' as u16 {
                new_paras.push(cur_para.take().unwrap());
            }
        }
        if let Some(rem) = cur_para {
            if !rem.chars.is_empty() {
                new_paras.push(rem);
            }
        }
        self.paragraphs = new_paras;
    }

    fn paragraph_of(&self, char_idx: usize) -> Option<usize> {
        self.paragraphs.iter().position(|p| p.chars.contains(&char_idx))
    }

    /// 设置某一段（或全部段落）的缩进并重排。
    pub fn set_all_paragraphs_indent(&mut self, ctx: &mut Ctx, indent: ParagraphIndent) {
        let indent = sanitize_paragraph_indent(indent);
        self.current_indent = indent;
        for p in &mut self.paragraphs {
            p.indent = indent;
        }
        self.relayout(ctx, 0, false);
    }

    /// 设置全部字符的行对齐方式并重排。
    pub fn set_all_align(&mut self, ctx: &mut Ctx, align: WordLineAlign) {
        for c in &mut self.chars {
            c.align = align;
        }
        self.relayout(ctx, 0, false);
    }

    /// 导出全文纯文本字符串。
    pub fn plain_text(&self) -> String {
        let units: Vec<u16> = self.chars.iter().map(|c| c.ch).collect();
        String::from_utf16_lossy(&units)
    }

    /// 更新纸张参数（宽高、四边距、行数、字体列表），保留现有字符逐字格式并重排（`refresh_fonts=true` 时按新纸张字体池重抽字形）。
    pub fn update_page_info(&mut self, ctx: &mut Ctx, mut page_info: PageInfo, refresh_fonts: bool) {
        sanitize_word_page_info(ctx, &mut page_info);
        self.fonts = FontPick::new(ctx, &page_info);
        self.page_info = page_info;
        self.relayout(ctx, 0, refresh_fonts);
    }

    /// 当外部重新扫描/删除 `.gfont` 字库后，安全重绑纸张字体池与全文字符的 `font_id`，防止已删字体下标越界崩溃。
    pub fn rebind_fonts(&mut self, ctx: &mut Ctx) {
        let mut pi = self.page_info.clone();
        sanitize_word_page_info(ctx, &mut pi);
        self.fonts = FontPick::new(ctx, &pi);
        self.page_info = pi;

        let first_name = ctx.fonts.file_names().next();
        let default_fid = first_name.and_then(|n| ctx.fonts.load(&n));

        for wc in &mut self.chars {
            if let Some(fid) = ctx.fonts.load(&wc.font_name) {
                wc.set_font(ctx, fid);
            } else {
                wc.custom_font = false;
                let picked = self.fonts.pick(ctx, wc.ch).or(default_fid);
                if let Some(fid) = picked {
                    wc.set_font(ctx, fid);
                } else {
                    wc.font_id = 0;
                    wc.font_name.clear();
                    wc.has_glyph = false;
                    wc.local_path = None;
                }
            }
        }
        self.relayout(ctx, 0, false);
    }

    /// 删除 `[start, end)` 半开区间的字符并同步重映射/合并自然段落（对应 `word.c.q()`）。
    pub fn delete_range(&mut self, ctx: &mut Ctx, start: usize, end: usize) {
        let start = start.min(self.chars.len());
        let end = end.min(self.chars.len());
        if start >= end {
            return;
        }
        let old_len = self.chars.len();
        let mut char_indent = vec![self.current_indent; old_len];
        for p in &self.paragraphs {
            for &idx in &p.chars {
                if idx < old_len {
                    char_indent[idx] = p.indent;
                }
            }
        }

        self.chars.drain(start..end);
        char_indent.drain(start..end);
        self.rebuild_paragraphs_from_char_indents(&char_indent);
        self.relayout(ctx, 0, false);
    }

    /// 按 `WordContentFormat`在 `pos` 处插入文本，返回新光标下标。
    pub fn insert_formatted_text(
        &mut self,
        ctx: &mut Ctx,
        pos: usize,
        raw_text: &str,
        fmt: &WordContentFormat,
        char_space_mm: f32,
        text_size_ratio: f32,
    ) -> usize {
        let clean = raw_text.replace('\r', "");
        if clean.is_empty() {
            return pos.min(self.chars.len());
        }
        let fl_mode = fmt.first_line_align.unwrap_or(LineAlign::Left);
        let first_align = match fl_mode {
            LineAlign::Left | LineAlign::Tab => WordLineAlign::Left,
            LineAlign::Right => WordLineAlign::Right,
            LineAlign::Center => WordLineAlign::Center,
        };
        let gp_tabs = "\t".repeat(fmt.gp_num.clamp(1, 5) as usize);
        let mut prepared = String::new();
        if fmt.auto_gp {
            let parts: Vec<&str> = clean.split('\n').collect();
            for (i, seg) in parts.iter().enumerate() {
                let trimmed = seg.trim_start_matches([' ', '\t', '\u{3000}']);
                if !trimmed.is_empty() {
                    // 自动段落时，仅首行对齐为 `Tab` 才给首行加缩进，
                    // `Left`/`Center`/`Right` 首行均不加 `\t`；后续自然段各加一次 `gp_tabs`。
                    let indent_this = if i == 0 {
                        fl_mode == LineAlign::Tab
                    } else {
                        true
                    };
                    if indent_this {
                        prepared.push_str(&gp_tabs);
                    }
                    prepared.push_str(trimmed);
                }
                if i + 1 < parts.len() {
                    prepared.push('\n');
                }
            }
        } else {
            // `auto_gp == false` 时忽略 `first_line_align`，不额外插入制表符
            prepared.push_str(&clean);
        }

        let units: Vec<u16> = prepared.encode_utf16().collect();
        let mut overrides = Vec::with_capacity(units.len());
        let mut in_first_line = true;
        for &u in &units {
            overrides.push(if in_first_line { first_align } else { WordLineAlign::Left });
            if u == '\n' as u16 || u == '\x0C' as u16 {
                in_first_line = false;
            }
        }
        let before = self.chars.len();
        let ins_pos = pos.min(before);
        self.insert_text(ctx, ins_pos, &prepared, char_space_mm, text_size_ratio, Some(&overrides));
        let added = self.chars.len().saturating_sub(before);
        ins_pos + added
    }

    /// 对选区 `[start, end)` 设置字体（对应 `word.c.a(String)`）。
    pub fn set_range_font(&mut self, ctx: &mut Ctx, start: usize, end: usize, font_file: &str) -> bool {
        let start = start.min(self.chars.len());
        let end = end.min(self.chars.len());
        if start >= end {
            return false;
        }
        let Some(fid) = ctx.fonts.load(font_file) else {
            return false;
        };
        for ch in &mut self.chars[start..end] {
            ch.custom_font = true;
            ch.set_font(ctx, fid);
        }
        self.relayout(ctx, 0, false);
        true
    }

    /// 对选区 `[start, end)` 设置大小比例（如 `100%` 传 `1.0`，对应 `word.c.b(float)`）。
    pub fn set_range_text_size(&mut self, ctx: &mut Ctx, start: usize, end: usize, ratio: f32) -> bool {
        let start = start.min(self.chars.len());
        let end = end.min(self.chars.len());
        if start >= end || !ratio.is_finite() || ratio <= 0.0 {
            return false;
        }
        let r = ratio.clamp(0.05, 5.0);
        for ch in &mut self.chars[start..end] {
            ch.text_size = r;
        }
        self.relayout(ctx, 0, false);
        true
    }

    /// 对选区 `[start, end)` 设置字间隔（mm，对应 `word.c.c(float)`）。
    pub fn set_range_char_space(&mut self, ctx: &mut Ctx, start: usize, end: usize, space_mm: f32) -> bool {
        let start = start.min(self.chars.len());
        let end = end.min(self.chars.len());
        if start >= end || !space_mm.is_finite() {
            return false;
        }
        let sp_px = ctx.mm2px(space_mm);
        for ch in &mut self.chars[start..end] {
            ch.char_space_px = sp_px;
        }
        self.relayout(ctx, 0, false);
        true
    }

    /// 按选区或光标所在视觉行修改行对齐（左/中/右/分散，对应 `word.c.a(LineAlign)`：原地重定位该行，不整篇重排/重摇字形抖动）。
    pub fn set_selection_line_align(
        &mut self,
        ctx: &mut Ctx,
        start: usize,
        end: usize,
        cursor: usize,
        align: WordLineAlign,
    ) {
        if self.chars.is_empty() {
            return;
        }
        let (lo, hi) = if start < end {
            (start.min(self.chars.len() - 1), (end - 1).min(self.chars.len() - 1))
        } else {
            let c = cursor.min(self.chars.len() - 1);
            (c, c)
        };
        let avail_w = ctx.mm2px(self.page_info.page_width)
            - ctx.mm2px(self.page_info.left_gap)
            - ctx.mm2px(self.page_info.right_gap);
        if self.pages.is_empty() {
            for ch in &mut self.chars[lo..=hi] {
                ch.align = align;
            }
            self.relayout(ctx, 0, false);
            return;
        }

        let mut prev_line_first: Option<usize> = None;
        let mut any_hit = false;
        for pg_idx in 0..self.pages.len() {
            let line_cnt = self.pages[pg_idx].lines.len();
            for l_idx in 0..line_cnt {
                let indices = self.pages[pg_idx].lines[l_idx].char_indices.clone();
                let first_char = indices.first().copied();
                let hit = indices.iter().any(|&idx| idx >= lo && idx <= hi);
                if hit && !indices.is_empty() {
                    any_hit = true;
                    for &idx in &indices {
                        self.chars[idx].align = align;
                    }
                    let cur_para = first_char.and_then(|i| self.paragraph_of(i));
                    let prev_para = prev_line_first.and_then(|i| self.paragraph_of(i));
                    let (left_ind_px, right_ind_px) = if let Some(cp) = cur_para {
                        let ind = self.paragraphs[cp].indent;
                        let spe_mm = if Some(cp) == prev_para {
                            if ind.spe_type == 2 { ind.spe_value } else { 0.0 }
                        } else if ind.spe_type == 1 {
                            ind.spe_value
                        } else {
                            0.0
                        };
                        (ctx.mm2px(ind.left_value) + ctx.mm2px(spe_mm), ctx.mm2px(ind.right_value))
                    } else {
                        (0.0, 0.0)
                    };
                    let used_w: f32 = indices.iter().map(|&i| self.chars[i].advance()).sum();
                    let mut line_tx = match align {
                        WordLineAlign::Left | WordLineAlign::Disperse => left_ind_px,
                        WordLineAlign::Center => (avail_w - used_w - left_ind_px - right_ind_px) / 2.0_f32,
                        WordLineAlign::Right => avail_w - used_w - right_ind_px,
                    };
                    line_tx += ctx.rng.jb.times(ctx.fs.random_first_pos);
                    if align != WordLineAlign::Disperse {
                        let mut pos_x = 0.0_f32;
                        for &i in &indices {
                            self.chars[i].tx = pos_x;
                            pos_x += self.chars[i].advance();
                        }
                    } else {
                        let mut gaps = indices.len() as i32 - 1;
                        for &i in &indices {
                            if self.chars[i].o == 0.0 {
                                gaps -= 1;
                            }
                        }
                        let extra = if gaps > 0 {
                            (avail_w - used_w - left_ind_px - right_ind_px) / gaps as f32
                        } else {
                            0.0
                        };
                        let mut pos_x = 0.0_f32;
                        for &i in &indices {
                            self.chars[i].tx = pos_x;
                            pos_x += self.chars[i].advance() + extra;
                        }
                    }
                    self.pages[pg_idx].lines[l_idx].line_tx = line_tx;
                }
                prev_line_first = first_char;
            }
        }
        if !any_hit {
            for ch in &mut self.chars[lo..=hi] {
                ch.align = align;
            }
            self.relayout(ctx, 0, false);
        }
    }

    /// 按选区跨越的自然段（或光标所在单个自然段）修改段落缩进（对应 `word.c.a(f)`）。
    pub fn set_selection_paragraphs_indent(
        &mut self,
        ctx: &mut Ctx,
        start: usize,
        end: usize,
        cursor: usize,
        indent: ParagraphIndent,
    ) {
        let indent = sanitize_paragraph_indent(indent);
        self.current_indent = indent;
        if self.chars.is_empty() || self.paragraphs.is_empty() {
            return;
        }
        let (lo, hi) = if start < end {
            (start.min(self.chars.len() - 1), (end - 1).min(self.chars.len() - 1))
        } else {
            let c = cursor.min(self.chars.len() - 1);
            (c, c)
        };
        for p in &mut self.paragraphs {
            if p.chars.iter().any(|&idx| idx >= lo && idx <= hi) {
                p.indent = indent;
            }
        }
        self.relayout(ctx, 0, false);
    }

    /// 翻到第 `page` 页时光标该放的槽位（放到该页第一个字前；该页没有字就接在上一页最后一个字后）。
    pub fn page_first_cursor(&self, page: usize) -> usize {
        let first_in = |pg: &WordPage| pg.lines.iter().flat_map(|l| l.char_indices.iter().copied()).min();
        let last_in = |pg: &WordPage| pg.lines.iter().flat_map(|l| l.char_indices.iter().copied()).max();
        let Some(pg) = self.pages.get(page) else {
            return self.chars.len();
        };
        if let Some(first) = first_in(pg) {
            return first.min(self.chars.len());
        }
        self.pages[..page]
            .iter()
            .rev()
            .find_map(last_in)
            .map_or(0, |last| (last + 1).min(self.chars.len()))
    }

    /// 查询字符下标所在的页码（0-based）。
    pub fn page_of_char(&self, char_idx: usize) -> usize {
        if self.pages.is_empty() {
            return 0;
        }
        for (pi, pg) in self.pages.iter().enumerate() {
            for line in &pg.lines {
                if line.char_indices.contains(&char_idx) {
                    return pi;
                }
            }
        }
        self.pages.len() - 1
    }

    /// 纸面毫米坐标 Hit-test（对应 `word.entites.d.a` + `word.entites.c.a`），返回 `0..=chars.len()` 光标槽位。
    pub fn hit_test_page_mm(&self, page: usize, x_mm: f32, y_mm: f32, dpi: i32) -> usize {
        let Some(pg) = self.pages.get(page) else {
            return self.chars.len();
        };
        if pg.lines.is_empty() {
            if page == 0 {
                return 0;
            }
            return self.pages[..page]
                .iter()
                .flat_map(|p| p.lines.iter())
                .flat_map(|l| l.char_indices.iter())
                .max()
                .map_or(0, |&m| m + 1);
        }
        let d = dpi.max(1) as f32;
        let mm2px = |mm: f32| mm * 0.039_370_08_f32 * d;
        let x_px = mm2px(x_mm);
        let y_px = mm2px(y_mm);
        let n_lines = self.page_info.line_num.max(1) as f32;
        let lh = (mm2px(self.page_info.page_height) - mm2px(self.page_info.top_gap) - mm2px(self.page_info.bottom_gap)) / n_lines;
        let row = if lh > 0.0 {
            (((y_px - pg.top_px) / lh).floor() as isize).clamp(0, pg.lines.len() as isize - 1) as usize
        } else {
            0
        };
        let line = &pg.lines[row];
        for &idx in &line.char_indices {
            let ch = &self.chars[idx];
            if ch.ch == '\n' as u16 || ch.ch == '\x0C' as u16 {
                return idx;
            }
            let local_x = x_px - pg.left_px - line.line_tx - ch.tx;
            let adv = ch.advance().max(1.0);
            if (0.0..adv).contains(&local_x) {
                return if local_x <= adv * 0.5 { idx } else { idx + 1 };
            }
        }
        let line_local_x = x_px - pg.left_px - line.line_tx;
        if line_local_x < 0.0 {
            line.char_indices[0]
        } else {
            let last = *line.char_indices.last().unwrap();
            let last_ch = self.chars[last].ch;
            if last_ch == '\n' as u16 || last_ch == '\x0C' as u16 {
                last
            } else {
                last + 1
            }
        }
    }

    /// 导出第 `page` 页的毫米几何快照供桌面画布渲染直接编辑态。
    pub fn page_geom_mm(&self, page: usize, dpi: i32) -> Option<WordPageGeomMm> {
        let pg = self.pages.get(page)?;
        let safe_dpi = dpi.max(1) as f32;
        let px2mm = |px: f32| px / safe_dpi * 25.4_f32;
        let n_lines = self.page_info.line_num.max(1);
        let line_h_mm = (self.page_info.page_height - self.page_info.top_gap - self.page_info.bottom_gap).max(1.0) / n_lines as f32;

        let mut lines_out = Vec::with_capacity(pg.lines.len());
        for line in &pg.lines {
            let align = line
                .char_indices
                .first()
                .map_or(WordLineAlign::Left, |&i| self.chars[i].align);
            let mut chars_out = Vec::with_capacity(line.char_indices.len());
            for &idx in &line.char_indices {
                let wc = &self.chars[idx];
                let x_mm = px2mm(pg.left_px + line.line_tx + wc.tx);
                let y_mm = px2mm(pg.top_px + line.line_ty);
                let w_mm = px2mm(wc.d.max(1.0));
                let adv_mm = px2mm((wc.d.max(wc.o) + wc.char_space_px + wc.rand_space_px).max(1.5));
                chars_out.push(WordCharGeomMm {
                    index: idx,
                    ch: wc.ch,
                    x_mm,
                    y_mm,
                    w_mm,
                    adv_mm,
                    h_mm: line_h_mm,
                    has_glyph: wc.has_glyph,
                });
            }
            lines_out.push(WordLineGeomMm {
                row: line.line_in_page,
                line_tx_mm: px2mm(line.line_tx),
                line_ty_mm: px2mm(line.line_ty),
                align,
                chars: chars_out,
            });
        }

        Some(WordPageGeomMm {
            page_index: page,
            page_w_mm: self.page_info.page_width,
            page_h_mm: self.page_info.page_height,
            left_gap_mm: self.page_info.left_gap,
            right_gap_mm: self.page_info.right_gap,
            top_gap_mm: self.page_info.top_gap,
            bottom_gap_mm: self.page_info.bottom_gap,
            line_h_mm,
            line_num: n_lines,
            total_chars: self.chars.len(),
            lines: lines_out,
        })
    }

    /// 获取选区或光标处的字符/段落样式，供侧栏控件联动回显。
    pub fn selection_style(&self, start: usize, end: usize, cursor: usize, dpi: i32) -> WordSelectionStyle {
        let safe_dpi = dpi.max(1) as f32;
        let px2mm = |px: f32| px / safe_dpi * 25.4_f32;
        let default_font = self
            .page_info
            .font_path
            .as_ref()
            .and_then(|v| v.first())
            .cloned()
            .unwrap_or_default();
        if self.chars.is_empty() {
            return WordSelectionStyle {
                font_name: default_font,
                text_size_pct: 100.0,
                char_space_mm: self.page_info.space,
                align: WordLineAlign::Left,
                indent: self.current_indent,
            };
        }
        let (first_idx, last_idx) = if start < end {
            (start.min(self.chars.len() - 1), (end - 1).min(self.chars.len() - 1))
        } else {
            let c = cursor.saturating_sub(usize::from(cursor == self.chars.len() && !self.chars.is_empty())).min(self.chars.len() - 1);
            (c, c)
        };
        let last_ch = &self.chars[last_idx];
        let indent = self
            .paragraph_of(first_idx)
            .map_or(self.current_indent, |pi| self.paragraphs[pi].indent);
        WordSelectionStyle {
            font_name: last_ch.font_name.clone(),
            text_size_pct: (last_ch.text_size * 100.0 * 10.0).round() / 10.0,
            char_space_mm: (px2mm(last_ch.char_space_px) * 100.0).round() / 100.0,
            align: last_ch.align,
            indent,
        }
    }

    /// 对应 `WordTab.process()` -> `word.c.k()`：开启 `refresh_fonts=true`（`I=true`）整篇重新选字、算抖动并分行分页。
    pub fn process(&mut self, ctx: &mut Ctx) {
        self.relayout(ctx, 0, true);
    }

    /// 对应 `word.c.d`。
    pub fn relayout(&mut self, ctx: &mut Ctx, from_page: usize, refresh_fonts: bool) {
        let pi = self.page_info.clone();
        let page_w = ctx.mm2px(pi.page_width);
        let left_px = ctx.mm2px(pi.left_gap);
        let right_px = ctx.mm2px(pi.right_gap);
        let top_px = ctx.mm2px(pi.top_gap);
        let avail_w = page_w - left_px - right_px;
        let max_lines = pi.line_num.max(1);
        let line_h = self.line_height_px(ctx);
        if !line_h.is_finite() || line_h <= 0.0 || self.page_info.page_width <= self.page_info.left_gap + self.page_info.right_gap {
            return;
        }

        let mut cursor = if !self.pages.is_empty() && from_page > 0 && from_page <= self.pages.len() {
            let prev_end = self.pages[from_page - 1]
                .lines
                .last()
                .and_then(|l| l.char_indices.last().map(|&idx| idx + 1))
                .unwrap_or(0);
            self.pages.truncate(from_page);
            prev_end
        } else {
            self.pages.clear();
            0
        };

        loop {
            let mut lines: Vec<WordLine> = Vec::new();
            let mut row = 0i32;
            let mut built_any = false;
            while row < max_lines {
                let mut page_break = false;
                let prev_line_first_char = if row > 0 {
                    lines.get((row - 1) as usize).and_then(|l| l.char_indices.first().copied())
                } else if let Some(last_page) = self.pages.last() {
                    last_page
                        .lines
                        .iter()
                        .find(|l| l.line_in_page == max_lines - 1)
                        .and_then(|l| l.char_indices.first().copied())
                } else {
                    None
                };
                let Some(line) = self.build_line(ctx, &pi, row, avail_w, line_h, &mut cursor, prev_line_first_char, refresh_fonts, &mut page_break) else {
                    built_any = false;
                    break;
                };
                built_any = true;
                lines.push(line);
                row += 1;
                if page_break {
                    break;
                }
            }
            self.pages.push(WordPage { lines, left_px, top_px });
            if !built_any {
                break;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_line(
        &mut self,
        ctx: &mut Ctx,
        pi: &PageInfo,
        row: i32,
        avail_w: f32,
        line_h: f32,
        cursor: &mut usize,
        prev_line_first_char: Option<usize>,
        refresh_fonts: bool,
        page_break: &mut bool,
    ) -> Option<WordLine> {
        *page_break = false;
        let cur_para = self.paragraph_of(*cursor)?;
        let prev_para = prev_line_first_char.and_then(|idx| self.paragraph_of(idx));
        let ind = self.paragraphs[cur_para].indent;
        let spe_mm = if Some(cur_para) == prev_para {
            if ind.spe_type == 2 { ind.spe_value } else { 0.0 }
        } else if ind.spe_type == 1 {
            ind.spe_value
        } else {
            0.0
        };
        let left_ind_px = ctx.mm2px(ind.left_value) + ctx.mm2px(spe_mm);
        let right_ind_px = ctx.mm2px(ind.right_value);

        let mut x = left_ind_px;
        let mut indices = Vec::new();
        while *cursor < self.chars.len() {
            let idx = *cursor;
            *cursor += 1;
            let ch = self.chars[idx].ch;
            if refresh_fonts && !self.chars[idx].custom_font {
                if let Some(fid) = self.fonts.pick(ctx, ch) {
                    self.chars[idx].set_font(ctx, fid);
                }
            }
            self.chars[idx].tx = x;
            self.chars[idx].update_metrics(ctx, pi, line_h);
            let glyph_w = self.chars[idx].o;
            if !indices.is_empty() && x + glyph_w + right_ind_px > avail_w && !in_set(ch, NO_LINE_START) {
                *cursor -= 1;
                break;
            }
            indices.push(idx);
            if ch == '\n' as u16 {
                break;
            }
            if ch == '\x0C' as u16 {
                *page_break = true;
                break;
            }
            x += self.chars[idx].advance();
        }
        if indices.is_empty() {
            return None;
        }
        let align = self.chars[indices[0]].align;
        let used_w: f32 = indices.iter().map(|&i| self.chars[i].advance()).sum();
        let mut line_tx = match align {
            WordLineAlign::Left | WordLineAlign::Disperse => left_ind_px,
            WordLineAlign::Center => (avail_w - used_w - left_ind_px - right_ind_px) / 2.0_f32,
            WordLineAlign::Right => avail_w - used_w - right_ind_px,
        };
        line_tx += ctx.rng.jb.times(ctx.fs.random_first_pos);

        if align != WordLineAlign::Disperse {
            let mut pos_x = 0.0_f32;
            for &i in &indices {
                self.chars[i].tx = pos_x;
                pos_x += self.chars[i].advance();
            }
        } else {
            let mut gaps = indices.len() as i32 - 1;
            for &i in &indices {
                if self.chars[i].o == 0.0 {
                    gaps -= 1;
                }
            }
            let extra = if gaps > 0 {
                (avail_w - used_w - left_ind_px - right_ind_px) / gaps as f32
            } else {
                0.0
            };
            let mut pos_x = 0.0_f32;
            for &i in &indices {
                self.chars[i].tx = pos_x;
                pos_x += self.chars[i].advance() + extra;
            }
        }
        for &i in &indices {
            self.chars[i].align = align;
        }
        Some(WordLine {
            line_in_page: row,
            char_indices: indices,
            line_tx,
            line_ty: line_h * row as f32,
        })
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// 第 `page` 页画布像素坐标路径（对应 `word.entites.d.c()`：偶数行正序，奇数行倒序）。
    pub fn page_paths_px(&self, page: usize) -> Vec<Path> {
        let Some(pg) = self.pages.get(page) else {
            return Vec::new();
        };
        let mut d_aff = Affine::identity();
        d_aff.translate(pg.left_px as f64, pg.top_px as f64);

        let mut out = Vec::new();
        let mut reverse = false;
        for line in &pg.lines {
            let mut c_aff = Affine::translate_instance(line.line_tx as f64, line.line_ty as f64);
            c_aff.pre_concatenate(&d_aff);
            let iter: Box<dyn Iterator<Item = &usize>> = if reverse {
                Box::new(line.char_indices.iter().rev())
            } else {
                Box::new(line.char_indices.iter())
            };
            for &idx in iter {
                let wc = &self.chars[idx];
                if wc.has_glyph {
                    if let Some(p) = &wc.local_path {
                        if !p.types.is_empty() {
                            let mut copy = p.clone();
                            let mut b_aff = Affine::translate_instance(wc.tx as f64, 0.0);
                            b_aff.pre_concatenate(&c_aff);
                            b_aff.transform_f32(&mut copy.coords);
                            out.push(copy);
                        }
                    }
                }
            }
            reverse = !reverse;
        }
        out
    }

    /// 第 `page` 页交给 G-code 生成器的路径（毫米，对应 `word.c.c(page)`）。
    pub fn machine_paths(&self, page: usize, canvas: &Canvas) -> Vec<Path> {
        self.machine_paths_for(page, canvas, false)
    }

    pub fn machine_paths_for(&self, page: usize, canvas: &Canvas, ebb: bool) -> Vec<Path> {
        if ebb {
            canvas.to_machine_mm_ebb(self.page_info.page_width, self.page_info.page_height, self.page_paths_px(page))
        } else {
            canvas.to_machine_mm(self.page_info.page_width, self.page_info.page_height, self.page_paths_px(page))
        }
    }

    /// 全部页交给 G-code 生成器的路径（对应 `k.getExportGcodeGenerator`）。
    pub fn all_machine_paths(&self, canvas: &Canvas) -> Vec<Vec<Path>> {
        self.all_machine_paths_for(canvas, false)
    }

    pub fn all_machine_paths_for(&self, canvas: &Canvas, ebb: bool) -> Vec<Vec<Path>> {
        (0..self.pages.len()).map(|i| self.machine_paths_for(i, canvas, ebb)).collect()
    }

    /// 导出为 `.word` JSON 字符串（对应 `word.c.l()`）。
    pub fn to_word_json(&self, dpi: i32) -> String {
        let safe_dpi = dpi.max(1) as f32;
        let px2mm = |px: f32| px / safe_dpi * 25.4_f32;
        let pi_str = serde_json::to_string(&self.page_info).unwrap_or_else(|_| "{}".into());
        let items: Vec<Value> = self
            .chars
            .iter()
            .map(|c| {
                json!({
                    "char": c.ch as i32,
                    "lineAlign": c.align,
                    "textSize": c.text_size,
                    "charSpace": px2mm(c.char_space_px),
                    "font": c.font_name,
                    "customFont": c.custom_font,
                    "lineHeight": c.line_height,
                })
            })
            .collect();
        let paras: Vec<Value> = self
            .paragraphs
            .iter()
            .filter(|p| !p.chars.is_empty())
            .map(|p| {
                json!({
                    "type": p.indent,
                    "indexs": p.chars,
                })
            })
            .collect();
        json!({
            "pageInfo": pi_str,
            "items": items,
            "paragraph": paras,
        })
        .to_string()
    }

    /// 从 `.word` JSON 字符串加载并排版（对应 `word.c.a(File)`）。
    pub fn from_word_json(ctx: &mut Ctx, json_str: &str, d: &DefaultConfig) -> Result<WordDoc, String> {
        const MAX_WORD_JSON_ITEMS: usize = 200_000;
        let root: Value = serde_json::from_str(json_str).map_err(|e| format!("解析 .word JSON 失败：{e}"))?;
        let pi_str = root.get("pageInfo").and_then(Value::as_str).ok_or("缺 pageInfo")?;
        let pi_val: Value = serde_json::from_str(pi_str).map_err(|e| format!("解析 pageInfo 失败：{e}"))?;
        let mut pi: PageInfo = from_value_with(pi_val, PageInfo::defaults(d)).map_err(|e| format!("pageInfo 字段错误：{e}"))?;
        sanitize_word_page_info(ctx, &mut pi);

        let items = root.get("items").and_then(Value::as_array).ok_or("缺 items")?;
        if items.len() > MAX_WORD_JSON_ITEMS {
            return Err(format!("文档字符数超出安全上限 ({MAX_WORD_JSON_ITEMS})"));
        }
        let fallback_font = ctx.fonts.file_names().next().ok_or("字体目录为空")?;
        let default_lh = ((ctx.mm2px(pi.page_height) - ctx.mm2px(pi.top_gap) - ctx.mm2px(pi.bottom_gap)) / pi.line_num.max(1) as f32).max(1.0);

        let mut raw_chars = Vec::with_capacity(items.len());
        for it in items {
            let cp = it.get("char").and_then(Value::as_i64).ok_or("缺 char")?;
            let ch = u16::try_from(cp).unwrap_or(0xFFFD);
            let raw_ts = it.get("textSize").and_then(Value::as_f64).unwrap_or(1.0) as f32;
            let text_size = if raw_ts.is_finite() && raw_ts > 0.0 { raw_ts.clamp(0.05, 10.0) } else { 1.0 };
            let raw_cs = it.get("charSpace").and_then(Value::as_f64).unwrap_or(1.0) as f32;
            let char_space = if raw_cs.is_finite() { raw_cs.clamp(-20.0, 200.0) } else { 1.0 };
            let raw_lh = it.get("lineHeight").and_then(Value::as_f64).unwrap_or(default_lh as f64) as f32;
            let line_h = if raw_lh.is_finite() && raw_lh > 0.0 { raw_lh.clamp(1.0, 4000.0) } else { default_lh };
            let font_name = it.get("font").and_then(Value::as_str).unwrap_or(&fallback_font).to_string();
            let align: WordLineAlign = it
                .get("lineAlign")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or(WordLineAlign::Left);

            let custom_font = it.get("customFont").and_then(Value::as_bool).unwrap_or_else(|| {
                !pi.font_path
                    .as_ref()
                    .is_some_and(|fp| fp.iter().any(|p| crate::fontlib::same_font_name(p, &font_name)))
            });

            // 严格照 标准 word.c 第 906~931 行顺序：a(textSize) -> c(charSpace) -> a(pi, lineHeight) -> a(font)
            let mut wc = WordChar {
                ch,
                align,
                text_size,
                char_space_px: ctx.mm2px(char_space),
                rand_space_px: 0.0,
                font_name: String::new(),
                font_id: 0,
                custom_font,
                line_height: 0.0,
                has_glyph: false,
                local_path: None,
                d: 0.0,
                o: 0.0,
                tx: 0.0,
            };
            wc.update_metrics(ctx, &pi, line_h);
            let fid = ctx.fonts.load(&font_name).or_else(|| ctx.fonts.load(&fallback_font)).ok_or("无法加载字体")?;
            wc.set_font(ctx, fid);
            raw_chars.push(wc);
        }

        let mut paragraphs = Vec::new();
        if let Some(pa) = root.get("paragraph").and_then(Value::as_array) {
            for p in pa {
                let indent = sanitize_paragraph_indent(
                    p.get("type")
                        .and_then(|v| serde_json::from_value(v.clone()).ok())
                        .unwrap_or_default(),
                );
                let mut indices = Vec::new();
                if let Some(arr) = p.get("indexs").and_then(Value::as_array) {
                    for v in arr {
                        let Some(idx) = v.as_i64() else { break };
                        if idx == -1 {
                            break;
                        }
                        if idx >= 0 && (idx as usize) < raw_chars.len() {
                            indices.push(idx as usize);
                        }
                    }
                }
                paragraphs.push(WordParagraph { chars: indices, indent });
            }
        }

        let mut covered_set = vec![false; raw_chars.len()];
        let mut unique_covered = 0usize;
        for p in &mut paragraphs {
            p.chars.retain(|&idx| {
                if idx < covered_set.len() && !covered_set[idx] {
                    covered_set[idx] = true;
                    unique_covered += 1;
                    true
                } else {
                    false
                }
            });
        }
        paragraphs.retain(|p| !p.chars.is_empty());
        if paragraphs.is_empty() || unique_covered < raw_chars.len() {
            let mut cur_indices = Vec::new();
            for (idx, wc) in raw_chars.iter().enumerate() {
                if covered_set[idx] {
                    if !cur_indices.is_empty() {
                        paragraphs.push(WordParagraph { chars: std::mem::take(&mut cur_indices), indent: ParagraphIndent::default() });
                    }
                    continue;
                }
                cur_indices.push(idx);
                if wc.ch == '\n' as u16 || wc.ch == '\x0C' as u16 {
                    paragraphs.push(WordParagraph { chars: std::mem::take(&mut cur_indices), indent: ParagraphIndent::default() });
                }
            }
            if !cur_indices.is_empty() {
                paragraphs.push(WordParagraph { chars: cur_indices, indent: ParagraphIndent::default() });
            }
        }

        let mut doc = WordDoc::new(ctx, pi);
        doc.chars = raw_chars;
        doc.paragraphs = paragraphs;
        doc.relayout(ctx, 0, false);
        Ok(doc)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::fontlib::FontLib;
    use crate::Rngs;
    use bh_config::model::{FontsSetData, LineAlign};
    use bh_gfont::{write_v4, FontKind, Glyph, Header, DEFAULT_MAKER};

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..")
    }

    fn make_temp_fonts_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bh_word_fonts_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let make_glyph = |ch: char| Glyph {
            ch: ch as u16,
            coords: vec![-30.0, -40.0, 30.0, -40.0, 0.0, -60.0, 0.0, 20.0],
            types: vec![0, 1, 0, 1],
        };
        let glyphs_a: Vec<Glyph> = ['甲', '乙', '丙', '丁', '戊', '你', '好'].into_iter().map(make_glyph).collect();
        let glyphs_b: Vec<Glyph> = ['甲', '乙', '丙', '丁', '戊', '你'].into_iter().map(make_glyph).collect();
        for (file, disp, gls) in [("font_a.gfont", "测试甲体", &glyphs_a), ("font_b.gfont", "测试乙体", &glyphs_b)] {
            let hdr = Header {
                version: 4,
                e: DEFAULT_MAKER.into(),
                kind: FontKind::Chinese2500,
                name: disp.into(),
                author: "单元测试".into(),
                c: String::new(),
                size: 100,
                glyph_count: gls.len() as i32,
                n: String::new(),
                o: String::new(),
            };
            std::fs::write(dir.join(file), write_v4(&hdr, gls).unwrap()).unwrap();
        }
        dir
    }

    /// 翻页时光标放到该页第一个字前。
    #[test]
    fn page_first_cursor_points_at_first_char_of_page() {
        let fonts_dir = make_temp_fonts_dir("pagecursor");
        let d = DefaultConfig::default();
        let mut fonts = FontLib::open(&fonts_dir).unwrap();
        let names: Vec<String> = fonts.file_names().collect();
        let fs = FontsSetData::defaults(&d);
        let mut rng = Rngs::with_seed(20261201);
        let mut pi = PageInfo::default_word_papers(&d).into_iter().next().unwrap();
        pi.font_path = Some(names.clone());
        pi.font_chance = Some(vec![20; names.len()]);
        pi.line_num = 2;
        let mut doc = {
            let mut ctx = Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi: 96 };
            WordDoc::new(&mut ctx, pi)
        };
        let fmt = WordContentFormat {
            charset: Some("GBK".into()),
            auto_gp: false,
            gp_num: 1,
            first_line_align: Some(LineAlign::Left),
            extra: Default::default(),
        };
        {
            let mut ctx = Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi: 96 };
            doc.insert_formatted_text(&mut ctx, 0, "甲\n乙\n丙\n丁\n戊", &fmt, 1.0, 1.0);
        }
        assert!(doc.page_count() >= 2, "每页 2 行，5 段应分成多页");
        assert_eq!(doc.page_first_cursor(0), 0);
        let p1 = doc.page_first_cursor(1);
        assert!(p1 > 0 && p1 < doc.chars.len());
        assert_eq!(doc.page_of_char(p1), 1);
        assert_eq!(doc.page_of_char(p1 - 1), 0);
        assert_eq!(doc.page_first_cursor(99), doc.chars.len());
        let _ = std::fs::remove_dir_all(&fonts_dir);
    }

    #[test]
    fn word_wysiwyg_editing_selection_formatting_and_hit_test() {
        let root = repo_root();
        let fonts_dir = make_temp_fonts_dir("wysiwyg");
        let d = DefaultConfig::load(root.join("app/default.properties")).unwrap_or_default();
        let mut fonts = FontLib::open(&fonts_dir).unwrap();
        let names: Vec<String> = fonts.file_names().collect();
        assert_eq!(names.len(), 2);
        let fs = FontsSetData::defaults(&d);
        let mut rng = Rngs::with_seed(20261201);
        let dpi = 96;

        let mut pi = PageInfo::default_word_papers(&d).into_iter().next().unwrap();
        pi.font_path = Some(names.clone());
        pi.font_chance = Some(vec![20; names.len()]);

        let mut doc = {
            let mut ctx = Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi };
            WordDoc::new(&mut ctx, pi)
        };

        let fmt = WordContentFormat {
            charset: Some("GBK".into()),
            auto_gp: true,
            gp_num: 2,
            first_line_align: Some(LineAlign::Tab),
            extra: Default::default(),
        };
        let end_cur = {
            let mut ctx = Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi };
            doc.insert_formatted_text(&mut ctx, 0, "  甲乙丙\n  丁戊", &fmt, 1.2, 1.0)
        };
        assert_eq!(doc.plain_text(), "\t\t甲乙丙\n\t\t丁戊");
        assert_eq!(end_cur, doc.chars.len());
        assert_eq!(doc.paragraphs.len(), 2);

        {
            let mut ctx = Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi };
            doc.set_range_text_size(&mut ctx, 2, 5, 1.5);
            doc.set_range_char_space(&mut ctx, 2, 5, 2.5);
            doc.set_selection_line_align(&mut ctx, 2, 5, 2, WordLineAlign::Center);
            doc.set_selection_paragraphs_indent(
                &mut ctx,
                2,
                5,
                2,
                ParagraphIndent {
                    left_value: 8.0,
                    right_value: 4.0,
                    spe_type: 1,
                    spe_value: 6.0,
                },
            );
            doc.set_range_font(&mut ctx, 2, 4, &names[1]);
        }

        let style = doc.selection_style(2, 5, 2, dpi);
        assert!((style.text_size_pct - 150.0).abs() < 0.2);
        assert!((style.char_space_mm - 2.5).abs() < 0.05);
        assert_eq!(style.align, WordLineAlign::Center);
        assert_eq!(style.indent.left_value, 8.0);
        assert_eq!(style.indent.spe_type, 1);

        let geom = doc.page_geom_mm(0, dpi).expect("第 0 页几何快照");
        assert!(!geom.lines.is_empty());
        let first_char = &geom.lines[0].chars[2];
        let hit_left = doc.hit_test_page_mm(0, first_char.x_mm + 0.05, first_char.y_mm + geom.line_h_mm * 0.5, dpi);
        assert_eq!(hit_left, first_char.index);

        // 跨换行删除应合并自然段且 .word JSON 往返一致
        {
            let mut ctx = Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi };
            doc.delete_range(&mut ctx, 5, 8);
        }
        assert_eq!(doc.plain_text(), "\t\t甲乙丙丁戊");
        assert_eq!(doc.paragraphs.len(), 1);

        let saved = doc.to_word_json(dpi);
        let reloaded = {
            let mut ctx = Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi };
            WordDoc::from_word_json(&mut ctx, &saved, &d).expect("from_word_json")
        };
        assert_eq!(reloaded.plain_text(), doc.plain_text());

        // 专项验证：auto_gp + Left 仅缩进后续段而不缩进首行；!auto_gp 不加任何制表符；
        // set_selection_line_align 仅原地改行/字横移而不重摇字形随机变形。
        let fmt_left = WordContentFormat {
            charset: Some("GBK".into()),
            auto_gp: true,
            gp_num: 2,
            first_line_align: Some(LineAlign::Left),
            extra: Default::default(),
        };
        let mut d_left = {
            let mut ctx = Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi };
            let mut d0 = WordDoc::new(&mut ctx, PageInfo::default_word_papers(&d)[0].clone());
            d0.page_info.font_path = Some(names.clone());
            d0.page_info.font_chance = Some(vec![20; names.len()]);
            d0.insert_formatted_text(&mut ctx, 0, "  甲乙丙\n  丁戊", &fmt_left, 1.0, 1.0);
            d0
        };
        assert_eq!(d_left.plain_text(), "甲乙丙\n\t\t丁戊");

        let fmt_no_gp = WordContentFormat {
            charset: Some("GBK".into()),
            auto_gp: false,
            gp_num: 2,
            first_line_align: Some(LineAlign::Tab),
            extra: Default::default(),
        };
        let d_raw = {
            let mut ctx = Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi };
            let mut d0 = WordDoc::new(&mut ctx, PageInfo::default_word_papers(&d)[0].clone());
            d0.page_info.font_path = Some(names.clone());
            d0.page_info.font_chance = Some(vec![20; names.len()]);
            d0.insert_formatted_text(&mut ctx, 0, "  甲乙丙\n  丁戊", &fmt_no_gp, 1.0, 1.0);
            d0
        };
        assert_eq!(d_raw.plain_text(), "  甲乙丙\n  丁戊");

        let before_coords: Vec<Vec<f32>> = d_left
            .chars
            .iter()
            .map(|c| c.local_path.as_ref().map(|p| p.coords.clone()).unwrap_or_default())
            .collect();
        let before_tx = d_left.pages[0].lines[0].line_tx;
        {
            let mut ctx = Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi };
            d_left.set_selection_line_align(&mut ctx, 0, 3, 0, WordLineAlign::Right);
        }
        let after_coords: Vec<Vec<f32>> = d_left
            .chars
            .iter()
            .map(|c| c.local_path.as_ref().map(|p| p.coords.clone()).unwrap_or_default())
            .collect();
        assert_eq!(before_coords, after_coords, "切换行对齐不得重摇字符字形");
        assert!(d_left.pages[0].lines[0].line_tx > before_tx, "右对齐应原地增大行首横移");
        assert_eq!(reloaded.paragraphs[0].indent.left_value, 8.0);
        let _ = std::fs::remove_dir_all(&fonts_dir);
    }

    #[test]
    fn missing_chars_report_matches_java_clipboard_format() {
        let fonts_dir = make_temp_fonts_dir("missing");
        let mut fonts = FontLib::open(&fonts_dir).unwrap();
        let selected: Vec<String> = fonts.file_names().collect();
        let report = fonts.inspect_missing_chars(&selected, "你好\u{0E01}\u{0E02}");
        assert_eq!(report.common_missing, "\u{0E01}\u{0E02}");
        let clip = report.clipboard_text();
        assert!(clip.contains("测试甲体：\n\u{0E01}\u{0E02}"), "clip={clip}");
        assert!(clip.contains("测试乙体：\n好\u{0E01}\u{0E02}"), "clip={clip}");
        let _ = std::fs::remove_dir_all(&fonts_dir);
    }

    #[test]
    fn word_mid_paragraph_insert_split_prepend_and_custom_font_survive_process() {
        let root = repo_root();
        let fonts_dir = make_temp_fonts_dir("split_font");
        let d = DefaultConfig::load(root.join("app/default.properties")).unwrap_or_default();
        let mut fonts = FontLib::open(&fonts_dir).unwrap();
        let names: Vec<String> = fonts.file_names().collect();
        let fs = FontsSetData::defaults(&d);
        let mut rng = Rngs::with_seed(99);
        let dpi = 96;

        let mut pi = PageInfo::default_word_papers(&d).into_iter().next().unwrap();
        // 默认纸张池仅含 font_a，之后给单个字显式指定 font_b，验证 process() 不会冲掉单字专属字体
        pi.font_path = Some(vec![names[0].clone()]);
        pi.font_chance = Some(vec![20]);

        let mut doc = {
            let mut ctx = Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi };
            WordDoc::new(&mut ctx, pi)
        };
        {
            let mut ctx = Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi };
            doc.insert_text(&mut ctx, 0, "甲乙丙丁", 1.0, 1.0, None);
            // 在 pos=0 前插字符、在段中插入 '\n' 拆段：段落字符下标必须严格递增且拆成两段
            doc.insert_text(&mut ctx, 0, "戊", 1.0, 1.0, None);
            doc.insert_text(&mut ctx, 3, "\n", 1.0, 1.0, None);
            assert_eq!(doc.plain_text(), "戊甲乙\n丙丁");
            assert_eq!(doc.paragraphs.len(), 2);
            assert_eq!(doc.paragraphs[0].chars, vec![0, 1, 2, 3]);
            assert_eq!(doc.paragraphs[1].chars, vec![4, 5]);

            doc.set_range_font(&mut ctx, 1, 2, &names[1]);
            assert_eq!(doc.chars[1].font_name, names[1]);
            doc.process(&mut ctx);
            assert_eq!(doc.chars[1].font_name, names[1], "process() 必须保留用户单独指定的单字字体");
            assert_eq!(doc.chars[0].font_name, names[0]);
        }
        let _ = std::fs::remove_dir_all(&fonts_dir);
    }
}
