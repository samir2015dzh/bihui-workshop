//! 字形变形：左右倾斜、整行起伏、行距变化、笔画弯曲、起收点偏移，以及连笔和折角。
//!
//! 随机数从排版用的随机源复制一份再算，不推进原来的序列，所以全关时结果和以前一模一样。

use bh_gcode::path::{Path, LINE, MOVE};

use crate::layout::Ctx;
use crate::rng::XorShift;

type P = (f32, f32);

/// 每一档连笔连上多少相邻笔画（%）。
pub const LINK: [f32; 6] = [0.0, 15.0, 30.0, 50.0, 80.0, 100.0];
/// 折角最高档。
pub const CORNERS: u8 = 8;

fn side(ctx: &Ctx, salt: i64) -> XorShift {
    let mut r = ctx.rng.jb.clone();
    let n = r.next_long() ^ salt.wrapping_mul(0x9e37_79b9_7f4a_7c15_u64 as i64);
    XorShift::with_seed(n)
}

/// 一行字上下的起伏。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Wave {
    dy: f32,
    amp: f32,
    k: f32,
    phase: f32,
}

impl Wave {
    /// `h` 是行高（像素）；`gap` 为真时行距也跟着变。
    pub fn new(ctx: &Ctx, line: i32, h: f32, gap: bool) -> Wave {
        let Some(m) = ctx.fs.morph.as_ref().filter(|m| m.wave > 0.0 || m.lines > 0.0) else { return Wave::default() };
        let mut r = side(ctx, line as i64 + 7919);
        let (a, b, c, d) = (r.next_float(), r.next_float(), r.next_float(), r.next_float());
        let pct = |v: f32| v.clamp(0.0, 100.0) / 100.0;
        Wave {
            dy: if gap { (a * 2.0 - 1.0) * 0.16 * pct(m.lines) * h } else { 0.0 },
            amp: (0.6 + 0.4 * b) * 0.12 * pct(m.wave) * h,
            k: std::f32::consts::TAU / (h * (9.0 + 8.0 * c)).max(1.0),
            phase: d * std::f32::consts::TAU,
        }
    }

    pub fn at(&self, x: f32) -> f32 {
        if self.amp == 0.0 { self.dy } else { self.dy + self.amp * (x * self.k + self.phase).sin() }
    }
}

fn sub(a: P, b: P) -> P {
    (a.0 - b.0, a.1 - b.1)
}
fn add(a: P, b: P, k: f32) -> P {
    (a.0 + b.0 * k, a.1 + b.1 * k)
}
fn len(a: P) -> f32 {
    a.0.hypot(a.1)
}
fn unit(a: P) -> P {
    let l = len(a);
    if l > 1e-6 { (a.0 / l, a.1 / l) } else { (0.0, 0.0) }
}
/// 两个方向的夹角（度）。
fn turn(a: P, b: P) -> f32 {
    let (a, b) = (unit(a), unit(b));
    (a.0 * b.0 + a.1 * b.1).clamp(-1.0, 1.0).acos().to_degrees()
}

/// 一笔：折线和「连到下一点的这段是不是连笔」。
#[derive(Clone, Default)]
struct Stroke {
    p: Vec<P>,
    /// 走到第 i 点的这段是连笔。
    j: Vec<bool>,
}

impl Stroke {
    fn push(&mut self, p: P, j: bool) {
        if self.p.last().is_none_or(|l| len(sub(*l, p)) > 1e-4) {
            self.p.push(p);
            self.j.push(j);
        }
    }

    fn len(&self) -> f32 {
        self.p.windows(2).map(|w| len(sub(w[1], w[0]))).sum()
    }

    /// 起笔、收笔的走向，看靠边 `d` 这么长的一小段。
    fn ends(&self, d: f32) -> (P, P) {
        let go = |it: &mut dyn Iterator<Item = &P>| {
            let first = *it.next().unwrap();
            let mut last = first;
            for q in it {
                last = *q;
                if len(sub(last, first)) >= d {
                    break;
                }
            }
            unit(sub(last, first))
        };
        let a = go(&mut self.p.iter());
        let b = go(&mut self.p.iter().rev());
        (a, (-b.0, -b.1))
    }

    /// 加密到每段不超过 `step`。
    fn dense(&self, step: f32) -> Stroke {
        let mut o = Stroke::default();
        for (i, q) in self.p.iter().enumerate() {
            if i > 0 {
                let (a, d) = (self.p[i - 1], sub(*q, self.p[i - 1]));
                let n = (len(d) / step).ceil().clamp(1.0, 40.0) as i32;
                for k in 1..n {
                    o.push(add(a, d, k as f32 / n as f32), self.j[i]);
                }
            }
            o.push(*q, self.j[i]);
        }
        o
    }
}

fn split(p: &Path) -> Vec<Stroke> {
    let mut v: Vec<Stroke> = Vec::new();
    for (t, x, y) in p.iter() {
        if t == MOVE || v.is_empty() {
            v.push(Stroke { p: vec![(x, y)], j: vec![false] });
        } else if let Some(s) = v.last_mut() {
            s.push((x, y), false);
        }
    }
    v
}

/// 折点下标（含两头）：转弯超过 `deg` 度的地方。
fn corners(s: &Stroke, deg: f32) -> Vec<usize> {
    let n = s.p.len();
    let mut v = vec![0];
    v.extend((1..n.saturating_sub(1)).filter(|&i| turn(sub(s.p[i], s.p[i - 1]), sub(s.p[i + 1], s.p[i])) > deg));
    v.push(n - 1);
    v
}

/// 笔画弯曲：每段直的笔画朝一侧鼓一点，两头不动，所以折点还接得上。
fn bend(s: &Stroke, k: f32, size: f32, r: &mut XorShift) -> Stroke {
    if s.p.len() < 2 {
        return s.clone();
    }
    let cut = corners(s, 40.0);
    let mut o = Stroke::default();
    for w in cut.windows(2) {
        let part = Stroke { p: s.p[w[0]..=w[1]].to_vec(), j: s.j[w[0]..=w[1]].to_vec() }.dense(size * 0.06);
        let (total, dir) = (part.len(), unit(sub(*part.p.last().unwrap(), part.p[0])));
        let n = (-dir.1, dir.0);
        let off = (r.next_float() * 2.0 - 1.0) * k * 0.11 * total;
        let mut at = 0.0;
        for (i, q) in part.p.iter().enumerate() {
            if i > 0 {
                at += len(sub(*q, part.p[i - 1]));
            }
            o.push(add(*q, n, off * (std::f32::consts::PI * at / total.max(1e-6)).sin()), part.j[i]);
        }
    }
    o
}

/// 起收点偏移：两头伸缩并歪一点，离端点越远动得越少。
fn ends(s: &Stroke, k: f32, size: f32, r: &mut XorShift) -> Stroke {
    let total = s.len();
    let mut rnd = || r.next_float() * 2.0 - 1.0;
    let (a, b, c, d) = (rnd(), rnd(), rnd(), rnd());
    if s.p.len() < 2 {
        return s.clone();
    }
    let most = (0.09 * size).min(total * 0.18) * k;
    let (t0, t1) = s.ends(size * 0.08);
    let mv = |t: P, along: f32, aside: f32| (t.0 * along * most - t.1 * aside * most * 0.6, t.1 * along * most + t.0 * aside * most * 0.6);
    let (m0, m1) = (mv(t0, a, b), mv(t1, c, d));
    let mut o = Stroke::default();
    let mut at = 0.0;
    for (i, q) in s.p.iter().enumerate() {
        if i > 0 {
            at += len(sub(*q, s.p[i - 1]));
        }
        let f = |u: f32| (1.0 - u / 0.45).max(0.0);
        let u = at / total.max(1e-6);
        o.push(add(add(*q, m0, f(u)), m1, f(1.0 - u)), s.j[i]);
    }
    o
}

fn bezier(a: P, b: P, c: P, d: P, n: usize) -> impl Iterator<Item = P> {
    (1..=n).map(move |i| {
        let t = i as f32 / n as f32;
        let u = 1.0 - t;
        let f = |a: f32, b: f32, c: f32, d: f32| u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * c + t * t * t * d;
        (f(a.0, b.0, c.0, d.0), f(a.1, b.1, c.1, d.1))
    })
}

/// 把挑中的相邻两笔接成一笔：先连离得近、走向顺的。
fn link(v: Vec<Stroke>, pct: f32, size: f32, r: &mut XorShift) -> Vec<Stroke> {
    if v.len() < 2 || pct <= 0.0 {
        return v;
    }
    // 档位低时只连近的，远的硬连会认不出来
    let far = size * (0.30 + 0.75 * pct / 100.0);
    let mut cost: Vec<(f32, usize)> = Vec::new();
    for i in 0..v.len() - 1 {
        let (a, b) = (&v[i], &v[i + 1]);
        let gap = sub(b.p[0], *a.p.last().unwrap());
        let g = len(gap);
        let noise = r.next_float() * 0.12;
        if g <= far {
            let (t, s) = (a.ends(size * 0.1).1, b.ends(size * 0.1).0);
            let twist = if g < size * 0.03 { 0.0 } else { (turn(t, gap) + turn(gap, s)) / 360.0 };
            cost.push((g / size + 0.35 * twist + noise, i));
        }
    }
    cost.sort_by(|a, b| a.0.total_cmp(&b.0));
    let want = (pct / 100.0 * (v.len() - 1) as f32 + r.next_float()).floor() as usize;
    let mut on = vec![false; v.len()];
    for (_, i) in cost.iter().take(want) {
        on[*i] = true;
    }
    let mut out: Vec<Stroke> = Vec::new();
    let mut joined = false;
    for (i, s) in v.into_iter().enumerate() {
        if joined {
            let last = out.last_mut().unwrap();
            let (a, b) = (*last.p.last().unwrap(), s.p[0]);
            let g = len(sub(b, a));
            let (t, u) = (last.ends(size * 0.1).1, s.ends(size * 0.1).0);
            if g > size * 0.02 {
                let k = g * (0.18 + 0.2 * r.next_float());
                for q in bezier(a, add(a, t, k), add(b, u, -k), b, 8) {
                    last.push(q, true);
                }
            }
            for (q, j) in s.p.iter().zip(&s.j) {
                last.push(*q, *j);
            }
        } else {
            out.push(s);
        }
        joined = on[i];
    }
    out
}

/// 折角变圆。
fn round(s: &Stroke, level: u8, size: f32, r: &mut XorShift) -> Stroke {
    let cut = corners(s, 30.0);
    if cut.len() < 3 {
        return s.clone();
    }
    let mut acc = vec![0.0f32];
    for w in s.p.windows(2) {
        acc.push(acc.last().unwrap() + len(sub(w[1], w[0])));
    }
    let at = |d: f32| {
        let i = acc.partition_point(|a| *a < d).clamp(1, s.p.len() - 1);
        let l = acc[i] - acc[i - 1];
        (add(s.p[i - 1], sub(s.p[i], s.p[i - 1]), if l > 0.0 { (d - acc[i - 1]) / l } else { 0.0 }), i)
    };
    let most = (0.75 + 0.5 * r.next_float()) * size * 0.16 * level.min(CORNERS) as f32 / CORNERS as f32;
    let mut o = Stroke::default();
    let mut from = 0usize;
    for w in cut.windows(3) {
        let c = acc[w[1]];
        let d = most.min((c - acc[w[0]]) * 0.48).min((acc[w[2]] - c) * 0.48);
        let ((a, i), (b, j)) = (at(c - d), at(c + d));
        for k in from..i {
            o.push(s.p[k], s.j[k]);
        }
        o.push(a, s.j[i]);
        let m = s.p[w[1]];
        for t in 1..=6 {
            let t = t as f32 / 6.0;
            let u = 1.0 - t;
            o.push((u * u * a.0 + 2.0 * u * t * m.0 + t * t * b.0, u * u * a.1 + 2.0 * u * t * m.1 + t * t * b.1), s.j[if t < 0.5 { i } else { j }]);
        }
        from = j;
    }
    for k in from..s.p.len() {
        o.push(s.p[k], s.j[k]);
    }
    o
}

/// 一个字的变形。坐标以基线为 0，`size` 是字的大小；`text` 为假（标点符号）时只做倾斜，
/// `cursive` 表示字体自己已经连笔。
pub fn glyph(ctx: &Ctx, p: &mut Path, size: f32, text: bool, cursive: bool, salt: i64) {
    let Some(m) = &ctx.fs.morph else { return };
    if p.types.is_empty() || !size.is_finite() || size <= 0.0 {
        return;
    }
    let mut r = side(ctx, salt);
    let mut own = || XorShift::with_seed(r.next_long());
    let (mut r0, mut r1, mut r2, mut r3, mut r4) = (own(), own(), own(), own(), own());
    let pct = |v: f32| if v.is_finite() { v.clamp(0.0, 100.0) / 100.0 } else { 0.0 };
    let (b, e) = (pct(m.bend), pct(m.ends));
    let l = if cursive && !m.link_all { 0.0 } else { LINK[m.link.min(5) as usize] };
    if text && (b > 0.0 || e > 0.0 || l > 0.0 || m.corner > 0) {
        let mut v = split(p);
        if e > 0.0 {
            v = v.iter().map(|s| ends(s, e, size, &mut r1)).collect();
        }
        if b > 0.0 {
            v = v.iter().map(|s| bend(s, b, size, &mut r2)).collect();
        }
        v = link(v, l, size, &mut r3);
        if m.corner > 0 {
            v = v.iter().map(|s| round(s, m.corner, size, &mut r4)).collect();
        }
        let mut q = Path { src: p.src, ..Path::default() };
        for s in v {
            for (i, a) in s.p.iter().enumerate() {
                if s.j[i] && i > 0 {
                    q.joins.push(q.types.len() as u32);
                }
                q.types.push(if i == 0 { MOVE } else { LINE });
                q.coords.extend([a.0, a.1]);
            }
        }
        *p = q;
    }
    let (lo, hi) = (m.slant[0].min(m.slant[1]), m.slant[0].max(m.slant[1]));
    if lo != 0.0 || hi != 0.0 {
        let k = r0.float_range(lo, hi).clamp(-45.0, 45.0).to_radians().tan();
        if k.is_finite() {
            for c in p.coords.as_chunks_mut::<2>().0 {
                c[0] -= c[1] * k;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(v: &[&[P]]) -> Path {
        let mut p = Path::new();
        for s in v {
            p.move_to(s[0].0, s[0].1);
            for q in &s[1..] {
                p.line_to(q.0, q.1);
            }
        }
        p
    }

    #[test]
    fn link_and_round_keep_the_ends() {
        let p = path(&[&[(0.0, 0.0), (80.0, 0.0)], &[(10.0, 30.0), (70.0, 30.0), (70.0, 90.0)], &[(0.0, 90.0), (90.0, 90.0)]]);
        let mut r = XorShift::with_seed(1);
        let v = link(split(&p), 100.0, 100.0, &mut r);
        assert_eq!(v.len(), 1);
        assert_eq!((v[0].p[0], *v[0].p.last().unwrap()), ((0.0, 0.0), (90.0, 90.0)));
        assert!(v[0].j.iter().filter(|j| **j).count() >= 16);
        for s in split(&p) {
            for l in 1..=CORNERS {
                let q = round(&s, l, 100.0, &mut r);
                assert_eq!((q.p[0], q.p.last()), (s.p[0], s.p.last()));
                assert!(q.len() <= s.len() + 1e-3);
                assert!(corners(&q, 60.0).len() == 2 || l < 2, "{l} {:?}", q.p);
            }
        }
        assert_eq!(link(split(&p), 0.0, 100.0, &mut r).len(), 3);
    }

    #[test]
    fn shapes_stay_close() {
        let p = path(&[&[(0.0, 0.0), (80.0, 0.0), (80.0, 60.0)]]);
        for seed in 0..50 {
            let mut r = XorShift::with_seed(seed);
            let s = ends(&bend(&split(&p)[0], 1.0, 100.0, &mut r), 1.0, 100.0, &mut r);
            assert!(s.p.iter().all(|q| q.0 > -20.0 && q.0 < 100.0 && q.1 > -20.0 && q.1 < 80.0), "{:?}", s.p);
        }
    }
}
