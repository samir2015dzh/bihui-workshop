//! 发送队列中的单行 G-code 数据结构。
//!
//! 构造时先用 `d.d.b(String)` 找注释内容，**注释内容非空**才用 `d.d.a(String)`
//! （正则 `\([^\(]*\)|\s*;.*|%$` 全部替换成空）去掉注释；所以 `G1 X1;` 这种空注释原样保留。

use std::sync::OnceLock;

/// 一条待发指令和它的行号（不属于文件的指令行号是 -1）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcodeLine {
    /// 去掉注释后的文本（真正发出去的内容）。
    pub text: String,
    /// 行号，`-1` 表示没有。
    pub number: i32,
}

impl GcodeLine {
    /// 行号 -1。
    pub fn command(raw: &str) -> Self {
        Self::new(raw, -1)
    }

    /// 。
    pub fn new(raw: &str, number: i32) -> Self {
        let comment = comment_text(raw);
        let text = if comment.is_empty() {
            raw.to_string()
        } else {
            strip_comments(raw)
        };
        Self { text, number }
    }
}

fn strip_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"\([^(]*\)|\s*;.*|%$").expect("正则"))
}

/// `d.d.a(String)`：去掉 `(...)`、`;...`、行尾 `%`。
pub fn strip_comments(s: &str) -> String {
    strip_re().replace_all(s, "").into_owned()
}

fn is_java_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{0085}' | '\u{2028}' | '\u{2029}')
}

/// `d.d.b(String)`：正则 `(?<=\()[^\(\)]*|(?<=\;).*|%` 第一次 `find()` 的内容，没有就是空串。
///
/// Rust 的 regex 不支持后顾，这里按标准的查找顺序手写：从左到右逐个位置试，
/// 每个位置依次试三个分支，先成功的算。
pub fn comment_text(s: &str) -> String {
    let mut prev: Option<char> = None;
    for (i, c) in s.char_indices().chain(std::iter::once((s.len(), '\0'))) {
        let rest = &s[i..];
        if prev == Some('(') {
            let end = rest.find(['(', ')']).unwrap_or(rest.len());
            return rest[..end].to_string();
        }
        if prev == Some(';') {
            let end = rest.find(is_java_line_terminator).unwrap_or(rest.len());
            return rest[..end].to_string();
        }
        if i < s.len() && c == '%' {
            return "%".to_string();
        }
        prev = if i < s.len() { Some(c) } else { None };
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_like_java() {
        assert_eq!(GcodeLine::command("G1 X1 ; move").text, "G1 X1");
        assert_eq!(GcodeLine::command("G1 (abc) X1").text, "G1  X1");
        assert_eq!(GcodeLine::command("%").text, "");
        assert_eq!(GcodeLine::command("G1 X1").text, "G1 X1");
        // 空注释：注释内容为空，不去
        assert_eq!(GcodeLine::command("G1 X1;").text, "G1 X1;");
        assert_eq!(GcodeLine::command("G1 ()").text, "G1 ()");
        // Marlin 带校验和的行里如果有注释，校验和会跟着注释一起被去掉
        let numbered = crate::commands::marlin::with_checksum("G1 X1 ;c", 1);
        assert_eq!(GcodeLine::new(&numbered, 1).text, "N1 G1 X1");
        assert_eq!(GcodeLine::new("x", 7).number, 7);
    }

    #[test]
    fn comment_text_like_java() {
        assert_eq!(comment_text("G1 ;hello"), "hello");
        assert_eq!(comment_text("G1 (a(b)"), "a");
        assert_eq!(comment_text("50%"), "%");
        assert_eq!(comment_text("(x) ;y"), "x");
        assert_eq!(comment_text("G1"), "");
        assert_eq!(comment_text("G1;"), "");
    }
}
