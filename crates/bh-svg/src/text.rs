//! SVG `<text>` 到 `<path>` 的轮廓转换器。
//!
//! 解析 XML 前将 `<text ...>...</text>` 替换为对应的 `<path d="M.. L.. Z"/>`：
//! 按系统字体轮廓提取字形路径，使用自适应曲线展平（flatness 0.25 用户单位）生成折线，
//! 坐标保留两位小数写入 `d` 属性，支持 `<tspan>` 的位置偏移与字体属性继承。

use crate::flatten::{flatten, FlatSeg};
use crate::font::{FontLibrary, ResolvedFont, Seg};
use regex::Regex;
use std::sync::OnceLock;

const WS: &str = r"[ \t\n\x0B\x0C\r]";
const DOT: &str = r"[^\n\r\u{85}\u{2028}\u{2029}]";

fn text_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"(?is)<text(?-u:\b)([^>]*)>(.*?)</text\s*>").unwrap())
}

fn self_closing_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"(?is)<text(?-u:\b)([^>]*)/>").unwrap())
}

fn blank_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"[ \t\r\n]+").unwrap())
}

/// `SvgTextPath.rewrite`
pub fn rewrite(svg: &str, fonts: &FontLibrary) -> String {
    if !svg.contains("<text") && !svg.contains("<TEXT") {
        return svg.to_string();
    }
    let svg = self_closing_re().replace_all(svg, "");
    text_re()
        .replace_all(&svg, |c: &regex::Captures| to_path(&c[1], &c[2], fonts))
        .into_owned()
}

struct Run {
    attrs: String,
    text: String,
}

fn to_path(attrs: &str, content: &str, fonts: &FontLibrary) -> String {
    let mut runs = Vec::new();
    collect(content, attrs, 0, &mut runs);
    let n = runs.len();
    for (i, r) in runs.iter_mut().enumerate() {
        let mut t = blank_re().replace_all(&r.text, " ").into_owned();
        if i == 0 {
            t = t.trim_start_matches(' ').to_string();
        }
        if i == n - 1 {
            t = t.trim_end_matches(' ').to_string();
        }
        r.text = t;
    }

    let mut all: Vec<Seg> = Vec::new();
    let mut any = false;
    let mut pen_x = attr(attrs, "x", 0.0);
    let mut pen_y = attr(attrs, "y", 0.0);
    for run in &runs {
        if run.text.is_empty() {
            continue;
        }
        let own = run.attrs.as_str();
        let mut size = attr(own, "font-size", 12.0);
        if size.is_nan() || size <= 0.0 {
            size = 12.0;
        }
        let anchor = attr_str(own, "text-anchor").unwrap_or_else(|| "start".into());
        let family = attr_str(own, "font-family").unwrap_or_else(|| "Microsoft YaHei".into());
        let mut run_x = if has(own, "x") { attr(own, "x", 0.0) } else { pen_x };
        let mut run_y = if has(own, "y") { attr(own, "y", 0.0) } else { pen_y };
        run_x += attr(own, "dx", 0.0);
        run_y += attr(own, "dy", 0.0);

        let Some(font) = fonts.resolve(&strip_family(&family)) else { continue };
        let gv = font.layout(&run.text, size);
        let width = ResolvedFont::logical_width(&gv);
        let dx = match anchor.as_str() {
            "middle" => -width / 2.0,
            "end" => -width,
            _ => 0.0,
        };
        let part = font.outline(&gv, size, (run_x as f64 + dx) as f32, run_y);
        if !part.is_empty() {
            all.extend(part);
        }
        any = true;
        pen_x = (run_x as f64 + width) as f32;
        pen_y = run_y;
    }
    if !any {
        return String::new();
    }
    let d = to_path_data(&all);
    if d.is_empty() {
        return String::new();
    }
    let fill = escape(&attr_str(attrs, "fill").unwrap_or_else(|| "#000000".into()));
    let transform = attr_str(attrs, "transform").unwrap_or_default();
    let mut s = format!("<path d=\"{d}\" fill=\"{fill}\" stroke=\"none\"");
    if !transform.is_empty() {
        s.push_str(&format!(" transform=\"{}\"", escape(&transform)));
    }
    s.push_str("/>");
    s
}

const MAX_TSPAN_DEPTH: usize = 64;

fn is_tspan_open(tag_lower: &str) -> bool {
    tag_lower == "tspan"
        || (tag_lower.starts_with("tspan")
            && tag_lower[5..].starts_with(|c: char| c.is_whitespace() || c == '/'))
}

/// 把 text 内容拆成 run：裸文字一段，每个 tspan 递归一段。
fn collect(content: &str, inherited: &str, depth_lvl: usize, out: &mut Vec<Run>) {
    if depth_lvl > MAX_TSPAN_DEPTH {
        return;
    }
    let mut text = String::new();
    let mut i = 0usize;
    let len = content.len();
    while i < len {
        let Some(lt) = content[i..].find('<').map(|p| p + i) else {
            text.push_str(&content[i..]);
            break;
        };
        text.push_str(&content[i..lt]);
        if content[lt..].starts_with("<!--") {
            i = match content[lt..].find("-->") {
                Some(e) => lt + e + 3,
                None => len,
            };
            continue;
        }
        let Some(gt) = content[lt..].find('>').map(|p| p + lt) else {
            text.push_str(&content[lt..]);
            break;
        };
        let tag = java_trim(&content[lt + 1..gt]);
        let lower = tag.to_lowercase();
        if is_tspan_open(&lower) {
            if !text.is_empty() {
                out.push(Run { attrs: inherited.to_string(), text: decode(&text) });
                text.clear();
            }
            if tag.ends_with('/') {
                i = gt + 1;
                continue;
            }
            let mut depth = 1usize;
            let mut p = gt + 1;
            let mut close: Option<(usize, usize)> = None;
            while p < len {
                let Some(nlt) = content[p..].find('<').map(|x| x + p) else { break };
                if content[nlt..].starts_with("<!--") {
                    p = match content[nlt..].find("-->") {
                        Some(e) => nlt + e + 3,
                        None => len,
                    };
                    continue;
                }
                let Some(ngt) = content[nlt..].find('>').map(|x| x + nlt) else { break };
                let raw_inner = java_trim(&content[nlt + 1..ngt]);
                let inner = raw_inner.to_lowercase();
                if is_tspan_open(&inner) && !raw_inner.ends_with('/') {
                    depth += 1;
                } else if inner == "/tspan" || (inner.starts_with("/tspan") && inner[6..].starts_with(char::is_whitespace)) {
                    depth -= 1;
                    if depth == 0 {
                        close = Some((nlt, ngt + 1));
                        break;
                    }
                }
                p = ngt + 1;
            }
            let body = match close {
                Some((s, _)) => &content[gt + 1..s],
                None => &content[gt + 1..],
            };
            let declared = if tag.chars().count() > 5 { java_trim(substring_chars(tag, 5)) } else { "" };
            let attrs = if declared.is_empty() { inherited.to_string() } else { format!("{declared} {inherited}") };
            collect(body, &attrs, depth_lvl + 1, out);
            i = match close {
                Some((_, e)) => e,
                None => len,
            };
        } else {
            i = gt + 1;
        }
    }
    if !text.is_empty() {
        out.push(Run { attrs: inherited.to_string(), text: decode(&text) });
    }
}

fn substring_chars(s: &str, n: usize) -> &str {
    match s.char_indices().nth(n) {
        Some((i, _)) => &s[i..],
        None => "",
    }
}

fn java_trim(s: &str) -> &str {
    crate::numparse::java_trim(s)
}

/// `toPathData`：展平（flatness 0.25），坐标保留两位小数。
fn to_path_data(segs: &[Seg]) -> String {
    let mut sb = String::with_capacity(256);
    for s in flatten(segs, 0.25) {
        match s {
            FlatSeg::Move(x, y) => {
                sb.push('M');
                sb.push_str(&fmt(x));
                sb.push(' ');
                sb.push_str(&fmt(y));
            }
            FlatSeg::Line(x, y) => {
                sb.push('L');
                sb.push_str(&fmt(x));
                sb.push(' ');
                sb.push_str(&fmt(y));
            }
            FlatSeg::Close => sb.push('Z'),
        }
    }
    sb
}

/// `floor(x + 0.5)`，NaN 得 0，超范围饱和。
fn java_round(v: f64) -> i64 {
    if v.is_nan() {
        return 0;
    }
    let f = v.floor();
    let r = if v - f >= 0.5 { f + 1.0 } else { f };
    r as i64
}

/// `fmt(double)`：整百就输出整数，否则 `Double.toString(scaled / 100.0)`。
fn fmt(v: f64) -> String {
    let scaled = java_round(v * 100.0);
    if scaled % 100 == 0 {
        (scaled / 100).to_string()
    } else {
        java_double_to_string(scaled as f64 / 100.0)
    }
}

/// `Double.toString`（JDK 19 起最短往返表示）：`[1e-3, 1e7)` 用普通小数，其余用 `d.dddE±n`。
pub fn java_double_to_string(d: f64) -> String {
    if d.is_nan() {
        return "NaN".into();
    }
    if d.is_infinite() {
        return if d > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    if d == 0.0 {
        return if d.is_sign_negative() { "-0.0".into() } else { "0.0".into() };
    }
    let a = d.abs();
    if (1e-3..1e7).contains(&a) {
        let s = format!("{d}");
        if s.contains('.') {
            s
        } else {
            format!("{s}.0")
        }
    } else {
        // Rust `{:e}`：最短位数，形如 1.2345e7 / 1e-5
        let s = format!("{d:e}");
        let (m, e) = s.split_once('e').unwrap();
        let m = if m.contains('.') { m.to_string() } else { format!("{m}.0") };
        format!("{m}E{e}")
    }
}

/// `attr(attrs, name, dflt)`：数值属性，去掉 mm/px 单位，pt 按 1.3333 换算。
fn attr(attrs: &str, name: &str, dflt: f32) -> f32 {
    let Some(v) = attr_str(attrs, name) else { return dflt };
    let r = if let Some(s) = v.strip_suffix("mm") {
        java_parse_float(s)
    } else if let Some(s) = v.strip_suffix("px") {
        java_parse_float(s)
    } else if let Some(s) = v.strip_suffix("pt") {
        java_parse_float(s).map(|f| f * 1.3333f32)
    } else {
        java_parse_float(&v)
    };
    r.unwrap_or(dflt)
}

fn has(attrs: &str, name: &str) -> bool {
    raw_attr(attrs, name).is_some()
}

/// `attrStr`：font-size/font-family/text-anchor/fill 再看 style 里的同名声明（后写的生效）。
fn attr_str(attrs: &str, name: &str) -> Option<String> {
    let mut value = raw_attr(attrs, name);
    if matches!(name, "font-size" | "font-family" | "text-anchor" | "fill") {
        let style = raw_attr(attrs, "style").unwrap_or_default();
        for decl in java_split(&style, ';') {
            if let Some(colon) = decl.find(':') {
                if colon > 0 && decl[..colon].trim_matches(|c: char| c <= ' ').eq_ignore_ascii_case(name) {
                    let css = java_trim(&decl[colon + 1..]);
                    if !css.is_empty() {
                        value = Some(css.to_string());
                    }
                }
            }
        }
    }
    value
}

/// 去掉末尾的空串。
fn java_split(s: &str, sep: char) -> Vec<&str> {
    let mut v: Vec<&str> = s.split(sep).collect();
    while v.len() > 1 && v.last() == Some(&"") {
        v.pop();
    }
    if v.len() == 1 && v[0].is_empty() && !s.is_empty() {
        v.clear();
    }
    v
}

/// `rawAttr`：`(?:^|\s)name\s*=\s*(["'])(.*?)\1`，不区分大小写，取第一个，值 trim。
fn raw_attr(attrs: &str, name: &str) -> Option<String> {
    let pat = format!(
        r#"(?i)(?:^|{WS}){}{WS}*={WS}*(?:"({DOT}*?)"|'({DOT}*?)')"#,
        regex::escape(name)
    );
    let re = Regex::new(&pat).ok()?;
    let c = re.captures(attrs)?;
    let v = c.get(1).or_else(|| c.get(2))?.as_str();
    Some(java_trim(v).to_string())
}

fn escape(v: &str) -> String {
    v.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;")
}

/// `stripFamily`：CSS 字体列表取第一个，去引号。
fn strip_family(family: &str) -> String {
    let first = family.split(',').next().unwrap_or("");
    let first = java_trim(first).replace(['"', '\''], "");
    if first.is_empty() {
        "Microsoft YaHei".into()
    } else {
        first
    }
}

fn decode(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// 常见子集：前后空白、正负号、小数、指数、`f`/`d` 后缀、
/// `NaN`/`Infinity`。十六进制浮点不支持（返回 None）。
pub fn java_parse_float(s: &str) -> Option<f32> {
    let t = java_trim(s);
    let body = t.strip_prefix(['+', '-']).unwrap_or(t);
    let neg = t.starts_with('-');
    if body == "NaN" {
        return Some(f32::NAN);
    }
    if body == "Infinity" {
        return Some(if neg { f32::NEG_INFINITY } else { f32::INFINITY });
    }
    let body = body.strip_suffix(['f', 'F', 'd', 'D']).unwrap_or(body);
    let b = body.as_bytes();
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
        let st = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == st {
            return None;
        }
    }
    if i != b.len() {
        return None;
    }
    let v: f32 = body.parse().ok()?;
    Some(if neg { -v } else { v })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting() {
        assert_eq!(fmt(141.0799999), "141.08");
        assert_eq!(fmt(105.0), "105");
        assert_eq!(fmt(-0.004), "0");
        assert_eq!(fmt(-1.5), "-1.5");
        assert_eq!(java_double_to_string(1.2345e7), "1.2345E7");
    }

    #[test]
    fn attrs() {
        assert_eq!(raw_attr(r#"x="130" y='105' font-size="16""#, "y").as_deref(), Some("105"));
        assert_eq!(raw_attr(r#"data-x="1" x="2""#, "x").as_deref(), Some("2"));
        assert_eq!(attr(r#"font-size="12pt""#, "font-size", 0.0), 12.0 * 1.3333);
        assert_eq!(attr_str(r#"fill="red" style="fill: blue;""#, "fill").as_deref(), Some("blue"));
        assert_eq!(java_parse_float("1.5f"), Some(1.5));
        assert_eq!(java_parse_float("abc"), None);
    }

    #[test]
    fn self_closing_and_deeply_nested_tspan_are_safe() {
        let mut runs = Vec::new();
        collect(r#"<tspan x="10"/>Hello"#, "", 0, &mut runs);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].text, "Hello");

        let deep = format!("{}A", "<tspan>".repeat(5000));
        let mut deep_runs = Vec::new();
        collect(&deep, "", 0, &mut deep_runs);
        assert!(deep_runs.len() <= MAX_TSPAN_DEPTH + 2);
    }
}
