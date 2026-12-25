//! 流程图识图：形状和连线在本机用图像算法找，文字用识别结果对上去。
//!
//! - 节点：墨线围出来的「洞」。按洞的填充率和四角分成矩形、圆角框、椭圆、菱形。
//! - 连线：去掉节点和文字后剩下的墨迹，碰到哪几个节点就连哪几个；箭头那头墨更密。
//! - 认不准的连线（没看出箭头、一条线碰到三个以上节点、一头悬空）标出来让人核对。

use crate::lines::{binarize, shrink, Gray};
use crate::OcrLine;

#[derive(Clone, Debug, PartialEq)]
pub struct FNode {
    /// `rect` / `round` / `ellipse` / `diamond`，和流程图窗口一致。
    pub shape: &'static str,
    /// 原图像素。
    pub bbox: [f32; 4],
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FEdge {
    pub from: usize,
    pub to: usize,
    /// 出去 / 进来的边：N、E、S、W。
    pub from_side: &'static str,
    pub to_side: &'static str,
    pub label: String,
    /// 有把握（看出了箭头方向、两头都连着节点）。
    pub sure: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FlowChart {
    pub nodes: Vec<FNode>,
    pub edges: Vec<FEdge>,
    /// 不在框里、也不像连线标注的字。
    pub free: Vec<(String, [f32; 4])>,
}

fn side_of(b: [f32; 4], p: [f32; 2]) -> &'static str {
    let (cx, cy) = ((b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0);
    let (dx, dy) = ((p[0] - cx) / (b[2] - b[0]).max(1.0), (p[1] - cy) / (b[3] - b[1]).max(1.0));
    if dx.abs() > dy.abs() {
        if dx > 0.0 {
            "E"
        } else {
            "W"
        }
    } else if dy > 0.0 {
        "S"
    } else {
        "N"
    }
}

fn components(mask: &[bool], w: usize, h: usize, eight: bool) -> (Vec<u32>, Vec<Vec<usize>>) {
    let mut lab = vec![u32::MAX; mask.len()];
    let mut comps = Vec::new();
    let mut stack = Vec::new();
    for i in 0..mask.len() {
        if !mask[i] || lab[i] != u32::MAX {
            continue;
        }
        let id = comps.len() as u32;
        let mut px = Vec::new();
        lab[i] = id;
        stack.push(i);
        while let Some(j) = stack.pop() {
            px.push(j);
            let (x, y) = ((j % w) as i64, (j / w) as i64);
            for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1), (1, 1), (1, -1), (-1, 1), (-1, -1)].iter().take(if eight { 8 } else { 4 }) {
                let (nx, ny) = (x + dx, y + dy);
                if nx < 0 || ny < 0 || nx >= w as i64 || ny >= h as i64 {
                    continue;
                }
                let k = ny as usize * w + nx as usize;
                if mask[k] && lab[k] == u32::MAX {
                    lab[k] = id;
                    stack.push(k);
                }
            }
        }
        comps.push(px);
    }
    (lab, comps)
}

/// 接触点附近墨迹横着有多宽（×10 取整）：箭头那头比线身宽。
/// 先用附近两倍范围的点求线的走向，再量垂直方向的宽度。
fn spread(pts: &[[f32; 2]], at: [f32; 2], r: f32) -> usize {
    let far: Vec<&[f32; 2]> = pts.iter().filter(|p| (p[0] - at[0]).hypot(p[1] - at[1]) < 2.5 * r).collect();
    if far.len() < 3 {
        return 0;
    }
    let n = far.len() as f32;
    let (mx, my) = (far.iter().map(|p| p[0]).sum::<f32>() / n, far.iter().map(|p| p[1]).sum::<f32>() / n);
    let (mut sxx, mut syy, mut sxy) = (0.0, 0.0, 0.0);
    for p in &far {
        let (dx, dy) = (p[0] - mx, p[1] - my);
        sxx += dx * dx;
        syy += dy * dy;
        sxy += dx * dy;
    }
    let ang = 0.5 * (2.0 * sxy).atan2(sxx - syy);
    let (nx, ny) = (-ang.sin(), ang.cos());
    let (mut lo, mut hi) = (f32::MAX, f32::MIN);
    for p in pts.iter().filter(|p| (p[0] - at[0]).hypot(p[1] - at[1]) < r) {
        let d = (p[0] - mx) * nx + (p[1] - my) * ny;
        lo = lo.min(d);
        hi = hi.max(d);
    }
    if lo > hi {
        return 0;
    }
    ((hi - lo + 1.0) * 10.0) as usize
}

/// 分析一张流程图。`lines` 是识别出的文字行（位置是原图像素）；只找框时文字为空也能出形状和连线。
pub fn analyze(g: &Gray, lines: &[OcrLine]) -> FlowChart {
    let (px, w, h, f) = shrink(g, 1400);
    let (wu, hu) = (w as usize, h as usize);
    let mut ink = binarize(&px, w, h);
    // 细线和抗锯齿留的小缝补上
    let src = ink.clone();
    for y in 1..hu.saturating_sub(1) {
        for x in 1..wu.saturating_sub(1) {
            if !src[y * wu + x] && (src[y * wu + x - 1] && src[y * wu + x + 1] || src[(y - 1) * wu + x] && src[(y + 1) * wu + x]) {
                ink[y * wu + x] = true;
            }
        }
    }
    // 字高：识别结果的中位数，没有就按图大小估
    let mut hs: Vec<f32> = lines.iter().map(|l| (l.bbox[3] - l.bbox[1]) / f).filter(|v| *v > 2.0).collect();
    hs.sort_by(f32::total_cmp);
    let th = hs.get(hs.len() / 2).copied().unwrap_or(h.max(w) as f32 / 60.0).max(6.0);
    let text_boxes: Vec<[f32; 4]> = lines.iter().map(|l| l.bbox.map(|v| v / f)).collect();
    // 字整个在框里（留一点余量）才算框里的字
    let center_in = |b: [f32; 4], r: [f32; 4]| {
        let m = 0.15 * (b[3] - b[1]);
        b[0] + m >= r[0] && b[2] - m <= r[2] && b[1] + m >= r[1] && b[3] - m <= r[3]
    };

    // 1. 洞：不和外面连着的空白
    let blank: Vec<bool> = ink.iter().map(|v| !v).collect();
    let (_, holes) = components(&blank, wu, hu, false);
    let mut nodes: Vec<(FNode, [f32; 4])> = Vec::new();
    for hole in &holes {
        let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
        let mut border = false;
        for &i in hole {
            let (x, y) = (i % wu, i / wu);
            if x == 0 || y == 0 || x == wu - 1 || y == hu - 1 {
                border = true;
                break;
            }
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
        if border {
            continue;
        }
        let (bw, bh) = ((x1 - x0 + 1) as f32, (y1 - y0 + 1) as f32);
        if bh < 1.3 * th || bw < 1.6 * th {
            continue;
        }
        // 每行的左右端 → 填充率；四角在不在里面
        let mut span = vec![(usize::MAX, 0usize); y1 - y0 + 1];
        for &i in hole {
            let (x, y) = (i % wu, i / wu);
            let s = &mut span[y - y0];
            s.0 = s.0.min(x);
            s.1 = s.1.max(x);
        }
        let area: f32 = span.iter().filter(|s| s.0 != usize::MAX).map(|s| (s.1 - s.0 + 1) as f32).sum();
        let ratio = area / (bw * bh);
        let corner = |fx: f32, fy: f32| {
            let y = y0 + ((bh - 1.0) * fy) as usize;
            let x = x0 + ((bw - 1.0) * fx) as usize;
            let s = span[y - y0];
            s.0 != usize::MAX && x >= s.0 && x <= s.1
        };
        let corners = [(0.04, 0.06), (0.96, 0.06), (0.04, 0.94), (0.96, 0.94)].iter().filter(|(a, b)| corner(*a, *b)).count();
        let shape = if ratio < 0.66 {
            "diamond"
        } else if ratio > 0.86 && corners >= 3 {
            "rect"
        } else if ratio > 0.8 {
            "round"
        } else {
            "ellipse"
        };
        let r = [x0 as f32, y0 as f32, (x1 + 1) as f32, (y1 + 1) as f32];
        let has_text = text_boxes.iter().any(|b| center_in(*b, r));
        // 连线和框围出来的大空白不是节点：没字又太大，或者形状说不清
        if !has_text && (bh > 4.5 * th || bw > 14.0 * th || !(ratio > 0.9 || (0.42..0.6).contains(&ratio))) {
            continue;
        }
        // 外框 = 洞往外扩一个线宽
        let sw = 2.0;
        let outer = [r[0] - sw, r[1] - sw, r[2] + sw, r[3] + sw];
        nodes.push((FNode { shape, bbox: outer.map(|v| v * f), text: String::new() }, outer));
    }
    // 节点不会互相重叠；重叠的是连线和框围出来的空白，去掉大的那个
    let area = |b: [f32; 4]| (b[2] - b[0]) * (b[3] - b[1]);
    let inter = |a: [f32; 4], b: [f32; 4]| (a[2].min(b[2]) - a[0].max(b[0])).max(0.0) * (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
    let snapshot: Vec<[f32; 4]> = nodes.iter().map(|n| n.1).collect();
    nodes.retain(|(_, o)| !snapshot.iter().any(|q| q != o && area(*q) < area(*o) && inter(*q, *o) > 0.05 * area(*q)));
    // 阅读顺序
    nodes.sort_by(|a, b| (a.1[1] + a.1[3]).total_cmp(&(b.1[1] + b.1[3])).then(a.1[0].total_cmp(&b.1[0])));

    // 2. 连线：去掉节点（含边框）和文字后的墨迹
    let pad = 3.0;
    let mut rest = ink.clone();
    for (_, o) in &nodes {
        for y in ((o[1] - pad).max(0.0) as usize)..((o[3] + pad).min(h as f32) as usize) {
            for x in ((o[0] - pad).max(0.0) as usize)..((o[2] + pad).min(w as f32) as usize) {
                rest[y * wu + x] = false;
            }
        }
    }
    // 框外的字（「是」「否」）不擦：擦了会把旁边的线擦断；它们碰不到节点，后面自然跳过
    let (_, comps) = components(&rest, wu, hu, true);
    let ring = pad + 4.0;
    let mut edges = Vec::new();
    let mut edge_px: Vec<Vec<[f32; 2]>> = Vec::new();
    for c in comps.iter().filter(|c| c.len() as f32 >= th * 0.8) {
        let pts: Vec<[f32; 2]> = c.iter().map(|&i| [(i % wu) as f32, (i / wu) as f32]).collect();
        // 碰到的节点和接触点
        let mut touch: Vec<(usize, [f32; 2], usize)> = Vec::new();
        for (k, (_, o)) in nodes.iter().enumerate() {
            let near: Vec<&[f32; 2]> = pts.iter().filter(|p| p[0] >= o[0] - ring && p[0] <= o[2] + ring && p[1] >= o[1] - ring && p[1] <= o[3] + ring).collect();
            if near.is_empty() {
                continue;
            }
            let n = near.len() as f32;
            let at = [near.iter().map(|p| p[0]).sum::<f32>() / n, near.iter().map(|p| p[1]).sum::<f32>() / n];
            touch.push((k, at, 0));
        }
        if touch.is_empty() {
            continue;
        }
        // 量宽度的范围：不超过到最近另一头距离的三分之一，短线两头才不会量到一起
        let ats: Vec<[f32; 2]> = touch.iter().map(|t| t.1).collect();
        for t in touch.iter_mut() {
            let gap = ats.iter().map(|a| (a[0] - t.1[0]).hypot(a[1] - t.1[1])).filter(|d| *d > 1.0).fold(f32::MAX, f32::min);
            let r = (th * 0.9).max(8.0).min(gap / 3.0).max(4.0);
            t.2 = spread(&pts, t.1, r);
        }
        if touch.len() == 1 {
            // 一头悬空：找离远端最近的节点
            let (k, at, _) = touch[0];
            let far = pts.iter().copied().max_by(|a, b| (a[0] - at[0]).hypot(a[1] - at[1]).total_cmp(&(b[0] - at[0]).hypot(b[1] - at[1]))).unwrap_or(at);
            let near = nodes.iter().enumerate().filter(|(j, _)| *j != k).min_by(|a, b| {
                let d = |o: [f32; 4]| (far[0].clamp(o[0], o[2]) - far[0]).hypot(far[1].clamp(o[1], o[3]) - far[1]);
                d(a.1 .1).total_cmp(&d(b.1 .1))
            });
            if let Some((j, (_, o))) = near {
                let d = (far[0].clamp(o[0], o[2]) - far[0]).hypot(far[1].clamp(o[1], o[3]) - far[1]);
                if d < 3.0 * th {
                    edges.push(FEdge { from: k, to: j, from_side: side_of(nodes[k].1, at), to_side: side_of(*o, far), label: String::new(), sure: false });
                    edge_px.push(pts);
                }
            }
            continue;
        }
        let mut ds: Vec<usize> = touch.iter().map(|t| t.2).collect();
        ds.sort_unstable();
        let med = ds[ds.len() / 2].max(1) as f32;
        let low = ds[0].max(1) as f32;
        let heads: Vec<usize> = (0..touch.len()).filter(|&i| touch[i].2 as f32 > 1.7 * low && touch[i].2 >= 35 && (touch.len() == 2 || touch[i].2 as f32 > 1.4 * med)).collect();
        let (sources, targets, sure): (Vec<usize>, Vec<usize>, bool) = if heads.len() == 1 {
            ((0..touch.len()).filter(|i| *i != heads[0]).collect(), heads, touch.len() == 2)
        } else {
            // 看不出方向：从上（左）往下（右）连，标黄
            let mut order: Vec<usize> = (0..touch.len()).collect();
            order.sort_by(|&a, &b| (touch[a].1[1] + touch[a].1[0] * 0.3).total_cmp(&(touch[b].1[1] + touch[b].1[0] * 0.3)));
            (vec![order[0]], order[1..].to_vec(), false)
        };
        for &s in &sources {
            for &t in &targets {
                let (a, b) = (touch[s], touch[t]);
                edges.push(FEdge { from: a.0, to: b.0, from_side: side_of(nodes[a.0].1, a.1), to_side: side_of(nodes[b.0].1, b.1), label: String::new(), sure });
                edge_px.push(pts.clone());
            }
        }
    }

    // 3. 文字：框里的归节点，线旁边的当标注，其余是散字
    let mut out_nodes: Vec<FNode> = nodes.iter().map(|n| n.0.clone()).collect();
    let mut free = Vec::new();
    let mut order: Vec<usize> = (0..lines.len()).collect();
    order.sort_by(|&a, &b| lines[a].bbox[1].total_cmp(&lines[b].bbox[1]).then(lines[a].bbox[0].total_cmp(&lines[b].bbox[0])));
    for i in order {
        let l = &lines[i];
        if l.text.trim().is_empty() {
            continue;
        }
        let b = text_boxes[i];
        if let Some(k) = nodes.iter().position(|(_, o)| center_in(b, *o)) {
            out_nodes[k].text.push_str(l.text.trim());
            continue;
        }
        let c = [(b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0];
        let near = edge_px
            .iter()
            .enumerate()
            .map(|(e, ps)| (e, ps.iter().map(|p| (p[0] - c[0]).hypot(p[1] - c[1])).fold(f32::MAX, f32::min)))
            .min_by(|a, b| a.1.total_cmp(&b.1));
        match near {
            Some((e, d)) if d < 2.0 * th && edges[e].label.is_empty() => edges[e].label = l.text.trim().to_string(),
            _ => free.push((l.text.trim().to_string(), l.bbox)),
        }
    }
    // 同一对节点重复的边只留一条（有标注、有把握的优先）
    let mut seen: Vec<(usize, usize)> = Vec::new();
    edges.sort_by_key(|e| (!e.sure, e.label.is_empty()));
    edges.retain(|e| {
        // 反方向的没把握的边（线被断成两截时会出两条）也算重复
        if e.from == e.to || seen.contains(&(e.from, e.to)) || (!e.sure && seen.contains(&(e.to, e.from))) {
            return false;
        }
        seen.push((e.from, e.to));
        true
    });
    FlowChart { nodes: out_nodes, edges, free }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub struct Canvas {
        pub px: Vec<u8>,
        pub w: u32,
        pub h: u32,
    }

    impl Canvas {
        pub fn new(w: u32, h: u32) -> Self {
            Canvas { px: vec![245; (w * h) as usize], w, h }
        }
        pub fn dot(&mut self, x: f32, y: f32, r: f32) {
            for yy in (y - r).floor() as i64..=(y + r).ceil() as i64 {
                for xx in (x - r).floor() as i64..=(x + r).ceil() as i64 {
                    if xx >= 0 && yy >= 0 && (xx as u32) < self.w && (yy as u32) < self.h && (xx as f32 - x).hypot(yy as f32 - y) <= r {
                        self.px[(yy as u32 * self.w + xx as u32) as usize] = 25;
                    }
                }
            }
        }
        pub fn line(&mut self, a: [f32; 2], b: [f32; 2]) {
            let n = ((b[0] - a[0]).hypot(b[1] - a[1]) * 2.0).max(1.0) as usize;
            for i in 0..=n {
                let t = i as f32 / n as f32;
                self.dot(a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, 1.2);
            }
        }
        pub fn poly(&mut self, p: &[[f32; 2]]) {
            for i in 0..p.len() {
                self.line(p[i], p[(i + 1) % p.len()]);
            }
        }
        pub fn rect(&mut self, b: [f32; 4]) {
            self.poly(&[[b[0], b[1]], [b[2], b[1]], [b[2], b[3]], [b[0], b[3]]]);
        }
        pub fn diamond(&mut self, b: [f32; 4]) {
            let (cx, cy) = ((b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0);
            self.poly(&[[cx, b[1]], [b[2], cy], [cx, b[3]], [b[0], cy]]);
        }
        pub fn stadium(&mut self, b: [f32; 4]) {
            let r = (b[3] - b[1]) / 2.0;
            let cy = (b[1] + b[3]) / 2.0;
            let mut p = Vec::new();
            for i in 0..=20 {
                let a = std::f32::consts::PI * (0.5 + i as f32 / 20.0);
                p.push([b[0] + r + r * a.cos(), cy - r * a.sin()]);
            }
            for i in 0..=20 {
                let a = std::f32::consts::PI * (1.5 + i as f32 / 20.0);
                p.push([b[2] - r + r * a.cos(), cy - r * a.sin()]);
            }
            self.poly(&p);
        }
        /// 从 a 画到 b，b 这头带实心箭头。
        pub fn arrow(&mut self, a: [f32; 2], b: [f32; 2]) {
            self.line(a, b);
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let l = dx.hypot(dy);
            let (ux, uy) = (dx / l, dy / l);
            for k in 0..14 {
                let s = k as f32;
                let (bx, by) = (b[0] - ux * s, b[1] - uy * s);
                let half = s * 0.45;
                self.line([bx - uy * half, by + ux * half], [bx + uy * half, by - ux * half]);
            }
        }
    }

    pub fn tl(text: &str, b: [f32; 4]) -> OcrLine {
        OcrLine { text: text.into(), bbox: b, conf: 0.9, ..Default::default() }
    }

    /// 开始 → 读数 → 判断 →(是) 结束；判断 →(否) 调整 → 回到读数。
    pub fn sample() -> (Canvas, Vec<OcrLine>) {
        let mut c = Canvas::new(700, 760);
        c.stadium([250.0, 30.0, 450.0, 90.0]);
        c.rect([230.0, 160.0, 470.0, 230.0]);
        c.diamond([220.0, 300.0, 480.0, 420.0]);
        c.stadium([250.0, 520.0, 450.0, 580.0]);
        c.rect([540.0, 325.0, 680.0, 395.0]);
        c.arrow([350.0, 90.0], [350.0, 160.0]);
        c.arrow([350.0, 230.0], [350.0, 300.0]);
        c.arrow([350.0, 420.0], [350.0, 520.0]);
        c.arrow([480.0, 360.0], [540.0, 360.0]);
        // 回头线：调整框上边 → 往上 → 往左进读数框右边
        c.line([610.0, 325.0], [610.0, 195.0]);
        c.arrow([610.0, 195.0], [470.0, 195.0]);
        let lines = vec![
            tl("开始", [320.0, 45.0, 380.0, 75.0]),
            tl("读出U和I", [290.0, 180.0, 410.0, 210.0]),
            tl("测够3次？", [290.0, 345.0, 410.0, 375.0]),
            tl("结束", [320.0, 535.0, 380.0, 565.0]),
            tl("移动滑片", [560.0, 345.0, 660.0, 375.0]),
            tl("否", [495.0, 325.0, 520.0, 350.0]),
            tl("是", [362.0, 450.0, 387.0, 475.0]),
        ];
        (c, lines)
    }

    #[test]
    fn printed_flowchart_nodes_links_and_labels() {
        let (c, lines) = sample();
        let fc = analyze(&Gray { px: &c.px, w: c.w, h: c.h }, &lines);
        let names: Vec<(&str, &str)> = fc.nodes.iter().map(|n| (n.shape, n.text.as_str())).collect();
        assert_eq!(names, [("round", "开始"), ("rect", "读出U和I"), ("diamond", "测够3次？"), ("rect", "移动滑片"), ("round", "结束")], "{fc:#?}");
        let idx = |t: &str| fc.nodes.iter().position(|n| n.text == t).unwrap();
        let has = |a: &str, b: &str| fc.edges.iter().find(|e| e.from == idx(a) && e.to == idx(b));
        for (a, b) in [("开始", "读出U和I"), ("读出U和I", "测够3次？"), ("测够3次？", "结束"), ("测够3次？", "移动滑片"), ("移动滑片", "读出U和I")] {
            let e = has(a, b).unwrap_or_else(|| panic!("缺 {a}→{b}：{:#?}", fc.edges));
            assert!(e.sure, "{a}→{b} 应该有把握");
        }
        assert_eq!(fc.edges.len(), 5);
        assert_eq!(has("测够3次？", "移动滑片").unwrap().label, "否");
        assert_eq!(has("测够3次？", "结束").unwrap().label, "是");
        let back = has("移动滑片", "读出U和I").unwrap();
        assert_eq!((back.from_side, back.to_side), ("N", "E"));
        assert!(fc.free.is_empty());
    }

    #[test]
    fn line_without_arrow_is_marked_unsure() {
        let mut c = Canvas::new(500, 400);
        c.rect([50.0, 50.0, 200.0, 110.0]);
        c.rect([50.0, 250.0, 200.0, 310.0]);
        c.line([125.0, 110.0], [125.0, 250.0]);
        let lines = vec![tl("甲", [110.0, 65.0, 140.0, 95.0]), tl("乙", [110.0, 265.0, 140.0, 295.0])];
        let fc = analyze(&Gray { px: &c.px, w: c.w, h: c.h }, &lines);
        assert_eq!(fc.edges.len(), 1);
        assert!(!fc.edges[0].sure);
        assert_eq!((fc.edges[0].from, fc.edges[0].to), (0, 1));
    }
}
