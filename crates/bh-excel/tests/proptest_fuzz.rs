use std::io::{Cursor, Write};

use bh_excel::format::format_cell;
use bh_excel::import::{import_sheet, import_sheet_with_options};
use bh_excel::model::{Cell, Kind, Style, Value};
use bh_excel::{extract_document_text, from_bytes};
use proptest::prelude::*;
use zip::write::SimpleFileOptions;

fn fuzz_config() -> ProptestConfig {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(256);
    ProptestConfig {
        cases,
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

fn build_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut cur = Cursor::new(Vec::new());
    {
        let mut zw = zip::ZipWriter::new(&mut cur);
        for &(name, body) in entries {
            if zw.start_file(name, SimpleFileOptions::default()).is_ok() {
                let _ = zw.write_all(body);
            }
        }
        let _ = zw.finish();
    }
    cur.into_inner()
}

/// 构造最小合法的 512 字节扇区 OLE2 CFB 容器（包含单流或双流），让模糊测试直达 BIFF8 与 Word Piece Table 解析内核。
fn build_mini_ole2_cfb(stream_name: &str, stream_data: &[u8]) -> Vec<u8> {
    // 为保证 >= 4096 字节走普通扇区链（不走 MiniFAT），补齐到至少 4096 字节
    let mut padded_stream = stream_data.to_vec();
    if padded_stream.len() < 4096 {
        padded_stream.resize(4096, 0);
    }
    let stream_sectors = padded_stream.len().div_ceil(512);
    // Sector 0: Directory, Sector 1: FAT, Sector 2..(2 + stream_sectors): Stream
    let total_sectors = 2 + stream_sectors;
    if total_sectors > 120 {
        return Vec::new();
    }
    let mut out = vec![0u8; (1 + total_sectors) * 512];

    // Header (512 bytes)
    out[0..8].copy_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
    out[24..26].copy_from_slice(&0x003Eu16.to_le_bytes()); // minor version
    out[26..28].copy_from_slice(&0x0003u16.to_le_bytes()); // v3 (512-byte sectors)
    out[28..30].copy_from_slice(&0xFFFEu16.to_le_bytes()); // byte order
    out[30..32].copy_from_slice(&9u16.to_le_bytes()); // sector shift = 9 (512)
    out[32..34].copy_from_slice(&6u16.to_le_bytes()); // mini sector shift = 6 (64)
    out[44..48].copy_from_slice(&1u32.to_le_bytes()); // num FAT sectors = 1
    out[48..52].copy_from_slice(&0u32.to_le_bytes()); // first dir sector = 0
    out[56..60].copy_from_slice(&4096u32.to_le_bytes()); // mini stream cutoff
    out[60..64].copy_from_slice(&0xFFFFFFFEu32.to_le_bytes()); // first mini FAT = ENDOFCHAIN
    out[68..72].copy_from_slice(&0xFFFFFFFEu32.to_le_bytes()); // DIFAT = ENDOFCHAIN
    out[76..80].copy_from_slice(&1u32.to_le_bytes()); // DIFAT[0] = sector 1
    for slot in out[80..512].as_chunks_mut::<4>().0 {
        slot.copy_from_slice(&0xFFFFFFFFu32.to_le_bytes());
    }

    // Sector 0 (offset 512): Directory (4 entries x 128 bytes)
    let dir = &mut out[512..1024];
    let write_name = |entry: &mut [u8], name: &str| {
        let mut u16s: Vec<u16> = name.encode_utf16().collect();
        u16s.truncate(31);
        u16s.push(0);
        for (i, &u) in u16s.iter().enumerate() {
            entry[i * 2..i * 2 + 2].copy_from_slice(&u.to_le_bytes());
        }
        entry[64..66].copy_from_slice(&((u16s.len() * 2) as u16).to_le_bytes());
    };
    // Entry 0: Root Entry
    write_name(&mut dir[0..128], "Root Entry");
    dir[66] = 5; // root storage
    dir[67] = 1; // black
    dir[68..72].copy_from_slice(&0xFFFFFFFFu32.to_le_bytes());
    dir[72..76].copy_from_slice(&0xFFFFFFFFu32.to_le_bytes());
    dir[76..80].copy_from_slice(&1u32.to_le_bytes()); // child = entry 1
    dir[116..120].copy_from_slice(&0xFFFFFFFEu32.to_le_bytes());

    // Entry 1: Stream
    let e1 = &mut dir[128..256];
    write_name(e1, stream_name);
    e1[66] = 2; // stream
    e1[67] = 1;
    e1[68..72].copy_from_slice(&0xFFFFFFFFu32.to_le_bytes());
    e1[72..76].copy_from_slice(&0xFFFFFFFFu32.to_le_bytes());
    e1[76..80].copy_from_slice(&0xFFFFFFFFu32.to_le_bytes());
    e1[116..120].copy_from_slice(&2u32.to_le_bytes()); // start sector = 2
    e1[120..124].copy_from_slice(&(stream_data.len() as u32).to_le_bytes());

    // Sector 1 (offset 1024): FAT
    {
        let fat = &mut out[1024..1536];
        for slot in fat.as_chunks_mut::<4>().0 {
            slot.copy_from_slice(&0xFFFFFFFFu32.to_le_bytes());
        }
        fat[0..4].copy_from_slice(&0xFFFFFFFEu32.to_le_bytes()); // sec 0 (Dir) = ENDOFCHAIN
        fat[4..8].copy_from_slice(&0xFFFFFFFDu32.to_le_bytes()); // sec 1 (FAT) = FATSECT
        for s in 0..stream_sectors {
            let sec_id = 2 + s;
            let next = if s + 1 < stream_sectors {
                (sec_id + 1) as u32
            } else {
                0xFFFFFFFEu32
            };
            fat[sec_id * 4..sec_id * 4 + 4].copy_from_slice(&next.to_le_bytes());
        }
    }

    // Sector 2..: Stream data
    out[1536..1536 + padded_stream.len()].copy_from_slice(&padded_stream);
    out
}

fn xml_esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            c if (c as u32) >= 0x20 || matches!(c, '\t' | '\n' | '\r') => o.push(c),
            _ => {}
        }
    }
    o
}

proptest! {
    #![proptest_config(fuzz_config())]

    #[test]
    fn fuzz_excel_and_doc_raw_bytes_never_panic(
        prefix_kind in 0u8..=3,
        payload in prop::collection::vec(any::<u8>(), 0..4096),
        enc_hint in prop_oneof![Just(None), Just(Some("UTF-8")), Just(Some("GBK")), Just(Some("unknown"))],
    ) {
        let mut data = match prefix_kind {
            1 => b"PK\x03\x04".to_vec(),
            2 => vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1],
            _ => Vec::new(),
        };
        data.extend_from_slice(&payload);
        let _ = from_bytes(&data);
        let _ = extract_document_text(&data, enc_hint);
    }

    #[test]
    fn fuzz_xlsx_structured_sheets_merges_and_imports(
        cells in prop::collection::vec((
            prop_oneof![
                "[A-D][1-9]",
                Just("A0".to_string()),
                Just("FXSHRXX1".to_string()),
                Just("ZZZZ999999".to_string()),
                "[A-Z]{1,4}[0-9]{0,5}",
            ],
            prop_oneof![Just("s"), Just("n"), Just("b"), Just("str"), Just("inlineStr")],
            "[-0-9.eE+a-zA-Z\u{4e00}-\u{4e10}]{0,16}",
            0u8..=2,
        ), 0..16),
        merges in prop::collection::vec("[A-D][1-6]:[A-E][1-8]", 0..6),
        custom_fmt in "[$￥#,0.?/\\\\+\\-;\\[Red\\]General\u{5e74}\u{6708}\u{65e5}yMdHms]{0,24}",
        page_line_num in 0usize..=6,
        page_index in 0usize..=10,
        gp_num in -2i32..=6,
    ) {
        let wb_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets><sheet name="S1" sheetId="1" r:id="rId1"/></sheets>
</workbook>"#;
        let rels_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Target="worksheets/sheet1.xml"/>
</Relationships>"#;
        let sst_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="2" uniqueCount="2">
  <si><t>共享红字</t></si>
  <si><r><rPr><color rgb="FFFF0000"/></rPr><t>富文本</t></r></si>
</sst>"#
            .as_bytes();
        let styles_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <numFmts count="1"><numFmt numFmtId="164" formatCode="{}"/></numFmts>
  <fonts count="2">
    <font><color rgb="FF000000"/></font>
    <font><color rgb="FFFF0000"/></font>
  </fonts>
  <fills count="1"><fill/></fills>
  <borders count="1"><border/></borders>
  <cellXfs count="3">
    <xf numFmtId="0" fontId="1"/>
    <xf numFmtId="164" fontId="1" applyNumberFormat="1"/>
    <xf numFmtId="14" fontId="0"/>
  </cellXfs>
</styleSheet>"#,
            xml_esc(&custom_fmt)
        );

        let mut sheet_xml = String::from(
            r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>"#,
        );
        sheet_xml.push_str("<row r=\"1\" ht=\"18\">");
        for (cref, ctype, val, s_idx) in &cells {
            let v_esc = xml_esc(val);
            if *ctype == "inlineStr" {
                sheet_xml.push_str(&format!(
                    "<c r=\"{}\" t=\"inlineStr\" s=\"{}\"><is><t>{}</t></is></c>",
                    xml_esc(cref),
                    s_idx,
                    v_esc
                ));
            } else {
                sheet_xml.push_str(&format!(
                    "<c r=\"{}\" t=\"{}\" s=\"{}\"><v>{}</v></c>",
                    xml_esc(cref),
                    ctype,
                    s_idx,
                    v_esc
                ));
            }
        }
        sheet_xml.push_str("</row></sheetData>");
        if !merges.is_empty() {
            sheet_xml.push_str(&format!("<mergeCells count=\"{}\">", merges.len()));
            for m in &merges {
                sheet_xml.push_str(&format!("<mergeCell ref=\"{}\"/>", xml_esc(m)));
            }
            sheet_xml.push_str("</mergeCells>");
        }
        sheet_xml.push_str("</worksheet>");

        let zip_bytes = build_zip(&[
            ("xl/workbook.xml", wb_xml),
            ("xl/_rels/workbook.xml.rels", rels_xml),
            ("xl/sharedStrings.xml", sst_xml),
            ("xl/styles.xml", styles_xml.as_bytes()),
            ("xl/worksheets/sheet1.xml", sheet_xml.as_bytes()),
        ]);

        if let Ok(wb) = from_bytes(&zip_bytes) {
            let _ = import_sheet(&wb, 0, 96);
            if let Ok(Some(mut imp)) = import_sheet_with_options(&wb, 0, 96, false) {
                imp.apply_auto_paragraph(gp_num);
                let sliced = imp.page_slice(page_line_num, page_index);
                prop_assert_eq!(sliced.data.len(), sliced.heights.len());
            }
        }
    }

    #[test]
    fn fuzz_docx_tables_and_body_extraction(
        rows in prop::collection::vec(
            prop::collection::vec((
                "[\u{4e00}-\u{4e25}a-zA-Z0-9 \n\t]{0,16}",
                1u8..=3,
                prop_oneof![Just(""), Just("restart"), Just("continue")],
                any::<bool>(),
            ), 1..5),
            1..6
        ),
        deep_nest in 0usize..=24,
    ) {
        let mut body = String::from(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        );
        for _ in 0..deep_nest {
            body.push_str("<w:sdt><w:sdtContent>");
        }
        body.push_str("<w:tbl>");
        for r in &rows {
            body.push_str("<w:tr>");
            for (txt, span, vmerge, is_red) in r {
                body.push_str("<w:tc><w:tcPr>");
                if *span > 1 {
                    body.push_str(&format!("<w:gridSpan w:val=\"{span}\"/>"));
                }
                if !vmerge.is_empty() {
                    body.push_str(&format!("<w:vMerge w:val=\"{vmerge}\"/>"));
                }
                body.push_str("</w:tcPr><w:p><w:r>");
                if *is_red {
                    body.push_str("<w:rPr><w:color w:val=\"FF0000\"/></w:rPr>");
                }
                body.push_str(&format!("<w:t>{}</w:t></w:r></w:p></w:tc>", xml_esc(txt)));
            }
            body.push_str("</w:tr>");
        }
        body.push_str("</w:tbl>");
        for _ in 0..deep_nest {
            body.push_str("</w:sdtContent></w:sdt>");
        }
        body.push_str("</w:body></w:document>");

        let docx_bytes = build_zip(&[("word/document.xml", body.as_bytes())]);
        if let Ok(wb) = from_bytes(&docx_bytes) {
            let _ = import_sheet_with_options(&wb, 0, 96, true);
            let _ = import_sheet_with_options(&wb, 0, 96, false);
        }
        let _ = extract_document_text(&docx_bytes, None);
    }

    #[test]
    fn fuzz_biff8_xls_and_word_doc_ole2_streams(
        records in prop::collection::vec((
            prop_oneof![
                Just(0x0809u16), // BOF
                Just(0x000Au16), // EOF
                Just(0x0085u16), // BOUNDSHEET
                Just(0x00FCu16), // SST
                Just(0x00FDu16), // LABELSST
                Just(0x0203u16), // NUMBER
                Just(0x027Eu16), // RK
                Just(0x00BDu16), // MULRK
                Just(0x0006u16), // FORMULA
                Just(0x0207u16), // STRING
                Just(0x00E5u16), // MERGECELLS
                Just(0x041Eu16), // FORMAT
                Just(0x00E0u16), // XF
                Just(0x0031u16), // FONT
                Just(0x003Cu16), // CONTINUE
                any::<u16>(),
            ],
            prop::collection::vec(any::<u8>(), 0..48),
        ), 1..24),
    ) {
        let mut biff = Vec::new();
        // 先放一个 BOF 头使其能进入 Workbook / Sheet 解析流
        biff.extend_from_slice(&0x0809u16.to_le_bytes());
        biff.extend_from_slice(&16u16.to_le_bytes());
        biff.extend_from_slice(&0x0600u16.to_le_bytes());
        biff.extend_from_slice(&0x0005u16.to_le_bytes());
        biff.extend_from_slice(&[0u8; 12]);
        for (rec_id, payload) in &records {
            biff.extend_from_slice(&rec_id.to_le_bytes());
            biff.extend_from_slice(&(payload.len() as u16).to_le_bytes());
            biff.extend_from_slice(payload);
        }
        let cfb_xls = build_mini_ole2_cfb("Workbook", &biff);
        if !cfb_xls.is_empty() {
            if let Ok(wb) = from_bytes(&cfb_xls) {
                for si in 0..wb.sheets.len() {
                    let _ = import_sheet_with_options(&wb, si, 96, false);
                }
            }
        }
        let cfb_doc = build_mini_ole2_cfb("WordDocument", &biff);
        if !cfb_doc.is_empty() {
            let _ = extract_document_text(&cfb_doc, None);
        }
    }

    #[test]
    fn fuzz_excel_format_cell_never_panics(
        is_xlsx in any::<bool>(),
        date1904 in any::<bool>(),
        num in any::<f64>(),
        fidx in -5i16..=60,
        fmt in "[\u{4e00}-\u{4e10}a-zA-Z0-9$￥#,0.?/\\\\+\\-;:\\[\\]\"@%General ]{0,40}",
        num_text in prop::option::of("[-0-9.eE+a-z]{0,24}"),
    ) {
        let cell = Cell {
            value: Value::Number(num),
            style: Style {
                format_index: fidx,
                format: fmt,
                top_border_color: 0,
                bottom_border_color: 0,
                font_rgb: Some([255, 0, 0]),
            },
            num_text,
            red_text: None,
        };
        let kind = if is_xlsx { Kind::Xlsx } else { Kind::Xls };
        let _ = format_cell(kind, date1904, &cell);
    }
}
