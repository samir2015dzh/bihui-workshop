//! 基本二维几何图元（矩形、圆角矩形、椭圆）的路径构建与三次贝塞尔曲线自适应展平。

/// 四分之一圆弧三次贝塞尔控制点比例系数：`4/3 * (sqrt(2) - 1)`。
const QUARTER_CIRCLE_KAPPA: f64 = 0.552_284_749_830_793_6;

/// 最大递归细分深度（与曲线展平精度上限配合，防止极端输入死循环）。
const MAX_SUBDIV_DEPTH: u32 = 10;

/// 双精度二维路径段。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Seg {
    Move(f64, f64),
    Line(f64, f64),
    Cubic(f64, f64, f64, f64, f64, f64),
    Close,
}

/// 生成轴对齐矩形轮廓（从左上角顺时针闭合）。
pub fn rect(x: f64, y: f64, w: f64, h: f64) -> Vec<Seg> {
    if w < 0.0 || h < 0.0 {
        return Vec::new();
    }
    vec![
        Seg::Move(x, y),
        Seg::Line(x + w, y),
        Seg::Line(x + w, y + h),
        Seg::Line(x, y + h),
        Seg::Line(x, y),
        Seg::Close,
    ]
}

/// 生成圆角矩形轮廓（`arc_w`、`arc_h` 为圆角完整直径，四个圆角用四分之一椭圆三次贝塞尔曲线逼近）。
pub fn round_rect(x: f64, y: f64, w: f64, h: f64, arc_w: f64, arc_h: f64) -> Vec<Seg> {
    if w < 0.0 || h < 0.0 {
        return Vec::new();
    }
    let rx = (arc_w.abs() * 0.5).min(w * 0.5);
    let ry = (arc_h.abs() * 0.5).min(h * 0.5);
    let kx = rx * QUARTER_CIRCLE_KAPPA;
    let ky = ry * QUARTER_CIRCLE_KAPPA;

    let x0 = x;
    let x1 = x + w;
    let y0 = y;
    let y1 = y + h;

    vec![
        Seg::Move(x0, y0 + ry),
        // 左侧竖边 → 左下圆角
        Seg::Line(x0, y1 - ry),
        Seg::Cubic(x0, y1 - ry + ky, x0 + rx - kx, y1, x0 + rx, y1),
        // 底边 → 右下圆角
        Seg::Line(x1 - rx, y1),
        Seg::Cubic(x1 - rx + kx, y1, x1, y1 - ry + ky, x1, y1 - ry),
        // 右侧竖边 → 右上圆角
        Seg::Line(x1, y0 + ry),
        Seg::Cubic(x1, y0 + ry - ky, x1 - rx + kx, y0, x1 - rx, y0),
        // 顶边 → 左上圆角
        Seg::Line(x0 + rx, y0),
        Seg::Cubic(x0 + rx - kx, y0, x0, y0 + ry - ky, x0, y0 + ry),
        Seg::Close,
    ]
}

/// 生成轴对齐椭圆轮廓（由右侧顶点出发，用四段三次贝塞尔曲线闭合）。
pub fn ellipse(x: f64, y: f64, w: f64, h: f64) -> Vec<Seg> {
    if w < 0.0 || h < 0.0 {
        return Vec::new();
    }
    let rx = w * 0.5;
    let ry = h * 0.5;
    let cx = x + rx;
    let cy = y + ry;
    let kx = rx * QUARTER_CIRCLE_KAPPA;
    let ky = ry * QUARTER_CIRCLE_KAPPA;

    vec![
        Seg::Move(cx + rx, cy),
        Seg::Cubic(cx + rx, cy + ky, cx + kx, cy + ry, cx, cy + ry),
        Seg::Cubic(cx - kx, cy + ry, cx - rx, cy + ky, cx - rx, cy),
        Seg::Cubic(cx - rx, cy - ky, cx - kx, cy - ry, cx, cy - ry),
        Seg::Cubic(cx + kx, cy - ry, cx + rx, cy - ky, cx + rx, cy),
        Seg::Close,
    ]
}

/// 计算点 `(px, py)` 到有限线段 `(ax, ay)-(bx, by)` 的最短距离平方。
fn point_to_segment_dist_sq(ax: f64, ay: f64, bx: f64, by: f64, px: f64, py: f64) -> f64 {
    let dx = bx - ax;
    let dy = by - ay;
    let seg_len_sq = dx * dx + dy * dy;
    let t = if seg_len_sq > 0.0 {
        (((px - ax) * dx + (py - ay) * dy) / seg_len_sq).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let qx = ax + t * dx;
    let qy = ay + t * dy;
    let ex = px - qx;
    let ey = py - qy;
    ex * ex + ey * ey
}

type CubicPts = [(f64, f64); 4];

/// 三次贝塞尔曲线两点控制多边形相对弦 `(p0, p3)` 的最大偏差平方。
fn cubic_flatness_sq(p: &CubicPts) -> f64 {
    let d1 = point_to_segment_dist_sq(p[0].0, p[0].1, p[3].0, p[3].1, p[1].0, p[1].1);
    let d2 = point_to_segment_dist_sq(p[0].0, p[0].1, p[3].0, p[3].1, p[2].0, p[2].1);
    d1.max(d2)
}

/// 用 De Casteljau 中点算法将三次贝塞尔曲线一分为二。
fn split_cubic_midpoint(p: &CubicPts) -> (CubicPts, CubicPts) {
    let mid = |a: (f64, f64), b: (f64, f64)| ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5);
    let p01 = mid(p[0], p[1]);
    let p12 = mid(p[1], p[2]);
    let p23 = mid(p[2], p[3]);
    let p012 = mid(p01, p12);
    let p123 = mid(p12, p23);
    let p0123 = mid(p012, p123);
    ([p[0], p01, p012, p0123], [p0123, p123, p23, p[3]])
}

fn flatten_cubic_rec(
    pts: CubicPts,
    depth: u32,
    tol_sq: f64,
    out: &mut Vec<(f64, f64)>,
) {
    if depth < MAX_SUBDIV_DEPTH && cubic_flatness_sq(&pts) >= tol_sq {
        let (left, right) = split_cubic_midpoint(&pts);
        flatten_cubic_rec(left, depth + 1, tol_sq, out);
        flatten_cubic_rec(right, depth + 1, tol_sq, out);
    } else {
        out.push(pts[3]);
    }
}

/// 将路径段序列按给定容差 `flatness` 展平为折线顶点序列。
pub fn flatten(segs: &[Seg], flatness: f64) -> Vec<(f64, f64)> {
    let tol_sq = flatness * flatness;
    let mut out = Vec::new();
    let mut cur = (0.0, 0.0);
    for &seg in segs {
        match seg {
            Seg::Move(x, y) | Seg::Line(x, y) => {
                out.push((x, y));
                cur = (x, y);
            }
            Seg::Cubic(x1, y1, x2, y2, x3, y3) => {
                flatten_cubic_rec([cur, (x1, y1), (x2, y2), (x3, y3)], 0, tol_sq, &mut out);
                cur = (x3, y3);
            }
            Seg::Close => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_has_five_points() {
        assert_eq!(flatten(&rect(1.0, 2.0, 3.0, 4.0), 0.3).len(), 5);
    }

    #[test]
    fn round_rect_bounds_match() {
        let pts = flatten(&round_rect(10.0, 20.0, 50.0, 30.0, 10.0, 10.0), 0.2);
        assert!(pts.len() > 8);
        let min_x = pts.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
        let max_x = pts.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
        let min_y = pts.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
        let max_y = pts.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
        assert!((min_x - 10.0).abs() < 1e-6);
        assert!((max_x - 60.0).abs() < 1e-6);
        assert!((min_y - 20.0).abs() < 1e-6);
        assert!((max_y - 50.0).abs() < 1e-6);
    }

    #[test]
    fn curve_ends_on_endpoint() {
        let pts = flatten(&ellipse(0.0, 0.0, 40.0, 20.0), 0.3);
        assert_eq!(pts.first(), Some(&(40.0, 10.0)));
        assert_eq!(pts.last(), Some(&(40.0, 10.0)));
        assert!(pts.len() > 8);
    }
}
