//! Ramer-Douglas-Peucker 折线简化实现：
//!
//! - 首尾连线，找最远点，距离严格 `> eps` 时保留并向两侧递归；
//! - 点到无限长直线距离按 `f32` 斜截式计算：`k = (y2-y1)/(x2-x1)`，`b = y1 - k*x1`，
//!   `d = |k*px - py + b| / sqrt(k*k + 1)`；
//! - `x1 == x2`（竖线，含首尾重合闭合折线）时取 `d = |px - x1|`；
//! - 最远点取首个严格大于 `eps` 的索引，少于 3 个点原样返回。

fn dist(ax: f32, ay: f32, bx: f32, by: f32, px: f32, py: f32) -> f32 {
    if ax == bx {
        return (px - ax).abs();
    }
    let k = (by - ay) / (bx - ax);
    let b = ay - k * ax;
    let num = (k * px - py + b).abs();
    let den = (k * k + 1.0).sqrt();
    if num.is_finite() && den.is_finite() && den > 0.0 {
        return num / den;
    }
    // 近竖直线段在 f32 下 k*k 溢出为 +Inf 时回退至 f64 计算点到直线距离
    let (dx, dy) = (bx as f64 - ax as f64, by as f64 - ay as f64);
    let len = dx.hypot(dy);
    if !len.is_finite() || len == 0.0 {
        0.0
    } else {
        ((dy * (px as f64 - ax as f64) - dx * (py as f64 - ay as f64)).abs() / len) as f32
    }
}

/// `pts` 是 `x0 y0 x1 y1 ...`，返回简化后的点（同样格式）。
pub fn rdp(pts: &[f32], eps: f32) -> Vec<f32> {
    let n = pts.len() / 2;
    if n < 3 || !eps.is_finite() || eps < 0.0 {
        return pts[..n * 2].to_vec();
    }
    let mut keep = vec![false; n];
    keep[0] = true;
    keep[n - 1] = true;
    let mut stack = vec![(0usize, n - 1)];
    while let Some((s, e)) = stack.pop() {
        if e <= s + 1 {
            continue;
        }
        let (ax, ay, bx, by) = (pts[2 * s], pts[2 * s + 1], pts[2 * e], pts[2 * e + 1]);
        let mut best = 0.0f32;
        let mut idx = s;
        for i in s + 1..e {
            let d = dist(ax, ay, bx, by, pts[2 * i], pts[2 * i + 1]);
            if d > best {
                best = d;
                idx = i;
            }
        }
        if best > eps && idx > s {
            keep[idx] = true;
            stack.push((s, idx));
            stack.push((idx, e));
        }
    }
    (0..n)
        .filter(|&i| keep[i])
        .flat_map(|i| [pts[2 * i], pts[2 * i + 1]])
        .collect()
}
