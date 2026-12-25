//! Word `.docx`（OOXML `word/document.xml`）表格读取器。
//!
//! 将 `word/document.xml` 里的每个顶层 `<w:tbl>` 读成工作簿里的一个 `Sheet`（名称为 `表格1`、`表格2`…），
//! 支持列宽（`tblGrid` / `tcW` `dxa` 与 `pct`）、行高（`trHeight`，忽略 `hRule="auto"`）、`<w:gridBefore>`、
//! 横向合并（`gridSpan`）、纵向合并（`vMerge`，含 ECMA-376 无 `val` 容错）、内容控件 `<w:sdt>` / `<w:hyperlink>` 穿透、
//! 红黑混排双轨保留（`red_only=true` 取红字、`red_only=false` 保留全文）及上下蓝框免裁边规则。

use std::collections::BTreeMap;
use std::io::{Cursor, Read};

use roxmltree::Node;

use crate::model::{Cell, Error, Kind, Range, Row, Sheet, Style, Value, Workbook};

const BLUE: i16 = 12;
/// 一份文件里所有表格加起来最多多少格（跨列的按列数算）。
const MAX_CELLS: usize = 500_000;

fn is_word_el(n: Node, local: &str) -> bool {
    if !n.is_element() || n.tag_name().name() != local {
        return false;
    }
    match n.tag_name().namespace() {
        None => true,
        Some(ns) => ns.contains("wordprocessingml") || ns.contains("officeDocument/2006/word"),
    }
}

pub(crate) fn read_word_document_xml(bytes: &[u8]) -> Result<String, Error> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| Error::Format(format!("不是合法的 .docx 压缩包：{e}")))?;
    let mut raw = Vec::new();
    let mut found = false;
    // 和 xlsx 单个部件的上限一致；只读这一个部件，也就是整包的解压上限
    const MAX_DOC_XML_BYTES: u64 = 64 * 1024 * 1024;
    for i in 0..zip.len() {
        let f = zip.by_index(i).map_err(|e| Error::Format(e.to_string()))?;
        if f.name().eq_ignore_ascii_case("word/document.xml") {
            f.take(MAX_DOC_XML_BYTES + 1).read_to_end(&mut raw)?;
            if raw.len() as u64 > MAX_DOC_XML_BYTES {
                return Err(Error::Format("word/document.xml 解压体积超出上限".into()));
            }
            found = true;
            break;
        }
    }
    if !found {
        return Err(Error::Format("缺少 word/document.xml".into()));
    }
    Ok(decode_xml_bytes(&raw))
}

fn decode_xml_bytes(raw: &[u8]) -> String {
    if raw.starts_with(&[0xFF, 0xFE]) {
        encoding_rs::UTF_16LE.decode(&raw[2..]).0.into_owned()
    } else if raw.starts_with(&[0xFE, 0xFF]) {
        encoding_rs::UTF_16BE.decode(&raw[2..]).0.into_owned()
    } else {
        let s = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
        String::from_utf8_lossy(s).into_owned()
    }
}

pub fn read(bytes: &[u8]) -> Result<Workbook, Error> {
    let xml = read_word_document_xml(bytes)?;
    let doc = bh_xml::parse(&xml).map_err(|e| Error::Format(format!("解析 word/document.xml 失败：{e}")))?;

    let mut sheets = Vec::new();
    let mut cells = 0;
    for tbl in doc.descendants().filter(|n| is_word_el(*n, "tbl")) {
        // 只取顶层 Word 表格（嵌套子表不拆成独立工作表，编号在过滤后递增以免跳号）
        if tbl.ancestors().skip(1).any(|a| is_word_el(a, "tbl")) {
            continue;
        }
        let next_idx = sheets.len() + 1;
        sheets.push(parse_table(tbl, next_idx, &mut cells)?);
    }
    if sheets.is_empty() {
        return Err(Error::Format(".docx 文档中没有找到表格".into()));
    }
    Ok(Workbook { kind: Kind::Xlsx, date1904: false, sheets })
}

fn attr_val<'a>(n: Node<'a, 'a>, local: &str) -> Option<&'a str> {
    n.attributes().find(|a| a.name() == local || a.name().ends_with(&format!(":{local}"))).map(|a| a.value())
}

fn child_el<'a>(n: Node<'a, 'a>, local: &str) -> Option<Node<'a, 'a>> {
    n.children().find(|c| is_word_el(*c, local))
}

fn parse_twips_attr(s: &str) -> Option<f32> {
    let t = s.trim();
    let val = if let Some(pt) = t.strip_suffix("pt") {
        pt.trim().parse::<f32>().ok().map(|v| v * 20.0)
    } else if let Some(mm) = t.strip_suffix("mm") {
        mm.trim().parse::<f32>().ok().map(|v| v / 25.4 * 1440.0)
    } else if let Some(cm) = t.strip_suffix("cm") {
        cm.trim().parse::<f32>().ok().map(|v| v / 2.54 * 1440.0)
    } else if let Some(inch) = t.strip_suffix("in") {
        inch.trim().parse::<f32>().ok().map(|v| v * 1440.0)
    } else {
        t.strip_suffix("dxa").unwrap_or(t).trim().parse::<f32>().ok()
    };
    val.filter(|v| v.is_finite() && *v >= 0.0)
}

fn twips_to_px(twips: f32) -> f32 {
    (twips / 20.0_f32 / 72.0_f32 * 96.0_f32).round().max(1.0)
}

fn parse_hex_rgb(s: &str) -> Option<[u8; 3]> {
    let t = s.trim().trim_start_matches('#');
    if t.eq_ignore_ascii_case("red") {
        return Some([255, 0, 0]);
    }
    if t.eq_ignore_ascii_case("blue") {
        return Some([0, 0, 255]);
    }
    if t.len() == 6 && t.bytes().all(|b| b.is_ascii_hexdigit()) {
        let r = u8::from_str_radix(&t[0..2], 16).ok()?;
        let g = u8::from_str_radix(&t[2..4], 16).ok()?;
        let b = u8::from_str_radix(&t[4..6], 16).ok()?;
        return Some([r, g, b]);
    }
    None
}

fn is_red_rgb([r, g, b]: [u8; 3]) -> bool {
    (r != 0 && g == 0 && b == 0) || (r >= 150 && (r as u16) > (g as u16) * 2 && (r as u16) > (b as u16) * 2)
}

fn is_blue_border_node(border_el: Node) -> bool {
    if attr_val(border_el, "val").is_some_and(|v| v.eq_ignore_ascii_case("none") || v.eq_ignore_ascii_case("nil")) {
        return false;
    }
    if let Some(c) = attr_val(border_el, "color") {
        if let Some([r, g, b]) = parse_hex_rgb(c) {
            if (r == 0 && g == 0 && b > 0) || (b >= 140 && (b as u16) > (r as u16) * 2 && b >= g) {
                return true;
            }
        }
    }
    if let Some(tc) = attr_val(border_el, "themeColor") {
        let tl = tc.to_ascii_lowercase();
        if tl == "accent1" || tl == "hyperlink" {
            return true;
        }
    }
    false
}

#[derive(Clone, Copy)]
enum VMergeState {
    None,
    Restart,
    Continue,
}

/// 迭代收集某个节点下跳过嵌套 `<w:tbl>` 的直接 `<w:tr>` / `<w:tc>` / `<w:p>` / `<w:r>`（自动穿透 `sdt/sdtContent`、`ins`、`hyperlink`、`smartTag`，显式栈避免超深 XML 爆栈）。
pub(crate) fn collect_word_elements<'a>(root: Node<'a, 'a>, target_local: &str, stop_at_nested_tbl: bool, out: &mut Vec<Node<'a, 'a>>) {
    let mut stack: Vec<(Node<'a, 'a>, usize)> = root
        .children()
        .filter(|c| c.is_element())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|n| (n, 0))
        .collect();
    while let Some((ch, depth)) = stack.pop() {
        if depth > 512 {
            continue;
        }
        if stop_at_nested_tbl && is_word_el(ch, "tbl") {
            continue;
        }
        if is_word_el(ch, "del") || is_word_el(ch, "moveFrom") {
            continue;
        }
        if is_word_el(ch, target_local) {
            out.push(ch);
        } else {
            for sub in ch.children().filter(|c| c.is_element()).collect::<Vec<_>>().into_iter().rev() {
                stack.push((sub, depth + 1));
            }
        }
    }
}

/// `cells`：到现在为止一共多少格。
fn parse_table(tbl: Node, index: usize, cells_seen: &mut usize) -> Result<Sheet, Error> {
    let mut tbl_top_blue = false;
    let mut tbl_bot_blue = false;
    if let Some(pr) = child_el(tbl, "tblPr") {
        if let Some(bd) = child_el(pr, "tblBorders") {
            if let Some(top) = child_el(bd, "top") {
                tbl_top_blue = is_blue_border_node(top);
            }
            if let Some(bot) = child_el(bd, "bottom") {
                tbl_bot_blue = is_blue_border_node(bot);
            }
        }
    }

    let mut col_widths_px: Vec<f32> = Vec::new();
    if let Some(grid) = child_el(tbl, "tblGrid") {
        for gc in grid.children().filter(|c| is_word_el(*c, "gridCol")) {
            let tw = attr_val(gc, "w").and_then(parse_twips_attr).unwrap_or(1440.0);
            col_widths_px.push(twips_to_px(tw));
        }
    }

    let mut rows = BTreeMap::new();
    let mut merges: Vec<Range> = Vec::new();
    // (起始行, 结束列, 当前已延伸到的最后行)
    let mut active_vmerge: BTreeMap<i32, (i32, i32, i32)> = BTreeMap::new();
    let mut max_col = 0usize;
    let mut any_first_row_top_blue = tbl_top_blue;
    let mut any_last_row_bot_blue = tbl_bot_blue;

    let mut tr_nodes = Vec::new();
    collect_word_elements(tbl, "tr", true, &mut tr_nodes);

    for (r_idx, &tr) in tr_nodes.iter().enumerate() {
        let r = r_idx as i32;
        let tr_pr = child_el(tr, "trPr");
        let height_pt = tr_pr
            .and_then(|pr| child_el(pr, "trHeight"))
            .and_then(|h| {
                if attr_val(h, "hRule").is_some_and(|rule| rule.eq_ignore_ascii_case("auto")) {
                    return None;
                }
                attr_val(h, "val").and_then(parse_twips_attr)
            })
            .map(|tw| tw / 20.0_f32)
            .unwrap_or(0.0);

        let grid_before = tr_pr
            .and_then(|pr| child_el(pr, "gridBefore"))
            .and_then(|gb| attr_val(gb, "val"))
            .and_then(|v| v.parse::<i32>().ok())
            .unwrap_or(0)
            .clamp(0, 1024);

        let mut cells = BTreeMap::new();
        let mut col = grid_before;
        let mut touched_vmerge_cols = Vec::new();

        let mut tc_nodes = Vec::new();
        collect_word_elements(tr, "tc", true, &mut tc_nodes);

        for tc in tc_nodes {
            if col >= 4096 {
                break;
            }
            let tc_pr = child_el(tc, "tcPr");
            let span = tc_pr
                .and_then(|pr| child_el(pr, "gridSpan"))
                .and_then(|gs| attr_val(gs, "val"))
                .and_then(|v| v.parse::<i32>().ok())
                .unwrap_or(1)
                .clamp(1, (4096 - col).min(1024));

            let end_col = col + span - 1;
            // 每格都能跨上千列，几 MB 的文件就能撑出几亿格
            *cells_seen += span as usize;
            if *cells_seen > MAX_CELLS {
                return Err(Error::Format(format!("Word 表格太大，超过 {MAX_CELLS} 格")));
            }
            let raw_vmerge = match tc_pr.and_then(|pr| child_el(pr, "vMerge")) {
                None => VMergeState::None,
                Some(vm) => match attr_val(vm, "val") {
                    Some("restart") => VMergeState::Restart,
                    _ => VMergeState::Continue,
                },
            };
            // ECMA-376 §17.4.84：若标为 continue 但上一行同列没有匹配的纵向合并，自动视为 restart，防止清空单元格文字
            let vmerge = match raw_vmerge {
                VMergeState::Continue => match active_vmerge.get(&col) {
                    Some(&(_, ec, _)) if ec == end_col => VMergeState::Continue,
                    _ => VMergeState::Restart,
                },
                other => other,
            };

            if (col as usize + span as usize) > col_widths_px.len() {
                let total_tw = tc_pr
                    .and_then(|pr| child_el(pr, "tcW"))
                    .and_then(|w| match attr_val(w, "type").unwrap_or("dxa") {
                        "nil" => Some(20.0),
                        "pct" => {
                            let raw_w = attr_val(w, "w")?.trim();
                            let pct = if let Some(p) = raw_w.strip_suffix('%') {
                                p.trim().parse::<f32>().ok()? / 100.0
                            } else {
                                raw_w.parse::<f32>().ok()? / 5000.0
                            };
                            (pct.is_finite() && pct >= 0.0).then_some((pct * 9000.0).clamp(180.0, 144_000.0))
                        }
                        _ => attr_val(w, "w").and_then(parse_twips_attr),
                    })
                    .unwrap_or(1440.0 * span as f32);
                let each_px = twips_to_px(total_tw / span as f32);
                while col_widths_px.len() < (col + span) as usize {
                    col_widths_px.push(each_px);
                }
            }

            let mut top_blue = tbl_top_blue && r == 0;
            let mut bot_blue = tbl_bot_blue && r_idx + 1 == tr_nodes.len();
            if let Some(bd) = tc_pr.and_then(|pr| child_el(pr, "tcBorders")) {
                if let Some(t) = child_el(bd, "top") {
                    top_blue |= is_blue_border_node(t);
                }
                if let Some(b) = child_el(bd, "bottom") {
                    bot_blue |= is_blue_border_node(b);
                }
            }
            if r == 0 && top_blue {
                any_first_row_top_blue = true;
            }
            if r_idx + 1 == tr_nodes.len() && bot_blue {
                any_last_row_bot_blue = true;
            }

            match vmerge {
                VMergeState::Restart => {
                    if let Some((fr, ec, lr)) = active_vmerge.remove(&col) {
                        if lr > fr || ec > col {
                            merges.push(Range { first_row: fr, last_row: lr, first_col: col, last_col: ec });
                        }
                    }
                    active_vmerge.insert(col, (r, end_col, r));
                    touched_vmerge_cols.push(col);
                }
                VMergeState::Continue => {
                    if let Some(entry) = active_vmerge.get_mut(&col) {
                        entry.2 = r;
                        touched_vmerge_cols.push(col);
                    }
                }
                VMergeState::None => {
                    if let Some((fr, ec, lr)) = active_vmerge.remove(&col) {
                        if lr > fr || ec > col {
                            merges.push(Range { first_row: fr, last_row: lr, first_col: col, last_col: ec });
                        }
                    }
                    if span > 1 {
                        merges.push(Range { first_row: r, last_row: r, first_col: col, last_col: end_col });
                    }
                }
            }

            let (all_text, red_only_text, font_rgb) = extract_cell_text(tc);
            let base_style = Style {
                format_index: 0,
                format: "General".into(),
                top_border_color: if top_blue { BLUE } else { 0 },
                bottom_border_color: if bot_blue { BLUE } else { 0 },
                font_rgb,
            };
            let is_cont = matches!(vmerge, VMergeState::Continue);
            let val = if is_cont || all_text.is_empty() { Value::Blank } else { Value::Text(all_text) };
            let red_text = if is_cont { None } else { red_only_text };
            cells.insert(col as u32, Cell { value: val, style: base_style.clone(), num_text: None, red_text });
            for extra_c in (col + 1)..=end_col {
                cells.insert(
                    extra_c as u32,
                    Cell {
                        value: Value::Blank,
                        style: Style { font_rgb: None, ..base_style.clone() },
                        num_text: None,
                        red_text: None,
                    },
                );
            }

            col += span;
            max_col = max_col.max(col as usize);
        }

        let stale: Vec<i32> = active_vmerge.keys().copied().filter(|k| !touched_vmerge_cols.contains(k)).collect();
        for k in stale {
            if let Some((fr, ec, lr)) = active_vmerge.remove(&k) {
                if lr > fr || ec > k {
                    merges.push(Range { first_row: fr, last_row: lr, first_col: k, last_col: ec });
                }
            }
        }

        rows.insert(r as u32, Row { height_pt, cells });
    }

    // 若整表首行有蓝顶框且末行有蓝底框，同步置首个单元格上下蓝框标志以兼容 `import_sheet` 免裁边判定
    if any_first_row_top_blue && any_last_row_bot_blue {
        if let Some(first_row) = rows.values_mut().next() {
            if let Some(first_cell) = first_row.cells.values_mut().next() {
                first_cell.style.top_border_color = BLUE;
                first_cell.style.bottom_border_color = BLUE;
            }
        }
    }

    for (fc, (fr, ec, lr)) in active_vmerge {
        if lr > fr || ec > fc {
            merges.push(Range { first_row: fr, last_row: lr, first_col: fc, last_col: ec });
        }
    }

    let min_cols = (max_col + 2).max(16);
    while col_widths_px.len() < min_cols {
        col_widths_px.push(72.0);
    }

    Ok(Sheet {
        name: format!("表格{index}"),
        rows,
        merges,
        default_row_height_pt: 15.0,
        col_widths_px,
        default_col_width_px: 72.0,
    })
}

fn color_from_rpr(rpr: Option<Node>) -> (Option<[i32; 3]>, bool) {
    let Some(pr) = rpr else { return (None, false) };
    let Some(c_el) = child_el(pr, "color") else { return (None, false) };
    if let Some(val) = attr_val(c_el, "val") {
        if let Some(rgb) = parse_hex_rgb(val) {
            let red = is_red_rgb(rgb);
            let signed = if red { [-1, 0, 0] } else { [rgb[0] as i8 as i32, rgb[1] as i8 as i32, rgb[2] as i8 as i32] };
            return (Some(signed), red);
        }
    }
    if let Some(tc) = attr_val(c_el, "themeColor") {
        if tc.eq_ignore_ascii_case("accent2") {
            return (Some([-1, 0, 0]), true);
        }
    }
    (None, false)
}

/// 同时返回 `(完整文本, 可选仅红字文本, 样式代表色)`，确保 `red_only=true` 与 `red_only=false` 均不丢字。
pub(crate) fn extract_cell_text(tc: Node) -> (String, Option<String>, Option<[i32; 3]>) {
    let mut all_paras = Vec::new();
    let mut red_paras = Vec::new();
    let mut has_red = false;
    let mut first_rgb: Option<[i32; 3]> = None;

    let mut p_nodes = Vec::new();
    collect_word_elements(tc, "p", false, &mut p_nodes);

    for p in p_nodes {
        let (para_rgb, para_is_red) = color_from_rpr(child_el(p, "pPr").and_then(|ppr| child_el(ppr, "rPr")));
        let mut p_all = String::new();
        let mut p_red = String::new();

        let mut r_nodes = Vec::new();
        collect_word_elements(p, "r", false, &mut r_nodes);

        for r in r_nodes {
            let (r_rgb, r_red) = color_from_rpr(child_el(r, "rPr"));
            let eff_rgb = r_rgb.or(para_rgb);
            let is_red = if r_rgb.is_some() { r_red } else { para_is_red };
            if first_rgb.is_none() && eff_rgb.is_some() {
                first_rgb = eff_rgb;
            }
            let mut run_txt = String::new();
            for child in r.children().filter(|c| c.is_element()) {
                match child.tag_name().name() {
                    "t" => run_txt.push_str(child.text().unwrap_or("")),
                    "tab" => run_txt.push('\t'),
                    "br" | "cr" => run_txt.push('\n'),
                    "noBreakHyphen" => run_txt.push('-'),
                    _ => {}
                }
            }
            if !run_txt.is_empty() {
                p_all.push_str(&run_txt);
                if is_red {
                    has_red = true;
                    p_red.push_str(&run_txt);
                }
            }
        }
        if !p_all.is_empty() {
            all_paras.push(p_all);
        }
        if !p_red.is_empty() {
            red_paras.push(p_red);
        }
    }

    let all_joined = all_paras.join("\n");
    let clean_all = if all_joined.trim().is_empty() { String::new() } else { all_joined };
    if has_red {
        let red_joined = red_paras.join("\n");
        let clean_red = if red_joined.trim().is_empty() { None } else { Some(red_joined) };
        (clean_all, clean_red, Some([-1, 0, 0]))
    } else {
        (clean_all, None, first_rgb)
    }
}
