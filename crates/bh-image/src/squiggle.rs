//! 波浪图：按行扫描灰度，用暗度调制正弦波振幅与频率。

use bh_svg::Path;
use serde::{Deserialize, Serialize};

use crate::{paper_step_px, slider_map, RasterCanvas};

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

/// 生成波浪折线（原图一个像素画到纸上 1 倍），见 [`try_squiggle_paths_scaled`]。
pub fn try_squiggle_paths(img: &RasterCanvas, opts: &SquiggleOpts) -> Result<Vec<Path>, crate::Error> {
    try_squiggle_paths_scaled(img, opts, 1.0)
}

/// 每两个点之间相位最多走这么多（弧度）。以前一步能走 2 弧度以上，一个波只剩两三个点，画出来是乱折线。
const MAX_DPHI: f32 = 0.8;

/// 生成波浪折线；超过 80 万点放大 3 倍步进重试一次，若仍超 80 万点则报错中止。
///
/// `paper_k` 是原图一个像素画到纸上放大的倍数（内部缩放 × 用户缩放），用来把「每毫米几行」换成原图上的行距。
/// 坐标是像素角为整数的原图像素坐标。
pub fn try_squiggle_paths_scaled(img: &RasterCanvas, opts: &SquiggleOpts, paper_k: f32) -> Result<Vec<Path>, crate::Error> {
    let (w, h) = (img.width, img.height);
    if w == 0 || h == 0 {
        return Ok(Vec::new());
    }
    let ymult = slider_map(opts.slider_ymult, 0, 100, 0.0, 20.0, false);
    let mut xstep = slider_map(opts.slider_xstep, 0, 100, 0.5, 20.0, true).max(3.0);
    let smooth = slider_map(opts.slider_smooth, 0, 100, 5.0, 256.0, true);
    let max_b = slider_map(opts.slider_max_brightness, 0, 100, 0.0, 255.0, false);
    let min_b = slider_map(opts.slider_min_brightness, 0, 100, 0.0, 255.0, false).min(max_b);

    let lpm = opts.lines_per_mm.clamp(1, 10) as f32;
    // 行距按纸面毫米换算、允许小数（以前按像素取整、不管缩放，纸上的行距不是设的值）
    let mut line_step = paper_step_px(lpm, opts.dpi, crate::paper_k(paper_k, 1.0));
    if !line_step.is_finite() || line_step <= 0.0 {
        line_step = 1.0;
    }
    if h as f32 / line_step > 1200.0 {
        line_step = h as f32 / 1200.0;
    }

    // 超 80 万点时按原实现逻辑把 xstep 放大 3 倍重试一次；若仍超过 80 万点则报错中止保护内存与画布
    let rows_est = ((h as f32 / line_step).ceil() as usize).max(1);
    let est_points = rows_est.saturating_mul((w as f32 / xstep) as usize + 2);
    if est_points > 800_000 {
        xstep *= 3.0;
        let est_retry = rows_est.saturating_mul((w as f32 / xstep) as usize + 2);
        if est_retry > 800_000 {
            return Err(crate::Error::TooManyPoints(format!(
                "波浪图点数过多（约 {est_retry} 点，超过 80 万点上限），请减小图片尺寸或降低每毫米行数/水平细节"
            )));
        }
    }
    // 振荡快时要在两点之间插点，插的点也算进 80 万的上限里：每行分到一样多
    let budget_row = (800_000 / rows_est).max(4);

    let b_span = (max_b - min_b).max(1.0);
    // 滑块拉到 0 时振幅归零，非零时保持与原实现一致的最小可读波幅比例
    let half_amp_cap = if ymult <= 0.0 {
        0.0
    } else {
        (line_step * 0.52) * (ymult / 6.0).max(0.15)
    };
    let smooth_radius = ((smooth / 32.0).round() as usize).clamp(1, 12);
    // 每像素相位走多少（越暗越快）
    let rate = |d: f32| (0.35 + d * 1.85) / 3.0;
    let idx = |x: f32| (x.max(0.0) as usize).min(w - 1);

    let mut out = Vec::new();
    let mut row_idx = 0usize;
    loop {
        let y = (row_idx as f32 + 0.5) * line_step;
        if y >= h as f32 {
            break;
        }
        let ry = (y as usize).min(h - 1);
        // 先算该行带邻域均值平滑的暗度序列 0.0..=1.0
        let mut dark_row = vec![0.0_f32; w];
        for (x, slot) in dark_row.iter_mut().enumerate() {
            let mut sum = 0.0_f32;
            let mut cnt = 0.0_f32;
            let x0 = x.saturating_sub(smooth_radius);
            let x1 = (x + smooth_radius).min(w - 1);
            for sx in x0..=x1 {
                let lum = img.gray_at(sx, ry) as f32;
                let clamped = lum.clamp(min_b, max_b);
                let dark = (max_b - clamped) / b_span;
                sum += dark;
                cnt += 1.0;
            }
            *slot = if cnt > 0.0 { sum / cnt } else { 0.0 };
        }
        // 振幅不超过半个行距（以前最大到 1.7 倍行距，相邻两行交叉成一团），也不出图
        let amp_lim = (line_step * 0.5).min(y).min(h as f32 - y).max(0.0);
        let amp = |d: f32| if d <= 0.005 { 0.0 } else { (d * half_amp_cap).min(amp_lim) };

        let reverse = (row_idx & 1) == 1;
        // 取像素中心（像素角为整数的坐标里是 x + 0.5）
        let mut xs = Vec::new();
        let mut xf = 0.5_f32;
        while xf < w as f32 {
            xs.push(xf);
            xf += xstep;
        }
        if xs.last().is_some_and(|&last| (w as f32 - 0.5 - last) > 0.5) {
            xs.push(w as f32 - 0.5);
        }
        if reverse {
            xs.reverse();
        }

        // 每段（相邻两个采样点之间）的最暗处和长度，用来定要拆成几步
        let segs: Vec<(f32, f32)> = xs
            .windows(2)
            .map(|p| {
                let (a, b) = (idx(p[0]), idx(p[1]));
                let dmax = dark_row[a.min(b)..=a.max(b)].iter().fold(0.0_f32, |m, &v| m.max(v));
                (dmax, (p[1] - p[0]).abs())
            })
            .collect();
        let split = |lim: f32| -> Vec<usize> {
            segs.iter()
                .map(|&(d, dist)| if half_amp_cap <= 0.0 { 1 } else { ((rate(d) * dist / lim).ceil() as usize).max(1) })
                .collect()
        };
        let mut lim = MAX_DPHI;
        let mut parts = split(lim);
        // 这一行点数超了分到的份额就放宽一点（每步多走一点相位），直到放得下
        while 1 + parts.iter().sum::<usize>() > budget_row.max(xs.len()) && lim < 1e4 {
            lim *= 1.5;
            parts = split(lim);
        }

        let mut b = bh_svg::jpath::Builder::new();
        if let Some(&x0) = xs.first() {
            let d0 = dark_row[idx(x0)];
            let mut phase = rate(d0) * xstep;
            b.move_to(x0, y + amp(d0) * phase.sin());
            for (s, &n) in parts.iter().enumerate() {
                let (xa, xb) = (xs[s], xs[s + 1]);
                let dist = segs[s].1;
                for m in 1..=n {
                    let px = xa + (xb - xa) * m as f32 / n as f32;
                    let d = dark_row[idx(px)];
                    phase += rate(d) * dist / n as f32;
                    let _ = b.line_to(px, y + amp(d) * phase.sin());
                }
            }
        }
        if b.path.kinds.len() >= 2 {
            out.push(b.path);
        }
        row_idx += 1;
    }
    Ok(out)
}
