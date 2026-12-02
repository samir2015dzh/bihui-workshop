//! .xlsx 读取器：把 OOXML 工作簿读成 [`Workbook`]，语义照 Apache POI 4.0 `XSSFWorkbook`。
//!
//! - 工作簿部件按包关系（`_rels/.rels` 的 officeDocument）找，找不到用 `xl/workbook.xml`；
//!   工作表、共享字符串、样式、主题按工作簿的关系找；工作表顺序同 `<sheets>`。
//! - 共享字符串 / 内联字符串照 `XSSFRichTextString.getString()`（富文本各段拼接，注音不算，`_xHHHH_` 解码）。
//! - 样式、字体颜色、边框颜色照 `StylesTable` / `XSSFCellStyle` / `XSSFFont` / `XSSFColor` / `ThemesTable`。
//! - 行高、列宽、合并区域照 `XSSFRow` / `XSSFSheet` / `ColumnHelper`。
//!
//! POI 在一些坏文件上会抛异常（比如单元格引用写坏、错误码不认识、主题序号越界），这里尽量读下去，
//! 具体取值见各处注释。

mod opc;
mod sheet;
mod styles;
mod text;
mod xml;

use crate::model::{Error, Kind, Workbook};
use opc::{rel_kind, Package};
use styles::{Styles, Theme};
use xml::{NS_MAIN, NS_REL};

pub fn read(data: &[u8]) -> Result<Workbook, Error> {
    let mut pkg = Package::open(data)?;

    // 工作簿部件
    let wb_part = pkg
        .relationships("")?
        .into_iter()
        .find(|r| rel_kind(&r.kind) == "officeDocument" && r.target.as_deref().is_some_and(|t| pkg.has(t)))
        .and_then(|r| r.target)
        .unwrap_or_else(|| "xl/workbook.xml".to_string());
    let wb_text = pkg.read_text(&wb_part)?.ok_or_else(|| Error::Format("找不到工作簿部件（xl/workbook.xml）".into()))?;
    let wb_doc = xml::parse(&wb_text, &wb_part)?;
    let wb = wb_doc.root_element();
    if !xml::is(wb, &NS_MAIN, "workbook") {
        return Err(Error::Format(format!("{wb_part} 不是 SpreadsheetML 工作簿")));
    }
    let date1904 = xml::child(wb, &NS_MAIN, "workbookPr").and_then(|p| xml::bool_attr(p, "date1904")).unwrap_or(false);

    // 工作簿的关系：同类部件有多个时后面的覆盖前面的（同 XSSFWorkbook.onDocumentRead 的循环）
    let rels = pkg.relationships(&wb_part)?;
    let target_of = |kind: &str| rels.iter().rev().filter(|r| rel_kind(&r.kind) == kind).find_map(|r| r.target.clone());

    let theme = match target_of("theme") {
        Some(p) => pkg.read_text(&p)?.and_then(|t| Theme::parse(&t)),
        None => None,
    };
    let styles = match target_of("styles").map(|p| pkg.read_text(&p)).transpose()?.flatten() {
        Some(t) => Styles::parse(&t, theme.as_ref())?,
        None => Styles::default_table(),
    };
    let sst: Vec<String> = match target_of("sharedStrings").map(|p| pkg.read_text(&p)).transpose()?.flatten() {
        Some(t) => {
            let doc = xml::parse(&t, "sharedStrings.xml")?;
            xml::children(doc.root_element(), &NS_MAIN, "si").map(text::rst_string).collect()
        }
        None => Vec::new(),
    };

    let mut sheets = Vec::new();
    if let Some(list) = xml::child(wb, &NS_MAIN, "sheets") {
        for s in xml::children(list, &NS_MAIN, "sheet") {
            let name = xml::attr(s, "name").unwrap_or("").to_string();
            let Some(id) = xml::attr_ns(s, &NS_REL, "id").map(str::trim) else { continue };
            // 关系里没有、或者不是工作表 / 图表页的（对话框页、宏表 POI 不认），POI 跳过
            let Some(rel) = rels.iter().find(|r| r.id == id) else { continue };
            let Some(part) = rel.target.as_deref() else { continue };
            match rel_kind(&rel.kind) {
                "worksheet" => {
                    let Some(text) = pkg.read_text(part)? else { continue };
                    sheets.push(sheet::parse_sheet(&text, name, part, &sst, &styles)?);
                }
                "chartsheet" if pkg.has(part) => sheets.push(sheet::blank_sheet(name)),
                _ => {}
            }
        }
    }

    Ok(Workbook { kind: Kind::Xlsx, date1904, sheets })
}
