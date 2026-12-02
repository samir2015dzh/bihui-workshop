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

/// Zhang-Suen 双子迭代形态学细化，输出单像素宽 8 连通骨架。
pub fn zhang_suen_skeleton(w: usize, h: usize, bin: &mut [u8]) {
    if w < 3 || h < 3 {
        return;
    }
    let mut to_clear = Vec::with_capacity(1024);
    loop {
        let mut changed = false;
        for pass in 0..2 {
            to_clear.clear();
            for y in 1..h - 1 {
                let row = y * w;
                for x in 1..w - 1 {
                    let idx = row + x;
                    if bin[idx] == 0 {
                        continue;
                    }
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
                        continue;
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
                        continue;
                    }
                    let cond = if pass == 0 {
                        (p2 * p4 * p6 == 0) && (p4 * p6 * p8 == 0)
                    } else {
                        (p2 * p4 * p8 == 0) && (p2 * p6 * p8 == 0)
                    };
                    if cond {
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
    zhang_suen_skeleton(pw, ph, &mut padded);
    let mut paths = trace_skeleton_paths(pw, ph, &padded, smooth, rdp_eps);
    for p in &mut paths {
        p.translate(-1.0, -1.0);
    }
    paths
}
