//! 兼容 G-code / 串口指令数值格式的小工具：浮点数最短十进制表示、四舍五入与字符串切分。
//!
//! 固件指令中的浮点数统一输出带小数点的十进制（如 `5.0`、`1.0E7`），因此拼指令时走 [`java_float`]。

/// 浮点数最短十进制表示（兼容 IEEE-754 单精度格式规则）。
///
/// 规则：
/// - `NaN`、`Infinity`、`-Infinity`；`0.0`、`-0.0`；
/// - `10^-3 <= |v| < 10^7` 用普通小数写法，小数点后至少一位（`5.0`、`0.001`、`9999999.0`）；
/// - 否则用 `d.dddE±n`（`1.0E7`、`1.0E-4`），指数没有 `+` 号。
///
/// 数字串取 Rust `{:e}` 的最短往返表示，对正规浮点数和 标准 结果相同。
/// 已知差异：极小的非正规数，
/// 指令里不会出现。
pub fn java_float(v: f32) -> String {
    if v.is_nan() {
        return "NaN".to_string();
    }
    if v.is_infinite() {
        return if v > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    if v == 0.0 {
        return if v.is_sign_negative() { "-0.0" } else { "0.0" }.to_string();
    }
    let sci = format!("{:e}", v.abs()); // 例如 "1.2345e3"、"5e0"、"1e-4"
    let (mant, exp) = sci.split_once('e').expect("{:e} 总带 e");
    let exp: i32 = exp.parse().expect("指数是整数");
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    let mut out = String::new();
    if v < 0.0 {
        out.push('-');
    }
    if (-3..7).contains(&exp) {
        if exp >= 0 {
            let int_len = exp as usize + 1;
            if digits.len() <= int_len {
                out.push_str(&digits);
                out.extend(std::iter::repeat_n('0', int_len - digits.len()));
                out.push_str(".0");
            } else {
                out.push_str(&digits[..int_len]);
                out.push('.');
                out.push_str(&digits[int_len..]);
            }
        } else {
            out.push_str("0.");
            out.extend(std::iter::repeat_n('0', (-exp - 1) as usize));
            out.push_str(&digits);
        }
    } else {
        out.push_str(&digits[..1]);
        out.push('.');
        if digits.len() > 1 {
            out.push_str(&digits[1..]);
        } else {
            out.push('0');
        }
        out.push('E');
        out.push_str(&exp.to_string());
    }
    out
}

/// `floor(v + 0.5)`，NaN → 0，超出 int 范围时饱和。
pub fn java_round(v: f32) -> i32 {
    if v.is_nan() {
        return 0;
    }
    // f32 → f64 再加 0.5 是精确的，不会出现 0.49999997 那种进位错误。
    let r = (v as f64 + 0.5).floor();
    r as i32 // `as` 对越界值饱和，和 标准 一致
}

/// （分隔符是普通字符时）：去掉末尾的空串；
/// 一次都没匹配上时返回原串本身（所以 `"".split(",")` 是 `[""]`）。
pub fn java_split<'a>(s: &'a str, sep: &str) -> Vec<&'a str> {
    if !s.contains(sep) {
        return vec![s];
    }
    let mut parts: Vec<&str> = s.split(sep).collect();
    while parts.last() == Some(&"") {
        parts.pop();
    }
    parts
}

/// （UTF-16 码元个数）。指令都是 ASCII 时等于字节数。
pub fn java_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// 可带一个 `+`/`-` 号，不许空白，越界算失败。
pub fn java_parse_int(s: &str) -> Option<i32> {
    if s.is_empty() || s.chars().any(|c| c.is_whitespace()) {
        return None;
    }
    s.parse::<i32>().ok()
}

/// 常见子集：去掉首尾空白后按十进制解析
/// 。
pub fn java_parse_float(s: &str) -> Option<f32> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    let t = t
        .strip_suffix(['f', 'F', 'd', 'D'])
        .unwrap_or(t);
    // Rust 接受 "inf"/"nan"/"infinity"，标准 只认 "Infinity"/"NaN"
    let body = t.trim_start_matches(['+', '-']);
    if body.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) && body != "Infinity" && body != "NaN" {
        return None;
    }
    t.parse::<f32>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float_like_java() {
        let cases: &[(f32, &str)] = &[
            (5.0, "5.0"),
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (2.0, "2.0"),
            (-1.0, "-1.0"),
            (0.1, "0.1"),
            (0.2, "0.2"),
            (1.1, "1.1"),
            (12.5, "12.5"),
            (123.456, "123.456"),
            (10000.0, "10000.0"),
            (1000.0, "1000.0"),
            (0.001, "0.001"),
            (0.0001, "1.0E-4"),
            (0.00012, "1.2E-4"),
            (9_999_999.0, "9999999.0"),
            (10_000_000.0, "1.0E7"),
            (12_345_678.0, "1.2345678E7"),
            (1.0e10, "1.0E10"),
            (3.4028235e38, "3.4028235E38"),
            (0.3, "0.3"),
            (1.0 / 3.0, "0.33333334"),
            (100.0, "100.0"),
            (-12.75, "-12.75"),
            (f32::NAN, "NaN"),
            (f32::INFINITY, "Infinity"),
            (f32::NEG_INFINITY, "-Infinity"),
        ];
        for (v, want) in cases {
            assert_eq!(java_float(*v), *want, "{v:?}");
        }
        // 0.1f + 0.2f 在 float 里正好是离 0.3 最近的那个数
        assert_eq!(java_float(0.1f32 + 0.2f32), "0.3");
    }

    #[test]
    fn round_like_java() {
        assert_eq!(java_round(0.5), 1);
        assert_eq!(java_round(-0.5), 0);
        assert_eq!(java_round(-0.51), -1);
        assert_eq!(java_round(2.4999998), 2);
        assert_eq!(java_round(0.49999997), 0);
        assert_eq!(java_round(f32::NAN), 0);
        assert_eq!(java_round(f32::INFINITY), i32::MAX);
        assert_eq!(java_round(-1e20), i32::MIN);
    }

    #[test]
    fn split_like_java() {
        assert_eq!(java_split("XM,1,2,3", ","), vec!["XM", "1", "2", "3"]);
        assert_eq!(java_split("SP", ","), vec!["SP"]);
        assert_eq!(java_split("", ","), vec![""]);
        assert_eq!(java_split("SP,1,,", ","), vec!["SP", "1"]);
        assert_eq!(java_split(",a", ","), vec!["", "a"]);
        assert!(java_split(",,", ",").is_empty());
    }

    #[test]
    fn parse_like_java() {
        assert_eq!(java_parse_int("+5"), Some(5));
        assert_eq!(java_parse_int("-3"), Some(-3));
        assert_eq!(java_parse_int(" 3"), None);
        assert_eq!(java_parse_int("99999999999"), None);
        assert_eq!(java_parse_float("1.1"), Some(1.1));
        assert_eq!(java_parse_float(" 250.000 "), Some(250.0));
        assert_eq!(java_parse_float("."), None);
        assert_eq!(java_parse_float("inf"), None);
        assert_eq!(java_parse_float(""), None);
    }
}
