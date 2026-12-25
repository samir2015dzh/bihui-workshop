//! 造字的笔画处理：平滑、合并断笔、删杂线、按标准笔顺排序，
//! 学你的字迹风格、拿标准笔画补出没写过的字，和 `.gfont` 字形互相转换。
//!
//! 坐标统一用 0～1 的方格，y 朝下（录字的田字格就是这个方格）。

use crate::order::{Medians, P};
use crate::Glyph;

pub type Strokes = Vec<Vec<P>>;

fn d(a: P, b: P) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

pub fn length(s: &[P]) -> f32 {
    s.windows(2).map(|w| d(w[0], w[1])).sum()
}

/// 按长度等分取 `n` 个点（n ≥ 2）。
pub fn resample(s: &[P], n: usize) -> Vec<P> {
    let n = n.max(2);
    if s.is_empty() {
        return Vec::new();
    }
    let total = length(s);
    if s.len() == 1 || total <= 1e-9 {
        return vec![s[0]; n];
    }
    let mut out = Vec::with_capacity(n);
    let mut seg = 0;
    let mut acc = 0.0;
    for k in 0..n {
        let target = total * k as f32 / (n - 1) as f32;
        while seg + 1 < s.len() - 1 && acc + d(s[seg], s[seg + 1]) < target {
            acc += d(s[seg], s[seg + 1]);
            seg += 1;
        }
        let l = d(s[seg], s[seg + 1]).max(1e-9);
        let t = ((target - acc) / l).clamp(0.0, 1.0);
        out.push([s[seg][0] + (s[seg + 1][0] - s[seg][0]) * t, s[seg][1] + (s[seg + 1][1] - s[seg][1]) * t]);
    }
    out
}

pub fn bbox(st: &Strokes) -> [f32; 4] {
    st.iter().flatten().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |a, p| [a[0].min(p[0]), a[1].min(p[1]), a[2].max(p[0]), a[3].max(p[1])])
}

/// 道格拉斯-普克化简。
pub fn simplify(s: &[P], eps: f32) -> Vec<P> {
    if s.len() < 3 {
        return s.to_vec();
    }
    let (a, b) = (s[0], s[s.len() - 1]);
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let l = dx.hypot(dy);
    let far = s[1..s.len() - 1]
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let dist = if l < 1e-9 { d(*p, a) } else { ((p[0] - a[0]) * dy - (p[1] - a[1]) * dx).abs() / l };
            (i + 1, dist)
        })
        .max_by(|x, y| x.1.total_cmp(&y.1));
    match far {
        Some((i, m)) if m > eps => {
            let mut l = simplify(&s[..=i], eps);
            l.pop();
            l.extend(simplify(&s[i..], eps));
            l
        }
        _ => vec![a, b],
    }
}

/// 平滑一笔：保留两头，先邻点平均（抹掉来回抖），再 Chaikin 切角几轮，最后化简掉多余的点。手抖、拍照锯齿都能抹平。
pub fn smooth(s: &[P], rounds: usize) -> Vec<P> {
    let mut v = s.to_vec();
    for _ in 0..rounds {
        if v.len() < 3 {
            break;
        }
        let mut n = v.clone();
        for i in 1..v.len() - 1 {
            for k in 0..2 {
                n[i][k] = v[i - 1][k] * 0.25 + v[i][k] * 0.5 + v[i + 1][k] * 0.25;
            }
        }
        v = n;
    }
    for _ in 0..rounds {
        if v.len() < 3 {
            break;
        }
        let mut n = vec![v[0]];
        for w in v.windows(2) {
            n.push([w[0][0] * 0.75 + w[1][0] * 0.25, w[0][1] * 0.75 + w[1][1] * 0.25]);
            n.push([w[0][0] * 0.25 + w[1][0] * 0.75, w[0][1] * 0.25 + w[1][1] * 0.75]);
        }
        n.push(v[v.len() - 1]);
        v = n;
    }
    simplify(&v, 0.0015)
}

/// 稀疏的中线点加密成顺滑的曲线（Catmull-Rom）。
pub fn spline(s: &[P], per: usize) -> Vec<P> {
    if s.len() < 3 {
        return s.to_vec();
    }
    let at = |i: isize| s[i.clamp(0, s.len() as isize - 1) as usize];
    let mut out = Vec::new();
    for i in 0..s.len() as isize - 1 {
        let (p0, p1, p2, p3) = (at(i - 1), at(i), at(i + 1), at(i + 2));
        for k in 0..per {
            let t = k as f32 / per as f32;
            let (t2, t3) = (t * t, t * t * t);
            let f = |a: f32, b: f32, c: f32, e: f32| 0.5 * (2.0 * b + (-a + c) * t + (2.0 * a - 5.0 * b + 4.0 * c - e) * t2 + (-a + 3.0 * b - 3.0 * c + e) * t3);
            out.push([f(p0[0], p1[0], p2[0], p3[0]), f(p0[1], p1[1], p2[1], p3[1])]);
        }
    }
    out.push(s[s.len() - 1]);
    out
}

/// 两笔接成一笔（断笔）：挑两头离得最近的接法，接好的放在靠前那一笔的位置。
pub fn merge(st: &mut Strokes, a: usize, b: usize) -> bool {
    if a == b || a >= st.len() || b >= st.len() {
        return false;
    }
    let (i, j) = (a.min(b), a.max(b));
    let (x, y) = (st[i].clone(), st[j].clone());
    let rev = |v: &Vec<P>| v.iter().rev().copied().collect::<Vec<P>>();
    let cands = [(x.clone(), y.clone()), (x.clone(), rev(&y)), (rev(&x), y.clone()), (rev(&x), rev(&y))];
    let (p, q) = cands.into_iter().min_by(|m, n| d(*m.0.last().unwrap(), m.1[0]).total_cmp(&d(*n.0.last().unwrap(), n.1[0]))).unwrap();
    let mut joined = p;
    joined.extend(q);
    st[i] = joined;
    st.remove(j);
    true
}

/// 太短的杂线（整个字框的 `min_len` 以下）。
pub fn specks(st: &Strokes, min_len: f32) -> Vec<usize> {
    st.iter().enumerate().filter(|(_, s)| length(s) < min_len).map(|(i, _)| i).collect()
}

/// 点到折线的距离，和最近处在折线上的位置（0～1，按长度）。
fn to_poly(p: P, poly: &[P]) -> (f32, f32) {
    if poly.len() == 1 {
        return (d(p, poly[0]), 0.0);
    }
    let total = length(poly).max(1e-9);
    let (mut best, mut at, mut acc) = (f32::MAX, 0.0, 0.0);
    for w in poly.windows(2) {
        let (dx, dy) = (w[1][0] - w[0][0], w[1][1] - w[0][1]);
        let l2 = dx * dx + dy * dy;
        let t = if l2 > 0.0 { (((p[0] - w[0][0]) * dx + (p[1] - w[0][1]) * dy) / l2).clamp(0.0, 1.0) } else { 0.0 };
        let q = [w[0][0] + dx * t, w[0][1] + dy * t];
        let e = d(p, q);
        if e < best {
            best = e;
            at = (acc + l2.sqrt() * t) / total;
        }
        acc += l2.sqrt();
    }
    (best, at)
}

/// 两笔有多像：各取 8 个点，平均距离（顺着比）。
pub fn stroke_dist(a: &[P], b: &[P]) -> f32 {
    let (x, y) = (resample(a, 8), resample(b, 8));
    x.iter().zip(&y).map(|(p, q)| d(*p, *q)).sum::<f32>() / 8.0
}

/// 把一组笔画缩放平移到 0～1 方格正中（保持长宽比），只用来比对。
fn fit_box(st: &Strokes) -> Strokes {
    let b = bbox(st);
    let s = (b[2] - b[0]).max(b[3] - b[1]).max(1e-6);
    let (ox, oy) = (0.5 - (b[0] + b[2]) / 2.0 / s, 0.5 - (b[1] + b[3]) / 2.0 / s);
    st.iter().map(|l| l.iter().map(|p| [p[0] / s + ox, p[1] / s + oy]).collect()).collect()
}

/// 最小代价一一配对（匈牙利算法），返回每行配到的列。`c` 是 n×n。
fn hungarian(c: &[Vec<f32>]) -> Vec<usize> {
    let n = c.len();
    let inf = f32::MAX / 4.0;
    let (mut u, mut v) = (vec![0.0f32; n + 1], vec![0.0f32; n + 1]);
    let (mut p, mut way) = (vec![0usize; n + 1], vec![0usize; n + 1]);
    for i in 1..=n {
        p[0] = i;
        let mut j0 = 0;
        let mut minv = vec![inf; n + 1];
        let mut used = vec![false; n + 1];
        loop {
            used[j0] = true;
            let (i0, mut delta, mut j1) = (p[j0], inf, 0);
            for j in 1..=n {
                if !used[j] {
                    let cur = c[i0 - 1][j - 1] - u[i0] - v[j];
                    if cur < minv[j] {
                        minv[j] = cur;
                        way[j] = j0;
                    }
                    if minv[j] < delta {
                        delta = minv[j];
                        j1 = j;
                    }
                }
            }
            for j in 0..=n {
                if used[j] {
                    u[p[j]] += delta;
                    v[j] -= delta;
                } else {
                    minv[j] -= delta;
                }
            }
            j0 = j1;
            if p[j0] == 0 {
                break;
            }
        }
        loop {
            let j1 = way[j0];
            p[j0] = p[j1];
            j0 = j1;
            if j0 == 0 {
                break;
            }
        }
    }
    let mut out = vec![0; n];
    for j in 1..=n {
        if p[j] > 0 {
            out[p[j] - 1] = j - 1;
        }
    }
    out
}

/// 把你写的整个字用一个仿射变换贴到标准字上（ICP：轮流找最近点、最小二乘），
/// 消掉倾斜、宽窄、偏上偏下，后面逐笔比对才准。返回贴好的笔画（标准字方格里）。
pub fn align(st: &Strokes, refr: &Strokes) -> Strokes {
    let (mut u, r) = (fit_box(st), fit_box(refr));
    let rp: Vec<Vec<P>> = r.iter().map(|s| resample(s, 16)).collect();
    for _ in 0..10 {
        let mut src: Vec<P> = Vec::new();
        let mut dst: Vec<P> = Vec::new();
        for s in &u {
            for p in resample(s, 12) {
                let mut best = (f32::MAX, p);
                for q in &rp {
                    for w in q.windows(2) {
                        let (dx, dy) = (w[1][0] - w[0][0], w[1][1] - w[0][1]);
                        let l2 = dx * dx + dy * dy;
                        let t = if l2 > 0.0 { (((p[0] - w[0][0]) * dx + (p[1] - w[0][1]) * dy) / l2).clamp(0.0, 1.0) } else { 0.0 };
                        let c = [w[0][0] + dx * t, w[0][1] + dy * t];
                        let e = d(p, c);
                        if e < best.0 {
                            best = (e, c);
                        }
                    }
                }
                src.push(p);
                dst.push(best.1);
            }
        }
        // 标准字的点也反过来找你写的最近点，免得只往一边缩
        for q in &rp {
            for &c in q.iter().step_by(2) {
                let mut best = (f32::MAX, c);
                for s in &u {
                    for &p in s {
                        let e = d(p, c);
                        if e < best.0 {
                            best = (e, p);
                        }
                    }
                }
                src.push(best.1);
                dst.push(c);
            }
        }
        let Some(a) = fit_affine(&src, &dst) else { break };
        // 别变得太离谱（缩放 0.6～1.6 倍）
        let det = a[0] * a[4] - a[1] * a[3];
        if !(0.36..=2.6).contains(&det) {
            break;
        }
        u = u.iter().map(|s| s.iter().map(|p| [a[0] * p[0] + a[1] * p[1] + a[2], a[3] * p[0] + a[4] * p[1] + a[5]]).collect()).collect();
    }
    u
}

/// 每一笔对上标准笔画的哪一笔：（标准笔序号，在那一笔上的起点位置，要不要倒过来）。
fn assign(st: &Strokes, refr: &Strokes) -> Vec<(usize, f32, bool)> {
    let (u, r) = (align(st, refr), fit_box(refr));
    // 笔数一样：整体一一配对最准（各笔单独找最近的，字的比例和标准差得多时会配错）
    if u.len() == r.len() && u.len() > 1 {
        let rev = |s: &Vec<P>| s.iter().rev().copied().collect::<Vec<P>>();
        let cost: Vec<Vec<(f32, bool)>> = u
            .iter()
            .map(|s| {
                let sr = rev(s);
                r.iter().map(|q| {
                    let (f, b) = (stroke_dist(s, q), stroke_dist(&sr, q));
                    if b < f { (b, true) } else { (f, false) }
                }).collect()
            })
            .collect();
        let m = hungarian(&cost.iter().map(|row| row.iter().map(|x| x.0).collect()).collect::<Vec<_>>());
        return m.iter().enumerate().map(|(i, &j)| (j, 0.0, cost[i][j].1)).collect();
    }
    u.iter()
        .map(|s| {
            let pts = resample(s, 12);
            // 这一笔盖住了哪几笔标准笔画（连笔会一笔盖住好几笔）
            let covered: Vec<usize> = r
                .iter()
                .enumerate()
                .filter(|(_, rs)| {
                    let rp = resample(rs, 8);
                    rp.iter().filter(|q| to_poly(**q, s).0 < 0.07).count() >= 6
                })
                .map(|(j, _)| j)
                .collect();
            let best = r
                .iter()
                .enumerate()
                .map(|(j, rs)| (j, pts.iter().map(|p| to_poly(*p, rs).0).sum::<f32>() / pts.len() as f32))
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map_or(0, |x| x.0);
            let j = covered.first().copied().unwrap_or(best);
            let rs = &r[j];
            let (t0, t1) = (to_poly(pts[0], rs).1, to_poly(pts[pts.len() - 1], rs).1);
            let rev = if covered.len() > 1 {
                // 盖住好几笔的：从先写的那笔走向后写的那笔
                let (a, b) = (&r[covered[0]], &r[*covered.last().unwrap()]);
                let (ca, cb) = (resample(a, 2)[0], resample(b, 2)[1]);
                d(pts[0], ca) + d(pts[pts.len() - 1], cb) > d(pts[0], cb) + d(pts[pts.len() - 1], ca)
            } else if (t1 - t0).abs() > 0.12 {
                t1 < t0
            } else {
                // 点、短笔：看方向
                let (ra, rb) = (rs[0], rs[rs.len() - 1]);
                let (ua, ub) = (pts[0], pts[pts.len() - 1]);
                (ub[0] - ua[0]) * (rb[0] - ra[0]) + (ub[1] - ua[1]) * (rb[1] - ra[1]) < 0.0
            };
            (j, t0.min(t1), rev)
        })
        .collect()
}

/// 按标准笔顺排好、方向摆正。
pub fn auto_order(st: &Strokes, refr: &Strokes) -> Strokes {
    if st.is_empty() || refr.is_empty() {
        return st.clone();
    }
    let a = assign(st, refr);
    let mut idx: Vec<usize> = (0..st.len()).collect();
    idx.sort_by(|&x, &y| a[x].0.cmp(&a[y].0).then(a[x].1.total_cmp(&a[y].1)));
    idx.into_iter()
        .map(|i| if a[i].2 { st[i].iter().rev().copied().collect() } else { st[i].clone() })
        .collect()
}

fn seg_dist(p: P, a: P, b: P) -> f32 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let l2 = dx * dx + dy * dy;
    let t = if l2 > 0.0 { (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l2).clamp(0.0, 1.0) } else { 0.0 };
    (p[0] - a[0] - dx * t).hypot(p[1] - a[1] - dy * t)
}

/// 在交叉处断开：别的笔画的头或尾碰到这一笔的中间，就从那里断开。
/// 拍照取中线时，交叉处常把两笔各拼一半（比如「十」取成「左半横」和「上半竖接右半横」），先断开再按标准笔画接回去。
pub fn split_junctions(st: &Strokes) -> Strokes {
    let ends: Vec<(usize, P)> = st.iter().enumerate().flat_map(|(i, s)| [(i, s[0]), (i, s[s.len() - 1])]).collect();
    let mut out = Vec::new();
    for (i, s) in st.iter().enumerate() {
        let total = length(s);
        let mut cuts: Vec<usize> = Vec::new();
        let mut acc = 0.0;
        for k in 1..s.len().saturating_sub(1) {
            acc += d(s[k - 1], s[k]);
            if acc < 0.04 || total - acc < 0.04 {
                continue;
            }
            if ends.iter().any(|(j, e)| *j != i && d(*e, s[k]) < 0.03) && cuts.last().is_none_or(|&c| acc - length(&s[..=c]) > 0.04) {
                cuts.push(k);
            }
        }
        let mut from = 0;
        for c in cuts {
            out.push(s[from..=c].to_vec());
            from = c;
        }
        out.push(s[from..].to_vec());
    }
    out
}

/// 找一处最值得断开的拐角：断开后两段各自都很像某一笔标准笔画、比不断时像得多。返回（第几笔，断在第几个点）。
fn corner_cut(v: &Strokes, r: &Strokes) -> Option<(usize, usize)> {
    let al = align(v, r);
    let rf = fit_box(r);
    let best_of = |s: &[P]| {
        let sr: Vec<P> = s.iter().rev().copied().collect();
        rf.iter().map(|q| stroke_dist(s, q).min(stroke_dist(&sr, q))).fold(f32::MAX, f32::min)
    };
    let mut hit: Option<(usize, usize, f32)> = None;
    for (i, s) in al.iter().enumerate() {
        if s.len() < 5 {
            continue;
        }
        let whole = best_of(s);
        let total = length(s);
        let mut acc = 0.0;
        for k in 1..s.len() - 1 {
            acc += d(s[k - 1], s[k]);
            if acc < 0.05 || total - acc < 0.05 {
                continue;
            }
            let back = s[..k].iter().rev().find(|p| d(**p, s[k]) > 0.04).copied().unwrap_or(s[0]);
            let fwd = s[k + 1..].iter().find(|p| d(**p, s[k]) > 0.04).copied().unwrap_or(s[s.len() - 1]);
            let (u, w) = ([s[k][0] - back[0], s[k][1] - back[1]], [fwd[0] - s[k][0], fwd[1] - s[k][1]]);
            let cos = (u[0] * w[0] + u[1] * w[1]) / (u[0].hypot(u[1]) * w[0].hypot(w[1])).max(1e-9);
            if cos > 50f32.to_radians().cos() {
                continue;
            }
            let worse = best_of(&s[..=k]).max(best_of(&s[k..]));
            let gain = whole - worse;
            if worse < 0.06 && gain > 0.02 && hit.is_none_or(|h| gain > h.2) {
                hit = Some((i, k, gain));
            }
        }
    }
    hit.map(|h| (h.0, h.1))
}

/// 两笔在挨着的那头是不是顺着接下去的（拐不到 35°）。
fn smooth_join(a: &[P], b: &[P]) -> bool {
    let dir = |s: &[P], at_end: bool| -> Option<P> {
        // 从那头往里走一小段（0.04）取方向，朝外
        let pts: Vec<P> = if at_end { s.iter().rev().copied().collect() } else { s.to_vec() };
        let e = pts[0];
        let q = pts.iter().find(|p| d(**p, e) > 0.04).or(pts.last())?;
        let l = d(*q, e);
        (l > 1e-6).then(|| [(e[0] - q[0]) / l, (e[1] - q[1]) / l])
    };
    let ends = [(true, true), (true, false), (false, true), (false, false)];
    let (ae, be) = ends
        .into_iter()
        .min_by(|x, y| {
            let g = |e: &(bool, bool)| d(if e.0 { a[a.len() - 1] } else { a[0] }, if e.1 { b[b.len() - 1] } else { b[0] });
            g(x).total_cmp(&g(y))
        })
        .unwrap_or((true, false));
    match (dir(a, ae), dir(b, be)) {
        // 两头都朝外：顺着接上时两个方向正好相反
        (Some(u), Some(v)) => -(u[0] * v[0] + u[1] * v[1]) > 35f32.to_radians().cos(),
        _ => false,
    }
}

/// 一键整理：删杂线、把对上同一笔标准笔画又挨着的断笔接起来、按标准笔顺排好。
/// `split` 为真时先在交叉处断开（拍照取出来的中线用；手写的不断）。
/// 返回整理后的笔画和做了什么（删了几笔、接了几处）。
pub fn tidy(st: &Strokes, refr: Option<&Strokes>, min_len: f32, split: bool) -> (Strokes, usize, usize) {
    let mut v: Strokes = st.iter().filter(|s| s.len() >= 2 && length(s) >= min_len).cloned().collect();
    let removed = st.len() - v.len();
    let mut joined = 0;
    if split && refr.is_some() {
        // 取中线在交叉处常留一小截毛刺：很短、一头挂在别的笔画上的去掉
        let spur = |i: usize, s: &Vec<P>| {
            length(s) < 0.05 && [s[0], s[s.len() - 1]].iter().any(|e| v.iter().enumerate().any(|(j, o)| j != i && o.windows(2).any(|w| seg_dist(*e, w[0], w[1]) < 0.02)))
        };
        let keep: Vec<bool> = v.iter().enumerate().map(|(i, s)| !spur(i, s)).collect();
        v = v.into_iter().zip(keep).filter(|x| x.1).map(|x| x.0).collect();
        v = split_junctions(&v);
    }
    if let Some(r) = refr {
        // 比标准笔数多才有断笔可接：头尾挨着的两笔试着接上，接完最像某一笔标准笔画的先接
        let rf = fit_box(r);
        while v.len() > r.len() {
            let al = align(&v, r);
            let a = assign(&v, r);
            let mut hit: Option<(usize, usize, f32)> = None;
            for i in 0..v.len() {
                for j in i + 1..v.len() {
                    let ends = [v[i][0], v[i][v[i].len() - 1]];
                    let gap = ends.iter().flat_map(|e| [d(*e, v[j][0]), d(*e, v[j][v[j].len() - 1])]).fold(f32::MAX, f32::min);
                    if gap >= 0.12 {
                        continue;
                    }
                    // 接上以后最像哪笔标准笔画、有多像。对上同一笔的可以接；对不上同一笔、但接上后很像某一笔的也接
                    let mut two = vec![al[i].clone(), al[j].clone()];
                    merge(&mut two, 0, 1);
                    let m = &two[0];
                    let mr: Vec<P> = m.iter().rev().copied().collect();
                    let shape = rf.iter().map(|q| stroke_dist(m, q).min(stroke_dist(&mr, q))).fold(f32::MAX, f32::min);
                    let smooth = gap < 0.025 && smooth_join(&v[i], &v[j]);
                    if a[i].0 != a[j].0 && !smooth && shape > 0.04 {
                        continue;
                    }
                    // 头尾正好接上、方向顺下去的先接，免得隔着一小段接过去、把中间那段落下
                    let score = gap + if smooth || a[i].0 == a[j].0 { 0.0 } else { shape };
                    if hit.is_none_or(|h| score < h.2) {
                        hit = Some((i, j, score));
                    }
                }
            }
            match hit.map(|h| (h.0, h.1)) {
                Some((i, j)) => {
                    merge(&mut v, i, j);
                    joined += 1;
                }
                None => break,
            }
        }
        // 拍照取的中线：横竖在拐角处相接（「口」的左下角）会连成一条，比标准笔数少时在拐角处试着断开
        while split && v.len() < r.len() {
            match corner_cut(&v, r) {
                Some((i, k)) => {
                    let s = v.remove(i);
                    v.insert(i, s[k..].to_vec());
                    v.insert(i, s[..=k].to_vec());
                }
                None => break,
            }
        }
        v = auto_order(&v, r);
    }
    (v, removed, joined)
}

/// 取出的中线和标准字差多少（都缩放到同样大小再比，不管笔顺）：0 一模一样；同一个字手写大约 0.02～0.05，别的字、倒着的字更大。
pub fn unlike(skel: &Strokes, refr: &Strokes) -> f32 {
    let dots = |s: &Strokes| -> Vec<P> { fit_box(s).iter().flat_map(|l| resample(l, ((length(l) / 0.04) as usize).max(2))).collect() };
    let (a, b) = (dots(skel), dots(refr));
    if a.is_empty() || b.is_empty() {
        return 1.0;
    }
    let one = |x: &[P], y: &[P]| x.iter().map(|p| y.iter().map(|q| d(*p, *q)).fold(f32::MAX, f32::min)).sum::<f32>() / x.len() as f32;
    (one(&a, &b) + one(&b, &a)) / 2.0
}

/// 照着标准笔画从照片取出的中线里「描」出每一笔（拍模板纸、拍手稿时字是已知的）：
/// 标准字整体贴到墨迹上，每笔再单独挪一挪对准，然后每个点吸到最近的中线上。
/// 笔数、笔顺、方向跟标准一样，形状是你写的。
pub fn guided(skel: &Strokes, refr: &Strokes) -> Strokes {
    if skel.is_empty() || refr.is_empty() {
        return skel.clone();
    }
    // 中线点云（加密）
    let cloud: Vec<P> = skel.iter().flat_map(|s| resample(s, ((length(s) / 0.006) as usize).max(2))).collect();
    // 标准字贴到墨迹上：先在墨迹的方格里贴，再换回原坐标
    let b = bbox(skel);
    let sc = (b[2] - b[0]).max(b[3] - b[1]).max(1e-6);
    let (ox, oy) = (0.5 - (b[0] + b[2]) / 2.0 / sc, 0.5 - (b[1] + b[3]) / 2.0 / sc);
    let unfit = |p: P| [(p[0] - ox) * sc, (p[1] - oy) * sc];
    let placed: Strokes = align(refr, skel).into_iter().map(|s| s.into_iter().map(unfit).collect()).collect();
    let nearest = |p: P, within: f32| -> Option<P> {
        let mut best = (within, None);
        for &q in &cloud {
            let e = d(p, q);
            if e < best.0 {
                best = (e, Some(q));
            }
        }
        best.1
    };
    placed
        .iter()
        .map(|s| {
            let mut s = resample(s, ((length(s) / 0.01) as usize).clamp(4, 120));
            // 每笔单独平移对准几次
            for _ in 0..4 {
                let offs: Vec<P> = s.iter().filter_map(|p| nearest(*p, 0.06).map(|q| [q[0] - p[0], q[1] - p[1]])).collect();
                if offs.len() < s.len() / 2 {
                    break;
                }
                let (mx, my) = (offs.iter().map(|o| o[0]).sum::<f32>() / offs.len() as f32, offs.iter().map(|o| o[1]).sum::<f32>() / offs.len() as f32);
                for p in s.iter_mut() {
                    p[0] += mx;
                    p[1] += my;
                }
            }
            // 吸到中线上，吸不到的（这一段没写到）保持原位
            let snapped: Vec<P> = s.iter().map(|p| nearest(*p, 0.035).unwrap_or(*p)).collect();
            // 抹平吸附带来的小跳动
            let n = snapped.len();
            let sm: Vec<P> = (0..n)
                .map(|i| {
                    if i == 0 || i + 1 == n {
                        return snapped[i];
                    }
                    let (a, c) = (snapped[i - 1], snapped[i + 1]);
                    [(a[0] + snapped[i][0] * 2.0 + c[0]) / 4.0, (a[1] + snapped[i][1] * 2.0 + c[1]) / 4.0]
                })
                .collect();
            simplify(&sm, 0.002)
        })
        .collect()
}

/// 方格坐标 → 字体设计单位：字宽约 0.72 个字号、横向居中、底边在基线下一点，和现有字体一样。
const K: f32 = 0.72;
const BASE: f32 = 0.92;

pub fn to_glyph(ch: char, st: &Strokes, size: i32) -> Glyph {
    let s = size as f32 * K;
    let (mut coords, mut types) = (Vec::new(), Vec::new());
    for l in st.iter().filter(|l| !l.is_empty()) {
        for (i, p) in l.iter().enumerate() {
            coords.push((p[0] - 0.5) * s);
            coords.push((p[1] - BASE) * s);
            types.push(u8::from(i > 0));
        }
    }
    Glyph { ch: u16::try_from(ch as u32).unwrap_or(0), coords, types }
}

pub fn from_glyph(g: &Glyph, size: i32) -> Strokes {
    let s = (size as f32 * K).max(1e-6);
    // 坐标里混进 NaN、无穷（坏字库）就丢掉那几个点：不然学出来的风格、补出来的字全是 NaN
    g.strokes()
        .into_iter()
        .map(|l| l.into_iter().filter(|(x, y)| x.is_finite() && y.is_finite()).map(|(x, y)| [x / s + 0.5, y / s + BASE]).collect::<Vec<P>>())
        .filter(|l| !l.is_empty())
        .collect()
}

/// 你的字迹风格：标准笔画怎么变成你的（仿射：倾斜、宽窄、大小、位置），再加多少抖动。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Style {
    /// x' = a0·x + a1·y + a2，y' = a3·x + a4·y + a5。
    pub a: [f32; 6],
    /// 抖动幅度（方格单位）。
    pub wobble: f32,
    /// 用了几个字来学。
    pub chars: usize,
    /// 连笔习惯：相邻两笔离得近时，有多大比例你会一笔带过（0～1）。
    pub link: f32,
}

impl Default for Style {
    fn default() -> Self {
        Style { a: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0], wobble: 0.004, chars: 0, link: 0.0 }
    }
}

impl Style {
    pub fn map(&self, p: P) -> P {
        let a = &self.a;
        [a[0] * p[0] + a[1] * p[1] + a[2], a[3] * p[0] + a[4] * p[1] + a[5]]
    }
    /// 字往右倒多少度（正数右倾）。
    pub fn slant_deg(&self) -> f32 {
        (self.a[1] / self.a[4].abs().max(1e-6)).atan().to_degrees()
    }
    /// 宽窄（宽 / 高，相对标准字）。
    pub fn aspect(&self) -> f32 {
        self.a[0].abs() / self.a[4].abs().max(1e-6)
    }
}

fn solve3(m: [[f64; 3]; 3], b: [f64; 3]) -> Option<[f64; 3]> {
    let det = |m: [[f64; 3]; 3]| m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0]) + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
    let d0 = det(m);
    if !d0.is_finite() || d0.abs() < 1e-12 {
        return None;
    }
    let mut r = [0.0; 3];
    for (k, v) in r.iter_mut().enumerate() {
        let mut t = m;
        for i in 0..3 {
            t[i][k] = b[i];
        }
        *v = det(t) / d0;
    }
    r.iter().all(|v| v.is_finite()).then_some(r)
}

/// 最小二乘仿射：src → dst。
fn fit_affine(src: &[P], dst: &[P]) -> Option<[f32; 6]> {
    if src.len() < 3 {
        return None;
    }
    let mut m = [[0f64; 3]; 3];
    let (mut bx, mut by) = ([0f64; 3], [0f64; 3]);
    for (s, t) in src.iter().zip(dst) {
        let v = [s[0] as f64, s[1] as f64, 1.0];
        for i in 0..3 {
            for j in 0..3 {
                m[i][j] += v[i] * v[j];
            }
            bx[i] += v[i] * t[0] as f64;
            by[i] += v[i] * t[1] as f64;
        }
    }
    let (x, y) = (solve3(m, bx)?, solve3(m, by)?);
    Some([x[0] as f32, x[1] as f32, x[2] as f32, y[0] as f32, y[1] as f32, y[2] as f32])
}

/// 从你写过的字学风格：每对（你写的，标准的）笔数一样的字，逐笔取点对上，算一个整体仿射，剩下的偏差当抖动。
/// 连笔习惯另算：你写的比标准少几笔，就是连了几处。
pub fn learn(pairs: &[(Strokes, Strokes)]) -> Style {
    let (joins, gaps) = pairs.iter().filter(|(m, r)| !m.is_empty() && r.len() > 1).fold((0usize, 0usize), |a, (m, r)| (a.0 + r.len().saturating_sub(m.len()), a.1 + r.len() - 1));
    let link = if gaps == 0 { 0.0 } else { joins as f32 / gaps as f32 };
    let st = learn_shape(pairs);
    Style { link, ..st }
}

fn learn_shape(pairs: &[(Strokes, Strokes)]) -> Style {
    let mut src: Vec<P> = Vec::new();
    let mut dst: Vec<P> = Vec::new();
    let mut used = 0;
    for (mine, refr) in pairs {
        if mine.len() != refr.len() || mine.is_empty() {
            continue;
        }
        used += 1;
        for (m, r) in mine.iter().zip(refr) {
            src.extend(resample(r, 8));
            dst.extend(resample(m, 8));
        }
    }
    if src.len() < 6 {
        return Style { chars: used, ..Style::default() };
    }
    let Some(a) = fit_affine(&src, &dst) else { return Style { chars: used, ..Style::default() } };
    let st = Style { a, wobble: 0.0, chars: used, link: 0.0 };
    // 只写了「一」这种全在一条线上的字，算出来的倾斜、宽窄会离谱：不用
    let sane = (0.04..=9.0).contains(&(a[0] * a[4] - a[1] * a[3])) && (0.3..=3.3).contains(&st.aspect()) && st.slant_deg().abs() <= 45.0;
    if !sane {
        return Style { chars: used, ..Style::default() };
    }
    let rms = (src.iter().zip(&dst).map(|(s, t)| {
        let q = st.map(*s);
        d(q, *t).powi(2)
    }).sum::<f32>() / src.len() as f32).sqrt();
    // 偏差里有一半是笔画形状本来就不一样，只取一部分当抖动，再限个上限免得乱
    Style { wobble: (rms * 0.35).clamp(0.002, 0.02), ..st }
}

fn hash(ch: char, k: u32) -> f32 {
    let mut x = (ch as u32).wrapping_mul(0x9E37_79B9) ^ k.wrapping_mul(0x85EB_CA6B);
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    (x & 0xFFFF) as f32 / 65535.0
}

/// 标准笔画按风格画一笔：加密、变形、加一点顺滑的抖动（同一个字每次一样）。
/// 有训练好的网络（第二步）就先整体变形、再照网络学到的这一笔的习惯改形，抖动减半（网络已经学了形状上的差别）。
fn styled(ch: char, k: usize, n_strokes: usize, s: &[P], style: &Style, net: Option<&crate::learn::Net>) -> Vec<P> {
    let (pts, ident, wob) = match net {
        Some(net) => {
            let mapped: Vec<P> = s.iter().map(|p| style.map(*p)).collect();
            (spline(&net.apply(&mapped, k, n_strokes), 4), true, style.wobble * 0.5)
        }
        None => (spline(s, 6), false, style.wobble),
    };
    let n = pts.len().max(2);
    let (ph1, ph2) = (hash(ch, k as u32 * 2) * std::f32::consts::TAU, hash(ch, k as u32 * 2 + 1) * std::f32::consts::TAU);
    pts.iter()
        .enumerate()
        .map(|(i, p)| {
            let t = i as f32 / (n - 1) as f32;
            let q = if ident { *p } else { style.map(*p) };
            // 两头不抖，中间抖得最多
            let env = (t * std::f32::consts::PI).sin();
            [q[0] + wob * env * (t * 3.1 + ph1).sin(), q[1] + wob * env * (t * 2.3 + ph2).sin()]
        })
        .collect::<Vec<P>>()
        // 去掉几乎在一条直线上的点，字库小一半多，写出来看不出差别
        .pipe_simplify()
}

trait Simplify {
    fn pipe_simplify(self) -> Vec<P>;
}

impl Simplify for Vec<P> {
    fn pipe_simplify(self) -> Vec<P> {
        simplify(&self, 0.0012)
    }
}

/// 补一个没写过的字：能找到你写过的、开头（左边、上边的偏旁）或结尾几笔和它一样的字，就直接用你写的那几笔；
/// 其余笔画拿标准笔画按你的风格变形。没有这个字的标准笔画就是 `None`。
pub fn generate(ch: char, med: &Medians, style: &Style, mine: &[(char, Strokes)]) -> Option<Strokes> {
    generate_with(ch, med, style, None, mine)
}

/// 同 [`generate`]，`net` 是第二步训练好的网络（没有或不值得用就传 `None`）。
pub fn generate_with(ch: char, med: &Medians, style: &Style, net: Option<&crate::learn::Net>, mine: &[(char, Strokes)]) -> Option<Strokes> {
    let refr = med.get(ch)?;
    let n = refr.len();
    let mut out: Vec<Option<Vec<P>>> = vec![None; n];
    // 找能借的偏旁
    let mut best: (usize, usize, bool, Option<&Strokes>) = (0, 0, false, None);
    for (w, u) in mine {
        let Some(rw) = med.get(*w) else { continue };
        if *w == ch || rw.len() != u.len() {
            continue;
        }
        let same = |a: &Vec<P>, b: &Vec<P>| stroke_dist(a, b) < 0.035;
        let pre = refr.iter().zip(rw).take_while(|(a, b)| same(a, b)).count();
        let suf = refr.iter().rev().zip(rw.iter().rev()).take_while(|(a, b)| same(a, b)).count();
        let (k, tail) = if suf > pre { (suf, true) } else { (pre, false) };
        // 整个字一样就不叫借偏旁了；至少两笔
        if k >= 2 && k < n && k > best.0 {
            best = (k, rw.len(), tail, Some(u));
        }
    }
    if let (k, m, tail, Some(u)) = best {
        for i in 0..k {
            let (to, from) = if tail { (n - 1 - i, m - 1 - i) } else { (i, i) };
            out[to] = Some(u[from].clone());
        }
    }
    let st: Strokes = out.into_iter().enumerate().map(|(k, s)| s.unwrap_or_else(|| styled(ch, k, n, &refr[k], style, net))).collect();
    Some(connect(ch, st, style.link))
}

/// 哪几笔要和前一笔连起来（第 k 个为真：第 k 笔接在第 k-1 笔后面不抬笔）。
/// 相邻两笔离得近才连，连不连由字决定，同一个字每次一样。
pub fn joins(ch: char, st: &Strokes, link: f32) -> Vec<bool> {
    (0..st.len())
        .map(|k| k > 0 && link > 0.0 && !st[k].is_empty() && !st[k - 1].is_empty() && d(st[k - 1][st[k - 1].len() - 1], st[k][0]) < 0.3 && hash(ch, 1000 + k as u32) < link)
        .collect()
}

/// 照连笔习惯把相邻、离得近的两笔连成一笔。
pub fn connect(ch: char, st: Strokes, link: f32) -> Strokes {
    let j = joins(ch, &st, link);
    let mut out: Strokes = Vec::with_capacity(st.len());
    for (k, s) in st.into_iter().enumerate() {
        match out.last_mut() {
            Some(last) if j[k] => last.extend(s),
            _ => out.push(s),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(a: P, b: P) -> Vec<P> {
        (0..=6).map(|i| {
            let t = i as f32 / 6.0;
            [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
        }).collect()
    }

    /// 只写了「一」：一条线上的点定不出倾斜和宽窄，用标准的样子，不能算出个往右倒 88°。
    #[test]
    fn one_flat_stroke_does_not_make_a_crazy_style() {
        let r: Strokes = vec![(0..=6).map(|i| [0.1 + i as f32 * 0.13, 0.5 + (i % 2) as f32 * 0.03]).collect()];
        let mine: Strokes = vec![line([0.05, 0.52], [0.95, 0.47])];
        let st = learn(&[(mine, r)]);
        assert_eq!((st.a, st.chars), (Style::default().a, 1));
    }

    /// 造一个像「海」的标准字：氵三笔 + 右边七笔，共 10 笔。
    fn hai() -> Strokes {
        vec![
            line([0.12, 0.15], [0.2, 0.22]),
            line([0.08, 0.38], [0.17, 0.45]),
            line([0.08, 0.82], [0.22, 0.6]),
            line([0.45, 0.08], [0.33, 0.3]),
            line([0.38, 0.2], [0.85, 0.2]),
            line([0.36, 0.38], [0.8, 0.38]),
            line([0.55, 0.42], [0.6, 0.52]),
            line([0.3, 0.6], [0.92, 0.6]),
            line([0.55, 0.66], [0.6, 0.76]),
            line([0.4, 0.38], [0.4, 0.9]),
        ]
    }

    #[test]
    fn resample_simplify_smooth_and_merge() {
        let s = vec![[0.0, 0.0], [1.0, 0.0]];
        let r = resample(&s, 5);
        assert_eq!(r.len(), 5);
        assert!((r[2][0] - 0.5).abs() < 1e-5);
        let zig: Vec<P> = (0..40).map(|i| [i as f32 / 40.0, if i % 2 == 0 { 0.0 } else { 0.004 }]).collect();
        let sm = smooth(&zig, 3);
        assert!(sm.len() < 10 && sm[1..sm.len() - 1].iter().all(|p| p[1] < 0.0025), "{sm:?}");
        assert_eq!(simplify(&[[0.0, 0.0], [0.5, 0.0001], [1.0, 0.0]], 0.01).len(), 2);
        // 断成两截、后一截还倒着：接成一笔
        let mut st = vec![line([0.1, 0.5], [0.4, 0.5]), line([0.9, 0.5], [0.45, 0.5])];
        assert!(merge(&mut st, 1, 0));
        assert_eq!(st.len(), 1);
        assert!((st[0][0][0] - 0.1).abs() < 1e-5 && (st[0].last().unwrap()[0] - 0.9).abs() < 1e-5);
        assert_eq!(specks(&vec![line([0.0, 0.0], [0.01, 0.0]), line([0.0, 0.0], [0.5, 0.0])], 0.03), vec![0]);
    }

    /// 验收：「海」从杂乱笔画（乱序、倒着写、两笔断开、两处杂线、整体挪了位置）整理成 10 笔正确顺序。
    #[test]
    fn messy_hai_becomes_ten_strokes_in_order() {
        let r = hai();
        let shift = |s: &Vec<P>| s.iter().map(|p| [p[0] * 0.8 + 0.07, p[1] * 0.85 + 0.05]).collect::<Vec<P>>();
        let mut messy: Strokes = r.iter().map(shift).collect();
        messy[4].reverse();
        messy[9].reverse();
        messy[2].reverse();
        // 横断成两截
        let h = messy.remove(7);
        let (a, b) = h.split_at(4);
        messy.push(a.to_vec());
        messy.push(b.to_vec());
        messy.push(line([0.6, 0.9], [0.605, 0.905]));
        messy.push(line([0.2, 0.05], [0.21, 0.052]));
        messy.reverse();
        messy.swap(1, 6);
        let (out, removed, joined) = tidy(&messy, Some(&r), 0.03, false);
        assert_eq!((out.len(), removed, joined), (10, 2, 1));
        let ro = fit_box(&r);
        let uo = fit_box(&out);
        for (i, (u, s)) in uo.iter().zip(&ro).enumerate() {
            assert!(stroke_dist(u, s) < 0.06, "第 {} 笔对不上：{}", i + 1, stroke_dist(u, s));
        }
    }

    /// 验收用真的标准笔顺数据：「海」写得歪、乱序、倒着写、断笔、带杂线，一键整理成 10 笔正确顺序。
    /// `BH_HANZI=medians.bin 所在目录 cargo test … -- --ignored`。
    #[test]
    #[ignore]
    fn messy_hai_with_real_stroke_data() {
        let Ok(dir) = std::env::var("BH_HANZI") else { return };
        let m = Medians::open(std::path::Path::new(&dir)).unwrap();
        let r = m.get('海').unwrap().clone();
        assert_eq!(r.len(), 10);
        // 右倾、窄一点，每笔抖一抖
        let hand: Strokes = r
            .iter()
            .enumerate()
            .map(|(k, s)| resample(&spline(s, 4), 16).iter().enumerate().map(|(i, p)| [0.5 + (p[0] - 0.5) * 0.85 + (p[1] - 0.5) * 0.18, 0.5 + (p[1] - 0.5) * 0.95 + 0.006 * ((i + k) as f32).sin()]).collect())
            .collect();
        let mut messy = hand.clone();
        messy[1].reverse();
        messy[6].reverse();
        let long = messy.remove(9);
        let (a, b) = long.split_at(7);
        messy.push(b.to_vec());
        messy.push(a.to_vec());
        messy.push(vec![[0.9, 0.95], [0.905, 0.952]]);
        messy.swap(0, 5);
        messy.swap(2, 8);
        let (out, removed, joined) = tidy(&messy, Some(&r), 0.03, false);
        assert_eq!((out.len(), removed, joined), (10, 1, 1));
        for (i, (u, s)) in out.iter().zip(&hand).enumerate() {
            assert!(stroke_dist(u, s) < 0.02, "第 {} 笔：{}", i + 1, stroke_dist(u, s));
        }
    }

    #[test]
    fn style_is_learned_and_applied_and_radicals_are_reused() {
        let mut med = Medians::default();
        let r = hai();
        med.insert('海', r.clone());
        // 「池」：同样的氵，右边两笔
        let chi: Strokes = r[..3].iter().cloned().chain([line([0.4, 0.3], [0.9, 0.3]), line([0.6, 0.1], [0.6, 0.85])]).collect();
        med.insert('池', chi.clone());
        let ten: Strokes = vec![line([0.1, 0.5], [0.9, 0.5]), line([0.5, 0.1], [0.5, 0.9])];
        med.insert('十', ten.clone());
        // 你的字：右倾、窄一点、偏下
        let me = Style { a: [0.85, 0.18, 0.02, 0.0, 0.95, 0.04], wobble: 0.0, chars: 0, link: 0.0 };
        let mine = |s: &Strokes| s.iter().map(|l| l.iter().map(|p| me.map(*p)).collect()).collect::<Strokes>();
        let st = learn(&[(mine(&chi), chi.clone()), (mine(&ten), ten.clone())]);
        assert_eq!(st.chars, 2);
        for (a, b) in st.a.iter().zip(me.a) {
            assert!((a - b).abs() < 0.01, "{:?}", st.a);
        }
        assert!((st.slant_deg() - 10.7).abs() < 1.0 && st.aspect() < 0.95);
        // 补「海」：氵直接用你写「池」的那三笔，其余按风格变形
        let mut written = mine(&chi);
        written[0][0][0] += 0.01;
        let g = generate('海', &med, &st, &[('池', written.clone())]).unwrap();
        assert_eq!(g.len(), 10);
        assert_eq!(g[0], written[0]);
        let want = me.map(r[7][3]);
        let got = resample(&g[7], 7)[3];
        assert!(d(want, got) < 0.03, "{want:?} {got:?}");
        assert!(generate('无', &med, &st, &[]).is_none());
        // 连笔习惯：「十」写成一笔 → 一半的地方连
        let one: Strokes = vec![ten.iter().flatten().copied().collect()];
        let st2 = learn(&[(one, ten.clone()), (mine(&chi), chi.clone())]);
        assert!((st2.link - 0.2).abs() < 1e-5, "{}", st2.link);
        let all = connect('海', r.clone(), 1.0);
        assert!(all.len() < 10 && all.iter().map(|s| s.len()).sum::<usize>() == r.iter().map(|s| s.len()).sum::<usize>());
        assert_eq!(connect('海', r.clone(), 0.0).len(), 10);
    }

    #[test]
    fn glyph_round_trip_matches_font_layout() {
        let st = hai();
        let g = to_glyph('海', &st, 600);
        assert_eq!(g.strokes().len(), 10);
        let xs: Vec<f32> = g.coords.iter().step_by(2).copied().collect();
        let ys: Vec<f32> = g.coords.iter().skip(1).step_by(2).copied().collect();
        // 和现有字体差不多：横向居中，上到约 -0.6 字号，下到基线附近
        assert!(xs.iter().all(|x| x.abs() < 0.36 * 600.0) && ys.iter().all(|y| *y > -0.67 * 600.0 && *y < 0.06 * 600.0));
        let back = from_glyph(&g, 600);
        assert!(d(back[3][0], st[3][0]) < 1e-4);
    }
}
