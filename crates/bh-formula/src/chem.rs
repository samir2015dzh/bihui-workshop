//! 化学方程式的简便写法 `\ce{...}`，翻成普通 LaTeX 再排。
//!
//! - 数字跟在元素或括号后面是下标，写在最前面是系数；`^2+`、`SO4^2-`、`H+` 是电荷；
//! - `->`、`<-`、`<=>`、`=` 后面可以接 `[上面的条件][下面的条件]`；
//! - 单独的 `^` 是气体 ↑，单独的 `v` 是沉淀 ↓；`.` 是结晶水的点；汉字原样写。

pub fn to_latex(src: &str) -> Result<String, String> {
    let s: Vec<char> = src.chars().collect();
    let mut o = String::new();
    let mut i = 0;
    // 前面是元素或右括号：数字当下标、正负号当电荷
    let mut body = false;
    let at = |i: usize| s.get(i).copied();
    let space = |c: Option<char>| c.is_none_or(char::is_whitespace);
    while i < s.len() {
        let c = s[i];
        let arrow = [("<=>", r"\xrightleftharpoons"), ("<->", r"\xleftrightarrow"), ("->", r"\xrightarrow"), ("<-", r"\xleftarrow")]
            .into_iter()
            .find(|(k, _)| k.chars().enumerate().all(|(n, k)| at(i + n) == Some(k)));
        // 「=」两边有空格才是反应号，否则是双键
        let equal = c == '=' && (i == 0 || space(at(i - 1))) && (space(at(i + 1)) || at(i + 1) == Some('['));
        if arrow.is_some() || equal {
            let (k, cmd) = arrow.unwrap_or(("=", r"\xlongequal"));
            i += k.len();
            let mut cond = Vec::new();
            while cond.len() < 2 && at(i) == Some('[') {
                let (t, n) = bracket(&s, i)?;
                cond.push(condition(&t)?);
                i = n;
            }
            let up = cond.first().cloned().unwrap_or_default();
            if up.is_empty() && cond.len() < 2 && equal {
                o += " = ";
            } else {
                o += &format!(r"\,{cmd}[{}]{{{up}}}\,", cond.get(1).cloned().unwrap_or_default());
            }
            body = false;
            continue;
        }
        i += 1;
        match c {
            c if c.is_whitespace() => body = false,
            '^' if space(at(i)) => o += r"\!\uparrow ",
            'v' if space(at(i)) && (i < 2 || space(at(i - 2))) => o += r"\!\downarrow ",
            '^' | '_' => {
                let mut t = String::new();
                if at(i) == Some('{') {
                    i += 1;
                    while let Some(c) = at(i) {
                        i += 1;
                        if c == '}' {
                            break;
                        }
                        t.push(c);
                    }
                } else if c == '^' {
                    while let Some(c) = at(i).filter(|c| c.is_ascii_digit() || "+-".contains(*c)) {
                        t.push(c);
                        i += 1;
                    }
                } else if let Some(c) = at(i) {
                    t.push(c);
                    i += 1;
                }
                o += &format!("{c}{{{t}}}");
                body = true;
            }
            '0'..='9' => {
                let mut t = String::from(c);
                while let Some(c) = at(i).filter(char::is_ascii_digit) {
                    t.push(c);
                    i += 1;
                }
                if body {
                    o += &format!("_{{{t}}}");
                } else {
                    o += &format!(r"{t}\,");
                }
            }
            '+' | '-' if body && !matches!(at(i), Some(c) if c.is_alphanumeric() || c == '(' || c == '[') => o += &format!("^{{{c}}}"),
            '-' if body => o += r"{-}",
            '+' | '-' => o += &format!(" {c} "),
            '=' => o += "{=}",
            '.' | '*' | '·' => {
                o += r"\cdot ";
                body = false;
            }
            '\\' => {
                o.push(c);
                while let Some(c) = at(i).filter(char::is_ascii_alphabetic) {
                    o.push(c);
                    i += 1;
                }
                o.push(' ');
            }
            '(' | '[' => {
                o.push(c);
                body = false;
            }
            ')' | ']' => {
                o.push(c);
                body = true;
            }
            'a'..='z' if !body => {
                // 「nCH2」里的 n、电子 e
                o += &if c == 'e' { r"\mathrm{e}".to_string() } else { c.to_string() };
                body = c == 'e';
            }
            c if c.is_ascii_alphabetic() => {
                o += &format!(r"\mathrm{{{c}}}");
                body = true;
            }
            c if c.is_ascii() => o.push(c),
            c => {
                o += &format!(r"\text{{{c}}}");
                body = true;
            }
        }
    }
    Ok(o)
}

fn bracket(s: &[char], i: usize) -> Result<(String, usize), String> {
    let mut d = 0;
    for (k, c) in s.iter().enumerate().skip(i) {
        d += match c {
            '[' => 1,
            ']' => -1,
            _ => 0,
        };
        if d == 0 {
            return Ok((s[i + 1..k].iter().collect(), k + 1));
        }
    }
    Err("反应条件的方括号没有闭合".into())
}

/// 反应条件：带汉字的原样写，其余按化学式。
fn condition(t: &str) -> Result<String, String> {
    if !t.is_ascii() {
        Ok(format!(r"\text{{{t}}}"))
    } else {
        to_latex(t)
    }
}

#[cfg(test)]
mod tests {
    use super::to_latex;

    #[test]
    fn species_charges_and_conditions() {
        let t = |s: &str| to_latex(s).unwrap();
        assert_eq!(t("SO4^2-"), r"\mathrm{S}\mathrm{O}_{4}^{2-}");
        assert_eq!(t("H+ + OH-"), r"\mathrm{H}^{+} + \mathrm{O}\mathrm{H}^{-}");
        assert_eq!(t("2Ca(OH)2"), r"2\,\mathrm{C}\mathrm{a}(\mathrm{O}\mathrm{H})_{2}");
        assert_eq!(t("A ->[点燃] B"), r"\mathrm{A}\,\xrightarrow[]{\text{点燃}}\,\mathrm{B}");
        assert_eq!(t("CH2=CH2"), r"\mathrm{C}\mathrm{H}_{2}{=}\mathrm{C}\mathrm{H}_{2}");
        assert!(t("O2 ^").ends_with(r"\uparrow "));
        assert!(to_latex("A ->[x").is_err());
    }
}
