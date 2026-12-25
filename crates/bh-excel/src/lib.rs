//! Excel / Word 表格导入。
//!
//! - [`model`]：工作簿模型，语义照 Apache POI 4.0 usermodel。
//! - [`xlsx`]、[`xls`]、[`docx`]：读取器（OOXML `.xlsx` / BIFF8 `.xls` / OOXML `.docx` 表格），统一读成模型。
//! - [`format`]：数值单元格转文字（）。
//! - [`import`]：导入器（）：只取红字（或可选全取）、整理合并区域、去掉多余行列、没有蓝边框时裁边，
//!   以及「自动段落」缩进和按每页行数分页切片。
//! - [`export`]：表格编辑器「导出Excel」（），写成红字蓝框的 `.xlsx`。

pub mod docx;
pub mod export;
pub mod format;
pub mod import;
pub mod model;
mod numfmt;
pub mod text_extract;
pub mod xls;
pub mod xlsx;

use std::io::Cursor;

pub use model::{Error, Workbook};
pub use text_extract::extract_document_text;

/// 从内存字节打开工作簿：按文件头和内部条目判断格式（支持 `.xls`、`.xlsx`、`.docx`）。
pub fn from_bytes(data: &[u8]) -> Result<Workbook, Error> {
    if data.starts_with(b"PK") {
        let is_docx = zip::ZipArchive::new(Cursor::new(data)).ok().is_some_and(|mut z| {
            let mut has_word = false;
            let mut has_xl = false;
            for i in 0..z.len() {
                if let Ok(f) = z.by_index_raw(i) {
                    if f.name().eq_ignore_ascii_case("word/document.xml") {
                        has_word = true;
                    } else if f.name().eq_ignore_ascii_case("xl/workbook.xml") {
                        has_xl = true;
                    }
                }
            }
            has_word && !has_xl
        });
        if is_docx {
            docx::read(data)
        } else {
            xlsx::read(data)
        }
    } else if data.starts_with(&[0xD0, 0xCF, 0x11, 0xE0]) {
        xls::read(data)
    } else {
        Err(Error::Format("不是 .xls、.xlsx 或 .docx 文件".into()))
    }
}

/// 打开工作簿：按文件头判断格式（同 POI `WorkbookFactory`，不看扩展名；并支持 `.docx` Word 表格）。
pub fn open(path: impl AsRef<std::path::Path>) -> Result<Workbook, Error> {
    let data = std::fs::read(path)?;
    from_bytes(&data)
}
