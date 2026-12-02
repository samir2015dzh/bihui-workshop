//! 实心图：
//! 先提取去噪后的前景外框轮廓，再按横向或竖向蛇形扫描填充实心排线。

use bh_svg::Path;
use serde::{Deserialize, Serialize};

use crate::edge::{despeckle_mask, trace_mask_contours};
use crate::{mm2px, slider_map, RasterCanvas};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinesOpts {
    /// 每毫米行数滑块（1..=10，默认 3）。
    pub slider_toolsize: i32,
    /// 灰度阈值滑块（0..=100，默认 60）。
    pub scale_threshold: i32,
    /// `false` = 横向扫描（默认 `g.d.c()`），`true` = 竖向扫描（`g.d.d()`）。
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

/// 逐行蛇形扫描线生成（）。
fn scan_horizontal(w: usize, h: usize, mask: &[u8], step: usize) -> Vec<Path> {
    let mut out = Vec::new();
    let mut rev = false;
    let mut y = 0usize;
    let step = step.max(1);
    while y < h {
        let mut start_x: Option<usize> = None;
        let mut last_x = 0usize;
        for i in 0..w {
            let x = if rev { w - 1 - i } else { i };
            last_x = x;
            if mask[y * w + x] == 1 {
                if start_x.is_none() {
                    start_x = Some(x);
                }
            } else if let Some(sx) = start_x.take() {
                let ex = if rev { x + 1 } else { x.saturating_sub(1) };
                let mut b = bh_svg::jpath::Builder::new();
                b.move_to(sx as f32, y as f32);
                let _ = b.line_to(ex as f32, y as f32);
                if b.path.kinds.len() >= 2 {
                    out.push(b.path);
                }
            }
        }
        if let Some(sx) = start_x.take() {
            let ex = last_x;
            let mut b = bh_svg::jpath::Builder::new();
            b.move_to(sx as f32, y as f32);
            let _ = b.line_to(ex as f32, y as f32);
            if b.path.kinds.len() >= 2 {
                out.push(b.path);
            }
        }
        rev = !rev;
        y += step;
    }
    out
}

/// 逐列蛇形扫描线生成（）。
fn scan_vertical(w: usize, h: usize, mask: &[u8], step: usize) -> Vec<Path> {
    let mut out = Vec::new();
    let mut rev = false;
    let mut x = 0usize;
    let step = step.max(1);
    while x < w {
        let mut start_y: Option<usize> = None;
        let mut last_y = 0usize;
        for i in 0..h {
            let y = if rev { h - 1 - i } else { i };
            last_y = y;
            if mask[y * w + x] == 1 {
                if start_y.is_none() {
                    start_y = Some(y);
                }
            } else if let Some(sy) = start_y.take() {
                let ey = if rev { y + 1 } else { y.saturating_sub(1) };
                let mut b = bh_svg::jpath::Builder::new();
                b.move_to(x as f32, sy as f32);
                let _ = b.line_to(x as f32, ey as f32);
                if b.path.kinds.len() >= 2 {
                    out.push(b.path);
                }
            }
        }
        if let Some(sy) = start_y.take() {
            let ey = last_y;
            let mut b = bh_svg::jpath::Builder::new();
            b.move_to(x as f32, sy as f32);
            let _ = b.line_to(x as f32, ey as f32);
            if b.path.kinds.len() >= 2 {
                out.push(b.path);
            }
        }
        rev = !rev;
        x += step;
    }
    out
}

/// 生成像素坐标系下的实心图轮廓 + 排线路径。
pub fn lines_paths(img: &RasterCanvas, opts: &LinesOpts) -> Vec<Path> {
    if img.width == 0 || img.height == 0 {
        return Vec::new();
    }
    let thresh = slider_map(opts.scale_threshold, 0, 100, 0.0, 255.0, false).round().clamp(1.0, 254.0) as u8;
    let mut mask: Vec<u8> = img.gray.iter().map(|&g| u8::from(g < thresh)).collect();
    despeckle_mask(img.width, img.height, &mut mask, 2);

    let mut paths = trace_mask_contours(img.width, img.height, &mask, 0.35);
    let tool = opts.slider_toolsize.clamp(1, 10) as f32;
    let step = ((mm2px(1.0, opts.dpi) / tool) as usize).max(1);
    if opts.vertical {
        paths.extend(scan_vertical(img.width, img.height, &mask, step));
    } else {
        paths.extend(scan_horizontal(img.width, img.height, &mask, step));
    }
    paths
}
