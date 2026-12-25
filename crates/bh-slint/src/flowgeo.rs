//! 流程图的几何和算法：三种自动布局、命中用的距离、文字排位、SVG 导出。照网页版，单位 mm。

use bh_desk::FormulaPreviewResp;
use bh_layout::flow::{mix_fit, mix_parts, mix_sticks, MixAtom, MixPart};
use bh_layout::flow::{Diagram, Link, Node};
use std::collections::{BTreeMap, HashMap};
use std::f64::consts::PI;
use std::fmt::Write as _;

pub const PAGE_W: f64 = 210.0;
pub const PAGE_H: f64 = 297.0;
/// 连线标签的字号，和写出来的标签一样大（以前编辑器 3.2mm、写出来 2.5mm）。
pub const LABEL_MM: f64 = bh_layout::flow::LABEL_TEXT_MM;
const PAD_MM: f64 = 1.5;
const STROKE_MM: f64 = 0.3;
/// 导出固定按白纸深墨。
const INK: &str = "#26282b";
const FAMILY: &str = "Microsoft YaHei,SimHei,sans-serif";

pub type Pt = [f64; 2];
/// 公式轮廓缓存，键是源码和字号（取整到千分之一毫米）；排不出来的记 `None`，按普通文字画。
pub type Formulas = HashMap<(String, i64), Option<FormulaPreviewResp>>;

pub fn node<'a>(d: &'a Diagram, id: &str) -> Option<&'a Node> {
    d.nodes.iter().find(|n| n.id == id)
}

/// 连线走向；两端节点有一个不在就没有。
pub fn route(d: &Diagram, l: &Link) -> Option<Vec<Pt>> {
    Some(Diagram::track(l, node(d, &l.from)?, node(d, &l.to)?))
}

/// 控制点：两头加中间拐点。
pub fn ctrl(d: &Diagram, l: &Link) -> Option<Vec<Pt>> {
    Some(Diagram::route_link(l, node(d, &l.from)?, node(d, &l.to)?))
}

/// 这条线的箭头三角；设成没有箭头的返回 `None`。
pub fn head(l: &Link, p: &[Pt]) -> Option<[Pt; 3]> {
    if l.no_arrow {
        return None;
    }
    arrow(Diagram::arrow_from(l, p)?, *p.last()?)
}

/// 连线当前拐点：还没手工调过的，用自动路由的中间点。
pub fn bends(d: &Diagram, l: &Link) -> Vec<Pt> {
    if !l.bends.is_empty() {
        return l.bends.clone();
    }
    let p = route(d, l).unwrap_or_default();
    if l.line == "curve" {
        // 曲线给一个正中的拖动点
        return p.get(p.len() / 2).map(|q| vec![*q]).unwrap_or_default();
    }
    if p.len() > 2 { p[1..p.len() - 1].to_vec() } else { vec![] }
}

/// 点到线段的距离。
pub fn seg_dist(p: Pt, a: Pt, b: Pt) -> f64 {
    let v = [b[0] - a[0], b[1] - a[1]];
    let len2 = v[0] * v[0] + v[1] * v[1];
    let t = if len2 < 1e-9 { 0.0 } else { (((p[0] - a[0]) * v[0] + (p[1] - a[1]) * v[1]) / len2).clamp(0.0, 1.0) };
    (p[0] - a[0] - t * v[0]).hypot(p[1] - a[1] - t * v[1])
}

/// 指向 `q` 的箭头三角；两点重合没有箭头。尺寸和写出来的一样（长 2.2、线短时取线长的 0.6，半宽 0.95）：
/// 以前编辑器画 2.6×1.1，比写出来的大一圈。
pub fn arrow(p: Pt, q: Pt) -> Option<[Pt; 3]> {
    let len = (q[0] - p[0]).hypot(q[1] - p[1]);
    if len < 1e-6 {
        return None;
    }
    let (dx, dy) = ((q[0] - p[0]) / len, (q[1] - p[1]) / len);
    let (s, w) = (bh_layout::flow::ARROW_LEN_MM.min(len * 0.6), bh_layout::flow::ARROW_HALF_W_MM);
    let back = [q[0] - dx * s, q[1] - dy * s];
    Some([q, [back[0] - dy * w, back[1] + dx * w], [back[0] + dy * w, back[1] - dx * w]])
}

/// 连线标签的落点：折线中间那段的中点。
pub fn label_at(p: &[Pt]) -> Pt {
    let mid = p.len() / 2;
    let (a, b) = (p[mid.saturating_sub(1)], p[mid]);
    [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0]
}

/// 节点里的文字块：左、上、宽、高、文字。双格表头是左右两块。
pub fn texts(n: &Node) -> Vec<([f64; 4], &str)> {
    if n.shape == "header" {
        vec![([n.x, n.y, n.w / 2.0, n.h], &n.text), ([n.x + n.w / 2.0, n.y, n.w / 2.0, n.h], &n.right)]
    } else {
        vec![([n.x, n.y, n.w, n.h], &n.text)]
    }
}

/// 文字的对齐点：0 左、1 中、2 右。
pub fn text_x(x: f64, w: f64, align: i32) -> f64 {
    match align {
        0 => x + PAD_MM,
        2 => x + w - PAD_MM,
        _ => x + w / 2.0,
    }
}

pub fn lines(t: &str) -> Vec<&str> {
    if t.is_empty() { vec![] } else { t.split('\n').collect() }
}

/// 一块文字的排法：字号、行距（mm）和折好的各行。
#[derive(Debug, Clone, PartialEq)]
pub struct TextBlock {
    pub size_mm: f64,
    pub line_mm: f64,
    pub lines: Vec<String>,
}

/// 框里一块文字怎么排，和写出来的（`bh_layout::flow` 排框里的字）同一个算法：字号上限按框高和行数定
/// （[`bh_layout::flow::box_text_mm`]），装不下（字多、一行太长）时字号按比例缩小再折行，直到整块放进框里。
/// 以前编辑器固定 4mm、只按换行符分行，写出来却按框宽折行、放不下的截掉，两边对不上。
/// 折行按估的字宽算（[`bh_layout::flow::estimate_width_mm`]），和手写字体排出来的不会一个字不差。
pub fn text_block(t: &str, b: [f64; 4]) -> TextBlock {
    let hard = lines(t.trim());
    let inner_w = (b[2] - 1.6).max(1.0);
    let inner_h = (b[3] - 0.8).max(1.5);
    let mut size = bh_layout::flow::box_text_mm(b[3], hard.len());
    loop {
        let line_mm = size + 0.4;
        let wrapped: Vec<String> = hard.iter().flat_map(|l| wrap(l, size, inner_w)).collect();
        // 和排版一样：框高除以行距四舍五入是能排的行数
        let rows = (inner_h / line_mm).round().max(1.0);
        if wrapped.len() as f64 <= rows || size <= 0.8 {
            return TextBlock { size_mm: size, line_mm, lines: wrapped };
        }
        size *= 0.9;
    }
}

/// 按估的字宽把一行折成几行：英文字母数字连成的词整个挪到下一行，一行放不下的长词硬断。
fn wrap(line: &str, size: f64, width: f64) -> Vec<String> {
    let w = |s: &str| bh_layout::flow::estimate_width_mm(s, size);
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        // 下一个单位：一串英文字母数字，或者一个字
        let n = if c.is_ascii_alphanumeric() { rest.find(|x: char| !x.is_ascii_alphanumeric()).unwrap_or(rest.len()) } else { c.len_utf8() };
        let (tok, tail) = rest.split_at(n);
        rest = tail;
        if w(&cur) + w(tok) <= width {
            cur.push_str(tok);
            continue;
        }
        if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        for ch in tok.chars() {
            if !cur.is_empty() && w(&cur) + w(ch.encode_utf8(&mut [0; 4])) > width {
                out.push(std::mem::take(&mut cur));
            }
            cur.push(ch);
        }
    }
    out.push(cur);
    out
}

/// [`text_block`] 排好的各行基线 y，整块在框内垂直居中。
pub fn block_baselines(y: f64, h: f64, tb: &TextBlock) -> impl Iterator<Item = f64> {
    let (line, n) = (tb.line_mm, tb.lines.len());
    let top = y + (h - n as f64 * line + 0.4) / 2.0 + tb.size_mm * 0.875;
    (0..n).map(move |i| top + i as f64 * line)
}

/// 整条写成 `$...$`（或 `$$...$$`）、里面没有别的 `$` 就按公式排；返回源码和字号（框高 × 0.48，2.8～7mm，和写出来的一样）。
/// 认法和写出来的一样：里面还有 `$` 的（如「$5 和 $6」）不是整条公式，照原文写。
pub fn formula(t: &str, h: f64) -> Option<(String, f64)> {
    let t = t.trim();
    let body = t.strip_prefix("$$").and_then(|s| s.strip_suffix("$$")).or_else(|| t.strip_prefix('$')?.strip_suffix('$'))?.trim();
    (!body.is_empty() && !body.contains('$')).then(|| (body.to_string(), if h.is_finite() { (h * 0.48).clamp(2.8, 7.0) } else { 2.8 }))
}

pub fn formula_key(f: &(String, f64)) -> (String, i64) {
    (f.0.clone(), (f.1 * 1000.0).round() as i64)
}

/// 图里用到的全部公式。
pub fn formulas(d: &Diagram) -> Vec<(String, f64)> {
    let mut v: Vec<(String, f64)> = Vec::new();
    for n in &d.nodes {
        for (b, t) in texts(n) {
            let one = formula(t, b[3]);
            let within = if one.is_some() { Vec::new() } else { inline(t, b[3]) };
            for f in one.into_iter().chain(within) {
                if !v.contains(&f) {
                    v.push(f);
                }
            }
        }
    }
    v
}

/// 文字夹公式时文字的字号，和写出来的一样。
fn mixed_size(t: &str, h: f64) -> f64 {
    bh_layout::flow::box_text_mm(h, t.lines().count())
}

/// 文字里夹着的 `$…$`。
fn inline(t: &str, h: f64) -> Vec<(String, f64)> {
    let t = t.trim();
    let size = mixed_size(t, h);
    let part = |p| if let MixPart::Math(s, _) = p { Some((s.to_string(), size)) } else { None };
    mix_parts(t).into_iter().filter_map(part).collect()
}

/// 文字夹公式的一块：每个字的位置（左边、基线）和公式的轮廓。
pub struct Mixed {
    pub size_mm: f64,
    pub chars: Vec<(Pt, char)>,
    pub paths: Vec<Vec<Pt>>,
}

/// 文字里夹着公式时怎么排：折行、基线和写出来的同一个算法（[`bh_layout::flow::mix_fit`]），字宽是估的。
/// 没夹公式、公式都排不出来时返回 `None`，照普通文字画。
pub fn mixed(t: &str, b: [f64; 4], align: i32, map: &Formulas) -> Option<Mixed> {
    let t = t.trim();
    if !t.contains('$') || formula(t, b[3]).is_some() {
        return None;
    }
    let size = mixed_size(t, b[3]);
    let (mut atoms, mut inks) = (Vec::new(), Vec::new());
    let mut prev = None;
    let mut found = false;
    for part in mix_parts(t) {
        let text = match part {
            MixPart::Text(s) => s,
            MixPart::Math(src, raw) => match map.get(&formula_key(&(src.to_string(), size))).and_then(Option::as_ref) {
                Some(r) => {
                    let ink = (r.width_mm - 0.4 * size).max(0.3) + 0.12 * size;
                    atoms.push(MixAtom { w: ink + 0.12 * size, ink, asc: r.baseline_mm - 0.2 * size, desc: r.height_mm - r.baseline_mm - 0.2 * size, ..Default::default() });
                    inks.push(Err(r));
                    prev = None;
                    found = true;
                    continue;
                }
                None => raw,
            },
        };
        for c in text.chars() {
            let w = bh_layout::flow::estimate_width_mm(c.encode_utf8(&mut [0; 4]), size);
            let ink = if c.is_whitespace() { 0.0 } else { w - 0.4 };
            atoms.push(MixAtom { w, ink, stick: c.is_whitespace() || mix_sticks(prev, c), newline: c == '\n', ..Default::default() });
            inks.push(Ok(c));
            prev = Some(c);
        }
    }
    if !found {
        return None;
    }
    let f = mix_fit(&atoms, size, b[2], b[3]);
    let mut out = Mixed { size_mm: size * f.k, chars: Vec::new(), paths: Vec::new() };
    let oy = b[1] + (b[3] - f.h) / 2.0;
    for l in &f.lines {
        let mut x = match align {
            0 => b[0] + PAD_MM,
            2 => b[0] + (b[2] - l.w - PAD_MM).max(0.5),
            _ => b[0] + (b[2] - l.w) / 2.0,
        };
        let y = oy + l.y;
        for (a, ink) in atoms[l.from..l.to].iter().zip(&inks[l.from..l.to]) {
            match ink {
                Ok(c) if !c.is_whitespace() => out.chars.push(([x, y], *c)),
                Ok(_) => {}
                Err(r) => out.paths.extend(r.paths.iter().filter(|p| p.len() >= 2).map(|p| p.iter().map(|q| [x + (q[0] - 0.08 * size) * f.k, y + (q[1] - r.baseline_mm) * f.k]).collect())),
            }
            x += a.w * f.k;
        }
    }
    Some(out)
}

/// 公式在框里的轮廓：水平按对齐方式、竖直居中；不是公式或排不出来返回 `None`。
pub fn formula_outline(t: &str, b: [f64; 4], align: i32, map: &Formulas) -> Option<Vec<Vec<Pt>>> {
    let r = map.get(&formula_key(&formula(t, b[3])?))?.as_ref()?;
    let (x, w) = (b[0], b[2]);
    // 比框大的缩进框里，和写出来的一样
    let k = ((w - 2.0).max(0.5) / r.width_mm.max(0.1)).min((b[3] - 1.5).max(0.5) / r.height_mm.max(0.1)).min(1.0);
    let (rw, rh) = (r.width_mm * k, r.height_mm * k);
    let tx = match align {
        0 => x + PAD_MM,
        2 => x + (w - rw - PAD_MM).max(0.5),
        _ => x + (w - rw) / 2.0,
    };
    let ty = b[1] + (b[3] - rh) / 2.0;
    let out: Vec<_> = r.paths.iter().filter(|p| p.len() >= 2).map(|p| p.iter().map(|q| [q[0] * k + tx, q[1] * k + ty]).collect()).collect();
    (!out.is_empty()).then_some(out)
}

/// 整图外接：最小 210×297，内容（含连线拐点）再留 10。
pub fn bounds(d: &Diagram) -> Pt {
    let [mut w, mut h] = d.bounds();
    for p in d.links.iter().filter_map(|l| route(d, l)).flatten() {
        (w, h) = (w.max(p[0] + 10.0), h.max(p[1] + 10.0));
    }
    [w.ceil(), h.ceil()]
}

// ==================== 自动布局 ====================

/// 从 `a` 连到 `b` 走哪两条边：左右离得远走左右，上下离得远走上下。
pub fn sides(a: &Node, b: &Node) -> (&'static str, &'static str) {
    let (dx, dy) = (b.x + b.w / 2.0 - a.x - a.w / 2.0, b.y + b.h / 2.0 - a.y - a.h / 2.0);
    match (dx.abs() > dy.abs(), dx >= 0.0, dy >= 0.0) {
        (true, true, _) => ("E", "W"),
        (true, false, _) => ("W", "E"),
        (_, _, true) => ("S", "N"),
        _ => ("N", "S"),
    }
}

/// 块挪了位置以后连线重新走：手工拐点是按老位置定的，留着会到处乱拐，清掉；从哪条边出去也照新位置挑。
/// `rows` 是分层布局：往回连的、中间隔着别的块的，从右边绕过去，不从块身上穿。
pub fn reroute(d: &mut Diagram, rows: bool) {
    let mut lane = d.nodes.iter().map(|n| n.x + n.w).fold(0.0, f64::max) + 6.0;
    for i in 0..d.links.len() {
        let (from, to) = (d.links[i].from.clone(), d.links[i].to.clone());
        let (Some(a), Some(b)) = (node(d, &from).cloned(), node(d, &to).cloned()) else { continue };
        if from == to {
            d.links[i].bends.clear();
            continue;
        }
        let (fs, ts) = if rows && b.y > a.y { ("S", "N") } else { sides(&a, &b) };
        let mut l = d.links[i].clone();
        l.bends.clear();
        (l.from_side, l.to_side) = (fs.into(), ts.into());
        let track = Diagram::track(&l, &a, &b);
        let blocked = || d.nodes.iter().filter(|n| n.id != from && n.id != to).any(|n| track.windows(2).any(|s| crosses(s[0], s[1], n)));
        if rows && l.line != "straight" && (b.y <= a.y || blocked()) {
            (l.from_side, l.to_side) = ("E".into(), "E".into());
            l.bends = vec![[lane, a.y + a.h / 2.0], [lane, b.y + b.h / 2.0]];
            lane += 5.0;
        }
        d.links[i] = l;
    }
}

/// 线段穿过这个块（擦边不算）。
fn crosses(p: Pt, q: Pt, n: &Node) -> bool {
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for (a, lo, hi) in [(0, n.x + 0.1, n.x + n.w - 0.1), (1, n.y + 0.1, n.y + n.h - 0.1)] {
        let v = q[a] - p[a];
        if v.abs() < 1e-9 {
            if p[a] <= lo || p[a] >= hi {
                return false;
            }
            continue;
        }
        let (u, w) = ((lo - p[a]) / v, (hi - p[a]) / v);
        (t0, t1) = (t0.max(u.min(w)), t1.min(u.max(w)));
    }
    t0 < t1
}

/// 排出来有块在纸外面（左边、上边是负数，画面上看不见也拖不到）：整张图挪回来。
fn keep_visible(d: &mut Diagram) {
    let low = |f: fn(&Node) -> f64| d.nodes.iter().map(f).fold(f64::INFINITY, f64::min);
    let (x, y) = (low(|n| n.x), low(|n| n.y));
    let up = |v: f64| if v < 5.0 { 5.0 - v } else { 0.0 };
    let (dx, dy) = (up(x), up(y));
    for n in &mut d.nodes {
        (n.x, n.y) = (n.x + dx, n.y + dy);
    }
}

/// 往回连的线（顺着连线走会绕回来的那几条），排名时不算。先从没有线连进来的块走起。
fn back_links(d: &Diagram, at: &HashMap<&str, usize>) -> Vec<bool> {
    let n = d.nodes.len();
    let mut next: Vec<Vec<(usize, usize)>> = vec![Vec::new(); n];
    let mut root = vec![true; n];
    for (i, l) in d.links.iter().enumerate() {
        if let (Some(&a), Some(&b)) = (at.get(l.from.as_str()), at.get(l.to.as_str())) {
            next[a].push((i, b));
            root[b] &= a == b;
        }
    }
    let mut back = vec![false; d.links.len()];
    // 0 没走过、1 正走着、2 走完了
    let mut seen = vec![0u8; n];
    let order = (0..n).filter(|&i| root[i]).chain((0..n).filter(|&i| !root[i]));
    for s in order {
        if seen[s] != 0 {
            continue;
        }
        seen[s] = 1;
        let mut stack = vec![(s, 0)];
        while let Some((v, k)) = stack.pop() {
            let Some(&(li, b)) = next[v].get(k) else {
                seen[v] = 2;
                continue;
            };
            stack.push((v, k + 1));
            match seen[b] {
                0 => {
                    seen[b] = 1;
                    stack.push((b, 0));
                }
                1 => back[li] = true,
                _ => {}
            }
        }
    }
    back
}

/// 分层：按连线方向排名（最长路径；流程里「不对就回去重来」那种往回连的线不算，不然起点会被挤到最下面），
/// 同层一行、层内按当前 x 排，整行居中。
pub fn layered(d: &mut Diagram, snap: impl Fn(f64) -> f64) -> String {
    let mut rank = vec![0usize; d.nodes.len()];
    let at: HashMap<&str, usize> = d.nodes.iter().enumerate().map(|(i, n)| (n.id.as_str(), i)).collect();
    let back = back_links(d, &at);
    for _ in 0..d.nodes.len() {
        let mut changed = false;
        for (l, _) in d.links.iter().zip(&back).filter(|x| !x.1) {
            let (Some(&a), Some(&b)) = (at.get(l.from.as_str()), at.get(l.to.as_str())) else { continue };
            if rank[b] < rank[a] + 1 {
                rank[b] = rank[a] + 1;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mut layers: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, r) in rank.iter().enumerate() {
        layers.entry(*r).or_default().push(i);
    }
    let (margin, gap_x, gap_y) = (15.0, 14.0, 18.0);
    let mut y = margin;
    for row in layers.values_mut() {
        row.sort_by(|a, b| d.nodes[*a].x.total_cmp(&d.nodes[*b].x));
        let total = gap_x * (row.len() - 1) as f64 + row.iter().map(|i| d.nodes[*i].w).sum::<f64>();
        let mut x = ((PAGE_W - total) / 2.0).max(margin);
        let mut tallest = 0.0f64;
        for i in row {
            let n = &mut d.nodes[*i];
            (n.x, n.y) = (snap(x), snap(y));
            x += n.w + gap_x;
            tallest = tallest.max(n.h);
        }
        y += tallest + gap_y;
    }
    format!("分层自动布局（{} 层", layers.len())
}

/// 环形：从正上方起顺时针均匀排一圈，半径按「每块都放得下」反推；不吸附，吸了就不圆了。
pub fn circular(d: &mut Diagram) -> String {
    let (cx, cy) = (PAGE_W / 2.0, PAGE_H / 2.0);
    if let [n] = &mut d.nodes[..] {
        (n.x, n.y) = (cx - n.w / 2.0, cy - n.h / 2.0);
        return "环形布局（1 个块，摆纸中间".into();
    }
    let need: f64 = d.nodes.iter().map(|n| n.w.hypot(n.h) + 14.0).sum();
    let largest = d.nodes.iter().map(|n| n.w.max(n.h)).fold(0.0, f64::max);
    let r = largest.max(need / (2.0 * PI));
    let count = d.nodes.len() as f64;
    for (i, n) in d.nodes.iter_mut().enumerate() {
        let a = -PI / 2.0 + 2.0 * PI * i as f64 / count;
        (n.x, n.y) = (cx + r * a.cos() - n.w / 2.0, cy + r * a.sin() - n.h / 2.0);
    }
    keep_visible(d);
    format!("环形布局（半径 {}mm", r.round())
}

/// 力导向（Fruchterman-Reingold 简化版）：没有随机数，同一份图跑两次结果相同；收口时整块居中，比纸大就把坐标等比缩回。
pub fn force(d: &mut Diagram) -> String {
    const ROUNDS: usize = 120;
    let n = d.nodes.len();
    let k = (PAGE_W * PAGE_H / n.max(1) as f64).sqrt();
    let mut p: Vec<Pt> = d.nodes.iter().map(|n| [n.x + n.w / 2.0, n.y + n.h / 2.0]).collect();
    let at: HashMap<&str, usize> = d.nodes.iter().enumerate().map(|(i, n)| (n.id.as_str(), i)).collect();
    let springs: Vec<(usize, usize)> = d
        .links
        .iter()
        .filter_map(|l| Some((*at.get(l.from.as_str())?, *at.get(l.to.as_str())?)))
        .filter(|(a, b)| a != b)
        .collect();
    let mut temp = k * 0.4;
    for _ in 0..ROUNDS {
        let mut f = vec![[0.0; 2]; n];
        for i in 0..n {
            for j in i + 1..n {
                let mut v = [p[i][0] - p[j][0], p[i][1] - p[j][1]];
                if v[0].hypot(v[1]) < 1e-6 {
                    // 两块重合时按下标差给个确定的方向
                    v = [(i as f64 - j as f64) * 1e-3, 1e-3];
                }
                let dd = v[0].hypot(v[1]);
                let s = k * k / dd / dd;
                for a in 0..2 {
                    f[i][a] += v[a] * s;
                    f[j][a] -= v[a] * s;
                }
            }
        }
        for &(i, j) in &springs {
            let v = [p[i][0] - p[j][0], p[i][1] - p[j][1]];
            let s = v[0].hypot(v[1]).max(1e-6) / k;
            for a in 0..2 {
                f[i][a] -= v[a] * s;
                f[j][a] += v[a] * s;
            }
        }
        for (p, f) in p.iter_mut().zip(&f) {
            let len = f[0].hypot(f[1]);
            if len > 1e-9 {
                let s = len.min(temp) / len;
                *p = [p[0] + f[0] * s, p[1] + f[1] * s];
            }
        }
        temp *= 0.97;
    }
    let (mut lo, mut hi) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
    for (p, n) in p.iter().zip(&d.nodes) {
        for (a, half) in [n.w / 2.0, n.h / 2.0].into_iter().enumerate() {
            lo[a] = lo[a].min(p[a] - half);
            hi[a] = hi[a].max(p[a] + half);
        }
    }
    let margin = 12.0;
    let fit = |page: f64, a: usize| (page - 2.0 * margin) / (hi[a] - lo[a]).max(1.0);
    let sc = fit(PAGE_W, 0).min(fit(PAGE_H, 1)).min(1.0);
    let c = [(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0];
    for (p, n) in p.iter().zip(&mut d.nodes) {
        n.x = PAGE_W / 2.0 + (p[0] - c[0]) * sc - n.w / 2.0;
        n.y = PAGE_H / 2.0 + (p[1] - c[1]) * sc - n.h / 2.0;
    }
    keep_visible(d);
    format!("力导向布局（{ROUNDS} 轮迭代、无随机数")
}

// ==================== SVG 导出 ====================

/// 最多两位小数、去尾零。
fn num(v: f64) -> String {
    let s = format!("{:.2}", if v.is_finite() { v } else { 0.0 });
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.into() }
}

fn path(p: &[Pt], close: bool) -> String {
    let mut s = String::new();
    for (i, q) in p.iter().enumerate() {
        let _ = write!(s, "{}{} {} ", if i == 0 { "M" } else { "L" }, num(q[0]), num(q[1]));
    }
    if close { s + "Z" } else { s.trim_end().into() }
}

/// 节点外形；双格表头是外框加中间一根细条。
fn shape(n: &Node) -> Vec<String> {
    let (x, y, w, h) = (n.x, n.y, n.w, n.h);
    let rect = |x: f64, w: f64| path(&[[x, y], [x + w, y], [x + w, y + h], [x, y + h]], true);
    match n.shape.as_str() {
        "header" => vec![rect(x, w), rect(x + w / 2.0 - 0.1, 0.2)],
        "rect" => vec![rect(x, w)],
        "diamond" => vec![path(&[[x + w / 2.0, y], [x + w, y + h / 2.0], [x + w / 2.0, y + h], [x, y + h / 2.0]], true)],
        "ellipse" => {
            let (rx, ry, cy) = (num(w / 2.0), num(h / 2.0), num(y + h / 2.0));
            let (l, r) = (num(x), num(x + w));
            vec![format!("M{l} {cy} A{rx} {ry} 0 0 1 {r} {cy} A{rx} {ry} 0 0 1 {l} {cy} Z")]
        }
        _ => {
            let r = 1.5f64.min(w / 2.0).min(h / 2.0).max(0.0);
            let arc = |px: f64, py: f64| format!("A{0} {0} 0 0 1 {1} {2}", num(r), num(px), num(py));
            let to = |c: &str, px: f64, py: f64| format!("{c}{} {}", num(px), num(py));
            vec![[
                to("M", x + r, y),
                to("L", x + w - r, y),
                arc(x + w, y + r),
                to("L", x + w, y + h - r),
                arc(x + w - r, y + h),
                to("L", x + r, y + h),
                arc(x, y + h - r),
                to("L", x, y + r),
                arc(x + r, y),
                "Z".into(),
            ]
            .join(" ")]
        }
    }
}

fn dash(on: bool) -> &'static str {
    if on { " stroke-dasharray=\"2.4 1.6\"" } else { "" }
}

fn esc(t: &str) -> String {
    t.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// 整张图的 SVG（白底深墨）。`px` 为空时尺寸写毫米，否则按每毫米这么多像素（转 PNG 用）。
pub fn to_svg(d: &Diagram, map: &Formulas, px: Option<f64>) -> String {
    // 从左边、上边绕出去的线、贴边的长标签会伸到 0 以外，画面跟着往外扩
    let [x0, y0] = d.content_bounds().map_or([0.0; 2], |b| [b[0], b[1]].map(|v| if v < 0.0 { v.floor() - 2.0 } else { 0.0 }));
    let [bw, bh] = bounds(d);
    let (bw, bh) = (bw - x0, bh - y0);
    let size = |v: f64| px.map_or(format!("{}mm", num(v)), |k| (v * k).round().max(1.0).to_string());
    let mut o = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{}\" height=\"{}\" viewBox=\"{} {} {} {}\">\n\
         <rect x=\"{}\" y=\"{}\" width=\"100%\" height=\"100%\" fill=\"#ffffff\"/>\n\
         <g fill=\"none\" stroke=\"{INK}\" stroke-width=\"{STROKE_MM}\" stroke-linecap=\"round\">\n",
        size(bw),
        size(bh),
        num(x0),
        num(y0),
        num(bw),
        num(bh),
        num(x0),
        num(y0)
    );
    let text = |x: f64, y: f64, size: f64, anchor: &str, t: &str| {
        format!(
            "<text x=\"{}\" y=\"{}\" font-size=\"{}\" font-family=\"{FAMILY}\" text-anchor=\"{anchor}\" fill=\"{INK}\">{}</text>\n",
            num(x),
            num(y),
            num(size),
            esc(t)
        )
    };
    let mut labels = String::new();
    for l in &d.links {
        let Some(p) = route(d, l) else { continue };
        let _ = writeln!(o, "<path d=\"{}\"{}/>", path(&p, false), dash(l.dash));
        if let Some(a) = head(l, &p) {
            let _ = writeln!(o, "<path d=\"{}\" fill=\"{INK}\"/>", path(&a, true));
        }
        if !l.label.trim().is_empty() {
            let [x, y] = label_at(&p);
            labels += &text(x, y - 1.0, LABEL_MM, "middle", &l.label);
        }
    }
    o += "</g>\n";
    for n in &d.nodes {
        for s in shape(n) {
            let _ = writeln!(o, "<path d=\"{s}\" fill=\"#ffffff\" stroke=\"{INK}\" stroke-width=\"{STROKE_MM}\"{}/>", dash(n.dash));
        }
        for (b, t) in texts(n) {
            if let Some(f) = formula_outline(t, b, n.align, map) {
                let p: Vec<String> = f.iter().map(|s| path(s, true)).collect();
                let _ = writeln!(o, "<path d=\"{}\" fill=\"{INK}\" fill-rule=\"evenodd\" stroke=\"{INK}\" stroke-width=\"0.2\"/>", p.join(" "));
                continue;
            }
            if let Some(m) = mixed(t, b, n.align, map) {
                let p: Vec<String> = m.paths.iter().map(|s| path(s, true)).collect();
                let _ = writeln!(o, "<path d=\"{}\" fill=\"{INK}\" fill-rule=\"evenodd\" stroke=\"{INK}\" stroke-width=\"0.2\"/>", p.join(" "));
                for ([x, y], c) in &m.chars {
                    o += &text(*x, *y, m.size_mm, "start", c.encode_utf8(&mut [0; 4]));
                }
                continue;
            }
            let tb = text_block(t, b);
            let anchor = ["start", "middle", "end"][if (0..3).contains(&n.align) { n.align as usize } else { 1 }];
            for (y, t) in block_baselines(b[1], b[3], &tb).zip(&tb.lines) {
                o += &text(text_x(b[0], b[2], n.align), y, tb.size_mm, anchor, t);
            }
        }
    }
    o + &labels + "</svg>\n"
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use serde_json::json;

    pub fn sample() -> Diagram {
        Diagram::from_json(
            &json!({
                "nodes":[
                    {"id":"n1","shape":"round","x":10,"y":8,"w":38,"h":14,"text":"开始"},
                    {"id":"n2","shape":"diamond","x":11,"y":34,"w":36,"h":18,"text":"条件判断"},
                    {"id":"n3","shape":"rect","x":72,"y":36,"w":38,"h":14,"text":"a<b"},
                ],
                "links":[{"from":"n1","to":"n2","fromSide":"S","toSide":"N"},{"from":"n2","to":"n3","fromSide":"E","toSide":"W","label":"是"}],
            })
            .to_string(),
        )
    }

    #[test]
    fn layered_puts_chain_in_rows() {
        let mut d = sample();
        assert_eq!(layered(&mut d, f64::round), "分层自动布局（3 层");
        assert_eq!(d.nodes.iter().map(|n| n.y).collect::<Vec<_>>(), [15.0, 47.0, 83.0]);
        assert_eq!(d.nodes[0].x, 86.0, "单块的一行居中");
    }

    #[test]
    fn layered_survives_a_cycle() {
        let mut d = sample();
        d.links.push(Link { from: "n3".into(), to: "n1".into(), from_side: "N".into(), to_side: "E".into(), label: String::new(), bends: vec![], line: String::new(), no_arrow: false, dash: false });
        layered(&mut d, f64::round);
        assert_eq!(d.nodes.iter().map(|n| n.y).collect::<Vec<_>>(), [15.0, 47.0, 83.0], "往回连的线不打乱上下顺序");
    }

    fn chain(n: usize, links: &[(usize, usize)]) -> Diagram {
        let nodes: Vec<_> = (0..n).map(|i| json!({"id":format!("n{i}"),"shape":"rect","x":10,"y":10,"w":38,"h":14,"text":"块"})).collect();
        let links: Vec<_> = links.iter().map(|(a, b)| json!({"from":format!("n{a}"),"to":format!("n{b}"),"fromSide":"E","toSide":"W","bends":[[1,2]]})).collect();
        Diagram::from_json(&json!({"nodes":nodes,"links":links}).to_string())
    }

    #[test]
    fn loops_and_long_links_go_around_the_boxes() {
        // 0→1→2→3，2 不对就回到 1，0 直接跳到 3
        let mut d = chain(4, &[(2, 1), (0, 1), (1, 2), (2, 3), (0, 3)]);
        layered(&mut d, f64::round);
        reroute(&mut d, true);
        let y: Vec<f64> = d.nodes.iter().map(|n| n.y).collect();
        assert!(y.windows(2).all(|w| w[0] < w[1]), "{y:?}");
        for l in &d.links {
            let r = route(&d, l).unwrap();
            for n in d.nodes.iter().filter(|n| n.id != l.from && n.id != l.to) {
                assert!(!r.windows(2).any(|s| crosses(s[0], s[1], n)), "{} → {} 穿过 {}", l.from, l.to, n.id);
            }
        }
        let lanes: Vec<f64> = d.links.iter().filter_map(|l| l.bends.first().map(|b| b[0])).collect();
        assert!(lanes.len() == 2 && lanes[0] != lanes[1], "两条绕的线错开：{lanes:?}");
    }

    #[test]
    fn many_boxes_stay_on_the_visible_side() {
        for f in [circular, force] {
            let mut d = chain(40, &[(0, 1), (1, 2)]);
            f(&mut d);
            assert!(d.nodes.iter().all(|n| n.x >= 4.99 && n.y >= 4.99));
        }
    }

    #[test]
    fn wide_formula_shrinks_into_its_box() {
        let b = [10.0, 10.0, 20.0, 14.0];
        let f = formula("$x$", 14.0).unwrap();
        let r = FormulaPreviewResp { width_mm: 90.0, height_mm: 6.0, baseline_mm: 4.0, paths: vec![vec![[0.0, 0.0], [90.0, 6.0]]] };
        let map = Formulas::from([(formula_key(&f), Some(r))]);
        let o = formula_outline("$x$", b, 1, &map).unwrap();
        assert!(o.iter().flatten().all(|p| p[0] >= 10.0 && p[0] <= 30.0 && p[1] >= 10.0 && p[1] <= 24.0), "{o:?}");
    }

    #[test]
    fn circular_and_force_stay_centered() {
        for f in [circular, force] {
            let mut d = sample();
            f(&mut d);
            let mut again = sample();
            f(&mut again);
            assert_eq!(d, again, "没有随机数");
            assert!(d.nodes.iter().all(|n| n.x >= 0.0 && n.x + n.w <= PAGE_W && n.y >= 0.0 && n.y + n.h <= PAGE_H));
        }
    }

    #[test]
    fn arrow_points_at_target() {
        let a = arrow([0.0, 0.0], [10.0, 0.0]).unwrap();
        assert_eq!(a[0], [10.0, 0.0]);
        // 和写出来的箭头一样大
        assert!((a[1][0] - 7.8).abs() < 1e-9 && (a[1][1] - 0.95).abs() < 1e-9 && (a[2][1] + 0.95).abs() < 1e-9);
        assert!(arrow([1.0, 1.0], [1.0, 1.0]).is_none());
    }

    #[test]
    fn svg_is_escaped_and_sized() {
        let s = to_svg(&sample(), &Formulas::new(), None);
        assert!(s.contains("width=\"210mm\" height=\"297mm\" viewBox=\"0 0 210 297\""));
        assert!(s.contains(">a&lt;b</text>") && s.contains(">是</text>"));
        assert!(to_svg(&sample(), &Formulas::new(), Some(3.0)).contains("width=\"630\" height=\"891\""));
    }

    #[test]
    fn text_with_formulas_is_laid_out_together() {
        let t = "设 $x^2$ 大于零";
        let b = [0.0, 0.0, 30.0, 20.0];
        let d: Diagram = serde_json::from_value(json!({"nodes":[{"id":"a","shape":"rect","x":0,"y":0,"w":30,"h":20,"text":t}],"links":[]})).unwrap();
        let fs = formulas(&d);
        assert_eq!(fs.len(), 1);
        let r = bh_desk::excel_preview_formula(fs[0].0.clone(), fs[0].1).unwrap();
        let map = Formulas::from([(formula_key(&fs[0]), Some(r))]);
        let m = mixed(t, b, 1, &map).unwrap();
        assert_eq!(m.chars.iter().map(|c| c.1).collect::<String>(), "设大于零");
        assert!(!m.paths.is_empty() && m.paths.iter().flatten().all(|p| p[0] > 0.0 && p[0] < 30.0 && p[1] > 0.0 && p[1] < 20.0));
        assert!(!to_svg(&d, &map, None).contains('$'));
        assert!(mixed("价 $5", b, 1, &map).is_none());
    }

    #[test]
    fn formula_needs_dollar_pair() {
        assert_eq!(formula("$x$", 14.0), Some(("x".into(), 14.0 * 0.48)));
        assert_eq!((formula("$x$", 4.0).unwrap().1, formula("$x$", 60.0).unwrap().1), (2.8, 7.0), "和写出来的字号一样");
        assert_eq!((formula("$$", 14.0), formula("$", 14.0), formula("x", 14.0)), (None, None, None));
        assert_eq!(formula("$$x$$", 14.0), Some(("x".into(), 14.0 * 0.48)));
        assert_eq!(formula("$5 和 $6", 14.0), None, "中间还有 $ 的不是整条公式");
    }

    #[test]
    fn text_block_wraps_and_shrinks_to_fit() {
        // 字少：字号就是框高定的上限，不折行
        let tb = text_block("开始", [0.0, 0.0, 38.0, 14.0]);
        assert_eq!((tb.size_mm, tb.lines.len()), (bh_layout::flow::box_text_mm(14.0, 1), 1));
        // 字多：折行、缩小字号，整块放进框里，一个字不丢
        let long = "甲".repeat(60);
        let tb = text_block(&long, [0.0, 0.0, 20.0, 10.0]);
        assert!(tb.size_mm < bh_layout::flow::box_text_mm(10.0, 1));
        assert_eq!(tb.lines.concat(), long);
        assert!(tb.lines.len() as f64 * tb.line_mm <= 10.0 + 0.5, "{tb:?}");
        // 英文词整个挪到下一行
        let tb = text_block("ab cdefgh", [0.0, 0.0, 30.0, 30.0]);
        assert!(tb.lines.iter().any(|l| l.contains("cdefgh")), "{tb:?}");
    }
}
