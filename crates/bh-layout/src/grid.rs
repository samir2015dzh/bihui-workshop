//! 格子页排版：逐行、逐格。
//!
//! 格子页按行列方格逐字放置，带中文标点占格偏置、行首避头尾（`《（“` 不在行末单独留格，`。，、？！》）”…` 挂在行末格外），
//! 支持按段落设置每行开头空若干格（`lineOffset`），多页自动切分与多页导出。

use std::collections::HashMap;

use bh_config::model::{GridTemplate, LineAlign, PageInfo, WordContentFormat};
use bh_config::DefaultConfig;
use bh_gcode::{Path, Src};
use serde::{Deserialize, Serialize};

use crate::geom;
use crate::layout::{char_kind, in_set, Ctx, FontPick};
use crate::page::Canvas;

const SET_D: &str = "。，、：,";
const SET_E: &str = "？！》）";
const SET_F: &str = "《（";
const SET_G: &str = "“";
const SET_H: &str = "”";
const SET_I: &str = "。，、：,？！》）》）”…";
const SET_J: &str = "《（“";

/// 格子页每一行的字符统计（右键单行「编辑格式」修改行首空格数时使用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GridLineInfo {
    /// 全局行号（`row + page * tpl.g`）。
    pub line_index: i32,
    /// 所在 0-based 页码。
    pub page: usize,
    /// 本页内 0-based 行号。
    pub row_in_page: usize,
    /// 本行实际生效的行首空格数（`>= 0`）。
    pub offset: i32,
    /// 本行实际填入的字符数。
    pub char_count: i32,
    /// 本行在全文字符串中的起始字符下标（`line_offset` 的键）。
    pub start_offset: i32,
}

/// 格子页排版结果（可能包含多页）。
#[derive(Debug, Clone)]
pub struct GridPages {
    /// 每页在画布像素坐标系下的路径列表（对应 `GridTab.pagePaths`）。
    pub pages_px: Vec<Vec<Path>>,
    /// 全局行信息表（键为 `line_index`）。
    pub line_infos: HashMap<i32, GridLineInfo>,
}

impl GridPages {
    pub fn page_count(&self) -> usize {
        self.pages_px.len()
    }

    /// 取第 `page` 页交给 G-code 生成器的路径（毫米，对应 `GridTab.getGcodeGenerator` / `getExportGcodeGenerator` 单页）。
    pub fn machine_paths(&self, page: usize, tpl: &GridTemplate, canvas: &Canvas) -> Vec<Path> {
        self.machine_paths_for(page, tpl, canvas, false)
    }

    pub fn machine_paths_for(&self, page: usize, tpl: &GridTemplate, canvas: &Canvas, ebb: bool) -> Vec<Path> {
        let Some(p) = self.pages_px.get(page) else {
            return Vec::new();
        };
        if ebb {
            canvas.to_machine_mm_ebb(tpl.b, tpl.c, p.clone())
        } else {
            canvas.to_machine_mm(tpl.b, tpl.c, p.clone())
        }
    }

    /// 全部页交给 G-code 生成器的路径（对应 `GridTab.getExportGcodeGenerator`）。
    pub fn all_machine_paths(&self, tpl: &GridTemplate, canvas: &Canvas) -> Vec<Vec<Path>> {
        self.all_machine_paths_for(tpl, canvas, false)
    }

    pub fn all_machine_paths_for(&self, tpl: &GridTemplate, canvas: &Canvas, ebb: bool) -> Vec<Vec<Path>> {
        (0..self.pages_px.len()).map(|i| self.machine_paths_for(i, tpl, canvas, ebb)).collect()
    }
}

/// 末尾连续的空串全部丢弃（若全串只有 `\n` 则返回空切片）。
fn java_split_lf(s: &str) -> Vec<&str> {
    let mut parts: Vec<&str> = s.split('\n').collect();
    while !parts.is_empty() && parts.last() == Some(&"") {
        parts.pop();
    }
    parts
}

/// 对应 `GridTab.onNoteContentSet(StringBuffer, WordContentFormat)`：
/// 处理 `autoGp` 去行首空白并生成 `lineOffset` 表。
pub fn prepare_grid_content(raw: &str, fmt: &WordContentFormat, cols: i32) -> (String, HashMap<i32, i32>) {
    let mut content = raw.to_string();
    let mut line_offset = HashMap::new();

    if fmt.auto_gp {
        let parts = java_split_lf(raw);
        content.clear();
        for (i, part) in parts.iter().enumerate() {
            let trimmed = part.trim_start_matches(|c: char| (c as u32) <= (' ' as u32));
            // 段与段之间一律补 \n。原实现只在 content 非空时补，开头的空行会被吞掉
            if i > 0 {
                content.push('\n');
            }
            content.push_str(trimmed);
        }

        // 段首下标按拼好的 content 算（排版时拿 content 的下标查这张表）。原实现按原文 raw 算：
        // 原文每段开头的空格被去掉、开头空行被吞掉后下标就错位了，后面的段落首行不缩进，
        // 反而在某一行中间多空几格
        let content_u16: Vec<u16> = content.encode_utf16().collect();
        line_offset.insert(0, fmt.gp_num);
        for (i, &u) in content_u16.iter().enumerate() {
            if u == '\n' as u16 {
                line_offset.insert((i + 1) as i32, fmt.gp_num);
            }
        }
    }

    // 首行长度按实际排的 content 算（自动段落时开头空格已去掉）
    let content_u16: Vec<u16> = content.encode_utf16().collect();
    let first_len = content_u16.iter().position(|&u| u == '\n' as u16).unwrap_or(content_u16.len()) as i32;
    match fmt.first_line_align.unwrap_or(LineAlign::Left) {
        LineAlign::Left => {
            line_offset.insert(0, 0);
        }
        LineAlign::Right => {
            line_offset.insert(0, if first_len == 0 { 0 } else { (cols - first_len).max(0) });
        }
        LineAlign::Center => {
            line_offset.insert(0, if first_len == 0 { 0 } else { ((cols - first_len) / 2).max(0) });
        }
        LineAlign::Tab => {
            line_offset.insert(0, fmt.gp_num);
        }
    }

    (content, line_offset)
}

/// 对应 `GridTab.cacluteAllPaths()`：排完所有页。
pub fn layout_grid_all(
    ctx: &mut Ctx,
    content: &str,
    tpl: &GridTemplate,
    line_offset: &HashMap<i32, i32>,
    d: &DefaultConfig,
) -> GridPages {
    let empty = HashMap::new();
    layout_grid_all_with_row_offsets(ctx, content, tpl, line_offset, &empty, d)
}

/// 排完所有页，并支持按视觉行号 `global_line` 覆盖指定行的开头空格数（桌面端右键单行编辑格式用）。
pub fn layout_grid_all_with_row_offsets(
    ctx: &mut Ctx,
    content: &str,
    tpl: &GridTemplate,
    line_offset: &HashMap<i32, i32>,
    custom_row_offsets: &HashMap<i32, i32>,
    d: &DefaultConfig,
) -> GridPages {
    let mut pages_px = Vec::new();
    let mut line_infos = HashMap::new();
    if tpl.f <= 0 || tpl.g <= 0 {
        return GridPages { pages_px, line_infos };
    }
    // 全文只编码一次；原实现每排一页都把全文转一遍，长文本分页是 O(字数 × 页数)
    let t: Vec<u16> = content.encode_utf16().collect();
    let mut next_idx = 0i32;
    let mut page_no = 0i32;
    loop {
        let prev_idx = next_idx;
        let mut page_paths = Vec::new();
        next_idx = layout_grid_page_inner(
            ctx,
            &t,
            tpl,
            &mut page_paths,
            line_offset,
            custom_row_offsets,
            next_idx,
            page_no,
            &mut line_infos,
            d,
        );
        pages_px.push(page_paths);
        page_no += 1;
        if next_idx == -1 || next_idx <= prev_idx {
            break;
        }
        // 剩下的全是空格、回车：不为它们多出一张空白页
        let blank = |c: &u16| char::from_u32(*c as u32).is_some_and(char::is_whitespace);
        if !crate::word::java_quirks() && t[next_idx as usize..].iter().all(blank) {
            break;
        }
    }
    GridPages { pages_px, line_infos }
}

/// 排单页方格，返回下一页起始字符下标（排完返回 -1）。
#[allow(clippy::too_many_arguments)]
pub fn layout_grid_page(
    ctx: &mut Ctx,
    content: &str,
    tpl: &GridTemplate,
    out: &mut Vec<Path>,
    line_offset: &HashMap<i32, i32>,
    start_idx: i32,
    page_idx: i32,
    line_infos: &mut HashMap<i32, GridLineInfo>,
    d: &DefaultConfig,
) -> i32 {
    let empty = HashMap::new();
    let t: Vec<u16> = content.encode_utf16().collect();
    layout_grid_page_inner(ctx, &t, tpl, out, line_offset, &empty, start_idx, page_idx, line_infos, d)
}

#[allow(clippy::too_many_arguments)]
fn layout_grid_page_inner(
    ctx: &mut Ctx,
    t: &[u16],
    tpl: &GridTemplate,
    out: &mut Vec<Path>,
    line_offset: &HashMap<i32, i32>,
    custom_row_offsets: &HashMap<i32, i32>,
    start_idx: i32,
    page_idx: i32,
    line_infos: &mut HashMap<i32, GridLineInfo>,
    d: &DefaultConfig,
) -> i32 {
    let fallback_pi = {
        let mut p = PageInfo::defaults(d);
        p.font_size = 100.0;
        p
    };
    let pi = tpl.h.as_ref().unwrap_or(&fallback_pi);
    let mut fonts = FontPick::new(ctx, pi);

    let w_px = ctx.mm2px(tpl.b);
    let h_px = ctx.mm2px(tpl.c);
    let row_gap = ctx.mm2px(tpl.d);
    let col_gap = ctx.mm2px(tpl.e);
    let cell_w = (w_px - (tpl.f - 1) as f32 * col_gap) / tpl.f as f32;
    let cell_h = (h_px - (tpl.g - 1) as f32 * row_gap) / tpl.g as f32;
    if !cell_w.is_finite() || !cell_h.is_finite() || cell_w <= 0.0 || cell_h <= 0.0 {
        return -1;
    }
    let cell_min = if cell_w <= cell_h { cell_w } else { cell_h };
    let fsz = pi.font_size;

    let mut idx = (start_idx.max(0) as usize).min(t.len());

    for row in 0..tpl.g {
        let global_line = row + page_idx * tpl.g;
        let raw_off = custom_row_offsets
            .get(&global_line)
            .or_else(|| line_offset.get(&(idx as i32)))
            .copied()
            .unwrap_or(-1);
        let mut skip = raw_off.min(tpl.f - 1);
        let applied_off = raw_off.max(0).min(tpl.f - 1);
        let mut count = 0i32;
        let row_start = idx as i32;
        let mut col = 0i32;
        let mut cx = 0.0_f32;
        let cy0 = row as f32 * (cell_h + row_gap) + cell_h / 2.0_f32;
        let wave = crate::morph::Wave::new(ctx, global_line, cell_h, false);
        let dy = |col: i32| cy0 + wave.at(col as f32 * (cell_w + col_gap));

        while col < tpl.f && idx != t.len() {
            let prev_skip = skip;
            skip -= 1;
            if prev_skip <= 0 {
                let ch = t[idx];
                idx += 1;
                if ch == '\n' as u16 {
                    col += 1; // 标准 break 跳出 for，var18 不再自增；但 break 时 var18 < tpl.f，不会进下面的 col == tpl.f 分支
                    col -= 1;
                    break;
                }
                // 开引号/开括号落在最后一列，和下一个字挤进同一格。它已经是全文最后一个字时没有下一个字，
                // 按普通字放进这一格
                if col == tpl.f - 1 && in_set(ch, SET_J) && idx < t.len() {
                    let next_ch = t[idx];
                    cx = col as f32 * (cell_w + col_gap) + cell_w / 2.0_f32;
                    if let Some(mut p) = place_grid_char(ctx, &mut fonts, next_ch, fsz, cell_min, cx, dy(col), cell_w, cell_h) {
                        p.src = Src::new(char_kind(next_ch), idx);
                        out.push(p);
                    }
                    let open_ch = t[idx - 1];
                    if let Some(mut p) = place_grid_char(ctx, &mut fonts, open_ch, fsz, cell_min, cx - cell_w / 3.0_f32, dy(col), cell_w, cell_h) {
                        p.src = Src::new(char_kind(open_ch), idx - 1);
                        out.push(p);
                    }
                    idx += 1;
                } else {
                    cx = col as f32 * (cell_w + col_gap) + cell_w / 2.0_f32;
                    if let Some(mut p) = place_grid_char(ctx, &mut fonts, ch, fsz, cell_min, cx, dy(col), cell_w, cell_h) {
                        p.src = Src::new(char_kind(ch), idx - 1);
                        out.push(p);
                    }
                }
                count += 1;
            }
            col += 1;
        }

        line_infos.insert(
            global_line,
            GridLineInfo {
                line_index: global_line,
                page: page_idx.max(0) as usize,
                row_in_page: row.max(0) as usize,
                offset: applied_off,
                char_count: count,
                start_offset: row_start,
            },
        );
        if idx == t.len() {
            return -1;
        }
        if col == tpl.f && idx < t.len() {
            let peek = t[idx];
            if in_set(peek, SET_I) {
                if let Some(mut p) = place_grid_char(ctx, &mut fonts, peek, fsz, cell_min, cx + cell_w, dy(col), cell_w, cell_h) {
                    p.src = Src::new(char_kind(peek), idx);
                    out.push(p);
                }
                idx += 1;
            }
            if idx < t.len() && t[idx] == '\n' as u16 {
                idx += 1;
            }
        }
    }

    if idx < t.len() { idx as i32 } else { -1 }
}

#[allow(clippy::too_many_arguments)]
fn place_grid_char(
    ctx: &mut Ctx,
    fonts: &mut FontPick,
    ch: u16,
    fsz: f32,
    cell_min: f32,
    cx: f32,
    cy: f32,
    cell_w: f32,
    cell_h: f32,
) -> Option<Path> {
    let fid = fonts.pick(ctx, ch)?;
    let d = ctx.fonts.font(fid).size as f32;
    let fs = ctx.fs;
    let s = cell_min / d * ctx.rand_range(&fs.random_font_size) * (fsz / 100.0_f32);
    let mut p = ctx.fonts.font(fid).glyph_path(ch)?;
    let sx = s * ctx.rand_range(&fs.random_x_scale);
    let sy = s * ctx.rand_range(&fs.random_y_scale);
    geom::scale(&mut p, sx, sy);
    let rot = ctx.rand_range(&fs.random_rotate);
    geom::rotate_about(&mut p, rot, 0.0, 0.0);
    if fs.morph.is_some() {
        let cur = ctx.fonts.font(fid).cursive();
        crate::morph::glyph(ctx, &mut p, d * s, char_kind(ch) == bh_gcode::path::SrcKind::Text, cur, (cx * 8.0) as i64 ^ ((cy as i64) << 20));
    }
    let q = geom::bounds(&p);
    geom::translate(&mut p, -q.a, -q.b);
    if q.width().is_nan() {
        return None;
    }
    if in_set(ch, SET_D) {
        geom::translate(&mut p, cx - (cell_w / 2.0_f32 - q.width()) / 2.0_f32 - q.width(), cy + (cell_h / 2.0_f32 - q.height()) / 2.0_f32);
    } else if in_set(ch, SET_E) {
        geom::translate(&mut p, cx - (cell_w / 2.0_f32 - q.width()) / 2.0_f32 - q.width(), cy - q.height() / 2.0_f32);
    } else if in_set(ch, SET_F) {
        geom::translate(&mut p, cx + (cell_w / 2.0_f32 - q.width()) / 2.0_f32, cy - q.height() / 2.0_f32);
    } else if in_set(ch, SET_G) {
        geom::translate(&mut p, cx + (cell_w / 2.0_f32 - q.width()) / 2.0_f32, cy - (cell_h / 2.0_f32 - q.height()) / 2.0_f32 - q.height());
    } else if in_set(ch, SET_H) {
        geom::translate(&mut p, cx - (cell_w / 2.0_f32 - q.width()) / 2.0_f32 - q.width(), cy - (cell_h / 2.0_f32 - q.height()) / 2.0_f32 - q.height());
    } else {
        geom::translate(&mut p, cx - q.width() / 2.0_f32, cy + q.b + cell_h / 4.0_f32);
    }
    geom::simplify(&mut p, ctx.fs.simple);
    Some(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fontlib::FontLib;
    use crate::rng::Rngs;
    use bh_config::model::FontsSetData;

    fn auto_gp(gp_num: i32) -> WordContentFormat {
        let mut f = WordContentFormat::defaults(&DefaultConfig::default());
        f.auto_gp = true;
        f.gp_num = gp_num;
        f.first_line_align = Some(LineAlign::Left);
        f
    }

    /// 自动段落：段首缩进表的下标按拼好的正文算，开头的空行保留。
    #[test]
    fn auto_paragraph_offsets_follow_content() {
        let (content, off) = prepare_grid_content("\n  段一\n  段二", &auto_gp(2), 8);
        assert_eq!(content, "\n段一\n段二");
        assert_eq!(off.get(&4), Some(&2), "第二段（content 下标 4）应缩进");
        assert_eq!(off.get(&1), Some(&2));
        assert_eq!(off.get(&0), Some(&0), "首行左对齐不缩进");
        // 原文每段开头的空格去掉后，后面段落的下标往前挪
        let (content, off) = prepare_grid_content("静夜思\n  床前明月光\n  疑是地上霜", &auto_gp(2), 8);
        assert_eq!(content, "静夜思\n床前明月光\n疑是地上霜");
        let mut keys: Vec<i32> = off.keys().copied().collect();
        keys.sort_unstable();
        assert_eq!(keys, vec![0, 4, 10]);
    }

    /// 文末最后一个字是开引号且落在最后一列：照常写进这一格，这一行的行信息也记下。
    #[test]
    fn trailing_open_quote_in_last_column_is_kept() {
        let d = DefaultConfig::default();
        let dir = crate::testkit::font_dir("gridquote", "甲乙“");
        let mut fonts = FontLib::open(&dir).unwrap();
        let mut rng = Rngs::with_seed(3);
        let fs = FontsSetData::defaults(&d);
        let mut pi = PageInfo::defaults(&d);
        pi.font_size = 90.0;
        pi.font_path = Some(vec!["test.gfont".into()]);
        let mut tpl = GridTemplate::defaults(&d);
        tpl.b = 30.0;
        tpl.c = 20.0;
        tpl.f = 3;
        tpl.g = 2;
        tpl.h = Some(pi);
        let mut ctx = Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi: 96 };
        let r = layout_grid_all(&mut ctx, "甲乙“", &tpl, &HashMap::new(), &d);
        // 正好写满一页（3 × 2 格），后面多几个回车、空格：还是一页；后面有字就照样翻页
        for (tail, pages) in [("", 1), ("\n", 1), ("\n\n", 1), ("\n\n\n \u{3000}\n", 1), ("\n\n乙", 2)] {
            let t = format!("甲乙甲乙甲乙{tail}");
            assert_eq!(layout_grid_all(&mut ctx, &t, &tpl, &HashMap::new(), &d).page_count(), pages, "{t:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(r.page_count(), 1);
        assert_eq!(r.pages_px[0].len(), 3, "开引号丢了");
        assert_eq!(r.line_infos.get(&0).map(|l| l.char_count), Some(3));
    }
}
