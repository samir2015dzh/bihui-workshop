//! XML 辅助：解码、按（命名空间, 本地名）找元素和属性，以及照 xmlbeans / 标准 口径解析数字和布尔值。

use crate::model::Error;
use roxmltree::{Document, Node, ParsingOptions};

/// SpreadsheetML 主命名空间（过渡版；严格版 POI 4.0 读不了，这里顺手认一下）。
pub const NS_MAIN: [&str; 2] = [
    "http://schemas.openxmlformats.org/spreadsheetml/2006/main",
    "http://purl.oclc.org/ooxml/spreadsheetml/main",
];
/// DrawingML 主命名空间（theme1.xml）。
pub const NS_DRAWING: [&str; 2] = [
    "http://schemas.openxmlformats.org/drawingml/2006/main",
    "http://purl.oclc.org/ooxml/drawingml/main",
];
/// 关系命名空间（`r:id`）。
pub const NS_REL: [&str; 2] = [
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships",
    "http://purl.oclc.org/ooxml/officeDocument/relationships",
];
/// OPC 关系文件（`.rels`）的命名空间。
pub const NS_PKG_REL: [&str; 1] = ["http://schemas.openxmlformats.org/package/2006/relationships"];

/// 把部件的字节解成字符串：认 UTF-8 / UTF-16 的 BOM，没有 BOM 按 UTF-8（有坏字节时替换）。
pub fn decode(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    let utf16 = |rest: &[u8], le: bool| {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| if le { u16::from_le_bytes(c) } else { u16::from_be_bytes(c) })
            .collect();
        String::from_utf16_lossy(&units)
    };
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return utf16(rest, true);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return utf16(rest, false);
    }
    String::from_utf8_lossy(bytes).into_owned()
}

pub fn parse<'a>(text: &'a str, part: &str) -> Result<Document<'a>, Error> {
    // XML 声明里写 UTF-16 而内容已经解成了 Rust 字符串时，roxmltree 不看 encoding，没关系。
    let opt = ParsingOptions { allow_dtd: true, ..ParsingOptions::default() };
    Document::parse_with_options(text, opt).map_err(|e| Error::Format(format!("{part} 不是合法的 XML：{e}")))
}

/// 元素是不是给定命名空间里的这个本地名。
pub fn is(node: Node, ns: &[&str], name: &str) -> bool {
    node.is_element() && node.tag_name().name() == name && node.tag_name().namespace().is_some_and(|n| ns.contains(&n))
}

/// 同命名空间的子元素（文档顺序）。
pub fn children<'a, 'i>(node: Node<'a, 'i>, ns: &'static [&'static str], name: &'static str) -> impl Iterator<Item = Node<'a, 'i>> {
    node.children().filter(move |c| is(*c, ns, name))
}

/// 第一个同名子元素（xmlbeans 的 `getXxx()` / `getXxxArray(0)`）。
pub fn child<'a, 'i>(node: Node<'a, 'i>, ns: &'static [&'static str], name: &'static str) -> Option<Node<'a, 'i>> {
    children(node, ns, name).next()
}

/// 不带命名空间的属性。
pub fn attr<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes().find(|a| a.namespace().is_none() && a.name() == name).map(|a| a.value())
}

/// 带命名空间的属性（如 `r:id`）。
pub fn attr_ns<'a>(node: Node<'a, '_>, ns: &[&str], name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|a| a.name() == name && a.namespace().is_some_and(|n| ns.contains(&n)))
        .map(|a| a.value())
}

/// 元素的文本内容（xmlbeans `getStringValue()`：直接子文本拼起来，CDATA 也算）。
pub fn text(node: Node) -> String {
    let mut s = String::new();
    for c in node.children() {
        if c.is_text() {
            s.push_str(c.text().unwrap_or(""));
        }
    }
    s
}

/// XML Schema 的空白折叠（数字、布尔这类类型取值前先做）。
fn collapse(s: &str) -> &str {
    s.trim_matches(|c: char| c == ' ' || c == '\t' || c == '\n' || c == '\r')
}

/// `xsd:boolean`：`true`/`1` 为真，`false`/`0` 为假；别的值当没写。
pub fn bool_attr(node: Node, name: &str) -> Option<bool> {
    match collapse(attr(node, name)?) {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

/// `xsd:unsignedInt` 一类的整数属性（取 `long`；写坏了当没写）。
pub fn uint_attr(node: Node, name: &str) -> Option<i64> {
    let s = collapse(attr(node, name)?);
    let s = s.strip_prefix('+').unwrap_or(s);
    s.parse::<i64>().ok().filter(|&v| v >= 0)
}

/// `xsd:double` 属性（xmlbeans：`INF`/`-INF`/`NaN`，其余照 `Double.parseDouble`）。
pub fn double_attr(node: Node, name: &str) -> Option<f64> {
    let s = collapse(attr(node, name)?);
    match s {
        "INF" => Some(f64::INFINITY),
        "-INF" => Some(f64::NEG_INFINITY),
        "NaN" => Some(f64::NAN),
        _ => java_parse_double(s),
    }
}

/// `xsd:hexBinary`（颜色的 `rgb`）：偶数个十六进制字符。
pub fn hex_attr(node: Node, name: &str) -> Option<Vec<u8>> {
    hex(collapse(attr(node, name)?))
}

pub fn hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

/// 去掉首尾 `<= ' '` 的字符；接受可选正负号、`Infinity`、`NaN`、
/// 末尾的 `d`/`D`/`f`/`F`；不认 Rust 额外认的 `inf`/`nan` 写法。十六进制浮点（`0x1p3`）不支持。
pub fn java_parse_double(s: &str) -> Option<f64> {
    let s = s.trim_matches(|c: char| c <= ' ');
    let (sign, body) = match s.as_bytes().first() {
        Some(b'-') => (-1.0, &s[1..]),
        Some(b'+') => (1.0, &s[1..]),
        _ => (1.0, s),
    };
    match body {
        "Infinity" => return Some(sign * f64::INFINITY),
        "NaN" => return Some(f64::NAN),
        _ => {}
    }
    let body = body.strip_suffix(['d', 'D', 'f', 'F']).unwrap_or(body);
    let b = body.as_bytes();
    // 只允许 数字 [. 数字] [e 符号 数字]，至少一个数字
    let mut i = 0;
    let mut digits = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
        digits += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return None;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return None;
        }
    }
    if i != b.len() {
        return None;
    }
    body.parse::<f64>().ok().map(|v| sign * v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn java_double() {
        assert_eq!(java_parse_double(" 1.5 "), Some(1.5));
        assert_eq!(java_parse_double("1.0E10"), Some(1.0e10));
        assert_eq!(java_parse_double("-7"), Some(-7.0));
        assert_eq!(java_parse_double(".5"), Some(0.5));
        assert_eq!(java_parse_double("5."), Some(5.0));
        assert_eq!(java_parse_double("2d"), Some(2.0));
        assert_eq!(java_parse_double("-Infinity"), Some(f64::NEG_INFINITY));
        assert_eq!(java_parse_double("inf"), None);
        assert_eq!(java_parse_double("1e"), None);
        assert_eq!(java_parse_double(""), None);
        assert_eq!(java_parse_double("abc"), None);
    }
}
