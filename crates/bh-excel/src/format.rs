//! 单元格转文字。原实现是（POI 加 JDK 的 `DecimalFormat`、`SimpleDateFormat`）；
//! 「常规」格式还按它的口径来，其余格式按 Excel 显示的写（[`crate::numfmt`]），和原实现不同的在对照测试里登记。
//!
//! - 「常规」格式：取单元格的文字形式（XSSF 是 `<v>` 原文，HSSF 是 `NumberToTextConverter`），15 位有效数字以内；
//!   `\+0;\-0;0` 这种带正负号的格式同样处理。
//! - `#\ ?/?` 分数在这里算。
//! - 日期、时间、小数、货币、科学计数……交给 [`crate::numfmt`]；它不管的回落成单元格的文字形式。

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

/// 原实现 `Double.parseDouble`（去首尾空白；认不出返回 None，对应 NumberFormatException）。
/// 原实现用 `Float.parseFloat`：f32 只有 7 位有效数字，9 位以上的整数（手机号、身份证前段、订单号）悄悄变了。
fn parse_double(s: &str) -> Option<f64> {
    let t = s.trim_matches(|c: char| c <= ' ');
    let t = t.strip_suffix(['f', 'F', 'd', 'D']).unwrap_or(t);
    t.parse::<f64>().ok().filter(|_| !t.is_empty() && !t.eq_ignore_ascii_case("inf") && !t.eq_ignore_ascii_case("infinity") || t == "Infinity")
}

/// floor(x + 0.5)（.5 一律往正方向），超出范围饱和。之后 `(int)` 强转按位截断，调用处用 `as i32`。
fn java_round_long(x: f64) -> i64 {
    if x.is_nan() {
        return 0;
    }
    let r = x.round();
    if x < 0.0 && r - x == -0.5 { (r + 1.0) as i64 } else { r as i64 }
}

/// 「常规」格式的数字：整数原样输出，否则按 Excel 的 15 位有效数字（和 [`number_to_text`] 一致）。
/// 原实现转成 f32 再 `Float.toString`：123456789 → "123456792"，13812345678 → "1.3812345E10"。
fn general_number(v: f64) -> String {
    if !v.is_finite() {
        return java_float(v as f32);
    }
    number_to_text(v)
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

fn re(s: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    s.get_or_init(|| Regex::new(pat).unwrap())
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
/// 返回 Err 表示这里会抛异常（导入器对公式单元格会改用富文本字符串兜底）。
pub fn format_cell(kind: Kind, date1904: bool, cell: &Cell) -> Result<String, ()> {
    if let Value::Formula { cached, .. } = &cell.value {
        // 公式算出来的是文字（学号 `007`、身份证号）：原样写。原实现又当成数解析一遍，变成 `7`、丢掉后几位
        if let Value::Text(s) = &**cached {
            return Ok(s.clone());
        }
    }
    let fidx = cell.style.format_index;
    let mut fmt = cell.style.format.as_str();
    if fmt.is_empty() || fmt.starts_with("reserved-") {
        // 文件里只写了序号的中文日期格式（27～36、50～58）
        fmt = crate::numfmt::builtin_zh(fidx).unwrap_or(fmt);
    }
    if fmt.is_empty() {
        // 模型里空串 = POI getDataFormatString() 返回 null：标准 直接返回单元格文字
        return Ok(cell_text(kind, cell).unwrap_or_default());
    }
    if fmt.contains("General") || fmt == "\\+0;\\-0;0" {
        let s = cell_text(kind, cell).unwrap_or_default();
        let fmt2 = if fmt == "\\+0;\\-0;0" { fmt.replace('0', "General") } else { fmt.to_string() };
        // 找 ((\\\+)*(\\\-)*General)
        let mut last_group: Option<String> = None;
        let mut last_val = 0.0f64;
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
                if let Some(f) = parse_double(&s) {
                    if f == 0.0 {
                        return Ok("0".into());
                    }
                    last_val = f;
                    last_group = Some(group.clone());
                    if f > 0.0 {
                        let idx = group.find("General").unwrap();
                        let pfx: String = group[..idx].chars().next_back().into_iter().collect();
                        return Ok(format!("{pfx}{}", general_number(f)));
                    }
                }
                continue;
            }
            i += 1;
        }
        if let Some(g) = last_group {
            let idx = g.find("General").unwrap();
            let pfx: String = g[..idx].chars().next_back().into_iter().collect();
            return Ok(format!("{pfx}{}", general_number(last_val)));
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
    let raw = || Ok(cell_text(kind, cell).unwrap_or_default());
    static FRAC: OnceLock<Regex> = OnceLock::new();
    if let Some(m) = re(&FRAC, r"#\\? [?]+/([0-9]+|[?]+)").captures(fmt) {
        // 大到没有小数部分的数写不成分数，原样写
        if !x.is_finite() || x.abs() >= 1e15 {
            return raw();
        }
        let den = m[1].to_string();
        // 先按绝对值算，最后补负号：原实现直接对负数取整，-2.5 的整数部分 -2 因为「> 0 才输出」被丢掉
        let neg = x < 0.0;
        let ax = x.abs();
        let whole = ax as i64;
        let fpart = ax - whole as f64;
        // 分母：写死的就用它；写问号的在那么多位数里挑最接近的，一样近取小的
        let den = match den.parse::<i32>() {
            Ok(n) if n > 0 => n,
            _ => {
                let limit = 10i32.pow(den.len().clamp(1, 3) as u32);
                let off = |k: i32| (fpart - (fpart * k as f64).round() / k as f64).abs();
                (1..limit).reduce(|a, k| if off(k) < off(a) - 1e-12 { k } else { a }).unwrap_or(1)
            }
        };
        let num = java_round_long(fpart * den as f64) as i32;
        // 刚好进位成 1、或者没有小数部分：只写整数
        let whole = whole + i64::from(num == den);
        let mut out = if num == 0 || num == den {
            whole.to_string()
        } else if whole > 0 {
            format!("{whole} {num}/{den}")
        } else {
            format!("{num}/{den}")
        };
        if neg && !out.is_empty() && out != "0" {
            out.insert(0, '-');
        }
        return Ok(out);
    }
    // 内置的短日期跟着系统走，照原实现写成 `2023-03-15`；原实现把带斜杠的年月日也写成横线
    let has_time = fmt.contains(['h', 'H', 's', 'S']);
    let fmt = match fmt {
        "mm/dd/yy" => "mm-dd-yy",
        "m/d/yy" => "yyyy-mm-dd",
        f if f.contains("yyyy/mm/dd") && !has_time => "yyyy-mm-dd",
        f => f,
    };
    // 负数、大得离谱的数不是日期：照 Excel 以外的软件那样写原来的数，不让整张表导入失败
    crate::numfmt::format_number(fmt, x, excel_date(x, date1904)).map_or_else(raw, Ok)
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
    fn dates_like_poi() {
        let t = excel_date(45000.0, false).unwrap();
        assert_eq!((t.0, t.1, t.2), (2023, 3, 15));
        let t = excel_date(60.0, false).unwrap(); // 1900-02-29 不存在，POI 给 1900-02-29→03-01？按 POI：wholeDays<61 不调整
        assert_eq!((t.0, t.1, t.2), (1900, 3, 1));
        assert!(excel_date(f64::NAN, false).is_none());
        assert!(excel_date(-1.0, false).is_none());
    }

    fn cell(fmt: &str, x: f64, kind: Kind) -> Cell {
        Cell {
            value: Value::Number(x),
            style: crate::model::Style {
                format_index: 0,
                format: fmt.into(),
                top_border_color: 8,
                bottom_border_color: 8,
                font_rgb: None,
            },
            // XSSF 的 <v> 原文就是 Double.toString / Excel 写出的最短表示
            num_text: (kind == Kind::Xlsx).then(|| format!("{x}")),
            red_text: None,
        }
    }

    fn fmt_cell(fmt: &str, x: f64) -> String {
        let a = format_cell(Kind::Xls, false, &cell(fmt, x, Kind::Xls)).unwrap();
        let b = format_cell(Kind::Xlsx, false, &cell(fmt, x, Kind::Xlsx)).unwrap();
        assert_eq!(a, b, "xls / xlsx 结果应一致：{fmt} {x}");
        a
    }

    #[test]
    fn general_keeps_all_digits() {
        // 原实现转 f32：123456789 → "123456792"，13812345678 → "1.3812345E10"
        assert_eq!(fmt_cell("General", 123456789.0), "123456789");
        assert_eq!(fmt_cell("General", 13812345678.0), "13812345678");
        assert_eq!(fmt_cell("General", 1234.5678), "1234.5678");
        assert_eq!(fmt_cell("General", -1234567.891), "-1234567.891");
        assert_eq!(fmt_cell("General", 1.0 / 3.0), "0.333333333333333");
        assert_eq!(fmt_cell("General", 0.0), "0");
        assert_eq!(fmt_cell("\\+0;\\-0;0", 13812345678.0), "+13812345678");
        assert_eq!(fmt_cell("\\+0;\\-0;0", -5.0), "-5");
    }

    #[test]
    fn time_formats_tell_minutes_from_months() {
        // 2023-03-15 14:05:09 → 序列号
        let x = 45000.0 + (14.0 * 3600.0 + 5.0 * 60.0 + 9.0) / 86400.0;
        assert_eq!(fmt_cell("yyyy-mm-dd hh:mm:ss", x), "2023-03-15 14:05:09");
        assert_eq!(fmt_cell("hh:mm:ss", x), "14:05:09");
        assert_eq!(fmt_cell("h:mm AM/PM", x), "2:05 下午");
        assert_eq!(fmt_cell("mm:ss", x), "05:09");
        assert_eq!(fmt_cell("m/d/yy h:mm", x), "3/15/23 14:05");
        assert_eq!(fmt_cell("yyyy/m/d\\ h:mm;@", x), "2023/3/15 14:05");
        assert_eq!(fmt_cell("yyyy\"年\"m\"月\"d\"日\"", x), "2023年3月15日");
        // 累计小时可以超过 24
        assert_eq!(fmt_cell("[h]:mm:ss", 1.5 + 65.0 / 86400.0), "36:01:05");
        assert_eq!(fmt_cell("[mm]:ss", 1.5), "2160:00");
        assert_eq!(fmt_cell("mm:ss.0", x), "05:09.0");
    }

    /// 每种格式照 Excel 里显示的样子。
    #[test]
    fn numbers_look_like_excel() {
        for (f, x, want) in [
            ("0", 2.5, "3"),
            ("0.00", 1.005, "1.01"),
            ("0.00%", 0.12344, "12.34%"),
            ("0.00%", 1.0, "100.00%"),
            ("#,##0.00", 1234567.891, "1,234,567.89"),
            ("[$¥-804]#,##0.00", 1234.56, "¥1,234.56"),
            ("[$$-409]#,##0.00", -1234.56, "-$1,234.56"),
            ("\"¥\"#,##0.00;[Red]\"¥\"\\-#,##0.00", -1234.56, "¥-1,234.56"),
            ("#,##0.00\\ [$€-407]", 3.0, "3.00 €"),
            ("_ \"¥\"* #,##0.00_ ;_ \"¥\"* \\-#,##0.00_ ;_ \"¥\"* \"-\"??_ ;_ @_ ", 1234.5, "¥1,234.50"),
            ("_ \"¥\"* #,##0.00_ ;_ \"¥\"* \\-#,##0.00_ ;_ \"¥\"* \"-\"??_ ;_ @_ ", 0.0, "¥-"),
            ("0.00E+00", 1.23e-5, "1.23E-05"),
            ("0.00E+00", 1234567.0, "1.23E+06"),
            ("0.00E+00", 9.999, "1.00E+01"),
            ("##0.0E+0", 12345.0, "12.3E+3"),
            ("#,###", 1234567.0, "1,234,567"),
            ("#,##0,", 1234567.0, "1,235"),
            (";;;", -5.0, ""),
            ("#,##0;;", -5.0, ""),
            ("#,##0;[Red]#,##0", -5.0, "-5"),
            ("0\"元\"", -5.0, "-5元"),
            ("0.0,,\"百万\"", 12345678.0, "12.3百万"),
            ("0.00\"元\"", 12.5, "12.50元"),
            ("\"第\"0\"章\"", 3.0, "第3章"),
            ("000000", 123.0, "000123"),
            ("0\\+000", 1234.0, "1+234"),
            ("000\\-0000\\-0000", 13812345678.0, "138-1234-5678"),
            ("0.0#", 0.125, "0.13"),
            ("0.0#", 2.0, "2.0"),
            ("0.00_);\\(0.00\\)", -5.0, "(5.00)"),
            // 负数只标红的：纸上看不出来，负号留着
            ("0.00;[Red]0.00", -5.0, "-5.00"),
            ("[>=60]\"及格\";\"不及格\"", 59.0, "不及格"),
            ("[>=60]\"及格\";\"不及格\"", 60.0, "及格"),
            ("@", 12.5, "12.5"),
            ("0.00", 1.0e18, "1000000000000000000.00"),
        ] {
            assert_eq!(fmt_cell(f, x), want, "{f} {x}");
        }
    }

    #[test]
    fn chinese_dates_look_like_excel() {
        let x = 45000.5625; // 2023-03-15 13:30，星期三
        for (f, want) in [
            ("yyyy\\-mm\\-dd", "2023-03-15"),
            ("yyyy/mm/dd\\ hh:mm", "2023/03/15 13:30"),
            ("h\"时\"mm\"分\"", "13时30分"),
            ("h时mm分ss秒", "13时30分00秒"),
            ("上午/下午h\"时\"mm\"分\";@", "下午1时30分"),
            ("yyyy/m/d\\ h:mm\\ AM/PM", "2023/3/15 1:30 下午"),
            ("aaaa", "星期三"),
            ("[$-804]aaa", "三"),
            ("yyyy\"年\"m\"月\"d\"日\"\\ dddd", "2023年3月15日 星期三"),
            ("[DBNum1][$-804]yyyy\"年\"m\"月\"d\"日\";@", "二〇二三年三月十五日"),
            ("[$-F800]dddd\\,\\ mmmm\\ dd\\,\\ yyyy", "2023年3月15日"),
            ("m\"月\"d\"日\";@", "3月15日"),
        ] {
            assert_eq!(fmt_cell(f, x), want, "{f}");
        }
        // 文件里只写序号的
        for (i, want) in [(31, "2023年3月15日"), (57, "2023年3月"), (58, "3月15日"), (32, "13时30分"), (55, "下午1时30分")] {
            let mut c = cell("", x, Kind::Xlsx);
            c.style.format_index = i;
            assert_eq!(format_cell(Kind::Xlsx, false, &c).unwrap(), want, "{i}");
        }
    }

    /// 公式算出来的文字不再当成数。
    #[test]
    fn text_from_formulas_is_kept() {
        for f in ["General", "0.00", "@"] {
            for t in ["007", "3.50", "110101199003071234", "12F", "0x10"] {
                let mut c = cell(f, 0.0, Kind::Xlsx);
                c.value = Value::Formula { formula: "A1".into(), cached: Box::new(Value::Text(t.into())) };
                assert_eq!(format_cell(Kind::Xlsx, false, &c).unwrap(), t);
            }
        }
    }

    #[test]
    fn negative_fractions_keep_whole_part() {
        assert_eq!(fmt_cell("#\\ ?/?", -2.5), "-2 1/2");
        assert_eq!(fmt_cell("#\\ ?/?", 2.5), "2 1/2");
        assert_eq!(fmt_cell("#\\ ?/4", -0.25), "-1/4");
        assert_eq!(fmt_cell("#\\ ??/100", -3.5), "-3 50/100");
    }
    #[test]
    fn fractions_pick_the_nearest() {
        assert_eq!(fmt_cell("# ?/?", 0.33), "1/3");
        assert_eq!(fmt_cell("# ?/?", 0.75), "3/4");
        assert_eq!(fmt_cell("#\\ ??/??", 1.0 + 7.0 / 16.0), "1 7/16");
        assert_eq!(fmt_cell("# ?/?", 3.0), "3");
        assert_eq!(fmt_cell("# ?/?", 0.0), "0");
        assert_eq!(fmt_cell("# ?/4", 2.99), "3");
        assert_eq!(fmt_cell("# ?/8", 5.0), "5");
    }

    #[test]
    fn negative_number_in_a_date_format_is_kept() {
        assert!(fmt_cell("yyyy-mm-dd", -3.0).contains("-3"));
    }
}
