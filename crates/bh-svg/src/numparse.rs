//! SVG 解析器里的数字解析和文本扫描（、`n.aM_u`，源自 AndroidSVG 的
//! `NumberParser` / `TextScanner`）。
//!
//! 数字不是用标准库按十进制正确舍入解析的：先把有效数字攒成 `long`，转成 `float`，
//! 再乘 `float` 的 10 的幂。结果和 `Float.parseFloat` 可能差 1 ulp，这里照抄。
//! 输入按字节处理：标准 按 UTF-16 字符走，但所有判断都只认 ASCII，结果一样。

const LIMIT: i64 = 0x0CCC_CCCC_CCCC_CCCC;

const POS: [f32; 39] = [
    1.0, 10.0, 100.0, 1000.0, 10000.0, 100000.0, 1000000.0, 1.0E7, 1.0E8, 1.0E9, 1.0E10, 1.0E11,
    1.0E12, 1.0E13, 1.0E14, 1.0E15, 1.0E16, 1.0E17, 1.0E18, 1.0E19, 1.0E20, 1.0E21, 1.0E22, 1.0E23,
    1.0E24, 1.0E25, 1.0E26, 1.0E27, 1.0E28, 1.0E29, 1.0E30, 1.0E31, 1.0E32, 1.0E33, 1.0E34, 1.0E35,
    1.0E36, 1.0E37, 1.0E38,
];
const NEG: [f32; 39] = [
    1.0, 0.1, 0.01, 0.001, 1.0E-4, 1.0E-5, 1.0E-6, 1.0E-7, 1.0E-8, 1.0E-9, 1.0E-10, 1.0E-11,
    1.0E-12, 1.0E-13, 1.0E-14, 1.0E-15, 1.0E-16, 1.0E-17, 1.0E-18, 1.0E-19, 1.0E-20, 1.0E-21,
    1.0E-22, 1.0E-23, 1.0E-24, 1.0E-25, 1.0E-26, 1.0E-27, 1.0E-28, 1.0E-29, 1.0E-30, 1.0E-31,
    1.0E-32, 1.0E-33, 1.0E-34, 1.0E-35, 1.0E-36, 1.0E-37, 1.0E-38,
];

/// `n.l.a(String, start, end)`：从 `start` 开始解析一个数，返回值和结束位置。失败返回 NaN。
pub fn parse_number(s: &[u8], start: usize, end: usize) -> (f32, usize) {
    let mut pos = start;
    if pos >= end {
        return (f32::NAN, pos);
    }
    let mut neg = false;
    match s[pos] {
        b'-' => {
            neg = true;
            pos += 1;
        }
        b'+' => pos += 1,
        _ => {}
    }
    let num_start = pos;
    let mut sig: i64 = 0;
    let mut n_digits: i32 = 0; // 有效数字个数
    let mut lead_zeros: i32 = 0;
    let mut pend_zeros: i32 = 0;
    let mut dot = false;
    let mut dot_pos: i32 = 0;
    while pos < end {
        let c = s[pos];
        if c == b'0' {
            if n_digits == 0 {
                lead_zeros += 1;
            } else {
                pend_zeros += 1;
            }
        } else if (b'1'..=b'9').contains(&c) {
            n_digits += pend_zeros;
            while pend_zeros > 0 {
                if sig > LIMIT {
                    return (f32::NAN, pos);
                }
                sig = sig.wrapping_mul(10);
                pend_zeros -= 1;
            }
            if sig > LIMIT {
                return (f32::NAN, pos);
            }
            sig = sig.wrapping_mul(10).wrapping_add((c - b'0') as i64);
            n_digits += 1;
            if sig < 0 {
                return (f32::NAN, pos);
            }
        } else {
            if c != b'.' || dot {
                break;
            }
            dot_pos = (pos - num_start) as i32;
            dot = true;
        }
        pos += 1;
    }
    // 原版就是拿绝对位置和相对位置比，照抄
    if dot && pos as i64 == dot_pos as i64 + 1 {
        return (f32::NAN, pos);
    }
    if n_digits == 0 {
        if lead_zeros == 0 {
            return (f32::NAN, pos);
        }
        n_digits = 1;
    }
    let mut exp: i32 = if dot { dot_pos - lead_zeros - n_digits } else { pend_zeros };
    if pos < end && (s[pos] == b'E' || s[pos] == b'e') {
        let mut eneg = false;
        let mut bad = false;
        pos += 1;
        if pos == end {
            return (f32::NAN, pos);
        }
        match s[pos] {
            b'-' => {
                eneg = true;
                pos += 1;
            }
            b'+' => pos += 1,
            b'0'..=b'9' => {}
            _ => {
                bad = true;
                pos -= 1;
            }
        }
        if !bad {
            let st = pos;
            let mut ev: i32 = 0;
            while pos < end {
                let c = s[pos];
                if !c.is_ascii_digit() {
                    break;
                }
                ev = ev.wrapping_mul(10).wrapping_add((c - b'0') as i32);
                pos += 1;
            }
            if pos == st {
                return (f32::NAN, pos);
            }
            exp = if eneg { exp.wrapping_sub(ev) } else { exp.wrapping_add(ev) };
        }
    }
    let total = exp as i64 + n_digits as i64;
    if !(-44..=39).contains(&total) {
        return (f32::NAN, pos);
    }
    let mut f = sig as f32;
    if sig != 0 {
        if exp > 0 {
            f *= POS[exp as usize];
        } else if exp < 0 {
            if exp < -38 {
                f = (f as f64 * 1.0E-20) as f32;
                exp += 20;
            }
            // 标准 这里会数组越界抛异常（整份 SVG 解析失败），按无效数处理
            match NEG.get((-exp) as usize) {
                Some(m) => f *= m,
                None => return (f32::NAN, pos),
            }
        }
    }
    if !f.is_finite() {
        return (f32::NAN, pos);
    }
    (if neg { -f } else { f }, pos)
}

/// `n.aM_u`：文本扫描器。
pub struct Scanner<'a> {
    pub s: &'a [u8],
    pub pos: usize,
}

pub fn is_ws(c: u8) -> bool {
    c == b' ' || c == b'\n' || c == b'\r' || c == b'\t'
}

/// 去掉首尾 `<= ' '` 的字符。
pub fn java_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c <= ' ')
}

impl<'a> Scanner<'a> {
    /// 构造时 `trim()`。
    pub fn new(s: &'a str) -> Self {
        Scanner { s: java_trim(s).as_bytes(), pos: 0 }
    }

    pub fn empty(&self) -> bool {
        self.pos >= self.s.len()
    }

    pub fn skip_ws(&mut self) {
        while self.pos < self.s.len() && is_ws(self.s[self.pos]) {
            self.pos += 1;
        }
    }

    /// `e()`：跳空白，有逗号就吃掉逗号再跳空白。
    pub fn skip_comma_ws(&mut self) -> bool {
        self.skip_ws();
        if self.pos >= self.s.len() || self.s[self.pos] != b',' {
            return false;
        }
        self.pos += 1;
        self.skip_ws();
        true
    }

    /// `f()`
    pub fn next_float(&mut self) -> f32 {
        let (v, end) = parse_number(self.s, self.pos, self.s.len());
        if !v.is_nan() {
            self.pos = end;
        }
        v
    }

    /// `g()`：先 `e()` 再读数。
    pub fn comma_float(&mut self) -> f32 {
        self.skip_comma_ws();
        self.next_float()
    }

    /// `a(float)`：前一个是 NaN 就不读。
    pub fn checked_float(&mut self, prev: f32) -> f32 {
        if prev.is_nan() {
            return f32::NAN;
        }
        self.skip_comma_ws();
        self.next_float()
    }

    /// `h()`：取下一个字符。
    pub fn next_char(&mut self) -> Option<u8> {
        if self.pos >= self.s.len() {
            return None;
        }
        let c = self.s[self.pos];
        self.pos += 1;
        Some(c)
    }

    /// `a(Object)` + `a()`：读弧线标志 `0`/`1`。
    pub fn checked_flag(&mut self, prev_present: bool) -> Option<bool> {
        if !prev_present {
            return None;
        }
        self.skip_comma_ws();
        if self.pos == self.s.len() {
            return None;
        }
        let c = self.s[self.pos];
        if c != b'0' && c != b'1' {
            return None;
        }
        self.pos += 1;
        Some(c == b'1')
    }

    /// `o()`：下一个字符是不是 ASCII 字母。
    pub fn has_letter(&self) -> bool {
        self.pos < self.s.len() && self.s[self.pos].is_ascii_alphabetic()
    }

    /// `a(char)`
    pub fn consume(&mut self, c: u8) -> bool {
        let ok = self.pos < self.s.len() && self.s[self.pos] == c;
        if ok {
            self.pos += 1;
        }
        ok
    }

    /// `j()`：前进一位，返回新位置的字符。
    fn advance(&mut self) -> Option<u8> {
        if self.pos == self.s.len() {
            return None;
        }
        self.pos += 1;
        self.s.get(self.pos).copied()
    }

    /// `l()`：读变换函数名，要求后面（可隔空白）是 `(`，吃掉 `(`。
    pub fn function_name(&mut self) -> Option<&'a str> {
        if self.empty() {
            return None;
        }
        let start = self.pos;
        let mut c = Some(self.s[self.pos]);
        while matches!(c, Some(ch) if ch.is_ascii_alphabetic()) {
            c = self.advance();
        }
        let name_end = self.pos;
        while matches!(c, Some(ch) if is_ws(ch)) {
            c = self.advance();
        }
        if c == Some(b'(') {
            self.pos += 1;
            std::str::from_utf8(&self.s[start..name_end]).ok()
        } else {
            self.pos = start;
            None
        }
    }
}

/// 长度 + 单位。单位：`None` 表示 px（用户单位）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Length {
    pub value: f32,
    pub unit: Unit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Px,
    Em,
    Ex,
    In,
    Cm,
    Mm,
    Pt,
    Pc,
    Percent,
}

impl Length {
    /// 值 × 单位系数。
    pub fn to_user(&self, dpi: f32) -> f32 {
        self.value * unit_factor(self.unit, dpi)
    }
}

/// px/em/ex/% 都是 1。
pub fn unit_factor(u: Unit, dpi: f32) -> f32 {
    match u {
        Unit::In => dpi,
        Unit::Cm => dpi / 2.54,
        Unit::Mm => dpi / 25.4,
        Unit::Pt => dpi / 72.0,
        Unit::Pc => dpi / 6.0,
        _ => 1.0,
    }
}

/// 解析长度。空串、未知单位、数字无效都是错误。
pub fn parse_length(s: &str) -> Result<Length, String> {
    let b = s.as_bytes();
    if b.is_empty() {
        return Err("Invalid length value (empty string)".into());
    }
    let mut end = b.len();
    let mut unit = Unit::Px;
    let chars: Vec<char> = s.chars().collect();
    let last = chars[chars.len() - 1];
    if last == '%' {
        end -= 1;
        unit = Unit::Percent;
    } else if chars.len() > 2 && last.is_alphabetic() && chars[chars.len() - 2].is_alphabetic() {
        let tail: String = chars[chars.len() - 2..].iter().collect();
        end -= tail.len();
        unit = match tail.to_ascii_lowercase().as_str() {
            "px" => Unit::Px,
            "em" => Unit::Em,
            "ex" => Unit::Ex,
            "in" => Unit::In,
            "cm" => Unit::Cm,
            "mm" => Unit::Mm,
            "pt" => Unit::Pt,
            "pc" => Unit::Pc,
            _ => return Err(format!("Invalid length unit specifier: {s}")),
        };
    }
    let (v, _) = parse_number(b, 0, end);
    if v.is_nan() {
        return Err(format!("Invalid float value: {s}"));
    }
    Ok(Length { value: v, unit })
}

/// 普通浮点数。
pub fn parse_float(s: &str) -> Result<f32, String> {
    if s.is_empty() {
        return Err("Invalid float value (empty string)".into());
    }
    let (v, _) = parse_number(s.as_bytes(), 0, s.len());
    if v.is_nan() {
        Err(format!("Invalid float value: {s}"))
    } else {
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> f32 {
        parse_number(s.as_bytes(), 0, s.len()).0
    }

    #[test]
    fn numbers() {
        assert_eq!(p("0.005"), 5.0f32 * 0.001f32);
        assert_eq!(p("123.45"), 12345.0f32 * 0.01f32);
        assert_eq!(p("100"), 100.0);
        assert_eq!(p("-1.5e2"), -150.0);
        assert_eq!(p("10.0"), 10.0);
        assert!(p(".").is_nan());
        assert!(p("abc").is_nan());
        assert_eq!(parse_number(b"5em", 0, 3), (5.0, 1));
        assert_eq!(parse_number(b"1-2", 0, 3), (1.0, 1));
    }

    #[test]
    fn lengths() {
        assert_eq!(parse_length("200mm").unwrap(), Length { value: 200.0, unit: Unit::Mm });
        assert_eq!(parse_length("50%").unwrap().unit, Unit::Percent);
        assert_eq!(parse_length("12").unwrap().unit, Unit::Px);
        assert!(parse_length("12qq").is_err());
    }
}
