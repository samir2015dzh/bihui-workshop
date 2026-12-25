//! 铅笔画提线：只要画出来的线，不管涂的阴影。
//!
//! 按深浅分笔迹会把阴影整片当成墨；只看一小圈的明暗差，淡线会断断续续。这里先估出每个点附近
//! 线条的走向，横着走向量「中间比两边暗多少」（除以当地亮度，暗处的头发丝和亮处的淡线一样算），
//! 再顺着走向把结果匀一匀：真的线越匀越连贯，纸纹和涂抹的颗粒互相抵消掉。

/// 沿 x、y 各做一遍高斯模糊。
fn gauss(a: &[f32], w: usize, h: usize, s: f32) -> Vec<f32> {
    let r = (s * 3.0).ceil() as usize;
    let k: Vec<f32> = (0..=r).map(|i| (-((i * i) as f32) / (2.0 * s * s)).exp()).collect();
    let sum = k[0] + 2.0 * k[1..].iter().sum::<f32>();
    let tmp = rows(w, h, |y, row| {
        let src = &a[y * w..(y + 1) * w];
        for (x, o) in row.iter_mut().enumerate() {
            let mut v = src[x] * k[0];
            for (i, k) in k.iter().enumerate().skip(1) {
                v += k * (src[x.saturating_sub(i)] + src[(x + i).min(w - 1)]);
            }
            *o = v / sum;
        }
    });
    rows(w, h, |y, row| {
        for (i, k) in k.iter().enumerate() {
            let (up, dn) = (y.saturating_sub(i) * w, (y + i).min(h - 1) * w);
            let k = if i == 0 { k / 2.0 } else { *k } / sum;
            for (x, o) in row.iter_mut().enumerate() {
                *o += k * (tmp[up + x] + tmp[dn + x]);
            }
        }
    })
}

/// 分几个线程一行行算。
pub(crate) fn rows<T: Clone + Default + Send>(w: usize, h: usize, f: impl Fn(usize, &mut [T]) + Sync) -> Vec<T> {
    let mut out = vec![T::default(); w * h];
    let n = std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 8);
    let part = h.div_ceil(n).max(1);
    std::thread::scope(|s| {
        for (i, c) in out.chunks_mut(part * w).enumerate() {
            let f = &f;
            s.spawn(move || {
                for (j, row) in c.chunks_mut(w).enumerate() {
                    f(i * part + j, row);
                }
            });
        }
    });
    out
}

/// 双线性取值，图外按图边算。
fn at(a: &[f32], w: usize, h: usize, x: f32, y: f32) -> f32 {
    let (x, y) = (x.clamp(0.0, (w - 1) as f32), y.clamp(0.0, (h - 1) as f32));
    let (i, j) = ((x as usize).min(w - 2), (y as usize).min(h - 2));
    let (u, v) = (x - i as f32, y - j as f32);
    let p = j * w + i;
    (a[p] * (1.0 - u) + a[p + 1] * u) * (1.0 - v) + (a[p + w] * (1.0 - u) + a[p + w + 1] * u) * v
}

/// 一张图提线时最费时的几张浮点图。只看图、范围和线的粗细，不看各个滑块，拖滑块时不用重算。
pub type Maps = Vec<Vec<f32>>;

/// 图、范围、大小、线粗都一样才算同一份。
#[derive(Debug, Clone, PartialEq)]
pub struct Key {
    /// 模型稿子、原图、清理过的图。
    pub kind: u8,
    /// 在哪张图（宽、高）的哪一块（左上右下）。
    pub area: [usize; 6],
    pub size: [usize; 2],
    pub line: u32,
    /// 清理过的图还看底色校正和浅线增强。
    pub clean: [i32; 2],
}

/// 记着最近用过的 [`Maps`]，太多了先丢最久没用的。
#[derive(Default)]
pub struct Cache(std::sync::Mutex<Vec<(Key, std::sync::Arc<Maps>)>>);

/// 最多记这么多个数（一个 4 字节，合 160 MB）：整图那份约 10 M，细节框按大小算。
const CACHE_CELLS: usize = 40 << 20;

impl Cache {
    pub fn get(&self, key: Key, make: impl FnOnce() -> Maps) -> std::sync::Arc<Maps> {
        let lock = || self.0.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut g = lock();
            if let Some(i) = g.iter().position(|x| x.0 == key) {
                let x = g.remove(i);
                let m = x.1.clone();
                g.push(x);
                return m;
            }
        }
        let m = std::sync::Arc::new(make());
        let mut g = lock();
        g.push((key, m.clone()));
        let cells = |m: &Maps| m.iter().map(Vec::len).sum::<usize>();
        while g.len() > 1 && g.iter().map(|x| cells(&x.1)).sum::<usize>() > CACHE_CELLS {
            g.remove(0);
        }
        m
    }
}

/// 每个像素像不像线：0 不是，越大越像（中间比两边暗的比例）。`line` 是线的半宽（像素）。
fn strength(g: &[u8], w: usize, h: usize, line: f32) -> Vec<f32> {
    let a: Vec<f32> = g.iter().map(|&p| p as f32).collect();
    // 走向：明暗变化最小的方向
    let s = gauss(&a, w, h, (line * 0.5).max(0.7));
    let grad = |x: usize, y: usize| {
        let (x0, x1) = (x.saturating_sub(1), (x + 1).min(w - 1));
        let (y0, y1) = (y.saturating_sub(1), (y + 1).min(h - 1));
        [
            (s[y * w + x1] - s[y * w + x0]) / (x1 - x0) as f32,
            (s[y1 * w + x] - s[y0 * w + x]) / (y1 - y0) as f32,
        ]
    };
    let part = |f: fn([f32; 2]) -> f32| {
        let m = rows(w, h, |y, row| {
            for (x, o) in row.iter_mut().enumerate() {
                *o = f(grad(x, y));
            }
        });
        gauss(&m, w, h, line * 2.0)
    };
    let (e, f, g2) = (part(|v| v[0] * v[0]), part(|v| v[0] * v[1]), part(|v| v[1] * v[1]));
    // 法向（横着线的方向）
    let normal = rows(w, h, |y, row: &mut [[f32; 2]]| {
        for (x, o) in row.iter_mut().enumerate() {
            let i = y * w + x;
            let t = 0.5 * (2.0 * f[i]).atan2(e[i] - g2[i]);
            *o = [t.cos(), t.sin()];
        }
    });
    let wide = line * 1.6;
    let r = (wide * 3.0).ceil() as i32;
    let ker: Vec<[f32; 3]> = (-r..=r)
        .map(|t| {
            let t = t as f32;
            [t, (-t * t / (2.0 * line * line)).exp(), (-t * t / (2.0 * wide * wide)).exp()]
        })
        .collect();
    let (sc, ss) = ker.iter().fold((0.0, 0.0), |(c, s), k| (c + k[1], s + k[2]));
    let across = rows(w, h, |y, row| {
        for (x, o) in row.iter_mut().enumerate() {
            let n = normal[y * w + x];
            let (mut c, mut s) = (0.0, 0.0);
            for k in &ker {
                let v = at(&a, w, h, x as f32 + k[0] * n[0], y as f32 + k[0] * n[1]);
                c += k[1] * v;
                s += k[2] * v;
            }
            let (c, s) = (c / sc, s / ss);
            // 很暗的地方不按比例放大，不然黑衣服、黑头发里的颗粒都成了线
            *o = (s - c) / s.max(80.0);
        }
    });
    let len = line * 3.0;
    let steps: Vec<f32> =
        (1..=(len * 2.5) as usize).map(|i| (-((i * i) as f32) / (2.0 * len * len)).exp()).collect();
    let total = 1.0 + 2.0 * steps.iter().sum::<f32>();
    rows(w, h, |y, row| {
        for (x, o) in row.iter_mut().enumerate() {
            let i = y * w + x;
            let mut v = across[i];
            for sign in [1.0, -1.0] {
                let mut p = [x as f32, y as f32];
                let mut d = [-normal[i][1] * sign, normal[i][0] * sign];
                for k in &steps {
                    p = [p[0] + d[0], p[1] + d[1]];
                    let (xi, yi) =
                        (p[0].round().clamp(0.0, (w - 1) as f32) as usize, p[1].round().clamp(0.0, (h - 1) as f32) as usize);
                    let n = normal[yi * w + xi];
                    let t = [-n[1], n[0]];
                    // 走向没有正反，挑和上一步同向的
                    let q = if t[0] * d[0] + t[1] * d[1] < 0.0 { -1.0 } else { 1.0 };
                    d = [t[0] * q, t[1] * q];
                    v += k * at(&across, w, h, p[0], p[1]);
                }
            }
            *o = v / total;
        }
    })
}

/// 给 [`line_mask`] 用。`line` 是线的半宽（像素）。
pub fn line_maps(g: &[u8], w: usize, h: usize, line: f32) -> Maps {
    if w < 4 || h < 4 {
        return Vec::new();
    }
    vec![strength(g, w, h, line.max(0.8))]
}

/// 按明暗提线（没装线稿模型时用）。`sense` 0..=100 越大越淡的线也要，
/// 不到 `speck` 个像素的当噪点。`maps` 来自 [`line_maps`]。
pub fn line_mask(maps: &Maps, w: usize, h: usize, sense: f32, speck: usize) -> Vec<u8> {
    let [d] = &maps[..] else { return vec![0; w * h] };
    // 界线跟着这张图最明显的那些线走：线条分明的图里，衣料、背景的细纹理就不算线了
    let mut top = d.clone();
    let k = top.len() - 1 - top.len() / 100;
    let strong = *top.select_nth_unstable_by(k, f32::total_cmp).1;
    let lo = (strong * 0.09).clamp(0.006, 0.03) * 2f32.powf((50.0 - sense) / 18.0);
    let mut m = grow(d, w, h, |_| lo);
    crate::edge::despeckle_mask(w, h, &mut m, speck);
    m
}

/// 给 [`sketch_mask`] 用：稿子上的线有多明显，周围挤不挤。`line` 是线的半宽（像素）。
pub fn sketch_maps(g: &[u8], w: usize, h: usize, line: f32) -> Maps {
    if w < 4 || h < 4 {
        return Vec::new();
    }
    let line = line.max(0.8);
    let d = strength(g, w, h, line);
    let ink: Vec<f32> = d.iter().map(|v| v.max(0.0)).collect();
    let busy = gauss(&ink, w, h, line * 8.0);
    vec![d, busy]
}

/// 从线稿模型画好的稿子（白底黑线）里取线。空处一小笔淡淡的嘴、鼻子也留；线挤成一片的地方（头发、草丛）
/// 只留明显的、够长的。`sense`、`speck` 同 [`line_mask`]。
pub fn sketch_mask(maps: &Maps, w: usize, h: usize, sense: f32, speck: usize) -> Vec<u8> {
    let [d, busy] = &maps[..] else { return vec![0; w * h] };
    let more = 2f32.powf((50.0 - sense) / 18.0);
    let mut m = grow(d, w, h, |i| (0.005 + busy[i] * 0.55) * more);
    // 噪点大小也看周围挤不挤
    let all = m.clone();
    crate::edge::despeckle_mask(w, h, &mut m, speck);
    for i in 0..w * h {
        if all[i] != 0 && m[i] == 0 && busy[i] < 0.008 {
            m[i] = 1;
        }
    }
    crate::edge::despeckle_mask(w, h, &mut m, (speck / 6).max(4));
    m
}

/// 给 [`add_missed`] 用：原图上的线有多明显，当地的底噪，当地有多亮。
pub fn missed_maps(g: &[u8], w: usize, h: usize, line: f32) -> Maps {
    if w < 4 || h < 4 {
        return Vec::new();
    }
    let line = line.max(0.8);
    let d = strength(g, w, h, line);
    let noise = gauss(&d.iter().map(|v| v.abs()).collect::<Vec<f32>>(), w, h, line * 10.0);
    let light = gauss(&g.iter().map(|&p| p as f32).collect::<Vec<f32>>(), w, h, line * 4.0);
    vec![d, noise, light]
}

/// 补模型漏画的小笔画：干净的脸上又短又淡的嘴、鼻子，模型常当成没有。只在稿子 `m` 留白、原图 `g` 也干净的
/// 地方补，要比周围的底噪明显好几倍，纸纹、胶片颗粒不会被当成线。
pub fn add_missed(m: &mut [u8], maps: &Maps, w: usize, h: usize, line: f32, sense: f32, speck: usize) {
    let [d, noise, light] = &maps[..] else { return };
    // 稿子上的线附近不补，不然一条边画成两条
    // 只补亮处：脸、纸是亮的；老照片的暗背景里都是颗粒和划痕
    let drawn = gauss(&m.iter().map(|&v| f32::from(v)).collect::<Vec<f32>>(), w, h, line.max(0.8) * 4.0);
    let more = 2f32.powf((50.0 - sense) / 18.0);
    let mut add = grow(d, w, h, |i| {
        if drawn[i] > 0.02 || light[i] < 140.0 { f32::INFINITY } else { (0.0045 * more).max(noise[i] * 1.6) }
    });
    crate::edge::despeckle_mask(w, h, &mut add, speck);
    for (m, a) in m.iter_mut().zip(&add) {
        *m |= a;
    }
}

/// 够明显（界线的 2.5 倍）的线，加上连着它们、过了界线的淡的一截；孤零零的淡痕不要。
fn grow(d: &[f32], w: usize, h: usize, lo: impl Fn(usize) -> f32) -> Vec<u8> {
    let mut m: Vec<u8> = (0..w * h).map(|i| u8::from(d[i] > lo(i) * 2.5)).collect();
    let mut todo: Vec<usize> = (0..w * h).filter(|&i| m[i] != 0).collect();
    while let Some(i) = todo.pop() {
        let (x, y) = (i % w, i / w);
        for yy in y.saturating_sub(1)..(y + 2).min(h) {
            for xx in x.saturating_sub(1)..(x + 2).min(w) {
                let j = yy * w + xx;
                if m[j] == 0 && d[j] > lo(j) {
                    m[j] = 1;
                    todo.push(j);
                }
            }
        }
    }
    m
}
