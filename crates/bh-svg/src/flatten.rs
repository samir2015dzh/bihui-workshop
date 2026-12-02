//! 二次与三次贝塞尔曲线的自适应折线展平实现（De Casteljau 中点递归细分）。

use crate::font::Seg;

/// 展平后的双精度二维路径段。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FlatSeg {
    Move(f64, f64),
    Line(f64, f64),
    Close,
}

const MAX_DEPTH: u32 = 10;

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
    let ex = px - (ax + t * dx);
    let ey = py - (ay + t * dy);
    ex * ex + ey * ey
}

fn mid(a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5)
}

fn flatten_quad_rec(pts: [(f64, f64); 3], depth: u32, tol_sq: f64, out: &mut Vec<FlatSeg>) {
    let err_sq = point_to_segment_dist_sq(pts[0].0, pts[0].1, pts[2].0, pts[2].1, pts[1].0, pts[1].1);
    if depth < MAX_DEPTH && err_sq >= tol_sq {
        let p01 = mid(pts[0], pts[1]);
        let p12 = mid(pts[1], pts[2]);
        let p012 = mid(p01, p12);
        flatten_quad_rec([pts[0], p01, p012], depth + 1, tol_sq, out);
        flatten_quad_rec([p012, p12, pts[2]], depth + 1, tol_sq, out);
    } else {
        out.push(FlatSeg::Line(pts[2].0, pts[2].1));
    }
}

fn flatten_cubic_rec(pts: [(f64, f64); 4], depth: u32, tol_sq: f64, out: &mut Vec<FlatSeg>) {
    let d1 = point_to_segment_dist_sq(pts[0].0, pts[0].1, pts[3].0, pts[3].1, pts[1].0, pts[1].1);
    let d2 = point_to_segment_dist_sq(pts[0].0, pts[0].1, pts[3].0, pts[3].1, pts[2].0, pts[2].1);
    if depth < MAX_DEPTH && d1.max(d2) >= tol_sq {
        let p01 = mid(pts[0], pts[1]);
        let p12 = mid(pts[1], pts[2]);
        let p23 = mid(pts[2], pts[3]);
        let p012 = mid(p01, p12);
        let p123 = mid(p12, p23);
        let p0123 = mid(p012, p123);
        flatten_cubic_rec([pts[0], p01, p012, p0123], depth + 1, tol_sq, out);
        flatten_cubic_rec([p0123, p123, p23, pts[3]], depth + 1, tol_sq, out);
    } else {
        out.push(FlatSeg::Line(pts[3].0, pts[3].1));
    }
}

/// 将轮廓路径按容差 `flatness` 展平为仅含移动、直线与闭合的段列表（最多递归 10 层）。
pub fn flatten(segs: &[Seg], flatness: f64) -> Vec<FlatSeg> {
    let tol_sq = flatness * flatness;
    let mut out = Vec::new();
    let mut cur = (0.0f64, 0.0f64);
    let mut sub_start = (0.0f64, 0.0f64);
    for &s in segs {
        match s {
            Seg::Move(x, y) => {
                cur = (x as f64, y as f64);
                sub_start = cur;
                out.push(FlatSeg::Move(cur.0, cur.1));
            }
            Seg::Line(x, y) => {
                cur = (x as f64, y as f64);
                out.push(FlatSeg::Line(cur.0, cur.1));
            }
            Seg::Quad(ax, ay, x, y) => {
                let p = [cur, (ax as f64, ay as f64), (x as f64, y as f64)];
                cur = p[2];
                flatten_quad_rec(p, 0, tol_sq, &mut out);
            }
            Seg::Cubic(ax, ay, bx, by, x, y) => {
                let p = [cur, (ax as f64, ay as f64), (bx as f64, by as f64), (x as f64, y as f64)];
                cur = p[3];
                flatten_cubic_rec(p, 0, tol_sq, &mut out);
            }
            Seg::Close => {
                cur = sub_start;
                out.push(FlatSeg::Close);
            }
        }
    }
    out
}
