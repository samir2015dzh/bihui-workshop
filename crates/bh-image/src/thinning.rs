//! 单线字 / 中心线页签：
//! 灰度阈值二值化 → Zhang-Suen 形态学骨架细化 → 端点/交叉点感知折线追踪 → 平滑 + RDP 简化。

use bh_svg::Path;
use serde::{Deserialize, Serialize};

use crate::{slider_map, RasterCanvas};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThinningOpts {
    /// 平滑路径滑块（0..=20，默认 5）。
    pub slider_smooth: i32,
    /// 简化路径滑块（0..=1000，默认 1）。
    pub slider_optimize: i32,
    /// 灰度阈值滑块（0..=100，默认 30）。
    pub slider_threshold: i32,
}

impl Default for ThinningOpts {
    fn default() -> Self {
        ThinningOpts {
            slider_smooth: 5,
            slider_optimize: 1,
            slider_threshold: 30,
        }
    }
}

/// 二值化：`gray <= threshold` 记为前景 `1`，其余为 `0`（边框留 1 像素空白便于 Zhang-Suen 邻域访问）。
pub fn binarize(img: &RasterCanvas, threshold: u8) -> Vec<u8> {
    let mut bin = vec![0u8; img.width * img.height];
    if img.width < 3 || img.height < 3 {
        return bin;
    }
    for y in 1..img.height - 1 {
        let row = y * img.width;
        for x in 1..img.width - 1 {
            if img.gray[row + x] <= threshold {
                bin[row + x] = 1;
            }
        }
    }
    bin
}

/// 这个像素在第 `pass` 个子迭代里该不该删（Zhang-Suen 的判定条件，只看 3×3 邻域）。
#[inline]
fn deletable(bin: &[u8], w: usize, idx: usize, pass: usize) -> bool {
    let p2 = bin[idx - w];
    let p3 = bin[idx - w + 1];
    let p4 = bin[idx + 1];
    let p5 = bin[idx + w + 1];
    let p6 = bin[idx + w];
    let p7 = bin[idx + w - 1];
    let p8 = bin[idx - 1];
    let p9 = bin[idx - w - 1];

    let b = p2 + p3 + p4 + p5 + p6 + p7 + p8 + p9;
    if !(2..=6).contains(&b) {
        return false;
    }
    let a = u8::from(p2 == 0 && p3 == 1)
        + u8::from(p3 == 0 && p4 == 1)
        + u8::from(p4 == 0 && p5 == 1)
        + u8::from(p5 == 0 && p6 == 1)
        + u8::from(p6 == 0 && p7 == 1)
        + u8::from(p7 == 0 && p8 == 1)
        + u8::from(p8 == 0 && p9 == 1)
        + u8::from(p9 == 0 && p2 == 1);
    if a != 1 {
        return false;
    }
    if pass == 0 {
        (p2 * p4 * p6 == 0) && (p4 * p6 * p8 == 0)
    } else {
        (p2 * p4 * p8 == 0) && (p2 * p6 * p8 == 0)
    }
}

/// Zhang-Suen 双子迭代形态学细化，输出单像素宽 8 连通骨架。
///
/// 只认 `0`/`1`。每个子迭代只复查「上次查过以后邻域里有像素被删」的点：一个点删不删只看它的
/// 3×3 邻域，邻域没变结论就不会变，所以和每轮扫整张图的结果一模一样，大图快得多。
///
/// 偶数直径的小圆点、2×2 的小块会被 Zhang-Suen 整个删光（句号、i 上的点就这么丢了），
/// 细化完再看一遍原图：哪块墨迹一个骨架点都没剩，就在它中间补一个点。
pub fn zhang_suen_skeleton(w: usize, h: usize, bin: &mut [u8]) {
    if w < 3 || h < 3 {
        return;
    }
    let orig = bin.to_vec();
    // 待查点的下标平常用 u32 存（一张 4000×4000 的大图，两份待查表要少占上百 MB），
    // 图大到 u32 装不下时才用 usize
    if w * h <= u32::MAX as usize {
        thin_with::<u32>(w, h, bin);
    } else {
        thin_with::<usize>(w, h, bin);
    }
    keep_lost_dots(w, h, &orig, bin);
}

/// 待查点下标的存法。
trait Idx: Copy {
    fn of(i: usize) -> Self;
    fn at(self) -> usize;
}

impl Idx for u32 {
    fn of(i: usize) -> Self {
        i as u32
    }
    fn at(self) -> usize {
        self as usize
    }
}

impl Idx for usize {
    fn of(i: usize) -> Self {
        i
    }
    fn at(self) -> usize {
        self
    }
}

fn thin_with<I: Idx>(w: usize, h: usize, bin: &mut [u8]) {
    // 两个子迭代判定条件不同，各记各的待查点
    let mut queued = [vec![false; w * h], vec![false; w * h]];
    let mut todo: [Vec<I>; 2] = [Vec::new(), Vec::new()];
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let idx = y * w + x;
            if bin[idx] != 0 {
                for p in 0..2 {
                    queued[p][idx] = true;
                    todo[p].push(I::of(idx));
                }
            }
        }
    }
    let mut to_clear: Vec<I> = Vec::with_capacity(1024);
    loop {
        for pass in 0..2 {
            let list = std::mem::take(&mut todo[pass]);
            to_clear.clear();
            // 先全部判完再一起删：判定都按这个子迭代开始时的样子
            for &i in &list {
                let idx = i.at();
                queued[pass][idx] = false;
                if bin[idx] != 0 && deletable(bin, w, idx, pass) {
                    to_clear.push(i);
                }
            }
            todo[pass] = list;
            todo[pass].clear();
            for &i in &to_clear {
                bin[i.at()] = 0;
            }
            // 删掉的点周围的前景点邻域变了，两个子迭代都要再查
            for &i in &to_clear {
                let idx = i.at();
                let (x, y) = (idx % w, idx / w);
                for ny in y - 1..=y + 1 {
                    for nx in x - 1..=x + 1 {
                        if nx == 0 || ny == 0 || nx + 1 >= w || ny + 1 >= h {
                            continue;
                        }
                        let n = ny * w + nx;
                        if bin[n] == 0 {
                            continue;
                        }
                        for p in 0..2 {
                            if !queued[p][n] {
                                queued[p][n] = true;
                                todo[p].push(I::of(n));
                            }
                        }
                    }
                }
            }
        }
        if todo[0].is_empty() && todo[1].is_empty() {
            break;
        }
    }
}

/// 原图里每块 8 连通的墨迹，细化后一个点都没剩的，补回最靠近它重心的那个像素。
fn keep_lost_dots(w: usize, h: usize, orig: &[u8], skel: &mut [u8]) {
    let mut seen = vec![false; w * h];
    let mut comp = Vec::new();
    let mut stack = Vec::new();
    for start in 0..w * h {
        if orig[start] == 0 || seen[start] {
            continue;
        }
        seen[start] = true;
        comp.clear();
        stack.push(start);
        let mut kept = false;
        while let Some(i) = stack.pop() {
            comp.push(i);
            kept |= skel[i] != 0;
            let (x, y) = (i % w, i / w);
            for ny in y.saturating_sub(1)..=(y + 1).min(h - 1) {
                for nx in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                    let n = ny * w + nx;
                    if orig[n] != 0 && !seen[n] {
                        seen[n] = true;
                        stack.push(n);
                    }
                }
            }
        }
        if kept {
            continue;
        }
        let n = comp.len() as f32;
        let cx = comp.iter().map(|&i| (i % w) as f32).sum::<f32>() / n;
        let cy = comp.iter().map(|&i| (i / w) as f32).sum::<f32>() / n;
        // 取块里离重心最近的像素，弯月形之类重心落在块外也不会补到空白处
        let best = comp.iter().copied().min_by(|&a, &b| {
            let d = |i: usize| ((i % w) as f32 - cx).powi(2) + ((i / w) as f32 - cy).powi(2);
            d(a).total_cmp(&d(b)).then(a.cmp(&b))
        });
        if let Some(b) = best {
            skel[b] = 1;
        }
    }
}

const DIRS8: [(isize, isize); 8] = [
    (0, -1),
    (1, 0),
    (0, 1),
    (-1, 0),
    (1, -1),
    (1, 1),
    (-1, 1),
    (-1, -1),
];

fn neighbors(w: usize, h: usize, skel: &[u8], x: usize, y: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::with_capacity(8);
    // 优先四邻域再对角，避免 L 形拐角同时连正交与斜向产生小三角重复边
    for &(dx, dy) in &DIRS8 {
        let nx = x as isize + dx;
        let ny = y as isize + dy;
        if nx >= 0 && ny >= 0 && (nx as usize) < w && (ny as usize) < h {
            let (ux, uy) = (nx as usize, ny as usize);
            if skel[uy * w + ux] != 0 {
                if dx != 0 && dy != 0 {
                    // 若对应两个正交邻点已在骨架上，跳过斜向捷径
                    let o1 = skel[y * w + ux] != 0;
                    let o2 = skel[uy * w + x] != 0;
                    if o1 || o2 {
                        continue;
                    }
                }
                out.push((ux, uy));
            }
        }
    }
    out
}

fn smooth_points(pts: &mut [[f32; 2]], iters: usize) {
    if pts.len() < 3 || iters == 0 {
        return;
    }
    let mut tmp = pts.to_vec();
    for _ in 0..iters {
        for i in 1..pts.len() - 1 {
            tmp[i][0] = 0.25 * pts[i - 1][0] + 0.5 * pts[i][0] + 0.25 * pts[i + 1][0];
            tmp[i][1] = 0.25 * pts[i - 1][1] + 0.5 * pts[i][1] + 0.25 * pts[i + 1][1];
        }
        pts.copy_from_slice(&tmp);
    }
}

/// 从单像素骨架追踪折线链，做平滑与 RDP 简化。
pub fn trace_skeleton_paths(w: usize, h: usize, skel: &[u8], smooth_iters: usize, rdp_eps: f32) -> Vec<Path> {
    let mut deg = vec![0u8; w * h];
    for y in 0..h {
        for x in 0..w {
            if skel[y * w + x] != 0 {
                deg[y * w + x] = neighbors(w, h, skel, x, y).len() as u8;
            }
        }
    }

    // 用无向边集合避免同一段链正反走两遍
    let mut visited_edges = std::collections::HashSet::<(usize, usize)>::new();
    let edge_key = |a: usize, b: usize| if a < b { (a, b) } else { (b, a) };

    let mut raw_chains: Vec<Vec<[f32; 2]>> = Vec::new();

    // 第 1 轮从端点（deg==1）和交叉点（deg>=3）出发；第 2 轮收闭合环（deg==2）
    for pass in 0..2 {
        for y in 0..h {
            for x in 0..w {
                let start = y * w + x;
                let d = deg[start];
                if d == 0 {
                    continue;
                }
                if pass == 0 && d == 2 {
                    continue;
                }
                for (nx, ny) in neighbors(w, h, skel, x, y) {
                    let next_id = ny * w + nx;
                    if !visited_edges.insert(edge_key(start, next_id)) {
                        continue;
                    }
                    let mut chain = vec![[x as f32, y as f32], [nx as f32, ny as f32]];
                    let mut prev = start;
                    let mut cur_x = nx;
                    let mut cur_y = ny;
                    loop {
                        let cur_id = cur_y * w + cur_x;
                        if cur_id == start || deg[cur_id] != 2 {
                            break;
                        }
                        let nbs = neighbors(w, h, skel, cur_x, cur_y);
                        let Some(&(qx, qy)) = nbs.iter().find(|&&(qx, qy)| qy * w + qx != prev) else {
                            break;
                        };
                        let q_id = qy * w + qx;
                        if !visited_edges.insert(edge_key(cur_id, q_id)) {
                            break;
                        }
                        chain.push([qx as f32, qy as f32]);
                        prev = cur_id;
                        cur_x = qx;
                        cur_y = qy;
                    }
                    raw_chains.push(chain);
                }
            }
        }
    }

    let mut out = Vec::with_capacity(raw_chains.len());
    for mut pts in raw_chains {
        if pts.len() < 2 {
            continue;
        }
        smooth_points(&mut pts, smooth_iters);
        let is_closed = pts.len() >= 4 && pts.first() == pts.last();
        if rdp_eps > 0.0 && is_closed {
            let start = pts[0];
            let mut best_k = pts.len() / 2;
            let mut best_d2 = -1.0_f32;
            for (k, p) in pts.iter().enumerate().take(pts.len() - 1).skip(1) {
                let dx = p[0] - start[0];
                let dy = p[1] - start[1];
                let d2 = dx * dx + dy * dy;
                if d2 > best_d2 {
                    best_d2 = d2;
                    best_k = k;
                }
            }
            let mut b1 = bh_svg::jpath::Builder::new();
            b1.move_to(pts[0][0], pts[0][1]);
            for p in &pts[1..=best_k] {
                let _ = b1.line_to(p[0], p[1]);
            }
            let mut p1 = b1.path;
            p1.simplify(rdp_eps);

            let mut b2 = bh_svg::jpath::Builder::new();
            b2.move_to(pts[best_k][0], pts[best_k][1]);
            for p in &pts[best_k + 1..] {
                let _ = b2.line_to(p[0], p[1]);
            }
            let mut p2 = b2.path;
            p2.simplify(rdp_eps);

            let mut merged = bh_svg::jpath::Builder::new();
            if p1.xy.len() >= 2 {
                merged.move_to(p1.xy[0], p1.xy[1]);
                for &[x, y] in p1.xy[2..].as_chunks::<2>().0 {
                    let _ = merged.line_to(x, y);
                }
            }
            if p2.xy.len() >= 4 {
                for &[x, y] in p2.xy[2..].as_chunks::<2>().0 {
                    let _ = merged.line_to(x, y);
                }
            }
            if merged.path.kinds.len() >= 2 {
                out.push(merged.path);
            }
            continue;
        }

        let mut b = bh_svg::jpath::Builder::new();
        b.move_to(pts[0][0], pts[0][1]);
        for p in &pts[1..] {
            let _ = b.line_to(p[0], p[1]);
        }
        let mut path = b.path;
        if rdp_eps > 0.0 {
            path.simplify(rdp_eps);
        }
        if path.kinds.len() >= 2 {
            out.push(path);
        }
    }
    out
}

/// 生成像素坐标系下的中心线刀路（四周自动垫 1 像素白边再做 Zhang-Suen 细化，避免贴边图形在图像边界残留未细化像素）。
pub fn thinning_paths(img: &RasterCanvas, opts: &ThinningOpts) -> Vec<Path> {
    if img.width == 0 || img.height == 0 {
        return Vec::new();
    }
    let thresh = slider_map(opts.slider_threshold, 0, 100, 0.0, 250.0, false).round().clamp(0.0, 254.0) as u8;
    let smooth = slider_map(opts.slider_smooth, 0, 20, 0.0, 10.0, false).round().max(0.0) as usize;
    let rdp_eps = slider_map(opts.slider_optimize, 0, 1000, 0.01, 5.0, false);

    let pw = img.width + 2;
    let ph = img.height + 2;
    let mut padded = vec![0u8; pw * ph];
    for y in 0..img.height {
        let src_row = y * img.width;
        let dst_row = (y + 1) * pw + 1;
        for x in 0..img.width {
            if img.gray[src_row + x] <= thresh {
                padded[dst_row + x] = 1;
            }
        }
    }
    let orig = padded.clone();
    zhang_suen_skeleton(pw, ph, &mut padded);
    let mut paths = trace_skeleton_paths(pw, ph, &padded, smooth, rdp_eps);
    // 追踪只走「点和点之间的线」，骨架上孤零零一个点（句号、i 上的点细化后就剩这一个）
    // 原来出不了笔。原图里这里不止一个像素才算是点，单个像素的噪点照旧不要
    for y in 1..ph - 1 {
        for x in 1..pw - 1 {
            let i = y * pw + x;
            if padded[i] == 0 || !neighbors(pw, ph, &padded, x, y).is_empty() {
                continue;
            }
            let ink = (y - 1..=y + 1)
                .flat_map(|yy| (x - 1..=x + 1).map(move |xx| yy * pw + xx))
                .filter(|&j| orig[j] != 0)
                .count();
            if ink >= 2 {
                let mut b = bh_svg::jpath::Builder::new();
                b.move_to(x as f32, y as f32);
                let _ = b.line_to(x as f32, y as f32);
                paths.push(b.path);
            }
        }
    }
    for p in &mut paths {
        p.translate(-1.0, -1.0);
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 原来每轮扫整张图的写法，留着对照。
    fn reference(w: usize, h: usize, bin: &mut [u8]) {
        let mut to_clear = Vec::new();
        loop {
            let mut changed = false;
            for pass in 0..2 {
                to_clear.clear();
                for y in 1..h - 1 {
                    for x in 1..w - 1 {
                        let idx = y * w + x;
                        if bin[idx] != 0 && deletable(bin, w, idx, pass) {
                            to_clear.push(idx);
                        }
                    }
                }
                if !to_clear.is_empty() {
                    changed = true;
                    for &idx in &to_clear {
                        bin[idx] = 0;
                    }
                }
            }
            if !changed {
                break;
            }
        }
    }

    /// 简单的伪随机数，测试可重复。
    fn rng(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    }

    #[test]
    fn queued_thinning_matches_full_scan() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        for case in 0..60 {
            let (w, h) = (8 + (rng(&mut seed) % 60) as usize, 8 + (rng(&mut seed) % 60) as usize);
            let mut img = vec![0u8; w * h];
            // 随机粗线、方块、圆、噪点叠在一起
            for _ in 0..(1 + rng(&mut seed) % 8) {
                let (cx, cy) = ((rng(&mut seed) % w as u64) as f32, (rng(&mut seed) % h as u64) as f32);
                let r = 1.0 + (rng(&mut seed) % 9) as f32;
                let kind = rng(&mut seed) % 3;
                let (dx, dy) = ((rng(&mut seed) % 21) as f32 - 10.0, (rng(&mut seed) % 21) as f32 - 10.0);
                for y in 1..h - 1 {
                    for x in 1..w - 1 {
                        let (fx, fy) = (x as f32 - cx, y as f32 - cy);
                        let on = match kind {
                            0 => fx * fx + fy * fy <= r * r,
                            1 => fx.abs() <= r && fy.abs() <= r * 0.6,
                            _ => {
                                let l = (dx * dx + dy * dy).sqrt().max(1.0);
                                (fx * dy - fy * dx).abs() / l <= r * 0.4 && (fx * dx + fy * dy).abs() / l <= l * 2.0
                            }
                        };
                        if on {
                            img[y * w + x] = 1;
                        }
                    }
                }
            }
            for _ in 0..(rng(&mut seed) % 30) {
                let (x, y) = (1 + (rng(&mut seed) % (w as u64 - 2)) as usize, 1 + (rng(&mut seed) % (h as u64 - 2)) as usize);
                img[y * w + x] ^= 1;
            }
            let mut a = img.clone();
            let mut b = img.clone();
            reference(w, h, &mut a);
            keep_lost_dots(w, h, &img, &mut a);
            zhang_suen_skeleton(w, h, &mut b);
            assert_eq!(a, b, "第 {case} 张（{w}×{h}）结果不一样");
        }
    }

    #[test]
    fn small_dots_survive_thinning() {
        let (w, h) = (40, 20);
        let mut img = vec![0u8; w * h];
        // 2×2 小块
        for (x, y) in [(5, 5), (6, 5), (5, 6), (6, 6)] {
            img[y * w + x] = 1;
        }
        // 直径 4 的小圆点
        for y in 0..h {
            for x in 0..w {
                let (fx, fy) = (x as f32 - 20.5, y as f32 - 10.5);
                if fx * fx + fy * fy <= 4.0 {
                    img[y * w + x] = 1;
                }
            }
        }
        // 原算法会把它们整个删光
        let mut old = img.clone();
        reference(w, h, &mut old);
        assert!(old.iter().all(|&v| v == 0), "原算法本来就会抹掉小点");
        let mut s = img.clone();
        zhang_suen_skeleton(w, h, &mut s);
        let left: Vec<(usize, usize)> = (0..w * h).filter(|&i| s[i] != 0).map(|i| (i % w, i / w)).collect();
        assert_eq!(left.len(), 2, "每个小点留一个像素：{left:?}");
        assert!(left.iter().all(|&(x, y)| img[y * w + x] != 0), "补的点在墨迹上");
        assert!(left.iter().any(|&(x, y)| x.abs_diff(5) <= 1 && y.abs_diff(5) <= 1));
        assert!(left.iter().any(|&(x, y)| x.abs_diff(20) <= 1 && y.abs_diff(10) <= 1));
        // 走到出刀路这一步，句号也要有一笔
        let canvas = RasterCanvas {
            width: w,
            height: h,
            gray: img.iter().map(|&v| if v != 0 { 0 } else { 255 }).collect(),
            dot_gray: Vec::new(),
            downsample_scale: 1.0,
        };
        let opts = ThinningOpts { slider_smooth: 0, slider_optimize: 0, slider_threshold: 50 };
        let paths = thinning_paths(&canvas, &opts);
        assert!(paths.len() >= 2, "两个小点都要出笔：{}", paths.len());
    }
}
