//! 边缘图：
//! 纯 Rust 二值化、杂点连通域滤除（`turdsize`）、像素格网有向裂隙边轮廓追踪与闭合多边形化。

use std::collections::VecDeque;

use bh_svg::Path;
use serde::{Deserialize, Serialize};

use crate::thinning::{binarize, zhang_suen_skeleton};
use crate::{slider_map, RasterCanvas};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EdgeOpts {
    /// 勾选「细化」时先提骨架再描边。
    pub thin_first: bool,
    /// 阈值滑块（0..=100，默认 50）。
    pub slider_threshold: i32,
    /// 去除杂点滑块（0..=10，默认 0）。
    pub slider_noise: i32,
    /// 继承自 `SvgTab` 的简化路径滑块（0..=100，默认 0）。
    pub simplify_slider: i32,
}

impl Default for EdgeOpts {
    fn default() -> Self {
        EdgeOpts {
            thin_first: false,
            slider_threshold: 50,
            slider_noise: 0,
            simplify_slider: 0,
        }
    }
}

/// 过滤面积 `<= turdsize` 的前景噪点斑块与内部孤立白洞。
pub fn despeckle_mask(w: usize, h: usize, mask: &mut [u8], turdsize: usize) {
    if turdsize == 0 || w == 0 || h == 0 {
        return;
    }
    for target_val in [1u8, 0u8] {
        let flip_val = 1 - target_val;
        let mut visited = vec![false; w * h];
        let mut queue = VecDeque::new();
        let mut comp = Vec::new();
        for sy in 0..h {
            for sx in 0..w {
                let start = sy * w + sx;
                if visited[start] || mask[start] != target_val {
                    continue;
                }
                visited[start] = true;
                queue.clear();
                comp.clear();
                let mut touches_border = false;
                queue.push_back((sx, sy));
                while let Some((x, y)) = queue.pop_front() {
                    comp.push(y * w + x);
                    if x == 0 || y == 0 || x + 1 == w || y + 1 == h {
                        touches_border = true;
                    }
                    for (dx, dy) in [(0isize, -1isize), (1, 0), (0, 1), (-1, 0)] {
                        let nx = x as isize + dx;
                        let ny = y as isize + dy;
                        if nx >= 0 && ny >= 0 && (nx as usize) < w && (ny as usize) < h {
                            let ni = ny as usize * w + nx as usize;
                            if !visited[ni] && mask[ni] == target_val {
                                visited[ni] = true;
                                queue.push_back((nx as usize, ny as usize));
                            }
                        }
                    }
                }
                // 背景外圈连通域绝不翻转；只翻转面积 <= turdsize 的前景杂点或内部小孔洞
                if comp.len() <= turdsize && !(target_val == 0 && touches_border) {
                    for &idx in &comp {
                        mask[idx] = flip_val;
                    }
                }
            }
        }
    }
}

/// 在像素顶点格网 `(0..=w) × (0..=h)` 上提取前景与背景分界的有向边并拼成闭合多边形环。
///
/// 约定前景在有向边的右侧（y 向下时：上边界向右、右边界向下、下边界向左、左边界向上），
/// 遇到四角对角接触（鞍点）采用右转规则保证不自交。
pub fn trace_mask_contours(w: usize, h: usize, mask: &[u8], simplify_eps: f32) -> Vec<Path> {
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let vw = w + 1;
    let vh = h + 1;
    // 每个格点最多 4 条出边：0=右(+x), 1=下(+y), 2=左(-x), 3=上(-y)
    let mut out_edges = vec![0u8; vw * vh];

    let fg = |x: isize, y: isize| -> bool {
        x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h && mask[y as usize * w + x as usize] != 0
    };

    for y in 0..h as isize {
        for x in 0..w as isize {
            if !fg(x, y) {
                continue;
            }
            // 上边：(x, y) -> (x+1, y)
            if !fg(x, y - 1) {
                out_edges[y as usize * vw + x as usize] |= 1 << 0;
            }
            // 右边：(x+1, y) -> (x+1, y+1)
            if !fg(x + 1, y) {
                out_edges[y as usize * vw + (x as usize + 1)] |= 1 << 1;
            }
            // 下边：(x+1, y+1) -> (x, y+1)
            if !fg(x, y + 1) {
                out_edges[(y as usize + 1) * vw + (x as usize + 1)] |= 1 << 2;
            }
            // 左边：(x, y+1) -> (x, y)
            if !fg(x - 1, y) {
                out_edges[(y as usize + 1) * vw + x as usize] |= 1 << 3;
            }
        }
    }

    let step_dir = |vx: usize, vy: usize, dir: u8| -> (usize, usize) {
        match dir {
            0 => (vx + 1, vy),
            1 => (vx, vy + 1),
            2 => (vx - 1, vy),
            _ => (vx, vy - 1),
        }
    };

    let eps = simplify_eps.max(0.25);
    let mut paths = Vec::new();

    for sy in 0..vh {
        for sx in 0..vw {
            while out_edges[sy * vw + sx] != 0 {
                let mut dir = out_edges[sy * vw + sx].trailing_zeros() as u8;
                out_edges[sy * vw + sx] &= !(1 << dir);

                let mut ring: Vec<[f32; 2]> = vec![[sx as f32, sy as f32]];
                let (mut cx, mut cy) = step_dir(sx, sy, dir);

                while !(cx == sx && cy == sy) {
                    let mask_here = out_edges[cy * vw + cx];
                    if mask_here == 0 {
                        break;
                    }
                    // 右转优先：(dir + 1) % 4 -> dir -> (dir + 3) % 4 -> (dir + 2) % 4
                    let mut chosen = dir;
                    for cand in [(dir + 1) & 3, dir, (dir + 3) & 3, (dir + 2) & 3] {
                        if (mask_here & (1 << cand)) != 0 {
                            chosen = cand;
                            break;
                        }
                    }
                    out_edges[cy * vw + cx] &= !(1 << chosen);
                    if chosen != dir {
                        ring.push([cx as f32, cy as f32]);
                        dir = chosen;
                    }
                    let (nx, ny) = step_dir(cx, cy, dir);
                    cx = nx;
                    cy = ny;
                }

                if ring.len() < 3 {
                    continue;
                }
                // 先把楼梯状正交边做一次中点柔化消除锯齿角，再用 RDP 多边形化
                let n = ring.len();
                let mut mid_ring = Vec::with_capacity(n + 1);
                for i in 0..n {
                    let a = ring[i];
                    let b = ring[(i + 1) % n];
                    let seg_len = (b[0] - a[0]).hypot(b[1] - a[1]);
                    if seg_len <= 2.0 {
                        mid_ring.push([0.5 * (a[0] + b[0]), 0.5 * (a[1] + b[1])]);
                    } else {
                        mid_ring.push(a);
                    }
                }
                if mid_ring.len() < 3 {
                    continue;
                }
                // 找到距离起点欧氏距离最远的对径点 `best_k`，拆成两段开折线分别做 RDP 再合拢，
                // 避免首尾重合（`ax == bx`）时 `bh_svg::rdp` 只看水平距离把细窄竖直笔画整条消掉。
                let first = mid_ring[0];
                let mut best_k = mid_ring.len() / 2;
                let mut best_d2 = -1.0_f32;
                for (k, pt) in mid_ring.iter().enumerate().skip(1) {
                    let dx = pt[0] - first[0];
                    let dy = pt[1] - first[1];
                    let d2 = dx * dx + dy * dy;
                    if d2 > best_d2 {
                        best_d2 = d2;
                        best_k = k;
                    }
                }
                let simp_chain = |slice: &[[f32; 2]]| -> Vec<[f32; 2]> {
                    let mut b = bh_svg::jpath::Builder::new();
                    b.move_to(slice[0][0], slice[0][1]);
                    for pt in &slice[1..] {
                        let _ = b.line_to(pt[0], pt[1]);
                    }
                    let mut sp = b.path;
                    sp.simplify(eps);
                    sp.xy.as_chunks::<2>().0.to_vec()
                };
                let mut second_in = mid_ring[best_k..].to_vec();
                second_in.push(first);
                let h1 = simp_chain(&mid_ring[..=best_k]);
                let h2 = simp_chain(&second_in);

                let mut builder = bh_svg::jpath::Builder::new();
                if let Some(&p0) = h1.first() {
                    builder.move_to(p0[0], p0[1]);
                    for pt in h1.iter().skip(1).chain(h2.iter().skip(1)) {
                        let _ = builder.line_to(pt[0], pt[1]);
                    }
                }
                let mut p = builder.path;
                if p.kinds.len() >= 3 {
                    let (x0, y0) = (p.xy[0], p.xy[1]);
                    let len_xy = p.xy.len();
                    if (p.xy[len_xy - 2] - x0).hypot(p.xy[len_xy - 1] - y0) > 1e-4 {
                        p.kinds.push(bh_svg::LINE);
                        p.xy.push(x0);
                        p.xy.push(y0);
                    }
                    paths.push(p);
                }
            }
        }
    }
    paths
}

/// 生成像素坐标系下的边缘轮廓闭合路径。
pub fn edge_paths(img: &RasterCanvas, opts: &EdgeOpts) -> Vec<Path> {
    if img.width == 0 || img.height == 0 {
        return Vec::new();
    }
    let thresh = slider_map(opts.slider_threshold, 0, 100, 0.0, 255.0, false).round().clamp(1.0, 254.0) as u8;
    let mut mask = if opts.thin_first {
        let pw = img.width + 2;
        let ph = img.height + 2;
        let mut padded = RasterCanvas {
            width: pw,
            height: ph,
            gray: vec![255u8; pw * ph],
            dot_gray: Vec::new(),
            downsample_scale: 1.0,
        };
        for y in 0..img.height {
            let s = y * img.width;
            let d = (y + 1) * pw + 1;
            padded.gray[d..d + img.width].copy_from_slice(&img.gray[s..s + img.width]);
        }
        let mut sk = binarize(&padded, thresh);
        zhang_suen_skeleton(pw, ph, &mut sk);
        let mut unpad = vec![0u8; img.width * img.height];
        for y in 0..img.height {
            let s = (y + 1) * pw + 1;
            let d = y * img.width;
            unpad[d..d + img.width].copy_from_slice(&sk[s..s + img.width]);
        }
        unpad
    } else {
        img.gray.iter().map(|&g| u8::from(g < thresh)).collect()
    };
    let turdsize = opts.slider_noise.max(0) as usize;
    despeckle_mask(img.width, img.height, &mut mask, turdsize);

    let rdp_eps = bh_svg::simplify_from_slider(opts.simplify_slider).max(0.35);
    trace_mask_contours(img.width, img.height, &mask, rdp_eps)
}
