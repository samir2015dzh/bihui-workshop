//! 通用文档正文提取：
//! - `.docx`：提取 `word/document.xml` 全部段落 `<w:p>`（穿透表格与内容控件 `<w:sdt>`）。
//! - `.doc`：基于内置 OLE2 复合文档容器 `cfb` 解析 Word 97-2003 `WordDocument` 与 `1Table`/`0Table` 的 Piece Table（`Clx`/`Pcdt`）。
//! - `.txt` / 其他纯文本：按指定编码（`UTF-8` / `GBK`）或 BOM + UTF-8 回退 `GBK` 自动解码。

use roxmltree::Node;

use crate::docx::{collect_word_elements, read_word_document_xml};
use crate::model::Error;
use crate::xls::cfb::Cfb;

/// 从文件字节提取排版正文；`encoding_hint` 可传 `Some("UTF-8")`、`Some("GBK")` 或 `None`（自动探测）。
pub fn extract_document_text(data: &[u8], encoding_hint: Option<&str>) -> Result<String, Error> {
    // 只看「PK」两个字母不行：正文以「PK赛通知」开头的 txt 也会被当成 Word 文档
    if data.starts_with(b"PK\x03\x04") {
        return extract_docx_body(data);
    }
    if data.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]) {
        return extract_doc_ole2(data);
    }
    Ok(decode_plain_text(data, encoding_hint))
}

fn decode_plain_text(data: &[u8], encoding_hint: Option<&str>) -> String {
    if data.starts_with(&[0xFF, 0xFE]) {
        return normalize_newlines(&encoding_rs::UTF_16LE.decode(&data[2..]).0);
    }
    if data.starts_with(&[0xFE, 0xFF]) {
        return normalize_newlines(&encoding_rs::UTF_16BE.decode(&data[2..]).0);
    }
    let body = data.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(data);
    match encoding_hint.map(|s| s.trim().to_ascii_uppercase()).as_deref() {
        Some("UTF-8" | "UTF8") => normalize_newlines(&String::from_utf8_lossy(body)),
        Some("GBK" | "GB2312" | "GB18030") => normalize_newlines(&encoding_rs::GBK.decode(body).0),
        _ => match std::str::from_utf8(body) {
            Ok(s) => normalize_newlines(s),
            Err(_) => normalize_newlines(&encoding_rs::GBK.decode(body).0),
        },
    }
}

fn normalize_newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

fn extract_docx_body(bytes: &[u8]) -> Result<String, Error> {
    let xml = read_word_document_xml(bytes)?;
    let doc = bh_xml::parse(&xml).map_err(|e| Error::Format(format!("解析 .docx XML 失败：{e}")))?;

    let mut lines = Vec::new();
    let root = doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "body")
        .unwrap_or_else(|| doc.root_element());
    collect_docx_blocks(root, 0, &mut lines);
    Ok(lines.join("\n"))
}

fn collect_docx_blocks(node: Node, depth: usize, lines: &mut Vec<String>) {
    if depth > 512 {
        return;
    }
    for ch in node.children().filter(|c| c.is_element()) {
        match ch.tag_name().name() {
            "p" => {
                let mut p_txt = String::new();
                collect_para_runs(ch, 0, &mut p_txt);
                lines.push(p_txt);
            }
            "tbl" => {
                // 行、格可能包在内容控件 <w:sdt>/<w:customXml> 里，不是 tbl/tr 的直接子元素：
                // 和表格导入一样穿透查找（不进嵌套表格，嵌套表格在格子里递归处理）
                let mut trs = Vec::new();
                collect_word_elements(ch, "tr", true, &mut trs);
                for tr in trs {
                    let mut row_cells = Vec::new();
                    let mut tcs = Vec::new();
                    collect_word_elements(tr, "tc", true, &mut tcs);
                    for tc in tcs {
                        let mut cell_lines = Vec::new();
                        collect_docx_blocks(tc, depth + 1, &mut cell_lines);
                        row_cells.push(cell_lines.join(" "));
                    }
                    if !row_cells.is_empty() {
                        lines.push(row_cells.join("\t"));
                    }
                }
            }
            _ => collect_docx_blocks(ch, depth + 1, lines),
        }
    }
}

fn collect_para_runs(node: Node, depth: usize, out: &mut String) {
    if depth > 512 {
        return;
    }
    for ch in node.children().filter(|c| c.is_element()) {
        match ch.tag_name().name() {
            "r" => {
                for rc in ch.children().filter(|c| c.is_element()) {
                    match rc.tag_name().name() {
                        "t" => out.push_str(rc.text().unwrap_or("")),
                        "tab" => out.push('\t'),
                        "br" | "cr" => out.push('\n'),
                        "noBreakHyphen" => out.push('-'),
                        _ => {}
                    }
                }
            }
            // 修订里删掉的、挪走的原文不算（挪到的地方另有一份）
            "del" | "moveFrom" => {}
            _ => collect_para_runs(ch, depth + 1, out),
        }
    }
}

fn u16_le(b: &[u8], off: usize) -> Option<u16> {
    let s = b.get(off..off + 2)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

fn u32_le(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off + 4)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// 解析 Word 97-2003 二进制 `.doc`（MS-DOC FIB + Clx Piece Table）。
fn extract_doc_ole2(data: &[u8]) -> Result<String, Error> {
    let cfb = Cfb::open(data)?;
    let Some(wdoc) = cfb.stream("WordDocument") else {
        return Err(Error::Format("该复合文档不含 WordDocument 流（不是 .doc 文档）".into()));
    };
    if wdoc.len() < 0x01AA || u16_le(&wdoc, 0) != Some(0xA5EC) {
        return Err(Error::Format("不支持的旧版或损坏的 .doc 文件头".into()));
    }
    let flags = u16_le(&wdoc, 0x0A).unwrap_or(0);
    if (flags & 0x0100) != 0 {
        return Err(Error::Format("该 .doc 文档已加密，请先解除密码保护".into()));
    }
    let table_name = if (flags & 0x0200) != 0 { "1Table" } else { "0Table" };
    let tbl = cfb
        .stream(table_name)
        .or_else(|| cfb.stream(if table_name == "1Table" { "0Table" } else { "1Table" }))
        .ok_or_else(|| Error::Format("缺少 .doc Table 流".into()))?;

    let ccp_text = u32_le(&wdoc, 0x004C).unwrap_or(0) as usize;
    let fc_clx = u32_le(&wdoc, 0x01A2).unwrap_or(0) as usize;
    let lcb_clx = u32_le(&wdoc, 0x01A6).unwrap_or(0) as usize;
    let clx_end = fc_clx.saturating_add(lcb_clx).min(tbl.len());
    if fc_clx >= clx_end {
        return Err(Error::Format(".doc Clx 区间为空".into()));
    }
    let clx = &tbl[fc_clx..clx_end];
    let mut pos = 0usize;
    // 跳过可选的 RgPrc（clxt == 0x01）
    while pos < clx.len() && clx[pos] == 0x01 {
        let cb = u16_le(clx, pos + 1).ok_or_else(|| Error::Format(".doc Prc 截断".into()))? as i16;
        if cb < 0 {
            return Err(Error::Format(".doc Prc 长度非法".into()));
        }
        pos = pos.saturating_add(3 + cb as usize);
    }
    if pos >= clx.len() || clx[pos] != 0x02 {
        return Err(Error::Format(".doc 未找到 Pcdt 文本片段表".into()));
    }
    let lcb_plc = u32_le(clx, pos + 1).ok_or_else(|| Error::Format(".doc Pcdt 截断".into()))? as usize;
    let plc_start = pos.checked_add(5).ok_or_else(|| Error::Format(".doc PlcPcd 越界".into()))?;
    let plc_end = plc_start.checked_add(lcb_plc).ok_or_else(|| Error::Format(".doc PlcPcd 越界".into()))?;
    let plc = clx.get(plc_start..plc_end).ok_or_else(|| Error::Format(".doc PlcPcd 越界".into()))?;
    if plc.len() < 16 || (plc.len() - 4) % 12 != 0 {
        return Err(Error::Format(".doc PlcPcd 长度不对齐".into()));
    }
    let piece_count = (plc.len() - 4) / 12;
    let pcd_base = (piece_count + 1) * 4;

    const MAX_DOC_UNITS: usize = 16 * 1024 * 1024;
    let mut raw_u16s: Vec<u16> = Vec::new();
    let mut prev_cp = 0usize;
    for i in 0..piece_count {
        let cp0 = u32_le(plc, i * 4).unwrap_or(0) as usize;
        let cp1 = u32_le(plc, (i + 1) * 4).unwrap_or(0) as usize;
        if cp1 <= cp0 || cp0 < prev_cp {
            continue;
        }
        prev_cp = cp1;
        if ccp_text > 0 && cp0 >= ccp_text {
            break;
        }
        let remaining_cap = MAX_DOC_UNITS.saturating_sub(raw_u16s.len());
        if remaining_cap == 0 {
            break;
        }
        let take_chars = (if ccp_text > 0 { cp1.min(ccp_text) - cp0 } else { cp1 - cp0 }).min(remaining_cap);
        let fc_raw = u32_le(plc, pcd_base + i * 8 + 2).unwrap_or(0);
        let compressed = (fc_raw & 0x4000_0000) != 0;
        let fc_masked = (fc_raw & 0x3FFF_FFFF) as usize;
        if compressed {
            let byte_off = fc_masked / 2;
            let end = byte_off.saturating_add(take_chars).min(wdoc.len());
            if byte_off < end {
                for &b in &wdoc[byte_off..end] {
                    raw_u16s.push(cp1252_byte_to_char(b) as u16);
                }
            }
        } else {
            let byte_off = fc_masked;
            let end = byte_off.saturating_add(take_chars.saturating_mul(2)).min(wdoc.len());
            if byte_off + 1 < end {
                for chunk in wdoc[byte_off..end].as_chunks::<2>().0 {
                    raw_u16s.push(u16::from_le_bytes(*chunk));
                }
            }
        }
    }

    let raw_chars: Vec<char> = String::from_utf16_lossy(&raw_u16s).chars().collect();
    Ok(clean_word_control_chars(&raw_chars))
}

fn cp1252_byte_to_char(b: u8) -> char {
    const HIGH: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8D}', 'Ž', '\u{8F}',
        '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9D}', 'ž', 'Ÿ',
    ];
    if (0x80..=0x9F).contains(&b) {
        HIGH[(b - 0x80) as usize]
    } else {
        b as char
    }
}

/// 过滤 Word 控制符（域代码 `0x13..0x14` 隐藏指令保留显示结果、支持嵌套域、`0x07` 单元格/行结束、`0x0B`/`0x0D` 换行）。
fn clean_word_control_chars(chars: &[char]) -> String {
    let mut out = String::with_capacity(chars.len());
    // 栈顶为 true 表示当前层处于域指令区（0x13..0x14），false 表示处于域结果区（0x14..0x15）
    let mut field_in_cmd: Vec<bool> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        match ch as u32 {
            0x13 => field_in_cmd.push(true),
            0x14 => {
                if let Some(top) = field_in_cmd.last_mut() {
                    *top = false;
                }
            }
            0x15 => {
                field_in_cmd.pop();
            }
            _ if field_in_cmd.iter().any(|&in_cmd| in_cmd) => {}
            0x0B..=0x0D => out.push('\n'),
            0x07 => {
                if chars.get(i + 1) == Some(&'\u{07}') {
                    out.push('\n');
                    i += 1;
                } else {
                    out.push('\t');
                }
            }
            0x09 => out.push('\t'),
            0x00..=0x1F => {}
            _ => out.push(ch),
        }
        i += 1;
    }
    while out.ends_with('\n') {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    #[test]
    fn extract_txt_utf8_and_gbk() {
        let utf8 = "第一段正文\r\n第二段正文";
        assert_eq!(extract_document_text(utf8.as_bytes(), None).unwrap(), "第一段正文\n第二段正文");

        let (gbk_cow, _, _) = encoding_rs::GBK.encode("甲乙丙丁\n戊己庚辛");
        assert_eq!(extract_document_text(&gbk_cow, Some("GBK")).unwrap(), "甲乙丙丁\n戊己庚辛");
    }

    #[test]
    fn moved_text_is_read_once() {
        let x = r#"<w:p xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:moveFrom><w:r><w:t>甲</w:t></w:r></w:moveFrom><w:r><w:t>乙</w:t></w:r><w:moveTo><w:r><w:t>甲</w:t></w:r></w:moveTo></w:p>"#;
        let d = roxmltree::Document::parse(x).unwrap();
        let mut out = String::new();
        collect_para_runs(d.root_element(), 0, &mut out);
        assert_eq!(out, "乙甲");
    }

    #[test]
    fn extract_docx_paragraphs_and_tables() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>通知标题</w:t></w:r></w:p>
    <w:tbl>
      <w:tr>
        <w:tc><w:p><w:r><w:t>姓名</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>部门</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:p><w:r><w:t>特此通知。</w:t></w:r></w:p>
  </w:body>
</w:document>"#;
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zw = ZipWriter::new(&mut buf);
            zw.start_file("word/document.xml", SimpleFileOptions::default()).unwrap();
            zw.write_all(xml.as_bytes()).unwrap();
            zw.finish().unwrap();
        }
        let got = extract_document_text(&buf.into_inner(), None).unwrap();
        assert_eq!(got, "通知标题\n姓名\t部门\n特此通知。");
    }

    #[test]
    fn plain_text_that_starts_with_pk() {
        let body = "PK赛通知\n周五下午三点";
        assert_eq!(extract_document_text(body.as_bytes(), None).unwrap(), body);
        assert_eq!(extract_document_text(&encoding_rs::GBK.encode(body).0, None).unwrap(), body);
        assert_eq!(extract_document_text(b"PK", None).unwrap(), "PK");
    }

    #[test]
    fn extract_docx_table_rows_inside_content_controls() {
        // 行、格包在 <w:sdt><w:sdtContent> 里（重复节、下拉框内容控件常见），原来整行丢失
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:tbl>
      <w:tr><w:tc><w:p><w:r><w:t>表头</w:t></w:r></w:p></w:tc></w:tr>
      <w:sdt><w:sdtContent>
        <w:tr>
          <w:tc><w:p><w:r><w:t>甲</w:t></w:r></w:p></w:tc>
          <w:sdt><w:sdtContent><w:tc><w:p><w:r><w:t>乙</w:t></w:r></w:p></w:tc></w:sdtContent></w:sdt>
        </w:tr>
      </w:sdtContent></w:sdt>
    </w:tbl>
  </w:body>
</w:document>"#;
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zw = ZipWriter::new(&mut buf);
            zw.start_file("word/document.xml", SimpleFileOptions::default()).unwrap();
            zw.write_all(xml.as_bytes()).unwrap();
            zw.finish().unwrap();
        }
        let got = extract_document_text(&buf.into_inner(), None).unwrap();
        assert_eq!(got, "表头\n甲\t乙");
    }

    #[test]
    fn clean_word_doc_field_codes_and_cell_markers() {
        // 0x13 HYPERLINK "https://example.com" 0x14 点击此处 0x15 + 嵌套域 + 单元格 0x07 0x07
        let raw = "\u{13}HYPERLINK \"https://example.com\"\u{14}点击此处\u{15}\r\u{13}IF \u{13}PAGE\u{14}1\u{15} = 1\u{14}嵌套正文\u{15}\r甲\u{07}乙\u{07}\u{07}尾行\r";
        let chars: Vec<char> = raw.chars().collect();
        assert_eq!(clean_word_control_chars(&chars), "点击此处\n嵌套正文\n甲\t乙\n尾行");
    }
}
