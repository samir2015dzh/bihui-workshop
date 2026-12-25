//! 路径上的几何操作，的 `c`（平移）、`d`（缩放）、`a(角度, cx, cy)`（绕点旋转）、`f()`（包围盒）、
//! `a(float)`（简化）。变换一律走同一条路：单位矩阵 `concatenate` 一个变换实例，再 `transform(float[])`，
//! 和 标准 一样走 `AffineTransform` 的分支（`bh_svg::affine` 是它的逐行移植）。

use bh_gcode::{Path, LINE, MOVE};
use bh_svg::affine::{to_radians, Affine};

fn apply(p: &mut Path, t: Affine) {
    let mut a = Affine::identity();
    a.concatenate(&t);
    a.transform_f32(&mut p.coords);
}

pub fn translate(p: &mut Path, dx: f32, dy: f32) {
    apply(p, Affine::translate_instance(dx as f64, dy as f64));
}

pub fn scale(p: &mut Path, sx: f32, sy: f32) {
    apply(p, Affine::scale_instance(sx as f64, sy as f64));
}

/// 绕 (cx, cy) 转若干度。
pub fn rotate_about(p: &mut Path, deg: f32, cx: f32, cy: f32) {
    apply(p, Affine::rotate_instance_about(to_radians(deg as f64), cx as f64, cy as f64));
}

/// `a`=minX、`b`=minY、`c`=maxX、`d`=maxY。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
}

impl Rect {
    pub const NAN: Rect = Rect { a: f32::NAN, b: f32::NAN, c: f32::NAN, d: f32::NAN };

    pub fn width(&self) -> f32 {
        self.c - self.a
    }

    pub fn height(&self) -> f32 {
        self.d - self.b
    }

    /// 的合并规则。
    fn union(&mut self, r: &Rect) {
        if self.a > r.a || self.a.is_nan() {
            self.a = r.a;
        }
        if self.c < r.c || self.c.is_nan() {
            self.c = r.c;
        }
        if self.b > r.b || self.b.is_nan() {
            self.b = r.b;
        }
        if self.d < r.d || self.d.is_nan() {
            self.d = r.d;
        }
    }
}

/// 逐点取最值，初值 NaN。
pub fn bounds(p: &Path) -> Rect {
    let mut q = Rect::NAN;
    for pt in p.coords.as_chunks::<2>().0 {
        let (x, y) = (pt[0], pt[1]);
        if q.a > x || q.a.is_nan() {
            q.a = x;
        }
        if q.c < x || q.c.is_nan() {
            q.c = x;
        }
        if q.b > y || q.b.is_nan() {
            q.b = y;
        }
        if q.d < y || q.d.is_nan() {
            q.d = y;
        }
    }
    q
}

pub fn bounds_all(list: &[Path]) -> Rect {
    let mut q = Rect::NAN;
    for p in list {
        q.union(&bounds(p));
    }
    q
}

/// 每一笔（移动点到下一个移动点之间）单独跑原生 RDP，拼回去；首点为移动，其余为画线。
pub fn simplify(p: &mut Path, eps: f32) {
    if !eps.is_finite() || eps <= 0.0 {
        return;
    }
    let mut coords = Vec::with_capacity(p.coords.len());
    let mut types = Vec::with_capacity(p.types.len());
    let mut seg: Vec<f32> = Vec::new();
    let n = p.types.len().min(p.coords.len() / 2);
    for i in 0..=n {
        if i == n || p.types[i] == MOVE {
            if !seg.is_empty() {
                let out = bh_svg::rdp::rdp(&seg, eps);
                let k = out.len() / 2;
                coords.extend_from_slice(&out);
                types.push(MOVE);
                types.extend(std::iter::repeat_n(LINE, k.saturating_sub(1)));
            }
            seg.clear();
            if i == n {
                break;
            }
        }
        seg.push(p.coords[2 * i]);
        seg.push(p.coords[2 * i + 1]);
    }
    if !p.joins.is_empty() {
        let at = |c: &[f32], i: usize| (c[2 * i].to_bits(), c[2 * i + 1].to_bits());
        let old: std::collections::HashSet<_> = p.joins.iter().map(|i| at(&p.coords, *i as usize)).collect();
        p.joins = (0..types.len()).filter(|i| types[*i] == LINE && old.contains(&at(&coords, *i))).map(|i| i as u32).collect();
    }
    p.coords = coords;
    p.types = types;
}
