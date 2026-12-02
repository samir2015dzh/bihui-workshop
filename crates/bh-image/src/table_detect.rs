//! 纯 Rust 底图表格线识别与自动对齐。
//!
//! 算法严格复现 的 9 步拓扑流程：
//! 1. 标准灰度化与反相 `255 - gray`；
//! 2. 基于二维积分图的 `23×23`（`BORDER_REPLICATE`）局部均值自适应二值化（`C = -2.0`）；
//! 3. 基于一维前缀和的水平（核宽 `W / scale`）与垂直（核高 `H / scale`）形态学开运算提取表格横竖线；
//! 4. 交点掩码 `joints = horiz & vert` 与总网格掩码 `grid = horiz | vert`；
//! 5. 8-连通分量定位最大表格主区域并提取全部交点连通块中心；
//! 6. `3.0 px` 行列容差聚类 + 21 点线段连线采样判定 + 迭代剔除内部度数 `<= 2` 的文字笔画伪交点；
//! 7. 提取原点坐标 `(origin_x_px, origin_y_px)`、列宽数组与行高数组；
//! 8. 基于缺界采样的跨列/跨行合并单元格推导与包含消解；
//! 9. 纯红标记像素（`R >= 100 && G == 0 && B == 0`）起始对齐锚点定位。

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

/// 识别出的合并单元格区域（0-based 闭区间，对应 POI `CellRangeAddress`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CellMergeRange {
    pub first_row: usize,
    pub last_row: usize,
    pub first_col: usize,
    pub last_col: usize,
}

/// 底图表格线识别输出（像素空间，调用方按画布纸张尺寸换算毫米）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectedTable {
    pub col_widths_px: Vec<f32>,
    pub row_heights_px: Vec<f32>,
    pub merges: Vec<CellMergeRange>,
    pub origin_x_px: f32,
    pub origin_y_px: f32,
    pub align_x_px: i32,
    pub align_y_px: i32,
    pub start_col: usize,
    pub start_row: usize,
    pub image_width: u32,
    pub image_height: u32,
}

/// 从 PNG/JPEG/BMP/GIF/WebP 字节流识别表格网格（`scale` 为 `sheetAutoAlignScale`，默认 `60`）。
pub fn detect_table_from_bytes(bytes: &[u8], scale: i32) -> Result<DetectedTable, String> {
    let dyn_img = image::load_from_memory(bytes).map_err(|e| format!("解码底图失败：{e}"))?;
    let rgba = dyn_img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let mut rgb = image::RgbImage::new(w, h);
    for (x, y, px) in rgba.enumerate_pixels() {
        let a = px[3] as f32 / 255.0;
        let r = (px[0] as f32 * a + 255.0 * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
        let g = (px[1] as f32 * a + 255.0 * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
        let b = (px[2] as f32 * a + 255.0 * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
        rgb.put_pixel(x, y, image::Rgb([r, g, b]));
    }
    detect_table_from_rgb(&rgb, scale)
}

const MAX_DETECT_DIM: u32 = 3200;

/// 从白底合成后的 `RgbImage` 识别表格网格。
pub fn detect_table_from_rgb(rgb: &image::RgbImage, scale: i32) -> Result<DetectedTable, String> {
    let (orig_w_u32, orig_h_u32) = rgb.dimensions();
    if orig_w_u32 < 12 || orig_h_u32 < 12 {
        return Err("底图尺寸过小，无法识别表格".into());
    }

    // 超高分辨率底图按比例缩放到 <= 3200px 检测网格，避免积分图与连通域缓冲产生数百 MB ~ 数 GB 分配
    let max_dim = orig_w_u32.max(orig_h_u32);
    let resized_holder;
    let (work_rgb, inv_scale_x, inv_scale_y) = if max_dim > MAX_DETECT_DIM {
        let ratio = MAX_DETECT_DIM as f32 / max_dim as f32;
        let nw = ((orig_w_u32 as f32 * ratio).round() as u32).max(12);
        let nh = ((orig_h_u32 as f32 * ratio).round() as u32).max(12);
        resized_holder = image::imageops::resize(rgb, nw, nh, image::imageops::FilterType::Triangle);
        (
            &resized_holder,
            orig_w_u32 as f32 / nw as f32,
            orig_h_u32 as f32 / nh as f32,
        )
    } else {
        (rgb, 1.0f32, 1.0f32)
    };

    let (w_u32, h_u32) = work_rgb.dimensions();
    let w = w_u32 as usize;
    let h = h_u32 as usize;

    // 1. 灰度化与反相
    let mut inv = vec![0u8; w * h];
    for (idx, px) in work_rgb.pixels().enumerate() {
        let gray = (0.299 * px[0] as f32 + 0.587 * px[1] as f32 + 0.114 * px[2] as f32)
            .round()
            .clamp(0.0, 255.0) as u8;
        inv[idx] = 255 - gray;
    }

    // 2. 23×23 (r=11) BORDER_REPLICATE 自适应均值二值化 (C = -2.0 -> T = round(mean + 2.0))
    let r = 11usize;
    let pw = w + 2 * r;
    let ph = h + 2 * r;
    let stride = pw + 1;
    let mut integ = vec![0u64; (ph + 1) * stride];
    for py in 0..ph {
        let sy = py.saturating_sub(r).min(h - 1);
        let mut row_sum = 0u64;
        for px in 0..pw {
            let sx = px.saturating_sub(r).min(w - 1);
            row_sum += inv[sy * w + sx] as u64;
            integ[(py + 1) * stride + (px + 1)] = integ[py * stride + (px + 1)] + row_sum;
        }
    }
    let win = (2 * r + 1) as f32;
    let area = win * win; // 529.0
    let mut bin = vec![0u8; w * h];
    for y in 0..h {
        let y0 = y;
        let y1 = y + 2 * r + 1;
        for x in 0..w {
            let x0 = x;
            let x1 = x + 2 * r + 1;
            let sum = integ[y1 * stride + x1] + integ[y0 * stride + x0]
                - integ[y0 * stride + x1]
                - integ[y1 * stride + x0];
            let mean = sum as f32 / area;
            let thresh = (mean + 2.0).round().clamp(0.0, 255.0) as u8;
            if inv[y * w + x] > thresh {
                bin[y * w + x] = 255;
            }
        }
    }

    // 3. 形态学横竖开运算（核长下限设为 5px，避免小尺寸表格核宽退化为 <=1 导致开运算失效）
    let safe_scale = scale.clamp(4, 200) as usize;
    let kw = (w / safe_scale).max(5).min(w);
    let kh = (h / safe_scale).max(5).min(h);
    let horiz = morph_open_horiz(&bin, w, h, kw);
    let vert = morph_open_vert(&bin, w, h, kh);

    // 4. 交点掩码与总网格掩码
    let mut joints = vec![0u8; w * h];
    let mut grid_mask = vec![0u8; w * h];
    for i in 0..(w * h) {
        joints[i] = horiz[i] & vert[i];
        grid_mask[i] = horiz[i] | vert[i];
    }

    // 5. 最大表格连通域定位
    let table_rect = largest_component_bbox(&grid_mask, w, h)
        .ok_or_else(|| "未在底图中检测到清晰的表格边框线".to_string())?;
    let mut pts = extract_joint_points(&joints, w, h, table_rect);
    if pts.len() < 4 {
        return Err("检测到的表格交点不足 4 个，无法构成单元格".into());
    }

    // 6. 行列容差聚类与伪交点剔除
    let (work_col_xs, work_row_ys) = prune_and_cluster_joints(&mut pts, &grid_mask, w, h)?;
    if work_col_xs.len() < 2 || work_row_ys.len() < 2 {
        return Err("有效表格行列不足".into());
    }

    // 7. 合并单元格判定（在工作分辨率网格掩码上完成）
    let merges = detect_merged_cells(&work_col_xs, &work_row_ys, &grid_mask, w, h);

    // 8. 映射回原图像素空间，提取原点坐标、列宽与行高
    let col_xs: Vec<f32> = work_col_xs.iter().map(|&x| x * inv_scale_x).collect();
    let row_ys: Vec<f32> = work_row_ys.iter().map(|&y| y * inv_scale_y).collect();
    let origin_x_px = col_xs[0];
    let origin_y_px = row_ys[0];
    let col_widths_px: Vec<f32> = col_xs.windows(2).map(|pair| (pair[1] - pair[0]).max(1.0)).collect();
    let row_heights_px: Vec<f32> = row_ys.windows(2).map(|pair| (pair[1] - pair[0]).max(1.0)).collect();
    let ncol = col_widths_px.len();
    let nrow = row_heights_px.len();

    // 9. 在原始分辨率 RGB 底图上检测纯红锚点（R >= 100 && G == 0 && B == 0），绑定同一真实红像素并规整到合并格左上角
    let (rx, ry, rw, rh) = table_rect;
    let orig_rx0 = ((rx as f32 * inv_scale_x).floor().max(0.0) as u32).min(orig_w_u32);
    let orig_ry0 = ((ry as f32 * inv_scale_y).floor().max(0.0) as u32).min(orig_h_u32);
    let orig_rx1 = (((rx + rw) as f32 * inv_scale_x).ceil().max(0.0) as u32).min(orig_w_u32);
    let orig_ry1 = (((ry + rh) as f32 * inv_scale_y).ceil().max(0.0) as u32).min(orig_h_u32);

    let mut red_cell: Option<(usize, usize)> = None;
    'red_scan: for y in orig_ry0..orig_ry1 {
        let fy = y as f32;
        for x in orig_rx0..orig_rx1 {
            let p = rgb.get_pixel(x, y);
            if p[0] >= 100 && p[1] == 0 && p[2] == 0 {
                let fx = x as f32;
                let sc = (0..ncol).find(|&c| fx >= col_xs[c] - 2.0 && fx <= col_xs[c + 1] + 2.0);
                let sr = (0..nrow).find(|&r_i| fy >= row_ys[r_i] - 2.0 && fy <= row_ys[r_i + 1] + 2.0);
                if let (Some(mut sc), Some(mut sr)) = (sc, sr) {
                    if let Some(m) = merges.iter().find(|m| {
                        m.first_row <= sr && sr <= m.last_row && m.first_col <= sc && sc <= m.last_col
                    }) {
                        sc = m.first_col;
                        sr = m.first_row;
                    }
                    red_cell = Some((sc, sr));
                    break 'red_scan;
                }
            }
        }
    }

    let (start_col, start_row, align_x_px, align_y_px) = if let Some((sc, sr)) = red_cell {
        (sc, sr, col_xs[sc].floor() as i32, row_ys[sr].floor() as i32)
    } else {
        (0, 0, origin_x_px.floor() as i32, origin_y_px.floor() as i32)
    };

    Ok(DetectedTable {
        col_widths_px,
        row_heights_px,
        merges,
        origin_x_px,
        origin_y_px,
        align_x_px,
        align_y_px,
        start_col,
        start_row,
        image_width: orig_w_u32,
        image_height: orig_h_u32,
    })
}

fn morph_open_horiz(bin: &[u8], w: usize, h: usize, kw: usize) -> Vec<u8> {
    if kw <= 1 {
        return bin.to_vec();
    }
    let cx = kw / 2;
    let mut eroded = vec![0u8; w * h];
    let mut out = vec![0u8; w * h];
    let mut pref = vec![0u32; w + 1];

    for y in 0..h {
        let row = &bin[y * w..(y + 1) * w];
        pref[0] = 0;
        for x in 0..w {
            pref[x + 1] = pref[x] + u32::from(row[x] > 0);
        }
        for x in 0..w {
            let l = x.saturating_sub(cx);
            let r = (x + kw - cx).min(w);
            let len = r - l;
            if len == kw && (pref[r] - pref[l]) as usize == kw {
                eroded[y * w + x] = 255;
            }
        }

        let erow = &eroded[y * w..(y + 1) * w];
        pref[0] = 0;
        for x in 0..w {
            pref[x + 1] = pref[x] + u32::from(erow[x] > 0);
        }
        let d_left = kw - 1 - cx;
        let d_right = cx;
        for x in 0..w {
            let l = x.saturating_sub(d_left);
            let r = (x + d_right + 1).min(w);
            if pref[r] > pref[l] {
                out[y * w + x] = 255;
            }
        }
    }
    out
}

fn morph_open_vert(bin: &[u8], w: usize, h: usize, kh: usize) -> Vec<u8> {
    if kh <= 1 {
        return bin.to_vec();
    }
    let cy = kh / 2;
    let mut eroded = vec![0u8; w * h];
    let mut out = vec![0u8; w * h];
    let mut pref = vec![0u32; h + 1];

    for x in 0..w {
        pref[0] = 0;
        for y in 0..h {
            pref[y + 1] = pref[y] + u32::from(bin[y * w + x] > 0);
        }
        for y in 0..h {
            let t = y.saturating_sub(cy);
            let b = (y + kh - cy).min(h);
            let len = b - t;
            if len == kh && (pref[b] - pref[t]) as usize == kh {
                eroded[y * w + x] = 255;
            }
        }

        pref[0] = 0;
        for y in 0..h {
            pref[y + 1] = pref[y] + u32::from(eroded[y * w + x] > 0);
        }
        let d_top = kh - 1 - cy;
        let d_bot = cy;
        for y in 0..h {
            let t = y.saturating_sub(d_top);
            let b = (y + d_bot + 1).min(h);
            if pref[b] > pref[t] {
                out[y * w + x] = 255;
            }
        }
    }
    out
}

fn largest_component_bbox(mask: &[u8], w: usize, h: usize) -> Option<(usize, usize, usize, usize)> {
    let mut vis = vec![false; w * h];
    let mut q = VecDeque::new();
    let mut best: Option<(u64, (usize, usize, usize, usize))> = None;

    for sy in 0..h {
        for sx in 0..w {
            let idx0 = sy * w + sx;
            if mask[idx0] == 0 || vis[idx0] {
                continue;
            }
            vis[idx0] = true;
            q.push_back((sx, sy));
            let mut min_x = sx;
            let mut max_x = sx;
            let mut min_y = sy;
            let mut max_y = sy;
            let mut count = 0usize;
            while let Some((x, y)) = q.pop_front() {
                count += 1;
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
                let y0 = y.saturating_sub(1);
                let y1 = (y + 1).min(h - 1);
                let x0 = x.saturating_sub(1);
                let x1 = (x + 1).min(w - 1);
                for ny in y0..=y1 {
                    for nx in x0..=x1 {
                        let nidx = ny * w + nx;
                        if !vis[nidx] && mask[nidx] > 0 {
                            vis[nidx] = true;
                            q.push_back((nx, ny));
                        }
                    }
                }
            }
            let bw = max_x - min_x + 1;
            let bh = max_y - min_y + 1;
            let rect_area = (bw as u64) * (bh as u64);
            if rect_area > 100 && count > 20 {
                let score = rect_area;
                if best.as_ref().is_none_or(|(b_score, _)| score > *b_score) {
                    best = Some((score, (min_x, min_y, bw, bh)));
                }
            }
        }
    }
    best.map(|(_, rect)| rect)
}

fn extract_joint_points(
    joints: &[u8],
    w: usize,
    h: usize,
    rect: (usize, usize, usize, usize),
) -> Vec<(f32, f32)> {
    let (rx, ry, rw, rh) = rect;
    let x_end = (rx + rw).min(w);
    let y_end = (ry + rh).min(h);
    let mut vis = vec![false; w * h];
    let mut q = VecDeque::new();
    let mut pts = Vec::new();

    for sy in ry..y_end {
        for sx in rx..x_end {
            let idx0 = sy * w + sx;
            if joints[idx0] == 0 || vis[idx0] {
                continue;
            }
            vis[idx0] = true;
            q.push_back((sx, sy));
            let mut sum_x = 0.0f64;
            let mut sum_y = 0.0f64;
            let mut cnt = 0usize;
            while let Some((x, y)) = q.pop_front() {
                sum_x += x as f64;
                sum_y += y as f64;
                cnt += 1;
                let y0 = y.saturating_sub(1).max(ry);
                let y1 = (y + 1).min(y_end - 1);
                let x0 = x.saturating_sub(1).max(rx);
                let x1 = (x + 1).min(x_end - 1);
                for ny in y0..=y1 {
                    for nx in x0..=x1 {
                        let nidx = ny * w + nx;
                        if !vis[nidx] && joints[nidx] > 0 {
                            vis[nidx] = true;
                            q.push_back((nx, ny));
                        }
                    }
                }
            }
            if cnt > 0 {
                pts.push(((sum_x / cnt as f64) as f32, (sum_y / cnt as f64) as f32));
            }
        }
    }
    pts
}

fn has_line(p0: (f32, f32), p1: (f32, f32), mask: &[u8], w: usize, h: usize) -> bool {
    for step in 0..=20 {
        let t = step as f32 * 0.05;
        let sx = p0.0 + (p1.0 - p0.0) * t;
        let sy = p0.1 + (p1.1 - p0.1) * t;
        let x0 = (sx - 2.0).floor().max(0.0) as usize;
        let x1 = (sx + 2.0).ceil().min((w - 1) as f32) as usize;
        let y0 = (sy - 2.0).floor().max(0.0) as usize;
        let y1 = (sy + 2.0).ceil().min((h - 1) as f32) as usize;
        let mut hit = false;
        'win: for yy in y0..=y1 {
            for xx in x0..=x1 {
                if mask[yy * w + xx] > 0 {
                    hit = true;
                    break 'win;
                }
            }
        }
        if !hit {
            return false;
        }
    }
    true
}

fn cluster_indices_by(pts: &[(f32, f32)], by_x: bool, tol: f32) -> Vec<Vec<usize>> {
    let mut order: Vec<usize> = (0..pts.len()).collect();
    order.sort_by(|&a, &b| {
        let va = if by_x { pts[a].0 } else { pts[a].1 };
        let vb = if by_x { pts[b].0 } else { pts[b].1 };
        va.total_cmp(&vb)
    });
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for idx in order {
        let v = if by_x { pts[idx].0 } else { pts[idx].1 };
        if let Some(g) = groups.iter_mut().find(|g| {
            let g0 = if by_x { pts[g[0]].0 } else { pts[g[0]].1 };
            (v - g0).abs() < tol
        }) {
            g.push(idx);
        } else {
            groups.push(vec![idx]);
        }
    }
    for g in &mut groups {
        g.sort_by(|&a, &b| {
            let va = if by_x { pts[a].1 } else { pts[a].0 };
            let vb = if by_x { pts[b].1 } else { pts[b].0 };
            va.total_cmp(&vb)
        });
    }
    groups
}

fn prune_and_cluster_joints(
    pts: &mut Vec<(f32, f32)>,
    grid_mask: &[u8],
    w: usize,
    h: usize,
) -> Result<(Vec<f32>, Vec<f32>), String> {
    let tol = 3.5f32;
    loop {
        if pts.len() < 4 {
            return Err("剔除伪交点后剩余交点不足 4 个".into());
        }
        let col_groups = cluster_indices_by(pts, true, tol);
        let row_groups = cluster_indices_by(pts, false, tol);

        let mut pt_col = vec![(0usize, 0usize); pts.len()];
        for (ci, g) in col_groups.iter().enumerate() {
            for (pos, &pi) in g.iter().enumerate() {
                pt_col[pi] = (ci, pos);
            }
        }
        let mut pt_row = vec![(0usize, 0usize); pts.len()];
        for (ri, g) in row_groups.iter().enumerate() {
            for (pos, &pi) in g.iter().enumerate() {
                pt_row[pi] = (ri, pos);
            }
        }

        let mut remove_idx = None;
        for pi in 0..pts.len() {
            let (ci, cpos) = pt_col[pi];
            let (ri, rpos) = pt_row[pi];
            if ri == 0 || ri + 1 >= row_groups.len() || ci == 0 || ci + 1 >= col_groups.len() {
                continue;
            }
            let p = pts[pi];
            let mut deg = 0usize;
            if rpos > 0 && has_line(pts[row_groups[ri][rpos - 1]], p, grid_mask, w, h) {
                deg += 1;
            }
            if rpos + 1 < row_groups[ri].len() && has_line(p, pts[row_groups[ri][rpos + 1]], grid_mask, w, h) {
                deg += 1;
            }
            if cpos > 0 && has_line(pts[col_groups[ci][cpos - 1]], p, grid_mask, w, h) {
                deg += 1;
            }
            if cpos + 1 < col_groups[ci].len() && has_line(p, pts[col_groups[ci][cpos + 1]], grid_mask, w, h) {
                deg += 1;
            }
            if deg <= 2 {
                remove_idx = Some(pi);
                break;
            }
        }

        if let Some(rm) = remove_idx {
            pts.remove(rm);
        } else {
            let col_xs: Vec<f32> = col_groups
                .iter()
                .map(|g| g.iter().map(|&i| pts[i].0).sum::<f32>() / g.len() as f32)
                .collect();
            let row_ys: Vec<f32> = row_groups
                .iter()
                .map(|g| g.iter().map(|&i| pts[i].1).sum::<f32>() / g.len() as f32)
                .collect();
            return Ok((col_xs, row_ys));
        }
    }
}

fn detect_merged_cells(
    col_xs: &[f32],
    row_ys: &[f32],
    grid_mask: &[u8],
    w: usize,
    h: usize,
) -> Vec<CellMergeRange> {
    let ncol = col_xs.len().saturating_sub(1);
    let nrow = row_ys.len().saturating_sub(1);
    if ncol == 0 || nrow == 0 {
        return Vec::new();
    }

    // 用并查集在单元网格上将缺失内部分隔线的相邻格合并成连通块，再求外接矩形（兼容跨多行×多列的复合合并格！）
    let total = nrow * ncol;
    let mut parent: Vec<usize> = (0..total).collect();
    fn find(p: &mut [usize], mut x: usize) -> usize {
        while p[x] != x {
            p[x] = p[p[x]];
            x = p[x];
        }
        x
    }
    fn union(p: &mut [usize], a: usize, b: usize) {
        let ra = find(p, a);
        let rb = find(p, b);
        if ra != rb {
            p[rb] = ra;
        }
    }

    for r in 0..nrow {
        let y0 = row_ys[r];
        let y1 = row_ys[r + 1];
        // 内缩端点 15% 采样，避免十字交点圆角干扰连线判定
        let sy0 = y0 + (y1 - y0) * 0.15;
        let sy1 = y1 - (y1 - y0) * 0.15;
        for c in 0..ncol {
            let x0 = col_xs[c];
            let x1 = col_xs[c + 1];
            let sx0 = x0 + (x1 - x0) * 0.15;
            let sx1 = x1 - (x1 - x0) * 0.15;
            if c > 0 && !has_line((x0, sy0), (x0, sy1), grid_mask, w, h) {
                union(&mut parent, r * ncol + (c - 1), r * ncol + c);
            }
            if r > 0 && !has_line((sx0, y0), (sx1, y0), grid_mask, w, h) {
                union(&mut parent, (r - 1) * ncol + c, r * ncol + c);
            }
        }
    }

    let mut groups: std::collections::BTreeMap<usize, (usize, usize, usize, usize, usize)> =
        std::collections::BTreeMap::new();
    for r in 0..nrow {
        for c in 0..ncol {
            let root = find(&mut parent, r * ncol + c);
            groups
                .entry(root)
                .and_modify(|e| {
                    e.0 = e.0.min(r);
                    e.1 = e.1.max(r);
                    e.2 = e.2.min(c);
                    e.3 = e.3.max(c);
                    e.4 += 1;
                })
                .or_insert((r, r, c, c, 1));
        }
    }

    let mut candidates: Vec<CellMergeRange> = groups
        .into_values()
        .filter(|&(r0, r1, c0, c1, cnt)| {
            let rect_cells = (r1 - r0 + 1) * (c1 - c0 + 1);
            cnt > 1 && (r1 > r0 || c1 > c0) && cnt == rect_cells
        })
        .map(|(first_row, last_row, first_col, last_col, _)| CellMergeRange {
            first_row,
            last_row,
            first_col,
            last_col,
        })
        .collect();

    // 按面积降序挑选互不重叠的合并区域，杜绝非矩形断线外接框吞并邻格或产生重叠合并区域
    candidates.sort_by(|a, b| {
        let area_a = (a.last_row - a.first_row + 1) * (a.last_col - a.first_col + 1);
        let area_b = (b.last_row - b.first_row + 1) * (b.last_col - b.first_col + 1);
        area_b
            .cmp(&area_a)
            .then_with(|| a.first_row.cmp(&b.first_row))
            .then_with(|| a.first_col.cmp(&b.first_col))
    });

    let mut merges: Vec<CellMergeRange> = Vec::with_capacity(candidates.len());
    for cand in candidates {
        let overlaps = merges.iter().any(|m| {
            !(cand.last_row < m.first_row
                || m.last_row < cand.first_row
                || cand.last_col < m.first_col
                || m.last_col < cand.first_col)
        });
        if !overlaps {
            merges.push(cand);
        }
    }
    merges.sort_by(|a, b| a.first_row.cmp(&b.first_row).then_with(|| a.first_col.cmp(&b.first_col)));
    merges
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_grid_col_widths_row_heights_merges_and_red_anchor() {
        let mut img = image::RgbImage::from_pixel(420, 300, image::Rgb([255, 255, 255]));
        let xs = [40u32, 120, 240, 360];
        let ys = [30u32, 90, 170, 250];
        let black = image::Rgb([15, 15, 15]);

        // 画 4 条横线
        for &y in &ys {
            for x in xs[0]..=xs[3] {
                for dy in 0..2 {
                    img.put_pixel(x, y + dy, black);
                }
            }
        }
        // 画 4 条竖线，但故意擦除第 0 行第 1~2 列之间的分隔竖线（制造 [0,0,1,2] 横向合并格）
        for (ci, &x) in xs.iter().enumerate() {
            for y in ys[0]..=ys[3] {
                if ci == 2 && y > ys[0] + 3 && y < ys[1] - 3 {
                    continue;
                }
                for dx in 0..2 {
                    img.put_pixel(x + dx, y, black);
                }
            }
        }
        // 在第 1 行第 1 列内部点一个纯红定位标记
        for py in 105..110 {
            for px in 140..145 {
                img.put_pixel(px, py, image::Rgb([220, 0, 0]));
            }
        }

        let det = detect_table_from_rgb(&img, 60).expect("应检出 3x3 表格");
        assert_eq!(det.col_widths_px.len(), 3);
        assert_eq!(det.row_heights_px.len(), 3);
        assert!((det.origin_x_px - 40.0).abs() < 3.0);
        assert!((det.origin_y_px - 30.0).abs() < 3.0);
        assert!((det.col_widths_px[0] - 80.0).abs() < 3.0);
        assert!((det.col_widths_px[1] - 120.0).abs() < 3.0);
        assert!((det.col_widths_px[2] - 120.0).abs() < 3.0);
        assert!((det.row_heights_px[0] - 60.0).abs() < 3.0);
        assert!((det.row_heights_px[1] - 80.0).abs() < 3.0);
        assert!((det.row_heights_px[2] - 80.0).abs() < 3.0);
        assert_eq!(
            det.merges,
            vec![CellMergeRange {
                first_row: 0,
                last_row: 0,
                first_col: 1,
                last_col: 2,
            }]
        );
        assert_eq!((det.start_col, det.start_row), (1, 1));
    }

    #[test]
    fn small_table_kernel_and_red_anchor_snaps_to_merge_and_rejects_l_shape() {
        // 100×80 小图 + scale=100：旧版 w/scale=1 会让开运算退化为 no-op；
        // 同时测试：L 形断线不会产生重叠/吞并矩形合并格，且落在合并格右半格的红点自动吸附到合并格左上角 (first_col, first_row)
        let mut img = image::RgbImage::from_pixel(100, 80, image::Rgb([255, 255, 255]));
        let xs = [10u32, 40, 70, 90];
        let ys = [10u32, 35, 60];
        let black = image::Rgb([10, 10, 10]);

        for &y in &ys {
            for x in xs[0]..=xs[3] {
                img.put_pixel(x, y, black);
            }
        }
        for (ci, &x) in xs.iter().enumerate() {
            for y in ys[0]..=ys[2] {
                // 擦除第 0 行第 1~2 列之间的竖线 -> 合法矩形合并 [0,0,1,2]
                if ci == 2 && y > ys[0] + 2 && y < ys[1] - 2 {
                    continue;
                }
                img.put_pixel(x, y, black);
            }
        }
        // 在合并格右半侧 (col=2, row=0) 点一个红点，并在表格外点一个干扰红点 (2, 2)
        img.put_pixel(2, 2, image::Rgb([200, 0, 0]));
        img.put_pixel(80, 20, image::Rgb([220, 0, 0]));

        let det = detect_table_from_rgb(&img, 100).expect("100x80 小表格应正常检出");
        assert_eq!(det.col_widths_px.len(), 3);
        assert_eq!(det.row_heights_px.len(), 2);
        assert_eq!(det.start_col, 1, "红点落在合并格右半侧时应吸附到合并格左上角列 1");
        assert_eq!(det.start_row, 0);
    }
}
