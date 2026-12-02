//! 波浪图：按行扫描灰度，用暗度调制正弦波振幅与频率。

use bh_svg::Path;
use serde::{Deserialize, Serialize};

use crate::{mm2px, slider_map, RasterCanvas};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SquiggleOpts {
    /// 每毫米行数（1..=10，默认 2）。
    pub lines_per_mm: i32,
    /// 弯曲强度滑块（0..=100，默认 30）。
    pub slider_ymult: i32,
    /// 水平细节滑块（0..=100，默认 95，反向映射）。
    pub slider_xstep: i32,
    /// 平滑滑块（0..=100，默认 50，反向映射）。
    pub slider_smooth: i32,
    /// 最大亮度滑块（0..=100，默认 100）。
    pub slider_max_brightness: i32,
    /// 最小亮度滑块（0..=100，默认 0）。
    pub slider_min_brightness: i32,
    pub dpi: i32,
}

impl Default for SquiggleOpts {
    fn default() -> Self {
        SquiggleOpts {
            lines_per_mm: 2,
            slider_ymult: 30,
            slider_xstep: 95,
            slider_smooth: 50,
            slider_max_brightness: 100,
            slider_min_brightness: 0,
            dpi: 96,
        }
    }
}

/// 生成像素坐标系下的波浪折线（原点左上，y 向下）。
pub fn squiggle_paths(img: &RasterCanvas, opts: &SquiggleOpts) -> Vec<Path> {
    try_squiggle_paths(img, opts).unwrap_or_default()
}

/// 生成波浪折线；超过 80 万点放大 3 倍步进重试一次，若仍超 80 万点则报错中止。
pub fn try_squiggle_paths(img: &RasterCanvas, opts: &SquiggleOpts) -> Result<Vec<Path>, crate::Error> {
    if img.width == 0 || img.height == 0 {
        return Ok(Vec::new());
    }
    let ymult = slider_map(opts.slider_ymult, 0, 100, 0.0, 20.0, false);
    let mut xstep = slider_map(opts.slider_xstep, 0, 100, 0.5, 20.0, true).max(3.0);
    let smooth = slider_map(opts.slider_smooth, 0, 100, 5.0, 256.0, true);
    let max_b = slider_map(opts.slider_max_brightness, 0, 100, 0.0, 255.0, false);
    let min_b = slider_map(opts.slider_min_brightness, 0, 100, 0.0, 255.0, false).min(max_b);

    let lpm = opts.lines_per_mm.clamp(1, 10) as f32;
    let mut line_step = (mm2px(1.0, opts.dpi) / lpm).round() as usize;
    line_step = line_step.max(2);
    if img.height / line_step > 1200 {
        line_step = (img.height / 1200).max(2);
    }

    // 超 80 万点时按标准逻辑把 xstep 放大 3 倍重试一次；若仍超过 80 万点则报错中止保护内存与画布
    let rows_est = (img.height / line_step).max(1);
    let est_points = rows_est.saturating_mul((img.width as f32 / xstep) as usize + 2);
    if est_points > 800_000 {
        xstep *= 3.0;
        let est_retry = rows_est.saturating_mul((img.width as f32 / xstep) as usize + 2);
        if est_retry > 800_000 {
            return Err(crate::Error::TooManyPoints(format!(
                "波浪图点数过多（约 {est_retry} 点，超过 80 万点上限），请减小图片尺寸或降低每毫米行数/水平细节"
            )));
        }
    }

    let b_span = (max_b - min_b).max(1.0);
    // 滑块拉到 0 时振幅归零，非零时保持与原版一致的最小可读波幅比例
    let half_amp_cap = if ymult <= 0.0 {
        0.0
    } else {
        (line_step as f32 * 0.52) * (ymult / 6.0).max(0.15)
    };
    let smooth_radius = ((smooth / 32.0).round() as usize).clamp(1, 12);

    let mut out = Vec::new();
    let mut row_idx = 0usize;
    let mut y = line_step / 2;
    while y < img.height {
        // 先算该行带邻域均值平滑的暗度序列 0.0..=1.0
        let mut dark_row = vec![0.0_f32; img.width];
        for (x, slot) in dark_row.iter_mut().enumerate() {
            let mut sum = 0.0_f32;
            let mut cnt = 0.0_f32;
            let x0 = x.saturating_sub(smooth_radius);
            let x1 = (x + smooth_radius).min(img.width - 1);
            for sx in x0..=x1 {
                let lum = img.gray_at(sx, y) as f32;
                let clamped = lum.clamp(min_b, max_b);
                let dark = (max_b - clamped) / b_span;
                sum += dark;
                cnt += 1.0;
            }
            *slot = if cnt > 0.0 { sum / cnt } else { 0.0 };
        }

        let mut b = bh_svg::jpath::Builder::new();
        let mut phase = 0.0_f32;
        let reverse = (row_idx & 1) == 1;
        let mut xs = Vec::new();
        let mut xf = 0.0_f32;
        while xf < img.width as f32 {
            xs.push(xf);
            xf += xstep;
        }
        if xs.last().is_some_and(|&last| (img.width as f32 - 1.0 - last) > 0.5) {
            xs.push((img.width - 1) as f32);
        }
        if reverse {
            xs.reverse();
        }

        for (i, &px) in xs.iter().enumerate() {
            let ix = (px.round() as usize).min(img.width - 1);
            let d = dark_row[ix];
            let amp = if d <= 0.005 { 0.0 } else { d * half_amp_cap };
            phase += (0.35 + d * 1.85) * (xstep / 3.0);
            let py = y as f32 + amp * phase.sin();
            if i == 0 {
                b.move_to(px, py);
            } else {
                let _ = b.line_to(px, py);
            }
        }
        if b.path.kinds.len() >= 2 {
            out.push(b.path);
        }
        row_idx += 1;
        y += line_step;
    }
    Ok(out)
}
