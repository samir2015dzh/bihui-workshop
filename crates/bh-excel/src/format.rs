//! 数值单元格转文字，逐条（以及它用到的 POI `DateUtil`、`NumberToTextConverter`，
//! JDK 的 `DecimalFormat`、`SimpleDateFormat`、`Float.toString`）。
//!
//! 只实现 标准 那段代码实际会走到的部分：
//! - 「常规」格式：取单元格的文字形式（XSSF 是 `<v>` 原文，HSSF 是 `NumberToTextConverter`），转 float，整数就输出整数，
//!   否则 `Float.toString`；`\+0;\-0;0` 这种带正负号的格式同样处理。
//! - 几种写死的日期格式，以及按格式串改写成 `SimpleDateFormat` 的通用日期格式。
//! - `0\+0.00`、`#\+#.#` 这类带加号的格式，`#\ ?/?` 分数，以及能抽出 `[$ ￥#,]*0[.0]*%*` 的格式（`DecimalFormat`）。
//! - 其余回落成单元格的文字形式。

use std::sync::OnceLock;

use regex::Regex;

use crate::model::{Cell, Kind, Value};

// ---------------------------------------------------------------- 精确十进制（用于 DecimalFormat 和 15 位有效数字）

/// 很小的无符号大整数（小端 u32 块）。
#[derive(Clone)]
struct Big(Vec<u32>);

impl Big {
    fn from_u64(v: u64) -> Big {
        let mut b = Big(vec![v as u32, (v >> 32) as u32]);
        b.trim();
        b
    }

    fn trim(&mut self) {
        while self.0.last() == Some(&0) {
            self.0.pop();
        }
    }

    fn is_zero(&self) -> bool {
        self.0.is_empty()
    }

    fn mul_small(&mut self, m: u32) {
        let mut carry = 0u64;
        for x in &mut self.0 {
            let v = *x as u64 * m as u64 + carry;
            *x = v as u32;
            carry = v >> 32;
        }
        if carry > 0 {
            self.0.push(carry as u32);
        }
    }

    fn shl(&mut self, bits: u32) {
        let words = (bits / 32) as usize;
        let rem = bits % 32;
        if rem > 0 {
            let mut carry = 0u32;
            for x in &mut self.0 {
                let v = ((*x as u64) << rem) | carry as u64;
                *x = v as u32;
                carry = (v >> 32) as u32;
            }
            if carry > 0 {
                self.0.push(carry);
            }
        }
        if words > 0 {
            let mut v = vec![0u32; words];
            v.extend_from_slice(&self.0);
            self.0 = v;
        }
        self.trim();
    }

    /// 除以 small，返回余数。
    fn div_small(&mut self, d: u32) -> u32 {
        let mut rem = 0u64;
        for x in self.0.iter_mut().rev() {
            let v = (rem << 32) | *x as u64;
            *x = (v / d as u64) as u32;
            rem = v % d as u64;
        }
        self.trim();
        rem as u32
    }

    fn to_decimal(&self) -> String {
        if self.is_zero() {
            return "0".into();
        }
        let mut b = self.clone();
        let mut chunks = Vec::new();
        while !b.is_zero() {
            chunks.push(b.div_small(1_000_000_000));
        }
        let mut s = chunks.last().unwrap().to_string();
        for c in chunks.iter().rev().skip(1) {
            s.push_str(&format!("{c:09}"));
        }
        s
    }
}

/// |x| 的精确十进制展开：(整数部分, 小数部分)。x 必须是有限数。
fn exact_decimal(x: f64) -> (String, String) {
    let bits = x.abs().to_bits();
    let exp = ((bits >> 52) & 0x7ff) as i32;
    let frac = bits & ((1u64 << 52) - 1);
    let (mant, e) = if exp == 0 { (frac, -1074) } else { (frac | (1u64 << 52), exp - 1075) };
    if mant == 0 {
        return ("0".into(), String::new());
    }
    if e >= 0 {
        let mut b = Big::from_u64(mant);
        b.shl(e as u32);
        return (b.to_decimal(), String::new());
    }
    let k = (-e) as u32;
    let int = if k >= 64 { 0 } else { mant >> k };
    let fbits = if k >= 64 { mant } else { mant & ((1u64 << k) - 1) };
    // fbits / 2^k = fbits * 5^k / 10^k
    let mut f = Big::from_u64(fbits);
    for _ in 0..k {
        f.mul_small(5);
    }
    let mut fs = f.to_decimal();
    if fs == "0" {
        fs.clear();
    } else {
        fs = format!("{}{}", "0".repeat(k as usize - fs.len()), fs);
    }
    while fs.ends_with('0') {
        fs.pop();
    }
    (int.to_string(), fs)
}

/// 十进制数字串加一（进位可能变长）。
fn inc_digits(s: &str) -> String {
    let mut v: Vec<u8> = s.bytes().collect();
    let mut i = v.len();
    loop {
        if i == 0 {
            v.insert(0, b'1');
            break;
        }
        i -= 1;
        if v[i] == b'9' {
            v[i] = b'0';
        } else {
            v[i] += 1;
            break;
        }
    }
    String::from_utf8(v).unwrap()
}

/// 把 (整数, 小数) 舍到 `keep` 位小数。`half_even` 为真用 HALF_EVEN，否则 HALF_UP。返回 (整数, 正好 keep 位的小数)。
fn round_frac(int: &str, frac: &str, keep: usize, half_even: bool) -> (String, String) {
    if frac.len() <= keep {
        return (int.to_string(), format!("{frac:0<keep$}"));
    }
    let kept = &frac[..keep];
    let rest = &frac[keep..];
    let first = rest.as_bytes()[0];
    let up = if first > b'5' {
        true
    } else if first < b'5' {
        false
    } else if rest[1..].bytes().any(|b| b != b'0') {
        true
    } else if half_even {
        let last = if keep > 0 { kept.as_bytes()[keep - 1] } else { *int.as_bytes().last().unwrap() };
        (last - b'0') % 2 == 1
    } else {
        true
    };
    if !up {
        return (int.to_string(), kept.to_string());
    }
    let joined = inc_digits(&format!("{int}{kept}"));
    let split = joined.len() - keep;
    (joined[..split].to_string(), joined[split..].to_string())
}

// ---------------------------------------------------------------- 标准数字转字符串

/// （JDK 19 起是最短往返表示）。
pub fn java_float(v: f32) -> String {
    if v.is_nan() {
        return "NaN".into();
    }
    if v.is_infinite() {
        return if v > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    if v == 0.0 {
        return if v.is_sign_negative() { "-0.0".into() } else { "0.0".into() };
    }
    let sci = format!("{:e}", v); // 最短数字，形如 -1.2345e-5
    let (mant, exp) = sci.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    let neg = mant.starts_with('-');
    let digits: String = mant.chars().filter(|c| c.is_ascii_digit()).collect();
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    if (-3..7).contains(&exp) {
        if exp >= 0 {
            let e = exp as usize;
            let int_part = if digits.len() > e { &digits[..=e] } else { &digits[..] };
            let pad = if digits.len() > e { 0 } else { e + 1 - digits.len() };
            out.push_str(int_part);
            out.push_str(&"0".repeat(pad));
            out.push('.');
            let fr = if digits.len() > e + 1 { &digits[e + 1..] } else { "0" };
            out.push_str(fr);
        } else {
            out.push_str("0.");
            out.push_str(&"0".repeat((-exp - 1) as usize));
            out.push_str(&digits);
        }
    } else {
        out.push_str(&digits[..1]);
        out.push('.');
        out.push_str(if digits.len() > 1 { &digits[1..] } else { "0" });
        out.push('E');
        out.push_str(&exp.to_string());
    }
    out
}

/// POI `NumberToTextConverter.toText`：15 位有效数字（四舍五入），去尾零，太长或指数大于 19 用科学计数法。
pub fn number_to_text(v: f64) -> String {
    if v == 0.0 {
        return if v.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    if !v.is_finite() {
        return "0".into();
    }
    let neg = v < 0.0;
    let (int, frac) = exact_decimal(v);
    // 定出第一个非零数字的位置（十进制指数）
    let (digits_all, dec_exp): (String, i32) = if int != "0" {
        (format!("{int}{frac}"), int.len() as i32 - 1)
    } else {
        let lead = frac.bytes().take_while(|&b| b == b'0').count();
        (frac[lead..].to_string(), -(lead as i32) - 1)
    };
    // 15 位有效数字，四舍五入
    let (mut sig, mut e) = if digits_all.len() <= 15 {
        (format!("{digits_all:0<15}"), dec_exp)
    } else {
        let (a, _) = round_frac(&digits_all[..15], &digits_all[15..], 0, false);
        if a.len() > 15 {
            (a[..15].to_string(), dec_exp + 1)
        } else {
            (a, dec_exp)
        }
    };
    if sig.len() > 15 {
        sig.truncate(15);
        e += 1;
    }
    let count = sig.trim_end_matches('0').len().max(1);
    let mut sb = String::new();
    if neg {
        sb.push('-');
    }
    let exp_str = |v: i32| if v < 10 { format!("0{v}") } else { v.to_string() };
    if e < 0 {
        let lead = (-e - 1) as usize;
        if 2 + lead + count > 20 {
            sb.push_str(&sig[..1]);
            if count > 1 {
                sb.push('.');
                sb.push_str(&sig[1..count]);
            }
            sb.push_str("E-");
            sb.push_str(&exp_str(-e));
        } else {
            sb.push_str("0.");
            sb.push_str(&"0".repeat(lead));
            sb.push_str(&sig[..count]);
        }
    } else if e > 19 {
        sb.push_str(&sig[..1]);
        if count > 1 {
            sb.push('.');
            sb.push_str(&sig[1..count]);
        }
        sb.push_str("E+");
        sb.push_str(&exp_str(e));
    } else {
        let e = e as usize;
        let nfrac = count as i64 - e as i64 - 1;
        if nfrac > 0 {
            sb.push_str(&sig[..=e]);
            sb.push('.');
            sb.push_str(&sig[e + 1..count]);
        } else {
            sb.push_str(&sig[..count]);
            sb.push_str(&"0".repeat((-nfrac) as usize));
        }
    }
    sb
}

/// （去首尾空白；认不出返回 None，对应 NumberFormatException）。
fn parse_float(s: &str) -> Option<f32> {
    let t = s.trim_matches(|c: char| c <= ' ');
    let t = t.strip_suffix(['f', 'F', 'd', 'D']).unwrap_or(t);
    t.parse::<f32>().ok().filter(|_| !t.is_empty() && !t.eq_ignore_ascii_case("inf") && !t.eq_ignore_ascii_case("infinity") || t == "Infinity")
}

/// floor(x + 0.5)（.5 一律往正方向），超出范围饱和。之后 `(int)` 强转按位截断，调用处用 `as i32`。
fn java_round_long(x: f64) -> i64 {
    if x.is_nan() {
        return 0;
    }
    let r = x.round();
    if x < 0.0 && r - x == -0.5 { (r + 1.0) as i64 } else { r as i64 }
}

/// 整数就输出整数，否则 `Float.toString`。
fn int_or_float(v: f32) -> String {
    let i = v as i32;
    if i as f32 == v {
        i.to_string()
    } else {
        java_float(v)
    }
}

// ---------------------------------------------------------------- DecimalFormat

/// |x| 的最短往返十进制展开 (整数, 小数)（JDK DecimalFormat 用的是 `FloatingDecimal` 给的这些数字，不是精确值）。
fn shortest_decimal(x: f64) -> (String, String) {
    if !x.is_finite() {
        return ("0".into(), String::new());
    }
    let sci = format!("{:e}", x.abs());
    let Some((mant, exp_str)) = sci.split_once('e') else {
        return ("0".into(), String::new());
    };
    let Ok(exp) = exp_str.parse::<i64>() else {
        return ("0".into(), String::new());
    };
    let digits: String = mant.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.bytes().all(|b| b == b'0') {
        return ("0".into(), String::new());
    }
    let point = exp + 1; // 小数点在第 point 个数字之后
    let (int, frac) = if point <= 0 {
        ("0".to_string(), format!("{}{digits}", "0".repeat((-point) as usize)))
    } else if point as usize >= digits.len() {
        (format!("{digits}{}", "0".repeat(point as usize - digits.len())), String::new())
    } else {
        (digits[..point as usize].to_string(), digits[point as usize..].to_string())
    };
    (int, frac.trim_end_matches('0').to_string())
}

/// 比较两个非负十进制数 (整数, 小数)。
fn cmp_decimal(a: &(String, String), b: &(String, String)) -> std::cmp::Ordering {
    let ai = a.0.trim_start_matches('0');
    let bi = b.0.trim_start_matches('0');
    ai.len().cmp(&bi.len()).then_with(|| ai.cmp(bi)).then_with(|| {
        let n = a.1.len().max(b.1.len());
        format!("{:0<n$}", a.1).cmp(&format!("{:0<n$}", b.1))
    })
}

/// JDK `DigitList.set(double, maximumFractionDigits)` + HALF_EVEN：数字取最短表示，正好卡在 5 上时按精确值判断
/// （精确值比最短表示小就舍、大就入、相等才看奇偶）。返回 (整数, 正好 keep 位小数)。
fn java_digits_round(x: f64, keep: usize) -> (String, String) {
    let short = shortest_decimal(x);
    let (int, frac) = (&short.0, &short.1);
    if frac.len() <= keep {
        return (int.clone(), format!("{frac:0<keep$}"));
    }
    let kept = &frac[..keep];
    let rest = &frac[keep..];
    let up = match rest.as_bytes()[0] {
        b'6'..=b'9' => true,
        b'0'..=b'4' => false,
        _ if rest.len() > 1 => true,
        _ => match cmp_decimal(&exact_decimal(x), &short) {
            std::cmp::Ordering::Less => false,
            std::cmp::Ordering::Greater => true,
            std::cmp::Ordering::Equal => {
                let last = if keep > 0 { kept.as_bytes()[keep - 1] } else { *int.as_bytes().last().unwrap() };
                (last - b'0') % 2 == 1
            }
        },
    };
    if !up {
        return (int.clone(), kept.to_string());
    }
    let joined = inc_digits(&format!("{int}{kept}"));
    let split = joined.len() - keep;
    (joined[..split].to_string(), joined[split..].to_string())
}

/// 常用子集：前缀 / 数字部分（`0 # , .`）/ 后缀（可含 `%`），
/// HALF_EVEN 按 double 的精确值舍入，负数（含舍成 0 的负数）带 `-`。不认识的格式返回 None。
pub fn decimal_format(pattern: &str, v: f64) -> Option<String> {
    let chars: Vec<char> = pattern.chars().collect();
    let is_num = |c: char| matches!(c, '0' | '#' | ',' | '.');
    let start = chars.iter().position(|&c| is_num(c))?;
    let end = chars.iter().rposition(|&c| is_num(c))? + 1;
    let prefix: String = chars[..start].iter().collect();
    let suffix: String = chars[end..].iter().collect();
    let body: String = chars[start..end].iter().collect();
    if prefix.contains(['\'', ';']) || suffix.contains(['\'', ';']) || body.contains(['\'', ';']) {
        return None;
    }
    let (ip, fp) = match body.split_once('.') {
        Some((a, b)) => (a.to_string(), b.to_string()),
        None => (body.clone(), String::new()),
    };
    if fp.contains([',', '.']) {
        return None;
    }
    let grouping = ip.rfind(',').map(|p| ip[p + 1..].chars().filter(|c| matches!(c, '0' | '#')).count()).filter(|&g| g > 0);
    // 最少/最多位数：照 JDK DecimalFormat.applyPattern 的算法（没有 0 的 "#.#" 会强制一位整数）
    let digits: Vec<char> = body.chars().filter(|c| matches!(c, '0' | '#')).collect();
    let mut left = digits.iter().take_while(|&&c| c == '#').count() as i32;
    let mut zeros = digits.iter().filter(|&&c| c == '0').count() as i32;
    let mut right = digits.len() as i32 - left - zeros;
    let decimal_pos = body.find('.').map(|p| body[..p].chars().filter(|c| matches!(c, '0' | '#')).count() as i32);
    if let Some(dp) = decimal_pos {
        if zeros == 0 && left > 0 {
            let n = dp.max(1);
            right = left - n;
            left = n - 1;
            zeros = 1;
        }
    }
    let total = left + zeros + right;
    let min_int = (decimal_pos.unwrap_or(total) - left).max(0) as usize;
    let max_frac = decimal_pos.map_or(0, |dp| total - dp).max(0) as usize;
    let min_frac = decimal_pos.map_or(0, |dp| left + zeros - dp).max(0) as usize;
    let percent = suffix.contains('%') || prefix.contains('%');
    let neg = v < 0.0 || (v == 0.0 && v.is_sign_negative());
    let mut x = v;
    if x.is_finite() && percent {
        x *= 100.0;
    }
    if !x.is_finite() {
        return Some(if x.is_nan() {
            "\u{FFFD}".into()
        } else {
            format!("{}{prefix}∞{suffix}", if neg { "-" } else { "" })
        });
    }
    let (mut int, frac) = java_digits_round(x, max_frac);
    let frac = {
        let mut f = frac;
        while f.len() > min_frac && f.ends_with('0') {
            f.pop();
        }
        f
    };
    if int == "0" {
        int.clear();
    }
    let int = if int.len() < min_int { format!("{}{int}", "0".repeat(min_int - int.len())) } else { int };
    let int = match grouping {
        Some(g) if !int.is_empty() => {
            let b = int.as_bytes();
            let mut s = String::new();
            for (i, &c) in b.iter().enumerate() {
                if i > 0 && (b.len() - i) % g == 0 {
                    s.push(',');
                }
                s.push(c as char);
            }
            s
        }
        _ => int,
    };
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    out.push_str(&prefix);
    out.push_str(&int);
    if !frac.is_empty() {
        out.push('.');
        out.push_str(&frac);
    } else if int.is_empty() {
        out.push('0');
    }
    out.push_str(&suffix);
    Some(out)
}

// ---------------------------------------------------------------- 日期

/// (年, 月, 日, 时, 分, 秒, 毫秒, 星期[0=周日])。
pub type DateParts = (i64, u32, u32, u32, u32, u32, u32, u32);

/// Excel 序列号 → [`DateParts`]，同 POI `DateUtil.getJavaCalendar`（不按秒取整）。
pub fn excel_date(date: f64, date1904: bool) -> Option<DateParts> {
    if date.is_nan() || date <= -4.9e-324 {
        return None;
    }
    // 标准 int 语义：(int) 转换饱和，加法回绕
    let whole = date.floor() as i32;
    let ms_in_day = ((date - whole as f64) * 8.64e7 + 0.5) as i32 as i64;
    let (start, adjust) = if date1904 { (1904, 1) } else if whole < 61 { (1900, 0) } else { (1900, -1) };
    // calendar.set(start, 1 月, whole + adjust)：第 d 天 = start 年 1 月 1 日之后 d-1 天
    let day0 = days_from_civil(start, 1, 1) + whole.wrapping_add(adjust) as i64 - 1;
    let total_ms = day0 * 86_400_000 + ms_in_day;
    let days = total_ms.div_euclid(86_400_000);
    let ms = total_ms.rem_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    let wd = (days + 4).rem_euclid(7) as u32; // 1970-01-01 是周四
    Some((y, m, d, (ms / 3_600_000) as u32, (ms / 60_000 % 60) as u32, (ms / 1000 % 60) as u32, (ms % 1000) as u32, wd))
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// （默认区域 zh_CN）的常用子集。
/// 不认识的字母返回 None。
pub fn simple_date_format(pattern: &str, t: DateParts) -> Option<String> {
    let (y, mo, d, h, mi, s, ms, wd) = t;
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    let pad = |v: i64, n: usize| format!("{v:0n$}");
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            // 引号里的原样输出；'' 是一个引号
            if chars.get(i + 1) == Some(&'\'') {
                out.push('\'');
                i += 2;
                continue;
            }
            i += 1;
            while i < chars.len() {
                if chars[i] == '\'' {
                    if chars.get(i + 1) == Some(&'\'') {
                        out.push('\'');
                        i += 2;
                        continue;
                    }
                    break;
                }
                out.push(chars[i]);
                i += 1;
            }
            i += 1;
            continue;
        }
        if !c.is_ascii_alphabetic() {
            out.push(c);
            i += 1;
            continue;
        }
        let mut n = 1;
        while chars.get(i + n) == Some(&c) {
            n += 1;
        }
        i += n;
        let week = ["日", "一", "二", "三", "四", "五", "六"][wd as usize];
        match c {
            'y' => out.push_str(&if n == 2 { pad(y.rem_euclid(100), 2) } else { pad(y, n) }),
            'M' | 'L' => {
                if n >= 4 {
                    out.push_str(["一月", "二月", "三月", "四月", "五月", "六月", "七月", "八月", "九月", "十月", "十一月", "十二月"][mo as usize - 1]);
                } else if n == 3 {
                    out.push_str(&format!("{mo}月"));
                } else {
                    out.push_str(&pad(mo as i64, n));
                }
            }
            'd' => out.push_str(&pad(d as i64, n)),
            'H' => out.push_str(&pad(h as i64, n)),
            'k' => out.push_str(&pad(if h == 0 { 24 } else { h } as i64, n)),
            'K' => out.push_str(&pad((h % 12) as i64, n)),
            'h' => out.push_str(&pad(if h % 12 == 0 { 12 } else { h % 12 } as i64, n)),
            'm' => out.push_str(&pad(mi as i64, n)),
            's' => out.push_str(&pad(s as i64, n)),
            'S' => out.push_str(&pad(ms as i64, n)),
            'a' => out.push_str(if h < 12 { "上午" } else { "下午" }),
            'E' => out.push_str(&if n >= 4 { format!("星期{week}") } else { format!("周{week}") }),
            'G' => out.push_str("公元"),
            'u' => out.push_str(&pad(if wd == 0 { 7 } else { wd } as i64, n)),
            'D' => {
                let doy = days_from_civil(y, mo, d) - days_from_civil(y, 1, 1) + 1;
                out.push_str(&pad(doy, n));
            }
            'z' => out.push_str("CST"),
            'Z' => out.push_str("+0800"),
            'X' => out.push_str("+08"),
            _ => return None,
        }
    }
    Some(out)
}

/// （SimpleDateFormat 抛异常时的兜底）：`EEE MMM dd HH:mm:ss zzz yyyy`，英文，时区按中国标准时间。
fn date_to_string(t: DateParts) -> String {
    let (y, mo, d, h, mi, s, _, wd) = t;
    let w = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][wd as usize];
    let m = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"][mo as usize - 1];
    format!("{w} {m} {d:02} {h:02}:{mi:02}:{s:02} CST {y}")
}

fn re(s: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    s.get_or_init(|| Regex::new(pat).unwrap())
}

/// POI `DateUtil.isADateFormat(int, String)`。
pub fn is_a_date_format(index: i16, fmt: &str) -> bool {
    if matches!(index, 14..=22 | 45..=47) {
        return true;
    }
    if fmt.is_empty() {
        return false;
    }
    let cs: Vec<char> = fmt.chars().collect();
    let mut sb = String::new();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        if i < cs.len() - 1 {
            let nc = cs[i + 1];
            if c != '\\' {
                if c == ';' && nc == '@' {
                    i += 1;
                } else {
                    sb.push(c);
                }
            } else if !matches!(nc, ' ' | ',' | '-' | '.' | '\\') {
                sb.push(c);
            }
        } else {
            sb.push(c);
        }
        i += 1;
    }
    static P1: OnceLock<Regex> = OnceLock::new();
    static P2: OnceLock<Regex> = OnceLock::new();
    static P3A: OnceLock<Regex> = OnceLock::new();
    static P3B: OnceLock<Regex> = OnceLock::new();
    static P4: OnceLock<Regex> = OnceLock::new();
    static P5: OnceLock<Regex> = OnceLock::new();
    if re(&P4, r"^\[([hH]+|[mM]+|[sS]+)\]$").is_match(&sb) {
        return true;
    }
    let fs = re(&P5, r"^\[DBNum(1|2|3)\]").replace_all(&sb, "").into_owned();
    let fs = re(&P1, r"^\[\$\-.*?\]").replace_all(&fs, "").into_owned();
    let mut fs = re(&P2, r"^\[[a-zA-Z]+\]").replace_all(&fs, "").into_owned();
    if let Some(sep) = fs.find(';') {
        if sep > 0 && sep < fs.len() - 1 {
            fs.truncate(sep);
        }
    }
    if !re(&P3A, r"[yYmMdDhHsS]").is_match(&fs) {
        return false;
    }
    re(&P3B, r#"^[\[\]yYmMdDhHsS\-T/年月日,. :"\\]+0*[ampAMP/]*$"#).is_match(&fs)
}

/// 通用日期格式改写成 SimpleDateFormat。
fn generic_date(fmt: &str, t: DateParts) -> String {
    static BR: OnceLock<Regex> = OnceLock::new();
    let p = fmt.replace(";@", "");
    let p = re(&BR, r"\[.*?\]").replace_all(&p, "").into_owned();
    let p = p.replace('m', "M").replace('"', "").replace("AM/PM", "a").replace("上午/下午", "a");
    match simple_date_format(&p, t) {
        Some(s) => {
            if fmt.contains("上午/下午") {
                s.replace("PM", "下午").replace("AM", "上午")
            } else {
                s
            }
        }
        None => date_to_string(t),
    }
}

// ---------------------------------------------------------------- h.a(Cell)

/// 单元格的文字形式：POI `setCellType(STRING)` 后 `getStringCellValue()` 拿到的东西。
pub fn cell_text(kind: Kind, cell: &Cell) -> Option<String> {
    fn of(kind: Kind, v: &Value, raw: &Option<String>) -> Option<String> {
        match v {
            Value::Number(x) => Some(match (kind, raw) {
                (Kind::Xlsx, Some(r)) => r.clone(),
                _ => number_to_text(*x),
            }),
            Value::Text(s) => Some(s.clone()),
            Value::Bool(b) => Some(if *b { "TRUE" } else { "FALSE" }.into()),
            Value::Error(e) => Some(error_text(*e).into()),
            Value::Blank => Some(String::new()),
            Value::Formula { cached, .. } => of(kind, cached, raw),
        }
    }
    of(kind, &cell.value, &cell.num_text)
}

/// Excel 错误码的文字（POI `FormulaError.getString()`）。
pub fn error_text(code: u8) -> &'static str {
    match code {
        0x00 => "#NULL!",
        0x07 => "#DIV/0!",
        0x0F => "#VALUE!",
        0x17 => "#REF!",
        0x1D => "#NAME?",
        0x24 => "#NUM!",
        0x2A => "#N/A",
        _ => "#ERR!",
    }
}

/// 数值（或公式的数值缓存）。不是数值时 None（会抛异常）。
fn numeric(cell: &Cell) -> Option<f64> {
    match &cell.value {
        Value::Number(x) => Some(*x),
        Value::Blank => Some(0.0),
        Value::Formula { cached, .. } => match **cached {
            Value::Number(x) => Some(x),
            Value::Blank => Some(0.0),
            _ => None,
        },
        _ => None,
    }
}

#[allow(clippy::result_unit_err)]
/// 。返回 Err 表示 标准 这里会抛异常（导入器对公式单元格会改用富文本字符串兜底）。
pub fn format_cell(kind: Kind, date1904: bool, cell: &Cell) -> Result<String, ()> {
    let fmt = cell.style.format.as_str();
    let fidx = cell.style.format_index;
    if fmt.is_empty() {
        // 模型里空串 = POI getDataFormatString() 返回 null：标准 直接返回单元格文字
        return Ok(cell_text(kind, cell).unwrap_or_default());
    }
    if fmt.contains("General") || fmt == "\\+0;\\-0;0" {
        let s = cell_text(kind, cell).unwrap_or_default();
        let fmt2 = if fmt == "\\+0;\\-0;0" { fmt.replace('0', "General") } else { fmt.to_string() };
        // 找 ((\\\+)*(\\\-)*General)
        let mut last_group: Option<String> = None;
        let mut last_val = 0.0f32;
        let b: Vec<char> = fmt2.chars().collect();
        let mut i = 0;
        while i < b.len() {
            let mut j = i;
            while j + 1 < b.len() && b[j] == '\\' && b[j + 1] == '+' {
                j += 2;
            }
            while j + 1 < b.len() && b[j] == '\\' && b[j + 1] == '-' {
                j += 2;
            }
            let rest: String = b[j..].iter().collect();
            if rest.starts_with("General") {
                let group: String = b[i..j + 7].iter().collect();
                i = j + 7;
                if let Some(f) = parse_float(&s) {
                    if f == 0.0 {
                        return Ok("0".into());
                    }
                    last_val = f;
                    last_group = Some(group.clone());
                    if f > 0.0 {
                        let idx = group.find("General").unwrap();
                        let pfx: String = group[..idx].chars().next_back().into_iter().collect();
                        return Ok(format!("{pfx}{}", int_or_float(f)));
                    }
                }
                continue;
            }
            i += 1;
        }
        if let Some(g) = last_group {
            let idx = g.find("General").unwrap();
            let pfx: String = g[..idx].chars().next_back().into_iter().collect();
            return Ok(format!("{pfx}{}", int_or_float(last_val)));
        }
        // 小数点后连续 5 个 0 就截掉（中途遇到非数字就放弃）
        if let Some(dot) = s.find('.') {
            let mut zeros = 0;
            for ch in s[dot + 1..].chars() {
                match ch.to_digit(10) {
                    Some(0) => {
                        zeros += 1;
                        if zeros == 5 {
                            let rel = s[dot + 1..].find("00000").unwrap();
                            return Ok(s[..dot + 1 + rel].to_string());
                        }
                    }
                    Some(_) => zeros = 0,
                    None => break,
                }
            }
        }
        return Ok(s);
    }
    let x = numeric(cell).ok_or(())?;
    let date = || excel_date(x, date1904).ok_or(());
    if fmt == "reserved-0x1F" {
        return simple_date_format("yyyy年MM月dd日", date()?).ok_or(());
    }
    if fmt == "上午/下午h\"时\"mm\"分\";@" {
        return simple_date_format("ah时mm分", date()?).ok_or(());
    }
    if x > -4.9e-324 && is_a_date_format(fidx, fmt) {
        let t = date()?;
        let fixed = if fmt == "mm/dd/yy" {
            Some("MM-dd-yy")
        } else if fmt.contains("yyyy/mm/dd") || fmt == "m/d/yy" {
            Some("yyyy-MM-dd")
        } else if fmt == "h:mm:ss;@" {
            Some("H:mm:ss")
        } else if fmt == "h:mm;@" || fmt == "h:mm" {
            Some("H:mm")
        } else if fmt.contains("hh:mm") {
            Some("HH:mm")
        } else if fmt.contains("yyyy\\.m\\.d") {
            Some("yyyy.M.d")
        } else if fmt == "yyyy/m/d\\ h:mm;@" {
            Some("yyyy/m/d H:mm")
        } else {
            None
        };
        return Ok(match fixed {
            Some(p) => simple_date_format(p, t).unwrap_or_else(|| date_to_string(t)),
            None => generic_date(fmt, t),
        });
    }
    static PLUS0: OnceLock<Regex> = OnceLock::new();
    static PLUSH: OnceLock<Regex> = OnceLock::new();
    static FRAC: OnceLock<Regex> = OnceLock::new();
    static DEC: OnceLock<Regex> = OnceLock::new();
    if let Some(m) = re(&PLUS0, r"(.*?)(0+)\\\+([0.]+)").captures(fmt) {
        let p = format!("{}{},{}", &m[1], &m[2], &m[3]);
        if let Some(s) = decimal_format(&p, x) {
            if let Some(pos) = s.rfind(',') {
                let mut s2 = s.clone();
                s2.replace_range(pos..pos + 1, "+");
                return Ok(s2.replace(['\\', ','], ""));
            }
        }
    }
    if let Some(m) = re(&PLUSH, r"(.*?)(#+)\\\+(#+\.*#+)").captures(fmt) {
        if let Some(mut s) = decimal_format(&format!("{},{}", &m[2], &m[3]), x) {
            match s.rfind(',') {
                None => s = format!("+{s}"),
                Some(pos) => s.replace_range(pos..pos + 1, "+"),
            }
            return Ok(format!("{}{}", &m[1], s).replace('\\', "").replace(',', ""));
        }
    }
    if let Some(m) = re(&FRAC, r"#\\ [?]+/([0-9?]*)").captures(fmt) {
        if !x.is_finite() {
            return Ok(cell_text(kind, cell).unwrap_or_default());
        }
        let den = m[1].to_string();
        let whole = x as i32;
        let fpart = x - whole as f64;
        let mut out = String::new();
        if matches!(den.as_str(), "2" | "4" | "8" | "10" | "16" | "100") {
            let n: i32 = den.parse().unwrap();
            if whole > 0 {
                out.push_str(&format!("{whole} "));
            }
            let num = java_round_long(fpart * n as f64) as i32;
            if num == 0 && whole == 0 {
                out.push('0');
            } else {
                out.push_str(&format!("{num}/{den}"));
            }
        } else if matches!(den.as_str(), "?" | "??" | "???") {
            if whole > 0 {
                out.push_str(&format!("{whole} "));
            }
            let mut best = 1i32;
            let mut best_err = f64::MAX;
            let limit = 10f64.powi(den.len() as i32);
            let mut k = 1i32;
            while (k as f64) < limit {
                let e = k as f64 * fpart - ((k as f64 * fpart) as i32) as f64;
                if e < best_err {
                    best_err = e;
                    best = k;
                }
                k += 1;
            }
            let num = java_round_long(fpart * best as f64) as i32;
            if num == 0 && whole == 0 {
                out.push('0');
            } else {
                out.push_str(&format!("{num}/{best}"));
            }
        }
        return Ok(out);
    }
    let fmt2: String = fmt.chars().filter(|&c| c != '"' && c != '*').collect();
    if let Some(m) = re(&DEC, r"[$ ￥#,]*0[.0]*[%]*").find(&fmt2) {
        if let Some(s) = decimal_format(m.as_str(), x) {
            return Ok(s);
        }
    }
    Ok(cell_text(kind, cell).unwrap_or_default())
}

#[cfg(test)]
#[allow(clippy::approx_constant)]
mod tests {
    use super::*;

    #[test]
    fn java_float_like_java() {
        assert_eq!(java_float(3.1415927), "3.1415927");
        assert_eq!(java_float(1.0e10), "1.0E10");
        assert_eq!(java_float(1.0e-4), "1.0E-4");
        assert_eq!(java_float(20.5), "20.5");
        assert_eq!(java_float(0.001), "0.001");
        assert_eq!(java_float(1234567.0), "1234567.0");
        assert_eq!(java_float(12345678.0), "1.2345678E7");
    }

    #[test]
    fn number_to_text_like_poi() {
        assert_eq!(number_to_text(18.0), "18");
        assert_eq!(number_to_text(3.14159265), "3.14159265");
        assert_eq!(number_to_text(1e10), "10000000000");
        assert_eq!(number_to_text(1e-4), "0.0001");
        assert_eq!(number_to_text(1e19), "10000000000000000000");
        assert_eq!(number_to_text(1e20), "1E+20");
        assert_eq!(number_to_text(1.5e-25), "1.5E-25");
        assert_eq!(number_to_text(1.0 / 3.0), "0.333333333333333");
        assert_eq!(number_to_text(-7.0), "-7");
        assert_eq!(number_to_text(0.1 + 0.2), "0.3");
    }

    #[test]
    fn decimal_format_like_java() {
        assert_eq!(decimal_format("0.00%", 0.25).unwrap(), "25.00%");
        assert_eq!(decimal_format("#,##0.00", 1234567.891).unwrap(), "1,234,567.89");
        assert_eq!(decimal_format("0.0", 2.345).unwrap(), "2.3");
        assert_eq!(decimal_format("0", 7.6).unwrap(), "8");
        assert_eq!(decimal_format("0", 2.5).unwrap(), "2");
        assert_eq!(decimal_format("0", 3.5).unwrap(), "4");
        assert_eq!(decimal_format("0.00", 123.456).unwrap(), "123.46");
        assert_eq!(decimal_format("0", -0.4).unwrap(), "-0");
        assert_eq!(decimal_format("$#,##0", 1234.0).unwrap(), "$1,234");
    }

    #[test]
    fn dates_like_poi() {
        let t = excel_date(45000.0, false).unwrap();
        assert_eq!((t.0, t.1, t.2), (2023, 3, 15));
        assert_eq!(simple_date_format("yyyy年M月d日", t).unwrap(), "2023年3月15日");
        let t = excel_date(0.5, false).unwrap();
        assert_eq!(simple_date_format("H:mm", t).unwrap(), "12:00");
        let t = excel_date(60.0, false).unwrap(); // 1900-02-29 不存在，POI 给 1900-02-29→03-01？按 POI：wholeDays<61 不调整
        assert_eq!((t.0, t.1, t.2), (1900, 3, 1));
        assert!(is_a_date_format(14, "m/d/yy"));
        assert!(is_a_date_format(176, "yyyy年m月d日"));
        assert!(!is_a_date_format(10, "0.00%"));
        assert!(!is_a_date_format(2, "0.00"));
        assert!(excel_date(f64::NAN, false).is_none());
        assert!(excel_date(-1.0, false).is_none());
        assert_eq!(decimal_format("0.00%", 1.0e307).unwrap(), "∞%");
        assert!(decimal_format("0;-0", 5.0).is_none());
    }
}
