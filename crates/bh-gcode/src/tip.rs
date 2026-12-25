//! 笔锋：写字时边走边升降笔尖，让一笔的开头、中间、结尾轻重快慢不同。
//!
//! 一笔按弧长分成起笔、行笔、收笔三段。起笔从自己的轻重过渡到行笔，收笔从行笔过渡到自己的轻重，中间不变。
//!
//! 字库里的笔画是稀疏的折线（真迹字库平均零点几毫米一个点），照着走每个点都是一个折角，机器到那里要减速再加速，
//! 写出来一顿一顿的，看着发抖。所以先顺成曲线（[`smooth`]），真正的折笔、钩留着不动；轻重也缓入缓出。

/// 一段的设置。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Seg {
    /// 比落笔位置深多少毫米；负数是更轻。
    pub dz: f32,
    /// 占书写速度的百分比。
    pub speed: f32,
    /// 占整笔长度的百分比（行笔不看这一项，占剩下的）。
    pub len: f32,
}

/// 笔锋设置。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tip {
    pub start: Seg,
    pub mid: Seg,
    pub end: Seg,
    /// 最多比落笔位置深多少毫米，防止压坏笔尖。
    pub deepest: f32,
}

/// 再轻也要离抬笔位置这么远（毫米），否则线会断。
const KEEP_DOWN: f32 = 0.3;
/// 短于它的笔画不做笔锋，只有一点点长的做得浅一些（毫米）。
const SHORT: (f32, f32) = (0.4, 2.0);
/// 升降不能比走线更陡（缓入缓出中间那段是平均的 1.5 倍）。
const SLOPE: f32 = 1.0 / 1.5;
/// 折过这么多度就是真的折笔，不磨圆。
const CORNER: f64 = 70.0;
/// 顺完的曲线用多长的小段表示：和真曲线差不超过它（毫米）。
const FINE: f64 = 0.006;

/// 沿线某处的状态。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct At {
    /// 弧长位置 0～1。
    pub s: f32,
    /// 比落笔位置深多少毫米。
    pub dz: f32,
    /// 走到这里用的速度，占书写速度的百分比。
    pub speed: f32,
}

impl Tip {
    fn lens(&self) -> (f32, f32) {
        let a = self.start.len.clamp(0.0, 100.0) / 100.0;
        let b = self.end.len.clamp(0.0, 100.0) / 100.0;
        let k = if a + b > 1.0 { 1.0 / (a + b) } else { 1.0 };
        (a * k, b * k)
    }

    /// 一笔里深浅或快慢要变的位置；`travel` 是抬笔到落笔的行程，`len` 是这一笔的长度（都是毫米）。
    /// 太短的笔画返回空。
    pub fn stops(&self, len: f32, travel: f32) -> Vec<At> {
        if len < SHORT.0 {
            return Vec::new();
        }
        let soft = (len / SHORT.1).min(1.0);
        let lo = -(travel - KEEP_DOWN).max(0.0);
        let cap = |v: f32| if v.is_finite() { v.clamp(lo, self.deepest.max(0.0)) } else { 0.0 };
        let mid = cap(self.mid.dz);
        let (a, b) = self.lens();
        let edge = |s: &Seg, part: f32| {
            let d = (cap(s.dz) - mid) * soft;
            let most = part * len * SLOPE;
            mid + d.clamp(-most, most)
        };
        let (z0, z1) = (edge(&self.start, a), edge(&self.end, b));
        let spd = |v: f32| if v.is_finite() { v.clamp(5.0, 300.0) } else { 100.0 };
        let (v0, vm, v1) = (spd(self.start.speed), spd(self.mid.speed), spd(self.end.speed));
        // 过渡段切成几小段：快慢取每段中间值，轻重按缓入缓出
        const N: usize = 6;
        let ease = |t: f32| t * t * (3.0 - 2.0 * t);
        let mut out = vec![At { s: 0.0, dz: z0, speed: v0 }];
        let mut ramp = |from: f32, part: f32, z: (f32, f32), v: (f32, f32)| {
            for i in 1..=N {
                let (t, m) = (i as f32 / N as f32, (i as f32 - 0.5) / N as f32);
                out.push(At { s: from + part * t, dz: z.0 + (z.1 - z.0) * ease(t), speed: v.0 + (v.1 - v.0) * m });
            }
        };
        if a > 0.0 {
            ramp(0.0, a, (z0, mid), (v0, vm));
        }
        let rest = 1.0 - b;
        if b > 0.0 {
            if rest > a + 1e-4 {
                ramp(a, 0.0, (mid, mid), (vm, vm));
                out.truncate(out.len() - N);
                out.push(At { s: rest, dz: mid, speed: vm });
            }
            let mut tail = Vec::new();
            for i in 1..=N {
                let (t, m) = (i as f32 / N as f32, (i as f32 - 0.5) / N as f32);
                tail.push(At { s: rest + b * t, dz: mid + (z1 - mid) * ease(t), speed: vm + (v1 - vm) * m });
            }
            out.extend(tail);
        } else {
            out.push(At { s: 1.0, dz: mid, speed: vm });
        }
        out
    }
}

type P = [f64; 2];

fn dist(a: P, b: P) -> f64 {
    (b[0] - a[0]).hypot(b[1] - a[1])
}

/// 把一笔稀疏的折线顺成曲线：在真正的折角处分开，每段先过原来的点拉成样条，再轻轻磨掉手抖的小波浪，
/// 最后只留够用的点。起点、终点、折角的位置不变。
pub fn smooth(pts: &[(f32, f32)]) -> Vec<(f32, f32)> {
    let mut p: Vec<P> = Vec::with_capacity(pts.len());
    for q in pts {
        let q = [q.0 as f64, q.1 as f64];
        if p.last().is_none_or(|l| dist(*l, q) > 1e-4) {
            p.push(q);
        }
    }
    if p.len() < 3 {
        return pts.to_vec();
    }
    let turn = |i: usize| {
        let (a, b) = ([p[i][0] - p[i - 1][0], p[i][1] - p[i - 1][1]], [p[i + 1][0] - p[i][0], p[i + 1][1] - p[i][1]]);
        (a[0] * b[1] - a[1] * b[0]).atan2(a[0] * b[0] + a[1] * b[1]).abs().to_degrees()
    };
    // 磨的力度跟着笔画大小走，小字的弯不能磨没了
    let side = |k: usize| p.iter().fold(f64::MIN, |m, q| m.max(q[k])) - p.iter().fold(f64::MAX, |m, q| m.min(q[k]));
    let sigma = (side(0).max(side(1)) * 0.03).clamp(0.03, 0.25);
    let mut out = vec![p[0]];
    let mut from = 0;
    for i in 1..p.len() {
        if i + 1 == p.len() || turn(i) > CORNER {
            curve(&p[from..=i], sigma, &mut out);
            from = i;
        }
    }
    out.iter().map(|q| (q[0] as f32, q[1] as f32)).collect()
}

/// 两个折角之间的一段；`out` 里已经有起点。
fn curve(p: &[P], sigma: f64, out: &mut Vec<P>) {
    let n = p.len();
    if n < 3 {
        out.push(p[n - 1]);
        return;
    }
    // 向心 Catmull-Rom：点疏密不匀也不会打圈、冲出去
    let step = sigma / 3.0;
    let mut dense = vec![p[0]];
    let mirror = |a: P, b: P| [2.0 * a[0] - b[0], 2.0 * a[1] - b[1]];
    for i in 0..n - 1 {
        let (b, c) = (p[i], p[i + 1]);
        let a = if i == 0 { mirror(b, c) } else { p[i - 1] };
        let d = if i + 2 == n { mirror(c, b) } else { p[i + 2] };
        let t1 = dist(a, b).sqrt();
        let t2 = t1 + dist(b, c).sqrt();
        let t3 = t2 + dist(c, d).sqrt();
        let mix = |p: P, q: P, u: f64, v: f64, t: f64| {
            let k = (t - u) / (v - u);
            [p[0] + (q[0] - p[0]) * k, p[1] + (q[1] - p[1]) * k]
        };
        let m = (dist(b, c) / step).ceil().clamp(1.0, 400.0) as usize;
        for j in 1..=m {
            let t = t1 + (t2 - t1) * j as f64 / m as f64;
            let (x, y, z) = (mix(a, b, 0.0, t1, t), mix(b, c, t1, t2, t), mix(c, d, t2, t3, t));
            dense.push(mix(mix(x, y, 0.0, t2, t), mix(y, z, t1, t3, t), t1, t2, t));
        }
    }
    // 沿线等距重取，再按高斯权重平均；两头按端点对称地补，端点就不会缩回来
    let mut even = vec![dense[0]];
    let mut left = step;
    for w in dense.windows(2) {
        let l = dist(w[0], w[1]);
        let mut at = left;
        while at < l {
            even.push([w[0][0] + (w[1][0] - w[0][0]) * at / l, w[0][1] + (w[1][1] - w[0][1]) * at / l]);
            at += step;
        }
        left = at - l;
    }
    let (last, end) = (even.len() - 1, p[n - 1]);
    if last > 0 && dist(even[last], end) < step * 0.5 {
        even[last] = end;
    } else {
        even.push(end);
    }
    let last = even.len() - 1;
    let get = |i: i64| {
        if i < 0 {
            mirror(even[0], even[(-i).min(last as i64) as usize])
        } else if i > last as i64 {
            mirror(even[last], even[(2 * last as i64 - i).max(0) as usize])
        } else {
            even[i as usize]
        }
    };
    const R: i64 = 8;
    let w: Vec<f64> = (-R..=R).map(|k| (-0.5 * (k as f64 / 3.0).powi(2)).exp()).collect();
    let sum: f64 = w.iter().sum();
    let mut soft: Vec<P> = (0..=last as i64)
        .map(|i| {
            let mut q = [0.0; 2];
            for (k, w) in (-R..=R).zip(&w) {
                let v = get(i + k);
                q = [q[0] + v[0] * w / sum, q[1] + v[1] * w / sum];
            }
            q
        })
        .collect();
    (soft[0], soft[last]) = (p[0], end);
    thin(&soft, out);
}

/// 只留够用的点（起点已在 `out` 里）。
fn thin(p: &[P], out: &mut Vec<P>) {
    let (a, b) = (p[0], p[p.len() - 1]);
    let l = dist(a, b);
    let off = |q: P| {
        if l < 1e-9 {
            return dist(a, q);
        }
        let k = (((q[0] - a[0]) * (b[0] - a[0]) + (q[1] - a[1]) * (b[1] - a[1])) / (l * l)).clamp(0.0, 1.0);
        dist(q, [a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k])
    };
    let (i, d) = p.iter().enumerate().map(|(i, q)| (i, off(*q))).fold((0, 0.0), |m, x| if x.1 > m.1 { x } else { m });
    if d <= FINE || i == 0 || i + 1 == p.len() {
        out.push(b);
    } else {
        thin(&p[..=i], out);
        thin(&p[i..], out);
    }
}

/// 把一笔的折线顺成曲线，再按 [`Tip::stops`] 切开：返回每个点和到它为止的状态。第一个点是落笔处。
pub fn shape(tip: &Tip, pts: &[(f32, f32)], travel: f32) -> Vec<(f32, f32, At)> {
    let d = |a: (f32, f32), b: (f32, f32)| ((b.0 - a.0) as f64).hypot((b.1 - a.1) as f64);
    let pts = &smooth(pts)[..];
    let total: f64 = pts.windows(2).map(|w| d(w[0], w[1])).sum();
    let stops = tip.stops(total as f32, travel);
    if stops.is_empty() {
        return Vec::new();
    }
    let mut out = vec![(pts[0].0, pts[0].1, stops[0])];
    let (mut k, mut run) = (1usize, 0f64);
    for w in pts.windows(2) {
        let l = d(w[0], w[1]);
        if l <= 0.0 {
            continue;
        }
        let end = run + l;
        while k + 1 < stops.len() && (stops[k].s as f64) * total < end - 1e-3 {
            let t = (((stops[k].s as f64) * total - run) / l).clamp(0.0, 1.0) as f32;
            if t > 1e-3 {
                out.push((w[0].0 + (w[1].0 - w[0].0) * t, w[0].1 + (w[1].1 - w[0].1) * t, stops[k]));
            }
            k += 1;
        }
        // 线上的点一个不少，深浅在所处的那一段里插值
        let (p, q) = (stops[k - 1], stops[k.min(stops.len() - 1)]);
        let s = (end / total) as f32;
        let f = if q.s > p.s { ((s - p.s) / (q.s - p.s)).clamp(0.0, 1.0) } else { 1.0 };
        out.push((w[1].0, w[1].1, At { s, dz: p.dz + (q.dz - p.dz) * f, speed: q.speed }));
        run = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tip(a: (f32, f32, f32), m: (f32, f32), b: (f32, f32, f32)) -> Tip {
        Tip {
            start: Seg { dz: a.0, speed: a.1, len: a.2 },
            mid: Seg { dz: m.0, speed: m.1, len: 0.0 },
            end: Seg { dz: b.0, speed: b.1, len: b.2 },
            deepest: 1.0,
        }
    }

    #[test]
    fn profile_hits_the_set_values() {
        let t = tip((-0.5, 70.0, 18.0), (0.0, 100.0), (-0.5, 85.0, 20.0));
        let v = shape(&t, &[(0.0, 0.0), (10.0, 0.0), (20.0, 0.0)], 5.0);
        // 直线不会多出弯来
        assert!(v.iter().all(|p| p.1.abs() < 1e-6));
        assert_eq!((v[0].2.dz, v.last().unwrap().2.dz), (-0.5, -0.5));
        assert!(v.iter().any(|p| (p.0 - 3.6).abs() < 1e-3 && p.2.dz.abs() < 1e-6));
        assert!(v.iter().any(|p| (p.0 - 16.0).abs() < 1e-3 && p.2.dz.abs() < 1e-6));
        assert!(v.windows(2).all(|w| w[1].0 > w[0].0), "{v:?}");
        // 轻重缓入缓出：两头变得慢，中间变得快
        let dz: Vec<f32> = v.iter().take_while(|p| p.0 < 3.61).map(|p| p.2.dz).collect();
        let step: Vec<f32> = dz.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(step[0] < step[step.len() / 2] * 0.6 && step[step.len() - 1] < step[step.len() / 2] * 0.6, "{step:?}");
    }

    /// 稀疏、带手抖的圆弧顺成曲线：每处只拐一点点，离原来的线很近；折笔不动。
    #[test]
    fn sparse_strokes_become_smooth_curves() {
        let bend = |v: &[(f32, f32)]| {
            v.windows(3)
                .map(|w| {
                    let (a, b) = ((w[1].0 - w[0].0, w[1].1 - w[0].1), (w[2].0 - w[1].0, w[2].1 - w[1].1));
                    (a.0 * b.1 - a.1 * b.0).atan2(a.0 * b.0 + a.1 * b.1).abs().to_degrees()
                })
                .fold(0f32, f32::max)
        };
        let arc: Vec<(f32, f32)> = (0..12)
            .map(|i| {
                let (t, r) = (i as f32 * 0.35, 2.0 + if i % 2 == 0 { 0.03 } else { -0.03 });
                (r * t.cos(), r * t.sin())
            })
            .collect();
        let v = smooth(&arc);
        assert!(bend(&arc) > 25.0 && bend(&v) < 12.0, "{} {}", bend(&arc), bend(&v));
        assert_eq!((v[0], v[v.len() - 1]), (arc[0], arc[11]));
        assert!(v.iter().all(|p| (p.0.hypot(p.1) - 2.0).abs() < 0.05), "{v:?}");
        assert!(v.len() < 60, "{}", v.len());
        // 横折钩：两个折点原样
        let fold = [(0.0, 0.0), (4.0, 0.2), (4.0, 5.0), (3.0, 4.2)];
        assert_eq!(smooth(&fold), fold);
        // 退化的输入
        assert_eq!(smooth(&[(1.0, 1.0)]), [(1.0, 1.0)]);
        assert_eq!(smooth(&[(1.0, 1.0); 4]).len(), 4);
        for n in [3usize, 5, 40] {
            let v = smooth(&(0..n).map(|i| (i as f32 * 0.02, (i % 3) as f32 * 0.02)).collect::<Vec<_>>());
            assert!(v.iter().all(|p| p.0.is_finite() && p.1.is_finite()));
        }
    }

    #[test]
    fn limits_hold_for_any_input() {
        for (z, len) in [(-50.0, 5.0), (50.0, 5.0), (f32::NAN, 5.0), (-0.5, 0.5), (0.8, 1.0)] {
            let t = tip((z, 70.0, 60.0), (0.0, f32::INFINITY), (z, 0.0, 70.0));
            let v = t.stops(len, 5.0);
            assert!(v.iter().all(|a| a.dz <= 1.0 && a.dz >= -4.7 && a.speed >= 5.0 && a.speed <= 300.0), "{v:?}");
            assert!(v.windows(2).all(|w| (w[1].dz - w[0].dz).abs() <= (w[1].s - w[0].s) * len + 1e-4), "不能比走线更陡 {v:?}");
            assert!((v.last().unwrap().s - 1.0).abs() < 1e-5);
        }
        assert!(tip((1.0, 1.0, 1.0), (0.0, 1.0), (1.0, 1.0, 1.0)).stops(0.3, 5.0).is_empty());
    }
}
