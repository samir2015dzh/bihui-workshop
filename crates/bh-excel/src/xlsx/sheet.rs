//! 工作表→ [`Sheet`]，照 POI `XSSFSheet` / `XSSFRow` / `XSSFCell` /
//! `ColumnHelper`。

use super::styles::Styles;
use super::text;
use super::xml::{self, NS_MAIN};
use crate::model::{Cell, Error, Range, Row, Sheet, Value};
use roxmltree::Node;
use std::collections::BTreeMap;

/// Excel 的最大列数（宽度表最多给到这么多列）。
const MAX_COLS: i64 = 16384;

/// `ST_CellType`（没写是 `n`）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum CellT {
    B,
    N,
    E,
    S,
    Str,
    InlineStr,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FormulaT {
    Normal,
    Array,
    DataTable,
    Shared,
}

struct RawFormula {
    t: FormulaT,
    text: String,
    /// 数组公式的范围（`ref`）。
    range: Option<Range>,
}

struct RawCell {
    t: CellT,
    s: Option<i64>,
    v: Option<String>,
    f: Option<RawFormula>,
    /// `<is>` 的字符串（内联字符串）。
    is: Option<String>,
}

impl RawCell {
    fn parse(c: Node) -> RawCell {
        let t = match xml::attr(c, "t").map(str::trim) {
            Some("b") => CellT::B,
            Some("e") => CellT::E,
            Some("s") => CellT::S,
            Some("str") => CellT::Str,
            Some("inlineStr") => CellT::InlineStr,
            _ => CellT::N,
        };
        let f = xml::child(c, &NS_MAIN, "f").map(|f| RawFormula {
            t: match xml::attr(f, "t").map(str::trim) {
                Some("array") => FormulaT::Array,
                Some("dataTable") => FormulaT::DataTable,
                Some("shared") => FormulaT::Shared,
                _ => FormulaT::Normal,
            },
            text: xml::text(f),
            range: xml::attr(f, "ref").and_then(|r| range_ref(r.trim())),
        });
        RawCell {
            t,
            s: xml::uint_attr(c, "s"),
            v: xml::child(c, &NS_MAIN, "v").map(xml::text),
            f,
            is: xml::child(c, &NS_MAIN, "is").map(text::rst_string),
        }
    }
}

/// POI `CellReference(String)`：`[$]列[$]行`，列、行都可以省略（省略的是 -1）；`Sheet!` 前缀忽略。
/// 格式不对时 POI 抛异常，这里 `None`。返回 `(行, 列)`，列照 POI `getCol()` 截成 short。
pub fn cell_ref(s: &str) -> Option<(i32, i32)> {
    if s.as_bytes().get(s.len().wrapping_sub(5)..).is_some_and(|t| t.eq_ignore_ascii_case(b"#REF!")) {
        return None;
    }
    let s = &s[s.rfind('!').map_or(0, |i| i + 1)..];
    let b = s.as_bytes();
    // 正则 `(\$?[A-Z]+)?(\$?[0-9]+)?`（两组字符类不相交，按顺序吃掉即可）
    let group = |start: usize, class: fn(&u8) -> bool| -> Option<(usize, usize)> {
        let j = if b.get(start) == Some(&b'$') { start + 1 } else { start };
        let mut k = j;
        while k < b.len() && class(&b[k]) {
            k += 1;
        }
        (k > j).then_some((j, k))
    };
    let mut i = 0;
    let col = match group(i, u8::is_ascii_alphabetic) {
        Some((j, k)) => {
            i = k;
            let mut v: i32 = 0;
            for &c in &b[j..k] {
                v = v.wrapping_mul(26).wrapping_add((c.to_ascii_uppercase() - b'A') as i32 + 1);
            }
            v.wrapping_sub(1) as i16 as i32
        }
        None => -1,
    };
    let row = match group(i, u8::is_ascii_digit) {
        Some((j, k)) => {
            i = k;
            s[j..k].parse::<i32>().ok()? - 1
        }
        None => -1,
    };
    (i == b.len()).then_some((row, col))
}

/// POI `CellRangeAddress.valueOf`：`A1:B2` 或单个 `A1`；末尾小于开头时 POI 抛异常，这里 `None`。
pub fn range_ref(s: &str) -> Option<Range> {
    let (a, b) = match s.find(':') {
        Some(i) => (cell_ref(&s[..i])?, cell_ref(&s[i + 1..])?),
        None => {
            let a = cell_ref(s)?;
            (a, a)
        }
    };
    let r = Range { first_row: a.0, last_row: b.0, first_col: a.1, last_col: b.1 };
    (r.last_row >= r.first_row && r.last_col >= r.first_col).then_some(r)
}

/// `FormulaError.forString(code).getCode()`；POI 不认的写法会抛异常，这里当 `#VALUE!`（15）。
fn error_code(v: Option<&str>) -> u8 {
    let Some(v) = v else { return 0 };
    let code: i8 = match v {
        "(no error)" => -1,
        "#NULL!" => 0,
        "#DIV/0!" => 7,
        "#VALUE!" => 15,
        "#REF!" => 23,
        "#NAME?" => 29,
        "#NUM!" => 36,
        "#N/A" => 42,
        "~CIRCULAR~REF~" => -60,
        "~FUNCTION~NOT~IMPLEMENTED~" => -30,
        _ => 15,
    };
    code as u8
}

/// 数值单元格的值（`getNumericCellValue`）和 `<v>` 原文。`<v>` 是空串时 POI 给 0；
/// 解析不了时 POI 抛异常，这里当文字。
fn number(v: Option<&String>, blank_if_missing: bool) -> (Value, Option<String>) {
    match v {
        None if blank_if_missing => (Value::Blank, None),
        None => (Value::Number(0.0), None),
        Some(v) if v.is_empty() => (Value::Number(0.0), Some(String::new())),
        Some(v) => match xml::java_parse_double(v) {
            Some(n) => (Value::Number(n), Some(v.clone())),
            None => (Value::Text(v.clone()), None),
        },
    }
}

impl RawCell {
    /// 不是公式时的值（`getBaseCellType(true)` + 各 getter）。
    fn plain_value(&self, sst: &[String]) -> (Value, Option<String>) {
        match self.t {
            CellT::B => (Value::Bool(self.v.as_deref() == Some("1")), None),
            CellT::N => number(self.v.as_ref(), true),
            CellT::E => (Value::Error(error_code(self.v.as_deref())), None),
            CellT::S => {
                // Integer.parseInt(v) 再取共享字符串；写坏了或越界时 POI 抛异常，这里给空串
                let s = self.v.as_deref().and_then(|v| v.parse::<usize>().ok()).and_then(|i| sst.get(i)).cloned();
                (Value::Text(s.unwrap_or_default()), None)
            }
            CellT::Str => (Value::Text(self.v.clone().unwrap_or_default()), None),
            CellT::InlineStr => (Value::Text(self.is.clone().or_else(|| self.v.clone()).unwrap_or_default()), None),
        }
    }

    /// 公式的缓存结果（`getBaseCellType(false)`：没有 `<v>` 的数值也算 NUMERIC，值 0；
    /// 字符串类一律取 `<v>` 原文，不查共享字符串表）。
    fn cached_value(&self) -> (Value, Option<String>) {
        match self.t {
            CellT::B => (Value::Bool(self.v.as_deref() == Some("1")), None),
            CellT::N => number(self.v.as_ref(), false),
            CellT::E => (Value::Error(error_code(self.v.as_deref())), None),
            CellT::S | CellT::Str | CellT::InlineStr => (Value::Text(self.v.clone().unwrap_or_default()), None),
        }
    }
}

/// `<col>` 里用得到的部分。
#[derive(Clone, Copy)]
struct ColSpec {
    min: i64,
    max: i64,
    width: Option<f64>,
}

/// POI `ColumnHelper.cleanColumns`：把（可能重叠的）`<col>` 整理成按 (min, max) 排序的集合。
/// 照搬 POI 的做法（包括它找重叠时的毛病），`getColumn` 取排序后第一个覆盖该列的条目。
fn clean_columns(cols: &[ColSpec]) -> Vec<ColSpec> {
    let overlaps = |a: (i64, i64), b: (i64, i64)| a.0.max(b.0) <= a.1.min(b.1);
    let mut tracked: BTreeMap<(i64, i64), Option<f64>> = BTreeMap::new();
    for nc in cols {
        let key = (nc.min, nc.max);
        // TreeSet.lower(newCol)，再 tailSet(lower, overlaps(lower, newCol))，遇到第一个不重叠的就停
        let lower = tracked.range(..key).next_back().map(|(k, _)| *k);
        let candidates: Vec<((i64, i64), Option<f64>)> = match lower {
            None => tracked.iter().map(|(k, w)| (*k, *w)).collect(),
            Some(l) if overlaps(l, key) => tracked.range(l..).map(|(k, w)| (*k, *w)).collect(),
            Some(l) => tracked.range((std::ops::Bound::Excluded(l), std::ops::Bound::Unbounded)).map(|(k, w)| (*k, *w)).collect(),
        };
        let overlapping: Vec<((i64, i64), Option<f64>)> = candidates.into_iter().take_while(|(k, _)| overlaps(key, *k)).collect();
        if overlapping.is_empty() {
            tracked.entry(key).or_insert(nc.width);
            continue;
        }
        for (k, _) in &overlapping {
            tracked.remove(k);
        }
        for &((emin, emax), ew) in &overlapping {
            let ov = (emin.max(nc.min), emax.min(nc.max));
            tracked.entry(ov).or_insert(nc.width.or(ew));
            let before_w = if emin < nc.min { ew } else { nc.width };
            let before = (emin.min(nc.min), ov.0 - 1);
            if before.0 <= before.1 {
                tracked.entry(before).or_insert(before_w);
            }
            let after_w = if emax > nc.max { ew } else { nc.width };
            let after = (ov.1 + 1, emax.max(nc.max));
            if after.0 <= after.1 {
                tracked.entry(after).or_insert(after_w);
            }
        }
    }
    tracked.into_iter().map(|((min, max), width)| ColSpec { min, max, width }).collect()
}

/// `XSSFSheet.getColumnWidthInPixels`：`(int)(width * 256)`，再 `/256 * 7.001699924468994`，转 float。
fn width_px(width: f64) -> f32 {
    let w256 = (width * 256.0) as i32; // 标准 (int)：饱和，NaN 为 0
    ((w256 as f32 as f64) / 256.0 * 7.001_699_924_468_994) as f32
}

/// 图表页（`XSSFChartSheet`）：POI 读的是一张空白工作表（`defaultRowHeight` 15、没有列宽）。
pub fn blank_sheet(name: String) -> Sheet {
    let px = width_px(8.0);
    Sheet {
        name,
        rows: BTreeMap::new(),
        merges: Vec::new(),
        default_row_height_pt: 15.0,
        col_widths_px: vec![px; 16],
        default_col_width_px: px,
    }
}

pub fn parse_sheet(text: &str, name: String, part: &str, sst: &[String], styles: &Styles) -> Result<Sheet, Error> {
    let doc = xml::parse(text, part)?;
    let ws = doc.root_element();
    let fmt_pr = xml::child(ws, &NS_MAIN, "sheetFormatPr");
    // getDefaultRowHeightInPoints：没有 sheetFormatPr 或没写 defaultRowHeight 都是 0
    let default_row_height_pt = fmt_pr.and_then(|p| xml::double_attr(p, "defaultRowHeight")).unwrap_or(0.0) as f32;
    // getDefaultColumnWidth：sheetFormatPr 的 baseColWidth（属性缺省 8），没有 sheetFormatPr 也是 8
    let base_col_width = fmt_pr.and_then(|p| xml::uint_attr(p, "baseColWidth")).unwrap_or(8) as i32;

    // ---- 行和单元格（XSSFSheet.initRows / XSSFRow / XSSFCell 构造） ----
    let mut rows: BTreeMap<i64, (Option<f64>, BTreeMap<i32, RawCell>)> = BTreeMap::new();
    let mut array_ranges: Vec<Range> = Vec::new();
    if let Some(data) = xml::child(ws, &NS_MAIN, "sheetData") {
        for row in xml::children(data, &NS_MAIN, "row") {
            let mut cells: BTreeMap<i32, RawCell> = BTreeMap::new();
            for c in xml::children(row, &NS_MAIN, "c") {
                // 有 r 取 r 的列；没有就是「当前最大列号 + 1」，第一个是 0
                let col = match xml::attr(c, "r") {
                    Some(r) => match cell_ref(r.trim()) {
                        Some((_, col)) => col,
                        None => continue, // POI 在这里抛异常
                    },
                    None => cells.keys().next_back().map_or(0, |&k| k + 1),
                };
                let raw = RawCell::parse(c);
                // XSSFSheet.onReadCell：记下数组公式的范围
                if let Some(RawFormula { t: FormulaT::Array, range: Some(r), .. }) = &raw.f {
                    array_ranges.push(*r);
                }
                if col < 0 {
                    continue; // 只写了行号的 r：POI 列号 -1，模型放不下
                }
                cells.insert(col, raw);
            }
            // 没有 r 的行：getLastRowNum() + 2（还没有行时是 1），即上一行号 + 1
            let r1 = match xml::uint_attr(row, "r") {
                Some(r) => r,
                None => match rows.keys().next_back() {
                    Some(&last) => last.saturating_add(2),
                    None => 1,
                },
            };
            let Some(r0) = r1.checked_sub(1) else { continue };
            rows.insert(r0, (xml::double_attr(row, "ht"), cells));
        }
    }

    // 行从上往下走，手边只留盖得到这一行的数组区域（按文件里的先后）：几万个数组公式时不用每格从头找
    let mut waiting: Vec<usize> = (0..array_ranges.len()).collect();
    waiting.sort_by_key(|&i| std::cmp::Reverse(array_ranges[i].first_row));
    let mut near: Vec<usize> = Vec::new();

    let mut out_rows: BTreeMap<u32, Row> = BTreeMap::new();
    let mut max_col: i32 = -1;
    for (&r, (ht, cells)) in &rows {
        if !(0..1_048_576).contains(&r) {
            continue; // r="0" → 行号 -1，或超出 Excel 最大行号上限
        }
        let Ok(rnum) = u32::try_from(r) else { continue };
        near.retain(|&i| array_ranges[i].last_row as i64 >= r);
        while let Some(i) = waiting.pop_if(|i| array_ranges[*i].first_row as i64 <= r) {
            if array_ranges[i].last_row as i64 >= r {
                near.insert(near.partition_point(|&n| n < i), i);
            }
        }
        let mut out_cells = BTreeMap::new();
        for (&c, raw) in cells {
            max_col = max_col.max(c);
            let array = near.iter().map(|&i| &array_ranges[i]).find(|a| (a.first_col..=a.last_col).contains(&c));
            let is_formula = raw.f.as_ref().is_some_and(|f| f.t != FormulaT::DataTable) || array.is_some();
            let (value, num_text) = if is_formula {
                let (cached, num_text) = raw.cached_value();
                // getCellFormula：数组公式区域里没写公式文本的取左上角那格的；共享公式的从属格给空串
                let own = raw.f.as_ref().map(|f| f.text.as_str()).unwrap_or("");
                let formula = match array {
                    Some(a) if own.is_empty() => rows
                        .get(&(a.first_row as i64))
                        .and_then(|(_, cs)| cs.get(&a.first_col))
                        .and_then(|m| m.f.as_ref())
                        .map(|f| f.text.clone())
                        .unwrap_or_default(),
                    _ => own.to_string(),
                };
                (Value::Formula { formula, cached: Box::new(cached) }, num_text)
            } else {
                raw.plain_value(sst)
            };
            let Ok(cnum) = u32::try_from(c) else { continue };
            out_cells.insert(cnum, Cell { value, style: styles.style(raw.s), num_text, red_text: None });
        }
        let height_pt = ht.map_or(default_row_height_pt, |h| h as f32);
        out_rows.insert(rnum, Row { height_pt, cells: out_cells });
    }

    // ---- 合并区域（getMergedRegions：第一个 mergeCells 里的，顺序同文件） ----
    let mut merges = Vec::new();
    if let Some(mc) = xml::child(ws, &NS_MAIN, "mergeCells") {
        for m in xml::children(mc, &NS_MAIN, "mergeCell") {
            if let Some(r) = xml::attr(m, "ref").and_then(|r| range_ref(r.trim())) {
                merges.push(r);
            }
        }
    }

    // ---- 列宽（ColumnHelper + getColumnWidthInPixels） ----
    let mut specs = Vec::new();
    for cols in xml::children(ws, &NS_MAIN, "cols") {
        for col in xml::children(cols, &NS_MAIN, "col") {
            specs.push(ColSpec {
                min: xml::uint_attr(col, "min").unwrap_or(0),
                max: xml::uint_attr(col, "max").unwrap_or(0),
                width: xml::double_attr(col, "width"),
            });
        }
    }
    let cleaned = clean_columns(&specs);
    let default_col_width_px = width_px(base_col_width as f64);
    let max_merge_col = merges.iter().map(|m| m.last_col).max().unwrap_or(-1);
    let explicit = cleaned.iter().filter(|c| c.width.is_some()).map(|c| c.max.min(MAX_COLS)).max().unwrap_or(0);
    let n = ((max_col.max(max_merge_col) as i64 + 2).max(16).max(explicit)).min(MAX_COLS.max(16)) as usize;
    let col_widths_px = (0..n)
        .map(|c| {
            let idx1 = c as i64 + 1;
            match cleaned.iter().find(|s| s.min <= idx1 && s.max >= idx1).and_then(|s| s.width) {
                Some(w) => width_px(w),
                None => default_col_width_px,
            }
        })
        .collect();

    Ok(Sheet { name, rows: out_rows, merges, default_row_height_pt, col_widths_px, default_col_width_px })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs() {
        assert_eq!(cell_ref("A1"), Some((0, 0)));
        assert_eq!(cell_ref("$B$3"), Some((2, 1)));
        assert_eq!(cell_ref("xfd1048576"), Some((1_048_575, 16383)));
        assert_eq!(cell_ref("C"), Some((-1, 2)));
        assert_eq!(cell_ref("7"), Some((6, -1)));
        assert_eq!(cell_ref("A1B"), None);
        assert_eq!(cell_ref("Sheet1!AA10"), Some((9, 26)));
        assert_eq!(cell_ref("表!A1"), Some((0, 0)));
        assert_eq!(cell_ref("表!#REF!"), None);
        assert_eq!(range_ref("表!A1:B2"), Some(Range { first_row: 0, last_row: 1, first_col: 0, last_col: 1 }));
        assert_eq!(range_ref("B2:C3"), Some(Range { first_row: 1, last_row: 2, first_col: 1, last_col: 2 }));
        assert_eq!(range_ref("C3:B2"), None);
    }

    #[test]
    fn columns() {
        let c = |min, max, width| ColSpec { min, max, width };
        // 后写的覆盖重叠部分
        let r = clean_columns(&[c(1, 5, Some(10.0)), c(3, 3, Some(20.0))]);
        let k: Vec<_> = r.iter().map(|s| (s.min, s.max, s.width)).collect();
        assert_eq!(k, vec![(1, 2, Some(10.0)), (3, 3, Some(20.0)), (4, 5, Some(10.0))]);
        // 后写的没写宽度：保留原来的宽度
        let r = clean_columns(&[c(1, 5, Some(10.0)), c(3, 3, None)]);
        assert_eq!(r.iter().find(|s| s.min == 3).unwrap().width, Some(10.0));
    }
}
