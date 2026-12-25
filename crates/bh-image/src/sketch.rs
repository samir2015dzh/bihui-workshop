//! 交叉素描页签（第 6 种图像模式）：按多层灰度阈值叠加 0° / 45° / 90° / 135° 四向交叉排线，适合钢笔/中性笔绘制照片阴影。

use bh_svg::Path;
use serde::{Deserialize, Serialize};

use crate::{paper_step_px, RasterCanvas};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SketchOpts {
    /// 每毫米线密（1..=8，默认 2）。
    pub lines_per_mm: i32,
    /// 排线层数（1..=4，默认 4：依次叠加横、斜45°、竖、反斜135°）。
    pub layers: usize,
    /// 最浅起画灰度（0..=250，默认 200；越小留白越多）。
    pub max_gray: u8,
    pub dpi: i32,
}

impl Default for SketchOpts {
    fn default() -> Self {
        SketchOpts {
            lines_per_mm: 2,
            layers: 4,
            max_gray: 200,
            dpi: 96,
        }
    }
}

/// 按原图一个像素画到纸上 1 倍算行距，见 [`sketch_paths_scaled`]。
pub fn sketch_paths(img: &RasterCanvas, opts: &SketchOpts) -> Vec<Path> {
    sketch_paths_scaled(img, opts, 1.0)
}

/// 生成像素坐标系下的交叉排线（像素角为整数）。`paper_k` 是原图一个像素画到纸上放大的倍数
/// （内部缩放 × 用户缩放），用来把「每毫米几条」换成原图上的行距：以前按像素取整又不管缩放，
/// PDF、大图或者调了缩放以后纸上的线距就不是设的值。
pub fn sketch_paths_scaled(img: &RasterCanvas, opts: &SketchOpts, paper_k: f32) -> Vec<Path> {
    let (w, h) = (img.width, img.height);
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let k = crate::paper_k(paper_k, 1.0);
    let n_layers = opts.layers.clamp(1, 4);
    let angles_deg = [0.0_f32, 45.0, 90.0, 135.0];
    let cx = w as f32 * 0.5;
    let cy = h as f32 * 0.5;
    let diag = (w as f32).hypot(h as f32) * 0.5 + 2.0;
    // 每层最多 2 万条线：图被放得特别大时行距会比一个像素还小，再密也只是重复扫同一排像素
    let step = paper_step_px(opts.lines_per_mm.clamp(1, 8) as f32, opts.dpi, k).max(2.0 * diag / 20_000.0);

    let mut out = Vec::new();
    for (layer, &deg) in angles_deg.iter().enumerate().take(n_layers) {
        // 层越深阈值越暗：例如 max_gray=200 时依次为 200, 150, 100, 50
        let thr = ((opts.max_gray as f32) * (1.0 - layer as f32 * 0.23)).round().clamp(15.0, 250.0) as u8;
        let ang = deg.to_radians();
        let (dx, dy) = (ang.cos(), ang.sin());
        let (nx, ny) = (-dy, dx);

        let mut offset = -diag;
        let mut rev = false;
        while offset <= diag {
            let mut run_start: Option<[f32; 2]> = None;
            let mut prev_pt = [0.0_f32; 2];
            let samples = ((2.0 * diag) as usize).max(2);
            for si in 0..=samples {
                let t = if rev { diag - si as f32 * 1.0 } else { -diag + si as f32 * 1.0 };
                let px = cx + offset * nx + t * dx;
                let py = cy + offset * ny + t * dy;
                // 像素角为整数的坐标系（和边缘图、实心图的轮廓一致）：点落在哪个像素就是向下取整
                let ix = px.floor() as isize;
                let iy = py.floor() as isize;
                let dark = ix >= 0
                    && iy >= 0
                    && (ix as usize) < w
                    && (iy as usize) < h
                    && img.gray_at(ix as usize, iy as usize) <= thr;
                if dark {
                    if run_start.is_none() {
                        run_start = Some([px, py]);
                    }
                    prev_pt = [px, py];
                } else if let Some(st) = run_start.take() {
                    if (prev_pt[0] - st[0]).hypot(prev_pt[1] - st[1]) >= 1.5 {
                        let mut b = bh_svg::jpath::Builder::new();
                        b.move_to(st[0], st[1]);
                        let _ = b.line_to(prev_pt[0], prev_pt[1]);
                        out.push(b.path);
                    }
                }
            }
            if let Some(st) = run_start.take() {
                if (prev_pt[0] - st[0]).hypot(prev_pt[1] - st[1]) >= 1.5 {
                    let mut b = bh_svg::jpath::Builder::new();
                    b.move_to(st[0], st[1]);
                    let _ = b.line_to(prev_pt[0], prev_pt[1]);
                    out.push(b.path);
                }
            }
            rev = !rev;
            offset += step;
        }
    }
    out
}
