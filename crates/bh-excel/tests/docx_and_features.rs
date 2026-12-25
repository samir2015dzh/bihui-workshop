//! `.docx` Word 表格导入、WPS/Excel 真实存储特性、自动段落与分页切片测试。

use std::io::{Cursor, Write};

use bh_excel::import::{import_sheet, import_sheet_with_options};
use bh_excel::model::Range;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

fn make_zip(entries: &[(&str, &str)]) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut buf);
        let opts = SimpleFileOptions::default();
        for &(name, content) in entries {
            zw.start_file(name, opts).unwrap();
            zw.write_all(content.as_bytes()).unwrap();
        }
        zw.finish().unwrap();
    }
    buf.into_inner()
}

#[test]
fn docx_tables_red_merges_and_blue_border() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <!-- 表 1：四周有空行空列（应裁边），带 gridSpan 横向合并、vMerge 纵向合并、红字与黑字混合 -->
    <w:tbl>
      <w:tblGrid>
        <w:gridCol w:w="720"/>
        <w:gridCol w:w="1440"/>
        <w:gridCol w:w="2160"/>
      </w:tblGrid>
      <w:tr>
        <w:tc><w:p><w:r><w:t>黑字表头不导</w:t></w:r></w:p></w:tc>
        <w:tc><w:p/></w:tc>
        <w:tc><w:p/></w:tc>
      </w:tr>
      <w:tr>
        <w:trPr><w:trHeight w:val="540"/></w:trPr>
        <w:tc><w:p/></w:tc>
        <w:tc>
          <w:tcPr><w:gridSpan w:val="2"/></w:tcPr>
          <w:p>
            <w:r><w:rPr><w:color w:val="FF0000"/></w:rPr><w:t>合并标题</w:t></w:r>
            <w:r><w:t>（黑字备注忽略）</w:t></w:r>
          </w:p>
        </w:tc>
      </w:tr>
      <w:tr>
        <w:trPr><w:trHeight w:val="360"/></w:trPr>
        <w:tc><w:p/></w:tc>
        <w:tc>
          <w:tcPr><w:vMerge w:val="restart"/></w:tcPr>
          <w:p><w:r><w:rPr><w:color w:val="C00000"/></w:rPr><w:t>一班</w:t></w:r></w:p>
        </w:tc>
        <w:tc>
          <w:p>
            <w:r><w:rPr><w:color w:val="FF0000"/></w:rPr><w:t>第一段</w:t></w:r>
          </w:p>
          <w:p>
            <w:r><w:rPr><w:color w:val="FF0000"/></w:rPr><w:t>第二段</w:t></w:r>
          </w:p>
        </w:tc>
      </w:tr>
      <w:tr>
        <w:trPr><w:trHeight w:val="360"/></w:trPr>
        <w:tc><w:p/></w:tc>
        <w:tc>
          <w:tcPr><w:vMerge/></w:tcPr>
          <w:p/>
        </w:tc>
        <w:tc>
          <w:p><w:r><w:rPr><w:color w:val="FF0000"/></w:rPr><w:t>李四</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
    </w:tbl>

    <!-- 表 2：带上下蓝色边框，四周空行不裁 -->
    <w:tbl>
      <w:tblPr>
        <w:tblBorders>
          <w:top w:val="single" w:color="0000FF"/>
          <w:bottom w:val="single" w:color="0000FF"/>
        </w:tblBorders>
      </w:tblPr>
      <w:tblGrid>
        <w:gridCol w:w="1440"/>
        <w:gridCol w:w="1440"/>
      </w:tblGrid>
      <w:tr><w:tc><w:p/></w:tc><w:tc><w:p/></w:tc></w:tr>
      <w:tr>
        <w:tc><w:p/></w:tc>
        <w:tc><w:p><w:r><w:rPr><w:color w:val="FF0000"/></w:rPr><w:t>保留蓝框空边</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
  </w:body>
</w:document>"#;

    let bytes = make_zip(&[("word/document.xml", doc_xml)]);
    let wb = bh_excel::from_bytes(&bytes).unwrap();
    assert_eq!(wb.sheets.len(), 2);

    // 表 1（红字模式）：第 0 行和第 0 列被裁掉，剩 3 行 2 列
    let s1 = import_sheet(&wb, 0, 96).unwrap().unwrap();
    assert_eq!(s1.rows(), 3);
    assert_eq!(s1.cols(), 2);
    assert_eq!(s1.data[0], vec![Some("合并标题".into()), None]);
    assert_eq!(s1.data[1], vec![Some("一班".into()), Some("第一段\n第二段".into())]);
    assert_eq!(s1.data[2], vec![None, Some("李四".into())]);
    assert!(s1.merges.contains(&Range { first_row: 0, last_row: 0, first_col: 0, last_col: 1 }));
    assert!(s1.merges.contains(&Range { first_row: 1, last_row: 2, first_col: 0, last_col: 0 }));
    // 列宽：1440 twips = 96px，2160 twips = 144px；行高：540 twips = 27pt = 36px，360 twips = 18pt = 24px
    assert_eq!(s1.widths, vec![96.0, 144.0]);
    assert_eq!(s1.heights, vec![36.0, 24.0, 24.0]);

    // 全取模式（red_only = false）：第 0 行第 0 列「黑字表头不导」也会被读入
    let s1_all = import_sheet_with_options(&wb, 0, 96, false).unwrap().unwrap();
    assert_eq!(s1_all.rows(), 4);
    assert_eq!(s1_all.cols(), 3);
    assert_eq!(s1_all.data[0][0].as_deref(), Some("黑字表头不导"));

    // 表 2：上下蓝框不裁边，保留 2 行 2 列
    let s2 = import_sheet(&wb, 1, 96).unwrap().unwrap();
    assert_eq!(s2.rows(), 2);
    assert_eq!(s2.cols(), 2);
    assert_eq!(s2.data[0], vec![None, None]);
    assert_eq!(s2.data[1], vec![None, Some("保留蓝框空边".into())]);

    // 自动段落与分页切片
    let mut s1_gp = s1.clone();
    s1_gp.apply_auto_paragraph(2);
    assert_eq!(s1_gp.data[1][1].as_deref(), Some("\t\t第一段\n\t\t第二段\n"));

    assert_eq!(s1.page_count(2), 2);
    let p0 = s1.page_slice(2, 0);
    assert_eq!(p0.rows(), 2);
    assert_eq!(p0.heights, vec![36.0, 24.0]);
    // 纵向合并 [1..=2] 裁到第 0 页（行 0..=1）后变成 [1..=1]
    assert!(p0.merges.contains(&Range { first_row: 1, last_row: 1, first_col: 0, last_col: 0 }));
    let p1 = s1.page_slice(2, 1);
    assert_eq!(p1.rows(), 1);
    assert_eq!(p1.data[0][1].as_deref(), Some("李四"));
}

#[test]
fn wps_style_xlsx_furigana_and_multi_sheet() {
    // 模拟 WPS / Excel 实际存出的多工作表 .xlsx（带绝对路径 Target="/xl/worksheets/sheet1.xml"、共享字符串含 <rPh> 拼音注音）
    let rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#;
    let wb_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets>
    <sheet name="第一页" sheetId="1" r:id="rId1"/>
    <sheet name="第二页" sheetId="2" r:id="rId2"/>
  </sheets>
</workbook>"#;
    let wb_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="/xl/worksheets/sheet1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
  <Relationship Id="rId4" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings" Target="sharedStrings.xml"/>
</Relationships>"#;
    let styles = r#"<?xml version="1.0" encoding="UTF-8"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <fonts count="2">
    <font><sz val="11"/><color theme="1"/></font>
    <font><sz val="11"/><color rgb="FFFF0000"/></font>
  </fonts>
  <fills count="1"><fill><patternFill patternType="none"/></fill></fills>
  <borders count="1"><border><left/><right/><top/><bottom/></border></borders>
  <cellXfs count="2">
    <xf fontId="0" fillId="0" borderId="0"/>
    <xf fontId="1" fillId="0" borderId="0"/>
  </cellXfs>
</styleSheet>"#;
    let sst = r#"<?xml version="1.0" encoding="UTF-8"?>
<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="2" uniqueCount="2">
  <si><t>张三</t><rPh sb="0" eb="2"><t>ZHANGSAN</t></rPh></si>
  <si><r><t>王</t></r><r><t>五</t></r><rPh sb="0" eb="2"><t>WANGWU</t></rPh></si>
</sst>"#;
    let sheet1 = r#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1"><c r="A1" s="1" t="s"><v>0</v></c><c r="B1" s="1"><v>98.5</v></c></row>
  </sheetData>
</worksheet>"#;
    let sheet2 = r#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1"><c r="A1" s="1" t="s"><v>1</v></c><c r="B1" s="1" t="inlineStr"><is><t>优秀</t></is></c></row>
  </sheetData>
</worksheet>"#;

    let bytes = make_zip(&[
        ("_rels/.rels", rels),
        ("xl/workbook.xml", wb_xml),
        ("xl/_rels/workbook.xml.rels", wb_rels),
        ("xl/styles.xml", styles),
        ("xl/sharedStrings.xml", sst),
        ("xl/worksheets/sheet1.xml", sheet1),
        ("xl/worksheets/sheet2.xml", sheet2),
    ]);
    let wb = bh_excel::from_bytes(&bytes).unwrap();
    let all: Vec<_> = (0..wb.sheets.len()).map(|i| import_sheet_with_options(&wb, i, 96, true).unwrap().unwrap()).collect();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].data, vec![vec![Some("张三".into()), Some("98.5".into())]]);
    assert_eq!(all[1].data, vec![vec![Some("王五".into()), Some("优秀".into())]]);
}

/// 套得极深的、跨列撑出几亿格的：报错，不把程序带崩。
#[test]
fn hostile_documents_are_refused() {
    let body = |b: &str| format!(r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{b}</w:body></w:document>"#);
    let deep = body(&("<w:p>".repeat(100_000) + &"</w:p>".repeat(100_000)));
    let zip = make_zip(&[("word/document.xml", &deep)]);
    assert!(bh_excel::docx::read(&zip).is_err());
    assert!(bh_excel::text_extract::extract_document_text(&zip, None).is_err());
    let row = format!("<w:tr>{}</w:tr>", r#"<w:tc><w:tcPr><w:gridSpan w:val="1024"/></w:tcPr></w:tc>"#.repeat(4));
    let wide = body(&format!("<w:tbl>{}</w:tbl>", row.repeat(2000)));
    assert!(bh_excel::docx::read(&make_zip(&[("word/document.xml", &wide)])).is_err());
    let xlsx = make_zip(&[
        ("[Content_Types].xml", r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/></Types>"#),
        ("_rels/.rels", r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#),
        ("xl/workbook.xml", &("<workbook>".to_string() + &"<a>".repeat(100_000))),
    ]);
    assert!(bh_excel::from_bytes(&xlsx).is_err());
}
