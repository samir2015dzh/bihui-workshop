//! 表格编辑器「导出Excel」。
//!
//! 原实现用 POI `HSSFWorkbook` 写，内容是 BIFF8（`.xls`），文件名却是 `.xlsx`，Excel 打开会提示
//! 「文件格式和扩展名不匹配」。这里改为写真正的 OOXML `.xlsx`，内容照
//! - 一个工作表「导出表单」，每个格子（含空格子）都套同一个样式：四边中粗（`medium`）**蓝色**边框
//!   （调色板 12）、**红色**字体（调色板 10）、自动换行；
//! - 文字按原样写入（内联字符串），合并区域照写。
//!
//! 比 标准 多做的两件事：
//! - 写入列宽、行高（像素按 `dpi` 换回 Excel 的字符宽 / 磅），导入时能还原成同样的像素尺寸；
//! - 合并区域先夹到表格范围内，丢掉单格和与前面重叠的区域（Excel 遇到重叠合并会报「需要修复」）。
//!
//! 因为红字 + 上下蓝框正是导入器的「只导红字」「不裁边」规则，导出的文件可以原样再导入回来。

use std::io::{Seek, Write};
use std::path::Path;

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::model::{Error, Range};

/// 导出的工作表名（）。
pub const SHEET_NAME: &str = "导出表单";

/// Excel 的行列上限。
const MAX_ROWS: usize = 1_048_576;
const MAX_COLS: usize = 16_384;

/// POI `getColumnWidthInPixels` 用的默认字符宽（像素）。
const CHAR_WIDTH_PX: f64 = 7.001_699_924_468_994;

/// 要导出的表格。
#[derive(Debug, Clone, Copy)]
pub struct ExportTable<'a> {
    /// `data[行][列]`，各行可以不一样长（按最长的一行补空格子）。
    pub data: &'a [Vec<Option<String>>],
    pub merges: &'a [Range],
    /// 列宽（像素）；缺的列、非有限值或 ≤ 0 时不写（用 Excel 默认列宽）。
    pub col_widths_px: &'a [f32],
    /// 行高（像素）；缺的行、非有限值或 ≤ 0 时不写（自动行高）。
    pub row_heights_px: &'a [f32],
    /// 像素与磅的换算（同导入用的 `dpi`，一般 96）。
    pub dpi: i32,
}

/// 写成 `.xlsx` 字节。
pub fn to_xlsx_bytes(table: &ExportTable<'_>) -> Result<Vec<u8>, Error> {
    let mut buf = std::io::Cursor::new(Vec::new());
    write_xlsx(table, &mut buf)?;
    Ok(buf.into_inner())
}

/// 写成 `.xlsx` 文件（先写临时文件再改名，避免 Excel 正占用时留下半截文件）。
pub fn save_xlsx(table: &ExportTable<'_>, path: impl AsRef<Path>) -> Result<(), Error> {
    let path = path.as_ref();
    let bytes = to_xlsx_bytes(table)?;
    let tmp = path.with_extension("xlsx.tmp");
    std::fs::write(&tmp, &bytes)?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(Error::Io(e));
    }
    Ok(())
}

/// 写成 `.xlsx` 到任意可定位的输出。
pub fn write_xlsx<W: Write + Seek>(table: &ExportTable<'_>, out: W) -> Result<(), Error> {
    let rows = table.data.len();
    let cols = table.data.iter().map(Vec::len).max().unwrap_or(0);
    if rows == 0 || cols == 0 {
        return Err(Error::Format("表格是空的，没有可导出的内容".into()));
    }
    if rows > MAX_ROWS || cols > MAX_COLS {
        return Err(Error::Format(format!(
            "表格 {rows} 行 × {cols} 列超出 Excel 上限（{MAX_ROWS} 行 × {MAX_COLS} 列）"
        )));
    }
    let merges = clean_merges(table.merges, rows, cols);
    let sheet = sheet_xml(table, rows, cols, &merges);

    let mut zw = ZipWriter::new(out);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let parts: [(&str, &str); 5] = [
        ("[Content_Types].xml", CONTENT_TYPES),
        ("_rels/.rels", ROOT_RELS),
        ("xl/workbook.xml", WORKBOOK),
        ("xl/_rels/workbook.xml.rels", WORKBOOK_RELS),
        ("xl/styles.xml", STYLES),
    ];
    for (name, body) in parts {
        zw.start_file(name, opts).map_err(zip_err)?;
        zw.write_all(body.as_bytes())?;
    }
    zw.start_file("xl/worksheets/sheet1.xml", opts).map_err(zip_err)?;
    zw.write_all(sheet.as_bytes())?;
    zw.finish().map_err(zip_err)?;
    Ok(())
}

fn zip_err(e: zip::result::ZipError) -> Error {
    match e {
        zip::result::ZipError::Io(io) => Error::Io(io),
        other => Error::Format(format!("写 xlsx 压缩包失败：{other}")),
    }
}

/// 夹到表格范围内，丢掉单格区域与和前面区域重叠的区域（保留先出现的）。
fn clean_merges(merges: &[Range], rows: usize, cols: usize) -> Vec<Range> {
    let max_r = rows as i32 - 1;
    let max_c = cols as i32 - 1;
    let mut out: Vec<Range> = Vec::new();
    for m in merges {
        let r = Range {
            first_row: m.first_row.min(m.last_row).max(0),
            last_row: m.first_row.max(m.last_row).min(max_r),
            first_col: m.first_col.min(m.last_col).max(0),
            last_col: m.first_col.max(m.last_col).min(max_c),
        };
        if r.first_row > r.last_row || r.first_col > r.last_col {
            continue;
        }
        if r.first_row == r.last_row && r.first_col == r.last_col {
            continue;
        }
        let overlaps = out.iter().any(|o| {
            r.first_row <= o.last_row && o.first_row <= r.last_row && r.first_col <= o.last_col && o.first_col <= r.last_col
        });
        if !overlaps {
            out.push(r);
        }
    }
    out
}

fn sheet_xml(table: &ExportTable<'_>, rows: usize, cols: usize, merges: &[Range]) -> String {
    let dpi = if table.dpi > 0 { table.dpi as f64 } else { 96.0 };
    let mut s = String::with_capacity(256 + rows * cols * 48);
    s.push_str(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#);
    s.push_str(r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#);
    s.push_str(&format!(r#"<dimension ref="A1:{}"/>"#, cell_ref(rows - 1, cols - 1)));

    let widths: Vec<(usize, f64)> = (0..cols)
        .filter_map(|c| {
            let px = *table.col_widths_px.get(c)?;
            (px.is_finite() && px > 0.0).then(|| (c, (px as f64 / CHAR_WIDTH_PX).min(255.0)))
        })
        .collect();
    if !widths.is_empty() {
        s.push_str("<cols>");
        for (c, w) in widths {
            s.push_str(&format!(r#"<col min="{0}" max="{0}" width="{1}" customWidth="1"/>"#, c + 1, fmt_num(w)));
        }
        s.push_str("</cols>");
    }

    s.push_str("<sheetData>");
    for (r, row) in table.data.iter().enumerate() {
        s.push_str(&format!(r#"<row r="{}""#, r + 1));
        if let Some(&px) = table.row_heights_px.get(r) {
            if px.is_finite() && px > 0.0 {
                let pt = (px as f64 * 72.0 / dpi).min(409.0);
                s.push_str(&format!(r#" ht="{}" customHeight="1""#, fmt_num(pt)));
            }
        }
        s.push('>');
        for c in 0..cols {
            let r_ref = cell_ref(r, c);
            match row.get(c).and_then(Option::as_deref) {
                Some(text) if !text.is_empty() => {
                    s.push_str(&format!(r#"<c r="{r_ref}" s="1" t="inlineStr"><is><t xml:space="preserve">"#));
                    push_escaped(&mut s, text);
                    s.push_str("</t></is></c>");
                }
                _ => s.push_str(&format!(r#"<c r="{r_ref}" s="1"/>"#)),
            }
        }
        s.push_str("</row>");
    }
    s.push_str("</sheetData>");

    if !merges.is_empty() {
        s.push_str(&format!(r#"<mergeCells count="{}">"#, merges.len()));
        for m in merges {
            s.push_str(&format!(
                r#"<mergeCell ref="{}:{}"/>"#,
                cell_ref(m.first_row as usize, m.first_col as usize),
                cell_ref(m.last_row as usize, m.last_col as usize)
            ));
        }
        s.push_str("</mergeCells>");
    }
    s.push_str(r#"<pageMargins left="0.7" right="0.7" top="0.75" bottom="0.75" header="0.3" footer="0.3"/>"#);
    s.push_str("</worksheet>");
    s
}

/// 数字写法：最多 4 位小数、去掉末尾的 0。
fn fmt_num(v: f64) -> String {
    let t = format!("{v:.4}");
    let t = t.trim_end_matches('0').trim_end_matches('.');
    if t.is_empty() || t == "-0" {
        "0".into()
    } else {
        t.to_string()
    }
}

/// 列号（0 起）→ `A`、`Z`、`AA`……
fn col_name(mut c: usize) -> String {
    let mut buf = Vec::new();
    loop {
        buf.push(b'A' + (c % 26) as u8);
        if c < 26 {
            break;
        }
        c = c / 26 - 1;
    }
    buf.reverse();
    String::from_utf8(buf).expect("ASCII")
}

fn cell_ref(r: usize, c: usize) -> String {
    format!("{}{}", col_name(c), r + 1)
}

/// XML 转义 + OOXML `_xHHHH_` 编码：
/// - XML 1.0 不允许的控制字符与 `\r`（解析时会被换成 `\n`）写成 `_xHHHH_`；
/// - 原文里本身形如 `_xHHHH_` 的片段，把开头的 `_` 写成 `_x005F_`，读回来不会被误解码。
fn push_escaped(out: &mut String, text: &str) {
    let bytes = text.as_bytes();
    for (i, ch) in text.char_indices() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' | '\n' => out.push(ch),
            '_' if looks_like_escape(&bytes[i..]) => out.push_str("_x005F_"),
            c if (c as u32) < 0x20 || c == '\u{FFFE}' || c == '\u{FFFF}' => {
                out.push_str(&format!("_x{:04X}_", c as u32));
            }
            c => out.push(c),
        }
    }
}

/// `_x` + 4 位十六进制 + `_`。
fn looks_like_escape(b: &[u8]) -> bool {
    b.len() >= 7 && b[0] == b'_' && (b[1] == b'x' || b[1] == b'X') && b[2..6].iter().all(u8::is_ascii_hexdigit) && b[6] == b'_'
}

const CONTENT_TYPES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/></Types>"#;

const ROOT_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;

const WORKBOOK: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><bookViews><workbookView/></bookViews><sheets><sheet name="导出表单" sheetId="1" r:id="rId1"/></sheets></workbook>"#;

const WORKBOOK_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#;

/// 样式 0 是默认；样式 1 是 标准 那个：红字（调色板 10）、四边 medium 蓝框（调色板 12）、自动换行。
/// 字体用 HSSF 默认的 Arial 10（字符宽 7px），列宽在 Excel 里显示的像素才和 POI 换算一致。
const STYLES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fonts count="2"><font><sz val="10"/><color indexed="8"/><name val="Arial"/><family val="2"/></font><font><sz val="10"/><color indexed="10"/><name val="Arial"/><family val="2"/></font></fonts><fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills><borders count="2"><border><left/><right/><top/><bottom/><diagonal/></border><border><left style="medium"><color indexed="12"/></left><right style="medium"><color indexed="12"/></right><top style="medium"><color indexed="12"/></top><bottom style="medium"><color indexed="12"/></bottom><diagonal/></border></borders><cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs><cellXfs count="2"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/><xf numFmtId="0" fontId="1" fillId="0" borderId="1" xfId="0" applyFont="1" applyBorder="1" applyAlignment="1"><alignment wrapText="1"/></xf></cellXfs><cellStyles count="1"><cellStyle name="常规" xfId="0" builtinId="0"/></cellStyles></styleSheet>"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn col_names() {
        assert_eq!(col_name(0), "A");
        assert_eq!(col_name(25), "Z");
        assert_eq!(col_name(26), "AA");
        assert_eq!(col_name(701), "ZZ");
        assert_eq!(col_name(702), "AAA");
        assert_eq!(col_name(MAX_COLS - 1), "XFD");
    }

    #[test]
    fn escapes() {
        let mut s = String::new();
        push_escaped(&mut s, "a<b>&\"c\"\r\u{1}_x0041_ _xZZ_ 中\t\n");
        assert_eq!(s, "a&lt;b&gt;&amp;&quot;c&quot;_x000D__x0001__x005F_x0041_ _xZZ_ 中\t\n");
    }

    #[test]
    fn merges_are_clamped_and_deduped() {
        let m = |a, b, c, d| Range { first_row: a, last_row: b, first_col: c, last_col: d };
        let got = clean_merges(&[m(0, 1, 0, 1), m(1, 2, 1, 2), m(3, 3, 3, 3), m(2, 9, 0, 0), m(-5, -1, 0, 1)], 4, 3);
        assert_eq!(got, vec![m(0, 1, 0, 1), m(2, 3, 0, 0)]);
    }

    #[test]
    fn rejects_empty() {
        let t = ExportTable { data: &[], merges: &[], col_widths_px: &[], row_heights_px: &[], dpi: 96 };
        assert!(to_xlsx_bytes(&t).is_err());
    }
}
