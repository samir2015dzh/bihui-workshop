//! SVG `<text>` 到 `<path>` 的轮廓转换器。
//!
//! 解析 XML 前将 `<text ...>...</text>` 替换为对应的 `<path d="M.. L.. Z"/>`：
//! 按系统字体轮廓提取字形路径，使用自适应曲线展平（flatness 0.25 用户单位）生成折线，
//! 坐标保留两位小数写入 `d` 属性，支持 `<tspan>` 的位置偏移与字体属性继承。

use crate::css::Css;
use crate::flatten::{flatten, FlatSeg};
use crate::font::{FontLibrary, ResolvedFont, Seg};
use regex::Regex;
use std::collections::BTreeMap;
use std::sync::{OnceLock, RwLock};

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
    let mut up = Outer { src: &svg, at: 0, stack: Vec::new(), css: Css::parse(&svg) };
    text_re()
        .replace_all(&svg, |c: &regex::Captures| {
            let outer = up.layers(c.get(0).map_or(0, |m| m.start()));
            to_path(&c[1], &c[2], &outer, &up.css, fonts)
        })
        .into_owned()
}

/// 顺着源码记住现在在哪几层 `<g>` / `<svg>` 里面：字号、对齐、字体写在外层的要继承下来。
struct Outer<'a> {
    src: &'a str,
    at: usize,
    stack: Vec<String>,
    css: Css,
}

impl Outer<'_> {
    /// 走到 `to`，返回外面各层的属性（近的在前）。
    fn layers(&mut self, to: usize) -> Vec<String> {
        while self.at < to {
            let Some(lt) = self.src[self.at..to].find('<').map(|p| p + self.at) else { break };
            let rest = &self.src[lt..];
            let skip = |end: &str| rest.find(end).map_or(self.src.len(), |e| lt + e + end.len());
            if rest.starts_with("<!--") {
                self.at = skip("-->");
                continue;
            }
            if rest.starts_with("<![CDATA[") {
                self.at = skip("]]>");
                continue;
            }
            self.at = skip(">");
            let tag = self.src[lt + 1..self.at].trim_end_matches('>');
            let name = tag.trim_start_matches('/').split([' ', '\t', '\r', '\n', '/']).next().unwrap_or("");
            if !matches!(name, "g" | "svg" | "a" | "switch") {
                continue;
            }
            if tag.starts_with('/') {
                self.stack.pop();
            } else if !tag.ends_with('/') {
                self.stack.push(with_css(name, &tag[name.len()..], &self.css));
            }
        }
        self.at = self.at.max(to);
        self.stack.iter().rev().cloned().collect()
    }
}

/// 把样式表里对上的声明放进这个元素的 style（自己写的 style 排在后面，更优先）。
fn with_css(tag: &str, attrs: &str, css: &Css) -> String {
    if css.is_empty() {
        return attrs.to_string();
    }
    let (class, id) = (raw_attr(attrs, "class"), raw_attr(attrs, "id"));
    let d = css.decls(tag, |k| if k == "class" { class.as_deref() } else { id.as_deref() });
    if d.is_empty() {
        return attrs.to_string();
    }
    format!(" style=\"{d};{}\" {attrs}", raw_attr(attrs, "style").unwrap_or_default().replace('"', "'"))
}

struct Run {
    /// 从本段所在元素往外逐层的「自己声明的属性」：`[本 tspan, 父 tspan, …, <text>]`。
    /// 字体属性按这个顺序一层层找（每层里 style 优先于同名属性），就是 CSS 的继承。
    layers: Vec<String>,
    /// 这一段开头要生效的定位属性（x/y/dx/dy），由外到内。只有元素自己声明了才挪笔位置；
    /// 只给元素里的第一段文字用，后面的文字接着笔位置往下排。
    pos: Vec<String>,
    text: String,
}

fn to_path(attrs: &str, content: &str, outer: &[String], css: &Css, fonts: &FontLibrary) -> String {
    let attrs = &with_css("text", attrs, css);
    let mut layers = vec![attrs.clone()];
    layers.extend_from_slice(outer);
    let mut runs = Vec::new();
    collect(content, &layers, css, &mut Vec::new(), 0, &mut runs);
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
    // <text> 自己的 x/y/dx/dy 只定第一个字的位置；原实现每段（包括 tspan 后面的裸文字）都把
    // 笔位置重置回 <text> 的 x，tspan 继承父级 x/y 又被拉回起点，几段字叠在一起。
    let em = font_size(&layers);
    let mut pen_x = attr(attrs, "x", 0.0, em) + attr(attrs, "dx", 0.0, em);
    let mut pen_y = attr(attrs, "y", 0.0, em) + attr(attrs, "dy", 0.0, em);
    for run in &runs {
        let mut run_x = pen_x;
        let mut run_y = pen_y;
        let size = font_size(&run.layers);
        for p in &run.pos {
            if has(p, "x") {
                run_x = attr(p, "x", run_x, size);
            }
            if has(p, "y") {
                run_y = attr(p, "y", run_y, size);
            }
            run_x += attr(p, "dx", 0.0, size);
            run_y += attr(p, "dy", 0.0, size);
        }
        if run.text.is_empty() {
            pen_x = run_x;
            pen_y = run_y;
            continue;
        }
        let layers = &run.layers;
        let anchor = layered_str(layers, "text-anchor").unwrap_or_else(|| "start".into());
        let family = layered_str(layers, "font-family").unwrap_or_else(|| "Microsoft YaHei".into());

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
    // 空心字（`fill="none"` 加描边）换成路径以后没有描边了，照实写会被当成看不见的底框跳过
    let fill = attr_str(attrs, "fill").filter(|f| f != "none" && f != "transparent");
    let fill = escape(&fill.unwrap_or_else(|| "#000000".into()));
    let transform = attr_str(attrs, "transform").unwrap_or_default();
    let mut s = format!("<path d=\"{d}\" fill=\"{fill}\" stroke=\"none\"");
    if !transform.is_empty() {
        s.push_str(&format!(" transform=\"{}\"", escape(&transform)));
    }
    // 藏起来的文字换成路径以后还是藏着
    for k in ["display", "visibility"] {
        if let Some(v) = attr_str(attrs, k) {
            s.push_str(&format!(" {k}=\"{}\"", escape(&v)));
        }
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
/// `layers` 是当前元素往外的各层声明；`pending` 是还没被哪段文字用掉的定位属性。
fn collect(content: &str, layers: &[String], css: &Css, pending: &mut Vec<String>, depth_lvl: usize, out: &mut Vec<Run>) {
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
                out.push(Run { layers: layers.to_vec(), pos: std::mem::take(pending), text: decode(&text) });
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
            let mut child_layers = Vec::with_capacity(layers.len() + 1);
            child_layers.push(with_css("tspan", declared, css));
            child_layers.extend_from_slice(layers);
            // 这个 tspan 自己声明的定位排在外层还没用掉的后面；tspan 里一个字都没有的话，
            // 它的定位作废，不影响后面的文字
            let keep = pending.len();
            if !declared.is_empty() {
                pending.push(declared.to_string());
            }
            collect(body, &child_layers, css, pending, depth_lvl + 1, out);
            pending.truncate(keep);
            i = match close {
                Some((_, e)) => e,
                None => len,
            };
        } else {
            i = gt + 1;
        }
    }
    if !text.is_empty() {
        out.push(Run { layers: layers.to_vec(), pos: std::mem::take(pending), text: decode(&text) });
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

/// `attr(attrs, name, dflt)`：数值属性，去掉 mm/px 单位，pt 按 1.3333 换算；`em` 是现在的字号。
/// 每个字一个坐标的（`x="10 20 30"`）取第一个，后面的字接着往下排。
fn attr(attrs: &str, name: &str, dflt: f32, em: f32) -> f32 {
    let Some(v) = attr_str(attrs, name) else { return dflt };
    let v = v.split([' ', ',', '\t', '\r', '\n']).next().unwrap_or("");
    let r = if let Some(s) = v.strip_suffix("em") {
        java_parse_float(s).map(|f| f * em)
    } else if let Some(s) = v.strip_suffix("ex") {
        java_parse_float(s).map(|f| f * em / 2.0)
    } else if let Some(s) = v.strip_suffix("mm") {
        java_parse_float(s)
    } else if let Some(s) = v.strip_suffix("px") {
        java_parse_float(s)
    } else if let Some(s) = v.strip_suffix("pt") {
        java_parse_float(s).map(|f| f * 1.3333f32)
    } else {
        java_parse_float(v)
    };
    r.unwrap_or(dflt)
}

fn has(attrs: &str, name: &str) -> bool {
    raw_attr(attrs, name).is_some()
}

/// 字体属性按「自己 → 祖先」逐层找，第一层有声明（属性或 style）就用它。原实现把所有层的属性拼成
/// 一个字符串只认第一个 style：tspan 自己带了 style（哪怕只写了 fill），父级 style 里的
/// font-size/font-family 就丢了。
fn layered_str(layers: &[String], name: &str) -> Option<String> {
    layers.iter().find_map(|l| attr_str(l, name))
}

/// 这一层的字号：自己没写就看外层；`em`、`%` 是外层字号的几倍。都没有、写得不对是 12。
fn font_size(layers: &[String]) -> f32 {
    let Some(i) = layers.iter().position(|l| attr_str(l, "font-size").is_some()) else { return 12.0 };
    let v = attr_str(&layers[i], "font-size").unwrap_or_default();
    let up = |k: f32, s: &str| java_parse_float(s).map_or(12.0, |f| f * k * font_size(&layers[i + 1..]));
    let size = if let Some(s) = v.strip_suffix("rem") {
        java_parse_float(s).map_or(12.0, |f| f * 16.0)
    } else if let Some(s) = v.strip_suffix("em") {
        up(1.0, s)
    } else if let Some(s) = v.strip_suffix('%') {
        up(0.01, s)
    } else {
        attr(&layers[i], "font-size", 12.0, 12.0)
    };
    if size.is_nan() || size <= 0.0 { 12.0 } else { size }
}

/// `attrStr`：font-size/font-family/text-anchor/fill 再看 style 里的同名声明（后写的生效）。
fn attr_str(attrs: &str, name: &str) -> Option<String> {
    let mut value = raw_attr(attrs, name);
    if matches!(name, "font-size" | "font-family" | "text-anchor" | "fill" | "display" | "visibility") {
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

/// 找某个属性的正则，按属性名留着：名字一共十来个，图纸里的文字却有几千条，每次现编要占掉大半时间。
fn attr_re(name: &str) -> Option<&'static Regex> {
    static SEEN: RwLock<BTreeMap<String, Option<&'static Regex>>> = RwLock::new(BTreeMap::new());
    if let Some(r) = SEEN.read().unwrap_or_else(|e| e.into_inner()).get(name) {
        return *r;
    }
    let pat = format!(
        r#"(?i)(?:^|{WS}){}{WS}*={WS}*(?:"({DOT}*?)"|'({DOT}*?)')"#,
        regex::escape(name)
    );
    let mut seen = SEEN.write().unwrap_or_else(|e| e.into_inner());
    *seen.entry(name.into()).or_insert_with(|| Regex::new(&pat).ok().map(|r| &*Box::leak(Box::new(r))))
}

/// `rawAttr`：`(?:^|\s)name\s*=\s*(["'])(.*?)\1`，不区分大小写，取第一个，值 trim。
fn raw_attr(attrs: &str, name: &str) -> Option<String> {
    let c = attr_re(name)?.captures(attrs)?;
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
    // `&#45;`、`&#x4E2D;`
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("&#") {
        out.push_str(&rest[..i]);
        let t = &rest[i + 2..];
        let c = t.find(';').filter(|&e| e <= 8).and_then(|e| {
            let n = match t[..e].strip_prefix(['x', 'X']) {
                Some(h) => u32::from_str_radix(h, 16).ok()?,
                None => t[..e].parse().ok()?,
            };
            Some((char::from_u32(n)?, e))
        });
        match c {
            Some((c, e)) => {
                // `&#38;lt;` 里的 & 不能再和后面的字凑成别的；不换行空格当普通空格
                match c {
                    '&' => out.push_str("&amp;"),
                    '\u{A0}' => out.push(' '),
                    c => out.push(c),
                }
                rest = &t[e + 1..];
            }
            None => {
                out.push_str("&#");
                rest = t;
            }
        }
    }
    out.push_str(rest);
    out.replace("&lt;", "<")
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
        assert_eq!(attr(r#"font-size="12pt""#, "font-size", 0.0, 12.0), 12.0 * 1.3333);
        assert_eq!(attr_str(r#"fill="red" style="fill: blue;""#, "fill").as_deref(), Some("blue"));
        assert_eq!(java_parse_float("1.5f"), Some(1.5));
        assert_eq!(java_parse_float("abc"), None);
    }

    #[test]
    fn self_closing_and_deeply_nested_tspan_are_safe() {
        let mut runs = Vec::new();
        collect(r#"<tspan x="10"/>Hello"#, &[String::new()], &Css::default(), &mut Vec::new(), 0, &mut runs);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].text, "Hello");

        let deep = format!("{}A", "<tspan>".repeat(5000));
        let mut deep_runs = Vec::new();
        collect(&deep, &[String::new()], &Css::default(), &mut Vec::new(), 0, &mut deep_runs);
        assert!(deep_runs.len() <= MAX_TSPAN_DEPTH + 2);
    }

    #[test]
    fn tspan_only_moves_pen_when_it_declares_position() {
        let mut runs = Vec::new();
        let text_attrs = r#"x="20" y="150" font-size="12""#.to_string();
        collect(r#"中文<tspan dx="3" font-size="8">小</tspan> 尾巴"#, &[text_attrs], &Css::default(), &mut Vec::new(), 0, &mut runs);
        assert_eq!(runs.len(), 3);
        // <text> 的 x/y 已经用作起始笔位置，裸文字不再重置
        assert!(runs[0].pos.is_empty());
        // tspan 只带自己声明的 dx，不带父级 x/y
        assert_eq!(runs[1].pos, vec![r#"dx="3" font-size="8""#.to_string()]);
        assert!(!has(&runs[1].pos[0], "x"));
        // tspan 后面的裸文字接着笔位置排
        assert!(runs[2].pos.is_empty());
        assert_eq!(font_size(&runs[1].layers), 8.0);
        assert_eq!(font_size(&runs[2].layers), 12.0);
    }

    #[test]
    fn tspan_style_does_not_hide_parent_style_font() {
        let mut runs = Vec::new();
        let text_attrs = r#"style="font-size:20px;font-family:SimSun""#.to_string();
        collect(r#"A<tspan style="fill:red">B</tspan><tspan font-size="9">C</tspan>"#, &[text_attrs], &Css::default(), &mut Vec::new(), 0, &mut runs);
        assert_eq!(runs.len(), 3);
        // 自己 style 里没写字号，就往外找到父级 style 里的
        assert_eq!(font_size(&runs[1].layers), 20.0);
        assert_eq!(layered_str(&runs[1].layers, "font-family").as_deref(), Some("SimSun"));
        assert_eq!(layered_str(&runs[1].layers, "fill").as_deref(), Some("red"));
        // 自己的属性比继承来的 style 优先
        assert_eq!(font_size(&runs[2].layers), 9.0);
    }

    #[test]
    fn tspan_runs_are_laid_out_one_after_another() {
        // 三段字依次排开，不叠在同一个起点：轮廓的最右点应该随段数增加
        let fonts = FontLibrary::system();
        let one = rewrite(r#"<svg><text x="10" y="50" font-size="20">AB</text></svg>"#, fonts);
        let three = rewrite(r#"<svg><text x="10" y="50" font-size="20">AB<tspan>CD</tspan>EF</text></svg>"#, fonts);
        let max_x = |s: &str| -> f32 {
            let d = s.split("d=\"").nth(1).unwrap_or("").split('"').next().unwrap_or("");
            d.split(['M', 'L', 'Z'])
                .filter_map(|p| p.split_whitespace().next()?.parse::<f32>().ok())
                .fold(f32::MIN, f32::max)
        };
        if one.contains("<path") {
            assert!(max_x(&three) > max_x(&one) + 20.0, "{one}\n{three}");
        }
    }
}
