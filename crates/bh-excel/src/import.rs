//! 工作表导入引擎：将解析后的表格数据按规则筛选、合并压缩并裁剪为排版表格元素数据。
//!
//! 规则：
//! - 默认仅导入**红字**（字体颜色 R≠0、G=0、B=0）且非空白的单元格，其余为 `None`（亦支持全量导入模式）。
//! - 任一单元格上下边框为蓝色（调色板索引 12）时免裁边；否则裁掉四周全空的行列（合并区域计入边界）。
//! - 合并压缩：若某列在所有行均与左侧列同属同一合并区域，则合并删除该列（行同理，先列后行）。
//! - 行高 = `round(磅 / 72 × dpi)`（空行为 0，表示自动高度）；列宽换算为像素宽度。
//! - 行高与列宽随合并压缩和裁边同步合并或截取，保持与单元格矩阵逐项对齐。

use crate::format::{cell_text, format_cell};
use crate::model::{Error, Range, Sheet, Value, Workbook};

/// 导入后的结构化表格数据。
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedSheet {
    /// 单元格文字，`data[行][列]`，每行一样长。
    pub data: Vec<Vec<Option<String>>>,
    pub merges: Vec<Range>,
    /// 行高（像素），和 `data` 的行一一对应；0 表示原表这一行没有单元格（自动高度）。
    pub heights: Vec<f32>,
    /// 列宽（像素），和 `data` 的列一一对应。
    pub widths: Vec<f32>,
}

impl ImportedSheet {
    pub fn rows(&self) -> usize {
        self.data.len()
    }

    pub fn cols(&self) -> usize {
        self.data.first().map_or(0, Vec::len)
    }

    /// 对应表格对话框勾选「自动段落」：
    /// 对每个非空单元格补缩进（每段开头加 `gp_num` 个 `\t`，结尾加 `\n`）。
    pub fn apply_auto_paragraph(&mut self, gp_num: i32) {
        let gp = gp_num.max(0) as usize;
        for row in &mut self.data {
            for cell in row.iter_mut() {
                let Some(s) = cell.as_ref() else { continue };
                if s.encode_utf16().all(|u| u <= ' ' as u16) {
                    *cell = Some(String::new());
                    continue;
                }
                let mut parts: Vec<&str> = s.split('\n').collect();
                while parts.len() > 1 && parts.last() == Some(&"") {
                    parts.pop();
                }
                let mut out = String::new();
                for p in parts {
                    for _ in 0..gp {
                        out.push('\t');
                    }
                    out.push_str(p);
                    out.push('\n');
                }
                *cell = Some(out);
            }
        }
    }

    /// 表格弹窗「添加 / 更新」时的「自动段落」：
    /// 每段开头加 `gp_num` 个 `\t`、结尾加 `\n`。和 标准差异：先去掉每段已有的行首 `\t` 再缩进，
    /// 这样编辑已有表格再次「更新」时缩进不会越叠越多。全空白的格子变成空串。
    pub fn auto_paragraph_text(s: &str, gp_num: usize) -> String {
        if s.encode_utf16().all(|u| u <= ' ' as u16) {
            return String::new();
        }
        let mut parts: Vec<&str> = s.split('\n').collect();
        while parts.len() > 1 && parts.last() == Some(&"") {
            parts.pop();
        }
        let mut out = String::new();
        for p in parts {
            out.extend(std::iter::repeat_n('\t', gp_num));
            out.push_str(p.trim_start_matches('\t'));
            out.push('\n');
        }
        out
    }

    /// 对应表格对话框「自动分页」总页数（`ceil(总行数 / 每页行数)`）。
    pub fn page_count(&self, rows_per_page: usize) -> usize {
        let n = self.data.len();
        if n == 0 {
            return 0;
        }
        let step = if rows_per_page == 0 { n } else { rows_per_page };
        n.div_ceil(step)
    }

    /// 对应表格对话框「自动分页」（）：按 `rows_per_page` 取出第 `page_index` 页的子表，
    /// 行高与合并区域同步裁剪到该页行范围。
    pub fn page_slice(&self, rows_per_page: usize, page_index: usize) -> ImportedSheet {
        let total = self.data.len();
        if total == 0 {
            return self.clone();
        }
        let step = if rows_per_page == 0 { total } else { rows_per_page };
        let pages = self.page_count(step);
        let idx = page_index.min(pages.saturating_sub(1));
        let start = idx * step;
        let end = (start + step).min(total);
        let sub_len = (end - start) as i32;
        let data = self.data[start..end].to_vec();
        let heights = if self.heights.len() >= end {
            self.heights[start..end].to_vec()
        } else {
            (start..end).map(|r| self.heights.get(r).copied().unwrap_or(0.0)).collect()
        };
        let s_i32 = start as i32;
        let e_i32 = end as i32 - 1;
        let merges = self
            .merges
            .iter()
            .filter(|m| m.last_row >= s_i32 && m.first_row <= e_i32)
            .map(|m| Range {
                first_row: (m.first_row - s_i32).max(0),
                last_row: (m.last_row - s_i32).min(sub_len - 1),
                first_col: m.first_col,
                last_col: m.last_col,
            })
            .collect();
        ImportedSheet { data, merges, heights, widths: self.widths.clone() }
    }

    /// 检查导入后的表格是否包含任何非空白单元格文字。
    pub fn has_any_text(&self) -> bool {
        self.data
            .iter()
            .flatten()
            .any(|c| c.as_deref().is_some_and(|s| !s.trim().is_empty()))
    }
}

/// 蓝色在 POI `IndexedColors` 里的序号。
const BLUE: i16 = 12;
const LIMIT: i32 = 10000;

/// （返回值又存回 float）。
fn java_round(x: f32) -> f32 {
    if x >= 0.0 {
        x.round()
    } else {
        (x + 0.5).floor()
    }
}

/// 导入第 `index` 个工作表（只导红字）。越界返回 None。`dpi` 是设置里的 `dpi`。
pub fn import_sheet(wb: &Workbook, index: usize, dpi: i32) -> Result<Option<ImportedSheet>, Error> {
    import_sheet_with_options(wb, index, dpi, true)
}

/// 导入第 `index` 个工作表；`red_only = false` 时不限字体颜色（导入全部非空单元格）。
pub fn import_sheet_with_options(wb: &Workbook, index: usize, dpi: i32, red_only: bool) -> Result<Option<ImportedSheet>, Error> {
    let Some(sheet) = wb.sheets.get(index) else {
        return Ok(None);
    };
    import(wb, sheet, dpi, red_only).map(Some)
}

/// 导入网格总格数上限（约 100 MB 的空格子）。行列各自最多一万出头，乘起来能到一亿格、几个 GB。
const MAX_CELLS: usize = 4_000_000;

fn import(wb: &Workbook, sheet: &Sheet, dpi: i32, red_only: bool) -> Result<ImportedSheet, Error> {
    let last_row = sheet.last_row_num().clamp(0, LIMIT);
    let nrows = (last_row + 1) as usize;
    // 分配之前先量一下网格会有多大（每行按出现过的最大列数补齐）
    let widest = sheet
        .rows
        .iter()
        .take_while(|(&r, _)| r as i32 <= last_row)
        .map(|(_, row)| (row.last_cell_num().min(LIMIT) + 1).max(0) as usize)
        .max()
        .unwrap_or(0);
    if nrows.saturating_mul(widest) > MAX_CELLS {
        return Err(Error::Format(format!(
            "表格太大：约 {nrows} 行 × {widest} 列，超过导入上限 {MAX_CELLS} 格，请删掉多余的空行空列再导入"
        )));
    }
    let mut data: Vec<Option<Vec<Option<String>>>> = vec![None; nrows];
    let mut heights = vec![0f32; nrows];
    let mut merges = sheet.merges.clone();
    let mut max_len = 0i32; // 标准 var5
    let mut max_col = 0i32; // 标准 var7
    let mut crop = true;

    for r in sheet.first_row_num()..=last_row {
        let Some(row) = sheet.rows.get(&(r as u32)) else { continue };
        let first = row.first_cell_num();
        let last = row.last_cell_num().min(LIMIT);
        max_len = (last + 1).max(max_len);
        if last == -1 || first == -1 {
            continue;
        }
        let mut line: Vec<Option<String>> = vec![None; max_len as usize];
        for c in first..=last {
            let Some(cell) = row.cells.get(&(c as u32)) else {
                max_col = max_col.max(c - 1);
                continue;
            };
            max_col = max_col.max(c);
            let st = &cell.style;
            if st.bottom_border_color == BLUE && st.top_border_color == BLUE {
                crop = false;
            }
            let red = matches!(st.font_rgb, Some([r, 0, 0]) if r != 0);
            if (red_only && !red) || cell.value == Value::Blank {
                continue;
            }
            line[c as usize] = if red_only && cell.red_text.is_some() {
                cell.red_text.clone()
            } else {
                match &cell.value {
                    Value::Number(_) => Some(
                        format_cell(wb.kind, wb.date1904, cell)
                            .map_err(|_| Error::Format(format!("第 {} 行第 {} 列的数值格式化失败", r + 1, c + 1)))?,
                    ),
                    Value::Formula { cached, .. } => match format_cell(wb.kind, wb.date1904, cell) {
                        Ok(s) => Some(s),
                        // getRichStringCellValue()：只有缓存结果是文字时才拿得到
                        Err(()) => match &**cached {
                            Value::Text(s) => Some(s.clone()),
                            Value::Blank => Some(String::new()),
                            _ => None,
                        },
                    },
                    _ => cell_text(wb.kind, cell),
                }
            };
        }
        heights[r as usize] = java_round(row.height_pt / 72.0 * dpi as f32);
        data[r as usize] = Some(line);
    }

    let ncols = (max_col + 1) as usize;
    let widths: Vec<f32> = (0..ncols).map(|c| sheet.col_width_px(c)).collect();

    // 标准 a(String[][], int)：每行补齐/截成 ncols 列
    let mut data: Vec<Vec<Option<String>>> = data
        .into_iter()
        .map(|row| {
            let mut v = row.unwrap_or_default();
            v.resize(ncols, None);
            v
        })
        .collect();

    let mut widths = widths;
    collapse(&mut data, &mut merges, &mut heights, &mut widths);
    if crop {
        let (cropped, b) = crop_empty(data, &mut merges, last_row);
        data = cropped;
        if let Some([left, right, top, bottom]) = b {
            // 真的裁了（表里有字）；全空时原样不动
            heights = heights[top..=bottom].to_vec();
            if !widths.is_empty() {
                widths = widths[left..=right].to_vec();
            }
        }
    }
    Ok(ImportedSheet { data, merges, heights, widths })
}

/// 删掉第 idx 项并到前一项上。行高两项都大于 0 才相加，否则给 0（自动高度）。
fn merge_into(v: &mut Vec<f32>, idx: usize, heights: bool) {
    if idx == 0 || idx >= v.len() {
        return;
    }
    let (a, b) = (v[idx - 1], v[idx]);
    v[idx - 1] = if !heights || (a > 0.0 && b > 0.0) { a + b } else { 0.0 };
    v.remove(idx);
}

/// 删掉整列（整行）都和左边（上边）同属一个合并区域的列（行），
/// 列宽（行高）一起并过去。
fn collapse(data: &mut Vec<Vec<Option<String>>>, merges: &mut [Range], heights: &mut Vec<f32>, widths: &mut Vec<f32>) {
    // 删掉一列不影响左边已经看过的，接着看同一个位置就行（以前每删一列、一行都从头再扫，长表要等很久）
    let mut c = 1;
    {
        while c < data[0].len() as i32 {
            let all = (0..data.len() as i32).all(|r| merges.iter().any(|m| m.is_in_range(r, c) && m.is_in_range(r, c - 1)));
            if !all {
                c += 1;
                continue;
            }
            for row in data.iter_mut() {
                row.remove(c as usize);
            }
            merge_into(widths, c as usize, false);
            for m in merges.iter_mut() {
                if m.first_col >= c {
                    m.first_col = (m.first_col - 1).max(0);
                    m.last_col -= 1;
                } else if m.last_col >= c {
                    m.last_col -= 1;
                }
            }
        }
    }
    let mut r = 1;
    {
        while r < data.len() as i32 {
            let all = (0..data[r as usize].len() as i32)
                .all(|c| merges.iter().any(|m| m.is_in_range(r, c) && m.is_in_range(r - 1, c)));
            if !all {
                r += 1;
                continue;
            }
            data.remove(r as usize);
            merge_into(heights, r as usize, true);
            for m in merges.iter_mut() {
                if m.first_row >= r {
                    m.first_row = (m.first_row - 1).max(0);
                    m.last_row -= 1;
                } else if m.last_row >= r {
                    m.last_row -= 1;
                }
            }
        }
    }
}

/// 裁掉四周全空的行列，合并区域跟着平移并截到新范围里。
/// 返回裁剪后的表格和保留的范围 [左, 右, 上, 下]（全空、没裁时 None）。
#[allow(clippy::type_complexity)]
fn crop_empty(data: Vec<Vec<Option<String>>>, merges: &mut Vec<Range>, last_row: i32) -> (Vec<Vec<Option<String>>>, Option<[usize; 4]>) {
    let limit = last_row.min(LIMIT);
    let nrows = data.len();
    let ncols = data[0].len();
    // 合并区域左上角有字时，区域的右边、下边也算进范围
    let mut min_right = 0i32;
    let mut min_bottom = 0i32;
    for m in merges.iter() {
        let (fr, fc) = (m.first_row.max(0), m.first_col.max(0));
        let lr = if m.last_row < 0 { nrows as i32 - 1 } else { m.last_row };
        let lc = if m.last_col < 0 { ncols as i32 - 1 } else { m.last_col };
        if fr < limit
            && fc < limit
            && (fr as usize) < nrows
            && (fc as usize) < data[fr as usize].len()
            && data[fr as usize][fc as usize].is_some()
        {
            min_right = min_right.max(lc);
            min_bottom = min_bottom.max(lr);
        }
    }
    if nrows > 0 {
        min_right = min_right.min(ncols as i32 - 1);
    }
    min_bottom = min_bottom.min(nrows as i32 - 1);

    let row_has = |r: usize| data[r].iter().any(Option::is_some);
    let col_has = |c: usize| data.iter().any(|row| row[c].is_some());
    let top = (0..nrows).find(|&r| row_has(r));
    let bottom = (0..nrows).rev().find(|&r| row_has(r));
    let left = (0..ncols).find(|&c| col_has(c));
    let right = (0..ncols).rev().find(|&c| col_has(c));

    let mut b = [0i32; 4]; // 左、右、上、下
    let out = match (top, left) {
        (Some(top), Some(left)) => {
            let right = (right.unwrap() as i32).max(min_right) as usize;
            let bottom = (bottom.unwrap() as i32).max(min_bottom) as usize;
            b = [left as i32, right as i32, top as i32, bottom as i32];
            let v: Vec<_> = data[top..=bottom].iter().map(|row| row[left..=right].to_vec()).collect();
            (v, Some([left, right, top, bottom]))
        }
        _ => (data, None),
    };
    *merges = merges
        .iter()
        .filter_map(|m| {
            let m_fc = m.first_col.max(0);
            let m_lc = if m.last_col < 0 { ncols as i32 - 1 } else { m.last_col };
            let m_fr = m.first_row.max(0);
            let m_lr = if m.last_row < 0 { nrows as i32 - 1 } else { m.last_row };
            let fc = (m_fc - b[0]).max(0);
            let lc = (m_lc - b[0]).min(b[1] - b[0]);
            let fr = (m_fr - b[2]).max(0);
            let lr = (m_lr - b[2]).min(b[3] - b[2]);
            (lc >= fc && lr >= fr).then_some(Range { first_row: fr, last_row: lr, first_col: fc, last_col: lc })
        })
        .collect();
    out
}

#[cfg(test)]
mod auto_paragraph_tests {
    use super::ImportedSheet;

    #[test]
    fn auto_paragraph_text_indents_each_paragraph_and_is_idempotent() {
        let once = ImportedSheet::auto_paragraph_text("第一段\n第二段\n", 2);
        assert_eq!(once, "\t\t第一段\n\t\t第二段\n");
        assert_eq!(ImportedSheet::auto_paragraph_text(&once, 2), once, "再次更新缩进不应叠加");
        assert_eq!(ImportedSheet::auto_paragraph_text(&once, 1), "\t第一段\n\t第二段\n");
        assert_eq!(ImportedSheet::auto_paragraph_text("  \n ", 1), "");
    }
}

#[cfg(test)]
mod size_limit_tests {
    use super::*;
    use crate::model::{Cell, Kind, Row, Style};
    use std::collections::BTreeMap;

    fn sheet(rows: &[(u32, u32)]) -> Workbook {
        let mut map = BTreeMap::new();
        for &(r, c) in rows {
            let cell = Cell {
                value: Value::Text("x".into()),
                style: Style { format_index: 0, format: String::new(), top_border_color: 8, bottom_border_color: 8, font_rgb: Some([255, 0, 0]) },
                num_text: None,
                red_text: None,
            };
            map.insert(r, Row { height_pt: 15.0, cells: BTreeMap::from([(c, cell)]) });
        }
        let sheet = Sheet {
            name: "表1".into(),
            rows: map,
            merges: Vec::new(),
            default_row_height_pt: 15.0,
            default_col_width_px: 64.0,
            col_widths_px: vec![64.0; 16],
        };
        Workbook { kind: Kind::Xlsx, date1904: false, sheets: vec![sheet] }
    }

    #[test]
    fn huge_sparse_grid_is_rejected_before_allocating() {
        // 两个格子撑出 10001 × 10001 的网格（约一亿格）：先量尺寸、超限直接报错
        let wb = sheet(&[(0, 0), (10_000, 10_000)]);
        let err = import_sheet(&wb, 0, 96).unwrap_err();
        assert!(err.to_string().contains("表格太大"), "{err}");
        // 正常大小照常导入
        let ok = import_sheet(&sheet(&[(0, 0), (3, 2)]), 0, 96).unwrap().unwrap();
        assert_eq!(ok.data.len(), 4);
    }
}
