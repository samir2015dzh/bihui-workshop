//! 照片拉正：找纸的四个角，估镜头的桶形 / 枕形畸变，按纸张大小拉成正视图，像素换成毫米。
//!
//! 角点坐标都是照片上看到的位置（带畸变）。畸变用一个系数 `k1`：
//! 看到的点 = 中心 + (真实点 − 中心) × (1 + k1 × r²)，r 按半对角线归一。

use crate::lineart::shrink;

pub type Pt = [f32; 2];

/// 找到的纸：左上、右上、右下、左下四个角（照片像素），和畸变系数。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Paper {
    pub corners: [Pt; 4],
    pub k1: f32,
}

/// 常用纸张（短边、长边，毫米）。
pub const SIZES: [(&str, f32, f32); 5] = [
    ("A4", 210.0, 297.0),
    ("A5", 148.0, 210.0),
    ("B5", 176.0, 250.0),
    ("16开", 184.0, 260.0),
    ("A3", 297.0, 420.0),
];

struct Lens {
    c: Pt,
    r: f32,
    k1: f32,
}

impl Lens {
    fn new(w: usize, h: usize, k1: f32) -> Lens {
        Lens {
            c: [w as f32 / 2.0, h as f32 / 2.0],
            r: (w as f32).hypot(h as f32) / 2.0,
            k1,
        }
    }
    /// 真实点 → 照片上的点。
    fn distort(&self, p: Pt) -> Pt {
        let (dx, dy) = (p[0] - self.c[0], p[1] - self.c[1]);
        let k = 1.0 + self.k1 * (dx * dx + dy * dy) / (self.r * self.r);
        [self.c[0] + dx * k, self.c[1] + dy * k]
    }
    /// 照片上的点 → 真实点（迭代反解）。
    fn undistort(&self, p: Pt) -> Pt {
        let mut u = p;
        for _ in 0..8 {
            let (dx, dy) = (u[0] - self.c[0], u[1] - self.c[1]);
            let k = 1.0 + self.k1 * (dx * dx + dy * dy) / (self.r * self.r);
            u = [
                self.c[0] + (p[0] - self.c[0]) / k,
                self.c[1] + (p[1] - self.c[1]) / k,
            ];
        }
        u
    }
}

/// 自动找纸。找不到（纸太小、和背景分不开）返回 `None`。
pub fn find_paper(gray: &[u8], w: usize, h: usize) -> Option<Paper> {
    if w < 16 || h < 16 {
        return None;
    }
    let (small, sw, sh) = shrink(gray, w, h, 480);
    // 先抹掉纸上的细黑线（横格、表格线、字），免得把纸切成好几块
    let small = closing(&small, sw, sh, 4);
    let f = w as f32 / sw as f32;
    let thr = otsu(&small);
    // 纸比背景亮：最大的一块亮区
    let mask: Vec<bool> = small.iter().map(|&v| v > thr).collect();
    let comp = largest(&mask, sw, sh)?;
    if comp.len() < sw * sh / 12 {
        return None;
    }
    let inside: std::collections::HashSet<usize> = comp.iter().copied().collect();
    let edge: Vec<Pt> = comp
        .iter()
        .filter(|&&i| {
            let (x, y) = (i % sw, i / sw);
            x == 0
                || y == 0
                || x + 1 == sw
                || y + 1 == sh
                || [i - 1, i + 1, i - sw, i + sw]
                    .iter()
                    .any(|j| !inside.contains(j))
        })
        .map(|&i| [(i % sw) as f32 + 0.5, (i / sw) as f32 + 0.5])
        .collect();
    let quad = reduce(hull(edge), 4)?;
    let rough: Vec<Pt> = order(quad).iter().map(|p| [p[0] * f, p[1] * f]).collect();
    let rough = [rough[0], rough[1], rough[2], rough[3]];
    if area(&rough) < (w * h) as f32 * 0.08 {
        return None;
    }
    // 原图上沿四条边找明暗交界，再估畸变、拟合直线、求交点
    let sides: Vec<Vec<Pt>> = (0..4)
        .map(|i| edge_points(gray, w, h, rough, i, f))
        .collect();
    if sides.iter().any(|s| s.len() < 8) {
        return Some(Paper {
            corners: rough,
            k1: 0.0,
        });
    }
    let mut best = (f32::MAX, 0.0f32);
    let mut k = -0.20f32;
    while k <= 0.2001 {
        let lens = Lens::new(w, h, k);
        let r: f32 = sides
            .iter()
            .map(|s| fit(&s.iter().map(|p| lens.undistort(*p)).collect::<Vec<_>>()).1)
            .sum();
        if r < best.0 {
            best = (r, k);
        }
        k += 0.005;
    }
    // 弯得不明显就当没有畸变
    let lens = Lens::new(w, h, best.1);
    let straight: f32 = sides.iter().map(|s| fit(s).1).sum();
    let k1 = if best.0 < straight * 0.8 { best.1 } else { 0.0 };
    let lens = if k1 == 0.0 {
        Lens::new(w, h, 0.0)
    } else {
        lens
    };
    let lines: Vec<(Pt, Pt)> = sides
        .iter()
        .map(|s| fit(&s.iter().map(|p| lens.undistort(*p)).collect::<Vec<_>>()).0)
        .collect();
    let mut corners = rough;
    for i in 0..4 {
        // 第 i 个角在第 i−1 条边和第 i 条边的交点
        if let Some(p) = cross(lines[(i + 3) % 4], lines[i]) {
            corners[i] = lens.distort(p);
        }
    }
    Some(Paper { corners, k1 })
}

/// 灰度闭运算：先取周围最亮再取最暗，比 `2r+1` 细的暗线就没了。
fn closing(v: &[u8], w: usize, h: usize, r: usize) -> Vec<u8> {
    let pass = |src: &[u8], bright: bool| -> Vec<u8> {
        let pick = |a: u8, b: u8| if bright { a.max(b) } else { a.min(b) };
        let mut tmp = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                tmp[y * w + x] = src[y * w + x.saturating_sub(r)..y * w + (x + r + 1).min(w)]
                    .iter()
                    .copied()
                    .fold(src[y * w + x], pick);
            }
        }
        let mut out = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                out[y * w + x] = (y.saturating_sub(r)..(y + r + 1).min(h))
                    .map(|yy| tmp[yy * w + x])
                    .fold(tmp[y * w + x], pick);
            }
        }
        out
    };
    pass(&pass(v, true), false)
}

fn otsu(v: &[u8]) -> u8 {
    let mut hist = [0f64; 256];
    for &p in v {
        hist[p as usize] += 1.0;
    }
    let total = v.len() as f64;
    let sum: f64 = hist.iter().enumerate().map(|(i, c)| i as f64 * c).sum();
    let (mut wb, mut sb, mut best, mut t) = (0.0, 0.0, -1.0, 128u8);
    for (i, c) in hist.iter().enumerate() {
        wb += c;
        if wb == 0.0 || wb >= total {
            continue;
        }
        sb += i as f64 * c;
        let (mb, mf) = (sb / wb, (sum - sb) / (total - wb));
        let var = wb * (total - wb) * (mb - mf) * (mb - mf);
        if var > best {
            best = var;
            t = i as u8;
        }
    }
    t
}

fn largest(mask: &[bool], w: usize, h: usize) -> Option<Vec<usize>> {
    let mut seen = vec![false; w * h];
    let mut best: Vec<usize> = Vec::new();
    for s in 0..w * h {
        if seen[s] || !mask[s] {
            continue;
        }
        seen[s] = true;
        let mut comp = vec![s];
        let mut k = 0;
        while k < comp.len() {
            let i = comp[k];
            k += 1;
            let (x, y) = (i % w, i / w);
            let mut go = |j: usize| {
                if !seen[j] && mask[j] {
                    seen[j] = true;
                    comp.push(j);
                }
            };
            if x > 0 {
                go(i - 1);
            }
            if x + 1 < w {
                go(i + 1);
            }
            if y > 0 {
                go(i - w);
            }
            if y + 1 < h {
                go(i + w);
            }
        }
        if comp.len() > best.len() {
            best = comp;
        }
    }
    (!best.is_empty()).then_some(best)
}

/// 凸包（单调链）。
fn hull(mut p: Vec<Pt>) -> Vec<Pt> {
    p.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
    p.dedup();
    if p.len() < 3 {
        return p;
    }
    let turn = |o: Pt, a: Pt, b: Pt| (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0]);
    let mut lo: Vec<Pt> = Vec::new();
    for &q in &p {
        while lo.len() >= 2 && turn(lo[lo.len() - 2], lo[lo.len() - 1], q) <= 0.0 {
            lo.pop();
        }
        lo.push(q);
    }
    let mut up: Vec<Pt> = Vec::new();
    for &q in p.iter().rev() {
        while up.len() >= 2 && turn(up[up.len() - 2], up[up.len() - 1], q) <= 0.0 {
            up.pop();
        }
        up.push(q);
    }
    lo.pop();
    up.pop();
    lo.extend(up);
    lo
}

/// 每次去掉和左右两点围成面积最小的那个点，直到只剩 `n` 个。
fn reduce(mut p: Vec<Pt>, n: usize) -> Option<Vec<Pt>> {
    if p.len() < n {
        return None;
    }
    while p.len() > n {
        let m = p.len();
        let tri = |i: usize| {
            let (a, b, c) = (p[(i + m - 1) % m], p[i], p[(i + 1) % m]);
            ((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])).abs()
        };
        let i = (0..m).min_by(|&a, &b| tri(a).total_cmp(&tri(b)))?;
        p.remove(i);
    }
    Some(p)
}

/// 排成左上、右上、右下、左下。
fn order(p: Vec<Pt>) -> [Pt; 4] {
    let c = [
        p.iter().map(|q| q[0]).sum::<f32>() / 4.0,
        p.iter().map(|q| q[1]).sum::<f32>() / 4.0,
    ];
    let mut v = p;
    // 按角度排成顺时针（y 向下）
    v.sort_by(|a, b| {
        (a[1] - c[1])
            .atan2(a[0] - c[0])
            .total_cmp(&(b[1] - c[1]).atan2(b[0] - c[0]))
    });
    let tl = (0..4)
        .min_by(|&i, &j| (v[i][0] + v[i][1]).total_cmp(&(v[j][0] + v[j][1])))
        .unwrap_or(0);
    [v[tl], v[(tl + 1) % 4], v[(tl + 2) % 4], v[(tl + 3) % 4]]
}

fn area(q: &[Pt; 4]) -> f32 {
    let mut s = 0.0;
    for i in 0..4 {
        let (a, b) = (q[i], q[(i + 1) % 4]);
        s += a[0] * b[1] - b[0] * a[1];
    }
    s.abs() / 2.0
}

fn sample(g: &[u8], w: usize, h: usize, p: Pt) -> Option<f32> {
    let (x, y) = (p[0] - 0.5, p[1] - 0.5);
    if x < 0.0 || y < 0.0 || x >= (w - 1) as f32 || y >= (h - 1) as f32 {
        return None;
    }
    let (x0, y0) = (x as usize, y as usize);
    let (tx, ty) = (x - x0 as f32, y - y0 as f32);
    let v = |xx: usize, yy: usize| g[yy * w + xx] as f32;
    Some(
        (v(x0, y0) * (1.0 - tx) + v(x0 + 1, y0) * tx) * (1.0 - ty)
            + (v(x0, y0 + 1) * (1.0 - tx) + v(x0 + 1, y0 + 1) * tx) * ty,
    )
}

/// 第 i 条边（第 i 个角到下一个角）上，沿法线找由亮变暗最陡的位置。
fn edge_points(g: &[u8], w: usize, h: usize, q: [Pt; 4], i: usize, f: f32) -> Vec<Pt> {
    let (a, b) = (q[i], q[(i + 1) % 4]);
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len = dx.hypot(dy);
    if len < 4.0 {
        return Vec::new();
    }
    let c = [
        q.iter().map(|p| p[0]).sum::<f32>() / 4.0,
        q.iter().map(|p| p[1]).sum::<f32>() / 4.0,
    ];
    let mut n = [dy / len, -dx / len];
    let mid = [a[0] + dx / 2.0, a[1] + dy / 2.0];
    if (mid[0] - c[0]) * n[0] + (mid[1] - c[1]) * n[1] < 0.0 {
        n = [-n[0], -n[1]];
    }
    let reach = 3.0 * f + 8.0;
    let mut out = Vec::new();
    for k in 0..60 {
        let t = 0.08 + 0.84 * k as f32 / 59.0;
        let p = [a[0] + dx * t, a[1] + dy * t];
        let prof: Vec<Option<f32>> = (0..=(reach * 4.0) as usize)
            .map(|j| {
                let s = -reach + j as f32 * 0.5;
                sample(g, w, h, [p[0] + n[0] * s, p[1] + n[1] * s])
            })
            .collect();
        // 往外走由亮变暗：前后差最大处
        let mut best = (0.0f32, None);
        for j in 2..prof.len().saturating_sub(2) {
            if let (Some(u), Some(v)) = (prof[j - 2], prof[j + 2]) {
                let d = u - v;
                if d > best.0 {
                    best = (d, Some(j));
                }
            }
        }
        let Some(j) = best.1 else { continue };
        if best.0 < 20.0 {
            continue;
        }
        // 抛物线取亚像素
        let d = |j: usize| match (
            prof.get(j.wrapping_sub(2)).copied().flatten(),
            prof.get(j + 2).copied().flatten(),
        ) {
            (Some(u), Some(v)) => u - v,
            _ => 0.0,
        };
        let (l, m, r) = (d(j - 1), d(j), d(j + 1));
        let den = l - 2.0 * m + r;
        let off = if den.abs() > 1e-6 {
            (0.5 * (l - r) / den).clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let s = -reach + (j as f32 + off) * 0.5;
        out.push([p[0] + n[0] * s, p[1] + n[1] * s]);
    }
    out
}

/// 最小二乘直线（点、方向）和残差平方和；先拟合一遍，去掉离得远的点再拟合。
fn fit(p: &[Pt]) -> ((Pt, Pt), f32) {
    let once = |p: &[Pt]| {
        let n = p.len().max(1) as f32;
        let m = [
            p.iter().map(|q| q[0]).sum::<f32>() / n,
            p.iter().map(|q| q[1]).sum::<f32>() / n,
        ];
        let (mut sxx, mut sxy, mut syy) = (0.0, 0.0, 0.0);
        for q in p {
            let (x, y) = (q[0] - m[0], q[1] - m[1]);
            sxx += x * x;
            sxy += x * y;
            syy += y * y;
        }
        let th = 0.5 * (2.0 * sxy).atan2(sxx - syy);
        let d = [th.cos(), th.sin()];
        let res: Vec<f32> = p
            .iter()
            .map(|q| ((q[0] - m[0]) * d[1] - (q[1] - m[1]) * d[0]).abs())
            .collect();
        ((m, d), res)
    };
    let (l, res) = once(p);
    let mut sorted = res.clone();
    sorted.sort_by(f32::total_cmp);
    let med = sorted.get(sorted.len() / 2).copied().unwrap_or(0.0);
    let keep: Vec<Pt> = p
        .iter()
        .zip(&res)
        .filter(|(_, r)| **r <= med * 3.0 + 0.5)
        .map(|(q, _)| *q)
        .collect();
    if keep.len() < 4 {
        return (l, res.iter().map(|r| r * r).sum());
    }
    let (l, res) = once(&keep);
    (
        l,
        res.iter().map(|r| r * r).sum::<f32>() / keep.len() as f32 * p.len() as f32,
    )
}

fn cross(a: (Pt, Pt), b: (Pt, Pt)) -> Option<Pt> {
    let ((p, d), (q, e)) = (a, b);
    let den = d[0] * e[1] - d[1] * e[0];
    if den.abs() < 1e-6 {
        return None;
    }
    let t = ((q[0] - p[0]) * e[1] - (q[1] - p[1]) * e[0]) / den;
    Some([p[0] + d[0] * t, p[1] + d[1] * t])
}

/// 把单位正方形的四角映射到 `q` 四点的单应矩阵（行优先 3×3，最后一项为 1）。
fn square_to(q: [Pt; 4]) -> [f64; 9] {
    let [(x0, y0), (x1, y1), (x2, y2), (x3, y3)] = q.map(|p| (p[0] as f64, p[1] as f64));
    let (dx1, dx2, dx3) = (x1 - x2, x3 - x2, x0 - x1 + x2 - x3);
    let (dy1, dy2, dy3) = (y1 - y2, y3 - y2, y0 - y1 + y2 - y3);
    let den = dx1 * dy2 - dx2 * dy1;
    let (g, h) = if den.abs() < 1e-12 {
        (0.0, 0.0)
    } else {
        ((dx3 * dy2 - dx2 * dy3) / den, (dx1 * dy3 - dx3 * dy1) / den)
    };
    // (0,0)→q0, (1,0)→q1, (1,1)→q2, (0,1)→q3
    [
        x1 - x0 + g * x1,
        x3 - x0 + h * x3,
        x0,
        y1 - y0 + g * y1,
        y3 - y0 + h * y3,
        y0,
        g,
        h,
        1.0,
    ]
}

/// 拉正后的图。
pub struct Flat {
    pub rgba: Vec<u8>,
    pub w: u32,
    pub h: u32,
    /// 每毫米多少像素。
    pub ppm: f32,
    /// 纸张宽高（毫米），已按四边形的方向摆好横竖。
    pub size_mm: [f32; 2],
}

/// 四个角按顺序连起来是不是凸四边形（四个拐角往同一边拐）。手动拖角时拖成凹的、
/// 或者两个角拖过了头连线交叉，这样的四边形拉不正，硬拉出来是一团乱的图。
pub fn is_convex(q: &[Pt; 4]) -> bool {
    if q.iter().flatten().any(|v| !v.is_finite()) {
        return false;
    }
    let turn = |i: usize| {
        let (a, b, c) = (q[i], q[(i + 1) % 4], q[(i + 2) % 4]);
        (b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0])
    };
    let t = [turn(0), turn(1), turn(2), turn(3)];
    // 三个角在一条线上（拐角为 0）也不行，那是个三角形
    let scale = area(q).max(1e-6);
    t.iter().all(|&v| v > scale * 1e-6) || t.iter().all(|&v| v < -scale * 1e-6)
}

/// 四个角按顺序走一圈是不是顺时针（照片坐标 y 向下，看上去顺时针）。找纸给的、界面上标的
/// 都是「1 左上，顺时针」。
fn is_clockwise(q: &[Pt; 4]) -> bool {
    let mut s = 0.0;
    for i in 0..4 {
        let (a, b) = (q[i], q[(i + 1) % 4]);
        s += a[0] * b[1] - b[0] * a[1];
    }
    s > 0.0
}

/// 把角排成顺时针：逆时针摆的（2、4 号角对调了，或者左右、上下整个对调了）是镜像，
/// 照着拉出来的图是反的——照片不可能把纸拍成镜像，所以一定是摆错了。1 号角不动，
/// 其余倒过来（1、4、3、2），纸的左上角还是用户放 1 号角的地方。
fn clockwise(q: [Pt; 4]) -> [Pt; 4] {
    if is_clockwise(&q) {
        q
    } else {
        [q[0], q[3], q[2], q[1]]
    }
}

/// 先检查四个角能不能拉正，不行就返回给用户看的提示；能拉就同 [`flatten`]。
/// 逆时针摆的四个角（镜像）自动改成顺时针再拉，见 [`flatten`]。
pub fn try_flatten(
    rgba: &[u8],
    w: usize,
    h: usize,
    paper: &Paper,
    short_mm: f32,
    long_mm: f32,
    max_px: u32,
) -> Result<Flat, String> {
    let lens = Lens::new(w, h, paper.k1);
    if !is_convex(&paper.corners) || !is_convex(&paper.corners.map(|p| lens.undistort(p))) {
        return Err("四个角没围成一个正常的四边形（有边交叉或者凹进去了），请把四个角分别拖到纸的四个角上再试。".into());
    }
    Ok(flatten(rgba, w, h, paper, short_mm, long_mm, max_px))
}

/// 按纸张大小（短边、长边，毫米）拉正。纸的横竖按四边形自动判断。
/// 四个角应是「1 左上，顺时针」；摆成逆时针（镜像）的自动按 1 号角不动排回顺时针。
/// 透明的地方当白纸（叠到白底上）。
/// 四边形不凸时结果没有意义（不会崩），要给用户提示请用 [`try_flatten`]。
pub fn flatten(
    rgba: &[u8],
    w: usize,
    h: usize,
    paper: &Paper,
    short_mm: f32,
    long_mm: f32,
    max_px: u32,
) -> Flat {
    let lens = Lens::new(w, h, paper.k1);
    // 角摆成逆时针时照着拉出来是镜像的图，先排回顺时针
    let q = clockwise(paper.corners.map(|p| lens.undistort(p)));
    let side = |a: Pt, b: Pt| (b[0] - a[0]).hypot(b[1] - a[1]);
    let (top, left) = (
        (side(q[0], q[1]) + side(q[3], q[2])) / 2.0,
        (side(q[0], q[3]) + side(q[1], q[2])) / 2.0,
    );
    let size_mm = if top > left {
        [long_mm, short_mm]
    } else {
        [short_mm, long_mm]
    };
    // 照片上纸有多少像素就用多少，但不超过 max_px
    let ppm = ((top / size_mm[0]).max(left / size_mm[1]).clamp(2.0, 16.0))
        .min(max_px as f32 / size_mm[0].max(size_mm[1]));
    let (ow, oh) = (
        (size_mm[0] * ppm).round().max(1.0) as u32,
        (size_mm[1] * ppm).round().max(1.0) as u32,
    );
    let m = square_to(q);
    let mut out = vec![255u8; (ow * oh * 4) as usize];
    for y in 0..oh {
        let v = (y as f64 + 0.5) / oh as f64;
        for x in 0..ow {
            let u = (x as f64 + 0.5) / ow as f64;
            let z = m[6] * u + m[7] * v + m[8];
            // 分母过零（四边形不凸时会出现）这一点映射到无穷远或者翻到背面，不取；
            // 算出 NaN 时下面的比较全是假，会去取 (0,0) 那个像素，也要挡掉
            if z <= 1e-9 {
                continue;
            }
            let p = [
                ((m[0] * u + m[1] * v + m[2]) / z) as f32,
                ((m[3] * u + m[4] * v + m[5]) / z) as f32,
            ];
            let s = lens.distort(p);
            let (sx, sy) = (s[0] - 0.5, s[1] - 0.5);
            if !sx.is_finite() || !sy.is_finite() {
                continue;
            }
            if sx < 0.0 || sy < 0.0 || sx >= (w - 1) as f32 || sy >= (h - 1) as f32 {
                continue;
            }
            let (x0, y0) = (sx as usize, sy as usize);
            let (tx, ty) = (sx - x0 as f32, sy - y0 as f32);
            let o = ((y * ow + x) * 4) as usize;
            for ch in 0..3 {
                // 先叠到白底上再插值：以前只插 RGB、不看透明度，透明 PNG 的背景（RGB 多是 0）拉出来成了黑的
                let px = |xx: usize, yy: usize| on_white(&rgba[(yy * w + xx) * 4..(yy * w + xx) * 4 + 4], ch);
                let a = px(x0, y0) * (1.0 - tx) + px(x0 + 1, y0) * tx;
                let b = px(x0, y0 + 1) * (1.0 - tx) + px(x0 + 1, y0 + 1) * tx;
                out[o + ch] = (a * (1.0 - ty) + b * ty).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    Flat {
        rgba: out,
        w: ow,
        h: oh,
        ppm,
        size_mm,
    }
}

/// 一个 RGBA 像素的第 `ch` 个颜色叠到白底上的值。
fn on_white(p: &[u8], ch: usize) -> f32 {
    let a = p[3] as f32 / 255.0;
    p[ch] as f32 * a + 255.0 * (1.0 - a)
}

/// 灰度（给找纸用）。透明的地方当白底：以前不看透明度，透明背景（RGB 多是 0）算成黑的。
pub fn gray_of(rgba: &[u8]) -> Vec<u8> {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .map(|p| {
            let g = (p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114) / 1000;
            // 叠白底：g·a + 255·(255 − a)，再除 255（四舍五入）；不透明时就是 g，和原来一样
            let a = p[3] as u32;
            ((g * a + 255 * (255 - a) + 127) / 255) as u8
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 斜着拍的 A4：纸上每 30 毫米一个黑点，可选桶形畸变。
    fn photo(w: usize, h: usize, q: [Pt; 4], k1: f32) -> (Vec<u8>, Vec<[f32; 2]>) {
        let lens = Lens::new(w, h, k1);
        // 纸（毫米，单位正方形放大）→ 照片
        let m = square_to(q);
        // 反过来：照片 → 单位正方形，用伴随矩阵求逆
        let inv = {
            let [a, b, c, d, e, f, g, hh, i] = m;
            [
                e * i - f * hh,
                c * hh - b * i,
                b * f - c * e,
                f * g - d * i,
                a * i - c * g,
                c * d - a * f,
                d * hh - e * g,
                b * g - a * hh,
                a * e - b * d,
            ]
        };
        let dots: Vec<[f32; 2]> = (1..7)
            .flat_map(|i| (1..10).map(move |j| [i as f32 * 30.0, j as f32 * 30.0]))
            .collect();
        let mut rgba = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let mut acc = 0.0;
                for sy in 0..2 {
                    for sx in 0..2 {
                        let pd = [
                            x as f32 + 0.25 + sx as f32 * 0.5,
                            y as f32 + 0.25 + sy as f32 * 0.5,
                        ];
                        let p = lens.undistort(pd);
                        let (px, py) = (p[0] as f64, p[1] as f64);
                        let z = inv[6] * px + inv[7] * py + inv[8];
                        let (u, v) = (
                            (inv[0] * px + inv[1] * py + inv[2]) / z,
                            (inv[3] * px + inv[4] * py + inv[5]) / z,
                        );
                        let (mx, my) = (u as f32 * 210.0, v as f32 * 297.0);
                        let on = (0.0..1.0).contains(&u) && (0.0..1.0).contains(&v);
                        let dot = dots.iter().any(|d| (d[0] - mx).hypot(d[1] - my) < 2.0);
                        acc += if !on {
                            60.0 + x as f32 * 0.02
                        } else if dot {
                            20.0
                        } else {
                            232.0
                        };
                    }
                }
                let g = (acc / 4.0) as u8;
                rgba[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&[g, g, g, 255]);
            }
        }
        (rgba, dots)
    }

    /// 拉正后找黑点中心，和真实位置比，返回最大误差（毫米）。
    fn worst(f: &Flat, dots: &[[f32; 2]]) -> f32 {
        let (w, h) = (f.w as usize, f.h as usize);
        let g = gray_of(&f.rgba);
        let mask: Vec<bool> = g.iter().map(|&v| v < 120).collect();
        let mut seen = vec![false; w * h];
        let mut worst = 0.0f32;
        let mut found = 0;
        for s in 0..w * h {
            if seen[s] || !mask[s] {
                continue;
            }
            let mut stack = vec![s];
            seen[s] = true;
            let (mut sx, mut sy, mut n) = (0.0, 0.0, 0.0);
            while let Some(i) = stack.pop() {
                let (x, y) = (i % w, i / w);
                sx += x as f32 + 0.5;
                sy += y as f32 + 0.5;
                n += 1.0;
                for j in [i.wrapping_sub(1), i + 1, i.wrapping_sub(w), i + w] {
                    if j < w * h && !seen[j] && mask[j] && (j % w).abs_diff(x) <= 1 {
                        seen[j] = true;
                        stack.push(j);
                    }
                }
            }
            let c = [sx / n / f.ppm, sy / n / f.ppm];
            let d = dots
                .iter()
                .map(|d| (d[0] - c[0]).hypot(d[1] - c[1]))
                .fold(f32::MAX, f32::min);
            if d < 10.0 {
                worst = worst.max(d);
                found += 1;
            }
        }
        assert!(found >= dots.len() - 2, "只找到 {found} 个点");
        worst
    }

    // 大约倾斜 30° 拍、还转了一点的 A4
    const Q: [Pt; 4] = [
        [430.0, 120.0],
        [905.0, 150.0],
        [1050.0, 830.0],
        [250.0, 790.0],
    ];

    #[test]
    fn tilted_a4_flattens_within_one_mm() {
        let (w, h) = (1200, 900);
        let (rgba, dots) = photo(w, h, Q, 0.0);
        let p = find_paper(&gray_of(&rgba), w, h).expect("要找到纸");
        for (a, b) in p.corners.iter().zip(Q) {
            assert!(
                (a[0] - b[0]).hypot(a[1] - b[1]) < 2.0,
                "角点 {a:?} 应在 {b:?}"
            );
        }
        let f = flatten(&rgba, w, h, &p, 210.0, 297.0, 3000);
        assert_eq!(f.size_mm, [210.0, 297.0]);
        let e = worst(&f, &dots);
        eprintln!("斜拍 A4 拉正后最大误差 {e:.3} mm");
        assert!(e <= 1.0, "最大误差 {e:.2} mm");
    }

    #[test]
    fn barrel_distortion_is_found_and_removed() {
        let (w, h) = (1200, 900);
        let (rgba, dots) = photo(w, h, Q, -0.06);
        let p = find_paper(&gray_of(&rgba), w, h).expect("要找到纸");
        assert!((p.k1 + 0.06).abs() < 0.02, "畸变系数 {}", p.k1);
        let f = flatten(&rgba, w, h, &p, 210.0, 297.0, 3000);
        let e = worst(&f, &dots);
        assert!(e <= 1.0, "最大误差 {e:.2} mm");
        // 不校正畸变误差明显更大
        let f0 = flatten(&rgba, w, h, &Paper { k1: 0.0, ..p }, 210.0, 297.0, 3000);
        let e0 = worst(&f0, &dots);
        eprintln!(
            "桶形畸变：估出 k1={:.3}，校正后最大误差 {e:.3} mm，不校正 {e0:.3} mm",
            p.k1
        );
        assert!(e0 > e);
    }

    #[test]
    fn landscape_paper_and_nothing_to_find() {
        // 横放：上边比左边长
        let q = [
            [150.0, 200.0],
            [1050.0, 180.0],
            [1080.0, 760.0],
            [120.0, 740.0],
        ];
        let (rgba, _) = photo(1200, 900, q, 0.0);
        let p = find_paper(&gray_of(&rgba), 1200, 900).unwrap();
        let f = flatten(&rgba, 1200, 900, &p, 210.0, 297.0, 1200);
        assert_eq!(f.size_mm, [297.0, 210.0]);
        assert!(f.w <= 1200);
        assert!(find_paper(&vec![128u8; 400 * 300], 400, 300).is_none());
    }

    #[test]
    fn crossed_or_concave_corners_are_refused() {
        assert!(is_convex(&Q));
        // 逆时针摆的凸四边形也算
        assert!(is_convex(&[Q[0], Q[3], Q[2], Q[1]]));
        // 两个角拖过头，连线交叉（蝴蝶结）
        let cross = [Q[0], Q[2], Q[1], Q[3]];
        // 一个角拖进了里面（凹的）
        let dart = [Q[0], Q[1], [600.0, 300.0], Q[3]];
        // 三点一线
        let flat = [[0.0, 0.0], [50.0, 0.0], [100.0, 0.0], [0.0, 100.0]];
        let nan = [Q[0], Q[1], [f32::NAN, 1.0], Q[3]];
        let (w, h) = (400, 300);
        let mut rgba = vec![255u8; w * h * 4];
        // 左上角涂黑：坏点取到 (0,0) 就会画出黑点
        rgba[..4].copy_from_slice(&[0, 0, 0, 255]);
        for q in [cross, dart, flat, nan] {
            assert!(!is_convex(&q), "{q:?}");
            let p = Paper { corners: q.map(|c| [c[0] / 3.0, c[1] / 3.0]), k1: 0.0 };
            assert!(try_flatten(&rgba, w, h, &p, 210.0, 297.0, 400).is_err());
        }
        // 不凸时硬拉也不能崩，NaN 的点不能去取 (0,0)
        let p = Paper { corners: nan.map(|c| [c[0] / 3.0, c[1] / 3.0]), k1: 0.0 };
        let f = flatten(&rgba, w, h, &p, 210.0, 297.0, 400);
        assert!(f.rgba.as_chunks::<4>().0.iter().all(|c| c[0] == 255), "NaN 不能取到左上角的黑点");
        let p = Paper { corners: cross.map(|c| [c[0] / 3.0, c[1] / 3.0]), k1: 0.0 };
        let _ = flatten(&rgba, w, h, &p, 210.0, 297.0, 400);
        let p = Paper { corners: Q.map(|c| [c[0] / 3.0, c[1] / 3.0]), k1: 0.0 };
        assert!(try_flatten(&rgba, w, h, &p, 210.0, 297.0, 400).is_ok());
    }

    #[test]
    fn transparent_background_flattens_to_white() {
        // 透明 PNG：背景全透明（RGB 是 0），中间一块不透明的黑。以前只插 RGB，背景拉出来是黑的
        let (w, h) = (200, 150);
        let mut rgba = vec![0u8; w * h * 4];
        for y in 60..90 {
            for x in 80..120 {
                rgba[(y * w + x) * 4 + 3] = 255;
            }
        }
        let g = gray_of(&rgba);
        assert_eq!(g[0], 255, "找纸用的灰度：透明当白");
        assert_eq!(g[75 * w + 100], 0);
        let p = Paper { corners: [[10.0, 10.0], [190.0, 10.0], [190.0, 140.0], [10.0, 140.0]], k1: 0.0 };
        let f = try_flatten(&rgba, w, h, &p, 210.0, 297.0, 600).unwrap();
        let px = |x: u32, y: u32| f.rgba[((y * f.w + x) * 4) as usize];
        assert_eq!(px(2, 2), 255, "透明背景拉正后是白的");
        assert!(px(f.w / 2, f.h / 2) < 30, "不透明的黑块还是黑的");
        // 半透明的黑叠白底是灰
        let half = [0u8, 0, 0, 128];
        assert_eq!(gray_of(&half), vec![127]);
    }

    #[test]
    fn mirrored_corner_order_is_put_back() {
        // 四个角按逆时针摆（2、4 号对调）：照着拉出来是镜像。1 号角不动、其余倒过来，和顺时针摆的一样
        let (w, h) = (400, 300);
        let rgba: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                let (x, y) = (i % w, i / w);
                let v = ((x * 3 + y * 7) % 256) as u8;
                [v, 255 - v, (x % 256) as u8, 255]
            })
            .collect();
        let q = Q.map(|c| [c[0] / 3.0, c[1] / 3.0]);
        let cw = Paper { corners: q, k1: 0.0 };
        let mirrored = Paper { corners: [q[0], q[3], q[2], q[1]], k1: 0.0 };
        let a = try_flatten(&rgba, w, h, &cw, 210.0, 297.0, 400).unwrap();
        let b = try_flatten(&rgba, w, h, &mirrored, 210.0, 297.0, 400).unwrap();
        assert_eq!((a.w, a.h, a.size_mm), (b.w, b.h, b.size_mm));
        assert!(a.rgba == b.rgba, "逆时针摆的四个角要排回顺时针，拉出来不能是镜像");
        // 左右整个对调（1↔2、3↔4）也是镜像，同样排回顺时针
        let swapped = Paper { corners: [q[1], q[0], q[3], q[2]], k1: 0.0 };
        assert!(try_flatten(&rgba, w, h, &swapped, 210.0, 297.0, 400).is_ok());
    }
}
