//! 造字第二步：用一个小网络学你每一笔是怎么写的。
//!
//! 第一步（[`crate::craft::learn`]）只学整体的倾斜、宽窄、位置，所有笔画一样变形；可人写字时不同的笔画走样不一样：
//! 有人横往右上挑、竖往里收、撇写得长、捺写得短……这些「每一笔的习惯」第一步学不到。
//!
//! 做法：标准笔画先按第一步的整体风格变形，再由小网络（两层隐藏层的全连接网，约 6 千个参数）根据这一笔的形状、
//! 在字里的位置和第几笔，预测你写的和它差在哪儿（逐点偏移）。拿你写过、笔数和标准一样的字来训练，
//! 在本机 CPU 上训练十几秒，不用显卡、不用下载。
//!
//! 留出五分之一的字不参加训练，用来考：网络在这些没见过的字上的误差，要明显小于只用第一步，才拿来用；
//! 否则说明字太少或者你写得本来就规整，照第一步来，不会越学越歪。

use crate::craft::{resample, Strokes, Style};
use crate::order::P;

/// 每一笔取几个点。
pub const N: usize = 12;
const IN: usize = 2 * N + 6;
const H: usize = 48;
const OUT: usize = 2 * N;
/// 偏移放大多少倍再学（偏移通常只有零点零几个方格，放大到 1 左右网络好学）。
const SCALE: f32 = 12.0;

/// 训练好的网络，和在留出的字上考的成绩。
#[derive(Debug, Clone)]
pub struct Net {
    w1: Vec<f32>,
    b1: Vec<f32>,
    w2: Vec<f32>,
    b2: Vec<f32>,
    w3: Vec<f32>,
    b3: Vec<f32>,
    /// 留出的字上，每个点的平均偏差（方格单位）：只用第一步 / 再加网络。
    pub base_err: f32,
    pub net_err: f32,
    /// 训练、留出各用了几个字。
    pub train_chars: usize,
    pub test_chars: usize,
}

impl Net {
    /// 网络比只用第一步强得够多，才值得用：误差少一成半以上，而且少的不止千分之一格（本来就很像时差一点点不值得冒险）。
    pub fn useful(&self) -> bool {
        self.net_err < 0.85 * self.base_err && self.base_err - self.net_err > 0.001
    }

    /// 一笔（已经按整体风格变形过）按你的习惯再改一改，返回 [`N`] 个点。
    pub fn apply(&self, s: &[P], k: usize, n: usize) -> Vec<P> {
        if s.len() < 2 {
            return s.to_vec();
        }
        let pts = resample(s, N);
        let x = features(&pts, k, n);
        let (_, _, y) = self.forward(&x);
        pts.iter().enumerate().map(|(i, p)| [p[0] + y[2 * i] / SCALE, p[1] + y[2 * i + 1] / SCALE]).collect()
    }

    fn forward(&self, x: &[f32; IN]) -> (Vec<f32>, Vec<f32>, Vec<f32>) {
        let h1 = layer(&self.w1, &self.b1, x, H, true);
        let h2 = layer(&self.w2, &self.b2, &h1, H, true);
        let y = layer(&self.w3, &self.b3, &h2, OUT, false);
        (h1, h2, y)
    }
}

fn layer(w: &[f32], b: &[f32], x: &[f32], n: usize, act: bool) -> Vec<f32> {
    let m = x.len();
    (0..n)
        .map(|j| {
            let v = b[j] + w[j * m..(j + 1) * m].iter().zip(x).map(|(a, b)| a * b).sum::<f32>();
            if act {
                v.tanh()
            } else {
                v
            }
        })
        .collect()
}

/// 一笔的特征：相对中心的形状、中心在字里的位置、第几笔、一共几笔、起止方向。
fn features(pts: &[P], k: usize, n: usize) -> [f32; IN] {
    let c = pts.iter().fold([0.0, 0.0], |a, p| [a[0] + p[0] / N as f32, a[1] + p[1] / N as f32]);
    let mut x = [0f32; IN];
    for (i, p) in pts.iter().enumerate().take(N) {
        x[2 * i] = (p[0] - c[0]) * 4.0;
        x[2 * i + 1] = (p[1] - c[1]) * 4.0;
    }
    let (a, b) = (pts[0], pts[pts.len() - 1]);
    let l = (b[0] - a[0]).hypot(b[1] - a[1]).max(1e-4);
    x[2 * N] = (c[0] - 0.5) * 2.0;
    x[2 * N + 1] = (c[1] - 0.5) * 2.0;
    x[2 * N + 2] = k as f32 / n.max(1) as f32;
    x[2 * N + 3] = (n as f32 / 20.0).min(1.5);
    x[2 * N + 4] = (b[0] - a[0]) / l;
    x[2 * N + 5] = (b[1] - a[1]) / l;
    x
}

/// 伪随机（同样的字每次训练结果一样）。
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }
    fn normal(&mut self) -> f32 {
        let (u, v) = (self.next().max(1e-7), self.next());
        (-2.0 * u.ln()).sqrt() * (std::f32::consts::TAU * v).cos()
    }
}

struct Sample {
    x: [f32; IN],
    y: [f32; OUT],
}

/// 一对字（你写的、标准的）拆成每一笔的训练样本。笔数不一样的字跳过。
fn samples(mine: &Strokes, refr: &Strokes, style: &Style) -> Vec<Sample> {
    if mine.len() != refr.len() || mine.is_empty() {
        return Vec::new();
    }
    let n = refr.len();
    mine.iter()
        .zip(refr)
        .enumerate()
        .filter(|(_, (m, r))| m.len() >= 2 && r.len() >= 2)
        .map(|(k, (m, r))| {
            let mapped: Vec<P> = resample(&r.iter().map(|p| style.map(*p)).collect::<Vec<_>>(), N);
            let want = resample(m, N);
            let mut y = [0f32; OUT];
            for i in 0..N {
                y[2 * i] = (want[i][0] - mapped[i][0]) * SCALE;
                y[2 * i + 1] = (want[i][1] - mapped[i][1]) * SCALE;
            }
            Sample { x: features(&mapped, k, n), y }
        })
        .collect()
}

/// 每个点的平均偏差（方格单位）。
fn err(net: Option<&Net>, data: &[Sample]) -> f32 {
    if data.is_empty() {
        return 0.0;
    }
    let mut s = 0.0;
    for d in data {
        let y = net.map(|n| n.forward(&d.x).2);
        for i in 0..N {
            let (px, py) = y.as_ref().map_or((0.0, 0.0), |y| (y[2 * i], y[2 * i + 1]));
            s += ((d.y[2 * i] - px).powi(2) + (d.y[2 * i + 1] - py).powi(2)).sqrt();
        }
    }
    s / (data.len() * N) as f32 / SCALE
}

/// 训练。`pairs` 是（你写的，标准的）——笔顺已经对好。能拿来学的字不到 30 个就不训练。
/// `stop` 返回真就提前停（关了窗口）。
pub fn train(pairs: &[(Strokes, Strokes)], style: &Style, stop: &dyn Fn() -> bool) -> Option<Net> {
    let usable: Vec<&(Strokes, Strokes)> = pairs.iter().filter(|(m, r)| m.len() == r.len() && !m.is_empty()).collect();
    if usable.len() < 30 {
        return None;
    }
    // 每 5 个字留 1 个考试用
    let (mut tr, mut te) = (Vec::new(), Vec::new());
    for (i, (m, r)) in usable.iter().enumerate() {
        let s = samples(m, r, style);
        if i % 5 == 4 {
            te.extend(s);
        } else {
            tr.extend(s);
        }
    }
    if tr.len() < 50 || te.is_empty() {
        return None;
    }
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut init = |n: usize, fan: usize| (0..n).map(|_| rng.normal() / (fan as f32).sqrt()).collect::<Vec<f32>>();
    let mut net = Net {
        w1: init(H * IN, IN),
        b1: vec![0.0; H],
        w2: init(H * H, H),
        b2: vec![0.0; H],
        // 最后一层从很小开始：一开始就是「不改」，学到多少改多少
        w3: init(OUT * H, H).into_iter().map(|v| v * 0.1).collect(),
        b3: vec![0.0; OUT],
        base_err: 0.0,
        net_err: 0.0,
        train_chars: usable.len() - usable.len() / 5,
        test_chars: usable.len() / 5,
    };
    let base = err(None, &te);
    let mut best = (err(Some(&net), &te), net.clone());
    let mut opt = Adam::new(&net);
    let mut order: Vec<usize> = (0..tr.len()).collect();
    let mut since = 0;
    const BATCH: usize = 32;
    for epoch in 0..400 {
        if stop() {
            break;
        }
        // 打乱
        for i in (1..order.len()).rev() {
            let j = (rng.next() * (i + 1) as f32) as usize % (i + 1);
            order.swap(i, j);
        }
        for chunk in order.chunks(BATCH) {
            let g = grads(&net, chunk.iter().map(|&i| &tr[i]));
            opt.step(&mut net, &g, 2e-3, 1e-4);
        }
        if epoch % 5 == 4 {
            let e = err(Some(&net), &te);
            if e < best.0 - 1e-6 {
                best = (e, net.clone());
                since = 0;
            } else {
                since += 1;
                // 考试成绩连着 8 回不见长就停（再练只会死记）
                if since >= 8 {
                    break;
                }
            }
        }
    }
    let mut net = best.1;
    net.base_err = base;
    net.net_err = best.0;
    Some(net)
}

struct Grad {
    w1: Vec<f32>,
    b1: Vec<f32>,
    w2: Vec<f32>,
    b2: Vec<f32>,
    w3: Vec<f32>,
    b3: Vec<f32>,
}

/// 一批样本的平均梯度（均方误差）。
fn grads<'a>(net: &Net, batch: impl Iterator<Item = &'a Sample>) -> Grad {
    let mut g = Grad { w1: vec![0.0; H * IN], b1: vec![0.0; H], w2: vec![0.0; H * H], b2: vec![0.0; H], w3: vec![0.0; OUT * H], b3: vec![0.0; OUT] };
    let mut n = 0.0;
    for s in batch {
        n += 1.0;
        let (h1, h2, y) = net.forward(&s.x);
        let dy: Vec<f32> = (0..OUT).map(|j| 2.0 * (y[j] - s.y[j]) / OUT as f32).collect();
        let mut dh2 = [0f32; H];
        for j in 0..OUT {
            g.b3[j] += dy[j];
            for i in 0..H {
                g.w3[j * H + i] += dy[j] * h2[i];
                dh2[i] += dy[j] * net.w3[j * H + i];
            }
        }
        let dz2: Vec<f32> = (0..H).map(|i| dh2[i] * (1.0 - h2[i] * h2[i])).collect();
        let mut dh1 = [0f32; H];
        for j in 0..H {
            g.b2[j] += dz2[j];
            for i in 0..H {
                g.w2[j * H + i] += dz2[j] * h1[i];
                dh1[i] += dz2[j] * net.w2[j * H + i];
            }
        }
        for j in 0..H {
            let dz = dh1[j] * (1.0 - h1[j] * h1[j]);
            g.b1[j] += dz;
            for i in 0..IN {
                g.w1[j * IN + i] += dz * s.x[i];
            }
        }
    }
    let inv = 1.0 / f32::max(n, 1.0);
    for v in [&mut g.w1, &mut g.b1, &mut g.w2, &mut g.b2, &mut g.w3, &mut g.b3] {
        v.iter_mut().for_each(|x| *x *= inv);
    }
    g
}

struct Adam {
    m: Vec<Vec<f32>>,
    v: Vec<Vec<f32>>,
    t: i32,
}

impl Adam {
    fn new(n: &Net) -> Adam {
        let z = |v: &Vec<f32>| vec![0.0; v.len()];
        let all = [&n.w1, &n.b1, &n.w2, &n.b2, &n.w3, &n.b3];
        Adam { m: all.iter().map(|v| z(v)).collect(), v: all.iter().map(|v| z(v)).collect(), t: 0 }
    }

    fn step(&mut self, n: &mut Net, g: &Grad, lr: f32, decay: f32) {
        self.t += 1;
        let (b1, b2) = (0.9f32, 0.999f32);
        let (c1, c2) = (1.0 - b1.powi(self.t), 1.0 - b2.powi(self.t));
        let params = [&mut n.w1, &mut n.b1, &mut n.w2, &mut n.b2, &mut n.w3, &mut n.b3];
        let gs = [&g.w1, &g.b1, &g.w2, &g.b2, &g.w3, &g.b3];
        for (k, (p, gg)) in params.into_iter().zip(gs).enumerate() {
            for i in 0..p.len() {
                let gi = gg[i] + decay * p[i];
                self.m[k][i] = b1 * self.m[k][i] + (1.0 - b1) * gi;
                self.v[k][i] = b2 * self.v[k][i] + (1.0 - b2) * gi * gi;
                p[i] -= lr * (self.m[k][i] / c1) / ((self.v[k][i] / c2).sqrt() + 1e-8);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一批「标准字」：横、竖、撇、点随机组合。
    fn fake_chars(n: usize) -> Vec<Strokes> {
        let mut r = Rng(42);
        (0..n)
            .map(|_| {
                let k = 3 + (r.next() * 6.0) as usize;
                (0..k)
                    .map(|_| {
                        let (cx, cy) = (0.25 + 0.5 * r.next(), 0.2 + 0.6 * r.next());
                        let l = 0.15 + 0.3 * r.next();
                        let kind = (r.next() * 3.0) as usize;
                        let (dx, dy) = match kind {
                            0 => (l, 0.0),
                            1 => (0.0, l),
                            _ => (-0.6 * l, 0.8 * l),
                        };
                        (0..8).map(|i| {
                            let t = i as f32 / 7.0 - 0.5;
                            [cx + dx * t, cy + dy * t]
                        }).collect()
                    })
                    .collect()
            })
            .collect()
    }

    /// 「我」的习惯：横都往右上挑（右端高 0.04），竖都往左弯一点（中间偏 0.03）；撇不变。整体再缩一点。
    fn my_hand(s: &Strokes) -> Strokes {
        s.iter()
            .map(|l| {
                let (a, b) = (l[0], l[l.len() - 1]);
                let horiz = (b[0] - a[0]).abs() > 3.0 * (b[1] - a[1]).abs();
                let vert = (b[1] - a[1]).abs() > 3.0 * (b[0] - a[0]).abs();
                l.iter()
                    .enumerate()
                    .map(|(i, p)| {
                        let t = i as f32 / (l.len() - 1) as f32;
                        let mut q = [0.5 + (p[0] - 0.5) * 0.9, 0.5 + (p[1] - 0.5) * 0.9];
                        if horiz {
                            q[1] -= 0.04 * t;
                        }
                        if vert {
                            q[0] -= 0.03 * (t * std::f32::consts::PI).sin();
                        }
                        q
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn per_stroke_habits_are_learned_and_checked_on_unseen_chars() {
        let refs = fake_chars(150);
        let pairs: Vec<(Strokes, Strokes)> = refs.iter().map(|r| (my_hand(r), r.clone())).collect();
        let style = crate::craft::learn(&pairs);
        let net = train(&pairs, &style, &|| false).expect("够 30 个字就该训练");
        assert!(net.useful(), "网络没学到：{} → {}", net.base_err, net.net_err);
        assert!(net.net_err < 0.5 * net.base_err, "{} → {}", net.base_err, net.net_err);
        assert_eq!((net.train_chars, net.test_chars), (120, 30));
        // 没见过的字：一横应该往右上挑
        let h: Vec<P> = (0..8).map(|i| [0.3 + 0.4 * i as f32 / 7.0, 0.5]).collect();
        let mapped: Vec<P> = h.iter().map(|p| style.map(*p)).collect();
        let out = net.apply(&mapped, 0, 4);
        let rise = (out[0][1] - out[N - 1][1]) - (mapped[0][1] - mapped[mapped.len() - 1][1]);
        assert!(rise > 0.02, "横没往右上挑：{rise}");
        // 同样的数据训两次结果一样
        let again = train(&pairs, &style, &|| false).unwrap();
        assert_eq!(again.net_err, net.net_err);
    }

    #[test]
    fn nothing_to_learn_means_not_used() {
        // 写得和标准字一样（只是整体缩放）：第一步就够了，网络不该拿来用
        let refs = fake_chars(80);
        let pairs: Vec<(Strokes, Strokes)> = refs.iter().map(|r| (r.iter().map(|l| l.iter().map(|p| [p[0] * 0.9 + 0.05, p[1] * 0.9 + 0.05]).collect()).collect(), r.clone())).collect();
        let style = crate::craft::learn(&pairs);
        let net = train(&pairs, &style, &|| false).unwrap();
        assert!(!net.useful() || net.base_err < 0.002, "{} → {}", net.base_err, net.net_err);
        // 字太少不训练
        assert!(train(&pairs[..20], &style, &|| false).is_none());
        // 关了窗口就停
        assert!(train(&pairs, &style, &|| true).is_some());
    }
}
