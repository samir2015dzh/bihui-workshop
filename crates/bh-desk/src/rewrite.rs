//! 识图识文转手写（17）、手写笔记换成自己的字（18）、一键排版（22）共用的后端。
//!
//! 识别结果先变成「改写稿」（每行每个字可以改字、选手写 / 保留原形 / 不写），
//! 再按「原位重写」或「自动排版」排成一组元素：文字框（手写）、公式、线稿（图形和保留原形的字）。
//! 插入时只记一步撤销，插好的元素自成一组。

use crate::multi::{next_group, GROUP};
use crate::{mm2px, paths_to_polylines, px2mm, render_excel_snapshot, text_element, ExcelCanvasSnapshot, SharedState, UpsertTextReq};
use bh_config::model::LineAlign;
use bh_config::template::Element;
use bh_image::lineart::{convert, preset, LineArtOpts};
use bh_image::RasterCanvas;
use bh_layout::layout::Ctx;
use bh_layout::page::load_text;
use bh_layout::Rngs;
use bh_ocr::lines::{Region, Slant};
use bh_ocr::OcrDoc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map};

/// 一个字怎么处理。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Way {
    /// 换成手写字。
    #[default]
    Hand,
    /// 保留原来的样子：按原图描成线稿。
    Keep,
    /// 不写。
    Skip,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RChar {
    pub text: String,
    /// 原图像素。
    pub bbox: [f32; 4],
    pub conf: f32,
    pub way: Way,
    /// 手工改过：和原图上的字不一样了，字体里没有时不能拿原图的样子顶替。
    #[serde(default)]
    pub edited: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RLine {
    pub chars: Vec<RChar>,
    pub bbox: [f32; 4],
    /// 公式行：LaTeX。
    pub formula: Option<String>,
    /// 斜着写的行；这时 `bbox` 和每个字的 `bbox` 都是原图里的外框。
    #[serde(default)]
    pub slant: Option<Slant>,
    /// 没对上位置：不照着它擦原图。
    #[serde(default)]
    pub adrift: bool,
}

impl RLine {
    pub fn text(&self) -> String {
        if let Some(f) = &self.formula {
            return format!("${f}$");
        }
        self.chars.iter().map(|c| c.text.as_str()).collect()
    }

    /// 斜行转平以后的框，别的行就是 `bbox`。
    pub fn flat(&self) -> [f32; 4] {
        self.slant.map_or(self.bbox, |s| s.flat())
    }

    /// 斜行转平了排（每个字的框也转平）。
    fn upright(&self) -> std::borrow::Cow<'_, RLine> {
        let Some(s) = self.slant else { return std::borrow::Cow::Borrowed(self) };
        let mut l = self.clone();
        l.bbox = s.flat();
        l.chars.iter_mut().for_each(|c| c.bbox = s.flatten(c.bbox));
        l.slant = None;
        std::borrow::Cow::Owned(l)
    }

    /// 按宽度平均分字；斜行在转平的框里分，再放回原图。
    fn split(&self, ts: Vec<String>, conf: f32) -> Vec<RChar> {
        let mut cs = even_split(ts, self.flat(), conf);
        self.back(&mut cs);
        cs
    }

    /// 转平的字框放回原图（给外框）。
    fn back(&self, cs: &mut [RChar]) {
        if let Some(s) = self.slant {
            cs.iter_mut().for_each(|c| c.bbox = s.part(c.bbox).hull());
        }
    }

    pub fn conf(&self) -> f32 {
        if self.chars.is_empty() {
            return 1.0;
        }
        self.chars.iter().map(|c| c.conf).fold(1.0, f32::min)
    }
}

/// 看起来是公式：云端用 `$…$` 包着，或者有 LaTeX 命令。
pub fn as_formula(text: &str) -> Option<String> {
    let t = text.trim();
    let inner = t.strip_prefix("$$").and_then(|s| s.strip_suffix("$$")).or_else(|| t.strip_prefix('$').and_then(|s| s.strip_suffix('$')));
    if let Some(s) = inner.filter(|s| !s.contains('$')) {
        return Some(s.trim().to_string());
    }
    let cmds = ["\\frac", "\\sqrt", "\\sum", "\\int", "\\alpha", "\\beta", "\\theta", "\\pi", "\\times", "\\cdot", "\\le", "\\ge"];
    let latin = t.chars().all(|c| c.is_ascii() || "×÷±≤≥≠≈∞°".contains(c));
    (latin && cmds.iter().any(|c| t.contains(c))).then(|| t.to_string())
}

/// 行内公式：一个「字」是 `$…$`（中文里夹着的公式，整个公式占一格）。
pub fn inline_formula(t: &str) -> Option<&str> {
    let s = t.strip_prefix('$')?.strip_suffix('$')?;
    (!s.trim().is_empty() && !s.contains('$')).then_some(s)
}

/// 有的模型用 `\\( … \\)` 包行内公式，统一换成 `$…$`。
fn norm(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains("\\(") && text.contains("\\)") {
        text.replace("\\(", "$").replace("\\)", "$").into()
    } else {
        text.into()
    }
}

/// 一行里有没有夹着 `$…$`（整行是公式的不算）。
fn has_inline(text: &str) -> bool {
    as_formula(text).is_none() && tokens(text).iter().any(|t| inline_formula(t).is_some())
}

/// 把一行拆成「字」：`$…$` 整个算一个，其余每个字符一个。落单的 `$` 当普通字符。
fn tokens(text: &str) -> Vec<String> {
    let cs: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < cs.len() {
        if cs[i] == '$' {
            if let Some(k) = cs[i + 1..].iter().position(|c| *c == '$').filter(|k| *k > 0) {
                out.push(cs[i..=i + 1 + k].iter().collect());
                i += k + 2;
                continue;
            }
        }
        out.push(cs[i].to_string());
        i += 1;
    }
    out
}

/// 一个「字」占多宽（汉字算 1）：半角字半格，公式按排出来的实际宽度。
fn weight(t: &str) -> f32 {
    if let Some(f) = inline_formula(t) {
        return bh_formula::outline_mm(f, 10.0).map_or(f.chars().count() as f32 * 0.55, |o| (o.width / 10.0) as f32).max(0.5);
    }
    if t.is_ascii() {
        0.55
    } else {
        1.0
    }
}

/// 按宽度把一行平均分给每个字（没有逐字框时用）。半角字占半格，行内公式按实际宽度占一格。
fn even_split(ts: Vec<String>, b: [f32; 4], conf: f32) -> Vec<RChar> {
    let ws: Vec<f32> = ts.iter().map(|t| weight(t)).collect();
    let total: f32 = ws.iter().sum::<f32>().max(0.1);
    let mut x = b[0];
    ts.into_iter()
        .zip(ws)
        .map(|(t, wt)| {
            let w = (b[2] - b[0]) * wt / total;
            let way = if t.trim().is_empty() { Way::Skip } else { Way::Hand };
            let r = RChar { text: t, bbox: [x, b[1], x + w, b[3]], conf, way, edited: false };
            x += w;
            r
        })
        .collect()
}

/// 公式里有几个因子：`2x`、`RC` 是两个，`U_1`、`12.5`、`\mathrm{min}` 是一个。
fn factors(raw: &str) -> usize {
    let cs: Vec<char> = raw.chars().collect();
    let skip = |mut i: usize| {
        if cs.get(i) != Some(&'{') {
            return i + 1;
        }
        let mut depth = 0;
        while i < cs.len() {
            depth += i32::from(cs[i] == '{') - i32::from(cs[i] == '}');
            i += 1;
            if depth == 0 {
                break;
            }
        }
        i
    };
    let (mut i, mut n) = (0, 0);
    while i < cs.len() {
        let st = i;
        i += 1;
        match cs[st] {
            '_' | '^' => i = skip(i),
            '\\' => {
                while i < cs.len() && cs[i].is_ascii_alphabetic() {
                    i += 1;
                }
                let name: String = cs[st + 1..i].iter().collect();
                if matches!(name.as_str(), "text" | "mathrm") {
                    i = skip(i);
                }
                n += usize::from(!matches!(name.as_str(), "" | "left" | "right" | "quad" | "circ"));
            }
            c if c.is_ascii_digit() => {
                while i < cs.len() && (cs[i].is_ascii_digit() || cs[i] == '.') {
                    i += 1;
                }
                n += 1;
            }
            c => n += usize::from(c.is_alphabetic()),
        }
    }
    n
}

/// 自动排版时把简单的行内公式写成一行（`\frac{U}{R}` → `U/R`，`U_1` → `U1`）；有上标、根号这类写不成一行的给 `None`。
pub fn linear(latex: &str) -> Option<String> {
    fn group(cs: &[char], i: &mut usize) -> Option<String> {
        // 读一个参数：{…} 或单个字符
        while *i < cs.len() && cs[*i] == ' ' {
            *i += 1;
        }
        if *i >= cs.len() {
            return None;
        }
        if cs[*i] == '{' {
            let mut depth = 0;
            let start = *i + 1;
            while *i < cs.len() {
                match cs[*i] {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            let inner: String = cs[start..*i].iter().collect();
                            *i += 1;
                            return conv(&inner);
                        }
                    }
                    _ => {}
                }
                *i += 1;
            }
            return None;
        }
        // 单个字符，或者一个命令（\\circ）
        let st = *i;
        *i += 1;
        if cs[st] == '\\' {
            while *i < cs.len() && cs[*i].is_ascii_alphabetic() {
                *i += 1;
            }
        }
        conv(&cs[st..*i].iter().collect::<String>())
    }
    fn conv(s: &str) -> Option<String> {
        let words: &[(&str, &str)] = &[
            ("times", "×"), ("cdot", "·"), ("div", "÷"), ("pm", "±"), ("le", "≤"), ("leq", "≤"), ("ge", "≥"), ("geq", "≥"), ("ne", "≠"), ("neq", "≠"),
            ("approx", "≈"), ("infty", "∞"), ("circ", "°"), ("alpha", "α"), ("beta", "β"), ("gamma", "γ"), ("delta", "δ"), ("theta", "θ"), ("lambda", "λ"),
            ("mu", "μ"), ("pi", "π"), ("rho", "ρ"), ("sigma", "σ"), ("omega", "ω"), ("Omega", "Ω"), ("Delta", "Δ"), ("left", ""), ("right", ""), ("quad", " "), ("text", ""), ("mathrm", ""),
        ];
        let cs: Vec<char> = s.chars().collect();
        let mut out = String::new();
        let mut i = 0;
        while i < cs.len() {
            match cs[i] {
                '\\' => {
                    let st = i + 1;
                    let mut j = st;
                    while j < cs.len() && cs[j].is_ascii_alphabetic() {
                        j += 1;
                    }
                    let name: String = cs[st..j].iter().collect();
                    i = j;
                    if name.is_empty() {
                        // `\%`、`\{` 写出那个符号；`\,`、`\;` 这类是空白
                        if let Some(c) = cs.get(i).filter(|c| "%{}&_#$".contains(**c)) {
                            out.push(*c);
                        }
                        i += 1;
                        continue;
                    }
                    if name == "frac" {
                        let a = group(&cs, &mut i)?;
                        let st = i;
                        let b = group(&cs, &mut i)?;
                        let raw: String = cs[st..i].iter().collect();
                        let rest = conv(&cs[i..].iter().collect::<String>())?;
                        let wrap = |t: &str, many: bool| if t.chars().count() > 1 && (many || t.contains(['+', '-', '×', '·', '÷', '±'])) { format!("({t})") } else { t.to_string() };
                        let (a, b) = (wrap(&a, false), wrap(&b, factors(&raw) > 1));
                        let (prev, next) = (out.trim_end().chars().last(), rest.trim_start().chars().next());
                        // 写成一行会认错的不写：分式套分式；`2½` 成了 `21/2`；`½x` 成了 `1/2x`
                        if a.contains('/') || b.contains('/')
                            || a.starts_with(|c: char| c.is_ascii_digit()) && prev.is_some_and(char::is_alphanumeric)
                            || next.is_some_and(|c| c.is_ascii_digit() || !b.ends_with(')') && (c.is_alphanumeric() || c == '('))
                        {
                            return None;
                        }
                        out.push_str(&format!("{a}/{b}{rest}"));
                        return Some(out);
                    } else if let Some((_, v)) = words.iter().find(|(k, _)| *k == name) {
                        out.push_str(v);
                    } else {
                        return None;
                    }
                }
                '_' => {
                    i += 1;
                    out.push_str(&group(&cs, &mut i)?);
                }
                '^' => {
                    i += 1;
                    // 只认度数符号
                    let g = group(&cs, &mut i)?;
                    if g != "°" {
                        return None;
                    }
                    out.push('°');
                }
                '{' | '}' => i += 1,
                c => {
                    out.push(c);
                    i += 1;
                }
            }
        }
        Some(out)
    }
    conv(latex.trim()).map(|s| s.replace(' ', ""))
}

/// 识别结果 → 改写稿。只找了框没有字的行整行保留原形。
pub fn from_doc(d: &OcrDoc) -> Vec<RLine> {
    // 一般的行高：夹着分数的行会被分子、分母撑高，里面的普通字还是按一般行高算
    let mut hs: Vec<f32> = d.lines.iter().filter(|l| !l.text.contains('$') && !l.text.contains("\\(") && !l.text.trim().is_empty()).map(|l| l.bbox[3] - l.bbox[1]).collect();
    hs.sort_by(f32::total_cmp);
    let mh = hs.get(hs.len() / 2).copied();
    d.lines
        .iter()
        .map(|l| {
            let text = norm(&l.text);
            let mut r = RLine { bbox: l.bbox, slant: l.slant, adrift: l.adrift, ..Default::default() };
            if let Some(f) = as_formula(&text) {
                r.formula = Some(f);
                return r;
            }
            if l.text.trim().is_empty() {
                r.chars = vec![RChar { text: String::new(), bbox: l.bbox, conf: 0.0, way: Way::Keep, edited: false }];
                return r;
            }
            let n = l.text.chars().filter(|c| !c.is_whitespace()).count();
            r.chars = if has_inline(&text) {
                // 夹着公式的行：逐字框是按源码字符切的，不准，按实际宽度重分
                let mut cs = r.split(tokens(&text), l.conf);
                if let Some(mh) = mh.filter(|mh| l.slant.is_none() && l.bbox[3] - l.bbox[1] > 1.4 * mh) {
                    let cy = (l.bbox[1] + l.bbox[3]) / 2.0;
                    for c in cs.iter_mut().filter(|c| inline_formula(&c.text).is_none()) {
                        c.bbox[1] = cy - mh / 2.0;
                        c.bbox[3] = cy + mh / 2.0;
                    }
                }
                cs
            } else if l.chars.iter().filter(|c| !c.text.trim().is_empty()).count() == n {
                // 逐字框里没有空格：照文字把空格补回去，占前后两个字之间的缝
                let mut it = l.chars.iter().filter(|c| !c.text.trim().is_empty()).peekable();
                let mut prev = [l.bbox[0], l.bbox[1], l.bbox[0], l.bbox[3]];
                l.text
                    .chars()
                    .filter_map(|t| {
                        if t.is_whitespace() {
                            let x1 = it.peek().map_or(l.bbox[2], |c| c.bbox[0]).max(prev[2]);
                            return Some(RChar { text: t.to_string(), bbox: [prev[2], prev[1], x1, prev[3]], conf: 1.0, way: Way::Skip, edited: false });
                        }
                        let c = it.next()?;
                        prev = c.bbox;
                        Some(RChar { text: c.text.clone(), bbox: c.bbox, conf: c.conf, way: Way::Hand, edited: false })
                    })
                    .collect()
            } else {
                r.split(tokens(&l.text), l.conf)
            };
            r
        })
        .collect()
}

/// 改了一行的字以后重新分字框：前后没动的字留着原来的框、把握和处理方式，只有改动的那几个字算新的。
pub fn retext(line: &mut RLine, text: &str) {
    let text = &*norm(text);
    if let Some(f) = as_formula(text) {
        line.formula = Some(f);
        line.chars.clear();
        return;
    }
    line.formula = None;
    let new = tokens(text);
    let old = std::mem::take(&mut line.chars);
    let pre = old.iter().zip(&new).take_while(|(a, b)| a.text == **b).count();
    let suf = old[pre..].iter().rev().zip(new[pre..].iter().rev()).take_while(|(a, b)| a.text == **b).count();
    let mid: Vec<String> = new[pre..new.len() - suf].to_vec();
    let fresh = |t: &String, bbox: [f32; 4]| RChar { text: t.clone(), bbox, conf: 1.0, way: if t.trim().is_empty() { Way::Skip } else { Way::Hand }, edited: true };
    let gone = &old[pre..old.len() - suf];
    if mid.len() == gone.len() {
        // 一个换一个：位置不动
        line.chars = old[..pre].to_vec();
        line.chars.extend(mid.iter().zip(gone).map(|(t, c)| fresh(t, c.bbox)));
        line.chars.extend_from_slice(&old[old.len() - suf..]);
        return;
    }
    if mid.is_empty() {
        line.chars = old[..pre].iter().chain(&old[old.len() - suf..]).cloned().collect();
        return;
    }
    // 改动的几个字放在前后没动的字之间；地方不够就向两边各借一个字的位置，再不够就整行重分
    let flat = |c: &RChar| line.slant.map_or(c.bbox, |s| s.flatten(c.bbox));
    let same_row = |a: [f32; 4], b: [f32; 4]| b[1] < a[3] && a[1] < b[3] && b[0] >= a[0];
    let lb = line.flat();
    let mut chars: Option<Vec<RChar>> = None;
    for lend in 0..=1usize {
        let (p, q) = (pre.saturating_sub(lend), suf.saturating_sub(lend));
        if (p, q) == (pre, suf) && lend > 0 {
            break;
        }
        let a = if p > 0 { Some(flat(&old[p - 1])) } else { None };
        let b = if q > 0 { Some(flat(&old[old.len() - q])) } else { None };
        if let (Some(a), Some(b)) = (a, b) {
            if !same_row(a, b) {
                break;
            }
        }
        let y = a.or(b).unwrap_or(lb);
        // 行尾加字：照行高往后排，可以超出原来的行框
        let ts: Vec<String> = new[p..new.len() - q].to_vec();
        let need: f32 = ts.iter().map(|t| weight(t)).sum::<f32>() * (y[3] - y[1]);
        let x0 = a.map_or(lb[0], |a| a[2]);
        let x1 = match b {
            Some(b) => b[0],
            None => lb[2].max(x0 + need),
        };
        if x1 - x0 < 0.6 * need {
            continue;
        }
        let mut cs = even_split(ts, [x0, y[1], x1, y[3]], 1.0);
        line.back(&mut cs);
        // 借来位置的字还是原来的字
        let n = cs.len();
        for (k, c) in cs.iter_mut().enumerate() {
            let from = if k < pre - p { Some(&old[p + k]) } else if k + (suf - q) >= n { Some(&old[old.len() - q - (n - k)]) } else { None };
            match from {
                Some(o) => *c = RChar { bbox: c.bbox, ..o.clone() },
                None => *c = fresh(&c.text, c.bbox),
            }
        }
        chars = Some(old[..p].iter().cloned().chain(cs).chain(old[old.len() - q..].iter().cloned()).collect());
        break;
    }
    line.chars = chars.unwrap_or_else(|| {
        let n = new.len();
        let mut cs = line.split(new.clone(), 1.0);
        for (k, c) in cs.iter_mut().enumerate() {
            let from = if k < pre { Some(&old[k]) } else if k >= n - suf { Some(&old[old.len() - (n - k)]) } else { None };
            match from {
                Some(o) => *c = RChar { bbox: c.bbox, ..o.clone() },
                None => c.edited = true,
            }
        }
        cs
    });
}

/// 把第 `i` 行和下一行并成一行。
/// 第 `i` 行回到刚识别出来的样子。并过的行拆回几行；挨着的别的行不算进来
/// （以前只要框碰到就算，行挨得近时会把上下两行又插一遍，写出来重叠）。
pub fn restore(lines: &mut Vec<RLine>, i: usize, orig: &[RLine]) {
    let Some(b) = lines.get(i).map(|l| l.bbox) else { return };
    let area = |a: [f32; 4], b: [f32; 4]| (a[2].min(b[2]) - a[0].max(b[0])).max(0.0) * (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
    let back: Vec<RLine> = orig
        .iter()
        .filter(|o| {
            let c = [(o.bbox[0] + o.bbox[2]) / 2.0, (o.bbox[1] + o.bbox[3]) / 2.0];
            let mine = area(o.bbox, b);
            let inside = c[0] >= b[0] && c[0] <= b[2] && c[1] >= b[1] && c[1] <= b[3];
            // 斜行的外框会盖住邻行：原来那一行归和它重合得最多的那一行
            let full = |l: &RLine| area(o.bbox, l.bbox) / ((l.bbox[2] - l.bbox[0]) * (l.bbox[3] - l.bbox[1])).max(1.0);
            inside && mine > 0.0 && lines.iter().enumerate().all(|(k, l)| k == i || area(o.bbox, l.bbox) < mine || area(o.bbox, l.bbox) == mine && full(l) <= full(&lines[i]))
        })
        .cloned()
        .collect();
    if !back.is_empty() {
        lines.splice(i..=i, back);
    }
}

pub fn merge_next(lines: &mut Vec<RLine>, i: usize) -> bool {
    if i + 1 >= lines.len() || lines[i].formula.is_some() || lines[i + 1].formula.is_some() {
        return false;
    }
    let b = lines.remove(i + 1);
    let a = &mut lines[i];
    a.chars.extend(b.chars);
    // 并起来就不是一条斜行了，字框都是原图里的位置，按平的写
    a.slant = None;
    a.adrift |= b.adrift;
    a.bbox = [a.bbox[0].min(b.bbox[0]), a.bbox[1].min(b.bbox[1]), a.bbox[2].max(b.bbox[2]), a.bbox[3].max(b.bbox[3])];
    true
}

/// 原图像素到页面毫米：`mm = px * k + o`。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    pub k: f32,
    pub o: [f32; 2],
}

/// 拉正过的纸（知道宽度）按真实大小放在左上角；别的图缩到纸面里（留 10 毫米边），水平居中。
pub fn fit(w: u32, h: u32, width_mm: Option<f32>, page: [f32; 2]) -> Fit {
    if let Some(mm) = width_mm.filter(|m| *m > 1.0) {
        return Fit { k: mm / w.max(1) as f32, o: [0.0, 0.0] };
    }
    let k = ((page[0] - 20.0) / w.max(1) as f32).min((page[1] - 20.0) / h.max(1) as f32);
    Fit { k, o: [(page[0] - w as f32 * k) / 2.0, 10.0] }
}

/// 斜着写：排好以后整块绕 `at`（页面毫米）顺时针转 `deg` 度。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Turn {
    pub deg: f32,
    pub at: [f32; 2],
}

/// 排出来的一块。坐标是页面毫米（元素左上角）。
#[derive(Clone, Debug, PartialEq)]
pub enum Piece {
    /// `fit` 有值时（原位重写）按原字的墨迹框（毫米）量着调字号、字距，再对齐过去；`tune` 是之后再乘的字号倍数和加的字距。
    Text { text: String, x: f32, y: f32, w: f32, size: f32, space: f32, center: bool, fit: Option<[f32; 4]>, tune: [f32; 2], turn: Option<Turn> },
    Formula { latex: String, x: f32, y: f32, size: f32 },
    /// 线稿：折线已经是页面毫米。
    Lines { polys: Vec<Vec<[f32; 2]>>, name: String },
}

/// 字的大小：印刷字的墨大约占字号的九成，行框上下还留了一点边。
fn size_of(h_px: f32, k: f32) -> f32 {
    (h_px * k * 0.86).max(1.5)
}

/// 选项。
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Opts {
    /// 图形（不是字的墨迹）也描成线稿。
    pub graphics: bool,
    /// 字距调整（毫米，加在算出来的字距上）。
    pub space_adj: f32,
    /// 字号调整（倍数）。
    pub size_k: f32,
    /// 线稿预设（`bh_image::lineart::PRESETS` 的序号）。
    pub art: usize,
}

impl Default for Opts {
    fn default() -> Self {
        Opts { graphics: true, space_adj: 0.0, size_k: 1.0, art: 1 }
    }
}

/// 穿过字框的长线（箭头、连线、划线）：擦字以前先找出从框一边进、另一边出的线，擦完再用直线接上，免得线在字框处断开。
/// 返回每座「桥」的两头（像素）、线宽和颜色。
#[allow(clippy::type_complexity)]
fn bridges(gray: &[u8], wu: usize, hu: usize, boxes: &[(usize, usize, usize, usize)], thr: u8) -> Vec<([f32; 2], [f32; 2], f32, u8)> {
    // 挨着的字框并成一块（一行字算一块）
    let mut rects: Vec<[i64; 4]> = boxes.iter().map(|&(a, b, c, d)| [a as i64 - 2, b as i64 - 2, c as i64 + 2, d as i64 + 2]).collect();
    loop {
        let mut merged = false;
        'outer: for i in 0..rects.len() {
            for j in i + 1..rects.len() {
                let (a, b) = (rects[i], rects[j]);
                if a[0] <= b[2] && b[0] <= a[2] && a[1] <= b[3] && b[1] <= a[3] {
                    rects[i] = [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])];
                    rects.remove(j);
                    merged = true;
                    break 'outer;
                }
            }
        }
        if !merged {
            break;
        }
    }
    let (w, h) = (wu as i64, hu as i64);
    let rects: Vec<[i64; 4]> = rects.into_iter().map(|r| [r[0].max(0), r[1].max(0), r[2].min(w), r[3].min(h)]).filter(|r| r[2] > r[0] && r[3] > r[1]).collect();
    let mut boxed = vec![false; wu * hu];
    for r in &rects {
        for y in r[1]..r[3] {
            boxed[(y * w + r[0]) as usize..(y * w + r[2]) as usize].fill(true);
        }
    }
    let ink = |x: i64, y: i64| x >= 0 && y >= 0 && x < w && y < h && !boxed[(y * w + x) as usize] && gray[(y * w + x) as usize] < thr;
    let mut out = Vec::new();
    let mut seen = vec![0u32; wu * hu];
    let mut stamp = 0u32;
    for r in &rects {
        let bh = (r[3] - r[1]).min(r[2] - r[0]).max(1);
        // 框外一圈，顺时针
        let (x0, y0, x1, y1) = (r[0] - 1, r[1] - 1, r[2], r[3]);
        let mut ring: Vec<(i64, i64)> = Vec::new();
        ring.extend((x0..=x1).map(|x| (x, y0)));
        ring.extend((y0 + 1..=y1).map(|y| (x1, y)));
        ring.extend((x0..x1).rev().map(|x| (x, y1)));
        ring.extend((y0 + 1..y1).rev().map(|y| (x0, y)));
        let on: Vec<bool> = ring.iter().map(|&(x, y)| ink(x, y)).collect();
        let n = on.len();
        if n == 0 || on.iter().all(|v| *v) {
            continue;
        }
        // 从一个空白处开始数连续的墨点
        let start = on.iter().position(|v| !v).unwrap_or(0);
        let mut runs: Vec<Vec<usize>> = Vec::new();
        let mut cur: Vec<usize> = Vec::new();
        for k in 1..=n {
            let i = (start + k) % n;
            if on[i] {
                cur.push(i);
            } else if !cur.is_empty() {
                runs.push(std::mem::take(&mut cur));
            }
        }
        // 每头：位置、线宽、颜色、往外的走向
        let mut ends: Vec<([f32; 2], f32, u8, [f32; 2])> = Vec::new();
        for run in runs {
            let (sx, sy) = ring[run[run.len() / 2]];
            // 往外顺着墨走，走得够远才算长线
            stamp += 1;
            let mut st = vec![(sx, sy)];
            seen[(sy * w + sx) as usize] = stamp;
            // 走得最远多远；离起点一个行高以内的墨点算走向
            let near_r = bh.max(10) as f32;
            let (mut far, mut sum, mut cnt) = (0f32, [0f32; 2], 0f32);
            let mut count = 0;
            while let Some((x, y)) = st.pop() {
                count += 1;
                if count > 40000 {
                    break;
                }
                let (dx, dy) = ((x - sx) as f32, (y - sy) as f32);
                let d = dx.hypot(dy);
                far = far.max(d);
                if d <= near_r {
                    sum[0] += dx;
                    sum[1] += dy;
                    cnt += 1.0;
                }
                for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1), (1, 1), (1, -1), (-1, 1), (-1, -1)] {
                    let (nx, ny) = (x + dx, y + dy);
                    if ink(nx, ny) && seen[(ny * w + nx) as usize] != stamp {
                        seen[(ny * w + nx) as usize] = stamp;
                        st.push((nx, ny));
                    }
                }
            }
            // 字的笔画伸出框一点点不算，要真是一条长线
            if far < (bh as f32).max(15.0) || cnt < 1.0 {
                continue;
            }
            let m = (sum[0] / cnt).hypot(sum[1] / cnt).max(1e-3);
            let dir = [sum[0] / cnt / m, sum[1] / cnt / m];
            let dark = run.iter().map(|&i| gray[(ring[i].1 * w + ring[i].0) as usize]).min().unwrap_or(0);
            ends.push(([sx as f32, sy as f32], (run.len() as f32).clamp(2.0, (bh as f32 * 0.25).max(2.0)), dark, dir));
        }
        // 两两配对：两头要在一条直线上（各自往外的走向和连线反着、偏差不到约 25°），最直的先配
        loop {
            let mut best: Option<(usize, usize, f32)> = None;
            for i in 0..ends.len() {
                for j in i + 1..ends.len() {
                    let (a, b) = (&ends[i], &ends[j]);
                    let v = [b.0[0] - a.0[0], b.0[1] - a.0[1]];
                    let l = v[0].hypot(v[1]).max(1e-3);
                    let u = [v[0] / l, v[1] / l];
                    // a 往外走是背着 b 的方向，b 往外走是背着 a 的方向
                    let ca = -(a.3[0] * u[0] + a.3[1] * u[1]);
                    let cb = b.3[0] * u[0] + b.3[1] * u[1];
                    let s = ca.min(cb);
                    if s > 0.9 && best.is_none_or(|x| s > x.2) {
                        best = Some((i, j, s));
                    }
                }
            }
            let Some((i, j, _)) = best else { break };
            let b = ends.remove(j);
            let a = ends.remove(i);
            out.push((a.0, b.0, (a.1 + b.1) / 2.0, a.2.max(b.2)));
        }
    }
    out
}

/// 在灰度图上画一条粗直线。
fn draw_line(gray: &mut [u8], wu: usize, hu: usize, a: [f32; 2], b: [f32; 2], width: f32, v: u8) {
    let len = (b[0] - a[0]).hypot(b[1] - a[1]);
    let steps = (len * 2.0).ceil().max(1.0) as usize;
    let r = (width / 2.0).max(0.8);
    for s in 0..=steps {
        let t = s as f32 / steps as f32;
        let (cx, cy) = (a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t);
        for y in (cy - r).floor() as i64..=(cy + r).ceil() as i64 {
            for x in (cx - r).floor() as i64..=(cx + r).ceil() as i64 {
                if x >= 0 && y >= 0 && (x as usize) < wu && (y as usize) < hu && (x as f32 - cx).hypot(y as f32 - cy) <= r {
                    let p = &mut gray[y as usize * wu + x as usize];
                    *p = (*p).min(v);
                }
            }
        }
    }
}

/// 描过的线稿留着：改字、换字体、调字号时擦的框没变，不用把整张图再描一遍。
type Traced = std::collections::VecDeque<(u128, std::sync::Arc<Polys>)>;
static TRACED: std::sync::Mutex<Traced> = std::sync::Mutex::new(Traced::new());
/// 最多留几份（自动排版时一张插图一份）。
const TRACED_MAX: usize = 32;

/// 认一份描线：图、框、大小有一样不同就是另一份。
#[allow(clippy::too_many_arguments)]
fn trace_key(rgba: &[u8], w: u32, h: u32, erase: &[Region], only: Option<&[Region]>, k: f32, art: usize, base: Option<u8>) -> u128 {
    use std::hash::{Hash, Hasher};
    let one = |seed: u64| {
        let mut s = std::collections::hash_map::DefaultHasher::new();
        // 图按 8 字节一组混起来：几千万字节也只要十几毫秒
        let mut acc = seed;
        let (words, rest) = rgba.as_chunks::<8>();
        for c in words {
            acc = (acc.rotate_left(5) ^ u64::from_le_bytes(*c)).wrapping_mul(0x9E37_79B9_7F4A_7C15 ^ (seed << 1));
        }
        rest.hash(&mut s);
        (acc, rgba.len(), w, h, k.to_bits(), art, base).hash(&mut s);
        format!("{erase:?}|{only:?}").hash(&mut s);
        s.finish()
    };
    ((one(1) as u128) << 64) | one(0x5bd1_e995) as u128
}

/// 擦掉这些框以后剩下的墨迹描成线稿（`keep` 是例外：只留这些框里的）。返回页面毫米。
fn trace(rgba: &[u8], w: u32, h: u32, erase: &[Region], only: Option<&[Region]>, f: Fit, art: usize) -> Polys {
    trace_on(rgba, w, h, erase, only, f, art, None)
}

/// 整张图的底色（灰度的中位数）。
fn base_gray(gray: &[u8]) -> u8 {
    let mut v: Vec<u8> = gray.iter().step_by(7).copied().collect();
    v.sort_unstable();
    v.get(v.len() / 2).copied().unwrap_or(255)
}

/// 只描图里的一块：先裁下来再描，不用每一块都把整张大照片过一遍。`base` 是整张图的底色。
/// 坐标从这一块的左上角附近算起，调用处自己再摆位置。
#[allow(clippy::too_many_arguments)]
fn trace_part(rgba: &[u8], w: u32, h: u32, erase: &[Region], part: Region, k: f32, art: usize, base: u8) -> Polys {
    const EDGE: f32 = 16.0;
    let b = part.bbox;
    let at = |v: f32, max: u32| (v.max(0.0) as u32).min(max);
    let (x0, y0) = (at((b[0] - EDGE).floor(), w), at((b[1] - EDGE).floor(), h));
    let (x1, y1) = (at((b[2] + EDGE).ceil(), w), at((b[3] + EDGE).ceil(), h));
    if x1 <= x0 || y1 <= y0 || rgba.len() < w as usize * h as usize * 4 {
        return Vec::new();
    }
    let row = |y: u32| &rgba[(y as usize * w as usize + x0 as usize) * 4..(y as usize * w as usize + x1 as usize) * 4];
    let cut: Vec<u8> = (y0..y1).flat_map(row).copied().collect();
    let (dx, dy) = (x0 as f32, y0 as f32);
    let shift = |r: &Region| {
        let mut r = *r;
        r.bbox = [r.bbox[0] - dx, r.bbox[1] - dy, r.bbox[2] - dx, r.bbox[3] - dy];
        if let Some(s) = &mut r.slant {
            s.c = [s.c[0] - dx, s.c[1] - dy];
        }
        r
    };
    let erase: Vec<Region> = erase.iter().map(shift).collect();
    trace_on(&cut, x1 - x0, y1 - y0, &erase, Some(&[shift(&part)]), Fit { k, o: [0.0, 0.0] }, art, Some(base))
}

#[allow(clippy::too_many_arguments)]
fn trace_on(rgba: &[u8], w: u32, h: u32, erase: &[Region], only: Option<&[Region]>, f: Fit, art: usize, base: Option<u8>) -> Polys {
    let key = trace_key(rgba, w, h, erase, only, f.k, art, base);
    let hit = TRACED.lock().ok().and_then(|t| t.iter().find(|e| e.0 == key).map(|e| e.1.clone()));
    let raw = hit.unwrap_or_else(|| {
        let v = std::sync::Arc::new(trace_raw(rgba, w, h, erase, only, f, art, base));
        if let Ok(mut t) = TRACED.lock() {
            if t.len() >= TRACED_MAX {
                t.pop_front();
            }
            t.push_back((key, v.clone()));
        }
        v
    });
    raw.iter().map(|l| l.iter().map(|p| [p[0] + f.o[0], p[1] + f.o[1]]).collect()).collect()
}

/// 真的描一遍；坐标从图的左上角算起（毫米）。
#[allow(clippy::too_many_arguments)]
fn trace_raw(rgba: &[u8], w: u32, h: u32, erase: &[Region], only: Option<&[Region]>, f: Fit, art: usize, base: Option<u8>) -> Polys {
    let (wu, hu) = (w as usize, h as usize);
    let mut gray = bh_image::rectify::gray_of(rgba);
    if gray.len() < wu * hu {
        return Vec::new();
    }
    // 底色发灰、有阴影的是拍的照片：用拍照手写稿的参数（会校正底色），不然阴影会被当成墨
    let med = base.unwrap_or_else(|| base_gray(&gray));
    let photo = med < 225;
    let clamp = |b: &[f32; 4]| {
        let x0 = (b[0].floor().max(0.0) as usize).min(wu);
        let y0 = (b[1].floor().max(0.0) as usize).min(hu);
        let x1 = (b[2].ceil().max(0.0) as usize).min(wu);
        let y1 = (b[3].ceil().max(0.0) as usize).min(hu);
        (x0, y0, x1, y1)
    };
    if let Some(keep) = only {
        let mut m = vec![med; wu * hu];
        for r in keep {
            let (x0, y0, x1, y1) = clamp(&r.bbox);
            for y in y0..y1 {
                match &r.slant {
                    None => m[y * wu + x0..y * wu + x1].copy_from_slice(&gray[y * wu + x0..y * wu + x1]),
                    Some(s) => (x0..x1).filter(|&x| s.has([x as f32 + 0.5, y as f32 + 0.5])).for_each(|x| m[y * wu + x] = gray[y * wu + x]),
                }
            }
        }
        gray = m;
    }
    // 擦字用框外一圈的纸色，不用纯白：照片底色发灰，白块会多出一圈假边
    let paper: Vec<u8> = erase
        .iter()
        .map(|r| {
            let (x0, y0, x1, y1) = clamp(&r.bbox);
            let (ex0, ey0, ex1, ey1) = (x0.saturating_sub(3), y0.saturating_sub(3), (x1 + 3).min(wu), (y1 + 3).min(hu));
            let mut ring = Vec::new();
            for y in ey0..ey1 {
                for x in ex0..ex1 {
                    if x < x0 || x >= x1 || y < y0 || y >= y1 {
                        ring.push(gray[y * wu + x]);
                    }
                }
            }
            ring.sort_unstable();
            // 偏亮的一头是纸，避开旁边的笔画
            ring.get(ring.len() * 3 / 4).copied().unwrap_or(255)
        })
        .collect();
    let thr = if photo { (med as f32 * 0.62) as u8 } else { 140 };
    // 斜行只擦那一条，不擦整个外框：外框的四角里常有别的图
    for (r, v) in erase.iter().zip(&paper) {
        let Some(s) = &r.slant else { continue };
        let (x0, y0, x1, y1) = clamp(&r.bbox);
        for y in y0..y1 {
            for x in x0..x1 {
                if s.has([x as f32 + 0.5, y as f32 + 0.5]) {
                    gray[y * wu + x] = *v;
                }
            }
        }
    }
    let boxes: Vec<(usize, usize, usize, usize)> = erase.iter().filter(|r| r.slant.is_none()).map(|r| clamp(&r.bbox)).collect();
    let links = if only.is_none() { bridges(&gray, wu, hu, &boxes, thr) } else { Vec::new() };
    for (r, v) in erase.iter().zip(paper).filter(|r| r.0.slant.is_none()) {
        let (x0, y0, x1, y1) = clamp(&r.bbox);
        for y in y0..y1 {
            gray[y * wu + x0..y * wu + x1].fill(v);
        }
    }
    for (a, b, lw, v) in links {
        draw_line(&mut gray, wu, hu, a, b, lw, v);
    }
    // 没有深色的笔画就不用描了
    if !gray.iter().any(|&v| v < if photo { 110 } else { 140 }) {
        return Vec::new();
    }
    let canvas = RasterCanvas { width: wu, height: hu, dot_gray: gray.clone(), gray, downsample_scale: 1.0 };
    // 图形只描单线，不排线：大块阴影、色块不会变成一片斜线
    let opts = LineArtOpts { width_mm: w as f32 * f.k, force_single: true, ..preset(if photo { 0 } else { art }) };
    convert(&canvas, &opts, &[]).polys
}

/// 原位重写：每段手写字放在原来那几个字的位置，按原来的大小。
pub fn in_place(lines: &[RLine], rgba: &[u8], w: u32, h: u32, f: Fit, o: &Opts) -> Vec<Piece> {
    let mut out = Vec::new();
    let mut erase = Vec::new();
    let mut keep = Vec::new();
    let at = |b: [f32; 4]| [b[0] * f.k + f.o[0], b[1] * f.k + f.o[1], b[2] * f.k + f.o[0], b[3] * f.k + f.o[1]];
    for l0 in lines {
        // 斜行先转平了排，擦的时候再转回去
        let slant = l0.slant;
        let l = &*l0.upright();
        let turn = slant.map(|s| Turn { deg: s.deg, at: [s.c[0] * f.k + f.o[0], s.c[1] * f.k + f.o[1]] });
        // 没对上位置的行不擦：那里是别的东西
        let area = |b: [f32; 4]| match slant {
            Some(s) => {
                let p = s.part(b);
                Region { bbox: p.hull(), slant: Some(p) }
            }
            None => Region { bbox: b, slant: None },
        };
        let solid = !l.chars.iter().any(|c| c.way == Way::Keep);
        let mut wipe = |run: &[RChar]| {
            if l0.adrift || run.is_empty() {
                return;
            }
            if slant.is_some() {
                // 斜行的字框是估的，整段擦，免得字缝里留下残笔
                let m = 0.08 * (l.bbox[3] - l.bbox[1]);
                erase.push(area([run[0].bbox[0] - m, l.bbox[1], run[run.len() - 1].bbox[2] + m, l.bbox[3]]));
            } else {
                // 空格没有墨；平均分出来的空格位置不准，整行都不留原形时才一起擦
                erase.extend(run.iter().filter(|c| solid || !c.text.trim().is_empty()).map(|c| area(c.bbox)));
            }
        };
        if let Some(latex) = &l.formula {
            let b = at(l.bbox);
            out.push(Piece::Formula { latex: latex.clone(), x: b[0], y: b[1], size: size_of(l.bbox[3] - l.bbox[1], f.k) * 0.8 * o.size_k });
            if !l0.adrift {
                erase.push(area(l.bbox));
            }
            continue;
        }
        // 连着的、处理方式相同、在同一排的字算一段（并过行的「行」里会有好几排）
        let new_row = |a: &RChar, b: &RChar| b.bbox[1] >= a.bbox[3] - 0.3 * (a.bbox[3] - a.bbox[1]) || b.bbox[2] < a.bbox[0];
        let mut i = 0;
        while i < l.chars.len() {
            let way = l.chars[i].way;
            let mut j = i + 1;
            // 行内公式单独成一段
            let is_f = |c: &RChar| c.way == Way::Hand && inline_formula(&c.text).is_some();
            while j < l.chars.len() && !is_f(&l.chars[i]) && !is_f(&l.chars[j]) && l.chars[j].way == way && !new_row(&l.chars[j - 1], &l.chars[j]) {
                j += 1;
            }
            let run = &l.chars[i..j];
            // 这一排的上下沿
            let (ry0, ry1) = run.iter().fold((f32::MAX, f32::MIN), |a, c| (a.0.min(c.bbox[1]), a.1.max(c.bbox[3])));
            let single = (l.bbox[3] - l.bbox[1]) < 1.6 * (ry1 - ry0);
            let (ly0, ly1) = if single { (l.bbox[1], l.bbox[3]) } else { (ry0 - (ry1 - ry0) * 0.08, ry1 + (ry1 - ry0) * 0.08) };
            let lh = ly1 - ly0;
            let size = size_of(lh, f.k) * o.size_k.clamp(0.3, 3.0);
            match way {
                Way::Hand if is_f(&run[0]) => {
                    // 行内公式：公式的高、宽都不超过原来那一格，竖着居中
                    let latex = inline_formula(&run[0].text).unwrap_or_default().to_string();
                    let b = at(run[0].bbox);
                    let (bw, bh) = (b[2] - b[0], (ly1 - ly0) * f.k);
                    let s0 = size * 0.8;
                    let s = match bh_formula::outline_mm(&latex, s0 as f64) {
                        Ok(o) if o.width > 0.0 && o.height > 0.0 => s0 * (bw / o.width as f32).min(bh * 1.15 / o.height as f32).min(1.25),
                        _ => s0,
                    };
                    let fh = bh_formula::outline_mm(&latex, s as f64).map_or(s, |o| o.height as f32);
                    let cy = (ly0 + ly1) / 2.0 * f.k + f.o[1];
                    out.push(Piece::Formula { latex, x: b[0], y: cy - fh / 2.0, size: s });
                    wipe(&run[..1]);
                }
                Way::Hand => {
                    let text: String = run.iter().map(|c| c.text.as_str()).collect();
                    let n: f32 = run.iter().map(|c| if c.text.is_ascii() { 0.55 } else { 1.0 }).sum();
                    if !text.trim().is_empty() {
                        let x0 = run[0].bbox[0];
                        let x1 = run[run.len() - 1].bbox[2];
                        let wmm = (x1 - x0) * f.k;
                        let space = (wmm / n.max(0.5) - size).max(-size * 0.3) + o.space_adj;
                        let b = at([x0, ly0, x1, ly1]);
                        let top = b[1] + ((b[3] - b[1]) - size) / 2.0;
                        // 原字的墨迹框：逐字框已经收紧到墨上；平均分出来的字框是整行高，上下各收一点
                        let ink = run.iter().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |a, c| [a[0].min(c.bbox[0]), a[1].min(c.bbox[1]), a[2].max(c.bbox[2]), a[3].max(c.bbox[3])]);
                        let ink = if (ink[3] - ink[1]) >= lh * 0.98 { [ink[0], ink[1] + lh * 0.08, ink[2], ink[3] - lh * 0.08] } else { ink };
                        let base = size / o.size_k.clamp(0.3, 3.0);
                        out.push(Piece::Text {
                            text,
                            x: b[0],
                            y: top,
                            w: (wmm * 1.6 + size * 3.0).max(size * 3.0),
                            size: base,
                            space: space - o.space_adj,
                            center: false,
                            fit: Some(at(ink)),
                            tune: [o.size_k.clamp(0.3, 3.0), o.space_adj],
                            turn,
                        });
                    }
                    wipe(run);
                }
                Way::Skip => wipe(run),
                Way::Keep if l0.adrift => {}
                Way::Keep => keep.extend(run.iter().map(|c| area(c.bbox))),
            }
            i = j;
        }
    }
    let polys = if o.graphics {
        trace(rgba, w, h, &erase, None, f, o.art)
    } else if !keep.is_empty() {
        trace(rgba, w, h, &[], Some(&keep), f, o.art)
    } else {
        Vec::new()
    };
    // 离得远的几张图各成一块，取消分组后能分开拖
    let name = if o.graphics { "图形" } else { "保留原形" };
    for g in clusters(polys, 4.0) {
        out.push(Piece::Lines { polys: g, name: name.into() });
    }
    out
}

/// 按位置把线分成几堆：外框（各放宽 `gap` 毫米的一半）挨着的算一堆。
/// 太小的零碎（不到 3 毫米）并进最近的一堆，不单独成块。
type Polys = Vec<Vec<[f32; 2]>>;

fn clusters(polys: Polys, gap: f32) -> Vec<Polys> {
    let bbox = |ls: &[Vec<[f32; 2]>]| ls.iter().flatten().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |a, p| [a[0].min(p[0]), a[1].min(p[1]), a[2].max(p[0]), a[3].max(p[1])]);
    let near = |a: [f32; 4], b: [f32; 4], g: f32| a[0] - g <= b[2] && b[0] - g <= a[2] && a[1] - g <= b[3] && b[1] - g <= a[3];
    let mut groups: Vec<(Polys, [f32; 4])> = polys.into_iter().filter(|l| !l.is_empty()).map(|l| {
        let b = bbox(std::slice::from_ref(&l));
        (vec![l], b)
    }).collect();
    // 从左往右扫，只和右边还够得着的堆比；并了以后外框变大，再扫，直到没有可并的。
    // 先并谁都是同样几堆，但不用每并一次就从头两两比
    loop {
        let n = groups.len();
        groups.sort_by(|a, b| a.1[0].total_cmp(&b.1[0]));
        let mut done: Vec<(Polys, [f32; 4])> = Vec::new();
        let mut live: Vec<(Polys, [f32; 4])> = Vec::new();
        for mut g in groups {
            let mut i = 0;
            while i < live.len() {
                if live[i].1[2] + gap < g.1[0] {
                    done.push(live.swap_remove(i));
                } else if near(live[i].1, g.1, gap) {
                    let (mut ls, b) = live.swap_remove(i);
                    ls.append(&mut g.0);
                    g = (ls, [g.1[0].min(b[0]), g.1[1].min(b[1]), g.1[2].max(b[2]), g.1[3].max(b[3])]);
                    // 变大了：前面比过的可能也够得着了
                    i = 0;
                } else {
                    i += 1;
                }
            }
            live.push(g);
        }
        done.append(&mut live);
        groups = done;
        if groups.len() == n {
            break;
        }
    }
    // 零碎并进最近的大堆
    let big = |b: [f32; 4]| (b[2] - b[0]).max(b[3] - b[1]) >= 3.0;
    if groups.iter().any(|g| big(g.1)) {
        let (mut keep, small): (Vec<_>, Vec<_>) = groups.into_iter().partition(|g| big(g.1));
        for (ls, b) in small {
            let c = [(b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0];
            let dist = |g: &[f32; 4]| (c[0].clamp(g[0], g[2]) - c[0]).hypot(c[1].clamp(g[1], g[3]) - c[1]);
            let k = (0..keep.len()).min_by(|&a, &b| dist(&keep[a].1).total_cmp(&dist(&keep[b].1))).unwrap_or(0);
            keep[k].0.extend(ls);
        }
        groups = keep;
    }
    // 从上到下、从左到右
    groups.sort_by(|a, b| (a.1[1] as i32 / 10, a.1[0] as i32).cmp(&(b.1[1] as i32 / 10, b.1[0] as i32)));
    groups.into_iter().map(|g| g.0).collect()
}

/// 段落分类（自动排版用）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Para {
    Heading,
    Question,
    Body,
}

pub fn is_question(t: &str) -> bool {
    let t = t.trim_start();
    let mut cs = t.chars().peekable();
    let paren = matches!(cs.peek(), Some('(' | '（'));
    if paren {
        cs.next();
    }
    let mut digits = 0;
    while let Some(c) = cs.peek() {
        if c.is_ascii_digit() || "一二三四五六七八九十".contains(*c) {
            digits += 1;
            cs.next();
        } else {
            break;
        }
    }
    if digits == 0 || digits > 3 {
        return false;
    }
    match cs.next() {
        Some('.' | '．' | '、') => !paren,
        Some(')' | '）') => paren,
        _ => false,
    }
}

fn join(a: &str, b: &str) -> String {
    let last = a.chars().last();
    let first = b.chars().next();
    if last.is_some_and(|c| c.is_ascii_alphanumeric()) && first.is_some_and(|c| c.is_ascii_alphanumeric()) {
        format!("{a} {b}")
    } else {
        format!("{a}{b}")
    }
}

/// 把行并成段：标题、题号开头、空得多、首行缩进、上一行没写满都另起一段。
pub fn paragraphs(lines: &[RLine]) -> Vec<(Para, String, [f32; 4])> {
    let rows: Vec<&RLine> = lines.iter().filter(|l| l.formula.is_some() || l.chars.iter().any(|c| c.way != Way::Skip && !c.text.trim().is_empty())).collect();
    if rows.is_empty() {
        return Vec::new();
    }
    let sure = || rows.iter().filter(|l| !l.adrift || rows.iter().all(|r| r.adrift));
    let mut hs: Vec<f32> = sure().filter(|l| l.formula.is_none()).map(|l| l.flat()[3] - l.flat()[1]).collect();
    hs.sort_by(f32::total_cmp);
    let mh = hs.get(hs.len() / 2).copied().unwrap_or(20.0).max(1.0);
    let left = sure().map(|l| l.flat()[0]).fold(f32::MAX, f32::min);
    let right = sure().map(|l| l.flat()[2]).fold(f32::MIN, f32::max);
    let mut out: Vec<(Para, String, [f32; 4])> = Vec::new();
    let mut prev: Option<(&RLine, [f32; 4])> = None;
    for l in rows {
        // 没对上位置的行按它在文字里的先后，当作紧跟在上一行下面
        let bb = match prev {
            Some((_, p)) if l.adrift => [left, p[3], right, p[3] + mh],
            _ => l.flat(),
        };
        let text: String = if let Some(f) = &l.formula {
            format!("${f}$")
        } else {
            // 空格不写但要留着分词
            l.chars.iter().filter(|c| c.way != Way::Skip || c.text.trim().is_empty()).map(|c| c.text.as_str()).collect()
        };
        let h = bb[3] - bb[1];
        let w = bb[2] - bb[0];
        let mid = (bb[0] + bb[2]) / 2.0;
        let centered = (mid - (left + right) / 2.0).abs() < 0.06 * (right - left) && w < 0.6 * (right - left);
        let kind = if l.formula.is_none() && (h > 1.35 * mh || (centered && text.chars().count() <= 20 && !text.ends_with(['。', '，', '.', ',']))) {
            Para::Heading
        } else if is_question(&text) {
            Para::Question
        } else {
            Para::Body
        };
        let new = match (prev, out.last()) {
            (Some((p, pb)), Some(last)) => {
                kind != Para::Body
                    || last.0 == Para::Heading
                    || bb[1] - pb[3] > 0.8 * mh
                    || bb[0] > left + 1.5 * mh
                    || pb[2] < right - 2.0 * mh
                    || l.formula.is_some()
                    || p.formula.is_some()
            }
            _ => true,
        };
        if new {
            out.push((kind, text, bb));
        } else if let Some(last) = out.last_mut() {
            last.1 = join(&last.1, &text);
            last.2 = [last.2[0].min(bb[0]), last.2[1].min(bb[1]), last.2[2].max(bb[2]), last.2[3].max(bb[3])];
        }
        prev = Some((l, bb));
    }
    out
}

/// 不是字的墨迹分成一块块图（原图像素框）。
pub fn figures(rgba: &[u8], w: u32, h: u32, text: &[[f32; 4]]) -> Vec<[f32; 4]> {
    let (wu, hu) = (w as usize, h as usize);
    let g = bh_image::rectify::gray_of(rgba);
    if g.len() < wu * hu || wu < 8 || hu < 8 {
        return Vec::new();
    }
    // 缩到 300 像素以内找块
    let s = (w.max(h) as f32 / 300.0).max(1.0);
    let (sw, sh) = ((w as f32 / s) as usize, (h as f32 / s) as usize);
    let mut ink = vec![false; sw * sh];
    for y in 0..sh {
        for x in 0..sw {
            let (ox, oy) = ((x as f32 * s) as usize, (y as f32 * s) as usize);
            let mut dark = false;
            for yy in oy..((oy as f32 + s) as usize).min(hu) {
                for xx in ox..((ox as f32 + s) as usize).min(wu) {
                    dark |= g[yy * wu + xx] < 120;
                }
            }
            ink[y * sw + x] = dark;
        }
    }
    for b in text {
        for y in ((b[1] / s) as usize).min(sh)..((b[3] / s).ceil() as usize).min(sh) {
            for x in ((b[0] / s) as usize).min(sw)..((b[2] / s).ceil() as usize).min(sw) {
                ink[y * sw + x] = false;
            }
        }
    }
    // 膨胀两格再找连通块，离得近的笔画算一张图
    let mut fat = ink.clone();
    for y in 0..sh {
        for x in 0..sw {
            if ink[y * sw + x] {
                for yy in y.saturating_sub(3)..(y + 4).min(sh) {
                    for xx in x.saturating_sub(3)..(x + 4).min(sw) {
                        fat[yy * sw + xx] = true;
                    }
                }
            }
        }
    }
    let mut seen = vec![false; sw * sh];
    let mut out = Vec::new();
    for i in 0..sw * sh {
        if !fat[i] || seen[i] {
            continue;
        }
        let (mut x0, mut y0, mut x1, mut y1, mut n) = (usize::MAX, usize::MAX, 0, 0, 0usize);
        let mut st = vec![i];
        seen[i] = true;
        while let Some(j) = st.pop() {
            let (x, y) = (j % sw, j / sw);
            if ink[j] {
                n += 1;
            }
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
            for (dx, dy) in [(1i64, 0i64), (-1, 0), (0, 1), (0, -1)] {
                let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                if nx >= 0 && ny >= 0 && (nx as usize) < sw && (ny as usize) < sh {
                    let k = ny as usize * sw + nx as usize;
                    if fat[k] && !seen[k] {
                        seen[k] = true;
                        st.push(k);
                    }
                }
            }
        }
        // 小斑点、细长的线（下划线、表格线）不算图
        let (bw, bh) = (x1 - x0 + 1, y1 - y0 + 1);
        if n < 12 || bw.min(bh) < 8 {
            continue;
        }
        out.push([x0 as f32 * s, y0 as f32 * s, ((x1 + 1) as f32 * s).min(w as f32), ((y1 + 1) as f32 * s).min(h as f32)]);
    }
    out
}

/// 自动排版：段落和图按原来的先后，从 `top` 毫米起往下排在纸面里（左右各留 `margin`）。
/// 文字按 `body` 毫米字号写，标题大一号居中；图按字的比例缩放，不超过版心宽度。
#[allow(clippy::too_many_arguments)]
pub fn auto(lines: &[RLine], rgba: &[u8], w: u32, h: u32, page: [f32; 2], margin: f32, top: f32, body: f32, o: &Opts) -> Vec<Piece> {
    // 有「保留原形」的字的行（包括新增框框住的图、排不出来的公式）整行照原图描，不进段落
    let kept = |l: &RLine| l.formula.is_none() && !l.adrift && l.chars.iter().any(|c| c.way == Way::Keep);
    let words: Vec<RLine> = lines.iter().filter(|l| !kept(l)).cloned().collect();
    let paras = paragraphs(&words);
    // 没对上位置的行下面是别的东西，不当文字挖掉
    let areas: Vec<Region> = lines.iter().filter(|l| !l.adrift).map(|l| Region { bbox: l.bbox, slant: l.slant }).collect();
    let text_boxes: Vec<[f32; 4]> = areas.iter().map(|a| a.bbox).collect();
    let figs = if o.graphics { figures(rgba, w, h, &text_boxes) } else { Vec::new() };
    // 描图时只擦掉另外写的字
    let wipe: Vec<Region> = words.iter().filter(|l| !l.adrift).map(|l| Region { bbox: l.bbox, slant: l.slant }).collect();
    // 框住的图没有字，它的高不是字高
    let mut hs: Vec<f32> = lines.iter().filter(|l| l.formula.is_none() && !l.adrift && l.chars.iter().any(|c| !c.text.trim().is_empty())).map(|l| l.flat()[3] - l.flat()[1]).collect();
    hs.sort_by(f32::total_cmp);
    let mh = hs.get(hs.len() / 2).copied().unwrap_or(20.0).max(1.0);
    let cw = (page[0] - 2.0 * margin).max(20.0);
    let body = body.clamp(2.0, 20.0) * o.size_k.clamp(0.3, 3.0);
    // 图的缩放：原图字高 → 正文字号
    let k = body / (mh * 0.86);
    enum Item {
        P(Para, String),
        /// 照原图描的一块、里面要擦掉的、叫什么。
        F(Region, Vec<Region>, &'static str),
    }
    let mut items: Vec<(f32, Item)> = paras.into_iter().map(|(p, t, b)| (b[1], Item::P(p, t))).collect();
    for l in lines.iter().filter(|l| kept(l)) {
        let c = [(l.bbox[0] + l.bbox[2]) / 2.0, (l.bbox[1] + l.bbox[3]) / 2.0];
        if figs.iter().any(|f| c[0] > f[0] && c[0] < f[2] && c[1] > f[1] && c[1] < f[3]) {
            // 本来就在一张图里面，跟着那张图一起描
            continue;
        }
        // 同一行里标了「不写」的字擦掉
        let skip = l.upright().chars.iter().filter(|c| c.way == Way::Skip && !c.text.trim().is_empty()).map(|c| match l.slant {
            Some(s) => {
                let p = s.part(c.bbox);
                Region { bbox: p.hull(), slant: Some(p) }
            }
            None => Region { bbox: c.bbox, slant: None },
        }).collect();
        items.push((l.flat()[1], Item::F(Region { bbox: l.bbox, slant: l.slant }, skip, "保留原形")));
    }
    items.extend(figs.into_iter().map(|b| {
        let hit = |t: [f32; 4]| t[0] < b[2] && t[2] > b[0] && t[1] < b[3] && t[3] > b[1];
        (b[1], Item::F(Region { bbox: b, slant: None }, wipe.iter().copied().filter(|a| hit(a.bbox)).collect(), "图"))
    }));
    let base = base_gray(&bh_image::rectify::gray_of(rgba));
    items.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out = Vec::new();
    let y = top;
    for (_, it) in items {
        match it {
            Item::P(kind, text) => {
                if let Some(latex) = as_formula(&text) {
                    out.push(Piece::Formula { latex, x: margin + 2.0 * body, y, size: body * 0.9 });
                    continue;
                }
                let (size, center) = match kind {
                    Para::Heading => (body * 1.3, true),
                    _ => (body, false),
                };
                // 夹着公式：能写成一行的就写成一行，写不成的另起一行用手写公式
                let mut parts: Vec<(bool, String)> = vec![(false, String::new())];
                for t in tokens(&text) {
                    match inline_formula(&t).map(|f| (f, linear(f))) {
                        Some((_, Some(s))) => parts.last_mut().unwrap().1.push_str(&s),
                        Some((f, None)) => {
                            parts.push((true, f.to_string()));
                            parts.push((false, String::new()));
                        }
                        None => parts.last_mut().unwrap().1.push_str(&t),
                    }
                }
                for (k, (is_f, s)) in parts.into_iter().enumerate() {
                    if is_f {
                        out.push(Piece::Formula { latex: s, x: margin + 2.0 * body, y, size: body * 0.9 });
                        continue;
                    }
                    if s.trim().is_empty() {
                        continue;
                    }
                    let s = if kind == Para::Body && k == 0 { format!("\t{s}") } else { s };
                    out.push(Piece::Text { text: s, x: margin, y, w: cw, size, space: o.space_adj + size * 0.08, center, fit: None, tune: [1.0, 0.0], turn: None });
                }
            }
            Item::F(r, erase, name) => {
                let kk = k.min(cw / (r.bbox[2] - r.bbox[0]).max(1.0));
                let polys = trace_part(rgba, w, h, &erase, r, kk, o.art, base);
                if polys.is_empty() {
                    continue;
                }
                let bx = polys.iter().flatten().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |a, p| [a[0].min(p[0]), a[1].min(p[1]), a[2].max(p[0]), a[3].max(p[1])]);
                let dx = margin + (cw - (bx[2] - bx[0])) / 2.0 - bx[0];
                let polys = polys.into_iter().map(|l| l.into_iter().map(|p| [p[0] + dx, p[1] - bx[1] + y]).collect()).collect();
                out.push(Piece::Lines { polys, name: name.into() });
            }
        }
    }
    out
}

/// 排法：原位重写（每段在原来的位置、按原来的大小），或自动排版（从已有内容下面接着排）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Layout {
    #[default]
    InPlace,
    Auto,
}

/// 排好的结果。`flow` 为真时插入要接着往下排；`top` 是自动排版的起点（毫米），`room` 是这页还剩多高。
pub struct Composed {
    pub pieces: Vec<Piece>,
    pub flow: bool,
    pub top: f32,
    pub room: f32,
    /// 字体里没有、改成照原图描的字。
    pub kept: String,
    /// 排不出来、改成照原图描的公式。
    pub bad: Vec<String>,
}

/// 排不出来的公式（认错了符号、括号不成对）改成照原图描。以前有一条排不出，整张图都插不进去。
fn keep_bad_formulas(lines: &mut [RLine]) -> Vec<String> {
    let fails = |f: &str| bh_formula::outline_mm(f, 6.0).is_err();
    let mut bad = Vec::new();
    for l in lines {
        if let Some(f) = l.formula.take_if(|f| fails(f)) {
            // 没对上位置的行没有原图可描，留个空，由提示去说
            l.chars = vec![RChar { bbox: l.bbox, conf: 1.0, way: if l.adrift { Way::Skip } else { Way::Keep }, ..Default::default() }];
            bad.push(f);
        }
        for c in l.chars.iter_mut().filter(|c| c.way == Way::Hand) {
            if let Some(f) = inline_formula(&c.text).filter(|f| fails(f)) {
                bad.push(f.to_string());
                c.way = if l.adrift { Way::Skip } else { Way::Keep };
            }
        }
    }
    bad
}

/// 选的字体里都没有的字（→、√ 这类符号）改成保留原形，不然原图上的擦了、新的又写不出来，凭空少一个。
/// 手工改过的字和原图不一样，不能这样顶替。返回改了哪些字。
fn keep_missing(state: &SharedState, lines: &mut [RLine], hand: &Hand) -> String {
    let text: String = lines.iter().flat_map(|l| &l.chars).filter(|c| c.way == Way::Hand && inline_formula(&c.text).is_none()).map(|c| c.text.as_str()).collect();
    let missing = {
        let Ok(mut doc) = state.doc.lock() else { return String::new() };
        let Some(eng) = doc.engine.as_mut() else { return String::new() };
        let r = eng.fonts.inspect_missing_chars(&hand.fonts, &text);
        // 字体一个都打不开是另一回事，照旧由缺字提示去说
        if r.broken_fonts.len() >= hand.fonts.len() {
            return String::new();
        }
        r.common_missing
    };
    let mut kept = String::new();
    for l in lines.iter_mut().filter(|l| !l.adrift) {
        for c in l.chars.iter_mut().filter(|c| c.way == Way::Hand && !c.edited) {
            if !c.text.trim().is_empty() && c.text.chars().all(|t| missing.contains(t)) {
                c.way = Way::Keep;
                kept += &c.text;
            }
        }
    }
    kept
}

/// 按排法把改写稿排成一块块。`width_mm` 是拉正过的纸宽（原位重写按真实大小）；`body` 是自动排版的正文字号。
#[allow(clippy::too_many_arguments)]
pub fn compose(state: &SharedState, lines: &[RLine], hand: &Hand, rgba: &[u8], w: u32, h: u32, width_mm: Option<f32>, layout: Layout, o: &Opts, body: f32) -> Composed {
    let pg = page(state);
    let mut lines = lines.to_vec();
    let bad = keep_bad_formulas(&mut lines);
    match layout {
        Layout::InPlace => {
            let kept = keep_missing(state, &mut lines, hand);
            Composed { pieces: in_place(&lines, rgba, w, h, fit(w, h, width_mm, pg), o), flow: false, top: 0.0, room: pg[1], kept, bad }
        }
        Layout::Auto => {
            let bottom = content_bottom(state);
            let top = if bottom > 0.0 { bottom + 6.0 } else { 15.0 };
            Composed { pieces: auto(&lines, rgba, w, h, pg, 15.0, top, body, o), flow: true, top, room: pg[1] - 12.0 - top, kept: String::new(), bad }
        }
    }
}

/// 插入时用的字体。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Hand {
    pub fonts: Vec<String>,
    pub chances: Vec<i32>,
}

pub(crate) fn page_mm(doc: &bh_api::Doc) -> [f32; 2] {
    match &doc.engine {
        Some(e) => {
            let (w, h) = if e.canvas.landscape { (e.canvas.height_cm, e.canvas.width_cm) } else { (e.canvas.width_cm, e.canvas.height_cm) };
            [(w * 10.0).max(20.0), (h * 10.0).max(20.0)]
        }
        None => [210.0, 297.0],
    }
}

/// 画布纸张大小（毫米）。
pub fn page(state: &SharedState) -> [f32; 2] {
    state.doc.lock().map(|d| page_mm(&d)).unwrap_or([210.0, 297.0])
}

/// 现有元素最下沿（毫米），没有元素时是 0。自动排版从这下面开始，不压住已有内容。
pub fn content_bottom(state: &SharedState) -> f32 {
    let Ok(doc) = state.doc.lock() else { return 0.0 };
    let dpi = doc.engine.as_ref().map_or(96, |e| e.canvas.dpi);
    // 表格没有单独存高度，是各行加起来的：漏算的话新内容会压在表格上
    let rows = |e: &Element| e.extra.get("cellHeight").and_then(|v| v.as_array()).map_or(0.0, |a| a.iter().filter_map(|v| v.as_f64()).sum::<f64>());
    doc.template.items.iter().map(|e| px2mm((e.y + e.height().map_or_else(|| rows(e), Into::into)) as f32, dpi)).fold(0.0, f32::max)
}

fn build(doc: &mut bh_api::Doc, p: &Piece, hand: &Hand, charset: Option<String>, name: &str) -> Result<Element, String> {
    let dpi = doc.engine.as_ref().map_or(96, |e| e.canvas.dpi);
    match p {
        Piece::Text { text, x, y, w, size, space, .. } => {
            let req = UpsertTextReq {
                id: None,
                name: name.to_string(),
                text: text.clone(),
                x_mm: *x,
                y_mm: *y,
                width_mm: *w,
                size_mm: *size,
                space_mm: *space,
                line_gap_offset_mm: size * 0.35,
                rotation_deg: 0.0,
                fonts: hand.fonts.clone(),
                chances: hand.chances.clone(),
                auto_gp: false,
                gp_num: 1,
                first_line_align: LineAlign::Left,
                charset,
            };
            text_element(doc, None, req, None)
        }
        Piece::Formula { latex, x, y, size } => {
            let f = bh_formula::outline_mm(latex, *size as f64)?;
            let mut extra = Map::new();
            extra.insert("latex".into(), json!(latex));
            extra.insert("sizeMm".into(), json!(size));
            extra.insert("hand".into(), json!(true));
            extra.insert("handFont".into(), json!(hand.fonts));
            extra.insert("wobble".into(), json!(40.0));
            extra.insert("width".into(), json!(mm2px(f.width as f32, dpi) as f64));
            extra.insert("height".into(), json!(mm2px(f.height as f32, dpi) as f64));
            let el = Element { kind_name: Some("formula".into()), name: Some("公式".into()), x: mm2px(*x, dpi) as f64, y: mm2px(*y, dpi) as f64, rotation: Some(0.0), page_info: None, extra };
            doc.normalize_element(el)
        }
        Piece::Lines { polys, name } => {
            let b = polys.iter().flatten().fold([f32::MAX, f32::MAX], |a, p| [a[0].min(p[0]), a[1].min(p[1])]);
            let rel: Vec<Vec<[f64; 2]>> = polys.iter().map(|l| l.iter().map(|p| [(p[0] - b[0]) as f64, (p[1] - b[1]) as f64]).collect()).collect();
            let mut extra = Map::new();
            extra.insert("shape".into(), json!("svg"));
            extra.insert("closed".into(), json!(false));
            extra.insert("lineWidth".into(), json!(0.4));
            extra.insert("polys".into(), json!(rel));
            let el = Element { kind_name: Some("vector".into()), name: Some(name.clone()), x: mm2px(b[0], dpi) as f64, y: mm2px(b[1], dpi) as f64, rotation: Some(0.0), page_info: None, extra };
            doc.normalize_element(el)
        }
    }
}

/// 元素实际写出来的墨迹框（页面毫米）。
fn ink(doc: &mut bh_api::Doc, el: &Element) -> Option<[f32; 4]> {
    let eng = doc.engine.as_mut()?;
    let dpi = eng.canvas.dpi;
    let d = eng.d.clone();
    let mut rng = Rngs::with_seed(20261221);
    let mut ctx = Ctx { fonts: &mut eng.fonts, rng: &mut rng, fs: &eng.fs, dpi };
    let placed = load_text(&mut ctx, el, &d).ok()?;
    let b = paths_to_polylines(&placed.world_paths()).into_iter().flatten().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |a, p| [a[0].min(p[0]), a[1].min(p[1]), a[2].max(p[0]), a[3].max(p[1])]);
    (b[2] > b[0]).then(|| b.map(|v| px2mm(v, dpi)))
}

/// 原位重写的一段：先按原字的高度定字号，再按原字的宽度调字距，最后把墨迹框对到原字上。
fn fitted(doc: &mut bh_api::Doc, p: &Piece, hand: &Hand, cs: Option<String>, name: &str) -> Result<Element, String> {
    let Piece::Text { text, x, y, w, size, space, fit: Some(t), tune, turn, .. } = p else { return build(doc, p, hand, cs, name) };
    let dpi = doc.engine.as_ref().map_or(96, |e| e.canvas.dpi);
    let (tw, th) = (t[2] - t[0], t[3] - t[1]);
    let n = text.chars().filter(|c| !c.is_whitespace()).count();
    // 有汉字才按高度定字号：只有标点、字母的段高度不准
    let cjk = text.chars().any(|c| c as u32 >= 0x2E80 && !"，。、；：？！“”‘’（）《》…—".contains(c));
    let (mut size, mut space) = (*size, *space);
    let piece = |size: f32, space: f32| Piece::Text { text: text.clone(), x: *x, y: *y, w: w.max(size * 3.0), size, space, center: false, fit: None, tune: [1.0, 0.0], turn: None };
    if cjk {
        let e = build(doc, &piece(size, space), hand, cs.clone(), name)?;
        if let Some(b) = ink(doc, &e) {
            if b[3] - b[1] > 0.2 {
                size = (size * th / (b[3] - b[1])).clamp(size * 0.4, size * 3.0);
            }
        }
    }
    if n > 1 {
        let e = build(doc, &piece(size, space), hand, cs.clone(), name)?;
        if let Some(b) = ink(doc, &e) {
            space = (space + (tw - (b[2] - b[0])) / (n - 1) as f32).max(-size * 0.5);
        }
    }
    let (size, space) = (size * tune[0], space + tune[1]);
    let mut el = build(doc, &piece(size, space), hand, cs, name)?;
    if let Some(b) = ink(doc, &el) {
        // 单个字、调过字号的按中心对齐；多字的左边对齐
        let dx = if n > 1 && tune[0] == 1.0 { t[0] - b[0] } else { (t[0] + t[2] - b[0] - b[2]) / 2.0 };
        let dy = (t[1] + t[3] - b[1] - b[3]) / 2.0;
        el.x += mm2px(dx, dpi) as f64;
        el.y += mm2px(dy, dpi) as f64;
    }
    // 斜着写的：连位置一起绕那一行的中心转过去（元素自己是绕左上角转的）
    if let Some(t) = turn {
        let (s, c) = (t.deg as f64).to_radians().sin_cos();
        let o = [mm2px(t.at[0], dpi) as f64, mm2px(t.at[1], dpi) as f64];
        let (x, y) = (el.x - o[0], el.y - o[1]);
        el.x = o[0] + x * c - y * s;
        el.y = o[1] + x * s + y * c;
        el.rotation = Some((t.deg as f64).to_radians());
    }
    Ok(el)
}

/// 一块排出来的元素的高度（毫米）。
fn height_mm(doc: &bh_api::Doc, el: &Element) -> f32 {
    let dpi = doc.engine.as_ref().map_or(96, |e| e.canvas.dpi);
    px2mm(el.height().unwrap_or(0.0) as f32, dpi)
}

/// 自动排版每页的上下边（毫米）：新的一页从上边 15 毫米开始，写到离下边 12 毫米为止。
pub const PAGE_TOP: f32 = 15.0;
pub const PAGE_BOTTOM: f32 = 12.0;

/// 排成元素（只要第一页）。
fn elements(doc: &mut bh_api::Doc, pieces: &[Piece], hand: &Hand, charset: Option<String>, name: &str, flow: bool) -> Result<Vec<Element>, String> {
    Ok(pages(doc, pieces, hand, charset, name, flow)?.into_iter().next().unwrap_or_default())
}

/// 一段字只放得下前面一部分时，从哪个字切开：放得下的最多的字数（正好到一行末尾）。
/// 剩下的不到一行、或者一行都放不下时不切。
fn split_text(doc: &mut bh_api::Doc, p: &Piece, room: f32, hand: &Hand, cs: Option<String>, name: &str) -> Option<(Piece, Piece)> {
    let Piece::Text { text, size, .. } = p else { return None };
    let cs_: Vec<char> = text.chars().collect();
    if cs_.len() < 2 || room < size * 1.2 {
        return None;
    }
    let with = |t: String| match p {
        Piece::Text { x, y, w, size, space, center, fit, tune, turn, .. } => Piece::Text { text: t, x: *x, y: *y, w: *w, size: *size, space: *space, center: *center, fit: *fit, tune: *tune, turn: *turn },
        _ => unreachable!(),
    };
    let fits = |doc: &mut bh_api::Doc, n: usize| -> bool {
        let head = with(cs_[..n].iter().collect());
        build(doc, &head, hand, cs.clone(), name).is_ok_and(|e| height_mm(doc, &e) <= room)
    };
    let (mut lo, mut hi) = (0usize, cs_.len() - 1);
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if fits(doc, mid) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    // 接下去那一页不以空白开头
    let rest: String = cs_[lo..].iter().collect::<String>().trim_start().to_string();
    (lo > 0 && !rest.is_empty()).then(|| (with(cs_[..lo].iter().collect()), with(rest)))
}

/// 排成元素，分页。`flow` 为真时（自动排版）每块接着上一块往下排，各块的 `y` 只看第一块；
/// 排到纸的下边就换下一页，从上边接着排，一段字放不下就在行末切开。原位重写只有一页。
fn pages(doc: &mut bh_api::Doc, pieces: &[Piece], hand: &Hand, charset: Option<String>, name: &str, flow: bool) -> Result<Vec<Vec<Element>>, String> {
    let dpi = doc.engine.as_ref().map_or(96, |e| e.canvas.dpi);
    let limit = page_mm(doc)[1] - PAGE_BOTTOM;
    let mut out: Vec<Vec<Element>> = vec![Vec::new()];
    let mut cursor: Option<f32> = None;
    let gap = |p: &Piece| match p {
        Piece::Text { size, .. } => size * 0.5,
        Piece::Formula { size, .. } => size * 0.6,
        Piece::Lines { .. } => 3.0,
    };
    let mut queue: std::collections::VecDeque<Piece> = pieces.iter().cloned().collect();
    while let Some(p) = queue.pop_front() {
        let mut el = match fitted(doc, &p, hand, charset.clone(), name) {
            Ok(e) => e,
            // 字体里没有的字（比如生僻符号）不让整次插入失败
            Err(_) if matches!(p, Piece::Text { .. } | Piece::Formula { .. }) => continue,
            Err(e) => return Err(e),
        };
        if flow {
            let mut y = cursor.unwrap_or_else(|| px2mm(el.y as f32, dpi));
            let h = height_mm(doc, &el);
            if y + h > limit {
                // 放不下：字先试着切开，前半段留在这一页
                if let Some((a, b)) = split_text(doc, &p, limit - y, hand, charset.clone(), name) {
                    queue.push_front(b);
                    queue.push_front(a);
                    continue;
                }
                // 这一页已经有东西（或者是接在已有内容下面排的）才换页
                if !out.last().is_some_and(Vec::is_empty) || cursor.is_some() || y > PAGE_TOP + 0.5 {
                    out.push(Vec::new());
                    y = PAGE_TOP;
                    // 新的一页还放不下就再切
                    if y + h > limit {
                        if let Some((a, b)) = split_text(doc, &p, limit - y, hand, charset.clone(), name) {
                            cursor = Some(y);
                            queue.push_front(b);
                            queue.push_front(a);
                            continue;
                        }
                    }
                }
            }
            el.y = mm2px(y, dpi) as f64;
            cursor = Some(y + h + gap(&p));
        }
        if let Piece::Text { center: true, x, w, .. } = &p {
            let ew = px2mm(el.width().unwrap_or(0.0) as f32, dpi);
            el.x = mm2px(x + ((w - ew) / 2.0).max(0.0), dpi) as f64;
        }
        out.last_mut().unwrap().push(el);
    }
    // 第一页可以是空的（已有内容下面一点也放不下），后面的空页不要
    let first = out.remove(0);
    out.retain(|pg| !pg.is_empty());
    out.insert(0, first);
    Ok(out)
}

/// 自动排版一共排成几页（预览时提示用）。
pub fn page_count(state: &SharedState, pieces: &[Piece], hand: &Hand, flow: bool) -> usize {
    let cs = charset(state);
    let Ok(mut doc) = state.doc.lock() else { return 1 };
    pages(&mut doc, pieces, hand, cs, "预览", flow).map_or(1, |p| p.len())
}

fn charset(state: &SharedState) -> Option<String> {
    state.inner.lock().ok().and_then(|i| i.profile.word_format.charset.clone())
}

/// 预览：每块的折线（页面毫米）。
pub fn preview(state: &SharedState, pieces: &[Piece], hand: &Hand, flow: bool) -> Result<Vec<Vec<[f32; 2]>>, String> {
    let cs = charset(state);
    let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
    let els = elements(&mut doc, pieces, hand, cs, "预览", flow)?;
    let Some(eng) = doc.engine.as_mut() else { return Ok(Vec::new()) };
    let dpi = eng.canvas.dpi;
    let d = eng.d.clone();
    let mut out = Vec::new();
    for el in &els {
        let (ex, ey) = (px2mm(el.x as f32, dpi), px2mm(el.y as f32, dpi));
        match el.kind_name.as_deref() {
            Some("vector") => {
                if let Some(ps) = el.extra.get("polys").and_then(|v| serde_json::from_value::<Vec<Vec<[f32; 2]>>>(v.clone()).ok()) {
                    out.extend(ps.into_iter().map(|l| l.into_iter().map(|p| [p[0] + ex, p[1] + ey]).collect()));
                }
            }
            Some("formula") => {
                let latex = el.extra.get("latex").and_then(|v| v.as_str()).unwrap_or_default();
                let size = el.extra.get("sizeMm").and_then(|v| v.as_f64()).unwrap_or(6.0);
                if let Ok(f) = bh_formula::outline_mm(latex, size) {
                    out.extend(f.paths.into_iter().map(|l| l.into_iter().map(|p| [p[0] as f32 + ex, p[1] as f32 + ey]).collect()));
                }
            }
            _ => {
                let mut rng = Rngs::with_seed(20261221);
                let mut ctx = Ctx { fonts: &mut eng.fonts, rng: &mut rng, fs: &eng.fs, dpi };
                if let Ok(placed) = load_text(&mut ctx, el, &d) {
                    out.extend(paths_to_polylines(&placed.world_paths()).into_iter().map(|s| s.into_iter().map(|[x, y]| [px2mm(x, dpi), px2mm(y, dpi)]).collect()));
                }
            }
        }
    }
    Ok(out)
}

/// 插到画布：一步撤销，插好的元素自成一组（只有一个时不成组）。
pub fn insert(state: &SharedState, pieces: &[Piece], hand: &Hand, name: &str, flow: bool) -> Result<ExcelCanvasSnapshot, String> {
    if pieces.is_empty() {
        return Err("没有可插入的内容".into());
    }
    let cs = charset(state);
    let (focus, more) = {
        let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        let mut pgs = pages(&mut doc, pieces, hand, cs, name, flow)?;
        let els = pgs.remove(0);
        if els.is_empty() && pgs.is_empty() {
            return Err("所选字体写不出这些字".into());
        }
        if els.is_empty() {
            // 这一页一点也放不下：从下一页（新的空白画布）开始
            drop(doc);
            if let Ok(mut i) = state.inner.lock() {
                i.rewrite_more = pgs;
            }
            return next_page(state);
        }
        (put(&mut doc, els), pgs)
    };
    if let Ok(mut i) = state.inner.lock() {
        i.rewrite_more = more;
    }
    let mut snap = render_excel_snapshot(state)?;
    snap.focus_ids = focus;
    Ok(snap)
}

/// 一组元素放上画布：一步撤销，自成一组（只有一个时不成组）。返回它们的下标。
fn put(doc: &mut bh_api::Doc, mut els: Vec<Element>) -> Vec<usize> {
    if els.len() > 1 {
        let g = next_group(&doc.template.items);
        for e in &mut els {
            e.extra.insert(GROUP.into(), json!(g));
        }
    }
    doc.push_undo();
    let n = doc.template.items.len();
    let k = els.len();
    doc.template.items.extend(els);
    doc.bump_revision();
    (n..n + k).collect()
}

/// 自动排版还剩几页没放。
pub fn more_pages(state: &SharedState) -> usize {
    state.inner.lock().map_or(0, |i| i.rewrite_more.len())
}

/// 不要剩下的页了。
pub fn drop_more(state: &SharedState) {
    if let Ok(mut i) = state.inner.lock() {
        i.rewrite_more.clear();
    }
}

/// 放下一页：换一张同样大小的空白画布（保留纸张设置，一步撤销能回到上一页），放上剩下的第一页。
pub fn next_page(state: &SharedState) -> Result<ExcelCanvasSnapshot, String> {
    let els = {
        let mut i = state.inner.lock().map_err(|_| "状态锁异常")?;
        if i.rewrite_more.is_empty() {
            return Err("没有剩下的页了".into());
        }
        i.rewrite_more.remove(0)
    };
    let focus = {
        let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        doc.push_undo_with_bg();
        doc.template.items.clear();
        doc.template.bg_image = None;
        doc.template.bg_alpha = None;
        let n = els.len();
        if n > 1 {
            let g = next_group(&doc.template.items);
            let mut els = els;
            for e in &mut els {
                e.extra.insert(GROUP.into(), json!(g));
            }
            doc.template.items.extend(els);
        } else {
            doc.template.items.extend(els);
        }
        doc.bump_revision();
        (0..n).collect::<Vec<_>>()
    };
    let mut snap = render_excel_snapshot(state)?;
    snap.focus_ids = focus;
    Ok(snap)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bh_ocr::{OcrChar, OcrLine};

    fn line(t: &str, b: [f32; 4]) -> OcrLine {
        let n = t.chars().count() as f32;
        let cw = (b[2] - b[0]) / n;
        let chars = t.chars().enumerate().map(|(i, c)| OcrChar { text: c.to_string(), bbox: [b[0] + cw * i as f32, b[1], b[0] + cw * (i as f32 + 1.0), b[3]], conf: 0.9 }).collect();
        OcrLine { text: t.into(), bbox: b, conf: 0.9, chars, ..Default::default() }
    }

    fn doc(lines: Vec<OcrLine>) -> OcrDoc {
        OcrDoc { width: 1000, height: 1400, lines, ..Default::default() }
    }

    #[test]
    fn a_formula_that_will_not_typeset_is_traced_instead() {
        let bad = "\\frac{1}{";
        assert!(bh_formula::outline_mm(bad, 6.0).is_err());
        let b = [0.0, 0.0, 50.0, 20.0];
        let l = |f: &str| RLine { bbox: b, formula: Some(f.into()), ..Default::default() };
        let mut ls = vec![l(bad), l("x^2"), RLine { adrift: true, ..l(bad) }];
        assert_eq!(keep_bad_formulas(&mut ls), [bad, bad]);
        assert!(ls[0].formula.is_none() && ls[0].chars[0].way == Way::Keep);
        assert_eq!(ls[1].formula.as_deref(), Some("x^2"));
        assert_eq!(ls[2].chars[0].way, Way::Skip, "没有原图可描的只能空着");
    }

    #[test]
    fn clusters_match_pairwise_merging() {
        // 和老办法（每并一次从头两两比）分出来的堆数、每堆几条线都一样
        let mut s = 7u32;
        let mut r = |m: f32| {
            s = s.wrapping_mul(1103515245).wrapping_add(12345);
            (s >> 16) as f32 % (m * 10.0) / 10.0
        };
        for n in [1, 5, 40, 150] {
            let polys: Polys = (0..n).map(|_| { let (x, y) = (r(200.0), r(280.0)); vec![[x, y], [x + 3.0 + r(9.0), y + r(6.0)]] }).collect();
            let bb = |l: &Vec<[f32; 2]>| [l[0][0], l[0][1], l[1][0], l[1][1]];
            let mut slow: Vec<(usize, [f32; 4])> = polys.iter().map(|l| (1, bb(l))).collect();
            'a: loop {
                for i in 0..slow.len() {
                    for j in i + 1..slow.len() {
                        let (a, b) = (slow[i].1, slow[j].1);
                        if a[0] - 4.0 <= b[2] && b[0] - 4.0 <= a[2] && a[1] - 4.0 <= b[3] && b[1] - 4.0 <= a[3] {
                            let k = slow.swap_remove(j).0;
                            slow[i] = (slow[i].0 + k, [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]);
                            continue 'a;
                        }
                    }
                }
                break;
            }
            let mut want: Vec<usize> = slow.iter().map(|g| g.0).collect();
            let mut got: Vec<usize> = clusters(polys, 4.0).iter().map(Vec::len).collect();
            want.sort();
            got.sort();
            assert_eq!(got, want);
        }
    }

    #[test]
    fn inline_formulas_stay_in_the_line() {
        // 讲义里的「原理：由 I=U/R 得 R=U/I」：云端用 $…$ 包着行内公式
        let t = "原理：由$I=\\frac{U}{R}$得$R=\\frac{U}{I}$";
        let d = doc(vec![line(t, [100.0, 100.0, 900.0, 160.0])]);
        let p = from_doc(&d);
        let toks: Vec<&str> = p[0].chars.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(toks, ["原", "理", "：", "由", "$I=\\frac{U}{R}$", "得", "$R=\\frac{U}{I}$"]);
        let d2 = doc(vec![line("原理：由\\(I=\\frac{U}{R}\\)得\\(R=\\frac{U}{I}\\)", [100.0, 100.0, 900.0, 160.0])]);
        assert_eq!(from_doc(&d2)[0].chars, p[0].chars);
        // 公式那格比一个汉字宽，但不是按源码的 14 个字符算
        let wd = |i: usize| p[0].chars[i].bbox[2] - p[0].chars[i].bbox[0];
        assert!(wd(4) > wd(0) * 1.2 && wd(4) < wd(0) * 4.0, "{} {}", wd(4), wd(0));
        assert!(p[0].formula.is_none());
        let ps = in_place(&p, &vec![255u8; 1000 * 1400 * 4], 1000, 1400, Fit { k: 0.2, o: [0.0, 0.0] }, &Opts::default());
        let fs: Vec<(&str, f32, f32)> = ps.iter().filter_map(|p| if let Piece::Formula { latex, x, y, .. } = p { Some((latex.as_str(), *x, *y)) } else { None }).collect();
        let ts: Vec<&str> = ps.iter().filter_map(|p| if let Piece::Text { text, .. } = p { Some(text.as_str()) } else { None }).collect();
        assert_eq!(ts, ["原理：由", "得"]);
        assert_eq!(fs.len(), 2);
        assert_eq!(fs[0].0, "I=\\frac{U}{R}");
        // 公式落在原来那一格里，竖着在这一行附近
        let b4 = p[0].chars[4].bbox;
        assert!((fs[0].1 - b4[0] * 0.2).abs() < 0.01);
        assert!(fs[0].2 > 100.0 * 0.2 - 4.0 && fs[0].2 < 160.0 * 0.2, "{fs:?}");
        // 被分子、分母撑高的行：普通字按一般行高，公式占满整行
        let d3 = doc(vec![line("一二三四五六", [100.0, 20.0, 500.0, 60.0]), line(t, [100.0, 80.0, 900.0, 200.0])]);
        let p3 = from_doc(&d3);
        let c = &p3[1].chars;
        assert!((c[0].bbox[3] - c[0].bbox[1] - 40.0).abs() < 0.01 && (c[0].bbox[1] - 120.0).abs() < 0.01, "{:?}", c[0].bbox);
        assert_eq!(c[4].bbox[1], 80.0);
        let ps3 = in_place(&p3, &vec![255u8; 1000 * 1400 * 4], 1000, 1400, Fit { k: 0.2, o: [0.0, 0.0] }, &Opts::default());
        let sizes: Vec<f32> = ps3.iter().filter_map(|p| if let Piece::Text { size, .. } = p { Some(*size) } else { None }).collect();
        // 「原理：由」和第一行的字一样大，不会被撑大
        assert!((sizes[1] - sizes[0]).abs() < sizes[0] * 0.25, "{sizes:?}");
        // 改字以后还是按公式分格
        let mut l = p[0].clone();
        retext(&mut l, "由$x^2$得");
        assert_eq!(l.chars.len(), 3);

        assert_eq!(linear("I=\\frac{U}{R}").as_deref(), Some("I=U/R"));
        assert_eq!(linear("R_x=\\frac{U_2}{U_1-U_2}R_0").as_deref(), Some("Rx=U2/(U1-U2)R0"));
        assert_eq!(linear("30^\\circ").as_deref(), Some("30°"));
        // 分式前后紧挨着别的东西，写成一行会认错：不写成一行
        for s in ["2\\frac{1}{2}", "\\frac{1}{2}\\frac{3}{4}", "\\frac{1}{2}x", "\\frac{1}{2}(a+b)", "\\frac{\\frac{1}{2}}{3}"] {
            assert_eq!(linear(s), None, "{s}");
        }
        for (s, want) in [
            ("\\frac{1}{2x}", "1/(2x)"), ("\\frac{1}{RC}", "1/(RC)"), ("\\frac{1}{2\\pi}", "1/(2π)"), ("I=\\frac{U}{R_x}", "I=U/Rx"), ("\\frac{s}{\\mathrm{min}}", "s/min"),
            ("\\frac{1}{2}+\\frac{3}{4}", "1/2+3/4"), ("2\\times\\frac{1}{2}", "2×1/2"), ("2\\frac{U}{R}", "2U/R"), ("50\\%", "50%"), ("\\{1,\\,2\\}", "{1,2}"),
        ] {
            assert_eq!(linear(s).as_deref(), Some(want), "{s}");
        }
        assert_eq!(linear("x^2"), None);
        assert_eq!(linear("\\sqrt{2}"), None);
        // 自动排版：能写成一行的就留在段里，写不成的另起一行
        let d = doc(vec![line("由$I=\\frac{U}{R}$得$x^2+1$。", [100.0, 100.0, 900.0, 160.0])]);
        let ps = auto(&from_doc(&d), &[], 0, 0, [210.0, 297.0], 15.0, 20.0, 5.0, &Opts { graphics: false, ..Default::default() });
        let kinds: Vec<String> = ps.iter().map(|p| match p {
            Piece::Text { text, .. } => format!("T:{}", text.trim()),
            Piece::Formula { latex, .. } => format!("F:{latex}"),
            Piece::Lines { .. } => "L".into(),
        }).collect();
        assert_eq!(kinds, ["T:由I=U/R得", "F:x^2+1", "T:。"]);
    }

    /// 自动排版也认「保留原形」：框住的图、标了保留的行、排不出来的公式都照原图描，不丢也不改成手写。
    #[test]
    fn auto_layout_keeps_what_was_marked_to_keep() {
        let (w, h) = (1000u32, 900u32);
        let mut px = vec![255u8; (w * h * 4) as usize];
        // 第二、三、四行的位置各画一个空心框
        for (x0, y0, x1, y1) in [(300, 260, 700, 440), (110, 510, 300, 550), (110, 610, 300, 650)] {
            for y in y0..y1 {
                for x in x0..x1 {
                    if x < x0 + 4 || x >= x1 - 4 || y < y0 + 4 || y >= y1 - 4 {
                        px[(y * w as usize + x) * 4..][..3].fill(0);
                    }
                }
            }
        }
        let mut lines = from_doc(&doc(vec![
            line("第一行要写成手写字的内容", [100.0, 100.0, 700.0, 150.0]),
            OcrLine { bbox: [290.0, 250.0, 710.0, 450.0], ..Default::default() },
            line("保留原形", [100.0, 500.0, 310.0, 560.0]),
            line("由$\\frac{1}{$得", [100.0, 600.0, 310.0, 660.0]),
        ]));
        lines[2].chars.iter_mut().for_each(|c| c.way = Way::Keep);
        assert_eq!(keep_bad_formulas(&mut lines).len(), 1);
        for graphics in [true, false] {
            let ps = auto(&lines, &px, w, h, [210.0, 297.0], 15.0, 20.0, 5.0, &Opts { graphics, ..Default::default() });
            let kinds: Vec<&str> = ps.iter().map(|p| match p {
                Piece::Text { text, .. } => text.trim(),
                Piece::Formula { .. } => "公式",
                Piece::Lines { name, .. } => name,
            }).collect();
            assert_eq!(kinds, ["第一行要写成手写字的内容", "保留原形", "保留原形", "保留原形"], "描图形={graphics}");
            let Piece::Lines { polys, .. } = &ps[1] else { panic!() };
            let b = polys.iter().flatten().fold([f32::MAX, f32::MIN], |a, p| [a[0].min(p[0]), a[1].max(p[0])]);
            // 字高（中位数）60 像素对 5 毫米字号，再除以 0.86：400 像素宽的框约 38.8 毫米
            assert!((b[1] - b[0] - 38.8).abs() < 1.0, "{b:?}");
        }
    }

    #[test]
    fn plan_keeps_char_boxes_and_detects_formulas() {
        let d = doc(vec![line("春天来了", [100.0, 100.0, 500.0, 200.0]), line("$\\frac{a}{b}$", [100.0, 300.0, 300.0, 400.0]), OcrLine { bbox: [0.0, 0.0, 10.0, 10.0], ..Default::default() }]);
        let p = from_doc(&d);
        assert_eq!(p[0].text(), "春天来了");
        assert_eq!(p[0].chars[1].bbox, [200.0, 100.0, 300.0, 200.0]);
        assert_eq!(p[1].formula.as_deref(), Some("\\frac{a}{b}"));
        assert_eq!(p[2].chars[0].way, Way::Keep);
        assert_eq!(as_formula("x = \\sqrt{2}").as_deref(), Some("x = \\sqrt{2}"));
        assert_eq!(as_formula("价格 $5 元"), None);
    }

    #[test]
    fn restoring_a_line_leaves_its_neighbours_alone() {
        // 行挨得近，框上下叠一点
        let p = from_doc(&doc(vec![line("春天", [100.0, 100.0, 300.0, 205.0]), line("夏天", [100.0, 195.0, 300.0, 305.0]), line("秋天", [100.0, 295.0, 300.0, 400.0])]));
        let mut l = p.clone();
        retext(&mut l[1], "冬天冷");
        restore(&mut l, 1, &p);
        assert_eq!(l, p);
        // 并过的拆回来
        merge_next(&mut l, 0);
        assert_eq!(l.len(), 2);
        restore(&mut l, 0, &p);
        assert_eq!(l, p);
        // 自己新加的框没有原样：不动
        l.push(RLine { bbox: [500.0, 500.0, 600.0, 600.0], ..Default::default() });
        restore(&mut l, 3, &p);
        assert_eq!(l.len(), 4);
    }

    #[test]
    fn retext_and_merge() {
        let mut p = from_doc(&doc(vec![line("春天来了", [100.0, 100.0, 500.0, 200.0]), line("花开", [100.0, 220.0, 300.0, 320.0])]));
        p[0].chars[2].way = Way::Keep;
        retext(&mut p[0], "春风来了");
        assert_eq!((p[0].chars[1].text.as_str(), p[0].chars[2].way), ("风", Way::Keep));
        retext(&mut p[0], "春风又来了");
        assert_eq!(p[0].chars.len(), 5);
        assert_eq!((p[0].chars[3].text.as_str(), p[0].chars[3].way, p[0].chars[3].conf), ("来", Way::Keep, 0.9), "没动的字留着原来的设置和把握");
        assert!(p[0].chars[2].edited && !p[0].chars[0].edited);
        assert!(merge_next(&mut p, 0));
        assert_eq!((p.len(), p[0].text().as_str(), p[0].bbox), (1, "春风又来了花开", [100.0, 100.0, 500.0, 320.0]));
    }

    #[test]
    fn in_place_runs_split_by_way_and_sit_on_the_original() {
        let mut p = from_doc(&doc(vec![line("一二三四", [100.0, 100.0, 500.0, 200.0])]));
        p[0].chars[1].way = Way::Skip;
        let f = Fit { k: 0.1, o: [5.0, 5.0] };
        let px = vec![255u8; 1000 * 1400 * 4];
        let ps = in_place(&p, &px, 1000, 1400, f, &Opts::default());
        let texts: Vec<(String, f32)> = ps.iter().filter_map(|p| if let Piece::Text { text, x, .. } = p { Some((text.clone(), *x)) } else { None }).collect();
        assert_eq!(texts, [("一".to_string(), 15.0), ("三四".to_string(), 35.0)]);
        if let Piece::Text { size, space, y, .. } = &ps[0] {
            assert!((size - 8.6).abs() < 0.01);
            assert!((space - 1.4).abs() < 0.01, "{space}");
            assert!((y - 15.7).abs() < 0.01, "{y}");
        }
        // 白纸上没有图形
        assert!(!ps.iter().any(|p| matches!(p, Piece::Lines { .. })));
    }

    #[test]
    fn graphics_left_after_erasing_text_are_traced() {
        let (w, h) = (400u32, 300u32);
        let mut px = vec![255u8; (w * h * 4) as usize];
        // 一个方框图形 + 一行「字」（黑块）
        let mut dot = |x: u32, y: u32| {
            let i = ((y * w + x) * 4) as usize;
            px[i..i + 3].fill(0);
        };
        for t in 0..3 {
            for x in 200..360 {
                dot(x, 150 + t);
                dot(x, 270 + t);
            }
            for y in 150..273 {
                dot(200 + t, y);
                dot(357 + t, y);
            }
        }
        for y in 30..60 {
            for x in 30..150 {
                if (x / 10) % 2 == 0 {
                    dot(x, y);
                }
            }
        }
        let p = from_doc(&OcrDoc { width: w, height: h, lines: vec![line("文字", [25.0, 25.0, 155.0, 65.0])], ..Default::default() });
        let f = Fit { k: 0.5, o: [0.0, 0.0] };
        let ps = in_place(&p, &px, w, h, f, &Opts::default());
        let lines: Vec<&Vec<Vec<[f32; 2]>>> = ps.iter().filter_map(|p| if let Piece::Lines { polys, .. } = p { Some(polys) } else { None }).collect();
        assert_eq!(lines.len(), 1);
        let b = lines[0].iter().flatten().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |a, p| [a[0].min(p[0]), a[1].min(p[1]), a[2].max(p[0]), a[3].max(p[1])]);
        // 只描了方框（100～180 毫米 × 75～136 毫米），字的地方没有线
        assert!(b[0] > 95.0 && b[1] > 70.0 && b[2] < 185.0 && b[3] < 140.0, "{b:?}");
        let figs = figures(&px, w, h, &[[25.0, 25.0, 155.0, 65.0]]);
        assert_eq!(figs.len(), 1, "{figs:?}");
        assert!(figs[0][0] < 205.0 && figs[0][2] > 355.0);
    }

    #[test]
    fn separate_figures_become_separate_pieces() {
        // 「甲」「乙」两张图隔开，中间夹着一个零碎小点；一张图里的虚线算这张图的
        let tri = |x: f32| vec![vec![[x, 10.0], [x + 40.0, 10.0], [x + 20.0, 50.0], [x, 10.0]]];
        let mut polys = tri(0.0);
        polys.extend(tri(80.0));
        polys.push(vec![[90.0, 30.0], [95.0, 30.0]]);
        polys.push(vec![[100.0, 30.0], [105.0, 30.0]]);
        polys.push(vec![[62.0, 30.0], [62.5, 30.5]]);
        let g = clusters(polys, 4.0);
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].len(), 1);
        assert_eq!(g[1].len(), 4);
        assert!(g.iter().all(|ls| ls.iter().flatten().count() > 0));
        // 外框挨得近（缝不到 4 毫米）的还是一张图
        let mut close = tri(0.0);
        close.extend(tri(43.0));
        assert_eq!(clusters(close, 4.0).len(), 1);
    }

    #[test]
    fn paragraphs_split_headings_questions_and_indents() {
        let lines = vec![
            line("春", [450.0, 40.0, 550.0, 120.0]),
            line("盼望着，盼望着，东风来了，春天的", [140.0, 160.0, 900.0, 200.0]),
            line("脚步近了。", [100.0, 210.0, 330.0, 250.0]),
            line("一切都像刚睡醒的样子，欣欣然张开", [140.0, 260.0, 900.0, 300.0]),
            line("了眼。", [100.0, 310.0, 240.0, 350.0]),
            line("1. 课文写了哪些景物？", [100.0, 400.0, 600.0, 440.0]),
            line("(2) 找出比喻句", [100.0, 450.0, 420.0, 490.0]),
        ];
        let p = paragraphs(&from_doc(&doc(lines)));
        let got: Vec<(Para, &str)> = p.iter().map(|(k, t, _)| (*k, t.as_str())).collect();
        assert_eq!(
            got,
            [
                (Para::Heading, "春"),
                (Para::Body, "盼望着，盼望着，东风来了，春天的脚步近了。"),
                (Para::Body, "一切都像刚睡醒的样子，欣欣然张开了眼。"),
                (Para::Question, "1. 课文写了哪些景物？"),
                (Para::Question, "(2) 找出比喻句"),
            ]
        );
        assert!(is_question("十二、选择题") && is_question("（3）") && !is_question("2026年") && !is_question("(3"));
    }

    #[test]
    fn insert_is_one_group_one_undo_and_flow_stacks() {
        use crate::testkit::kit;
        use bh_config::model::MachineType;
        let k = kit("rewrite_insert", MachineType::Grbl);
        k.text(None, "一二", 20.0, 20.0);
        let hand = Hand::default();
        let pieces = vec![
            Piece::Text { text: "三四五".into(), x: 20.0, y: 60.0, w: 120.0, size: 8.0, space: 1.0, center: true, fit: None, tune: [1.0, 0.0], turn: None },
            Piece::Text { text: "一二三四五六七八九十一二三四五六七八九十一二三四五六七八九十".into(), x: 20.0, y: 60.0, w: 120.0, size: 6.0, space: 0.5, center: false, fit: None, tune: [1.0, 0.0], turn: None },
            Piece::Lines { polys: vec![vec![[0.0, 0.0], [30.0, 20.0]]], name: "图".into() },
        ];
        let pv = preview(&k.state, &pieces, &hand, true).unwrap();
        assert!(pv.len() > 10);
        let s = insert(&k.state, &pieces, &hand, "识图", true).unwrap();
        assert_eq!(s.elements.len(), 4);
        assert_eq!(s.focus_ids, [1, 2, 3]);
        let g: Vec<Option<i64>> = s.elements.iter().map(|e| crate::multi::group_of(&e.raw)).collect();
        assert!(g[0].is_none() && g[1].is_some() && g[1] == g[2] && g[2] == g[3]);
        // 往下接着排：每块在上一块下面，标题居中
        let ys: Vec<f32> = s.elements[1..].iter().map(|e| e.y_mm).collect();
        assert!(ys[0] == 60.0 && ys[1] > ys[0] + 8.0 && ys[2] > ys[1] + 6.0, "{ys:?}");
        assert!(s.elements[1].x_mm > 40.0, "{}", s.elements[1].x_mm);
        assert!(content_bottom(&k.state) > ys[2] + 15.0);
        let s = crate::excel_undo(&k.state).unwrap();
        assert_eq!(s.elements.len(), 1);
    }

    #[test]
    fn auto_layout_overflows_onto_next_pages() {
        use crate::testkit::kit;
        use bh_config::model::MachineType;
        let k = kit("rewrite_pages", MachineType::Grbl);
        let hand = Hand::default();
        // 从 200 毫米处开始排 6 段长字，一页放不下
        let para = "一二三四五六七八九十".repeat(12);
        let pieces: Vec<Piece> = (0..6).map(|_| Piece::Text { text: para.clone(), x: 15.0, y: 200.0, w: 180.0, size: 6.0, space: 0.5, center: false, fit: None, tune: [1.0, 0.0], turn: None }).collect();
        assert!(page_count(&k.state, &pieces, &hand, true) >= 2);
        let s = insert(&k.state, &pieces, &hand, "排版", true).unwrap();
        let limit = 297.0 - PAGE_BOTTOM;
        let text_of = |e: &crate::ExcelElementView| e.raw.extra.get("text").and_then(|v| v.as_str()).unwrap_or_default().to_string();
        let mut got: String = s.elements.iter().map(text_of).collect();
        for e in &s.elements {
            assert!(e.y_mm + e.h_mm <= limit + 0.5, "第一页超出：{} + {}", e.y_mm, e.h_mm);
        }
        let more = more_pages(&k.state);
        assert!(more >= 1);
        // 上一页的底图：放下一页时拿掉，撤销要一起回来，再重做又没有
        let bg = || k.state.doc.lock().unwrap().template.bg_image.clone();
        k.state.doc.lock().unwrap().template.bg_image = Some("纸.png".into());
        let keep = k.state.inner.lock().unwrap().rewrite_more.clone();
        next_page(&k.state).unwrap();
        assert_eq!(bg(), None);
        k.state.doc.lock().unwrap().undo();
        assert_eq!(bg().as_deref(), Some("纸.png"));
        k.state.doc.lock().unwrap().redo();
        assert_eq!(bg(), None);
        k.state.inner.lock().unwrap().rewrite_more = keep;
        let mut n = 0;
        while more_pages(&k.state) > 0 {
            let s = next_page(&k.state).unwrap();
            n += 1;
            // 新的一页：只有这一页的内容，从上边接着排，不出下边
            assert!(s.elements.iter().map(|e| e.y_mm).fold(f32::MAX, f32::min) >= PAGE_TOP - 0.01);
            for e in &s.elements {
                assert!(e.y_mm + e.h_mm <= limit + 0.5 || s.elements.len() == 1);
            }
            got.extend(s.elements.iter().map(text_of));
        }
        assert_eq!(n, more);
        // 一个字也没丢、没重复（切开处不留空白）
        assert_eq!(got.chars().count(), para.chars().count() * 6);
        // 撤销回到上一页
        let s = crate::excel_undo(&k.state).unwrap();
        assert!(!s.elements.is_empty());
        assert!(next_page(&k.state).is_err());

        // 表格的高度是各行加起来的
        {
            let k = kit("rewrite_bottom", MachineType::Grbl);
            let e = serde_json::from_value(serde_json::json!({"type":"sheet","x":0.0,"y":96.0,"cellWidth":[96.0],"cellHeight":[96.0,96.0]})).unwrap();
            k.state.doc.lock().unwrap().template.items.push(e);
            let b = content_bottom(&k.state);
            assert!((b - 76.2).abs() < 0.5, "{b}");
        }

        // 已有内容一直写到底下：一点也放不下，直接从新的空白页开始
        let k = kit("rewrite_pages_full", MachineType::Grbl);
        k.text(None, "一二", 20.0, 270.0);
        let few: Vec<Piece> = pieces[..1].iter().map(|p| match p {
            Piece::Text { text, x, w, size, space, .. } => Piece::Text { text: text.clone(), x: *x, y: content_bottom(&k.state) + 6.0, w: *w, size: *size, space: *space, center: false, fit: None, tune: [1.0, 0.0], turn: None },
            _ => unreachable!(),
        }).collect();
        let s = insert(&k.state, &few, &hand, "排版", true).unwrap();
        assert!(s.elements.iter().all(|e| e.y_mm >= PAGE_TOP - 0.01 && e.y_mm < 100.0), "{:?}", s.elements.iter().map(|e| e.y_mm).collect::<Vec<_>>());
        assert_eq!(more_pages(&k.state), 0);
        // 撤销回到原来那页
        assert_eq!(crate::excel_undo(&k.state).unwrap().elements.len(), 1);
    }

    #[test]
    fn lines_crossing_text_are_bridged_after_erasing() {
        // 一条横线穿过一行字（字框 100～300 × 100～140），另有一个只碰到框的短点
        let (w, h) = (400usize, 240usize);
        let mut g = vec![255u8; w * h];
        for x in 20..380 {
            for y in 119..122 {
                g[y * w + x] = 0;
            }
        }
        for y in 100..140 {
            for x in 150..156 {
                g[y * w + x] = 0;
            }
        }
        g[98 * w + 200] = 0;
        let b = bridges(&g, w, h, &[(100, 100, 200, 140), (200, 100, 300, 140)], 140);
        assert_eq!(b.len(), 1, "{b:?}");
        let (p, q, lw, _) = b[0];
        assert!(p[0].min(q[0]) < 100.0 && p[0].max(q[0]) > 300.0 && (p[1] - 120.0).abs() < 2.0 && (q[1] - 120.0).abs() < 2.0, "{b:?}");
        for y in 100..140 {
            g[y * w + 100..y * w + 300].fill(255);
        }
        draw_line(&mut g, w, h, p, q, lw, 0);
        assert!((100..300).all(|x| g[120 * w + x] == 0));
        // 字的竖笔没有回来
        assert_eq!(g[105 * w + 152], 255);

        // 三角形顶点旁的标注字：两条边从框里出来方向不同，不能连成一根弦
        let mut g = vec![255u8; w * h];
        for t in 0..120 {
            for d in 0..3 {
                g[(120 + t) * w + 200 - t + d] = 0;
                g[(120 + t) * w + 200 + t + d] = 0;
            }
        }
        assert!(bridges(&g, w, h, &[(185, 110, 215, 140)], 140).is_empty());
    }

    #[test]
    fn merged_lines_still_write_on_their_own_rows() {
        let mut p = from_doc(&doc(vec![line("一二三四", [100.0, 100.0, 500.0, 200.0]), line("五六", [100.0, 220.0, 300.0, 320.0])]));
        assert!(merge_next(&mut p, 0));
        let px = vec![255u8; 1000 * 1400 * 4];
        let ps = in_place(&p, &px, 1000, 1400, Fit { k: 0.1, o: [0.0, 0.0] }, &Opts::default());
        let rows: Vec<(String, f32)> = ps.iter().filter_map(|p| if let Piece::Text { text, fit: Some(t), .. } = p { Some((text.clone(), t[1])) } else { None }).collect();
        assert_eq!(rows, [("一二三四".to_string(), 10.0), ("五六".to_string(), 22.0)]);
    }

    /// 斜着写的一行：写回去也是斜的，压在原来那条上；只擦那一条，外框角落里的别的墨留着。
    #[test]
    fn slanted_line_is_written_back_at_its_angle() {
        use crate::testkit::kit;
        use bh_config::model::MachineType;
        let (w, h) = (800u32, 800u32);
        let s = Slant { deg: 30.0, c: [400.0, 400.0], len: 400.0, h: 50.0 };
        let mut px = vec![255u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let p = s.to_line([x as f32 + 0.5, y as f32 + 0.5]);
                let word = p[0] >= 0.0 && p[0] < 400.0 && p[0] % 100.0 < 80.0 && p[1] >= 5.0 && p[1] < 45.0;
                // 外框右上角的一条粗线，和字没关系
                let other = (480..560).contains(&x) && (310..316).contains(&y);
                if word || other {
                    px[((y * w + x) * 4) as usize..((y * w + x) * 4 + 3) as usize].fill(0);
                }
            }
        }
        let chars = (0..4).map(|i| OcrChar { text: "一二三四".chars().nth(i).unwrap().to_string(), bbox: s.hull_of([i as f32 * 100.0, 5.0, i as f32 * 100.0 + 80.0, 45.0]), conf: 0.9 }).collect();
        let l = OcrLine { text: "一二三四".into(), bbox: s.hull(), conf: 0.9, chars, slant: Some(s), adrift: false };
        let lines = from_doc(&OcrDoc { width: w, height: h, lines: vec![l], ..Default::default() });
        let f = Fit { k: 0.2, o: [10.0, 10.0] };
        let ps = in_place(&lines, &px, w, h, f, &Opts::default());
        let Some(Piece::Text { fit: Some(t), turn: Some(turn), text, .. }) = ps.iter().find(|p| matches!(p, Piece::Text { .. })) else { panic!("{ps:?}") };
        assert_eq!((text.as_str(), turn.deg, turn.at), ("一二三四", 30.0, [90.0, 90.0]));
        assert!((t[2] - t[0] - 76.0).abs() < 4.0 && t[3] - t[1] < 11.0, "转平以后又长又扁：{t:?}");
        let rest: Vec<[f32; 2]> = ps.iter().filter_map(|p| if let Piece::Lines { polys, .. } = p { Some(polys.iter().flatten().copied()) } else { None }).flatten().collect();
        assert!(!rest.is_empty() && rest.iter().all(|p| p[0] > 100.0 && p[1] < 78.0), "只剩那条粗线：{rest:?}");
        // 真写出来的墨迹在那条斜带里
        let k = kit("rewrite_slant", MachineType::Grbl);
        let text = ps.iter().find(|p| matches!(p, Piece::Text { .. })).unwrap();
        let mut doc = k.state.doc.lock().unwrap();
        let el = fitted(&mut doc, text, &Hand::default(), None, "t").unwrap();
        assert!((el.rotation.unwrap().to_degrees() - 30.0).abs() < 0.01);
        let eng = doc.engine.as_mut().unwrap();
        let (dpi, d) = (eng.canvas.dpi, eng.d.clone());
        let mut rng = Rngs::with_seed(1);
        let mut ctx = Ctx { fonts: &mut eng.fonts, rng: &mut rng, fs: &eng.fs, dpi };
        let placed = load_text(&mut ctx, &el, &d).unwrap();
        let band = Slant { deg: 30.0, c: [90.0, 90.0], len: 88.0, h: 15.0 };
        let pts: Vec<[f32; 2]> = paths_to_polylines(&placed.world_paths()).into_iter().flatten().map(|p| p.map(|v| px2mm(v, dpi))).collect();
        assert!(!pts.is_empty() && pts.iter().all(|p| band.has(*p)), "{pts:?}");
    }

    /// 带空格的行：每个字照旧用认出来的位置和把握，不退回平均分。
    #[test]
    fn spaces_do_not_cost_the_line_its_boxes() {
        let c = |t: &str, x: f32, conf: f32| OcrChar { text: t.into(), bbox: [x, 100.0, x + 40.0, 140.0], conf };
        let l = OcrLine { text: "姓名 张三".into(), bbox: [100.0, 100.0, 500.0, 140.0], conf: 0.8, chars: vec![c("姓", 100.0, 0.9), c("名", 150.0, 0.9), c("张", 400.0, 0.4), c("三", 460.0, 0.9)], ..Default::default() };
        let p = from_doc(&doc(vec![l]));
        let got: Vec<(&str, f32, f32, Way)> = p[0].chars.iter().map(|c| (c.text.as_str(), c.bbox[0], c.conf, c.way)).collect();
        assert_eq!(got, [("姓", 100.0, 0.9, Way::Hand), ("名", 150.0, 0.9, Way::Hand), (" ", 190.0, 1.0, Way::Skip), ("张", 400.0, 0.4, Way::Hand), ("三", 460.0, 0.9, Way::Hand)]);
        // 中间加一个字：两头的位置、把握不动
        let mut l = p[0].clone();
        retext(&mut l, "姓名： 张三");
        assert_eq!((l.chars[0].bbox, l.chars[4].bbox, l.chars[4].conf), (p[0].chars[0].bbox, p[0].chars[3].bbox, 0.4));
        assert!(l.chars[2].text == "：" && l.chars[2].bbox[0] >= 190.0 && l.chars[2].bbox[2] <= 400.0, "{:?}", l.chars[2]);
        // 删掉两个字，别的不动
        let mut l = p[0].clone();
        retext(&mut l, "姓名");
        assert_eq!(l.chars[..], p[0].chars[..2]);
    }

    /// 没对上位置的行：照写，但不拿它的假位置去擦原图。
    #[test]
    fn adrift_lines_do_not_erase_the_picture() {
        let (w, h) = (400u32, 300u32);
        let mut px = vec![255u8; (w * h * 4) as usize];
        for y in 150..154 {
            for x in 50..350 {
                px[((y * w + x) * 4) as usize..((y * w + x) * 4 + 3) as usize].fill(0);
            }
        }
        let mut l = line("文字", [40.0, 130.0, 360.0, 170.0]);
        let run = |l: &OcrLine| in_place(&from_doc(&OcrDoc { width: w, height: h, lines: vec![l.clone()], ..Default::default() }), &px, w, h, Fit { k: 0.5, o: [0.0, 0.0] }, &Opts { graphics: true, ..Default::default() });
        l.adrift = true;
        let ps = run(&l);
        assert!(ps.iter().any(|p| matches!(p, Piece::Text { .. })) && ps.iter().any(|p| matches!(p, Piece::Lines { .. })), "{ps:?}");
    }

    /// 字体里没有的符号照原图描；手工改成的符号和原图不一样，不描。
    #[test]
    fn symbols_missing_from_the_font_keep_their_shape() {
        use crate::testkit::kit;
        use bh_config::model::MachineType;
        let k = kit("rewrite_missing", MachineType::Grbl);
        let hand = Hand { fonts: vec!["t.gfont".into()], chances: vec![20] };
        let mut lines = from_doc(&doc(vec![line("一→二", [100.0, 100.0, 400.0, 200.0])]));
        assert_eq!(keep_missing(&k.state, &mut lines, &hand), "→");
        assert_eq!(lines[0].chars.iter().map(|c| c.way).collect::<Vec<_>>(), [Way::Hand, Way::Keep, Way::Hand]);
        let mut lines = from_doc(&doc(vec![line("一三二", [100.0, 100.0, 400.0, 200.0])]));
        retext(&mut lines[0], "一→二");
        assert_eq!(keep_missing(&k.state, &mut lines, &hand), "");
    }

    #[test]
    fn in_place_text_is_measured_onto_the_original_ink() {
        use crate::testkit::kit;
        use bh_config::model::MachineType;
        let k = kit("rewrite_fit", MachineType::Grbl);
        let t = [30.0, 50.0, 130.0, 58.0];
        let p = Piece::Text { text: "一二三四五六七八九十".into(), x: 30.0, y: 50.0, w: 200.0, size: 5.0, space: 0.0, center: false, fit: Some(t), tune: [1.0, 0.0], turn: None };
        let mut doc = k.state.doc.lock().unwrap();
        let el = fitted(&mut doc, &p, &Hand::default(), None, "t").unwrap();
        let b = ink(&mut doc, &el).unwrap();
        for (got, want) in b.iter().zip(t) {
            assert!((got - want).abs() < 2.5, "{b:?} vs {t:?}");
        }
    }

    #[test]
    fn fit_true_size_or_shrink_to_page() {
        assert_eq!(fit(2100, 2970, Some(210.0), [210.0, 297.0]), Fit { k: 0.1, o: [0.0, 0.0] });
        let f = fit(1000, 500, None, [210.0, 297.0]);
        assert!((f.k - 0.19).abs() < 1e-4 && (f.o[0] - 10.0).abs() < 1e-3);
    }
}
