//! 实心图：
//! 先提取去噪后的前景外框轮廓，再按横向或竖向蛇形扫描填充实心排线。

use bh_svg::Path;
use serde::{Deserialize, Serialize};

use crate::edge::{despeckle_mask, trace_mask_contours};
use crate::{paper_step_px, slider_map, RasterCanvas};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinesOpts {
    /// 每毫米行数滑块（1..=10，默认 3）。
    pub slider_toolsize: i32,
    /// 灰度阈值滑块（0..=100，默认 60）。
    pub scale_threshold: i32,
    /// `false` = 横向扫描，`true` = 竖向扫描。
    pub vertical: bool,
    pub dpi: i32,
}

impl Default for LinesOpts {
    fn default() -> Self {
        LinesOpts {
            slider_toolsize: 3,
            scale_threshold: 60,
            vertical: false,
            dpi: 96,
        }
    }
}

/// 一排像素里连续前景的几段，`[a, b)` 是像素序号。
fn runs(n: usize, fg: impl Fn(usize) -> bool) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut open: Option<usize> = None;
    for i in 0..n {
        match (fg(i), open) {
            (true, None) => open = Some(i),
            (false, Some(a)) => {
                out.push((a, i));
                open = None;
            }
            _ => {}
        }
    }
    if let Some(a) = open {
        out.push((a, n));
    }
    out
}

/// 第 `j` 条扫描线的位置（像素角为整数的坐标），落在第几排像素；出了图返回 `None`。
fn scan_pos(j: usize, step: f32, n: usize) -> Option<(f32, usize)> {
    let pos = (j as f32 + 0.5) * step;
    (pos < n as f32).then(|| (pos, (pos as usize).min(n - 1)))
}

/// 一条扫描线：`fwd` 时从 `a` 画到 `b`，否则倒着画。
fn seg(fwd: bool, a: usize, b: usize, at: impl Fn(f32) -> [f32; 2]) -> Option<Path> {
    let (s, e) = if fwd { (a, b) } else { (b, a) };
    let mut bld = bh_svg::jpath::Builder::new();
    let p = at(s as f32);
    let q = at(e as f32);
    bld.move_to(p[0], p[1]);
    let _ = bld.line_to(q[0], q[1]);
    (bld.path.kinds.len() >= 2).then_some(bld.path)
}

/// 逐行蛇形扫描线生成。
///
/// 坐标和外框轮廓（`trace_mask_contours`，像素角为整数）一致：第 `y` 排像素的中线是 `y + 0.5`，
/// 第 `a..b` 个像素这一段从 `a` 画到 `b`。以前排线用像素序号当坐标，比轮廓偏上、偏左半个像素，右端还短一个像素。
/// `step` 是行距（原图像素，可以带小数）。
fn scan_horizontal(w: usize, h: usize, mask: &[u8], step: f32) -> Vec<Path> {
    let mut out = Vec::new();
    let mut j = 0usize;
    while let Some((yl, row)) = scan_pos(j, step, h) {
        let fwd = j.is_multiple_of(2);
        let mut rs = runs(w, |x| mask[row * w + x] == 1);
        if !fwd {
            rs.reverse();
        }
        out.extend(rs.into_iter().filter_map(|(a, b)| seg(fwd, a, b, |x| [x, yl])));
        j += 1;
    }
    out
}

/// 逐列蛇形扫描线生成，坐标约定同 [`scan_horizontal`]。
fn scan_vertical(w: usize, h: usize, mask: &[u8], step: f32) -> Vec<Path> {
    let mut out = Vec::new();
    let mut j = 0usize;
    while let Some((xl, col)) = scan_pos(j, step, w) {
        let fwd = j.is_multiple_of(2);
        let mut rs = runs(h, |y| mask[y * w + col] == 1);
        if !fwd {
            rs.reverse();
        }
        out.extend(rs.into_iter().filter_map(|(a, b)| seg(fwd, a, b, |y| [xl, y])));
        j += 1;
    }
    out
}

/// 生成像素坐标系下的实心图轮廓 + 排线路径（原图一个像素画到纸上 1 倍），见 [`lines_paths_scaled`]。
pub fn lines_paths(img: &RasterCanvas, opts: &LinesOpts) -> Vec<Path> {
    lines_paths_scaled(img, opts, 1.0)
}

/// 生成像素坐标系下的实心图轮廓 + 排线路径。`paper_k` 是原图一个像素画到纸上放大的倍数
/// （内部缩放 × 用户缩放）：「每毫米几行」要除掉它才是纸上的行距。以前行距按像素向下取整、不管缩放，
/// 线距成了设定值的好几倍或几分之一。
pub fn lines_paths_scaled(img: &RasterCanvas, opts: &LinesOpts, paper_k: f32) -> Vec<Path> {
    if img.width == 0 || img.height == 0 {
        return Vec::new();
    }
    let thresh = slider_map(opts.scale_threshold, 0, 100, 0.0, 255.0, false).round().clamp(1.0, 254.0) as u8;
    let mut mask: Vec<u8> = img.gray.iter().map(|&g| u8::from(g < thresh)).collect();
    despeckle_mask(img.width, img.height, &mut mask, 2);

    let mut paths = trace_mask_contours(img.width, img.height, &mask, 0.35);
    let tool = opts.slider_toolsize.clamp(1, 10) as f32;
    let k = crate::paper_k(paper_k, 1.0);
    // 最多 2 万行：图被放得特别大时行距比一个像素还小，再密也只是重复扫同一排
    let span = if opts.vertical { img.width } else { img.height } as f32;
    let step = paper_step_px(tool, opts.dpi, k).max(span / 20_000.0);
    if opts.vertical {
        paths.extend(scan_vertical(img.width, img.height, &mask, step));
    } else {
        paths.extend(scan_horizontal(img.width, img.height, &mask, step));
    }
    paths
}
