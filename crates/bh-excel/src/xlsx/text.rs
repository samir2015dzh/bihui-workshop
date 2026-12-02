//! 富文本（`CT_Rst`：共享字符串的 `<si>`、内联字符串的 `<is>`）取字符串，照 POI `XSSFRichTextString.getString()`。

use super::xml::{self, NS_MAIN};
use roxmltree::Node;

/// 有 `<r>` 时把各段 `<t>` 拼起来（`<rPh>` 注音不算），否则取 `<t>`；再做 `_xHHHH_` 解码。
/// POI 在既没有 `<r>` 也没有 `<t>` 时返回 null，这里给空串。
pub fn rst_string(node: Node) -> String {
    let mut runs = xml::children(node, &NS_MAIN, "r").peekable();
    let raw = if runs.peek().is_some() {
        runs.map(|r| xml::child(r, &NS_MAIN, "t").map(xml::text).unwrap_or_default()).collect::<String>()
    } else {
        xml::child(node, &NS_MAIN, "t").map(xml::text).unwrap_or_default()
    };
    utf_decode(&raw)
}

/// POI `XSSFRichTextString.utfDecode`：`_x([0-9A-Fa-f]{4})_` 换成那个 UTF-16 码元。
pub fn utf_decode(s: &str) -> String {
    if !s.contains("_x") {
        return s.to_string();
    }
    let b = s.as_bytes();
    let mut out: Vec<u16> = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'_' && i + 7 <= b.len() && b[i + 1] == b'x' && b[i + 6] == b'_' && b[i + 2..i + 6].iter().all(u8::is_ascii_hexdigit) {
            // 四个十六进制字符都是 ASCII，切片落在字符边界上
            out.push(u16::from_str_radix(&s[i + 2..i + 6], 16).unwrap_or(0));
            i += 7;
            continue;
        }
        // 原样拷一个字符
        let ch = s[i..].chars().next().unwrap_or('\u{FFFD}');
        let mut buf = [0u16; 2];
        out.extend_from_slice(ch.encode_utf16(&mut buf));
        i += ch.len_utf8();
    }
    String::from_utf16_lossy(&out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode() {
        assert_eq!(utf_decode("a_x000D_b"), "a\rb");
        assert_eq!(utf_decode("_x_x0041_"), "_xA");
        assert_eq!(utf_decode("中_x4E2D_文"), "中中文");
        assert_eq!(utf_decode("_x00G1_"), "_x00G1_");
        assert_eq!(utf_decode("_xD83D__xDE00_"), "\u{1F600}");
    }
}
