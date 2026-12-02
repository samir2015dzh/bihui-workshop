//! 工作簿模型：读取器（`xlsx`、`xls`）把文件读成这个模型，语义一律照 Apache POI 4.0 的 usermodel，
//! 导入器（`import`）和格式化（`format`）只看这个模型。对照基准：`golden\tools\excelimport\import.json`
//! 。

use std::collections::BTreeMap;

/// 文件格式（有几处 POI 行为两者不同，比如数值转字符串、列宽像素）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Xls,
    Xlsx,
}

#[derive(Debug, Clone)]
pub struct Workbook {
    pub kind: Kind,
    /// 1904 日期系统（`workbookPr date1904` / BIFF `DATEMODE`）。
    pub date1904: bool,
    pub sheets: Vec<Sheet>,
}

#[derive(Debug, Clone)]
pub struct Sheet {
    pub name: String,
    /// 存在的行（POI `getRow(r) != null` 的那些），按行号。
    pub rows: BTreeMap<u32, Row>,
    /// 合并区域，顺序同 POI `getMergedRegions()`。
    pub merges: Vec<Range>,
    /// POI `getDefaultRowHeightInPoints()`。
    pub default_row_height_pt: f32,
    /// POI `getColumnWidthInPixels(col)` 的结果，下标是列号。读取器至少给到 `max(最大列号 + 2, 16)` 列，
    /// 再往后用 。
    pub col_widths_px: Vec<f32>,
    pub default_col_width_px: f32,
}

impl Sheet {
    /// POI `getFirstRowNum()`：没有行时 0（XSSF 返回 0，HSSF 也是 0）。
    pub fn first_row_num(&self) -> i32 {
        self.rows.keys().next().map_or(0, |&r| r as i32)
    }

    /// POI `getLastRowNum()`：没有行时 0。
    pub fn last_row_num(&self) -> i32 {
        self.rows.keys().next_back().map_or(0, |&r| r as i32)
    }

    pub fn col_width_px(&self, col: usize) -> f32 {
        self.col_widths_px.get(col).copied().unwrap_or(self.default_col_width_px)
    }
}

#[derive(Debug, Clone)]
pub struct Row {
    /// POI `getHeightInPoints()`（没写行高时是工作表默认行高）。
    pub height_pt: f32,
    /// 存在的单元格（POI `getCell(c) != null`），按列号。
    pub cells: BTreeMap<u32, Cell>,
}

impl Row {
    /// POI `getFirstCellNum()`：没有单元格时 -1。
    pub fn first_cell_num(&self) -> i32 {
        self.cells.keys().next().map_or(-1, |&c| c as i32)
    }

    /// POI `getLastCellNum()`：最后一个单元格的列号 + 1；没有单元格时 -1。
    pub fn last_cell_num(&self) -> i32 {
        self.cells.keys().next_back().map_or(-1, |&c| (c as i32).saturating_add(1))
    }
}

/// 单元格的值（POI `getCellType()`；公式单元格带缓存结果）。
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Blank,
    Number(f64),
    Text(String),
    Bool(bool),
    /// Excel 错误码（`#DIV/0!` = 7 等，POI `getErrorCellValue()`）。
    Error(u8),
    /// 公式：公式文本（可以为空）+ 缓存结果（`Blank` 表示没有缓存）。
    Formula { formula: String, cached: Box<Value> },
}

#[derive(Debug, Clone)]
pub struct Cell {
    pub value: Value,
    pub style: Style,
    /// 数值（含公式的数值缓存结果）在文件里的原始文本：XSSF 是 `<v>` 的原文（POI `setCellType(STRING)` 后
    /// `getStringCellValue()` 拿到的就是它，格式化「常规」数字时 标准 会再 `Float.parseFloat` 这段文本）。
    /// HSSF 没有原文（POI 用 `NumberToTextConverter.toText`），给 `None`。
    pub num_text: Option<String>,
    /// Word `.docx` 单元格在红黑混排时单独提取的红字文本（`red_only = true` 时优先使用，`red_only = false` 时仍用 `value` 完整文本）。
    pub red_text: Option<String>,
}

/// 单元格样式里导入用得到的部分。
#[derive(Debug, Clone, PartialEq)]
pub struct Style {
    /// POI `getDataFormat()`。
    pub format_index: i16,
    /// POI `getDataFormatString()`（内置格式查 `BUILTIN_FORMATS`，自定义的取文件里的字符串）。
    pub format: String,
    /// POI `getTopBorderColor()` / `getBottomBorderColor()`（调色板序号；蓝色是 12）。
    pub top_border_color: i16,
    pub bottom_border_color: i16,
    /// 字体颜色，口径导入器：XSSF 取 `XSSFFont.getXSSFColor().getARGB()` 的 R、G、B（**有符号字节**，
    /// 0xFF 是 -1）；HSSF 取调色板 `getTriplet()`（0..255）。取不到颜色时 `None`。
    pub font_rgb: Option<[i32; 3]>,
}

/// 合并区域（行列都含两端）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    pub first_row: i32,
    pub last_row: i32,
    pub first_col: i32,
    pub last_col: i32,
}

impl Range {
    pub fn is_in_range(&self, row: i32, col: i32) -> bool {
        row >= self.first_row && row <= self.last_row && col >= self.first_col && col <= self.last_col
    }
}

/// POI `BuiltinFormats`（4.0）：序号 0..=49 的内置格式字符串，`reserved-0x..` 是保留位。
pub const BUILTIN_FORMATS: [&str; 50] = [
    "General",
    "0",
    "0.00",
    "#,##0",
    "#,##0.00",
    "\"$\"#,##0_);(\"$\"#,##0)",
    "\"$\"#,##0_);[Red](\"$\"#,##0)",
    "\"$\"#,##0.00_);(\"$\"#,##0.00)",
    "\"$\"#,##0.00_);[Red](\"$\"#,##0.00)",
    "0%",
    "0.00%",
    "0.00E+00",
    "# ?/?",
    "# ??/??",
    "m/d/yy",
    "d-mmm-yy",
    "d-mmm",
    "mmm-yy",
    "h:mm AM/PM",
    "h:mm:ss AM/PM",
    "h:mm",
    "h:mm:ss",
    "m/d/yy h:mm",
    "reserved-0x17",
    "reserved-0x18",
    "reserved-0x19",
    "reserved-0x1A",
    "reserved-0x1B",
    "reserved-0x1C",
    "reserved-0x1D",
    "reserved-0x1E",
    "reserved-0x1F",
    "reserved-0x20",
    "reserved-0x21",
    "reserved-0x22",
    "reserved-0x23",
    "reserved-0x24",
    "#,##0_);(#,##0)",
    "#,##0_);[Red](#,##0)",
    "#,##0.00_);(#,##0.00)",
    "#,##0.00_);[Red](#,##0.00)",
    "_(* #,##0_);_(* (#,##0);_(* \"-\"_);_(@_)",
    "_(\"$\"* #,##0_);_(\"$\"* (#,##0);_(\"$\"* \"-\"_);_(@_)",
    "_(* #,##0.00_);_(* (#,##0.00);_(* \"-\"??_);_(@_)",
    "_(\"$\"* #,##0.00_);_(\"$\"* (#,##0.00);_(\"$\"* \"-\"??_);_(@_)",
    "mm:ss",
    "[h]:mm:ss",
    "mm:ss.0",
    "##0.0E+0",
    "@",
];

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("读文件失败：{0}")]
    Io(#[from] std::io::Error),
    #[error("文件格式不对：{0}")]
    Format(String),
}
