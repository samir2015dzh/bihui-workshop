//! 矢量折线路径对象（点列 + 点类型：0 抬笔移动、1 落笔画线）及固定步长曲线离散化。
//!
//! 离散化规则：
//! - 二次/三次贝塞尔曲线：参数 `t` 以步长 `0.005` 从 0 推进至 1；
//! - 圆与椭圆：角度以步长 `0.005` 弧度遍历 `0..=2π`，三角函数使用 16384 项查表；
//! - SVG 椭圆弧 `A`：按标准 SVG 弧线参数化拆分为不超过 90° 的三次贝塞尔段再离散化。

use crate::affine::{to_degrees, to_radians, Affine};
use std::sync::OnceLock;

/// 一条路径（可含多个子路径）。`xy` 是 `x0 y0 x1 y1 ...`，`kinds[i]` 是第 i 点的类型。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Path {
    pub xy: Vec<f32>,
    pub kinds: Vec<u8>,
}

pub const MOVE: u8 = 0;
pub const LINE: u8 = 1;

/// 16384 项正弦查表。
fn sin_table() -> &'static [f32; 16384] {
    static T: OnceLock<Box<[f32; 16384]>> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = Box::new([0f32; 16384]);
        // (float) (Math.PI * 2)
        let two_pi = (std::f64::consts::PI * 2.0) as f32;
        for (i, v) in t.iter_mut().enumerate() {
            let a = (i as f32 + 0.5f32) / 16384.0f32 * two_pi;
            *v = (a as f64).sin() as f32;
        }
        let deg = (std::f64::consts::PI / 180.0) as f32;
        let mut d = 0;
        while d < 360 {
            let idx = ((d as f32 * 45.511_112f32) as i32 & 16383) as usize;
            t[idx] = ((d as f32 * deg) as f64).sin() as f32;
            d += 90;
        }
        t
    })
}

/// 查表 sin。
pub fn lut_sin(r: f32) -> f32 {
    sin_table()[((r * 2607.5945f32) as i32 & 16383) as usize]
}

/// 查表 cos。
pub fn lut_cos(r: f32) -> f32 {
    sin_table()[(((r + (std::f64::consts::FRAC_PI_2 as f32)) * 2607.5945f32) as i32 & 16383) as usize]
}

/// `(float)Math.PI * 2`（float 乘法）
const TWO_PI_F: f32 = std::f64::consts::PI as f32 * 2.0;

/// 构建中的路径，带“当前点”。
#[derive(Clone, Debug, Default)]
pub struct Builder {
    pub path: Path,
    cx: f32,
    cy: f32,
    /// 最后一个“移到”点，闭合时画回这里。
    start: (f32, f32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingMoveTo;

impl Builder {
    pub fn new() -> Self {
        Self::default()
    }

    /// `a(float, float)`：抬笔移到。上一个也是移到就覆盖它。
    pub fn move_to(&mut self, x: f32, y: f32) {
        let p = &mut self.path;
        if p.kinds.last() == Some(&MOVE) {
            let n = p.xy.len();
            p.xy[n - 2] = x;
            p.xy[n - 1] = y;
        } else {
            p.kinds.push(MOVE);
            p.xy.push(x);
            p.xy.push(y);
        }
        self.start = (x, y);
        self.cx = x;
        self.cy = y;
    }

    /// `b(float, float)`：落笔画到。路径还没有任何点时 标准 抛异常。
    pub fn line_to(&mut self, x: f32, y: f32) -> Result<(), MissingMoveTo> {
        if self.path.kinds.is_empty() {
            return Err(MissingMoveTo);
        }
        self.path.kinds.push(LINE);
        self.path.xy.push(x);
        self.path.xy.push(y);
        self.cx = x;
        self.cy = y;
        Ok(())
    }

    /// `g()`：闭合——画回最后一个“移到”点。
    pub fn close(&mut self) -> Result<(), MissingMoveTo> {
        if self.path.is_empty() {
            return Ok(());
        }
        // 记着起点，不往回找：一条几万点的路径里连着很多个 `z` 会越来越慢
        self.line_to(self.start.0, self.start.1)
    }

    /// `a(f2..f7, step)`：三次贝塞尔，从当前点出发。
    #[allow(clippy::too_many_arguments)]
    pub fn cubic_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x3: f32, y3: f32, step: f32) -> Result<(), MissingMoveTo> {
        if !step.is_finite() || step <= 0.0 {
            return Ok(());
        }
        let (hx, hy) = (self.cx, self.cy);
        let mut t = 0.0f32;
        let (mut gx, mut gy) = (0.0f32, 0.0f32);
        let mut any = false;
        while t <= 1.0 {
            let u = 1.0 - t;
            let uu = u * u;
            let tt = t * t;
            let s0 = uu * u;
            let s1 = 3.0f32 * uu * t;
            let s2 = 3.0f32 * u * tt;
            let s3 = tt * t;
            gx = hx * s0;
            gy = hy * s0;
            gx += x1 * s1;
            gy += y1 * s1;
            gx += x2 * s2;
            gy += y2 * s2;
            gx += x3 * s3;
            gy += y3 * s3;
            self.line_to(gx, gy)?;
            any = true;
            t += step;
        }
        if any {
            self.cx = gx;
            self.cy = gy;
        }
        Ok(())
    }

    /// `b(f2..f5, step)`：二次贝塞尔。
    pub fn quad_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, step: f32) -> Result<(), MissingMoveTo> {
        if !step.is_finite() || step <= 0.0 {
            return Ok(());
        }
        let (hx, hy) = (self.cx, self.cy);
        let mut t = 0.0f32;
        while t <= 1.0 {
            let u = 1.0 - t;
            let s0 = u * u;
            let s1 = u * 2.0f32 * t;
            let s2 = t * t;
            let mut gx = hx * s0;
            let mut gy = hy * s0;
            gx += x1 * s1;
            gy += y1 * s1;
            gx += x2 * s2;
            gy += y2 * s2;
            self.line_to(gx, gy)?;
            t += step;
        }
        Ok(())
    }

    /// `a(rx, ry, rot, large, sweep, x, y, step)`：SVG 弧线，按 SVG 规范 F.6.5/F.6.6 换算圆心。
    ///
    /// 运算顺序和 float 精度照抄原实现，但修掉了原实现两处错：
    /// 半径不够（λ > 1）时本应等比放大半径的分支因为比较的是一个恒为 0 的变量而永远不走，
    /// 判别式小于 0 时也不截到 0——`sqrt` 得 NaN，整段弧退化成一条直线。
    #[allow(clippy::too_many_arguments)]
    pub fn arc_to(&mut self, rx: f32, ry: f32, rot: f32, large: bool, sweep: bool, x: f32, y: f32, step: f32) -> Result<(), MissingMoveTo> {
        if self.cx == x && self.cy == y {
            return Ok(());
        }
        if rx == 0.0 || ry == 0.0 {
            return self.line_to(x, y);
        }
        let mut f2 = rx.abs();
        let mut f3 = ry.abs();
        let ang = to_radians(rot as f64 % 360.0) as f32;
        let f11 = (ang as f64).cos() as f32;
        let f10 = (ang as f64).sin() as f32;
        let f12 = (self.cx - x) / 2.0;
        let f13 = (self.cy - y) / 2.0;
        let f14 = f11 * f12 + f10 * f13; // x1'
        let f12 = -f10 * f12 + f11 * f13; // y1'
        let x1p2 = f14 * f14;
        let y1p2 = f12 * f12;
        // F.6.6：λ = x1'²/rx² + y1'²/ry² > 1 说明半径连两端点都够不着，等比放大到正好够
        let lambda = x1p2 / (f2 * f2) + y1p2 / (f3 * f3);
        if lambda > 1.0 {
            let k = lambda.sqrt();
            f2 *= k;
            f3 *= k;
        }
        let mut rx2 = f2 * f2;
        let ry2 = f3 * f3;
        let mut f25: f32 = if large == sweep { -1.0 } else { 1.0 };
        rx2 = (rx2 * ry2 - rx2 * y1p2 - ry2 * x1p2) / (rx2 * y1p2 + ry2 * x1p2);
        // 舍入误差会让放大后（或正好半圆）的判别式略小于 0，截到 0：圆心落在弦中点
        if rx2.is_nan() || rx2 < 0.0 {
            rx2 = 0.0;
        }
        f25 = (f25 as f64 * (rx2 as f64).sqrt()) as f32;
        let cxp = f25 * (f2 * f12 / f3);
        f25 *= -(f3 * f14 / f2);
        let cyp = f25;
        let mut ccx = (self.cx + x) / 2.0;
        let mid_y = (self.cy + y) / 2.0;
        ccx += f11 * cxp - f10 * cyp;
        let ccy = mid_y + (f10 * cxp + f11 * cyp);
        let ux = (f14 - cxp) / f2;
        let uy = (f12 - cyp) / f3;
        let vx = (-f14 - cxp) / f2;
        let vy = (-f12 - cyp) / f3;
        let n = (ux * ux + uy * uy).sqrt();
        let sign: f32 = if uy < 0.0 { -1.0 } else { 1.0 };
        let theta1 = to_degrees(sign as f64 * ((ux / n) as f64).clamp(-1.0, 1.0).acos()) as f32;
        let n = ((ux * ux + uy * uy) * (vx * vx + vy * vy)).sqrt();
        let p = ux * vx + uy * vy;
        let sign: f32 = if ux * vy - uy * vx < 0.0 { -1.0 } else { 1.0 };
        // 正好半圆时舍入会让比值略小于 -1，`acos` 得 NaN，整段弧变成一条直线（原实现如此）：夹住
        let mut dtheta = to_degrees(sign as f64 * ((p / n) as f64).clamp(-1.0, 1.0).acos());
        if !sweep && dtheta > 0.0 {
            dtheta -= 360.0;
        } else if sweep && dtheta < 0.0 {
            dtheta += 360.0;
        }
        dtheta %= 360.0;
        let theta1 = theta1 % 360.0f32;
        let d3 = dtheta;
        let d4 = theta1 as f64;
        let segs = (d3.abs() / 90.0).ceil() as i32;
        let d4 = to_radians(d4);
        let d3 = to_radians(d3);
        let seg = (d3 / segs as f64) as f32;
        let k = 1.333_333_333_333_333_3 * ((seg as f64) / 2.0).sin() / (1.0 + ((seg as f64) / 2.0).cos());
        let mut arr: Vec<f32> = Vec::with_capacity((segs.max(0) as usize) * 6);
        for i in 0..segs.max(0) {
            let mut a = d4 + (i as f32 * seg) as f64;
            let c = a.cos();
            let s = a.sin();
            arr.push((c - k * s) as f32);
            arr.push((s + k * c) as f32);
            a += seg as f64;
            let c = a.cos();
            let s = a.sin();
            arr.push((c + k * s) as f32);
            arr.push((s - k * c) as f32);
            arr.push(c as f32);
            arr.push(s as f32);
        }
        if arr.is_empty() {
            self.line_to(x, y)?;
            self.cx = x;
            self.cy = y;
            return Ok(());
        }
        // a2.d(f2, f3); a2.a(f4); a2.b(f17, f10)：都是左乘
        let mut tr = Affine::scale_instance(f2 as f64, f3 as f64);
        let mut r = Affine::rotate_instance(to_radians(rot as f64));
        r.concatenate(&tr);
        tr = r;
        let mut t = Affine::translate_instance(ccx as f64, ccy as f64);
        t.concatenate(&tr);
        t.transform_f32(&mut arr);
        let n = arr.len();
        arr[n - 2] = x;
        arr[n - 1] = y;
        for c in arr.as_chunks::<6>().0 {
            self.cubic_to(c[0], c[1], c[2], c[3], c[4], c[5], step)?;
        }
        self.cx = x;
        self.cy = y;
        Ok(())
    }

    /// `a(cx, cy, rx, ry, step)`：圆、椭圆（查表 sin/cos）。
    pub fn ellipse(&mut self, cx: f32, cy: f32, rx: f32, ry: f32, step: f32) {
        if !step.is_finite() || step <= 0.0 {
            return;
        }
        let mut a = 0.0f32;
        while a <= TWO_PI_F {
            let x = cx + lut_cos(a) * rx;
            let y = cy + lut_sin(a) * ry;
            if a == 0.0 {
                self.move_to(x, y);
            } else {
                // a > 0 时一定已有点
                let _ = self.line_to(x, y);
            }
            if a != TWO_PI_F && a + step > TWO_PI_F {
                a = TWO_PI_F;
                continue;
            }
            a += step;
        }
    }

    /// `a(float[])`：折线、多边形。多边形连回第一个点；原实现连折线也闭合，会多写一笔。
    pub fn polyline(&mut self, pts: &[f32], closed: bool) {
        if pts.len() < 2 {
            return;
        }
        self.move_to(pts[0], pts[1]);
        let mut i = 2;
        while i + 1 < pts.len() {
            let _ = self.line_to(pts[i], pts[i + 1]);
            i += 2;
        }
        if closed {
            let _ = self.line_to(pts[0], pts[1]);
        }
    }

    /// `a(x, y, w, h)`：矩形。有圆角时按规范从上边左端起笔，顺时针走一圈。
    #[allow(clippy::too_many_arguments)]
    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, rx: f32, ry: f32, step: f32) {
        if rx > 0.0 && ry > 0.0 {
            let (r, b) = (x + w, y + h);
            self.move_to(x + rx, y);
            for (lx, ly, ax, ay) in [(r - rx, y, r, y + ry), (r, b - ry, r - rx, b), (x + rx, b, x, b - ry), (x, y + ry, x + rx, y)] {
                // 圆角占满整条边时中间没有直线
                if (lx, ly) != (self.cx, self.cy) {
                    let _ = self.line_to(lx, ly);
                }
                let _ = self.arc_to(rx, ry, 0.0, false, true, ax, ay, step);
            }
            return;
        }
        self.move_to(x, y);
        let _ = self.line_to(x + w, y);
        let _ = self.line_to(x + w, y + h);
        let _ = self.line_to(x, y + h);
        let _ = self.line_to(x, y);
    }
}

impl Path {
    pub fn len(&self) -> usize {
        self.kinds.len()
    }

    pub fn is_empty(&self) -> bool {
        self.kinds.is_empty()
    }

    /// `a(j.a)`：整条路径做仿射变换。
    pub fn transform(&mut self, a: &Affine) {
        a.transform_f32(&mut self.xy);
    }

    /// 每个点过一遍 `f`，原地改；连续几个「移到」只留最后一个（和 [`Builder::move_to`] 一样）。
    pub fn remap(&mut self, f: impl Fn(f32, f32) -> (f32, f32)) {
        let mut n = 0;
        for i in 0..self.kinds.len().min(self.xy.len() / 2) {
            let k = self.kinds[i];
            if k == MOVE && n > 0 && self.kinds[n - 1] == MOVE {
                n -= 1;
            }
            self.kinds[n] = k;
            (self.xy[2 * n], self.xy[2 * n + 1]) = f(self.xy[2 * i], self.xy[2 * i + 1]);
            n += 1;
        }
        self.kinds.truncate(n);
        self.xy.truncate(2 * n);
    }

    /// `d(sx, sy)`：缩放。
    pub fn scale(&mut self, sx: f32, sy: f32) {
        let mut a = Affine::identity();
        a.concatenate(&Affine::scale_instance(sx as f64, sy as f64));
        a.transform_f32(&mut self.xy);
    }

    /// `c(tx, ty)`：平移。
    pub fn translate(&mut self, tx: f32, ty: f32) {
        let mut a = Affine::identity();
        a.concatenate(&Affine::translate_instance(tx as f64, ty as f64));
        a.transform_f32(&mut self.xy);
    }

    /// `f()`：包围盒 `(minx, miny, maxx, maxy)`，空路径全是 NaN。
    pub fn bounds(&self) -> [f32; 4] {
        let mut q = [f32::NAN; 4];
        for p in self.xy.as_chunks::<2>().0 {
            let (x, y) = (p[0], p[1]);
            if q[0] > x || q[0].is_nan() {
                q[0] = x;
            }
            if q[2] < x || q[2].is_nan() {
                q[2] = x;
            }
            if q[1] > y || q[1].is_nan() {
                q[1] = y;
            }
            if q[3] < y || q[3].is_nan() {
                q[3] = y;
            }
        }
        q
    }

    /// `a(float eps)`：每个子路径分别用原生 RDP 简化。
    pub fn simplify(&mut self, eps: f32) {
        if !eps.is_finite() || eps <= 0.0 {
            return;
        }
        let mut xy = Vec::new();
        let mut kinds = Vec::new();
        let mut cur: Vec<f32> = Vec::new();
        let n = self.kinds.len().min(self.xy.len() / 2);
        let mut flush = |cur: &mut Vec<f32>| {
            if !cur.is_empty() {
                let r = crate::rdp::rdp(cur, eps);
                for i in 0..r.len() / 2 {
                    kinds.push(if i == 0 { MOVE } else { LINE });
                }
                xy.extend_from_slice(&r);
            }
            cur.clear();
        };
        for i in 0..=n {
            if i == n || self.kinds[i] == MOVE {
                flush(&mut cur);
                if i == n {
                    break;
                }
            }
            cur.push(self.xy[2 * i]);
            cur.push(self.xy[2 * i + 1]);
        }
        self.xy = xy;
        self.kinds = kinds;
    }
}

/// 所有路径的包围盒。
pub fn bounds_of(paths: &[Path]) -> [f32; 4] {
    let mut q = [f32::NAN; 4];
    for p in paths {
        let b = p.bounds();
        if q[0] > b[0] || q[0].is_nan() {
            q[0] = b[0];
        }
        if q[2] < b[2] || q[2].is_nan() {
            q[2] = b[2];
        }
        if q[1] > b[1] || q[1].is_nan() {
            q[1] = b[1];
        }
        if q[3] < b[3] || q[3].is_nan() {
            q[3] = b[3];
        }
    }
    q
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lut_basics() {
        assert_eq!(lut_sin(0.0), 0.0);
        assert_eq!(lut_cos(0.0), 1.0);
    }

    fn max_dist_from_chord(p: &Path) -> f32 {
        // 弦是 (0,0)-(10,0)：离 x 轴最远的点
        p.xy.chunks(2).map(|c| c[1].abs()).fold(0.0, f32::max)
    }

    #[test]
    fn arc_radius_too_small_is_scaled_up_not_flattened() {
        // 半弦长 5，半径 4：按规范放大到 5，得到一个半圆（最远离弦 5），不能退化成直线
        let mut b = Builder::new();
        b.move_to(0.0, 0.0);
        b.arc_to(4.0, 4.0, 0.0, false, true, 10.0, 0.0, 0.005).unwrap();
        assert!(b.path.xy.len() > 8, "应该是曲线，得到 {} 个点", b.path.xy.len() / 2);
        let d = max_dist_from_chord(&b.path);
        assert!((d - 5.0).abs() < 0.05, "半圆高度应约为 5，得到 {d}");
        assert!(b.path.xy.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn arc_exact_semicircle_and_negative_radius() {
        // 半径正好等于半弦长：判别式可能因舍入略小于 0，要截到 0
        let mut b = Builder::new();
        b.move_to(0.0, 0.0);
        b.arc_to(5.0, 5.0, 0.0, false, true, 10.0, 0.0, 0.005).unwrap();
        assert!((max_dist_from_chord(&b.path) - 5.0).abs() < 0.05);
        // 负半径取绝对值，结果和正半径一样
        let mut n = Builder::new();
        n.move_to(0.0, 0.0);
        n.arc_to(-5.0, -5.0, 0.0, false, true, 10.0, 0.0, 0.005).unwrap();
        assert_eq!(n.path.xy, b.path.xy);
    }
}
