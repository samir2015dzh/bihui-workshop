//! 流程图：节点外形 + 正交连线 → 折线（毫米）。
//! 框里的文字和箭头不出刀路。

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::shapes::{self, Seg};
use bh_gcode::path::SrcKind;

/// 一条线是什么、属于第几个字（同一个字的笔画编号相同）。
pub type Tag = (SrcKind, u32);

/// 连线终点箭头：长（mm，线太短时取线长的 0.6）和半宽（mm）。编辑器画的示意箭头也用这两个数，和写出来的一样大。
pub const ARROW_LEN_MM: f64 = 2.2;
pub const ARROW_HALF_W_MM: f64 = 0.95;
/// 连线标签的字号（行距，mm）。编辑器显示标签也用它。
pub const LABEL_TEXT_MM: f64 = 2.5;
/// 框里文字的字号上限（行距，mm）。
pub const BOX_TEXT_MAX_MM: f64 = 5.5;

/// 框里文字的字号（行距，mm）：框高 × 0.42，夹在 2.5～[`BOX_TEXT_MAX_MM`]；`line_cnt` 行放不下时再按行数压
/// （最小 2.2）。这是装得下时的字号，装不下（一行太长要折好几行）时输出会再按比例缩小，见 `emit_box_text`。
/// 编辑器显示框里的字用同一个算法（`bh-slint` 的 `flowgeo::text_block`）。
pub fn box_text_mm(bh: f64, line_cnt: usize) -> f64 {
    let n = line_cnt.max(1) as f32;
    let fit_gap = ((bh as f32 - 1.0).max(2.0) / n - 0.5).clamp(2.2, BOX_TEXT_MAX_MM as f32);
    ((bh as f32) * 0.42).clamp(2.5, BOX_TEXT_MAX_MM as f32).min(fit_gap) as f64
}

/// 估一行字有多宽（mm，字号 `size_mm`）：汉字等全角字算一个字号宽，半角字母数字算 0.6 个，空格 0.3 个，
/// 每个字后面加 0.4mm 字距（和排版用的字距一样）。只用来给连线标签定框宽、给编辑器折行，不用于真正排版。
pub fn estimate_width_mm(text: &str, size_mm: f64) -> f64 {
    text.chars()
        .map(|c| {
            let k = if c == ' ' || c == '\t' {
                0.3
            } else if (c as u32) < 0x2E80 {
                0.6
            } else {
                1.0
            };
            k * size_mm + 0.4
        })
        .sum()
}

/// 夹着公式的文字切出来的一段。
#[derive(Debug, Clone, PartialEq)]
pub enum MixPart<'a> {
    Text(&'a str),
    /// 成对的 `$…$`：里面的源码，和带着 `$` 的原文（排不出来时照原文写）。
    Math(&'a str, &'a str),
}

/// 按成对的 `$…$`、`$$…$$` 切开；单个的、没配对的 `$` 留在文字里。
pub fn mix_parts(t: &str) -> Vec<MixPart<'_>> {
    let mut out = Vec::new();
    let mut rest = t;
    while let Some(start) = rest.find('$') {
        let delim = if rest[start + 1..].starts_with('$') { "$$" } else { "$" };
        let open = start + delim.len();
        let Some(len) = rest[open..].find(delim) else { break };
        let end = open + len + delim.len();
        if start > 0 {
            out.push(MixPart::Text(&rest[..start]));
        }
        out.push(MixPart::Math(rest[open..open + len].trim(), &rest[start..end]));
        rest = &rest[end..];
    }
    if !rest.is_empty() {
        out.push(MixPart::Text(rest));
    }
    out
}

/// 折行时不拆开的一小块：一个字，或者一整个公式。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MixAtom {
    /// 占多宽（含后面的字距、空格），墨有多宽，基线上面、下面各多高（mm）。
    pub w: f64,
    pub ink: f64,
    pub asc: f64,
    pub desc: f64,
    /// 不能放在行首（句号、逗号、单词中间的字母）。
    pub stick: bool,
    /// 换行符。
    pub newline: bool,
}

/// 排好的一行：第几块到第几块，基线离整块上边多远，多宽（mm，已经乘过 [`MixBlock::k`]）。
#[derive(Debug, Clone, PartialEq)]
pub struct MixLine {
    pub from: usize,
    pub to: usize,
    pub y: f64,
    pub w: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MixBlock {
    /// 为了放进框里整体缩到几倍。
    pub k: f64,
    pub h: f64,
    pub lines: Vec<MixLine>,
}

/// 第 `i` 个字能不能放在行首。
pub fn mix_sticks(prev: Option<char>, c: char) -> bool {
    "，。、；：！？）》」』】”’…%,.;:!?)]}".contains(c) || (c.is_ascii_alphanumeric() && prev.is_some_and(|p| p.is_ascii_alphanumeric())) || prev.is_some_and(|p| "（《「『【“‘([{".contains(p))
}

/// 把 `size` 字号的一串块折进宽 `bw`、高 `bh` 的框里；放不下就整体缩小再折，直到放得下。
/// 写出来和编辑器画面用同一个，只是块有多宽各量各的。
pub fn mix_fit(atoms: &[MixAtom], size: f64, bw: f64, bh: f64) -> MixBlock {
    let (iw, ih) = ((bw - 2.0).max(1.0), (bh - 0.8).max(1.5));
    let wrap = |k: f64| {
        let limit = iw / k + 1e-6;
        let mut lines = Vec::new();
        let (mut from, mut x, mut i) = (0, 0.0, 0);
        while i < atoms.len() {
            let a = &atoms[i];
            if a.newline {
                lines.push((from, i));
                (from, x) = (i + 1, 0.0);
            } else if i > from && x + a.ink > limit {
                // 往回找能放在行首的；整行都拆不开就从这里硬断
                let at = (from + 1..=i).rev().find(|&j| !atoms[j].stick).unwrap_or(i);
                lines.push((from, at));
                (from, x, i) = (at, 0.0, at);
                continue;
            } else {
                x += a.w;
            }
            i += 1;
        }
        lines.push((from, atoms.len()));
        let (mut y, mut widest) = (0.0, 0.0f64);
        let lines: Vec<MixLine> = lines
            .into_iter()
            .enumerate()
            .map(|(n, (from, to))| {
                let l = &atoms[from..to];
                let asc = l.iter().map(|a| a.asc).fold(size * 0.75, f64::max);
                let desc = l.iter().map(|a| a.desc).fold(size * 0.25, f64::max);
                let w = l.iter().map(|a| a.w).sum::<f64>() - l.last().map_or(0.0, |a| a.w - a.ink);
                widest = widest.max(w);
                y += asc + if n > 0 { size * 0.1 } else { 0.0 };
                let line = MixLine { from, to, y, w };
                y += desc;
                line
            })
            .collect();
        (lines, widest, y)
    };
    let mut k = 1.0;
    let (mut lines, mut w, mut h) = wrap(k);
    for _ in 0..24 {
        if (h * k <= ih && w * k <= iw) || size * k < 0.5 {
            break;
        }
        k *= (ih / (h * k)).sqrt().min(iw / (w * k)).clamp(0.5, 0.95);
        (lines, w, h) = wrap(k);
    }
    let k = k * (ih / (h * k)).min(iw / (w * k)).min(1.0);
    for l in &mut lines {
        l.y *= k;
        l.w *= k;
    }
    MixBlock { k, h: h * k, lines }
}

/// 连线标签的框（左、上、宽、高，mm）：底边中点在线中点上方 0.5mm，宽按字数估（至少 24mm），每行高 4.5mm。
/// 以前固定 24×4.5，长标签排不下的部分直接丢了。
pub fn label_box(label: &str, mid: [f64; 2]) -> [f64; 4] {
    let lines: Vec<&str> = label.trim().split('\n').collect();
    let w = lines.iter().map(|l| estimate_width_mm(l.trim(), LABEL_TEXT_MM) + 3.0).fold(24.0, f64::max);
    let h = 4.5 * lines.len().max(1) as f64;
    [mid[0] - w / 2.0, mid[1] - 0.5 - h, w, h]
}

/// 连线标签落在哪：线中间那一段的中点。
pub fn label_mid(pts: &[[f64; 2]]) -> Option<[f64; 2]> {
    let mid = pts.len() / 2;
    let (p0, p1) = (*pts.get(mid.checked_sub(1)?)?, *pts.get(mid)?);
    let m = [(p0[0] + p1[0]) * 0.5, (p0[1] + p1[1]) * 0.5];
    (m[0].is_finite() && m[1].is_finite()).then_some(m)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub id: String,
    pub shape: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub right: String,
    #[serde(default = "default_align")]
    pub align: i32,
    /// 框线画成虚线。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dash: bool,
}

fn default_align() -> i32 {
    1
}

impl Node {
    fn cx(&self) -> f64 {
        self.x + self.w / 2.0
    }

    fn cy(&self) -> f64 {
        self.y + self.h / 2.0
    }

    /// 边锚点：N/E/S/W 的边中点；认不出的边按 W 算。
    fn anchor(&self, side: &str) -> [f64; 2] {
        match side {
            "N" => [self.cx(), self.y],
            "S" => [self.cx(), self.y + self.h],
            "E" => [self.x + self.w, self.cy()],
            _ => [self.x, self.cy()],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Link {
    pub from: String,
    pub to: String,
    pub from_side: String,
    pub to_side: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub bends: Vec<[f64; 2]>,
    /// 走线：空是折线，`curve` 曲线，`straight` 直线。默认值都不写进文件，旧文件原样不变。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub line: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_arrow: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dash: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Diagram {
    pub nodes: Vec<Node>,
    pub links: Vec<Link>,
    /// 框里的字用哪些手写字体；没设过的照旧用字体库里的第一款。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fonts: Vec<String>,
}

/// 坐标、宽高的上限（毫米）。坏文件里写个天文数字，画网格、定画面大小时会卡死。
const MAX_AT_MM: f64 = 5000.0;
pub const MAX_SIZE_MM: f64 = 2000.0;

fn num(v: &Value, k: &str, def: f64) -> f64 {
    // Gson：缺键保留字段初值；null 对原始类型也保留初值
    v.get(k).and_then(Value::as_f64).unwrap_or(def)
}

fn flag(v: &Value, k: &str) -> bool {
    v.get(k).and_then(Value::as_bool).unwrap_or(false)
}

fn text(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_string)
}

/// 从这条边出去的方向。
fn side_dir(s: &str) -> [f64; 2] {
    match s {
        "N" => [0.0, -1.0],
        "S" => [0.0, 1.0],
        "E" => [1.0, 0.0],
        _ => [-1.0, 0.0],
    }
}

/// 过每个控制点的光滑曲线，两头垂直于框边。
fn smooth(c: &[[f64; 2]], out: [f64; 2], back: [f64; 2]) -> Vec<[f64; 2]> {
    let n = c.len();
    if n < 2 || c.iter().flatten().any(|v| !v.is_finite()) {
        return c.to_vec();
    }
    let dist = |i: usize| (c[i + 1][0] - c[i][0]).hypot(c[i + 1][1] - c[i][1]);
    let mut pts = vec![c[0]];
    for i in 0..n - 1 {
        let len = dist(i);
        // 中间点的切线沿前后两点的连线，长度按本段取，拐点靠得近也不打圈
        let mid = |k: usize| {
            let v = [c[k + 1][0] - c[k - 1][0], c[k + 1][1] - c[k - 1][1]];
            let l = v[0].hypot(v[1]).max(1e-9);
            [v[0] / l * len, v[1] / l * len]
        };
        let a = if i == 0 { [out[0] * len * 1.3, out[1] * len * 1.3] } else { mid(i) };
        let b = if i + 2 == n { [-back[0] * len * 1.3, -back[1] * len * 1.3] } else { mid(i + 1) };
        let steps = ((len / 0.8).ceil() as usize).clamp(8, 120);
        for s in 1..=steps {
            let t = s as f64 / steps as f64;
            let (t2, t3) = (t * t, t * t * t);
            let h = [2.0 * t3 - 3.0 * t2 + 1.0, t3 - 2.0 * t2 + t, 3.0 * t2 - 2.0 * t3, t3 - t2];
            pts.push([0, 1].map(|k| h[0] * c[i][k] + h[1] * a[k] + h[2] * c[i + 1][k] + h[3] * b[k]));
        }
        if let Some(p) = pts.last_mut() {
            *p = c[i + 1];
        }
    }
    pts
}

/// 把线切成虚线：每段约 2.4mm、空 1.6mm，微调到两头都落在实段上。
pub fn dashes(p: &[[f64; 2]]) -> Vec<Vec<[f64; 2]>> {
    const ON: f64 = 2.4;
    const OFF: f64 = 1.6;
    let total: f64 = p.windows(2).map(|s| (s[1][0] - s[0][0]).hypot(s[1][1] - s[0][1])).sum();
    if !total.is_finite() || total <= ON * 2.0 || total > 1e5 {
        return vec![p.to_vec()];
    }
    let n = ((total + OFF) / (ON + OFF)).round().max(1.0);
    let k = total / (n * (ON + OFF) - OFF);
    let (on, off) = (ON * k, OFF * k);
    let mut out = Vec::new();
    let (mut pen, mut left, mut cur) = (true, on, vec![p[0]]);
    for s in p.windows(2) {
        let (mut a, b) = (s[0], s[1]);
        loop {
            let d = (b[0] - a[0]).hypot(b[1] - a[1]);
            if d <= left {
                left -= d;
                if pen && d > 0.0 {
                    cur.push(b);
                }
                break;
            }
            let t = left / d;
            a = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
            if pen {
                cur.push(a);
                out.push(std::mem::take(&mut cur));
            } else {
                cur = vec![a];
            }
            pen = !pen;
            left = if pen { on } else { off };
        }
    }
    if pen && cur.len() >= 2 {
        out.push(cur);
    }
    out
}

impl Diagram {
    /// Gson 读进来再清理（去掉坐标不合法、没有 id、id 重复的节点；宽高不合法按 40×14；
    /// 去掉两端节点不存在的连线和不合法的拐点）。
    pub fn from_json(s: &str) -> Diagram {
        let Ok(v) = serde_json::from_str::<Value>(s) else { return Diagram::default() };
        let fonts = v.get("fonts").and_then(Value::as_array).into_iter().flatten().filter_map(|f| f.as_str().map(String::from)).collect();
        let mut d = Diagram { fonts, ..Default::default() };
        let mut ids = std::collections::HashSet::new();
        for n in v.get("nodes").and_then(Value::as_array).into_iter().flatten() {
            if n.is_null() {
                continue;
            }
            let (x, y) = (num(n, "x", 0.0), num(n, "y", 0.0));
            let Some(id) = text(n, "id").filter(|s| !s.is_empty()) else { continue };
            if !x.is_finite() || !y.is_finite() || !ids.insert(id.clone()) {
                continue;
            }
            let mut w = num(n, "w", 40.0);
            let mut h = num(n, "h", 14.0);
            if !w.is_finite() || w <= 0.0 {
                w = 40.0;
            }
            if !h.is_finite() || h <= 0.0 {
                h = 14.0;
            }
            let (x, y) = (x.clamp(-MAX_AT_MM, MAX_AT_MM), y.clamp(-MAX_AT_MM, MAX_AT_MM));
            (w, h) = (w.min(MAX_SIZE_MM), h.min(MAX_SIZE_MM));
            let shape = text(n, "shape").unwrap_or_else(|| "round".into());
            let node_text = text(n, "text").unwrap_or_default();
            let right = text(n, "right").unwrap_or_default();
            let align = n.get("align").and_then(Value::as_i64).map_or(1, |v| v as i32);
            d.nodes.push(Node { id, shape, x, y, w, h, text: node_text, right, align, dash: flag(n, "dash") });
        }
        for l in v.get("links").and_then(Value::as_array).into_iter().flatten() {
            let (Some(from), Some(to)) = (text(l, "from"), text(l, "to")) else { continue };
            if !ids.contains(&from) || !ids.contains(&to) {
                continue;
            }
            let bends = l
                .get("bends")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|p| {
                    let a = p.as_array()?;
                    let (x, y) = (a.first()?.as_f64()?, a.get(1)?.as_f64()?);
                    (x.is_finite() && y.is_finite()).then(|| [x, y].map(|v| v.clamp(-MAX_AT_MM, MAX_AT_MM)))
                })
                .collect();
            d.links.push(Link {
                from,
                to,
                from_side: text(l, "fromSide").unwrap_or_else(|| "S".into()),
                to_side: text(l, "toSide").unwrap_or_else(|| "N".into()),
                label: text(l, "label").unwrap_or_default(),
                bends,
                line: text(l, "line").filter(|s| s == "curve" || s == "straight").unwrap_or_default(),
                no_arrow: flag(l, "noArrow"),
                dash: flag(l, "dash"),
            });
        }
        d
    }

    /// 序列化为与 等价的格式化 JSON 字符串。
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{\"nodes\":[],\"links\":[]}".into())
    }

    /// 最小 `[210.0, 297.0]`，按 `n.x + n.w + 10` 取上整。
    pub fn bounds(&self) -> [f64; 2] {
        let mut w = 210.0_f64;
        let mut h = 297.0_f64;
        for n in &self.nodes {
            w = w.max(n.x + n.w + 10.0);
            h = h.max(n.y + n.h + 10.0);
        }
        [w.ceil(), h.ceil()]
    }

    /// 全部内容（框、连线、箭头、连线标签）的外接框 `[左, 上, 右, 下]`（毫米，不留白）；没有内容时 `None`。
    /// 框里的字总是缩到框里（见 `emit_box_text`），按框算就够；连线标签按 [`label_box`] 算。
    pub fn content_bounds(&self) -> Option<[f64; 4]> {
        let mut b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        let mut add = |x: f64, y: f64| {
            if x.is_finite() && y.is_finite() {
                b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
            }
        };
        for n in &self.nodes {
            add(n.x, n.y);
            add(n.x + n.w, n.y + n.h);
        }
        for p in self.to_paths() {
            for pt in p {
                add(pt[0], pt[1]);
            }
        }
        for l in &self.links {
            let (Some(a), Some(c)) = (self.node(&l.from), self.node(&l.to)) else { continue };
            let pts = Self::track(l, a, c);
            // 箭头两翼会伸出线外一点
            for pt in Self::arrow_head(l, &pts).into_iter().flatten() {
                add(pt[0], pt[1]);
            }
            if !l.label.trim().is_empty() {
                if let Some(m) = label_mid(&pts) {
                    let r = label_box(&l.label, m);
                    add(r[0], r[1]);
                    add(r[0] + r[2], r[1] + r[3]);
                }
            }
        }
        b[0].is_finite().then_some(b)
    }

    /// 有内容跑到左边、上边外面（坐标为负，画面上看不见、放进画布会画到框外）：整张图挪回来，留 2mm 边。
    pub fn bring_in(&mut self) {
        let Some([x0, y0, _, _]) = self.content_bounds() else { return };
        let dx = if x0 < 0.0 { 2.0 - x0 } else { 0.0 };
        let dy = if y0 < 0.0 { 2.0 - y0 } else { 0.0 };
        if dx == 0.0 && dy == 0.0 {
            return;
        }
        for n in &mut self.nodes {
            n.x += dx;
            n.y += dy;
        }
        for b in self.links.iter_mut().flat_map(|l| &mut l.bends) {
            b[0] += dx;
            b[1] += dy;
        }
    }

    /// 紧凑几何外接框（毫米，含连线拐点、箭头、连线标签与 2mm 留白，供桌面端新建紧凑流程图元素定框高宽）。
    /// 以前只算框和线，长标签伸出框外的部分不算进去。节点坐标是负数时，负的那一截也算进宽高
    /// （元素从 0 开始，要让负坐标的内容落进框里，调用方得先把整张图挪到正坐标，见 [`Self::content_bounds`]）。
    pub fn tight_bounds(&self) -> [f64; 2] {
        let Some(b) = self.content_bounds() else { return [10.0, 10.0] };
        let (min_x, min_y) = (b[0].min(0.0), b[1].min(0.0));
        [(b[2] + 2.0).max(10.0) - min_x, (b[3] + 2.0).max(10.0) - min_y]
    }

    fn node(&self, id: &str) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }

    fn parts(n: &Node) -> Vec<Vec<Seg>> {
        match n.shape.as_str() {
            "header" => vec![shapes::rect(n.x, n.y, n.w, n.h), shapes::rect(n.x + n.w / 2.0 - 0.1, n.y, 0.2, n.h)],
            "rect" => vec![shapes::rect(n.x, n.y, n.w, n.h)],
            "ellipse" => vec![shapes::ellipse(n.x, n.y, n.w, n.h)],
            "diamond" => {
                // GeneralPath（Path2D.Float）：坐标先转 float 存
                let f = |v: f64| v as f32 as f64;
                vec![vec![
                    Seg::Move(f(n.cx()), f(n.y)),
                    Seg::Line(f(n.x + n.w), f(n.cy())),
                    Seg::Line(f(n.cx()), f(n.y + n.h)),
                    Seg::Line(f(n.x), f(n.cy())),
                    // 原实现这里只有 closePath，展平时被丢掉，左上边写不出来；这里有意画回起点
                    Seg::Line(f(n.cx()), f(n.y)),
                    Seg::Close,
                ]]
            }
            _ => vec![shapes::round_rect(n.x, n.y, n.w, n.h, 3.0, 3.0)],
        }
    }

    /// 正交折线。
    fn route(a: &Node, sa: &str, b: &Node, sb: &str) -> Vec<[f64; 2]> {
        let p = a.anchor(sa);
        let q = b.anchor(sb);
        let is_h = |s: &str| s == "E" || s == "W";
        if sa == "E" && sb == "W" && p[0] >= q[0] {
            let right = (a.x + a.w).max(b.x + b.w) + 3.0;
            let left = a.x.min(b.x) - 3.0;
            let top = a.y.min(b.y) - 3.0;
            return vec![p, [right, p[1]], [right, top], [left, top], [left, q[1]], q];
        }
        if sa == "W" && sb == "E" && p[0] <= q[0] {
            let left = a.x.min(b.x) - 3.0;
            let right = (a.x + a.w).max(b.x + b.w) + 3.0;
            let top = a.y.min(b.y) - 3.0;
            return vec![p, [left, p[1]], [left, top], [right, top], [right, q[1]], q];
        }
        let mut pts = vec![p];
        if is_h(sa) && is_h(sb) {
            let mx = (p[0] + q[0]) / 2.0;
            pts.push([mx, p[1]]);
            pts.push([mx, q[1]]);
        } else if !is_h(sa) && !is_h(sb) {
            let my = (p[1] + q[1]) / 2.0;
            pts.push([p[0], my]);
            pts.push([q[0], my]);
        } else if is_h(sa) {
            pts.push([q[0], p[1]]);
        } else {
            pts.push([p[0], q[1]]);
        }
        pts.push(q);
        pts
    }

    /// 实际画出来的线（毫米）：屏幕、导出和刀路都用它。
    pub fn track(l: &Link, a: &Node, b: &Node) -> Vec<[f64; 2]> {
        let c = Self::route_link(l, a, b);
        if l.line == "curve" { smooth(&c, side_dir(&l.from_side), side_dir(&l.to_side)) } else { c }
    }

    /// 箭头的方向从哪一点看过来。曲线的点很密，要往回找远一点。
    pub fn arrow_from(l: &Link, pts: &[[f64; 2]]) -> Option<[f64; 2]> {
        let end = *pts.last()?;
        if l.line != "curve" {
            return pts.len().checked_sub(2).map(|i| pts[i]);
        }
        pts.iter().rev().find(|p| (p[0] - end[0]).hypot(p[1] - end[1]) >= 2.2).or(pts.first()).copied()
    }

    /// 线的控制点：两头加中间的拐点。
    /// 原实现 `Diagram.route(Link, Node, Node)`：有手工拐点时用它们当中间点。
    pub fn route_link(l: &Link, a: &Node, b: &Node) -> Vec<[f64; 2]> {
        if !l.line.is_empty() {
            let mut pts = vec![a.anchor(&l.from_side)];
            pts.extend(l.bends.iter().copied());
            pts.push(b.anchor(&l.to_side));
            return pts;
        }
        let auto = Self::route(a, &l.from_side, b, &l.to_side);
        if l.bends.is_empty() || auto.len() < 2 {
            return auto;
        }
        let mut pts = vec![auto[0]];
        pts.extend(l.bends.iter().copied());
        pts.push(auto[auto.len() - 1]);
        pts
    }

    /// 每个节点外形按 0.3mm 展平（至少 2 个点才要），再加每条连线（毫米）。
    pub fn to_paths(&self) -> Vec<Vec<[f64; 2]>> {
        let mut out = Vec::new();
        for n in &self.nodes {
            for s in Self::parts(n) {
                let pts: Vec<[f64; 2]> = shapes::flatten(&s, 0.3).into_iter().map(|(x, y)| [x, y]).collect();
                if pts.len() >= 2 {
                    if n.dash { out.extend(dashes(&pts)) } else { out.push(pts) }
                }
            }
        }
        for l in &self.links {
            if let (Some(a), Some(b)) = (self.node(&l.from), self.node(&l.to)) {
                let pts = Self::track(l, a, b);
                if l.dash { out.extend(dashes(&pts)) } else { out.push(pts) }
            }
        }
        out
    }

    /// 完整带文字、双格表头 `right`、连线 `label`、连线终点箭头与 `$LaTeX$` 内嵌公式的毫米折线刀路。
    pub fn to_rich_paths(&self, ctx: &mut crate::layout::Ctx) -> Vec<Vec<[f64; 2]>> {
        self.to_rich_tagged(ctx).into_iter().map(|p| p.0).collect()
    }

    /// 同 [`Self::to_rich_paths`]，每条线带上是什么：框线、连线、箭头是图形，框里和连线上的字是文字（标点是标点），公式是公式。
    /// 笔锋只认文字，所以流程图里的字也能带笔锋。
    pub fn to_rich_tagged(&self, ctx: &mut crate::layout::Ctx) -> Vec<(Vec<[f64; 2]>, Tag)> {
        let mut out: Vec<(Vec<[f64; 2]>, Tag)> = self.to_paths().into_iter().map(|p| (p, (SrcKind::Graphic, 0))).collect();
        // 文字的字号从 1_000_000 往上一个一个发（图形的线按下标编号，不会到这么大）
        let mut ids = TEXT_ID_BASE;
        let default_font: Vec<String> =
            if self.fonts.is_empty() { ctx.fonts.file_names().next().into_iter().collect() } else { ctx.fonts.resolve_missing(&self.fonts) };

        // 1. 连线箭头与连线标签
        for l in &self.links {
            if let (Some(a), Some(b)) = (self.node(&l.from), self.node(&l.to)) {
                let pts = Self::track(l, a, b);
                if pts.len() >= 2 {
                    out.extend(Self::arrow_head(l, &pts).map(|h| (h, (SrcKind::Graphic, 0))));
                    if !l.label.trim().is_empty() {
                        if let Some(mid) = label_mid(&pts) {
                            let [x, y, w, h] = label_box(&l.label, mid);
                            let m = out.len();
                            Self::emit_box_text(ctx, &default_font, &l.label, x, y, w, h, 1, LABEL_TEXT_MM, &mut out);
                            renumber(&mut out, m, &mut ids);
                        }
                    }
                }
            }
        }

        // 2. 节点框内文字（含双格表头 `header` 右格 `right` 与 `$...$` 公式）
        for n in &self.nodes {
            let cap = BOX_TEXT_MAX_MM;
            if n.shape == "header" {
                let m = out.len();
                Self::emit_box_text(ctx, &default_font, &n.text, n.x, n.y, n.w * 0.5, n.h, n.align, cap, &mut out);
                renumber(&mut out, m, &mut ids);
                let m = out.len();
                Self::emit_box_text(ctx, &default_font, &n.right, n.x + n.w * 0.5, n.y, n.w * 0.5, n.h, n.align, cap, &mut out);
                renumber(&mut out, m, &mut ids);
            } else {
                let m = out.len();
                Self::emit_box_text(ctx, &default_font, &n.text, n.x, n.y, n.w, n.h, n.align, cap, &mut out);
                renumber(&mut out, m, &mut ids);
            }
        }
        // 图形各条线编号不同（选区时一条条算）
        for (i, p) in out.iter_mut().enumerate() {
            if p.1 .0 == SrcKind::Graphic {
                p.1 .1 = i as u32;
            }
        }
        out
    }

    /// 这条线终点的箭头（设成没有箭头、线太短时 `None`）。
    fn arrow_head(l: &Link, pts: &[[f64; 2]]) -> Option<Vec<[f64; 2]>> {
        if l.no_arrow || pts.len() < 2 {
            return None;
        }
        match Self::arrow_from(l, pts) {
            Some(p) if l.line == "curve" => Self::arrow_head_for_polyline(&[p, pts[pts.len() - 1]]),
            _ => Self::arrow_head_for_polyline(pts),
        }
    }

    fn arrow_head_for_polyline(pts: &[[f64; 2]]) -> Option<Vec<[f64; 2]>> {
        let p1 = *pts.last()?;
        if !p1[0].is_finite() || !p1[1].is_finite() {
            return None;
        }
        for &p0 in pts[..pts.len() - 1].iter().rev() {
            if !p0[0].is_finite() || !p0[1].is_finite() {
                continue;
            }
            let dx = p1[0] - p0[0];
            let dy = p1[1] - p0[1];
            let len = dx.hypot(dy);
            if len.is_finite() && len >= 0.2 {
                let (ux, uy) = (dx / len, dy / len);
                let (nx, ny) = (-uy, ux);
                let al = ARROW_LEN_MM.min(len * 0.6);
                let aw = ARROW_HALF_W_MM;
                return Some(vec![
                    [p1[0] - ux * al + nx * aw, p1[1] - uy * al + ny * aw],
                    p1,
                    [p1[0] - ux * al - nx * aw, p1[1] - uy * al - ny * aw],
                ]);
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_box_text(
        ctx: &mut crate::layout::Ctx,
        default_font: &[String],
        body: &str,
        bx: f64,
        by: f64,
        bw: f64,
        bh: f64,
        align: i32,
        cap_mm: f64,
        out: &mut Vec<(Vec<[f64; 2]>, Tag)>,
    ) {
        let t = body.trim();
        if t.is_empty() || !bx.is_finite() || !by.is_finite() || !bw.is_finite() || !bh.is_finite() || bw <= 2.0 || bh <= 2.0 {
            return;
        }
        // 支持整段 `$$...$$` 或单对 `$...$`（内部不含额外 `$`）公式直接渲染为矢量刀路
        let pure_latex = if let Some(inner) = t.strip_prefix("$$").and_then(|s| s.strip_suffix("$$")) {
            let trimmed = inner.trim();
            (!trimmed.is_empty() && !trimmed.contains('$')).then_some(trimmed)
        } else if let Some(inner) = t.strip_prefix('$').and_then(|s| s.strip_suffix('$')) {
            let trimmed = inner.trim();
            (!trimmed.is_empty() && !trimmed.contains('$')).then_some(trimmed)
        } else {
            None
        };
        if let Some(latex) = pure_latex {
            let sz = (bh * 0.48).clamp(2.8, 7.0);
            if let Ok(f) = bh_formula::outline_mm(latex, sz) {
                let scale = ((bw - 2.0).max(0.5) / f.width.max(0.1)).min((bh - 1.5).max(0.5) / f.height.max(0.1)).min(1.0);
                let fw = f.width * scale;
                let fh = f.height * scale;
                let ox = match align {
                    0 => bx + 1.5,
                    2 => bx + (bw - fw - 1.5).max(0.5),
                    _ => bx + (bw - fw) * 0.5,
                };
                let oy = by + (bh - fh) * 0.5;
                for poly in f.paths {
                    if poly.len() >= 2 {
                        out.push((poly.into_iter().map(|[x, y]| [ox + x * scale, oy + y * scale]).collect(), (SrcKind::Formula, 0)));
                    }
                }
                return;
            }
        }

        // 文字里夹着 `$...$`（如「设 $x^2$ 大于 0」）：文字和公式一起折行，按基线对齐
        if t.contains('$') && Self::emit_inline_mixed_math(ctx, default_font, t, bx, by, bw, bh, align, cap_mm, out) {
            return;
        }

        if default_font.is_empty() {
            return;
        }
        // 没排成公式的 `$` 照原文写（单个 `$`、没配对的、公式解析不了的）：以前把所有 `$` 都删掉，「$5」写成「5」
        let line_cnt = t.lines().count().max(1);
        let gap0 = (box_text_mm(bh, line_cnt) as f32).min(cap_mm as f32);
        let inner_w = (bw as f32 - 1.6).max(1.0);
        let inner_h = (bh as f32 - 0.8).max(1.5);
        let d = bh_config::DefaultConfig::default();
        let mut pi = bh_config::model::PageInfo::defaults(&d);
        pi.page_width = inner_w;
        pi.page_height = inner_h;
        pi.line_gap = gap0;
        pi.line_gap_offset = 0.4;
        pi.space = 0.4;
        pi.font_size = 100.0;
        pi.font_path = Some(default_font.to_vec());
        pi.font_chance = Some(vec![1; default_font.len()]);

        let mut gl = Vec::new();
        let (_, cut) = crate::layout::layout_checked(ctx, t, &pi, &mut gl, 0.0);
        // 最后整体再缩的比例（字号已经缩到底还放不下时才用）
        let mut shrink = 1.0_f64;
        if cut {
            // 装不下（字多、一行太长折了好几行）：以前框高排几行算几行，后面的字静默丢掉，编辑器里看得见、写出来没有。
            // 现在字号按比例缩小再排（折行跟着重算），直到整段都放进框里；纸高放开，排的时候不截断，只量排出来多高
            pi.page_height = 10_000.0;
            let ink_mm = |ctx: &crate::layout::Ctx, gl: &[bh_gcode::Path]| -> (f32, f32) {
                let b = crate::geom::bounds_all(gl);
                if gl.is_empty() || !b.a.is_finite() || !b.c.is_finite() {
                    return (0.0, 0.0);
                }
                (ctx.px2mm(b.c - b.a), ctx.px2mm(b.d - b.b))
            };
            let mut s = 1.0_f32;
            gl.clear();
            crate::layout::layout(ctx, t, &pi, &mut gl, 0.0);
            let (mut w, mut h) = ink_mm(ctx, &gl);
            for _ in 0..16 {
                if h <= inner_h || gap0 * s < 0.5 {
                    break;
                }
                // 宽度固定时，字号缩到 s 倍，行数大约跟着缩 s 倍、行高也缩 s 倍，总高约 s² 倍
                s *= (inner_h / h).sqrt().clamp(0.5, 0.95);
                pi.line_gap = gap0 * s;
                pi.line_gap_offset = 0.4 * s;
                pi.space = 0.4 * s;
                gl.clear();
                crate::layout::layout(ctx, t, &pi, &mut gl, 0.0);
                (w, h) = ink_mm(ctx, &gl);
            }
            // 字号缩到底还放不下（或者单个字比框还宽）：整块按比例缩进框里
            if h > inner_h || w > inner_w {
                shrink = (inner_h / h.max(0.01)).min(inner_w / w.max(0.01)).min(1.0) as f64;
            }
        }
        if gl.is_empty() {
            return;
        }
        let b = crate::geom::bounds_all(&gl);
        if !b.a.is_finite() || !b.c.is_finite() {
            return;
        }
        let mm = |ctx: &crate::layout::Ctx, px: f32| ctx.px2mm(px) as f64 * shrink;
        let tw_mm = mm(ctx, b.c - b.a);
        let th_mm = mm(ctx, b.d - b.b);
        let ox = match align {
            0 => bx + 1.5 - mm(ctx, b.a),
            2 => bx + bw - 1.5 - tw_mm - mm(ctx, b.a),
            _ => bx + (bw - tw_mm) * 0.5 - mm(ctx, b.a),
        };
        let oy = by + (bh - th_mm) * 0.5 - mm(ctx, b.b);

        for p in &gl {
            let kind = (text_kind(p.src.kind), p.src.ch);
            let mut cur_seg: Vec<[f64; 2]> = Vec::new();
            for (ty, px_x, px_y) in p.iter() {
                let pt = [ox + mm(ctx, px_x), oy + mm(ctx, px_y)];
                if ty == bh_gcode::MOVE {
                    if cur_seg.len() >= 2 {
                        out.push((std::mem::take(&mut cur_seg), kind));
                    } else {
                        cur_seg.clear();
                    }
                    cur_seg.push(pt);
                } else if ty == bh_gcode::LINE {
                    cur_seg.push(pt);
                }
            }
            if cur_seg.len() >= 2 {
                out.push((cur_seg, kind));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_inline_mixed_math(
        ctx: &mut crate::layout::Ctx,
        default_font: &[String],
        t: &str,
        bx: f64,
        by: f64,
        bw: f64,
        bh: f64,
        align: i32,
        cap_mm: f64,
        out: &mut Vec<(Vec<[f64; 2]>, Tag)>,
    ) -> bool {
        let sz = box_text_mm(bh, t.lines().count()).min(cap_mm);
        let mut atoms: Vec<MixInk> = Vec::new();
        let mut found_math = false;
        // 还没排的普通文字：排不出来的公式连同两边的 `$` 照原文当文字写
        let mut plain = String::new();
        for part in mix_parts(t) {
            match part {
                MixPart::Text(s) => plain.push_str(s),
                MixPart::Math(src, raw) => match bh_formula::outline_mm(src, sz) {
                    Ok(f) => {
                        Self::plain_atoms(ctx, default_font, &plain, sz, &mut atoms);
                        plain.clear();
                        found_math = true;
                        // 公式四周自带的留白不要，两边各空一点
                        let (pad, side) = (bh_formula::PAD_EM * sz, 0.12 * sz);
                        let ink = (f.width - 2.0 * pad).max(0.3) + side;
                        let atom = MixAtom { w: ink + side, ink, asc: f.baseline - pad, desc: f.height - f.baseline - pad, ..Default::default() };
                        let polys = f.paths.into_iter().map(|p| (p.into_iter().map(|[x, y]| [x - pad + side, y - f.baseline]).collect(), (SrcKind::Formula, 0))).collect();
                        atoms.push((atom, polys));
                    }
                    Err(_) => plain.push_str(raw),
                },
            }
        }
        if !found_math {
            return false;
        }
        Self::plain_atoms(ctx, default_font, &plain, sz, &mut atoms);
        let (sizes, polys): (Vec<MixAtom>, Vec<_>) = atoms.into_iter().unzip();
        let b = mix_fit(&sizes, sz, bw, bh);
        let oy = by + (bh - b.h) * 0.5;
        let mut polys = polys.into_iter();
        // 每一块的字号都从 0 数：块与块之间错开，不撞号
        let mut base = 0u32;
        let mut seen = 0;
        for l in &b.lines {
            let mut x = match align {
                0 => bx + 1.5,
                2 => bx + (bw - l.w - 1.5).max(0.5),
                _ => bx + (bw - l.w) * 0.5,
            };
            // 换行符那一块不在任何一行里
            polys.by_ref().take(l.from - seen).for_each(drop);
            seen = l.to;
            for (a, ps) in sizes[l.from..l.to].iter().zip(polys.by_ref().take(l.to - l.from)) {
                let mut top = 0u32;
                for (poly, kind) in ps {
                    if poly.len() >= 2 {
                        top = top.max(kind.1);
                        out.push((poly.into_iter().map(|[px, py]| [x + px * b.k, oy + l.y + py * b.k]).collect(), (kind.0, base.saturating_add(kind.1))));
                    }
                }
                base = base.saturating_add(top).saturating_add(1);
                x += a.w * b.k;
            }
        }
        true
    }

    /// 一段普通文字拆成一个字一块，接在 `out` 后面。
    fn plain_atoms(ctx: &mut crate::layout::Ctx, default_font: &[String], text: &str, sz: f64, out: &mut Vec<MixInk>) {
        let space = 0.3 * sz;
        let d = bh_config::DefaultConfig::default();
        let mut pi = bh_config::model::PageInfo::defaults(&d);
        pi.page_width = 100_000.0;
        pi.page_height = 50.0;
        pi.line_gap = sz as f32;
        pi.line_gap_offset = 0.5;
        pi.space = 0.4;
        pi.font_size = 100.0;
        pi.font_path = Some(default_font.to_vec());
        pi.font_chance = Some(vec![1; default_font.len()]);
        let base = 0.75 * sz * ctx.fs.base_line as f64;
        for (n, line) in text.split('\n').enumerate() {
            if n > 0 {
                out.push((MixAtom { newline: true, ..Default::default() }, Vec::new()));
            }
            // 开头的空格算在前一块后面
            let lead = line.chars().take_while(|c| c.is_whitespace()).count();
            if let Some((a, _)) = out.last_mut().filter(|a| lead > 0 && !a.0.newline) {
                a.w += lead as f64 * space;
            }
            let line = line.trim_start();
            if line.trim().is_empty() || default_font.is_empty() {
                continue;
            }
            // 先排成长长的一行，再按字拆开：字的大小、间距、抖动都和别处写的一样
            let mut gl = Vec::new();
            crate::layout::layout(ctx, line, &pi, &mut gl, 0.0);
            let cs: Vec<char> = line.chars().collect();
            // 排版按 UTF-16 数第几个字
            let mut at = Vec::new();
            for (i, c) in cs.iter().enumerate() {
                at.extend(std::iter::repeat_n(i, c.len_utf16()));
            }
            // (第几个字, 左, 右, 笔画)
            type Ink = (usize, f64, f64, Vec<(Vec<[f64; 2]>, Tag)>);
            let mut inks: Vec<Ink> = Vec::new();
            for p in &gl {
                let kind = (text_kind(p.src.kind), 0);
                let mut segs: Vec<Vec<[f64; 2]>> = Vec::new();
                for (ty, x, y) in p.iter() {
                    let pt = [ctx.px2mm(x) as f64, ctx.px2mm(y) as f64 - base];
                    if ty == bh_gcode::MOVE || segs.is_empty() {
                        segs.push(Vec::new());
                    }
                    segs.last_mut().unwrap().push(pt);
                }
                segs.retain(|s| s.len() >= 2);
                let (x0, x1) = segs.iter().flatten().fold((f64::MAX, f64::MIN), |(a, b), q| (a.min(q[0]), b.max(q[0])));
                if !(x0.is_finite() && x1.is_finite()) || x0 > x1 {
                    continue;
                }
                let i = at.get(p.src.ch as usize).copied().unwrap_or(0);
                let segs = segs.into_iter().map(|s| (s, kind));
                match inks.last_mut() {
                    Some(k) if k.0 == i => {
                        (k.1, k.2) = (k.1.min(x0), k.2.max(x1));
                        k.3.extend(segs);
                    }
                    _ => inks.push((i, x0, x1, segs.collect())),
                }
            }
            let lefts: Vec<f64> = inks.iter().map(|k| k.1).collect();
            for (n, (i, x0, x1, segs)) in inks.into_iter().enumerate() {
                let ink = (x1 - x0).max(0.1);
                // 到下一个字左边有多远；最后一个字留一个字距，加上后面的空格
                let w = match lefts.get(n + 1) {
                    Some(next) => (next - x0).max(0.1),
                    None => ink + 0.4 + cs[i + 1..].iter().filter(|c| c.is_whitespace()).count() as f64 * space,
                };
                let prev = if i > 0 { Some(cs[i - 1]) } else { None };
                // 紧跟在公式后面的标点也不放行首
                let atom = MixAtom { w, ink, stick: mix_sticks(prev, cs[i]), ..Default::default() };
                out.push((atom, segs.into_iter().map(|(s, k)| (s.into_iter().map(|q| [q[0] - x0, q[1]]).collect(), k)).collect()));
            }
        }
    }
}

/// 一块连同它的笔画：横向从块的左边、竖向从基线算（mm）。
type MixInk = (MixAtom, Vec<(Vec<[f64; 2]>, Tag)>);

/// 文字字号从这个数往上发（先加一再用，第一个是 1_000_000）。图形的线按下标编号，到不了这么大。
const TEXT_ID_BASE: u32 = 999_999;

/// 给刚排出来的这一块文字（`out[from..]`）发字号：块里每个不同的字拿一个全图唯一的新号，公式整块一个号。
/// 以前按「块号 × 1_000_000 + 块内字号」算，u32 到 4294 块就溢出（调试版直接崩，发布版绕回去和前面的块撞号），
/// 块内字号过百万（行内公式每段占 10_000 个号，超过 100 段）也和下一块撞号。号用完（几十亿个字）时停在最大值。
fn renumber(out: &mut [(Vec<[f64; 2]>, Tag)], from: usize, ids: &mut u32) {
    let mut next = || {
        *ids = ids.saturating_add(1);
        *ids
    };
    let mut map: HashMap<u32, u32> = HashMap::new();
    let mut formula: Option<u32> = None;
    for p in &mut out[from..] {
        p.1 .1 = if p.1 .0 == SrcKind::Formula {
            *formula.get_or_insert_with(&mut next)
        } else {
            *map.entry(p.1 .1).or_insert_with(&mut next)
        };
    }
}

/// 排字出来的线：标点还是标点，其余都算文字。
fn text_kind(k: SrcKind) -> SrcKind {
    if k == SrcKind::Punct {
        SrcKind::Punct
    } else {
        SrcKind::Text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two(link: &str) -> Diagram {
        Diagram::from_json(&format!(
            r#"{{"nodes":[{{"id":"a","x":10,"y":10,"w":30,"h":12}},{{"id":"b","x":70,"y":60,"w":30,"h":12}}],"links":[{{"from":"a","to":"b","fromSide":"E","toSide":"N"{link}}}]}}"#
        ))
    }

    #[test]
    fn line_kinds_start_and_end_on_the_boxes() {
        let plain = two("");
        for (kind, n) in [("", 3), ("straight", 2), ("curve", 60)] {
            let d = two(&format!(r#","line":"{kind}""#));
            let p = d.to_paths().pop().unwrap();
            assert_eq!((p[0], p[p.len() - 1]), ([40.0, 16.0], [85.0, 60.0]), "{kind}");
            assert!(if kind == "curve" { p.len() > n } else { p.len() == n }, "{kind} {}", p.len());
        }
        // 曲线从右边水平出去、从上边竖直进来，还经过手工拐点
        let d = two(r#","line":"curve","bends":[[60,40]]"#);
        let p = d.to_paths().pop().unwrap();
        assert!((p[1][1] - p[0][1]).abs() < (p[1][0] - p[0][0]).abs() * 0.3);
        assert!(p.contains(&[60.0, 40.0]));
        // 认不出的写法按折线；没设过的不往文件里写
        assert_eq!(two(r#","line":"zigzag""#), plain);
        let s = plain.to_json();
        assert!(!s.contains("\"line\"") && !s.contains("noArrow") && !s.contains("dash"), "{s}");
        let d = two(r#","line":"curve","noArrow":true,"dash":true"#);
        assert_eq!(Diagram::from_json(&d.to_json()), d);
    }

    #[test]
    fn dashes_cover_the_line_and_keep_both_ends() {
        let p = vec![[0.0, 0.0], [30.0, 0.0], [30.0, 17.0]];
        let d = dashes(&p);
        assert!(d.len() > 8);
        let end = *d[d.len() - 1].last().unwrap();
        assert!(d[0][0] == p[0] && (end[0] - 30.0).hypot(end[1] - 17.0) < 1e-6, "{end:?}");
        let ink: f64 = d.iter().flat_map(|s| s.windows(2)).map(|s| (s[1][0] - s[0][0]).hypot(s[1][1] - s[0][1])).sum();
        assert!((0.55..0.7).contains(&(ink / 47.0)), "{ink}");
    }

    #[test]
    fn every_shape_is_closed() {
        for shape in ["round", "rect", "diamond", "ellipse", "header"] {
            let d = Diagram::from_json(&format!(r#"{{"nodes":[{{"id":"n1","shape":"{shape}","x":3,"y":30,"w":34,"h":18}}],"links":[]}}"#));
            let paths = d.to_paths();
            assert!(!paths.is_empty());
            for p in paths {
                assert_eq!(p.first(), p.last(), "{shape} 没有画回起点");
            }
        }
    }

    fn with_ctx<R>(tag: &str, chars: &str, f: impl FnOnce(&mut crate::layout::Ctx) -> R) -> R {
        let dir = crate::testkit::font_dir(tag, chars);
        let mut fonts = crate::fontlib::FontLib::open(&dir).unwrap();
        let mut rng = crate::rng::Rngs::with_seed(3);
        let fs = bh_config::model::FontsSetData::defaults(&bh_config::DefaultConfig::default());
        let r = f(&mut crate::layout::Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi: 96 });
        let _ = std::fs::remove_dir_all(&dir);
        r
    }

    /// 文字（含标点）的字号集合。
    fn char_ids(t: &[(Vec<[f64; 2]>, Tag)]) -> std::collections::HashSet<u32> {
        t.iter().filter(|p| matches!(p.1 .0, SrcKind::Text | SrcKind::Punct)).map(|p| p.1 .1).collect()
    }

    /// 框里字太多：缩小字号把字全写进框里（以前框高排几行算几行，后面的字静默丢掉）。
    #[test]
    fn long_box_text_shrinks_instead_of_being_cut() {
        let text = "甲".repeat(60);
        let d = Diagram::from_json(&format!(r#"{{"nodes":[{{"id":"a","x":10,"y":10,"w":20,"h":10,"text":"{text}"}}],"links":[]}}"#));
        let out = with_ctx("flowlong", "甲", |ctx| d.to_rich_tagged(ctx));
        assert_eq!(char_ids(&out).len(), 60, "60 个字都要写出来");
        for (p, tag) in &out {
            if tag.0 == SrcKind::Text {
                for q in p {
                    assert!((10.0 - 1e-6..=30.0 + 1e-6).contains(&q[0]) && (10.0 - 1e-6..=20.0 + 1e-6).contains(&q[1]), "字写到框外了：{q:?}");
                }
            }
        }
    }

    /// 连线标签按字数加宽，长标签全写出来；外接框把标签算进去。
    #[test]
    fn long_link_label_is_fully_written() {
        let label = "乙".repeat(30);
        let d = Diagram::from_json(&format!(
            r#"{{"nodes":[{{"id":"a","x":10,"y":10,"w":20,"h":10}},{{"id":"b","x":10,"y":60,"w":20,"h":10}}],"links":[{{"from":"a","to":"b","fromSide":"S","toSide":"N","label":"{label}"}}]}}"#
        ));
        let out = with_ctx("flowlabel", "乙", |ctx| d.to_rich_tagged(ctx));
        assert_eq!(char_ids(&out).len(), 30);
        let mid = label_mid(&Diagram::track(&d.links[0], &d.nodes[0], &d.nodes[1])).unwrap();
        let [x, y, w, h] = label_box(&label, mid);
        assert!(w > 24.0 * 2.0, "标签框应按字数加宽：{w}");
        let max_x = out.iter().filter(|p| p.1 .0 == SrcKind::Text).flat_map(|p| p.0.iter()).map(|q| q[0]).fold(f64::MIN, f64::max);
        assert!(max_x <= x + w + 1e-6 && y >= 0.0 && h > 0.0);
        let [tw, _] = d.tight_bounds();
        assert!(tw >= max_x, "外接框 {tw} 没包住标签右端 {max_x}");
    }

    /// 只有成对且排得出来的 `$...$` 才当公式；单个 `$`、解析不了的公式连同 `$` 照原文写（以前 `$` 被删、整段丢）。
    #[test]
    fn dollar_signs_outside_formulas_are_kept() {
        let chars = "价$5x^23元";
        for (text, n) in [("价$5", 3), ("价$x^2^3$元", 9)] {
            let d = Diagram::from_json(&format!(r#"{{"nodes":[{{"id":"a","x":0,"y":0,"w":80,"h":14,"text":"{text}"}}],"links":[]}}"#));
            let out = with_ctx("flowdollar", chars, |ctx| d.to_rich_tagged(ctx));
            assert_eq!(char_ids(&out).len(), n, "{text}：每个字（含 $）都要写出来");
            assert!(out.iter().any(|p| p.1 .0 == SrcKind::Punct), "{text}：$ 是标点，应写出来");
        }
    }

    /// 文字夹公式：照样折行，字不缩成蚂蚁；换行的不写出 `$`；句号留在行底。
    #[test]
    fn text_with_formulas_wraps_and_sits_on_the_baseline() {
        let draw = |text: &str, w: f64, h: f64| {
            let node = serde_json::json!({"nodes":[{"id":"a","x":0,"y":0,"w":w,"h":h,"text":text}],"links":[]});
            let d = Diagram::from_json(&node.to_string());
            with_ctx("flowmix", "甲乙。$x^2", |ctx| d.to_rich_tagged(ctx))
        };
        let ys = |p: &[&(Vec<[f64; 2]>, Tag)]| p.iter().flat_map(|p| p.0.iter()).fold((f64::MAX, f64::MIN), |(a, b), q| (a.min(q[1]), b.max(q[1])));
        let long = format!("{}$x^2${}", "甲".repeat(20), "乙".repeat(20));
        let out = draw(&long, 40.0, 30.0);
        let text: Vec<_> = out.iter().filter(|p| p.1 .0 == SrcKind::Text).collect();
        assert_eq!(text.iter().map(|p| p.1 .1).collect::<std::collections::HashSet<_>>().len(), 40, "40 个字都要写");
        let one = text.iter().filter(|p| p.1 .1 == text[0].1 .1).copied().collect::<Vec<_>>();
        let (a, b) = ys(&one);
        assert!(b - a > 2.0, "字高只有 {}", b - a);
        for (p, _) in &out {
            assert!(p.iter().all(|q| q[0] > -1e-6 && q[0] < 40.0 + 1e-6 && q[1] > -1e-6 && q[1] < 30.0 + 1e-6), "写到框外了");
        }
        // 有换行：公式照样是公式，不写 `$`
        let out = draw("甲$x^2$\n乙", 40.0, 20.0);
        assert!(out.iter().any(|p| p.1 .0 == SrcKind::Formula) && out.iter().all(|p| p.1 .0 != SrcKind::Punct));
        // 同一行里，公式后面的字和前面的字一样高低
        let out = draw("甲$\\frac{x}{2}$甲", 60.0, 14.0);
        let t: Vec<_> = out.iter().filter(|p| p.1 .0 == SrcKind::Text).collect();
        let (first, last) = (t[0].1 .1, t[t.len() - 1].1 .1);
        let half = |id: u32| ys(&t.iter().filter(|p| p.1 .1 == id).copied().collect::<Vec<_>>());
        assert!(first != last && (half(first).0 - half(last).0).abs() < 1.0, "{:?} {:?}", half(first), half(last));
    }

    #[test]
    fn mixed_lines_never_start_with_punctuation() {
        let t = "甲甲甲甲甲，甲甲甲甲甲。";
        let mut prev = None;
        let atoms: Vec<MixAtom> = t.chars().map(|c| MixAtom { w: 5.0, ink: 5.0, stick: mix_sticks(prev.replace(c), c), ..Default::default() }).collect();
        let b = mix_fit(&atoms, 5.0, 27.0, 40.0);
        assert!(b.k == 1.0 && b.lines.len() == 3, "{b:?}");
        assert_eq!(b.lines[1].from, 4, "逗号带着前一个字一起换行");
        assert_eq!(mix_parts("价$5"), [MixPart::Text("价$5")]);
        assert_eq!(mix_parts("a$$x$$b$"), [MixPart::Text("a"), MixPart::Math("x", "$$x$$"), MixPart::Text("b$")]);
    }

    /// 字号一个一个发，块再多也不溢出、不撞号；同一个字同一个号，公式整块一个号。
    #[test]
    fn text_ids_never_collide() {
        let mut ids = TEXT_ID_BASE;
        let mut seen = std::collections::HashSet::new();
        for _ in 0..5000 {
            let mut out: Vec<(Vec<[f64; 2]>, Tag)> = [0, 1, 0, 2_000_000]
                .into_iter()
                .map(|c| (Vec::new(), (SrcKind::Text, c)))
                .chain([(Vec::new(), (SrcKind::Formula, 0)), (Vec::new(), (SrcKind::Formula, 0))])
                .collect();
            renumber(&mut out, 0, &mut ids);
            assert_eq!(out[0].1 .1, out[2].1 .1);
            assert_eq!(out[4].1 .1, out[5].1 .1);
            for i in [0, 1, 3, 4] {
                assert!(out[i].1 .1 > TEXT_ID_BASE && seen.insert(out[i].1 .1), "撞号");
            }
        }
        let mut ids = u32::MAX - 1;
        let mut out = vec![(Vec::new(), (SrcKind::Text, 0)), (Vec::new(), (SrcKind::Text, 1))];
        renumber(&mut out, 0, &mut ids);
        assert_eq!(ids, u32::MAX);
    }

    /// 节点坐标是负数时外接框把负的那一截也算上。
    #[test]
    fn tight_bounds_counts_negative_nodes() {
        let huge = Diagram::from_json(r#"{"nodes":[{"id":"a","x":1e300,"y":-1e300,"w":1e300,"h":1e300}],"links":[{"from":"a","to":"a","bends":[[1e300,0]]}]}"#);
        assert!(huge.bounds()[0] <= 7010.0 && huge.links[0].bends[0][0] <= 5000.0);
        let mut d = Diagram::from_json(r#"{"nodes":[{"id":"a","x":-30,"y":-20,"w":20,"h":10},{"id":"b","x":40,"y":50,"w":20,"h":10}],"links":[]}"#);
        assert_eq!(d.content_bounds(), Some([-30.0, -20.0, 60.0, 60.0]));
        assert_eq!(d.tight_bounds(), [92.0, 82.0]);
        d.bring_in();
        assert_eq!(d.content_bounds(), Some([2.0, 2.0, 92.0, 82.0]));
    }
}
