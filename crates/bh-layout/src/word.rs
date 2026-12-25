//! 文字页排版：分行、分页、编辑和选区。
//!
//! 文字页支持逐字字号比例/字间距/字体、左/居中/右/分散对齐、段落缩进（无 / 首行缩进 / 悬挂缩进 + 文本前后缩进）、
//! 换行符 `\n`、分页符 `\f`、制表符 `\t`，输出时奇偶行蛇形折返（偶数行从左到右，奇数行从右到左），并支持 `.word` 文件读写。

use bh_config::model::{LineAlign, PageInfo, WordContentFormat};
use bh_config::{from_value_with, DefaultConfig};
use bh_gcode::{Path, Src};
use bh_svg::affine::Affine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;

use crate::geom::{self, Rect};
use crate::layout::{in_set, Ctx, FontPick};
use crate::morph::Wave;
use crate::page::Canvas;
use crate::rng::Rngs;

const NO_LINE_START: &str = ",，;；.。!！?？>》}}]】)）、……”°%：:\n";

thread_local! {
    static JAVA_QUIRKS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// 只给逐位对照的测试用，界面和导出都不要调：在当前线程上把文字页下面几处
/// 有意的修正换回原实现原来的算法，好让对照用例在随机数消耗、字形、蛇形顺序上继续逐位比。换回去的有：
/// 制表符/空格附加宽度不按毫米换算、居中漏加左缩进、行宽含末字间距和换行符推进、只按宽度断行（不整词换行、
/// 行尾空格挪到下一行、连续标点不限个数挂行尾）、排满整页后多一张空页；
/// 随机数照原实现全走 `ctx.rng`：抽字体和抖动共用一个随机源、重排不从文档自己的抖动起点重抽、首字位移和整行起伏在
/// 行尾抽、刷新时换字体先多重算一遍字形；插在文末一律左对齐；缩进不夹到纸上；空字形的字不更新宽度；
/// 光标在文末空行时改对齐/缩进照旧改到上一段。
#[doc(hidden)]
pub fn set_java_quirks(on: bool) {
    JAVA_QUIRKS.with(|q| q.set(on));
}

pub(crate) fn java_quirks() -> bool {
    JAVA_QUIRKS.with(|q| q.get())
}

/// `word.entites.LineAlign`：文字页行对齐方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WordLineAlign {
    Left,
    Center,
    Right,
    Disperse,
}

/// `word.entites.f`：段落缩进设置。
///
/// 缺字段时按 0 补（`#[serde(default)]`）：旧文件或别的程序写的 `.word` 少一个键，以前整个 `type` 解析失败，
/// 这一段的缩进全变成 0。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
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
    /// 字符间距。
    pub char_space_px: f32,
    /// 随机字距增量。
    pub rand_space_px: f32,
    pub font_name: String,
    /// 打开 `.word` 时这个字指定的字体在字体目录里找不到、临时换成了 `font_name` 的替代字体：这里记原来的名字，
    /// 存盘写它（不然存一次就把原字体永久换掉，字体装回来也找不回）。用户自己改字体、重抽字体时清掉。
    pub orig_font: Option<String>,
    pub font_id: usize,
    /// 用户是否显式为该字符指定了专属字体（为 `true` 时整篇重排 `refresh_fonts` 不覆盖其 `font_id`，仅刷新随机微调）。
    pub custom_font: bool,
    pub line_height: f32,
    pub has_glyph: bool,
    pub local_path: Option<Path>,
    /// 字形占位宽。
    pub d: f32,
    /// 布局推进宽。
    pub o: f32,
    /// 行内 x 偏移。
    pub tx: f32,
}

impl WordChar {
    fn advance(&self) -> f32 {
        (self.o + (self.char_space_px + self.rand_space_px)).max(0.0)
    }

    /// 更新行高、抽一次 `randomSpace` 并重算字形。
    fn update_metrics(&mut self, ctx: &mut Ctx, pi: &PageInfo, line_h: f32) {
        self.line_height = line_h;
        let sp = ctx.mm2px(pi.space);
        self.rand_space_px = sp * ctx.rand_range(&ctx.fs.random_space);
        self.rebuild_glyph(ctx);
    }

    /// 切换字体并重算字形。
    fn set_font(&mut self, ctx: &mut Ctx, fid: usize) {
        self.bind_font(ctx, fid);
        self.rebuild_glyph(ctx);
    }

    /// 只换字体、不重算字形（不消耗随机数）：马上就要 [`Self::update_metrics`] 重算时用。
    fn bind_font(&mut self, ctx: &mut Ctx, fid: usize) {
        self.font_id = fid;
        self.font_name = ctx.fonts.font(fid).name.clone();
        self.has_glyph = ctx.fonts.font(fid).glyph_path(self.ch).is_some();
    }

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
            if fs.morph.is_some() {
                let cur = ctx.fonts.font(self.font_id).cursive();
                let text = crate::layout::char_kind(self.ch) == bh_gcode::path::SrcKind::Text;
                crate::morph::glyph(ctx, &mut p, font_d * scale, text, cur, self.ch as i64);
            }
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
                // 字库里有这个字但字形是空的（包围盒 NaN）：按空格宽排，和表格页、笔记页一样。
                // 原实现不更新 d、o，留着上一次的宽度（新字是 0），这个字后面的字会压到它身上
                if !java_quirks() {
                    let add = ctx.mm2px(fs.space_width_add);
                    self.d = self.line_height * self.text_size * 0.3_f32 + add;
                    self.o = self.d;
                }
            }
        } else {
            self.local_path = None;
            match self.ch {
                // 附加宽度是毫米（设置里写的「制表符增量 (mm)」，笔记页、表格页也按毫米换算）。
                // 原实现文字页这里直接加了毫米数当像素，96 dpi 下只有该有宽度的 1/3.78；同函数的 widthAdd 是换算过的
                x if x == '\t' as u16 => {
                    let add = if java_quirks() { fs.tab_width_add } else { ctx.mm2px(fs.tab_width_add) };
                    self.d = self.line_height * self.text_size * 0.3_f32 * 2.0_f32 + add;
                    self.o = self.d;
                }
                x if x == '\n' as u16 || x == '\x0C' as u16 => {
                    self.d = self.line_height * 0.5_f32;
                    self.o = 0.0;
                }
                _ => {
                    let add = if java_quirks() { fs.space_width_add } else { ctx.mm2px(fs.space_width_add) };
                    self.d = self.line_height * self.text_size * 0.3_f32 + add;
                    self.o = self.d;
                }
            }
        }
    }
}

/// 撤销用的一个字：文字和它自己的格式，不含排版算出来的位置、字形。
#[derive(Debug, Clone, PartialEq)]
pub struct WordMark {
    pub ch: u16,
    align: WordLineAlign,
    text_size: f32,
    char_space_px: f32,
    font_name: Arc<str>,
    orig_font: Option<Arc<str>>,
    custom_font: bool,
    /// 所在段落的缩进。
    indent: ParagraphIndent,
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
    /// 这一行抽到的随机首字位移（已含在 `line_tx` 里）。原地改对齐时沿用它，不重抽
    first_pos: f32,
    wave: Wave,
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

/// 文字页文档。
#[derive(Debug, Clone)]
pub struct WordDoc {
    pub page_info: PageInfo,
    pub chars: Vec<WordChar>,
    pub paragraphs: Vec<WordParagraph>,
    pub current_indent: ParagraphIndent,
    /// 光标停在文末空行（最后一个字是换行/分页符，或文档是空的）时设的行对齐：那里还没有字可改，
    /// 记下来给接着打的字用。在已有的字上改对齐时清成 `None`。
    pub current_align: Option<WordLineAlign>,
    pages: Vec<WordPage>,
    fonts: FontPick,
    /// 抖动（随机字距、字形缩放旋转、Y 向抖动、首字位移）的随机源起点。每次重排都从这里重新抽，
    /// 同一份文字不管是一次贴进来的还是一个字一个字打出来的，抖动都一样；只有 [`Self::process`]（刷新）
    /// 或 [`Self::set_jitter_seed`] 换起点后才变。不写进 `.word`。
    jitter: Rngs,
    /// 给新字（和刷新时）抽字体用的随机源，跟着插入一直往下走，不随每次编辑重置。
    /// 以前和抖动共用一个每次编辑都重新播种的随机源，一个字一个字地打，每次抽到的都是同一款字体。不写进 `.word`。
    pick: Rngs,
    /// 纸张字体名单里有找不到的、被换成替代字体时，换之前的名单（存盘写它，不把替代字体写死进文件）。
    orig_font_path: Option<Vec<String>>,
}

/// 整理纸张参数。字体名单里有字体目录找不到、被换成替代字体的，返回换之前的名单，否则 `None`。
fn sanitize_word_page_info(ctx: &mut Ctx, page_info: &mut PageInfo) -> Option<Vec<String>> {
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
        let orig = page_info.font_path.replace(resolved);
        page_info.font_chance = Some(chances);
        orig.filter(|o| Some(o) != page_info.font_path.as_ref())
    } else if let Some(first) = ctx.fonts.file_names().next() {
        page_info.font_path = Some(vec![first]);
        page_info.font_chance = Some(vec![20]);
        None
    } else {
        page_info.font_path = Some(Vec::new());
        page_info.font_chance = Some(Vec::new());
        None
    }
}

/// 段落缩进夹到纸上（像素）：左缩进不往左超出左边距，右缩进不往右超出右边距，左右合计至少给一行留一个字宽
/// （超了先压右缩进，再压左缩进）。缩进在 [`sanitize_paragraph_indent`] 里只夹到 ±500mm，超大或负的缩进以前
/// 照样排，字写到纸外面；左右缩进加起来比可写宽度还大时每个字单独占一行，也照样冲出右边。
fn clamp_indent_px(left: f32, right: f32, avail_w: f32, char_w: f32, left_margin: f32, right_margin: f32) -> (f32, f32) {
    if java_quirks() {
        return (left, right);
    }
    let l = left.max(-left_margin);
    let r = right.max(-right_margin);
    let room = (avail_w - char_w).max(0.0);
    if l + r <= room {
        return (l, r);
    }
    let r2 = (room - l).max(-right_margin).min(r);
    let l2 = (room - r2).min(l).max(-left_margin);
    (l2, r2)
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
    ///
    /// 抖动的随机源起点取 `ctx.rng` 现在的状态（之后的编辑不再看传进来的随机源，见 [`Self::relayout`]）；
    /// 抽字体的随机源也从它派生一个，之后跟着插入往下走。
    pub fn new(ctx: &mut Ctx, mut page_info: PageInfo) -> WordDoc {
        let orig_font_path = sanitize_word_page_info(ctx, &mut page_info);
        let fonts = FontPick::new(ctx, &page_info);
        let left_px = ctx.mm2px(page_info.left_gap);
        let top_px = ctx.mm2px(page_info.top_gap);
        let pick_seed = ctx.rng.jb.clone().next_long() ^ 0x5DEE_CE66_D1CE_4E5B;
        WordDoc {
            page_info,
            chars: Vec::new(),
            paragraphs: Vec::new(),
            current_indent: ParagraphIndent::default(),
            current_align: None,
            pages: vec![WordPage { lines: Vec::new(), left_px, top_px }],
            fonts,
            jitter: ctx.rng.clone(),
            pick: Rngs::with_seed(pick_seed),
            orig_font_path,
        }
    }

    /// 换抖动的随机源起点（不重排；接着调 [`Self::relayout`] 或别的编辑操作生效）。
    /// 调用方想让文档跟某个保存下来的种子走（比如每页各自的「刷新」种子）时用。
    pub fn set_jitter_seed(&mut self, seed: i64) {
        self.jitter = Rngs::with_seed(seed);
    }

    /// 给字 `ch` 抽字体：用文档自己的抽字体随机源，不动 `ctx.rng`。
    fn pick_font(&mut self, ctx: &mut Ctx, ch: u16) -> Option<usize> {
        if java_quirks() {
            return self.fonts.pick(ctx, ch);
        }
        std::mem::swap(&mut *ctx.rng, &mut self.pick);
        let r = self.fonts.pick(ctx, ch);
        std::mem::swap(&mut *ctx.rng, &mut self.pick);
        r
    }

    /// 光标停在文末空行上（没有选区、光标在最后、最后一个字是换行/分页符）：那一行还没有字。
    fn at_trailing_empty_line(&self, start: usize, end: usize, cursor: usize) -> bool {
        start >= end
            && cursor >= self.chars.len()
            && self.chars.last().is_some_and(|c| c.ch == '\n' as u16 || c.ch == '\x0C' as u16)
    }

    /// 在文末空行上接着打的字用什么对齐：刚设过的，没设过就跟上一段。
    fn trailing_align(&self) -> WordLineAlign {
        self.current_align.or(self.chars.last().map(|c| c.align)).unwrap_or(WordLineAlign::Left)
    }

    pub fn line_height_px(&self, ctx: &Ctx) -> f32 {
        let n = self.page_info.line_num.max(1) as f32;
        (ctx.mm2px(self.page_info.page_height) - ctx.mm2px(self.page_info.top_gap) - ctx.mm2px(self.page_info.bottom_gap)) / n
    }

    /// 在末尾（或指定下标）插入文本并排版。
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
        // 插入处后面有字就跟它；插在最后：前一个字不是换行/分页符时跟前一个字（同一段接着打），
        // 在文末空行（或空文档）上用「当前对齐」，没设过就沿用上一段的，和缩进一样。原实现插在最后一律左对齐，居中的段落接着打字、折到下一行就变回左对齐
        let base_align = match self.chars.get(pos) {
            Some(c) => c.align,
            None if java_quirks() => WordLineAlign::Left,
            None => match pos.checked_sub(1).map(|i| &self.chars[i]) {
                Some(prev) if prev.ch != '\n' as u16 && prev.ch != '\x0C' as u16 => prev.align,
                _ => self.trailing_align(),
            },
        };
        let line_h = self.line_height_px(ctx);
        if !line_h.is_finite() || line_h <= 0.0 || self.page_info.page_width <= self.page_info.left_gap + self.page_info.right_gap {
            return;
        }
        let pi = self.page_info.clone();

        let mut added = Vec::new();
        for (i, ch) in clean.encode_utf16().enumerate() {
            let Some(fid) = self.pick_font(ctx, ch) else {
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
                orig_font: None,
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
        let mut char_indent = self.char_indents();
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

    /// 每个字所在段落的缩进。
    fn char_indents(&self) -> Vec<ParagraphIndent> {
        let mut v = vec![self.current_indent; self.chars.len()];
        for p in &self.paragraphs {
            for &i in &p.chars {
                if let Some(x) = v.get_mut(i) {
                    *x = p.indent;
                }
            }
        }
        v
    }

    /// 全文的字和格式，撤销时拿来比出改了哪一段。
    pub fn marks(&self) -> Vec<WordMark> {
        // 一篇里就几款字体：名字共用一份，不给每个字各存一遍
        let mut names: Vec<Arc<str>> = Vec::new();
        let mut name = |s: &str| match names.iter().find(|n| &***n == s) {
            Some(n) => n.clone(),
            None => {
                names.push(s.into());
                names.last().unwrap().clone()
            }
        };
        let one = |(c, indent): (&WordChar, ParagraphIndent)| WordMark {
            ch: c.ch,
            align: c.align,
            text_size: c.text_size,
            char_space_px: c.char_space_px,
            font_name: name(&c.font_name),
            orig_font: c.orig_font.as_deref().map(&mut name),
            custom_font: c.custom_font,
            indent,
        };
        self.chars.iter().zip(self.char_indents()).map(one).collect()
    }

    /// 撤销、重做：把第 `at` 个字起的 `len` 个换成 `marks`，重排。
    pub fn put_marks(&mut self, ctx: &mut Ctx, at: usize, len: usize, marks: &[WordMark]) {
        let at = at.min(self.chars.len());
        let end = (at + len).min(self.chars.len());
        let mut indents = self.char_indents();
        let mut add = Vec::with_capacity(marks.len());
        for m in marks {
            // 字体后来删了：重新抽一款
            let had = ctx.fonts.load(&m.font_name);
            let Some(fid) = had.or_else(|| self.pick_font(ctx, m.ch)) else { continue };
            let mut c = WordChar {
                ch: m.ch,
                align: m.align,
                text_size: m.text_size,
                char_space_px: m.char_space_px,
                rand_space_px: 0.0,
                font_name: String::new(),
                orig_font: m.orig_font.as_deref().map(Into::into).filter(|_| had.is_some()),
                font_id: fid,
                custom_font: m.custom_font && had.is_some(),
                line_height: 0.0,
                has_glyph: false,
                local_path: None,
                d: 0.0,
                o: 0.0,
                tx: 0.0,
            };
            c.bind_font(ctx, fid);
            add.push((c, m.indent));
        }
        let (chars, ind): (Vec<_>, Vec<_>) = add.into_iter().unzip();
        self.chars.splice(at..end, chars);
        indents.splice(at..end, ind);
        self.rebuild_paragraphs_from_char_indents(&indents);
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

    /// 字符下标 → 段落号的表（一个字不在任何段落里是 `usize::MAX`；同一个字出现在几个段落里取第一个，和
    /// [`Self::paragraph_of`] 一样）。重排时每行都要查段落，逐段 `contains` 是 O(字数)，整篇重排就成了 O(字数²)，
    /// 长文档每敲一个字都要卡一下；先建表，每次查是 O(1)。段落是公开字段，调用方可能直接改，所以每次重排现建，不缓存。
    fn paragraph_table(&self) -> Vec<usize> {
        let mut t = vec![usize::MAX; self.chars.len()];
        for (pi, p) in self.paragraphs.iter().enumerate() {
            for &i in &p.chars {
                if let Some(slot) = t.get_mut(i) {
                    if *slot == usize::MAX {
                        *slot = pi;
                    }
                }
            }
        }
        t
    }

    /// 行里最后一个要写出来的字（不是换行/分页符、行尾空白）在 `indices` 里的位置。
    fn last_visible(&self, indices: &[usize]) -> Option<usize> {
        indices.iter().rposition(|&i| {
            let c = self.chars[i].ch;
            !(c == '\n' as u16 || c == '\x0C' as u16 || c == '\t' as u16 || crate::jchar::is_space_char(c))
        })
    }

    /// 行的可见宽度：第一个字起点到最后一个可见字的字形右边，不含这个字后面的字间距、行尾空白和换行/分页符的推进；
    /// 另返回分散对齐要摊开的空档数（最后一个可见字之前、推进不为 0 的字数）。
    /// 原实现把所有字的推进都加进去，右对齐/居中整行往左偏一个字间距加一个换行符的推进，分散对齐右边对不齐。
    fn line_extent(&self, indices: &[usize]) -> (f32, i32) {
        if java_quirks() {
            let used = indices.iter().map(|&i| self.chars[i].advance()).sum();
            let gaps = indices.len() as i32 - 1 - indices.iter().filter(|&&i| self.chars[i].o == 0.0).count() as i32;
            return (used, gaps);
        }
        let Some(lv) = self.last_visible(indices) else {
            return (0.0, 0);
        };
        let before = &indices[..lv];
        let used = before.iter().map(|&i| self.chars[i].advance()).sum::<f32>() + self.chars[indices[lv]].o.max(0.0);
        let gaps = before.iter().filter(|&&i| self.chars[i].o != 0.0).count() as i32;
        (used, gaps)
    }

    /// 第 `i` 个字是不是英文单词的一部分：拉丁字母数字，或夹在两个字母数字之间的连字符、撇号（well-known、don't）。
    fn word_char_at(&self, i: usize) -> bool {
        let c = self.chars[i].ch;
        if crate::layout::is_word_unit(c) {
            return true;
        }
        if c != '-' as u16 && c != '\'' as u16 && c != '’' as u16 {
            return false;
        }
        let at = |j: Option<usize>| j.and_then(|j| self.chars.get(j)).is_some_and(|w| crate::layout::is_word_unit(w.ch));
        at(i.checked_sub(1)) && at(Some(i + 1))
    }

    /// 按对齐方式算整行的横移和逐字 x，写回 `chars[i].tx`，返回行横移（不含随机首字位移）。
    fn place_line(&mut self, indices: &[usize], align: WordLineAlign, avail_w: f32, left_ind_px: f32, right_ind_px: f32) -> f32 {
        let (used_w, gaps) = self.line_extent(indices);
        let line_tx = match align {
            WordLineAlign::Left | WordLineAlign::Disperse => left_ind_px,
            // 居中是在左右缩进之间居中：起点要加上左缩进。原实现漏加，有左缩进/首行缩进的居中行整体偏左
            WordLineAlign::Center if java_quirks() => (avail_w - used_w - left_ind_px - right_ind_px) / 2.0_f32,
            WordLineAlign::Center => left_ind_px + (avail_w - used_w - left_ind_px - right_ind_px) / 2.0_f32,
            WordLineAlign::Right => avail_w - used_w - right_ind_px,
        };
        let extra = if align == WordLineAlign::Disperse && gaps > 0 {
            (avail_w - used_w - left_ind_px - right_ind_px) / gaps as f32
        } else {
            0.0
        };
        let mut pos_x = 0.0_f32;
        for &i in indices {
            self.chars[i].tx = pos_x;
            pos_x += self.chars[i].advance() + extra;
        }
        line_tx
    }

    /// 第 `cur_para` 段里一行的左右缩进（像素）：文本前后缩进加首行/悬挂缩进（和上一行同段是悬挂，否则是首行），
    /// 再夹到纸上（[`clamp_indent_px`]，一个字宽按行高算）。
    fn line_indent_px(&self, ctx: &Ctx, cur_para: usize, prev_para: Option<usize>, avail_w: f32, line_h: f32) -> (f32, f32) {
        let ind = self.paragraphs[cur_para].indent;
        let spe_mm = if Some(cur_para) == prev_para {
            if ind.spe_type == 2 { ind.spe_value } else { 0.0 }
        } else if ind.spe_type == 1 {
            ind.spe_value
        } else {
            0.0
        };
        let left = ctx.mm2px(ind.left_value) + ctx.mm2px(spe_mm);
        let right = ctx.mm2px(ind.right_value);
        clamp_indent_px(left, right, avail_w, line_h, ctx.mm2px(self.page_info.left_gap), ctx.mm2px(self.page_info.right_gap))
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
        self.orig_font_path = sanitize_word_page_info(ctx, &mut page_info);
        self.fonts = FontPick::new(ctx, &page_info);
        self.page_info = page_info;
        self.relayout(ctx, 0, refresh_fonts);
    }

    /// 当外部重新扫描/删除 `.gfont` 字库后，安全重绑纸张字体池与全文字符的 `font_id`，防止已删字体下标越界崩溃。
    /// 打开时被替换掉的字体（纸张字体名单和单个字的）先按原名找，装回来了就换回去。
    pub fn rebind_fonts(&mut self, ctx: &mut Ctx) {
        let mut pi = self.page_info.clone();
        if let Some(orig) = &self.orig_font_path {
            pi.font_path = Some(orig.clone());
        }
        self.orig_font_path = sanitize_word_page_info(ctx, &mut pi);
        self.fonts = FontPick::new(ctx, &pi);
        self.page_info = pi;

        let first_name = ctx.fonts.file_names().next();
        let default_fid = first_name.and_then(|n| ctx.fonts.load(&n));

        for i in 0..self.chars.len() {
            let orig = self.chars[i].orig_font.clone();
            if let Some(fid) = orig.as_deref().and_then(|n| ctx.fonts.load(n)) {
                self.chars[i].set_font(ctx, fid);
                self.chars[i].orig_font = None;
            } else if let Some(fid) = ctx.fonts.load(&self.chars[i].font_name.clone()) {
                self.chars[i].set_font(ctx, fid);
            } else {
                let ch = self.chars[i].ch;
                let picked = self.pick_font(ctx, ch).or(default_fid);
                let wc = &mut self.chars[i];
                wc.custom_font = false;
                wc.orig_font = None;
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

    /// 删除 `[start, end)` 半开区间的字符并同步重映射/合并自然段落。
    pub fn delete_range(&mut self, ctx: &mut Ctx, start: usize, end: usize) {
        let start = start.min(self.chars.len());
        let end = end.min(self.chars.len());
        if start >= end {
            return;
        }
        let mut char_indent = self.char_indents();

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
        // 段首缩进个数可以是 0（只想要首行对齐、不要缩进）；以前夹到至少 1 个，设成 0 也缩进
        let gp_tabs = "\t".repeat(fmt.gp_num.clamp(0, 10) as usize);
        let mut prepared = String::new();
        if fmt.auto_gp {
            let parts: Vec<&str> = clean.split('\n').collect();
            for (i, seg) in parts.iter().enumerate() {
                let trimmed = seg.trim_start_matches([' ', '\t', '\u{3000}']);
                if !trimmed.is_empty() {
                    // 后续自然段各加 `gp_num` 个 `\t`；首行只在首行对齐为 `Tab`
                    // 时加，而且只加一个 `\t`，`Left`/`Center`/`Right` 首行不加。
                    // 段首原有的空白先去掉再缩进
                    if i > 0 {
                        prepared.push_str(&gp_tabs);
                    } else if fl_mode == LineAlign::Tab {
                        prepared.push('\t');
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

        // 对齐原实现：只有自动段落时才给首行（第一个换行符之前的字）定对齐；后面的字不给，`insert_text` 按插入处的
        // 对齐走（以前强制左对齐，在居中的段落里粘贴，第二段起全变左对齐）。`auto_gp == false` 时一个都不给。
        // 有意和原实现不同：原实现的数组长度是第一个换行符的下标，整段只有一行（没有换行符）时长度是 0，首行对齐不生效
        let overrides: Option<Vec<WordLineAlign>> = fmt.auto_gp.then(|| {
            let n = prepared.encode_utf16().take_while(|&u| u != '\n' as u16).count();
            vec![first_align; n]
        });
        let before = self.chars.len();
        let ins_pos = pos.min(before);
        self.insert_text(ctx, ins_pos, &prepared, char_space_mm, text_size_ratio, overrides.as_deref());
        let added = self.chars.len().saturating_sub(before);
        ins_pos + added
    }

    /// 对选区 `[start, end)` 设置字体。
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
            ch.orig_font = None;
            ch.set_font(ctx, fid);
        }
        self.relayout(ctx, 0, false);
        true
    }

    /// 对选区 `[start, end)` 设置大小比例。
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

    /// 对选区 `[start, end)` 设置字间隔。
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

    /// 按选区或光标所在视觉行修改行对齐（左/中/右/分散，原地重定位该行，不整篇重排/重摇字形抖动）。
    pub fn set_selection_line_align(
        &mut self,
        ctx: &mut Ctx,
        start: usize,
        end: usize,
        cursor: usize,
        align: WordLineAlign,
    ) {
        // 光标在文末空行（或文档是空的）：那一行还没有字，以前改到上一段最后一个字（那个换行符）所在的行上，
        // 上一段跟着变了对齐、新的一行却没变。这里只记成「当前对齐」，接着打的字用它
        if self.chars.is_empty() || (!java_quirks() && self.at_trailing_empty_line(start, end, cursor)) {
            self.current_align = Some(align);
            return;
        }
        self.current_align = None;
        let (lo, hi) = if start < end {
            (start.min(self.chars.len() - 1), (end - 1).min(self.chars.len() - 1))
        } else {
            let c = cursor.min(self.chars.len() - 1);
            (c, c)
        };
        let avail_w = ctx.mm2px(self.page_info.page_width)
            - ctx.mm2px(self.page_info.left_gap)
            - ctx.mm2px(self.page_info.right_gap);
        let line_h = self.line_height_px(ctx);
        if self.pages.is_empty() {
            for ch in &mut self.chars[lo..=hi] {
                ch.align = align;
            }
            self.relayout(ctx, 0, false);
            return;
        }

        let para_tab = self.paragraph_table();
        let para_at = |i: usize| para_tab.get(i).copied().filter(|&p| p != usize::MAX);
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
                    let cur_para = first_char.and_then(para_at);
                    let prev_para = prev_line_first.and_then(para_at);
                    let (left_ind_px, right_ind_px) = match cur_para {
                        Some(cp) => self.line_indent_px(ctx, cp, prev_para, avail_w, line_h),
                        None => (0.0, 0.0),
                    };
                    let mut line_tx = self.place_line(&indices, align, avail_w, left_ind_px, right_ind_px);
                    // 首字随机位移沿用这一行重排时抽到的（以前重抽一次，改个对齐整行又跳一下，下次重排再跳回去）
                    line_tx += if java_quirks() {
                        ctx.rng.jb.times(ctx.fs.random_first_pos)
                    } else {
                        self.pages[pg_idx].lines[l_idx].first_pos
                    };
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

    /// 按选区跨越的自然段（或光标所在单个自然段）修改段落缩进。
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
        // 光标在文末空行：那一行还没有字，只改「当前缩进」给接着打的字用（以前改到上一段上）
        if !java_quirks() && self.at_trailing_empty_line(start, end, cursor) {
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
        // 光标在文末空行：显示接着打字会用的「当前缩进 / 当前对齐」，不是上一段的
        let trailing = !java_quirks() && self.at_trailing_empty_line(start, end, cursor);
        let indent = if trailing {
            self.current_indent
        } else {
            self.paragraph_of(first_idx)
                .map_or(self.current_indent, |pi| self.paragraphs[pi].indent)
        };
        WordSelectionStyle {
            font_name: last_ch.font_name.clone(),
            text_size_pct: (last_ch.text_size * 100.0 * 10.0).round() / 10.0,
            char_space_mm: (px2mm(last_ch.char_space_px) * 100.0).round() / 100.0,
            align: if trailing { self.trailing_align() } else { last_ch.align },
            indent,
        }
    }

    /// 开启 `refresh_fonts=true`（`I=true`）整篇重新选字、算抖动并分行分页。
    ///
    /// 这就是界面上的「刷新」：抖动的随机源起点换成 `ctx.rng` 现在的状态（调用方传一个新种子进来），之后的编辑都沿用它；
    /// 不换种子的编辑操作不会让已经写好的字跳。
    pub fn process(&mut self, ctx: &mut Ctx) {
        if !java_quirks() {
            self.jitter = ctx.rng.clone();
        }
        self.relayout(ctx, 0, true);
    }

    ///
    /// 抖动每次都从文档自己的起点（[`Self::process`] / [`Self::set_jitter_seed`] 定的）重新抽，不看 `ctx.rng`，
    /// 结果只和文字、格式、起点有关，和这份文字是怎么编辑出来的无关；`ctx.rng` 排完原样还回去。
    /// 因为抖动要从头抽才一致，不和原实现对照时 `from_page` 不起作用，总是整篇重排。
    pub fn relayout(&mut self, ctx: &mut Ctx, from_page: usize, refresh_fonts: bool) {
        if java_quirks() {
            self.relayout_from(ctx, from_page, refresh_fonts);
            return;
        }
        let saved = std::mem::replace(&mut *ctx.rng, self.jitter.clone());
        self.relayout_from(ctx, 0, refresh_fonts);
        *ctx.rng = saved;
    }

    fn relayout_from(&mut self, ctx: &mut Ctx, from_page: usize, refresh_fonts: bool) {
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

        let para_tab = self.paragraph_table();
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
                let Some(line) = self.build_line(ctx, &pi, &para_tab, row, avail_w, line_h, &mut cursor, prev_line_first_char, refresh_fonts, &mut page_break) else {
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
            // 正文正好排满上一页、这一页一行都没排出来：原实现照样多加一张空页，导出时多一张白纸。
            // 只有最后一个字是换行/分页符时光标要落到新页第一行，才留这张空页（导出文件时可用 export_page_count 去掉）
            if lines.is_empty() && !self.pages.is_empty() && !java_quirks() {
                let last = self.chars.last().map(|c| c.ch);
                if last != Some('\n' as u16) && last != Some('\x0C' as u16) {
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
        para_tab: &[usize],
        row: i32,
        avail_w: f32,
        line_h: f32,
        cursor: &mut usize,
        prev_line_first_char: Option<usize>,
        refresh_fonts: bool,
        page_break: &mut bool,
    ) -> Option<WordLine> {
        *page_break = false;
        let para_at = |i: usize| para_tab.get(i).copied().filter(|&p| p != usize::MAX);
        let cur_para = para_at(*cursor)?;
        let prev_para = prev_line_first_char.and_then(para_at);
        let (left_ind_px, right_ind_px) = self.line_indent_px(ctx, cur_para, prev_para, avail_w, line_h);
        // 首字随机位移和整行起伏在行首先定下来：放在这一行的字后面抽的话，在行尾接着打字，这一行要抽的随机数
        // 跟着变，整行每打一个字左右跳一下
        let early = (!java_quirks()).then(|| (ctx.rng.jb.times(ctx.fs.random_first_pos), Wave::new(ctx, row, line_h, true)));

        let mut x = left_ind_px;
        let mut indices: Vec<usize> = Vec::new();
        // 正在排的英文单词从 indices 的哪一位开始（不在单词里是 None）
        let mut word_start: Option<usize> = None;
        while *cursor < self.chars.len() {
            let idx = *cursor;
            *cursor += 1;
            let ch = self.chars[idx].ch;
            if refresh_fonts && !self.chars[idx].custom_font {
                if let Some(fid) = self.pick_font(ctx, ch) {
                    self.chars[idx].orig_font = None;
                    // 紧接着 update_metrics 会重算字形。原实现这里先重算一遍（多消耗一份随机数），
                    // 刷新排出来的抖动就和之后普通重排的对不上，刷新后一编辑整篇又跳一次
                    if java_quirks() {
                        self.chars[idx].set_font(ctx, fid);
                    } else {
                        self.chars[idx].bind_font(ctx, fid);
                    }
                }
            }
            self.chars[idx].tx = x;
            self.chars[idx].update_metrics(ctx, pi, line_h);
            let glyph_w = self.chars[idx].o;
            let is_break = ch == '\n' as u16 || ch == '\x0C' as u16;
            let in_word = self.word_char_at(idx);
            if java_quirks() {
                if !indices.is_empty() && x + glyph_w + right_ind_px > avail_w && !in_set(ch, NO_LINE_START) {
                    *cursor -= 1;
                    break;
                }
            } else if !indices.is_empty() && !is_break && x + glyph_w + right_ind_px > avail_w {
                if crate::jchar::is_space_char(ch) {
                    // 换行正好落在空格上：空格留在本行行尾（不占可见宽度），下一行不以空格开头
                    indices.push(idx);
                    break;
                }
                // 避头标点可以挂在行尾，但只挂一个：前一个已经是挂出去的标点（如「。。。」「!!!」）就照常换行，
                // 否则连续标点会一直往右超出边距
                let prev_punct = indices.last().is_some_and(|&p| in_set(self.chars[p].ch, NO_LINE_START));
                if !in_set(ch, NO_LINE_START) || prev_punct {
                    // 卡在英文单词中间：整个词挪到下一行。词从行首就开始（一行放不下的长词）时只能硬断
                    if let Some(ws) = word_start.filter(|&ws| in_word && ws > 0) {
                        *cursor = indices[ws];
                        indices.truncate(ws);
                    } else {
                        *cursor -= 1;
                    }
                    break;
                }
            }
            indices.push(idx);
            if in_word {
                word_start.get_or_insert(indices.len() - 1);
            } else {
                word_start = None;
            }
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
        let mut line_tx = self.place_line(&indices, align, avail_w, left_ind_px, right_ind_px);
        let (first_pos, wave) = match early {
            Some(e) => e,
            None => {
                let fp = ctx.rng.jb.times(ctx.fs.random_first_pos);
                (fp, Wave::new(ctx, row, line_h, true))
            }
        };
        line_tx += first_pos;
        for &i in &indices {
            self.chars[i].align = align;
        }
        Some(WordLine {
            line_in_page: row,
            char_indices: indices,
            line_tx,
            line_ty: line_h * row as f32,
            first_pos,
            wave,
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
                            let mut b_aff = Affine::translate_instance(wc.tx as f64, line.wave.at(wc.tx) as f64);
                            b_aff.pre_concatenate(&c_aff);
                            b_aff.transform_f32(&mut copy.coords);
                            copy.src = Src::new(crate::layout::char_kind(wc.ch), idx);
                            out.push(copy);
                        }
                    }
                }
            }
            reverse = !reverse;
        }
        out
    }

    /// 第 `page` 页交给 G-code 生成器的路径。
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

    /// 导出成文件时该出几页：去掉末尾一行都没有的空页（文末是换行/分页符、正好排满一页时为了放光标留的那张），至少 1 页。
    /// [`Self::all_machine_paths`] 仍按 [`Self::page_count`] 给全部页（界面上这张空页要能翻到、写它什么也不画），
    /// 批量导出 G-code 文件时取前 `export_page_count()` 页，就不会多出一个空文件。
    pub fn export_page_count(&self) -> usize {
        let n = self.pages.iter().rposition(|p| !p.lines.is_empty()).map_or(0, |i| i + 1);
        n.max(1).min(self.pages.len())
    }

    /// 导出为 `.word` JSON 字符串。
    pub fn to_word_json(&self, dpi: i32) -> String {
        let safe_dpi = dpi.max(1) as f32;
        let px2mm = |px: f32| px / safe_dpi * 25.4_f32;
        // 打开时缺的字体被换成了替代字体：文件里照旧写原来的字体名，字体装回来下次打开还是它
        let mut saved_pi = self.page_info.clone();
        if let Some(orig) = &self.orig_font_path {
            saved_pi.font_path = Some(orig.clone());
        }
        let pi_str = serde_json::to_string(&saved_pi).unwrap_or_else(|_| "{}".into());
        let items: Vec<Value> = self
            .chars
            .iter()
            .map(|c| {
                json!({
                    "char": c.ch as i32,
                    "lineAlign": c.align,
                    "textSize": c.text_size,
                    "charSpace": px2mm(c.char_space_px),
                    "font": c.orig_font.as_deref().unwrap_or(&c.font_name),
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

    /// 从 `.word` JSON 字符串加载并排版。
    pub fn from_word_json(ctx: &mut Ctx, json_str: &str, d: &DefaultConfig) -> Result<WordDoc, String> {
        const MAX_WORD_JSON_ITEMS: usize = 2_000_000;
        let root: Value = serde_json::from_str(json_str).map_err(|e| format!("解析 .word JSON 失败：{e}"))?;
        let pi_str = root.get("pageInfo").and_then(Value::as_str).ok_or("缺 pageInfo")?;
        let pi_val: Value = serde_json::from_str(pi_str).map_err(|e| format!("解析 pageInfo 失败：{e}"))?;
        let mut pi: PageInfo = from_value_with(pi_val, PageInfo::defaults(d)).map_err(|e| format!("pageInfo 字段错误：{e}"))?;
        // 抖动起点取进来时的随机源：下面逐字建字形要消耗随机数，取晚了起点就跟字数有关
        let jitter = ctx.rng.clone();
        let orig_font_path = sanitize_word_page_info(ctx, &mut pi);
        let page_fonts: Vec<String> = orig_font_path.clone().or_else(|| pi.font_path.clone()).unwrap_or_default();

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

            // 旧文件没有 customFont：字体在纸张字体名单里就不算专属字体。名单按替换前的比（缺字体时纸张名单
            // 已换成替代字体，拿它比，原来用纸张字体的字全被当成专属字体）
            let custom_font = it.get("customFont").and_then(Value::as_bool).unwrap_or_else(|| {
                !page_fonts.iter().any(|p| crate::fontlib::same_font_name(p, &font_name))
            });

            // 严格照 标准 word.c 第 906~931 行顺序：a(textSize) -> c(charSpace) -> a(pi, lineHeight) -> a(font)
            let mut wc = WordChar {
                ch,
                align,
                text_size,
                char_space_px: ctx.mm2px(char_space),
                rand_space_px: 0.0,
                font_name: String::new(),
                orig_font: None,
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
            let (fid, replaced) = match ctx.fonts.load(&font_name) {
                Some(f) => (f, false),
                None => (ctx.fonts.load(&fallback_font).ok_or("无法加载字体")?, true),
            };
            wc.set_font(ctx, fid);
            // 字体找不到用了替代字体：排版用替代的，存盘写回原名（以前存一次就永久换掉）
            if replaced {
                wc.orig_font = Some(font_name);
            }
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
        doc.orig_font_path = orig_font_path;
        if !java_quirks() {
            doc.jitter = jitter;
        }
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
    use serde_json::json;

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    fn make_temp_fonts_dir(tag: &str) -> PathBuf {
        // 写在项目 target 目录下，不写系统临时目录（C 盘）
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/bhl-test-fonts")
            .join(format!("word_{tag}_{}", std::process::id()));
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
        let d = DefaultConfig::load(root.join("config/default.properties")).unwrap_or_default();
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
        // 首行对齐 Tab：首行只加一个 \t，后面的段加 gp_num 个
        assert_eq!(doc.plain_text(), "\t甲乙丙\n\t\t丁戊");
        assert_eq!(end_cur, doc.chars.len());
        assert_eq!(doc.paragraphs.len(), 2);

        {
            let mut ctx = Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi };
            doc.set_range_text_size(&mut ctx, 1, 4, 1.5);
            doc.set_range_char_space(&mut ctx, 1, 4, 2.5);
            doc.set_selection_line_align(&mut ctx, 1, 4, 1, WordLineAlign::Center);
            doc.set_selection_paragraphs_indent(
                &mut ctx,
                1,
                4,
                1,
                ParagraphIndent {
                    left_value: 8.0,
                    right_value: 4.0,
                    spe_type: 1,
                    spe_value: 6.0,
                },
            );
            doc.set_range_font(&mut ctx, 1, 3, &names[1]);
        }

        let style = doc.selection_style(1, 4, 1, dpi);
        assert!((style.text_size_pct - 150.0).abs() < 0.2);
        assert!((style.char_space_mm - 2.5).abs() < 0.05);
        assert_eq!(style.align, WordLineAlign::Center);
        assert_eq!(style.indent.left_value, 8.0);
        assert_eq!(style.indent.spe_type, 1);

        let geom = doc.page_geom_mm(0, dpi).expect("第 0 页几何快照");
        assert!(!geom.lines.is_empty());
        let first_char = &geom.lines[0].chars[1];
        let hit_left = doc.hit_test_page_mm(0, first_char.x_mm + 0.05, first_char.y_mm + geom.line_h_mm * 0.5, dpi);
        assert_eq!(hit_left, first_char.index);

        // 跨换行删除应合并自然段且 .word JSON 往返一致
        {
            let mut ctx = Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi };
            doc.delete_range(&mut ctx, 4, 7);
        }
        assert_eq!(doc.plain_text(), "\t甲乙丙丁戊");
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
        let d = DefaultConfig::load(root.join("config/default.properties")).unwrap_or_default();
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

    /// 方框字库、四周无边距、字距 0：每个字正好 8mm 宽、行高 10mm。
    #[allow(clippy::too_many_arguments)]
    fn box_doc(tag: &str, w_mm: f32, lines: i32, fs: &FontsSetData, text: &str, char_space_mm: f32, align: WordLineAlign, indent: ParagraphIndent) -> (WordDoc, PathBuf) {
        let d = DefaultConfig::default();
        let dir = crate::testkit::font_dir(tag, "甲乙。Helowrd");
        let mut fonts = FontLib::open(&dir).unwrap();
        let mut rng = Rngs::with_seed(5);
        let mut ctx = Ctx { fonts: &mut fonts, rng: &mut rng, fs, dpi: 96 };
        let mut pi = PageInfo::defaults(&d);
        pi.page_width = w_mm;
        pi.page_height = 10.0 * lines as f32;
        pi.line_num = lines;
        pi.space = 0.0;
        pi.font_path = Some(vec!["test.gfont".into()]);
        let mut doc = WordDoc::new(&mut ctx, pi);
        doc.current_indent = indent;
        let n = text.encode_utf16().count();
        doc.insert_text(&mut ctx, 0, text, char_space_mm, 1.0, Some(&vec![align; n]));
        (doc, dir)
    }

    fn line_starts(doc: &WordDoc, page: usize) -> Vec<usize> {
        doc.pages[page].lines.iter().map(|l| l.char_indices[0]).collect()
    }

    fn mm(v: f32) -> f32 {
        v * 0.039_370_08 * 96.0
    }

    /// 行尾最多挂一个避头标点，后面的标点照常换行（以前连续标点无限往右超出边距）。
    #[test]
    fn at_most_one_hanging_punct() {
        let fs = FontsSetData::defaults(&DefaultConfig::default());
        // 一行 3 个字
        let (doc, dir) = box_doc("wpunct", 30.0, 4, &fs, "甲甲甲。。。", 0.0, WordLineAlign::Left, ParagraphIndent::default());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(doc.pages[0].lines[0].char_indices, vec![0, 1, 2, 3], "第一行挂一个「。」");
        assert_eq!(line_starts(&doc, 0)[1], 4);
    }

    /// 英文单词整体换行；换行落在空格上时空格留在上一行行尾。
    #[test]
    fn english_words_wrap_whole() {
        let fs = FontsSetData::defaults(&DefaultConfig::default());
        // 「甲 Hello w」排到 62mm，「o」放不下：world 整个挪到下一行（以前拆成 w / orld）
        let (doc, dir) = box_doc("wword", 64.0, 4, &fs, "甲 Hello world", 0.0, WordLineAlign::Left, ParagraphIndent::default());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(line_starts(&doc, 0), vec![0, 8]);
        // 「甲 Hello」到 51mm，后面的空格放不下：空格留在第一行，第二行从 w 开始（以前第二行以空格开头）
        let (doc, dir) = box_doc("wspace", 52.0, 4, &fs, "甲 Hello world", 0.0, WordLineAlign::Left, ParagraphIndent::default());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(line_starts(&doc, 0)[1], 8);
        assert_eq!(doc.pages[0].lines[0].char_indices.last(), Some(&7));
    }

    /// 居中在左右缩进之间居中、右对齐贴右缩进；行宽不算最后一个字后面的字间距和换行符。
    #[test]
    fn center_and_right_use_indent_and_visible_width() {
        let fs = FontsSetData::defaults(&DefaultConfig::default());
        let ind = ParagraphIndent { spe_type: 0, spe_value: 0.0, left_value: 20.0, right_value: 4.0 };
        for (tag, align) in [("wcenter", WordLineAlign::Center), ("wright", WordLineAlign::Right)] {
            let (doc, dir) = box_doc(tag, 100.0, 4, &fs, "甲乙\n", 2.0, align, ind);
            let _ = std::fs::remove_dir_all(&dir);
            let line = &doc.pages[0].lines[0];
            let first = &doc.chars[line.char_indices[0]];
            let second = &doc.chars[line.char_indices[1]];
            let l = line.line_tx + first.tx;
            let r = line.line_tx + second.tx + second.o;
            let (lo, hi) = (mm(20.0), mm(100.0 - 4.0));
            match align {
                WordLineAlign::Center => assert!(((l + r) / 2.0 - (lo + hi) / 2.0).abs() < 0.05, "居中偏了：{l}..{r} / {lo}..{hi}"),
                _ => assert!((r - hi).abs() < 0.05, "右对齐没贴右缩进：{r} / {hi}"),
            }
        }
    }

    /// 正文正好排满一页：不多一张空页；文末是换行时留一张空页放光标，但导出时不算。
    #[test]
    fn exact_full_page_adds_no_empty_page() {
        let fs = FontsSetData::defaults(&DefaultConfig::default());
        let (doc, dir) = box_doc("wfull", 30.0, 2, &fs, "甲甲甲乙乙乙", 0.0, WordLineAlign::Left, ParagraphIndent::default());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(doc.page_count(), 1);
        let (doc, dir) = box_doc("wfullnl", 30.0, 2, &fs, "甲甲甲乙乙乙\n", 0.0, WordLineAlign::Left, ParagraphIndent::default());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(doc.page_count(), 2, "换行后的光标要有地方放");
        assert_eq!(doc.export_page_count(), 1);
    }

    /// 制表符/空格的附加宽度按毫米换算成像素。
    #[test]
    fn tab_and_space_add_are_millimetres() {
        let mut fs = FontsSetData::defaults(&DefaultConfig::default());
        fs.tab_width_add = 2.0;
        fs.space_width_add = 1.0;
        let (doc, dir) = box_doc("wtab", 100.0, 4, &fs, "\t ", 0.0, WordLineAlign::Left, ParagraphIndent::default());
        let _ = std::fs::remove_dir_all(&dir);
        // 行高 10mm：tab = 0.3 × 2 × 10 + 2 = 8mm，空格 = 0.3 × 10 + 1 = 4mm
        assert!((doc.chars[0].o - mm(8.0)).abs() < 0.01, "tab 宽 {}", doc.chars[0].o);
        assert!((doc.chars[1].o - mm(4.0)).abs() < 0.01, "空格宽 {}", doc.chars[1].o);
    }

    /// 带随机抖动的排版参数：字号、旋转、字距、Y 向、首字位移都抖，好看出跳没跳。
    fn jittery_fs() -> FontsSetData {
        let mut fs = FontsSetData::defaults(&DefaultConfig::default());
        fs.random_font_size = Some(vec![0.8, 1.2]);
        fs.random_rotate = Some(vec![-6.0, 6.0]);
        fs.random_space = Some(vec![0.5, 1.5]);
        fs.random_y = 0.1;
        fs.random_first_pos = 3.0;
        fs
    }

    fn coords(doc: &WordDoc) -> Vec<Vec<f32>> {
        (0..doc.page_count()).flat_map(|p| doc.page_paths_px(p)).map(|p| p.coords).collect()
    }

    /// 多字体混排一个字一个字地打（调用方每次编辑都按同一个种子新建随机源）：两款字体都抽得到（以前每次都抽到同一款）。
    #[test]
    fn typing_one_by_one_still_mixes_fonts() {
        let dir = make_temp_fonts_dir("mixtype");
        let d = DefaultConfig::default();
        let mut fonts = FontLib::open(&dir).unwrap();
        let names: Vec<String> = fonts.file_names().collect();
        let fs = FontsSetData::defaults(&d);
        let mut pi = PageInfo::default_word_papers(&d).into_iter().next().unwrap();
        pi.font_path = Some(names.clone());
        pi.font_chance = Some(vec![20, 20]);
        let mut doc = WordDoc::new(&mut Ctx { fonts: &mut fonts, rng: &mut Rngs::with_seed(42), fs: &fs, dpi: 96 }, pi);
        for i in 0..24 {
            let mut rng = Rngs::with_seed(42);
            let mut ctx = Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi: 96 };
            doc.insert_text(&mut ctx, i, "甲", 1.0, 1.0, None);
        }
        let _ = std::fs::remove_dir_all(&dir);
        let used: std::collections::HashSet<&str> = doc.chars.iter().map(|c| c.font_name.as_str()).collect();
        assert_eq!(used.len(), 2, "两款字体都该用到：{used:?}");
    }

    /// 抖动只和文字、种子有关：一次贴进来和一个字一个字打出来结果一样；在后面接着打字前面的字不跳；
    /// 传进来的随机源每次不同也不影响；只有刷新换种子才变，刷新后接着编辑沿用新种子。
    #[test]
    fn jitter_does_not_depend_on_how_text_was_typed() {
        let fs = jittery_fs();
        let dir = crate::testkit::font_dir("wjitter", "甲乙。");
        let mut fonts = FontLib::open(&dir).unwrap();
        let d = DefaultConfig::default();
        let mut pi = PageInfo::default_word_papers(&d).into_iter().next().unwrap();
        pi.font_path = Some(vec!["test.gfont".into()]);
        pi.line_num = 8;
        let text: Vec<char> = "甲乙甲。乙甲乙乙甲甲。甲乙甲乙甲乙乙甲乙甲甲乙。".chars().collect();
        let all: String = text.iter().collect();
        let new_doc = |fonts: &mut FontLib| WordDoc::new(&mut Ctx { fonts, rng: &mut Rngs::with_seed(7), fs: &fs, dpi: 96 }, pi.clone());

        let mut a = new_doc(&mut fonts);
        a.insert_text(&mut Ctx { fonts: &mut fonts, rng: &mut Rngs::with_seed(7), fs: &fs, dpi: 96 }, 0, &all, 1.0, 1.0, None);

        let mut b = new_doc(&mut fonts);
        let mut prefix = Vec::new();
        for (i, ch) in text.iter().enumerate() {
            // 每次传进来的随机源都不一样
            let mut rng = Rngs::with_seed(1000 + i as i64);
            b.insert_text(&mut Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi: 96 }, i, &ch.to_string(), 1.0, 1.0, None);
            if i == 2 {
                prefix = coords(&b);
            }
        }
        assert_eq!(coords(&a), coords(&b), "一次贴入和逐字输入的抖动应完全一样");
        assert_eq!(&coords(&b)[..prefix.len()], &prefix[..], "在后面接着打字，前面写好的字不该跳");

        // 刷新换种子：抖动变了；之后接着编辑沿用新种子，前面的字不再变回去
        b.process(&mut Ctx { fonts: &mut fonts, rng: &mut Rngs::with_seed(99), fs: &fs, dpi: 96 });
        let refreshed = coords(&b);
        assert_ne!(refreshed, coords(&a), "刷新应换一组抖动");
        let n = b.chars.len();
        b.insert_text(&mut Ctx { fonts: &mut fonts, rng: &mut Rngs::with_seed(7), fs: &fs, dpi: 96 }, n, "甲", 1.0, 1.0, None);
        assert_eq!(&coords(&b)[..refreshed.len()], &refreshed[..], "刷新后接着打字，前面的字沿用刷新后的抖动");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 打开 .word 时缺的字体换成替代字体排版，存盘照旧写原来的字体名（以前存一次就永久换掉）。
    #[test]
    fn missing_font_is_kept_in_saved_file() {
        let dir = make_temp_fonts_dir("keepfont");
        let d = DefaultConfig::default();
        let fs = FontsSetData::defaults(&d);
        let saved = {
            let mut fonts = FontLib::open(&dir).unwrap();
            let mut pi = PageInfo::default_word_papers(&d).into_iter().next().unwrap();
            pi.font_path = Some(vec!["font_b.gfont".into()]);
            pi.font_chance = Some(vec![20]);
            let mut ctx = Ctx { fonts: &mut fonts, rng: &mut Rngs::with_seed(3), fs: &fs, dpi: 96 };
            let mut doc = WordDoc::new(&mut ctx, pi);
            doc.insert_text(&mut ctx, 0, "甲乙", 1.0, 1.0, None);
            assert!(doc.chars.iter().all(|c| c.font_name == "font_b.gfont"));
            doc.to_word_json(96)
        };
        std::fs::remove_file(dir.join("font_b.gfont")).unwrap();
        let mut fonts = FontLib::open(&dir).unwrap();
        let mut ctx = Ctx { fonts: &mut fonts, rng: &mut Rngs::with_seed(3), fs: &fs, dpi: 96 };
        let doc = WordDoc::from_word_json(&mut ctx, &saved, &d).unwrap();
        // 排版用替代字体
        assert!(doc.chars.iter().all(|c| c.font_name == "font_a.gfont"), "缺的字体应换成替代字体排版");
        assert_eq!(doc.page_info.font_path.as_deref(), Some(&["font_a.gfont".to_string()][..]));
        // 存盘写原名
        let again: Value = serde_json::from_str(&doc.to_word_json(96)).unwrap();
        let pi: Value = serde_json::from_str(again["pageInfo"].as_str().unwrap()).unwrap();
        assert_eq!(pi["fontPath"], json!(["font_b.gfont"]));
        for it in again["items"].as_array().unwrap() {
            assert_eq!(it["font"], "font_b.gfont");
            assert_eq!(it["customFont"], false, "原来用纸张字体的字不该变成专属字体");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 段落缩进缺字段时其余字段照样读出来（以前整段缩进丢成 0）。
    #[test]
    fn paragraph_indent_missing_field_keeps_others() {
        let ind: ParagraphIndent = serde_json::from_value(json!({"speType": 1, "speValue": 7.5})).unwrap();
        assert_eq!(ind, ParagraphIndent { spe_type: 1, spe_value: 7.5, left_value: 0.0, right_value: 0.0 });
    }

    /// 自动段落按原实现：段首缩进个数可以是 0；首行对齐 Tab 只加一个 \t；首行之外的字跟插入处的对齐；
    /// 不自动段落时一个字的对齐都不改。
    #[test]
    fn formatted_insert_follows_java() {
        let fs = FontsSetData::defaults(&DefaultConfig::default());
        let fmt = |auto_gp: bool, gp_num: i32, fl: LineAlign| WordContentFormat {
            charset: None,
            auto_gp,
            gp_num,
            first_line_align: Some(fl),
            extra: Default::default(),
        };
        let (mut doc, dir) = box_doc("wfmt", 200.0, 6, &fs, "甲甲\n", 0.0, WordLineAlign::Center, ParagraphIndent::default());
        let mut fonts = FontLib::open(&dir).unwrap();
        fonts.load("test.gfont");
        let mut ctx = Ctx { fonts: &mut fonts, rng: &mut Rngs::with_seed(1), fs: &fs, dpi: 96 };
        // gp_num = 0：后面的段不缩进；Tab：首行一个 \t
        let end = doc.insert_formatted_text(&mut ctx, 0, "乙乙\n乙", &fmt(true, 0, LineAlign::Tab), 0.0, 1.0);
        assert_eq!(end, 5);
        assert_eq!(doc.plain_text(), "\t乙乙\n乙甲甲\n");
        // 插在居中的段前：首行（\t乙乙）左对齐，第二行跟插入处的居中（以前强制左对齐）
        let aligns: Vec<WordLineAlign> = doc.chars.iter().map(|c| c.align).collect();
        assert_eq!(&aligns[..3], &[WordLineAlign::Left; 3]);
        assert_eq!(aligns[4], WordLineAlign::Center);
        // 不自动段落：首行对齐设成右对齐也不改，跟插入处
        let n = doc.chars.len();
        doc.insert_formatted_text(&mut ctx, 5, "丙", &fmt(false, 2, LineAlign::Right), 0.0, 1.0);
        assert_eq!(doc.chars.len(), n + 1);
        assert_eq!(doc.chars[5].align, WordLineAlign::Center);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 光标在文末空行上改对齐/缩进：上一段不变，接着打的字用新的对齐和缩进。
    #[test]
    fn align_and_indent_on_trailing_empty_line() {
        let fs = FontsSetData::defaults(&DefaultConfig::default());
        let (mut doc, dir) = box_doc("wtrail", 200.0, 6, &fs, "甲乙\n", 0.0, WordLineAlign::Left, ParagraphIndent::default());
        let mut fonts = FontLib::open(&dir).unwrap();
        fonts.load("test.gfont");
        let mut ctx = Ctx { fonts: &mut fonts, rng: &mut Rngs::with_seed(1), fs: &fs, dpi: 96 };
        let len = doc.chars.len();
        let ind = ParagraphIndent { spe_type: 0, spe_value: 0.0, left_value: 20.0, right_value: 0.0 };
        doc.set_selection_line_align(&mut ctx, len, len, len, WordLineAlign::Right);
        doc.set_selection_paragraphs_indent(&mut ctx, len, len, len, ind);
        assert!(doc.chars.iter().all(|c| c.align == WordLineAlign::Left), "上一段的对齐不该变");
        assert_eq!(doc.paragraphs[0].indent, ParagraphIndent::default(), "上一段的缩进不该变");
        let style = doc.selection_style(len, len, len, 96);
        assert_eq!((style.align, style.indent), (WordLineAlign::Right, ind), "侧栏显示接着打字会用的设置");
        doc.insert_text(&mut ctx, len, "甲", 0.0, 1.0, None);
        assert_eq!(doc.chars[len].align, WordLineAlign::Right);
        assert_eq!(doc.paragraphs.last().unwrap().indent, ind);
        // 新的一行贴右边
        let line = &doc.pages[0].lines[1];
        let c = &doc.chars[line.char_indices[0]];
        assert!((line.line_tx + c.tx + c.o - mm(200.0)).abs() < 0.05);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 居中、右对齐的段落后面回车，新的一段照样居中、右对齐。
    #[test]
    fn a_new_paragraph_keeps_the_alignment() {
        let fs = FontsSetData::defaults(&DefaultConfig::default());
        for align in [WordLineAlign::Center, WordLineAlign::Right] {
            let (mut doc, dir) = box_doc("wenter", 200.0, 6, &fs, "甲乙", 0.0, align, ParagraphIndent::default());
            let mut fonts = FontLib::open(&dir).unwrap();
            fonts.load("test.gfont");
            let mut ctx = Ctx { fonts: &mut fonts, rng: &mut Rngs::with_seed(1), fs: &fs, dpi: 96 };
            doc.insert_text(&mut ctx, 2, "\n", 0.0, 1.0, None);
            assert_eq!(doc.selection_style(3, 3, 3, 96).align, align, "侧栏显示的");
            doc.insert_text(&mut ctx, 3, "甲", 0.0, 1.0, None);
            assert!(doc.chars.iter().all(|c| c.align == align));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// 超大或负的缩进夹到纸上：每行至少放一个字，不写到纸外。
    #[test]
    fn huge_or_negative_indent_stays_on_paper() {
        let fs = FontsSetData::defaults(&DefaultConfig::default());
        for (tag, ind) in [
            ("wbig", ParagraphIndent { spe_type: 1, spe_value: 300.0, left_value: 200.0, right_value: 100.0 }),
            ("wneg", ParagraphIndent { spe_type: 0, spe_value: 0.0, left_value: -400.0, right_value: -400.0 }),
        ] {
            let (doc, dir) = box_doc(tag, 100.0, 6, &fs, "甲乙甲乙甲乙", 0.0, WordLineAlign::Left, ind);
            let _ = std::fs::remove_dir_all(&dir);
            for line in &doc.pages[0].lines {
                for &i in &line.char_indices {
                    let c = &doc.chars[i];
                    let (l, r) = (line.line_tx + c.tx, line.line_tx + c.tx + c.o);
                    assert!(l >= -0.01 && r <= mm(100.0) + 0.01, "{tag}: 第 {i} 个字在 {l}..{r}，纸宽 {}", mm(100.0));
                }
            }
        }
    }
}
