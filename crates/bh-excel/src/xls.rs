//! .xls 读取器（Excel 97-2003，BIFF8，OLE2 复合文档），读成 [`crate::model`]，口径照 POI 4.0 HSSF usermodel。
//!
//! - [`cfb`]：复合文档容器，取 `Workbook` 流（同 POI `HSSFWorkbook.getWorkbookDirEntryName`：`Workbook`、`WORKBOOK`、`BOOK`）。
//! - [`biff`]：BIFF8 记录 → 模型。BIFF5 及更早（`Book` 流或 BOF 版本不是 0x0600）、加密文件直接报错。

mod biff;
pub(crate) mod cfb;

use crate::model::{Error, Workbook};

pub fn read(data: &[u8]) -> Result<Workbook, Error> {
    let cfb = cfb::Cfb::open(data)?;
    for name in ["Workbook", "WORKBOOK", "BOOK"] {
        if let Some(stream) = cfb.stream(name) {
            return biff::parse(&stream);
        }
    }
    if cfb.has_entry("EncryptedPackage") {
        return Err(Error::Format("这是加密的 .xlsx 文件，要先解密".into()));
    }
    if cfb.has_entry("Book") {
        return Err(Error::Format(
            "这是 Excel 5.0/7.0（BIFF5）格式，只支持 Excel 97-2003（BIFF8）".into(),
        ));
    }
    Err(Error::Format(
        "复合文档里没有 Workbook 流，不是 Excel 文件".into(),
    ))
}
