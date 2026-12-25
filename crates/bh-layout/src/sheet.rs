//! Excel 表格元素。
//!
//! 标准流程（Rust 照着走，随机数消耗顺序也一样）：
//! 1. 载入模板：列宽、行高、文字 `data[行][列]`、合并区域、每格排版参数 `infos[列][行]`（没有就都复制元素的）。
//! 2. 后台线程按行优先把每格文字排一遍（用格子自己的排版参数原样排），随后 `i()`
//!    按列优先再排一遍：合并区域按合并后的宽高排（排版参数的页宽页高被改成格子尺寸），被合并的格子会把
//!    左上角那格再排一次；每次排完按格子的旋转角转一下，再各抽一次 X、Y 对齐偏移的随机数。最终用第二遍的结果。
//! 3. 绘制时（`c(Graphics2D, false)`，列优先）定每格文字的位置（左/右对齐贴顶，居中则上下左右居中），
//!    同时生成边框路径：普通格子画矩形，合并区域只画外圈。
//! 4. 输出（`h()`，行优先）：各格文字平移到位置，最后加上边框（`outputBorder` 时）。

use bh_config::model::{ContentAlign, PageInfo};
use bh_config::template::Element;
use bh_config::{from_value_with, DefaultConfig};
use bh_gcode::{Path, Src, SrcKind};
use serde_json::Value;

use crate::geom::{self, Rect};
use crate::layout::{layout, Ctx};

/// 合并区域：a=起始列、b=起始行、c=结束列、d=结束行。
#[derive(Debug, Clone, Copy)]
struct Merge {
    a: usize,
    b: usize,
    c: usize,
    d: usize,
}

#[derive(Debug, Clone, Default)]
struct Cell {
    /// 行高。
    h: f32,
    text: Option<String>,
    /// 排好的字形（局部坐标，已按格子旋转角转过）；`None` 表示没排。
    glyphs: Option<Vec<Path>>,
    bounds: Rect,
    /// 对齐偏移（像素）。
    off_x: f32,
    off_y: f32,
    /// 绘制时算出的位置。
    pos_x: f32,
    pos_y: f32,
}

impl Default for Rect {
    fn default() -> Self {
        Rect { a: 0.0, b: 0.0, c: 0.0, d: 0.0 }
    }
}

/// 每格落在哪个合并块里；同一格落在几块里时算最前面那块。
struct Merges {
    ranges: Vec<Merge>,
    owner: Vec<u32>,
    nrow: usize,
}

impl Merges {
    fn new(ranges: Vec<Merge>, ncol: usize, nrow: usize) -> Merges {
        let mut owner = vec![u32::MAX; ncol * nrow];
        // 合并块正常不重叠；坏文件里几万块叠在一起时，填够格子总数的 4 倍就停
        let mut left = owner.len() * 4;
        'fill: for (i, m) in ranges.iter().enumerate() {
            for c in m.a..=m.c {
                for r in m.b..=m.d {
                    if left == 0 {
                        break 'fill;
                    }
                    left -= 1;
                    let o = &mut owner[c * nrow + r];
                    *o = (*o).min(i as u32);
                }
            }
        }
        Merges { ranges, owner, nrow }
    }

    fn at(&self, col: usize, row: usize) -> Option<Merge> {
        self.ranges.get(self.owner[col * self.nrow + row] as usize).copied()
    }
}

/// 载入并排好一个表格元素，返回局部像素坐标的路径（）。
/// 行列下标循环照 标准写法保留，便于对照。
#[allow(clippy::needless_range_loop)]
pub fn load_sheet(ctx: &mut Ctx, el: &Element, d: &DefaultConfig) -> Result<Vec<Path>, serde_json::Error> {
    let x = &el.extra;
    let floats = |k: &str| -> Vec<f32> { x.get(k).and_then(Value::as_array).map(|a| a.iter().map(|v| v.as_f64().unwrap_or(0.0) as f32).collect()).unwrap_or_default() };
    let widths = floats("cellWidth");
    let heights = floats("cellHeight");
    let data: Vec<Vec<Option<String>>> = x
        .get("data")
        .and_then(Value::as_array)
        .map(|rows| rows.iter().map(|r| r.as_array().map(|c| c.iter().map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default()).collect())
        .unwrap_or_default();
    let nrow = data.len();
    let ncol = data.iter().map(Vec::len).max().unwrap_or(0);
    // 合并区域裁到表格里：右下角超出最后一列/行时，画边框只在 m.c == 列、m.d == 行 那一格画右边和下边，
    // 越界的那一边永远轮不到，外框缺右边或下边。整个在表外的区域丢掉
    let ranges: Vec<Merge> = x
        .get("cellRange")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let n = |k: &str| {
                r.get(k)
                    .and_then(Value::as_i64)
                    .unwrap_or(0)
                    .clamp(0, 65_535) as usize
            };
            let fc = n("firstCol");
            let fr = n("firstRow");
            if fc >= ncol || fr >= nrow {
                return None;
            }
            let lc = n("lastCol").max(fc).min(ncol - 1);
            let lr = n("lastRow").max(fr).min(nrow - 1);
            Some(Merge { a: fc, b: fr, c: lc, d: lr })
        })
        .collect();
    let merges = Merges::new(ranges, ncol, nrow);
    let border = x.get("outputBorder").and_then(Value::as_bool).unwrap_or(false);

    // 每格排版参数 infos[列][行]；没有就复制元素的
    let base: PageInfo = match &el.page_info {
        Some(v) => from_value_with(v.clone(), PageInfo::defaults(d))?,
        None => PageInfo::defaults(d),
    };
    // 字体换名每次要把整个字库目录比一遍，大表里几千格用的却是同几种参数：同样的只算一次
    let mut resolve = |p: &mut PageInfo| {
        if let Some(n) = &p.font_path {
            p.font_path = Some(ctx.fonts.resolve_missing(n));
        }
    };
    let mut plain = base.clone();
    resolve(&mut plain);
    let mut infos: Vec<Vec<PageInfo>> = vec![vec![plain; nrow]; ncol];
    let mut last: Option<(&Value, PageInfo)> = None;
    if let Some(arr) = x.get("infos").and_then(Value::as_array) {
        for (c, col) in arr.iter().enumerate().take(ncol) {
            for (r, v) in col.as_array().into_iter().flatten().enumerate().take(nrow) {
                if let Some((_, p)) = last.as_ref().filter(|(k, _)| *k == v) {
                    infos[c][r] = p.clone();
                    continue;
                }
                let mut p: PageInfo = from_value_with(v.clone(), PageInfo::defaults(d))?;
                resolve(&mut p);
                infos[c][r] = p.clone();
                last = Some((v, p));
            }
        }
    }

    // 列宽（缺省 50）、行高（缺省 30；后面的列都照第一列）
    let col_w: Vec<f32> = (0..ncol).map(|c| widths.get(c).copied().unwrap_or(50.0)).collect();
    let mut cells: Vec<Vec<Cell>> = (0..ncol).map(|_| (0..nrow).map(|r| Cell { h: heights.get(r).copied().unwrap_or(30.0), ..Default::default() }).collect()).collect();

    // 第一遍（g.run）：行优先，原样排
    for r in 0..nrow {
        for c in 0..ncol {
            match data.get(r).and_then(|row| row.get(c)).and_then(Option::as_ref) {
                Some(t) => {
                    let mut gl = Vec::new();
                    layout(ctx, t, &infos[c][r], &mut gl, 0.0);
                    let rot = infos[c][r].rotation;
                    for p in &mut gl {
                        geom::rotate_about(p, rot, 0.0, 0.0);
                    }
                    let cell = &mut cells[c][r];
                    cell.text = Some(t.clone());
                    cell.bounds = if gl.is_empty() { Rect::default() } else { geom::bounds_all(&gl) };
                    cell.glyphs = Some(gl);
                }
                None => cells[c][r].text = None,
            }
        }
    }

    // 第二遍（i()）：列优先，按合并后的尺寸排
    let merged_size = |cells: &Vec<Vec<Cell>>, col: usize, row: usize| -> (f32, f32) {
        let (nc, nr) = match merges.at(col, row) {
            Some(m) => (m.c.saturating_sub(m.a).saturating_add(1), m.d.saturating_sub(m.b).saturating_add(1)),
            None => (1, 1),
        };
        // 按标准的顺序逐个累加（float）
        let mut w = 0.0f32;
        for cw in &col_w[col..col.saturating_add(nc).min(ncol)] {
            w += cw;
        }
        let mut h = 0.0f32;
        for cell in &cells[0][row..row.saturating_add(nr).min(nrow)] {
            h += cell.h;
        }
        (w, h)
    };
    for col in 0..ncol {
        for row in 0..nrow {
            let m = merges.at(col, row);
            let (ac, ar) = m.map_or((col, row), |m| (m.a, m.b));
            if ac == col && ar == row {
                cells[ac][ar].text = data.get(row).and_then(|r_vec| r_vec.get(col)).cloned().flatten();
            }
            let Some(text) = cells[ac][ar].text.clone() else {
                let cell = &mut cells[ac][ar];
                cell.glyphs = None;
                cell.bounds = Rect::default();
                continue;
            };
            let (w, h) = merged_size(&cells, ac, ar);
            infos[ac][ar].page_width = ctx.px2mm(w);
            infos[ac][ar].page_height = ctx.px2mm(h);
            let mut gl = Vec::new();
            layout(ctx, &text, &infos[ac][ar], &mut gl, 0.0);
            let pi = &infos[ac][ar];
            for p in &mut gl {
                geom::rotate_about(p, pi.rotation, 0.0, 0.0);
            }
            let (ox_lo, ox_hi, oy_lo, oy_hi) = (pi.align_offset_x, pi.align_offset_x_max, pi.align_offset_y, pi.align_offset_y_max);
            let ox = ctx.rng.jb.float_range(ox_lo, ox_hi);
            let oy = ctx.rng.jb.float_range(oy_lo, oy_hi);
            let cell = &mut cells[ac][ar];
            cell.bounds = if gl.is_empty() { Rect::default() } else { geom::bounds_all(&gl) };
            cell.glyphs = Some(gl);
            cell.off_x = ctx.mm2px(ox);
            cell.off_y = ctx.mm2px(oy);
        }
    }

    // 绘制（c(Graphics2D, false)）：列优先定位置、生成边框
    let mut frame = Path::new();
    let mut x0 = 0.0f32;
    for col in 0..ncol {
        let mut y0 = 0.0f32;
        for row in 0..nrow {
            let ch = cells[col][row].h;
            let m = merges.at(col, row);
            match m {
                Some(m) => {
                    if m.a == col {
                        frame.move_to(x0, y0);
                        frame.line_to(x0, y0 + ch);
                    }
                    if m.c == col {
                        frame.move_to(x0 + col_w[col], y0);
                        frame.line_to(x0 + col_w[col], y0 + ch);
                    }
                    if m.b == row {
                        frame.move_to(x0, y0);
                        frame.line_to(x0 + col_w[col], y0);
                    }
                    if m.d == row {
                        frame.move_to(x0, y0 + ch);
                        frame.line_to(x0 + col_w[col], y0 + ch);
                    }
                }
                None => {
                    frame.move_to(x0, y0);
                    // e.a(x, y, w, h)
                    frame.move_to(x0, y0);
                    frame.line_to(x0 + col_w[col], y0);
                    frame.line_to(x0 + col_w[col], y0 + ch);
                    frame.line_to(x0, y0 + ch);
                    frame.line_to(x0, y0);
                }
            }
            let anchor = m.is_none_or(|m| m.a == col && m.b == row);
            if anchor && cells[col][row].glyphs.is_some() {
                let (w, h) = merged_size(&cells, col, row);
                let cell = &cells[col][row];
                let e = cell.bounds;
                // 转过角度的字左边不在 0：横向也要减掉左边界，不然整个跑到格子左边去
                let ea = if infos[col][row].rotation != 0.0 { e.a } else { 0.0 };
                let (px, py) = match infos[col][row].content_align.unwrap_or(ContentAlign::Center) {
                    ContentAlign::Left => (x0 - ea, y0 - e.b),
                    ContentAlign::Center => (x0 + (w - e.c - ea) / 2.0, y0 + (h - e.d - e.b) / 2.0),
                    ContentAlign::Right => (x0 + (w - e.c), y0 - e.b),
                };
                let cell = &mut cells[col][row];
                cell.pos_x = cell.off_x + px;
                cell.pos_y = cell.off_y + py;
            }
            y0 += ch;
        }
        x0 += col_w[col];
    }

    // 输出（h()）：行优先
    let mut out = Vec::new();
    for row in 0..nrow {
        for col in 0..ncol {
            let anchor = merges.at(col, row).is_none_or(|m| m.a == col && m.b == row);
            let cell = &cells[col][row];
            if let (true, Some(gl)) = (anchor, &cell.glyphs) {
                for p in gl {
                    let mut p = p.clone();
                    geom::translate(&mut p, cell.pos_x, cell.pos_y);
                    p.src.cell = (row * ncol + col) as u32;
                    out.push(p);
                }
            }
        }
    }
    if border {
        frame.src = Src::new(SrcKind::Border, 0);
        out.push(frame);
    }
    Ok(out)
}

/// 导入表格后新建元素时定格子尺寸：里 `c == true` 的分支（表格编辑对话框「确定」→
///
/// 先按行优先把每格文字用 `info`（页宽页高 = 画布）排一遍，然后
/// - 行高：`heights[行] > 0` 就用它，否则用「全表最高的那格文字 + 10」（全表共用一个值，至少 5 + 10）；
/// - 列宽：有 `widths` 就用 `max(widths[列], 1)`，否则「这一列最宽的那格文字 + 10」。
///
/// `heights`/`widths` 是导入器给的行高列宽，和 `data` 的行列一一对应。
/// 返回 (列宽, 行高)，像素。
pub fn import_sizes(
    ctx: &mut Ctx,
    data: &[Vec<Option<String>>],
    info: &PageInfo,
    heights: Option<&[f32]>,
    widths: Option<&[f32]>,
) -> (Vec<f32>, Vec<f32>) {
    let nrow = data.len();
    let ncol = data.iter().map(Vec::len).max().unwrap_or(0);
    let mut info = info.clone();
    if let Some(n) = &info.font_path {
        info.font_path = Some(ctx.fonts.resolve_missing(n));
    }
    let mut max_h = 5.0f32;
    let mut bounds: Vec<Vec<Option<Rect>>> = vec![vec![None; nrow]; ncol];
    for (r, row) in data.iter().enumerate() {
        for (c, col_bounds) in bounds.iter_mut().enumerate() {
            if let Some(t) = row.get(c).and_then(Option::as_ref) {
                let mut gl = Vec::new();
                layout(ctx, t, &info, &mut gl, 0.0);
                for p in &mut gl {
                    geom::rotate_about(p, info.rotation, 0.0, 0.0);
                }
                let b = if gl.is_empty() { Rect::default() } else { geom::bounds_all(&gl) };
                if b.height() > max_h {
                    max_h = b.height();
                }
                col_bounds[r] = Some(b);
            }
        }
    }
    let row_h: Vec<f32> =
        (0..nrow).map(|r| heights.and_then(|h| h.get(r).copied()).filter(|&h| h > 0.0).unwrap_or(max_h + 10.0)).collect();
    let col_w: Vec<f32> = (0..ncol)
        .map(|c| match widths {
            Some(w) => w.get(c).copied().unwrap_or(0.0).max(1.0),
            None => {
                let mut m = 5.0f32;
                for b in bounds[c].iter().flatten() {
                    if b.width() > m {
                        m = b.width();
                    }
                }
                m + 10.0
            }
        })
        .collect();
    (col_w, row_h)
}

/// 导入表格后新建的表格元素：位置 `x`、`y` 像素，
/// 合并区域是 (起始行, 结束行, 起始列, 结束列)，每格排版参数都复制 `info`，不输出边框。
#[allow(clippy::too_many_arguments)]
pub fn imported_element(
    name: &str,
    x: f32,
    y: f32,
    data: &[Vec<Option<String>>],
    merges: &[(i32, i32, i32, i32)],
    col_w: &[f32],
    row_h: &[f32],
    info: &PageInfo,
) -> Element {
    let nrow = data.len();
    // 列数取最长的一行：批量导出（batch_export_sheets、bh-desk 预检）拿每张表最长一行和这个数比，
    // 这里只取第一行时，第一行比后面短的表会被全部判成「行列不符」跳过。导入的数据每行已补齐，两种取法结果一样
    let ncol = data.iter().map(Vec::len).max().unwrap_or(0);
    let pi = serde_json::to_value(info).unwrap();
    let data_json = serde_json::to_value(data).unwrap();
    let ranges: Vec<Value> = merges
        .iter()
        .map(|&(fr, lr, fc, lc)| serde_json::json!({"firstRow": fr, "lastRow": lr, "firstCol": fc, "lastCol": lc}))
        .collect();
    let mut extra = serde_json::Map::new();
    extra.insert("col".into(), ncol.into());
    extra.insert("row".into(), nrow.into());
    extra.insert("cellWidth".into(), serde_json::to_value(col_w).unwrap());
    extra.insert("cellHeight".into(), serde_json::to_value(row_h).unwrap());
    extra.insert("data".into(), data_json.clone());
    extra.insert("allData".into(), data_json);
    extra.insert("cellRange".into(), Value::Array(ranges));
    extra.insert("infos".into(), Value::Array(vec![Value::Array(vec![pi.clone(); nrow]); ncol]));
    extra.insert("pageLineNum".into(), nrow.into());
    extra.insert("pageIndex".into(), 0.into());
    extra.insert("outputBorder".into(), false.into());
    Element {
        kind_name: Some("sheet".into()),
        name: Some(name.into()),
        x: x as f64,
        y: y as f64,
        rotation: Some(0.0),
        page_info: Some(pi),
        extra,
    }
}

/// 批量导出中单个工作表的输出项。
#[derive(Debug, Clone)]
pub struct BatchSheetItem {
    /// 1-based 工作表序号（对应文件名后缀 `_1`、`_2`…）。
    pub sheet_number: usize,
    /// 输出文件名（如 `表格_1.gcode`）。
    pub file_name: String,
    /// 整页机器路径（毫米）。
    pub paths: Vec<Path>,
    /// 生成的 G-code 全文。
    pub gcode: String,
}

/// 批量导出结果（含成功生成的各份 G-code 以及因行列数与模板不一致而跳过的表数 `skipped_mismatch`）。
#[derive(Debug, Clone, Default)]
pub struct BatchExportResult {
    pub items: Vec<BatchSheetItem>,
    pub skipped_mismatch: usize,
}

/// （批量导出表格）：
/// 保持模板页 `template_items` 上的其余元素以及目标表格元素 `sheet_element_index` 的列宽、行高、合并区域、
/// 单元格格式、坐标不变，依次把每个工作表的 `data` 填入目标表格元素并生成整页 G-code。
/// 行列数与模板表格不同的工作表自动跳过并计入 `skipped_mismatch`。
#[allow(clippy::too_many_arguments)]
pub fn batch_export_sheets(
    template_items: &[Element],
    sheet_element_index: usize,
    sheets_data: &[Vec<Vec<Option<String>>>],
    fonts: &mut crate::fontlib::FontLib,
    rng: &mut crate::rng::Rngs,
    fs: &bh_config::model::FontsSetData,
    canvas: &crate::page::Canvas,
    d: &DefaultConfig,
    opt: bh_gcode::Options,
    gen_settings: &bh_gcode::GenSettings,
    dialect: &bh_gcode::Dialect,
    file_stem: &str,
) -> Result<BatchExportResult, crate::page::Error> {
    let Some(tpl_el) = template_items.get(sheet_element_index) else {
        return Ok(BatchExportResult::default());
    };
    let page_rows = tpl_el.extra.get("row").and_then(Value::as_u64).unwrap_or(0) as usize;
    let all_rows = tpl_el
        .extra
        .get("allData")
        .and_then(Value::as_array)
        .map(Vec::len)
        .filter(|&n| n > 0);
    let want_rows = all_rows.unwrap_or(page_rows);
    let want_cols = tpl_el.extra.get("col").and_then(Value::as_u64).unwrap_or(0) as usize;
    let page_line_num = tpl_el.extra.get("pageLineNum").and_then(Value::as_u64).unwrap_or(0) as usize;
    let page_index = tpl_el.extra.get("pageIndex").and_then(Value::as_u64).unwrap_or(0) as usize;

    let mut result = BatchExportResult::default();
    let mut work_items = template_items.to_vec();

    for (idx, table_data) in sheets_data.iter().enumerate() {
        let rows = table_data.len();
        let cols = table_data.iter().map(Vec::len).max().unwrap_or(0);
        // 0 行或 0 列的表（空工作表的占位、模板表格缺 row/col/allData 时模板算出来的 0×0）都算不符：
        // 以前模板缺这几个键时 0×0 的空表正好「相符」，每张空表都导出一份只有别的元素的 G-code
        if rows == 0 || cols == 0 || rows != want_rows || cols != want_cols {
            result.skipped_mismatch += 1;
            continue;
        }
        let all_val = serde_json::to_value(table_data)?;
        let slice_val = if page_line_num > 0 && page_line_num < rows {
            let pages = rows.div_ceil(page_line_num);
            let pi = page_index.min(pages.saturating_sub(1));
            let start = pi * page_line_num;
            let end = (start + page_line_num).min(rows);
            serde_json::to_value(&table_data[start..end])?
        } else {
            all_val.clone()
        };
        work_items[sheet_element_index].extra.insert("data".into(), slice_val);
        work_items[sheet_element_index].extra.insert("allData".into(), all_val);

        let paths = if matches!(dialect, bh_gcode::Dialect::Ebb(_)) {
            crate::page::page_paths_ebb(&work_items, fonts, rng, fs, canvas, d)?
        } else {
            crate::page::page_paths(&work_items, fonts, rng, fs, canvas, d)?
        };
        if !paths.is_empty() {
            let gcode = bh_gcode::generate(&paths, opt, gen_settings, dialect);
            let sheet_number = idx + 1;
            result.items.push(BatchSheetItem {
                sheet_number,
                file_name: format!("{file_stem}_{sheet_number}.gcode"),
                paths,
                gcode,
            });
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fontlib::FontLib;
    use crate::rng::Rngs;
    use bh_config::model::FontsSetData;

    /// 合并区域右下角超出表格：裁到表格里，外框四边都画（以前右边、下边缺）。
    #[test]
    fn merge_beyond_table_still_closes_frame() {
        let d = DefaultConfig::default();
        let el: Element = serde_json::from_value(serde_json::json!({
            "type": "sheet", "x": 0.0, "y": 0.0,
            "cellWidth": [50.0, 40.0], "cellHeight": [30.0, 20.0],
            "data": [[null, null], [null, null]],
            "cellRange": [{"firstCol": 0, "firstRow": 0, "lastCol": 5, "lastRow": 9}, {"firstCol": 7, "firstRow": 0, "lastCol": 8, "lastRow": 1}],
            "outputBorder": true
        }))
        .unwrap();
        let fs = FontsSetData::defaults(&d);
        let mut fonts = FontLib::empty();
        let mut rng = Rngs::with_seed(1);
        let mut ctx = Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi: 96 };
        let out = load_sheet(&mut ctx, &el, &d).unwrap();
        let frame = out.iter().find(|p| p.src.kind == SrcKind::Border).expect("有边框");
        // 收集画线的线段
        let mut segs = Vec::new();
        let mut last = (0.0f32, 0.0f32);
        for (ty, x, y) in frame.iter() {
            if ty == bh_gcode::LINE {
                segs.push((last, (x, y)));
            }
            last = (x, y);
        }
        let has = |a: (f32, f32), b: (f32, f32)| segs.iter().any(|&(p, q)| (p == a && q == b) || (p == b && q == a));
        // 整张表合成一格：右边 x = 90 的两段、下边 y = 50 的两段都要有
        assert!(has((90.0, 0.0), (90.0, 30.0)) && has((90.0, 30.0), (90.0, 50.0)), "右边缺了");
        assert!(has((0.0, 50.0), (50.0, 50.0)) && has((50.0, 50.0), (90.0, 50.0)), "下边缺了");
    }

    /// 转过 90 度的字还在自己的格子里（以前横向没减左边界，整个跑到左边一格去）。
    #[test]
    fn rotated_text_stays_in_its_cell() {
        let dir = crate::testkit::font_dir("sheetrot", "转角");
        let d = DefaultConfig::default();
        for align in ["Left", "Center", "Right"] {
            for rot in [90.0, -90.0, 180.0] {
                let el: Element = serde_json::from_value(serde_json::json!({
                    "type": "sheet", "x": 0.0, "y": 0.0,
                    "cellWidth": [200.0, 200.0], "cellHeight": [200.0],
                    "data": [[null, "转角"]], "outputBorder": false,
                    "infos": [[{}], [{"rotation": rot, "contentAlign": align, "fontPath": ["test.gfont"], "fontSize": 90.0, "lineGap": 8.0, "leftGap": 0.0, "rightGap": 0.0, "topGap": 0.0, "bottomGap": 0.0}]],
                }))
                .unwrap();
                let fs = FontsSetData::defaults(&d);
                let mut fonts = FontLib::open(&dir).unwrap();
                let mut rng = Rngs::with_seed(1);
                let mut ctx = Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi: 96 };
                let out = load_sheet(&mut ctx, &el, &d).unwrap();
                let xs: Vec<f32> = out.iter().filter(|p| p.src.kind != SrcKind::Border).flat_map(|p| p.iter().map(|q| q.1).collect::<Vec<_>>()).collect();
                let (lo, hi) = xs.iter().fold((f32::MAX, f32::MIN), |a, x| (a.0.min(*x), a.1.max(*x)));
                assert!(!xs.is_empty() && lo >= 190.0 && hi <= 410.0, "{align} {rot}：{lo}～{hi}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
