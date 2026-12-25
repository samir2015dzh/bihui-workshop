//! 按 Excel 的规则把数值套进数字格式：先把格式串切成记号，再填。
//!
//! 原实现用正则从格式串里抠出 `0.00` 这样的一段交给 `DecimalFormat`，货币、科学计数、千分位、带单位的格式都抠错；
//! 这里认：分节（正;负;零;文字）、条件、引号和反斜杠里的原文、`[$¥-804]` 货币、千分位和逗号缩放、百分号、
//! 科学计数、日期时间（分钟和月份按左右邻居分）、累计时间、上午/下午、星期。
//! 分数（`# ?/?`）和常规格式在 [`crate::format`] 里另外处理，遇到了返回 `None`。

use crate::format::DateParts;

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    /// 原样写出来的字。
    Lit(String),
    /// `0`、`#`、`?`。
    Digit(char),
    Dot,
    Comma,
    Percent,
    /// `E+`、`E-`：真表示正指数也写加号。
    Exp(bool),
    /// `y m d h s e a g` 连着写了几个（都是小写）。
    Date(char, usize),
    /// 秒后面的 `.0`：几位小数。
    Frac(usize),
    /// `[h]`、`[mm]`、`[s]`。
    Elapsed(char, usize),
    /// 上下午标记，如 `上午/下午`。
    HalfDay,
    /// `@`。
    Text,
    /// `General`。
    General,
}

#[derive(Default, Debug)]
struct Section {
    toks: Vec<Tok>,
    cond: Option<(String, f64)>,
    /// `[DBNum1]`：数字写成汉字。
    chinese: bool,
}

/// 中文 Excel 的内置日期格式。文件里只写序号、不写格式串，别的语言的 Excel 里这些号是空着的。
pub fn builtin_zh(index: i16) -> Option<&'static str> {
    Some(match index {
        27 | 36 | 50 | 52 | 57 => "yyyy\"年\"m\"月\"",
        28 | 29 | 51 | 53 | 54 | 58 => "m\"月\"d\"日\"",
        30 => "m-d-yy",
        31 => "yyyy\"年\"m\"月\"d\"日\"",
        32 => "h\"时\"mm\"分\"",
        33 => "h\"时\"mm\"分\"ss\"秒\"",
        34 | 55 => "上午/下午h\"时\"mm\"分\"",
        35 | 56 => "上午/下午h\"时\"mm\"分\"ss\"秒\"",
        _ => return None,
    })
}

/// 切成几节，每节切成记号。
fn sections(fmt: &str) -> Vec<Section> {
    // `[$-F800]`、`[$-F400]`：跟着系统走的长日期、时间，后面写的格式不算数
    let fmt = match fmt.get(..8).map(str::to_ascii_uppercase).as_deref() {
        Some("[$-F800]") => "yyyy\"年\"m\"月\"d\"日\"",
        Some("[$-F400]") => "h:mm:ss",
        _ => fmt,
    };
    let b: Vec<char> = fmt.chars().collect();
    let mut out = vec![Section::default()];
    let mut i = 0;
    let at = |i: usize, s: &str| s.chars().enumerate().all(|(k, c)| b.get(i + k).is_some_and(|x| x.eq_ignore_ascii_case(&c)));
    while i < b.len() {
        let c = b[i];
        let sec = out.last_mut().unwrap();
        let lit = |sec: &mut Section, s: &str| match sec.toks.last_mut() {
            Some(Tok::Lit(t)) => t.push_str(s),
            _ => sec.toks.push(Tok::Lit(s.into())),
        };
        i += 1;
        match c {
            ';' => out.push(Section::default()),
            '"' => {
                let end = b[i..].iter().position(|&x| x == '"').map_or(b.len(), |e| i + e);
                lit(sec, &b[i..end].iter().collect::<String>());
                i = end + 1;
            }
            '\\' | '!' => {
                if let Some(&x) = b.get(i) {
                    lit(sec, &x.to_string());
                    i += 1;
                }
            }
            // `_x` 空出一个字的宽度，`*x` 用这个字填满：写到纸上都不要
            '_' | '*' => i += 1,
            '[' => {
                let end = b[i..].iter().position(|&x| x == ']').map_or(b.len(), |e| i + e);
                let s: String = b[i..end].iter().collect();
                i = end + 1;
                let low = s.to_ascii_lowercase();
                if let Some(cur) = s.strip_prefix('$') {
                    // 货币符号；`[$-804]` 只说语言
                    let sym = cur.split('-').next().unwrap_or("");
                    if !sym.is_empty() {
                        lit(sec, sym);
                    }
                } else if let Some(rest) = low.strip_prefix(['<', '>', '=']) {
                    let n = rest.trim_start_matches(['=', '>']);
                    let op = &low[..low.len() - n.len()];
                    if let Ok(v) = n.trim().parse() {
                        sec.cond = Some((op.into(), v));
                    }
                } else if low.starts_with("dbnum") {
                    sec.chinese = true;
                } else if let Some(u) = low.chars().next().filter(|u| matches!(u, 'h' | 'm' | 's') && low.chars().all(|x| x == *u)) {
                    sec.toks.push(Tok::Elapsed(u, low.len()));
                }
            }
            '0' | '#' | '?' => sec.toks.push(Tok::Digit(c)),
            '.' => {
                let zeros = b[i..].iter().take_while(|&&x| x == '0').count();
                let after_s = sec.toks.iter().rev().find(|t| !matches!(t, Tok::Lit(_))).is_some_and(|t| matches!(t, Tok::Date('s', _) | Tok::Elapsed('s', _)));
                if after_s && zeros > 0 {
                    sec.toks.push(Tok::Frac(zeros));
                    i += zeros;
                } else {
                    sec.toks.push(Tok::Dot);
                }
            }
            ',' => sec.toks.push(Tok::Comma),
            '%' => sec.toks.push(Tok::Percent),
            '@' => sec.toks.push(Tok::Text),
            _ if at(i - 1, "General") => {
                sec.toks.push(Tok::General);
                i += 6;
            }
            _ if at(i - 1, "AM/PM") => {
                sec.toks.push(Tok::HalfDay);
                i += 4;
            }
            _ if at(i - 1, "上午/下午") => {
                sec.toks.push(Tok::HalfDay);
                i += 4;
            }
            _ if at(i - 1, "A/P") => {
                sec.toks.push(Tok::HalfDay);
                i += 2;
            }
            'E' | 'e' if matches!(b.get(i), Some('+' | '-')) && sec.toks.iter().any(|t| matches!(t, Tok::Digit(_))) => {
                sec.toks.push(Tok::Exp(b[i] == '+'));
                i += 1;
            }
            _ if "ymdhseag".contains(c.to_ascii_lowercase()) => {
                let l = c.to_ascii_lowercase();
                let n = 1 + b[i..].iter().take_while(|x| x.to_ascii_lowercase() == l).count();
                i += n - 1;
                // 一个两个的 `a` 不是星期
                if l == 'a' && n < 3 {
                    lit(sec, &b[i - n..i].iter().collect::<String>());
                } else {
                    sec.toks.push(Tok::Date(l, n));
                }
            }
            _ => lit(sec, &c.to_string()),
        }
    }
    out
}

impl Section {
    fn is_date(&self) -> bool {
        self.toks.iter().any(|t| matches!(t, Tok::Date(..) | Tok::Elapsed(..) | Tok::HalfDay)) && !self.toks.iter().any(|t| matches!(t, Tok::Digit(_)))
    }

    fn lits(&self) -> String {
        self.toks.iter().filter_map(|t| if let Tok::Lit(s) = t { Some(s.as_str()) } else { None }).collect()
    }
}

/// 数值 `x` 按格式串写出来。`date` 是 `x` 当日期的各部分（不是日期时 `None`）。
/// 返回 `None` 表示这里不管：分数、常规，或者 `x` 套不进日期。
pub fn format_number(fmt: &str, x: f64, date: Option<DateParts>) -> Option<String> {
    if !x.is_finite() {
        return None;
    }
    let mut secs = sections(fmt);
    // 最后一节带 `@` 的只管文字
    if secs.len() > 1 && secs.last().is_some_and(|s| s.toks.contains(&Tok::Text)) {
        secs.pop();
    }
    secs.truncate(3);
    let hit = |s: &Section| match &s.cond {
        None => true,
        Some((op, v)) => match op.as_str() {
            "<" => x < *v,
            "<=" => x <= *v,
            ">" => x > *v,
            ">=" => x >= *v,
            "=" => x == *v,
            "<>" => x != *v,
            _ => true,
        },
    };
    let (pick, minus) = if secs.iter().any(|s| s.cond.is_some()) {
        // 写了条件的按条件挑，都不满足用最后一节
        let i = secs.iter().position(hit).unwrap_or(secs.len() - 1);
        (i, x < 0.0)
    } else if x < 0.0 && secs.len() > 1 {
        // 负数那一节自己带负号或括号。和正数那节一模一样（只是标红）的，纸上看不出红，照样写负号
        // 那一节一个数字位都没有（`;;;`、`#,##0;;`）就是要藏起来，不补
        let same = secs[0].lits() == secs[1].lits() && secs[1].toks.iter().any(|t| matches!(t, Tok::Digit(_)));
        (1, same)
    } else if x == 0.0 && secs.len() > 2 {
        (2, false)
    } else {
        (0, x < 0.0)
    };
    let s = &secs[pick];
    if s.is_date() {
        return date_text(s, x, date?);
    }
    if s.toks.iter().any(|t| matches!(t, Tok::Text | Tok::General | Tok::Date(..))) {
        // 带着认不出的字母的数字格式也不管
        return None;
    }
    number_text(s, x.abs(), minus)
}

/// `x`（不小于 0）的十进制数字和小数点位置：值是 `0.d1d2d3… × 10^exp`。Excel 只认 15 位有效数字。
fn digits15(x: f64) -> (Vec<u8>, i32) {
    if x == 0.0 {
        return (vec![], 0);
    }
    let s = format!("{x:.14e}");
    let (m, e) = s.split_once('e').unwrap();
    let mut d: Vec<u8> = m.bytes().filter(u8::is_ascii_digit).map(|b| b - b'0').collect();
    while d.last() == Some(&0) {
        d.pop();
    }
    (d, e.parse::<i32>().unwrap() + 1)
}

/// 四舍五入到小数点后 `dec` 位，返回整数部分（没有前导 0）和小数部分（正好 `dec` 位）。
fn round_to(mut d: Vec<u8>, mut exp: i32, dec: usize) -> (Vec<u8>, Vec<u8>) {
    let keep = exp + dec as i32;
    if keep < 0 {
        d.clear();
    } else if (keep as usize) < d.len() {
        let up = d[keep as usize] >= 5;
        d.truncate(keep as usize);
        if up {
            match d.iter().rposition(|&v| v < 9) {
                Some(k) => {
                    d[k] += 1;
                    d.truncate(k + 1);
                }
                None => {
                    d = vec![1];
                    exp += 1;
                }
            }
        }
    }
    let digit = |i: i32| if i >= 0 { d.get(i as usize).copied().unwrap_or(0) } else { 0 };
    let int = (0..exp.max(0)).map(digit).collect();
    let frac = (0..dec as i32).map(|k| digit(exp + k)).collect();
    if d.is_empty() {
        return (vec![], vec![0; dec]);
    }
    (int, frac)
}

fn number_text(s: &Section, x: f64, minus: bool) -> Option<String> {
    let t = &s.toks;
    let is_digit = |k: usize| matches!(t[k], Tok::Digit(_));
    // `?/?`、`#/#`：分数
    if (0..t.len()).any(|k| matches!(&t[k], Tok::Lit(l) if l.contains('/')) && k > 0 && k + 1 < t.len() && is_digit(k - 1) && is_digit(k + 1)) {
        return None;
    }
    let exp_at = t.iter().position(|k| matches!(k, Tok::Exp(_)));
    let mant = exp_at.unwrap_or(t.len());
    let dot = (0..mant).find(|&k| t[k] == Tok::Dot);
    let int_end = dot.unwrap_or(mant);
    let ints: Vec<usize> = (0..int_end).filter(|&k| is_digit(k)).collect();
    let decs: Vec<usize> = (int_end..mant).filter(|&k| is_digit(k)).collect();
    let mut out = String::new();
    if minus {
        out.push('-');
    }
    if ints.is_empty() && decs.is_empty() {
        // 只有字，没有数
        out.push_str(&s.lits());
        return Some(out);
    }
    // 夹在数字位中间的逗号是千分位；最后一个数字位后面的逗号，每个缩小一千倍
    let last = *decs.last().or(ints.last()).unwrap();
    let group = ints.first().zip(ints.last()).is_some_and(|(&a, &b)| (a..b).any(|k| t[k] == Tok::Comma));
    let near = |mut k: usize| {
        let mut n = 0;
        while t.get(k + 1) == Some(&Tok::Comma) {
            k += 1;
            n += 1;
        }
        n
    };
    let shrink = near(last) + if decs.is_empty() || ints.is_empty() { 0 } else { near(*ints.last().unwrap()) };
    let used = |k: usize| t[k] == Tok::Comma && (ints.first().is_some_and(|&a| k > a) && k < int_end || (last..=last + near(last)).contains(&k));
    let percent = t.iter().filter(|k| **k == Tok::Percent).count();
    let (d, mut e10) = digits15(x);
    e10 += 2 * percent as i32 - 3 * shrink as i32;

    let mut power = 0i32;
    let (int, frac) = if exp_at.is_some() {
        // `##0.0E+0` 这种整数位不止一位的，指数取它的整数倍
        let w = ints.len().max(1) as i32;
        if !d.is_empty() {
            power = (e10 - 1).div_euclid(w) * w;
        }
        let r = round_to(d.clone(), e10 - power, decs.len());
        if r.0.len() as i32 > w {
            power += w;
            round_to(d, e10 - power, decs.len())
        } else {
            r
        }
    } else {
        round_to(d, e10, decs.len())
    };

    // 整数部分从右往左填：每个数字位先写它后面的原文
    let mut left: Vec<String> = Vec::new();
    let mut rest = int.len();
    let mut placed = 0;
    let put = |left: &mut Vec<String>, placed: &mut usize, v: u8| {
        if group && *placed > 0 && placed.is_multiple_of(3) {
            left.push(",".into());
        }
        left.push(((b'0' + v) as char).to_string());
        *placed += 1;
    };
    for k in (0..int_end).rev() {
        match &t[k] {
            Tok::Digit(c) => {
                if rest > 0 {
                    rest -= 1;
                    put(&mut left, &mut placed, int[rest]);
                } else if *c == '0' {
                    put(&mut left, &mut placed, 0);
                }
                if ints.first() == Some(&k) {
                    // 位数不够的都写在最左边
                    while rest > 0 {
                        rest -= 1;
                        put(&mut left, &mut placed, int[rest]);
                    }
                }
            }
            Tok::Lit(l) => left.push(l.clone()),
            Tok::Percent => left.push("%".into()),
            Tok::Comma if !used(k) => left.push(",".into()),
            _ => {}
        }
    }
    out.extend(left.iter().rev().map(String::as_str));
    if ints.is_empty() && !int.is_empty() {
        out.extend(int.iter().map(|&v| (b'0' + v) as char));
    }
    if let Some(dot) = dot {
        // `#`、`?` 位上末尾的 0 不写
        let mut shown = frac.len();
        while shown > 0 && frac[shown - 1] == 0 && t[decs[shown - 1]] != Tok::Digit('0') {
            shown -= 1;
        }
        // Excel 这时会留一个光秃秃的小数点（`12.`），写到纸上像漏了一位，不要
        if shown > 0 {
            out.push('.');
        }
        let mut n = 0;
        for (k, tok) in t.iter().enumerate().take(mant).skip(dot + 1) {
            match tok {
                Tok::Digit(_) => {
                    if n < shown {
                        out.push((b'0' + frac[n]) as char);
                    }
                    n += 1;
                }
                Tok::Lit(l) => out.push_str(l),
                Tok::Percent => out.push('%'),
                Tok::Comma if !used(k) => out.push(','),
                _ => {}
            }
        }
    }
    if let Some(e) = exp_at {
        out.push('E');
        if power < 0 {
            out.push('-');
        } else if t[e] == Tok::Exp(true) {
            out.push('+');
        }
        let after = &t[e + 1..];
        let w = after.iter().take_while(|k| matches!(k, Tok::Digit(_))).count();
        out.push_str(&format!("{:0w$}", power.abs()));
        for k in &after[w..] {
            match k {
                Tok::Lit(l) => out.push_str(l),
                Tok::Percent => out.push('%'),
                _ => {}
            }
        }
    }
    Some(out)
}

/// 0..=99 的汉字写法。
fn hanzi(n: u32) -> String {
    const D: [&str; 10] = ["〇", "一", "二", "三", "四", "五", "六", "七", "八", "九"];
    let (t, o) = ((n / 10) as usize % 10, (n % 10) as usize);
    match (t, o) {
        (0, _) => D[o].into(),
        (1, 0) => "十".into(),
        (1, _) => format!("十{}", D[o]),
        (_, 0) => format!("{}十", D[t]),
        _ => format!("{}十{}", D[t], D[o]),
    }
}

fn date_text(s: &Section, x: f64, d: DateParts) -> Option<String> {
    let (y, mo, day, h, mi, sec, ms, wd) = d;
    let t = &s.toks;
    let half = t.contains(&Tok::HalfDay);
    // 时间记号的前后邻居：`m` 挨着时、秒的是分钟
    let times: Vec<(usize, char)> = t
        .iter()
        .enumerate()
        .filter_map(|(k, t)| match t {
            Tok::Date(c, _) | Tok::Elapsed(c, _) => Some((k, *c)),
            _ => None,
        })
        .collect();
    let minute = |k: usize| {
        let p = times.iter().position(|q| q.0 == k).unwrap();
        p > 0 && times[p - 1].1 == 'h' || times.get(p + 1).is_some_and(|q| q.1 == 's')
    };
    let secs = (x * 86400.0).round() as i64;
    let mut out = String::new();
    for (k, tok) in t.iter().enumerate() {
        let num = |v: u32, n: usize| if s.chinese { hanzi(v) } else { format!("{v:0w$}", w = n.min(2)) };
        match tok {
            Tok::Lit(l) => out.push_str(l),
            Tok::Dot => out.push('.'),
            Tok::Comma => out.push(','),
            Tok::Percent => out.push('%'),
            Tok::HalfDay => out.push_str(if h < 12 { "上午" } else { "下午" }),
            Tok::Date('y' | 'e', n) => {
                let short = *n <= 2 && matches!(tok, Tok::Date('y', _));
                let v = if short { format!("{:02}", y.rem_euclid(100)) } else { format!("{y:04}") };
                if s.chinese {
                    v.bytes().for_each(|b| out.push_str(&hanzi((b - b'0') as u32)));
                } else {
                    out.push_str(&v);
                }
            }
            Tok::Date('m', n) if *n <= 2 && minute(k) => out.push_str(&num(mi, *n)),
            Tok::Date('m', n) if *n <= 2 => out.push_str(&num(mo, *n)),
            Tok::Date('m', 3) => out.push_str(&format!("{mo}月")),
            Tok::Date('m', _) => out.push_str(&format!("{}月", hanzi(mo))),
            Tok::Date('d', n) if *n <= 2 => out.push_str(&num(day, *n)),
            // 星期
            Tok::Date('d' | 'a', n) => {
                let w = ["日", "一", "二", "三", "四", "五", "六"][wd as usize % 7];
                out.push_str(match (tok, *n) {
                    (Tok::Date('a', _), 3) => "",
                    (_, 3) => "周",
                    _ => "星期",
                });
                out.push_str(w);
            }
            Tok::Date('h', n) => out.push_str(&num(if half { (h + 11) % 12 + 1 } else { h }, *n)),
            Tok::Date('s', n) => out.push_str(&num(sec, *n)),
            Tok::Date(..) => {}
            Tok::Frac(n) => out.push_str(&format!(".{}", &format!("{ms:03}00000000000000000000")[..(*n).min(20)])),
            Tok::Elapsed(u, n) => {
                let v = match u {
                    'h' => secs / 3600,
                    'm' => secs / 60,
                    _ => secs,
                };
                out.push_str(&format!("{v:0w$}", w = (*n).min(20)));
            }
            Tok::Digit(_) | Tok::Exp(_) | Tok::Text | Tok::General => return None,
        }
    }
    Some(out)
}
