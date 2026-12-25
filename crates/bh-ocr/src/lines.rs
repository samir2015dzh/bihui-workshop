//! 本机找文字行：不认字，只找出每一行字在哪儿，再按字数把一行切成一个个字的框。
//!
//! 云端大模型认字准，但给的位置常常偏，有的不给位置；要按位置摆字，所以位置以这里为准。
//! 用的是图像算法（局部阈值 + 连通块 + 按行归并），不用模型，随程序带、不占空间。

use serde::{Deserialize, Serialize};

/// 斜着写的一行：转正以后是中心在 `c`、`len × h` 的横框（原图像素），`deg` 是顺时针斜了多少度。
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Slant {
    pub deg: f32,
    pub c: [f32; 2],
    pub len: f32,
    pub h: f32,
}

impl Slant {
    /// 转正后的坐标（左上角是原点）→ 原图。
    pub fn to_page(&self, p: [f32; 2]) -> [f32; 2] {
        let (s, c) = self.deg.to_radians().sin_cos();
        let (x, y) = (p[0] - self.len / 2.0, p[1] - self.h / 2.0);
        [self.c[0] + x * c - y * s, self.c[1] + x * s + y * c]
    }

    /// 原图 → 转正后的坐标。
    pub fn to_line(&self, p: [f32; 2]) -> [f32; 2] {
        let (s, c) = self.deg.to_radians().sin_cos();
        let (x, y) = (p[0] - self.c[0], p[1] - self.c[1]);
        [x * c + y * s + self.len / 2.0, -x * s + y * c + self.h / 2.0]
    }

    /// 转正后的一块在原图里的外框。
    pub fn hull_of(&self, b: [f32; 4]) -> [f32; 4] {
        [[b[0], b[1]], [b[2], b[1]], [b[0], b[3]], [b[2], b[3]]].map(|p| self.to_page(p)).iter().fold(
            [f32::MAX, f32::MAX, f32::MIN, f32::MIN],
            |a, p| [a[0].min(p[0]), a[1].min(p[1]), a[2].max(p[0]), a[3].max(p[1])],
        )
    }

    /// 四个角，顺时针。
    pub fn corners(&self) -> [[f32; 2]; 4] {
        [[0.0, 0.0], [self.len, 0.0], [self.len, self.h], [0.0, self.h]].map(|p| self.to_page(p))
    }

    /// 整行在原图里的外框。
    pub fn hull(&self) -> [f32; 4] {
        self.hull_of([0.0, 0.0, self.len, self.h])
    }

    /// 同一个中心、放平了的框：比字数、排先后时用。
    pub fn flat(&self) -> [f32; 4] {
        [self.c[0] - self.len / 2.0, self.c[1] - self.h / 2.0, self.c[0] + self.len / 2.0, self.c[1] + self.h / 2.0]
    }

    /// 原图里的一个字框（外框）→ 绕中心转平以后的框。字的高按行高估，宽由外框反推。
    pub fn flatten(&self, b: [f32; 4]) -> [f32; 4] {
        let m = self.to_line([(b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0]);
        let o = self.flat();
        let (s, c) = self.deg.to_radians().sin_cos();
        let h = 0.86 * self.h;
        let w = (((b[2] - b[0]) - h * s.abs()) / c.abs().max(0.1)).clamp(0.2 * h, self.len);
        [o[0] + m[0] - w / 2.0, o[1] + self.h * 0.07, o[0] + m[0] + w / 2.0, o[1] + self.h * 0.93]
    }

    /// 转平以后的一块（和 [`Slant::flat`] 同一套坐标）在原图里是哪一条。
    pub fn part(&self, b: [f32; 4]) -> Slant {
        let o = self.flat();
        let m = [(b[0] + b[2]) / 2.0 - o[0], (b[1] + b[3]) / 2.0 - o[1]];
        Slant { deg: self.deg, c: self.to_page(m), len: b[2] - b[0], h: b[3] - b[1] }
    }

    pub fn has(&self, p: [f32; 2]) -> bool {
        let q = self.to_line(p);
        q[0] >= 0.0 && q[1] >= 0.0 && q[0] <= self.len && q[1] <= self.h
    }

    pub fn scaled(&self, fx: f32, fy: f32) -> Slant {
        let f = (fx + fy) / 2.0;
        Slant { deg: self.deg, c: [self.c[0] * fx, self.c[1] * fy], len: self.len * f, h: self.h * f }
    }
}

/// 一行字的位置。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Region {
    pub bbox: [f32; 4],
    pub slant: Option<Slant>,
}

impl Region {
    /// 斜行给放平了的框，别的就是 `bbox`。
    pub fn flat(&self) -> [f32; 4] {
        self.slant.map_or(self.bbox, |s| s.flat())
    }
}

/// 灰度图。
pub struct Gray<'a> {
    pub px: &'a [u8],
    pub w: u32,
    pub h: u32,
}

impl Gray<'_> {
    fn at(&self, x: u32, y: u32) -> u8 {
        self.px[(y * self.w + x) as usize]
    }
}

pub fn gray_of(rgba: &[u8]) -> Vec<u8> {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .map(|p| {
            // 透明的地方当白纸
            let a = p[3] as u32;
            let l = (p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114) / 1000;
            ((l * a + 255 * (255 - a)) / 255) as u8
        })
        .collect()
}

/// 缩小（区域平均），返回小图和放大倍数。
pub(crate) fn shrink(g: &Gray, max: u32) -> (Vec<u8>, u32, u32, f32) {
    let long = g.w.max(g.h);
    if long <= max {
        return (g.px.to_vec(), g.w, g.h, 1.0);
    }
    let f = long as f32 / max as f32;
    let (sw, sh) = (
        ((g.w as f32 / f).round() as u32).max(1),
        ((g.h as f32 / f).round() as u32).max(1),
    );
    let mut out = vec![0u8; (sw * sh) as usize];
    for y in 0..sh {
        let (y0, y1) = (
            (y as f32 * f) as u32,
            (((y + 1) as f32 * f) as u32).clamp(1, g.h),
        );
        for x in 0..sw {
            let (x0, x1) = (
                (x as f32 * f) as u32,
                (((x + 1) as f32 * f) as u32).clamp(1, g.w),
            );
            let (mut s, mut n) = (0u32, 0u32);
            for yy in y0.min(y1 - 1)..y1 {
                for xx in x0.min(x1 - 1)..x1 {
                    s += g.at(xx, yy) as u32;
                    n += 1;
                }
            }
            out[(y * sw + x) as usize] = (s / n.max(1)) as u8;
        }
    }
    (out, sw, sh, f)
}

/// Sauvola 局部阈值，阴影、纸色不匀都能分出字。
pub(crate) fn binarize(px: &[u8], w: u32, h: u32) -> Vec<bool> {
    let (w, h) = (w as usize, h as usize);
    let r = (w.min(h) / 40).clamp(8, 40);
    let mut s = vec![0f64; (w + 1) * (h + 1)];
    let mut q = vec![0f64; (w + 1) * (h + 1)];
    for y in 0..h {
        let (mut rs, mut rq) = (0f64, 0f64);
        for x in 0..w {
            let v = px[y * w + x] as f64;
            rs += v;
            rq += v * v;
            s[(y + 1) * (w + 1) + x + 1] = s[y * (w + 1) + x + 1] + rs;
            q[(y + 1) * (w + 1) + x + 1] = q[y * (w + 1) + x + 1] + rq;
        }
    }
    let mut out = vec![false; w * h];
    for y in 0..h {
        let (y0, y1) = (y.saturating_sub(r), (y + r + 1).min(h));
        for x in 0..w {
            let (x0, x1) = (x.saturating_sub(r), (x + r + 1).min(w));
            let n = ((y1 - y0) * (x1 - x0)) as f64;
            let sum = |t: &[f64]| {
                t[y1 * (w + 1) + x1] - t[y0 * (w + 1) + x1] - t[y1 * (w + 1) + x0]
                    + t[y0 * (w + 1) + x0]
            };
            let m = sum(&s) / n;
            let sd = (sum(&q) / n - m * m).max(0.0).sqrt();
            let t = m * (1.0 + 0.2 * (sd / 128.0 - 1.0));
            let v = px[y * w + x] as f64;
            out[y * w + x] = v < t && v < 215.0 && sd > 6.0;
        }
    }
    out
}

#[derive(Clone, Copy, Debug)]
struct Blob {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    n: u32,
    /// 并进来几块。
    k: u32,
}

impl Blob {
    fn h(&self) -> f32 {
        (self.y1 - self.y0) as f32
    }
    fn w(&self) -> f32 {
        (self.x1 - self.x0) as f32
    }
}

fn blobs(ink: &[bool], w: u32, h: u32) -> Vec<Blob> {
    let mut seen = vec![false; ink.len()];
    let mut out = Vec::new();
    let mut stack = Vec::new();
    for i in 0..ink.len() {
        if !ink[i] || seen[i] {
            continue;
        }
        seen[i] = true;
        stack.push(i);
        let mut b = Blob {
            x0: u32::MAX,
            y0: u32::MAX,
            x1: 0,
            y1: 0,
            n: 0,
            k: 1,
        };
        while let Some(j) = stack.pop() {
            let (x, y) = ((j as u32) % w, (j as u32) / w);
            b.x0 = b.x0.min(x);
            b.y0 = b.y0.min(y);
            b.x1 = b.x1.max(x + 1);
            b.y1 = b.y1.max(y + 1);
            b.n += 1;
            for dy in -1i32..=1 {
                for dx in -1i32..=1 {
                    let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                    if nx < 0 || ny < 0 || nx >= w as i32 || ny >= h as i32 {
                        continue;
                    }
                    let k = (ny as u32 * w + nx as u32) as usize;
                    if ink[k] && !seen[k] {
                        seen[k] = true;
                        stack.push(k);
                    }
                }
            }
        }
        out.push(b);
    }
    out
}

fn median(mut v: Vec<f32>) -> Option<f32> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(f32::total_cmp);
    Some(v[v.len() / 2])
}

fn overlap(a0: u32, a1: u32, b0: u32, b1: u32) -> f32 {
    (a1.min(b1) as f32 - a0.max(b0) as f32).max(0.0)
}

/// 两行里并进哪一行：前一行，或者被它看中的那一行。
#[derive(Clone, Copy, PartialEq)]
enum Pick {
    First,
    Second,
}

/// 反复把能并的两行并起来，直到没有能并的。每次都并「排在最前面的那一行」和它的对象，
/// 和「并一次就从头两两再比」的结果一模一样，但只重看跟刚并出来的那行有关的——花纹、草地的
/// 照片能找出几千「行」，从头再比要几分钟。
///
/// `near(行, i, j)`：第 `i` 行能不能和第 `j` 行并，能的话给个距离；`Pick::First` 要第一个能并的，
/// `Pick::Second` 要距离最小的。`stop` 说停就停，返回 `None`。
fn settle<T>(v: &mut Vec<T>, stop: &dyn Fn() -> bool, near: impl Fn(&[T], usize, usize) -> Option<f32>, merge: impl Fn(&mut T, &T), into: Pick) -> Option<()> {
    let row = |v: &[T], i: usize| {
        let mut all = (0..v.len()).filter(|&j| j != i).filter_map(|j| near(v, i, j).map(|d| (j, d)));
        match into {
            Pick::First => all.next(),
            // 一样近的要前面那个
            Pick::Second => all.reduce(|a, b| if b.1 < a.1 { b } else { a }),
        }
        .map(|(j, _)| (i, j))
    };
    // 前 `done` 行都看过，除了刚并出来的 `new`，跟谁都并不了
    let (mut done, mut new) = (0, None);
    loop {
        if stop() {
            return None;
        }
        let mut hit = new.and_then(|m| (0..done).find_map(|i| if i == m { row(v, i) } else { near(v, i, m).map(|_| (i, m)) }));
        while hit.is_none() && done < v.len() {
            if done % 64 == 0 && stop() {
                return None;
            }
            hit = row(v, done);
            done += usize::from(hit.is_none());
        }
        let Some((i, j)) = hit else { return Some(()) };
        let (to, from) = if into == Pick::First { (i, j) } else { (j, i) };
        let gone = v.remove(from);
        let to = to - usize::from(from < to);
        done -= usize::from(from < done);
        merge(&mut v[to], &gone);
        new = Some(to);
    }
}

/// 墨块按行归并。行高不能一步步越并越高：只能比行里最高的那块字高出一截（长行容许写歪一点）。
fn group(bs: &[Blob], hm: f32, stop: &dyn Fn() -> bool) -> Option<Vec<Blob>> {
    let mut bs = bs.to_vec();
    bs.sort_by_key(|b| b.x0);
    let cap = |w: f32, mx: f32| mx * (1.7 + 0.1 * w / mx).min(3.0);
    let join = |a: &Blob, b: &Blob| Blob { x0: a.x0.min(b.x0), y0: a.y0.min(b.y0), x1: a.x1.max(b.x1), y1: a.y1.max(b.y1), n: a.n + b.n, k: a.k + b.k };
    // 每行和行里最高那块的高
    let mut lines: Vec<(Blob, f32)> = Vec::new();
    for (k, b) in bs.into_iter().enumerate() {
        if k % 256 == 0 && stop() {
            return None;
        }
        let mut best: Option<(usize, f32)> = None;
        for (i, (l, mx)) in lines.iter().enumerate() {
            let lh = l.h().max(hm * 0.8);
            let ov = overlap(b.y0, b.y1, l.y0, l.y1);
            let gap = b.x0 as f32 - l.x1 as f32;
            let u = join(l, &b);
            if ov >= 0.5 * b.h().min(lh)
                && gap <= 1.8 * lh.max(hm)
                && u.h() <= 1.7 * lh.max(b.h())
                && u.h() <= cap(u.w(), mx.max(b.h()))
                && best.is_none_or(|(_, o)| ov > o)
            {
                best = Some((i, ov));
            }
        }
        match best {
            Some((i, _)) => lines[i] = (join(&lines[i].0, &b), lines[i].1.max(b.h())),
            None => lines.push((b, b.h().max(hm * 0.8))),
        }
    }
    // 同一行被拆成两段、点和撇单独成行的，并回去
    settle(
        &mut lines,
        stop,
        |lines, i, j| {
            let ((a, ma), (b, mb)) = (lines[i], lines[j]);
            let mx = ma.max(mb);
            let u = join(&a, &b);
            let ov = overlap(a.y0, a.y1, b.y0, b.y1);
            let gap = (b.x0 as f32 - a.x1 as f32).max(a.x0 as f32 - b.x1 as f32);
            let small = b.h().min(a.h()).max(1.0);
            let inside = b.x0 >= a.x0 && b.x1 <= a.x1 && ov >= 0.6 * b.h() && u.h() <= 3.0 * mx;
            (inside || (ov >= 0.6 * small && gap <= 1.8 * a.h().max(b.h()).max(hm) && u.h() <= 1.7 * a.h().max(b.h()) && u.h() <= cap(u.w(), mx))).then_some(0.0)
        },
        |a, b| *a = (join(&a.0, &b.0), a.1.max(b.1)),
        Pick::First,
    )?;
    Some(lines.into_iter().map(|l| l.0).collect())
}

/// 斜着写的行：挨着的墨块连成一串，沿某个角度看又窄又长、放平了看却高出不少，就是斜行。
/// 返回斜行（小图坐标），用掉的墨块从 `bs` 里去掉。
fn take_slanted(bs: &mut Vec<Blob>, hm: f32) -> Vec<Slant> {
    let n = bs.len();
    let mut id: Vec<usize> = (0..n).collect();
    fn root(id: &mut [usize], mut i: usize) -> usize {
        while id[i] != i {
            id[i] = id[id[i]];
            i = id[i];
        }
        i
    }
    // 按左边排好序，隔得太远的不用比
    bs.sort_by_key(|b| b.x0);
    let reach = 0.9 * hm;
    for i in 0..n {
        for j in i + 1..n {
            // 左边排过序，但前面有特别宽的块：只能和它自己的右边比
            if bs[j].x0 as f32 > bs[i].x1 as f32 + reach {
                break;
            }
            let dy = (bs[j].y0 as f32 - bs[i].y1 as f32).max(bs[i].y0 as f32 - bs[j].y1 as f32);
            if dy <= reach {
                let (a, b) = (root(&mut id, i), root(&mut id, j));
                id[a] = b;
            }
        }
    }
    let mut groups: std::collections::HashMap<usize, Vec<usize>> = Default::default();
    for i in 0..n {
        let r = root(&mut id, i);
        groups.entry(r).or_default().push(i);
    }
    let mut out = Vec::new();
    let mut used = vec![false; n];
    for g in groups.into_values().filter(|g| g.len() >= 3) {
        // 整块又大又密的是段落或者图，不是一行
        let spread = |deg: f32| {
            let (s, c) = deg.to_radians().sin_cos();
            let mut r = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
            for &i in &g {
                let b = &bs[i];
                // 块按内切的椭圆算，斜着量时四角的空白不算进去
                let (cx, cy) = ((b.x0 + b.x1) as f32 / 2.0, (b.y0 + b.y1) as f32 / 2.0);
                let (rx, ry) = (b.w() / 2.0, b.h() / 2.0);
                let (u, v) = (cx * c + cy * s, -cx * s + cy * c);
                let (ru, rv) = ((rx * c).hypot(ry * s), (rx * s).hypot(ry * c));
                r = [r[0].min(u - ru), r[1].min(v - rv), r[2].max(u + ru), r[3].max(v + rv)];
            }
            r
        };
        let flat = spread(0.0);
        let best = (-60..=60).map(|d| (d as f32, spread(d as f32))).min_by(|a, b| (a.1[3] - a.1[1]).total_cmp(&(b.1[3] - b.1[1])));
        let Some((deg, r)) = best else { continue };
        let (len, h) = (r[2] - r[0], r[3] - r[1]);
        if deg.abs() < 6.0 || deg.abs() >= 60.0 || len < 2.2 * h || h < 0.8 * hm || h > 2.6 * hm || (flat[3] - flat[1]) < 1.3 * h {
            continue;
        }
        let (s, c) = deg.to_radians().sin_cos();
        let (u, v) = ((r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0);
        let p = 0.08 * h;
        out.push(Slant { deg, c: [u * c - v * s, u * s + v * c], len: len + 2.0 * p, h: h + 2.0 * p });
        g.iter().for_each(|&i| used[i] = true);
    }
    let mut k = 0;
    bs.retain(|_| {
        k += 1;
        !used[k - 1]
    });
    out
}

/// 像不像竖着排的字。行是横着找的：竖排的字上下挨着、左右隔得开，
/// 找出来的每「行」就是几个离得很远的单字，紧下面又接着一行。
pub fn looks_vertical(g: &Gray, rs: &[Region]) -> bool {
    let (mut votes, mut chars) = (0, 0);
    for r in rs.iter().filter(|r| r.slant.is_none()) {
        let b = r.bbox;
        let h = b[3] - b[1];
        // 这一行里的墨分成几坨（坨里的小缝算同一个字）
        let mut cells: Vec<[f32; 2]> = Vec::new();
        let (y0, y1) = (b[1].max(0.0) as u32, (b[3] as u32).min(g.h));
        for x in b[0].max(0.0) as u32..(b[2] as u32).min(g.w) {
            let (lo, hi) = (y0..y1).fold((255, 0), |(l, u), y| (g.at(x, y).min(l), g.at(x, y).max(u)));
            if hi - lo > 60 {
                let x = x as f32;
                match cells.last_mut() {
                    Some(c) if x - c[1] < 0.35 * h => c[1] = x,
                    _ => cells.push([x, x]),
                }
            }
        }
        let square = |c: &[f32; 2]| (0.6..1.5).contains(&((c[1] - c[0]) / h));
        let apart = cells.windows(2).all(|c| c[1][0] - c[0][1] > 0.7 * h);
        let below = rs.iter().any(|o| {
            let gap = o.bbox[1] - b[3];
            o != r && gap > -0.2 * h && gap < 0.6 * h && o.bbox[0] < b[2] && o.bbox[2] > b[0]
        });
        if !cells.is_empty() && apart && below && cells.iter().all(square) {
            votes += 1;
            chars += cells.len();
        }
    }
    chars >= 8 && votes >= 4 && votes * 2 >= rs.len()
}

/// 找出所有文字行的框（原图像素，`[x0, y0, x1, y1]`），按阅读顺序：从上到下，同一行从左到右。斜行给外框。
pub fn find_lines(g: &Gray) -> Vec<[f32; 4]> {
    find_regions(g).into_iter().map(|r| r.bbox).collect()
}

/// 找出所有文字行，斜着写的另给角度。
pub fn find_regions(g: &Gray) -> Vec<Region> {
    find_regions_until(g, &|| false).unwrap_or_default()
}

/// [`find_regions`]，`stop` 说停就停，返回 `None`。
pub fn find_regions_until(g: &Gray, stop: &dyn Fn() -> bool) -> Option<Vec<Region>> {
    if g.w < 8 || g.h < 8 {
        return Some(Vec::new());
    }
    let (px, w, h, f) = shrink(g, 1600);
    let mut ink = binarize(&px, w, h);
    // 很长的横向墨线（画的线、下划线、划掉的线）先去掉：压在线上的字才能单独成一行，不会和线连成一整块
    let long = (w / 12).max(80) as usize;
    // 每个像素行去掉了哪几段
    let mut cut: Vec<Vec<(u32, u32)>> = vec![Vec::new(); h as usize];
    for (y, row) in ink.chunks_mut(w as usize).enumerate() {
        let mut x = 0;
        while x < row.len() {
            if !row[x] {
                x += 1;
                continue;
            }
            let s = x;
            while x < row.len() && row[x] {
                x += 1;
            }
            if x - s >= long {
                row[s..x].fill(false);
                cut[y].push((s as u32, x as u32));
            }
        }
    }
    let mut bs = blobs(&ink, w, h);
    let Some(hm) = median(
        bs.iter()
            .filter(|b| b.n >= 6 && b.h() >= 4.0 && b.h() < h as f32 / 5.0)
            .map(|b| b.h())
            .collect(),
    ) else {
        return Some(Vec::new());
    };
    // 去掉插图、大框、下划线、表格竖线和噪点
    bs.retain(|b| {
        // 高出好几个字的，不管多窄都不是字（折线、箭头的杆）
        let big = b.h() > 3.5 * hm;
        let rule_h = b.h() < 0.3 * hm && b.w() > 5.0 * hm;
        // 方框的横边已经当长线去掉了，剩下左右两条细竖线：比字高一截、细得像线的也不要
        let rule_v = b.w() < 0.3 * hm && b.h() > 3.0 * hm || b.w() <= (0.12 * hm).max(2.0) && b.h() > 1.8 * hm;
        !big && !rule_h && !rule_v && b.n >= 3
    });
    // 里面装着字的框（流程图的方框、批注框）：框线不是字，去掉，里面的字才好各自成行。
    // 「国」「回」这样的字也是框里有东西，但只有一个字大
    let frames: Vec<bool> = bs
        .iter()
        .map(|f| {
            let wide = f.w().max(f.h()) > 3.0 * hm && f.w().min(f.h()) > 1.3 * hm;
            wide && bs.iter().filter(|b| b.h() >= 0.5 * hm && b.x0 > f.x0 && b.x1 < f.x1 && b.y0 > f.y0 && b.y1 < f.y1).map(|b| b.w()).sum::<f32>() >= 0.15 * f.w()
        })
        .collect();
    let mut k = 0;
    bs.retain(|_| {
        k += 1;
        !frames[k - 1]
    });
    if stop() {
        return None;
    }
    let slants = take_slanted(&mut bs, hm);
    let mut lines = group(&bs, hm, stop)?;
    // 图里的竖线、斜线会把上下好几行串成一「行」：比里面的字高出好几倍的就是。
    // 把这里面高的、长的墨块（线、框的边）去掉重新分，剩下的字才能各成一行
    for _ in 0..4 {
        let inside = |b: &Blob, l: &Blob| b.x0 >= l.x0 && b.x1 <= l.x1 && b.y0 >= l.y0 && b.y1 <= l.y1;
        let over: Vec<Blob> = lines
            .iter()
            .filter(|l| {
                let m = median(bs.iter().filter(|b| inside(b, l) && b.h() >= 0.3 * hm).map(|b| b.h()).collect()).unwrap_or(hm);
                l.k > 1 && l.h() > (3.2 * m).max(3.5 * hm)
            })
            .copied()
            .collect();
        if over.is_empty() {
            break;
        }
        let n = bs.len();
        bs.retain(|b| !(over.iter().any(|l| inside(b, l)) && (b.h() > 1.8 * hm || b.w() > 4.0 * hm)));
        if bs.len() == n {
            // 没有能去掉的了，还是太高：是图，不是字
            lines.retain(|l| !over.iter().any(|o| o.x0 == l.x0 && o.y0 == l.y0 && o.x1 == l.x1 && o.y1 == l.y1));
            break;
        }
        lines = group(&bs, hm, stop)?;
    }
    // 行内分数的分子、分母会单独成一小行：又矮又窄、紧贴在一行的正上方或正下方，并进那一行。
    // 整行宽的小字（拼音、注释）不并。高矮按各行的中位行高比（汉字由几块墨组成，单块的高度偏小）
    let lm = median(lines.iter().filter(|l| l.w() >= 2.0 * l.h()).map(|l| l.h()).collect()).unwrap_or(hm).max(hm);
    // 字被去掉的横线切成上下两半：左右几乎一样、上下挨着、合起来也就一行高，并回去
    let merge = |a: &mut Blob, b: &Blob| *a = Blob { x0: a.x0.min(b.x0), y0: a.y0.min(b.y0), x1: a.x1.max(b.x1), y1: a.y1.max(b.y1), n: a.n + b.n, k: a.k + b.k };
    settle(
        &mut lines,
        stop,
        |lines, i, j| {
            let (a, b) = (lines[i], lines[j]);
            let gap = b.y0 as f32 - a.y1 as f32;
            if b.y0 < a.y0 || gap > 0.35 * a.h().max(b.h()) {
                return None;
            }
            let xo = overlap(a.x0, a.x1, b.x0, b.x1);
            let both = (b.y1.max(a.y1) - a.y0) as f32;
            // 中间的缝正是去掉线的地方才并
            let at_cut = || (a.y1.saturating_sub(1)..=b.y0.min(h - 1)).any(|y| cut[y as usize].iter().any(|c| overlap(c.0, c.1, a.x0.max(b.x0), a.x1.min(b.x1)) > 0.0));
            (xo >= 0.7 * a.w().min(b.w()) && both <= (1.5 * lm).max(2.3 * a.h().max(b.h())).min(2.6 * lm) && at_cut()).then_some(0.0)
        },
        merge,
        Pick::First,
    )?;
    settle(
        &mut lines,
        stop,
        |lines, i, j| {
            let (s, m) = (lines[i], lines[j]);
            // 只有比一般的字明显矮的小行才算分子、分母
            // 细得像线的一小截是竖虚线，不是数字
            if s.h() >= 0.75 * lm || s.k == 1 && s.w() < 0.22 * s.h() {
                return None;
            }
            // 一整块又长又扁的是画的线，不往上并
            let rule = m.k == 1 && m.w() > 5.0 * m.h().max(hm);
            if rule || s.h() >= 0.75 * m.h() || s.w() > 0.7 * m.w() {
                return None;
            }
            let gap = (s.y0 as f32 - m.y1 as f32).max(m.y0 as f32 - s.y1 as f32);
            let inside = s.x0 as f32 >= m.x0 as f32 - 0.5 * lm && s.x1 as f32 <= m.x1 as f32 + 0.5 * lm;
            let tall = (m.y1.max(s.y1) - m.y0.min(s.y0)) as f32;
            (inside && gap < 0.45 * lm && tall <= (3.0 * m.h()).min(3.6 * lm)).then_some(gap)
        },
        merge,
        Pick::Second,
    )?;
    // 一整块又长又扁的是手画的线，不是字
    lines.retain(|l| {
        (l.n as f32 >= 0.15 * hm * hm || l.h() >= 0.6 * hm)
            && !(l.k == 1 && l.w() > 5.0 * l.h().max(hm))
    });
    // 阅读顺序：先按上沿排，中线相近的算同一行；斜行最后按中线插进来
    lines.sort_by_key(|l| l.y0);
    let mut rows: Vec<Vec<Blob>> = Vec::new();
    for l in lines {
        let c = (l.y0 + l.y1) as f32 / 2.0;
        match rows.last_mut() {
            Some(r)
                if r.iter()
                    .any(|o| (c - (o.y0 + o.y1) as f32 / 2.0).abs() < 0.5 * o.h().max(l.h())) =>
            {
                r.push(l)
            }
            _ => rows.push(vec![l]),
        }
    }
    let mut out: Vec<Region> = rows
        .into_iter()
        .flat_map(|mut r| {
            r.sort_by_key(|l| l.x0);
            r
        })
        .map(|l| {
            let p = 0.08 * l.h().max(hm);
            [
                ((l.x0 as f32 - p) * f).max(0.0),
                ((l.y0 as f32 - p) * f).max(0.0),
                ((l.x1 as f32 + p) * f).min(g.w as f32),
                ((l.y1 as f32 + p) * f).min(g.h as f32),
            ]
        })
        .map(|bbox| Region { bbox, slant: None })
        .collect();
    let mut slants: Vec<Slant> = slants.into_iter().map(|s| s.scaled(f, f)).collect();
    slants.sort_by(|a, b| a.c[1].total_cmp(&b.c[1]).then(a.c[0].total_cmp(&b.c[0])));
    for s in slants {
        let at = out.iter().position(|r| (r.bbox[1] + r.bbox[3]) / 2.0 > s.c[1]).unwrap_or(out.len());
        let b = s.hull();
        let bbox = [b[0].max(0.0), b[1].max(0.0), b[2].min(g.w as f32), b[3].min(g.h as f32)];
        out.insert(at, Region { bbox, slant: Some(s) });
    }
    Some(out)
}

/// 把斜行转正剪下来（灰度）。
pub fn upright(g: &Gray, s: &Slant) -> (Vec<u8>, u32, u32) {
    let (w, h) = ((s.len.round() as u32).max(1), (s.h.round() as u32).max(1));
    let mut out = vec![255u8; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let p = s.to_page([x as f32 + 0.5, y as f32 + 0.5]);
            let (fx, fy) = (p[0] - 0.5, p[1] - 0.5);
            if fx < 0.0 || fy < 0.0 || fx > (g.w - 1) as f32 || fy > (g.h - 1) as f32 {
                continue;
            }
            let (x0, y0) = (fx as u32, fy as u32);
            let (x1, y1) = ((x0 + 1).min(g.w - 1), (y0 + 1).min(g.h - 1));
            let (tx, ty) = (fx.fract(), fy.fract());
            let v = (g.at(x0, y0) as f32 * (1.0 - tx) + g.at(x1, y0) as f32 * tx) * (1.0 - ty) + (g.at(x0, y1) as f32 * (1.0 - tx) + g.at(x1, y1) as f32 * tx) * ty;
            out[(y * w + x) as usize] = v as u8;
        }
    }
    (out, w, h)
}

/// 斜行切成每个字：转正了切，再把每个字的框放回原图（给外框）。
pub fn split_slanted(g: &Gray, s: &Slant, text: &str) -> Vec<(char, [f32; 4])> {
    let (px, w, h) = upright(g, s);
    let up = Gray { px: &px, w, h };
    split_chars(&up, [0.0, 0.0, w as f32, h as f32], text).into_iter().map(|(c, b)| (c, s.hull_of(b))).collect()
}

/// 一个字占多宽（以汉字为 1）。
pub fn weight(c: char) -> f32 {
    if c.is_whitespace() {
        0.35
    } else if (c as u32) >= 0x2E80 || ('\u{FF01}'..='\u{FF5E}').contains(&c) {
        1.0
    } else if c.is_ascii_alphanumeric() {
        0.55
    } else {
        0.38
    }
}

/// 按文字把一行的框切成每个字的框；空格不出框。切口尽量落在没墨的地方。
pub fn split_chars(g: &Gray, bbox: [f32; 4], text: &str) -> Vec<(char, [f32; 4])> {
    let cs: Vec<char> = text.chars().collect();
    if cs.is_empty() {
        return Vec::new();
    }
    let x0 = (bbox[0].max(0.0) as u32).min(g.w.saturating_sub(1));
    let x1 = (bbox[2].ceil() as u32).clamp(x0 + 1, g.w);
    let y0 = (bbox[1].max(0.0) as u32).min(g.h.saturating_sub(1));
    let y1 = (bbox[3].ceil() as u32).clamp(y0 + 1, g.h);
    let (mut lo, mut hi) = (255u8, 0u8);
    for y in y0..y1 {
        for x in x0..x1 {
            let v = g.at(x, y);
            lo = lo.min(v);
            hi = hi.max(v);
        }
    }
    let th = lo as u32 + (hi as u32 - lo as u32) / 2;
    let col: Vec<u32> = (x0..x1)
        .map(|x| {
            (y0..y1)
                .filter(|&y| (g.at(x, y) as u32) < th && hi - lo > 40)
                .count() as u32
        })
        .collect();
    // 收紧到真正有墨的范围
    let first = col.iter().position(|&c| c > 0).unwrap_or(0);
    let last = col
        .iter()
        .rposition(|&c| c > 0)
        .map_or(col.len(), |i| i + 1);
    let (a, b) = (x0 as f32 + first as f32, x0 as f32 + last as f32);
    let total: f32 = cs.iter().map(|&c| weight(c)).sum();
    let unit = (b - a) / total.max(0.01);
    let mut cuts = vec![a];
    let mut acc = 0.0;
    for &c in &cs[..cs.len() - 1] {
        acc += weight(c);
        let ideal = a + acc * unit;
        let r = (0.3 * unit).max(1.0);
        let prev = *cuts.last().unwrap_or(&a);
        let (s, e) = (((ideal - r).max(prev + 1.0)) as i64, (ideal + r) as i64);
        let mut best = (u32::MAX, f32::MAX, ideal);
        for x in s..=e {
            let i = x - x0 as i64;
            if i < 0 || i as usize >= col.len() {
                continue;
            }
            // 看左右各一列：一像素的白缝（字里面的）不算空隙
            let ink = |k: i64| {
                if k < 0 || k as usize >= col.len() {
                    0
                } else {
                    col[k as usize]
                }
            };
            let k = (
                ink(i - 1) + ink(i) + ink(i + 1),
                (x as f32 - ideal).abs(),
                x as f32,
            );
            if k.0 < best.0 || (k.0 == best.0 && k.1 < best.1) {
                best = k;
            }
        }
        cuts.push(best.2.max(prev));
    }
    cuts.push(b.max(*cuts.last().unwrap_or(&b)));
    cs.iter()
        .enumerate()
        .filter(|(_, c)| !c.is_whitespace())
        .map(|(i, &c)| {
            let (l, r) = (cuts[i], cuts[i + 1]);
            // 上下也收紧，标点就不会顶天立地
            let (cl, cr) = (
                (l as u32).clamp(x0, x1 - 1),
                (r.ceil() as u32).clamp(x0 + 1, x1),
            );
            let dark = |x: u32, y: u32| hi - lo > 40 && (g.at(x, y) as u32) < th;
            let rows: Vec<u32> = (y0..y1).filter(|&y| (cl..cr).any(|x| dark(x, y))).collect();
            let cols: Vec<u32> = (cl..cr).filter(|&x| (y0..y1).any(|y| dark(x, y))).collect();
            match (rows.first(), rows.last(), cols.first(), cols.last()) {
                (Some(&t), Some(&b), Some(&a), Some(&z)) => {
                    (c, [a as f32, t as f32, (z + 1) as f32, (b + 1) as f32])
                }
                _ => (c, [l, bbox[1], r.max(l + 1.0), bbox[3]]),
            }
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// 假讲义：每行若干个 30×34 的黑块当字，块间 10 像素，行距 70；带一点渐变阴影。
    pub fn page(rows: &[usize]) -> (Vec<u8>, u32, u32, Vec<Vec<[f32; 4]>>) {
        let (w, h) = (900u32, 120 + rows.len() as u32 * 70);
        let mut px: Vec<u8> = (0..w * h).map(|i| (235 - (i % w) * 50 / w) as u8).collect();
        let mut boxes = Vec::new();
        for (r, &n) in rows.iter().enumerate() {
            let y = 60 + r as u32 * 70;
            let mut line = Vec::new();
            for k in 0..n as u32 {
                let x = 80 + k * 40;
                for yy in y..y + 34 {
                    for xx in x..x + 30 {
                        // 中间留一道白缝，像左右结构的字
                        if xx != x + 15 {
                            px[(yy * w + xx) as usize] = 30;
                        }
                    }
                }
                line.push([x as f32, y as f32, (x + 30) as f32, (y + 34) as f32]);
            }
            boxes.push(line);
        }
        // 一条横线（下划线）不算字
        for xx in 60..840 {
            px[((h - 30) * w + xx) as usize] = 20;
        }
        (px, w, h, boxes)
    }

    /// 碎花纹、草地这样的图能找出几千「行」，以前要将近两分钟，还停不下来。
    #[test]
    fn busy_texture_is_quick_and_can_be_stopped() {
        let (w, h) = (1600u32, 1200u32);
        let mut px = vec![230u8; (w * h) as usize];
        let mut s = 7u32;
        for y in (0..h - 10).step_by(13) {
            for x in (0..w - 10).step_by(13) {
                s = s.wrapping_mul(1103515245).wrapping_add(12345);
                if (s >> 24).is_multiple_of(3) {
                    continue;
                }
                let (x, y) = (x + (s >> 16) % 4, y + (s >> 20) % 4);
                (0..25).for_each(|k| px[((y + k / 5) * w + x + k % 5) as usize] = 40);
            }
        }
        let g = Gray { px: &px, w, h };
        let t = std::time::Instant::now();
        assert!(find_regions(&g).len() > 1000);
        assert!(t.elapsed().as_secs() < 20, "{:?}", t.elapsed());
        let n = std::cell::Cell::new(0);
        assert!(find_regions_until(&g, &|| n.replace(n.get() + 1) > 30).is_none());
        assert!(n.get() < 40);
    }

    #[test]
    fn finds_lines_in_reading_order_and_skips_rules() {
        let (px, w, h, truth) = page(&[8, 5, 12]);
        let g = Gray { px: &px, w, h };
        let ls = find_lines(&g);
        assert_eq!(ls.len(), 3, "{ls:?}");
        for (l, t) in ls.iter().zip(&truth) {
            let (a, b) = (t[0], t[t.len() - 1]);
            assert!(
                (l[0] - a[0]).abs() < 6.0 && (l[2] - b[2]).abs() < 6.0,
                "{l:?} vs {a:?}..{b:?}"
            );
            assert!((l[1] - a[1]).abs() < 6.0 && (l[3] - a[3]).abs() < 6.0);
        }
    }

    #[test]
    fn vertical_columns_are_told_from_rows() {
        // 4 列、每列 10 个字：上下挨着，左右隔开
        let draw = |dx: u32, dy: u32, nx: u32, ny: u32| {
            let (w, h) = (900u32, 900u32);
            let mut px = vec![245u8; (w * h) as usize];
            for (i, j) in (0..nx).flat_map(|i| (0..ny).map(move |j| (i, j))) {
                for (y, x) in (0..50).flat_map(|y| (0..50).map(move |x| (y, x))) {
                    if x % 12 < 5 || y % 12 < 5 {
                        px[((60 + j * dy + y) * w + 60 + i * dx + x) as usize] = 30;
                    }
                }
            }
            (px, w, h)
        };
        let told = |(px, w, h): (Vec<u8>, u32, u32)| {
            let g = Gray { px: &px, w, h };
            looks_vertical(&g, &find_regions(&g))
        };
        assert!(told(draw(140, 64, 4, 10)), "竖排");
        assert!(!told(draw(62, 100, 12, 7)), "横排");
        assert!(!told(draw(140, 140, 4, 5)), "表格里一格一个字，上下也隔得开");
        let (px, w, h, _) = page(&[8, 5, 12, 9, 10]);
        assert!(!told((px, w, h)));
    }

    #[test]
    fn inline_fractions_stay_in_their_line() {
        // 一行 10 个字，第 5、8 个位置上方是分子、下方是分母（小字），中间一道分数线
        let (mut px, w, h, truth) = page(&[10, 6]);
        let mut fill = |x0: u32, y0: u32, x1: u32, y1: u32| {
            for yy in y0..y1 {
                for xx in x0..x1 {
                    px[(yy * w + xx) as usize] = 30;
                }
            }
        };
        let y = 60;
        for x in [80 + 4 * 40, 80 + 7 * 40] {
            fill(x + 6, y - 26, x + 24, y - 6);
            fill(x, y + 16, x + 30, y + 18);
            fill(x + 6, y + 40, x + 24, y + 60);
        }
        let g = Gray { px: &px, w, h };
        let ls = find_lines(&g);
        assert_eq!(ls.len(), 2, "{ls:?}");
        assert!(ls[0][1] < y as f32 - 20.0 && ls[0][3] > y as f32 + 55.0, "{:?}", ls[0]);
        assert!((ls[1][1] - truth[1][0][1]).abs() < 6.0);

        // 一根长横线从一行字中间穿过：行框只框字，不连上整根线
        let (mut px, w, h, truth) = page(&[3]);
        for xx in 20..880 {
            for yy in 76..79 {
                px[(yy * w + xx) as usize] = 30;
            }
        }
        let ls = find_lines(&Gray { px: &px, w, h });
        assert_eq!(ls.len(), 1, "{ls:?}");
        assert!(ls[0][0] > truth[0][0][0] - 8.0 && ls[0][2] < truth[0][2][2] + 8.0, "{ls:?}");
        assert!((ls[0][1] - truth[0][0][1]).abs() < 6.0 && (ls[0][3] - truth[0][0][3]).abs() < 6.0, "{ls:?}");

        // 整行宽的拼音不并进下面那行
        let (mut px, w, h, _) = page(&[8, 8]);
        for k in 0..8u32 {
            let x = 80 + k * 40;
            for yy in 108..122 {
                for xx in x + 4..x + 26 {
                    px[(yy * w + xx) as usize] = 30;
                }
            }
        }
        assert_eq!(find_lines(&Gray { px: &px, w, h }).len(), 3);
    }

    /// 画布：黑块和线。
    struct Pad {
        px: Vec<u8>,
        w: u32,
        h: u32,
    }

    impl Pad {
        fn new(w: u32, h: u32) -> Pad {
            Pad { px: vec![245; (w * h) as usize], w, h }
        }
        fn fill(&mut self, x0: u32, y0: u32, x1: u32, y1: u32) {
            for y in y0..y1.min(self.h) {
                self.px[(y * self.w + x0) as usize..(y * self.w + x1.min(self.w)) as usize].fill(30);
            }
        }
        /// `n` 个 `s × s` 的字，字距 `s/4`。
        fn word(&mut self, x: u32, y: u32, n: u32, s: u32) {
            for k in 0..n {
                let x = x + k * (s + s / 4);
                self.fill(x, y, x + s / 2 - 1, y + s);
                self.fill(x + s / 2 + 1, y, x + s, y + s);
            }
        }
        fn frame(&mut self, x0: u32, y0: u32, x1: u32, y1: u32) {
            self.fill(x0, y0, x1, y0 + 2);
            self.fill(x0, y1 - 2, x1, y1);
            self.fill(x0, y0, x0 + 2, y1);
            self.fill(x1 - 2, y0, x1, y1);
        }
        fn gray(&self) -> Gray<'_> {
            Gray { px: &self.px, w: self.w, h: self.h }
        }
    }

    /// 流程图、插图：框线和连线不把上下好几行字串成一「行」。
    #[test]
    fn drawings_do_not_chain_rows_together() {
        let mut p = Pad::new(700, 900);
        let mut truth = Vec::new();
        for r in 0..6u32 {
            let y = 40 + r * 130;
            for x in [60u32, 380] {
                p.frame(x, y, x + 240, y + 60);
                p.word(x + 30, y + 16, 6, 24);
                truth.push([x as f32 + 30.0, y as f32 + 16.0, x as f32 + 204.0, y as f32 + 40.0]);
                // 框之间断成几截的竖线，挨着旁边的小字
                for k in 0..5 {
                    p.fill(x + 120, y + 62 + k * 14, x + 122, y + 72 + k * 14);
                }
                p.word(x + 132, y + 84, 1, 24);
            }
        }
        let ls = find_lines(&p.gray());
        assert!(ls.iter().all(|l| l[3] - l[1] < 60.0), "有的行高得不像字：{ls:?}");
        for t in &truth {
            assert!(ls.iter().any(|l| (l[0] - t[0]).abs() < 8.0 && (l[1] - t[1]).abs() < 8.0 && (l[2] - t[2]).abs() < 8.0 && (l[3] - t[3]).abs() < 8.0), "少了 {t:?}：{ls:?}");
        }
    }

    /// 斜着写的一行：给出角度，逐字切开后每个字落在原来的位置。
    #[test]
    fn slanted_rows_come_out_with_their_angle() {
        for deg in [-32.0f32, -12.0, 15.0, 40.0] {
            let mut p = Pad::new(900, 900);
            // 上下各一行平的
            p.word(60, 40, 10, 32);
            p.word(60, 820, 10, 32);
            let (s, c) = deg.to_radians().sin_cos();
            let (cx, cy) = (450.0f32, 450.0f32);
            for y in 0..900u32 {
                for x in 0..900u32 {
                    let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
                    let (u, v) = (dx * c + dy * s + 156.0, -dx * s + dy * c + 16.0);
                    if (0.0..32.0).contains(&v) && (0.0..312.0).contains(&u) && u % 40.0 < 32.0 && !(15.0..17.0).contains(&(u % 40.0)) {
                        p.px[(y * 900 + x) as usize] = 30;
                    }
                }
            }
            let rs = find_regions(&p.gray());
            assert_eq!(rs.len(), 3, "{deg}: {rs:?}");
            assert!(rs[0].slant.is_none() && rs[2].slant.is_none());
            let s = rs[1].slant.expect("中间那行是斜的");
            assert!((s.deg - deg).abs() < 3.0, "{deg} 量成 {}", s.deg);
            assert!((s.c[0] - cx).abs() < 6.0 && (s.c[1] - cy).abs() < 6.0, "{s:?}");
            assert!((s.len - 312.0).abs() < 24.0 && (s.h - 32.0).abs() < 14.0, "{s:?}");
            let cs = split_slanted(&p.gray(), &s, "一二三四五六七八");
            assert_eq!(cs.len(), 8);
            for (k, (_, b)) in cs.iter().enumerate() {
                let m = s.to_line([(b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0]);
                assert!((m[0] - (s.len / 2.0 - 156.0 + 16.0 + 40.0 * k as f32)).abs() < 8.0, "{deg} 第 {k} 个字在 {m:?}");
            }
        }
    }

    #[test]
    fn splits_chars_on_gaps() {
        let (px, w, h, truth) = page(&[6]);
        let g = Gray { px: &px, w, h };
        let l = find_lines(&g)[0];
        let cs = split_chars(&g, l, "床前 明月光");
        assert_eq!(cs.len(), 5);
        // 空格那格墨还在，所以只看前两个和最后一个对得上
        for (c, t) in [
            (&cs[0], truth[0][0]),
            (&cs[1], truth[0][1]),
            (&cs[4], truth[0][5]),
        ] {
            assert!(
                (c.1[0] - t[0]).abs() < 8.0 && (c.1[2] - t[2]).abs() < 8.0,
                "{c:?} vs {t:?}"
            );
        }
        let cs = split_chars(&g, l, "床前明月光啊");
        for (c, t) in cs.iter().zip(&truth[0]) {
            assert!(
                (c.1[0] - t[0]).abs() < 5.0 && (c.1[2] - t[2]).abs() < 5.0,
                "{c:?} vs {t:?}"
            );
            assert!((c.1[1] - t[1]).abs() < 2.0 && (c.1[3] - t[3]).abs() < 2.0);
        }
    }
}
