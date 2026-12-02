//! 对单个 UTF-16 码元的分类。

use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

fn category(c: u16) -> Option<GeneralCategory> {
    char::from_u32(c as u32).map(|ch| ch.general_category())
}

/// `Character.isSpaceChar`：Zs、Zl、Zp。
pub fn is_space_char(c: u16) -> bool {
    matches!(
        category(c),
        Some(GeneralCategory::SpaceSeparator | GeneralCategory::LineSeparator | GeneralCategory::ParagraphSeparator)
    )
}

/// `Character.isLetterOrDigit`：Lu、Ll、Lt、Lm、Lo、Nd。
pub fn is_letter_or_digit(c: u16) -> bool {
    matches!(
        category(c),
        Some(
            GeneralCategory::UppercaseLetter
                | GeneralCategory::LowercaseLetter
                | GeneralCategory::TitlecaseLetter
                | GeneralCategory::ModifierLetter
                | GeneralCategory::OtherLetter
                | GeneralCategory::DecimalNumber
        )
    )
}

/// `String.trim()`：去掉首尾 `<= ' '` 的字符。
pub fn java_trim_is_empty(s: &[u16]) -> bool {
    s.iter().all(|&c| c <= b' ' as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes() {
        assert!(is_space_char(' ' as u16));
        assert!(is_space_char(0x3000)); // 全角空格
        assert!(!is_space_char('\t' as u16)); // tab 不是 SpaceChar
        assert!(is_letter_or_digit('中' as u16));
        assert!(is_letter_or_digit('7' as u16));
        assert!(!is_letter_or_digit('，' as u16));
        assert!(!is_letter_or_digit('²' as u16)); // No，不是 Nd
        assert!(!is_letter_or_digit(0xD83D)); // 代理
    }
}
