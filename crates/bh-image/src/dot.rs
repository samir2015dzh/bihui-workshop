//! 灰度点阵页签。

use bh_gcode::GenSettings;
use bh_svg::Path;
use serde::{Deserialize, Serialize};

use crate::{mm2px, px2mm, slider_map, RasterCanvas};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum DotMethod {
    /// 方式一：8×8 有序拜耳矩阵抖动（`d = 1`）。
    #[default]
    OrderedBayer,
    /// 方式二：双向蛇形误差扩散抖动（`d = 4`）。
    ErrorDiffusion,
    /// 方式三：高斯随机杂点抖动（`d = 0`）。
    RandomStipple,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DotOpts {
    pub method: DotMethod,
    /// 每毫米行数（1..=10，默认 4）。
    pub lines_per_mm: i32,
    /// 过滤滑块（0..=100，默认 1，反向映射 255..0）。
    pub filter_slider: i32,
    /// 每点停留秒数（默认 0.2）。
    pub dwell_sec: f32,
    pub dpi: i32,
    pub scale: f32,
    pub internal_scale: f32,
}

impl Default for DotOpts {
    fn default() -> Self {
        DotOpts {
            method: DotMethod::OrderedBayer,
            lines_per_mm: 4,
            filter_slider: 1,
            dwell_sec: 0.2,
            dpi: 96,
            scale: 1.0,
            internal_scale: 1.0,
        }
    }
}

/// 8×8 有序阈值矩阵。
const BAYER_8X8: [[f32; 8]; 8] = [
    [2.0, 34.0, 10.0, 42.0, 4.0, 36.0, 12.0, 44.0],
    [60.0, 18.0, 50.0, 26.0, 58.0, 20.0, 52.0, 28.0],
    [16.0, 48.0, 6.0, 38.0, 14.0, 46.0, 8.0, 40.0],
    [56.0, 32.0, 64.0, 22.0, 54.0, 30.0, 62.0, 24.0],
    [3.0, 35.0, 11.0, 43.0, 1.0, 33.0, 9.0, 41.0],
    [57.0, 19.0, 51.0, 27.0, 59.0, 17.0, 49.0, 25.0],
    [13.0, 45.0, 7.0, 39.0, 15.0, 47.0, 5.0, 37.0],
    [53.0, 29.0, 61.0, 23.0, 55.0, 31.0, 63.0, 21.0],
];

/// 5×3 误差扩散核（除以 16）。
const DIFF_KERNEL: [[f32; 3]; 5] = [
    [0.0, 0.0, 0.0],
    [0.0, 3.0 / 16.0, 0.0],
    [0.0, 5.0 / 16.0, 0.0],
    [7.0 / 16.0, 1.0 / 16.0, 0.0],
    [0.0, 0.0, 0.0],
];

/// 生成毫米坐标下的打点序列 `[x, y]`（原点左上，y 向下，正值毫米）。
pub fn dot_points_mm(img: &RasterCanvas, opts: &DotOpts) -> Vec<[f32; 2]> {
    let (w, h) = (img.width, img.height);
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let filter_max = slider_map(opts.filter_slider, 0, 100, 0.0, 255.0, true) as i32 as f32;
    let lpm = opts.lines_per_mm.clamp(1, 10) as f32;
    let step = (mm2px(1.0, opts.dpi) / lpm).round().max(1.0) as usize;

    let mut grid = vec![vec![0.0_f32; h]; w];
    for (x, col) in grid.iter_mut().enumerate() {
        for (y, slot) in col.iter_mut().enumerate() {
            *slot = img.dot_gray_at(x, y) as f32;
        }
    }

    let mut out_mask = vec![vec![0u8; h]; w];
    match opts.method {
        DotMethod::OrderedBayer => {
            let denom = 65.0_f32;
            for y in 0..h {
                for x in 0..w {
                    if grid[x][y] <= filter_max {
                        let thr = (BAYER_8X8[x % 8][y % 8] / denom) * 255.0;
                        out_mask[x][y] = u8::from(grid[x][y] <= thr);
                    }
                }
            }
        }
        DotMethod::ErrorDiffusion => {
            let mut y = 0usize;
            while y < h {
                for x in 0..w {
                    if grid[x][y] <= filter_max {
                        let q = if grid[x][y] > 127.5 { 255.0 } else { 0.0 };
                        let err = grid[x][y] - q;
                        for (ky, _) in DIFF_KERNEL[0].iter().enumerate() {
                            let ny = y + ky;
                            if ny < h {
                                for kx in -2isize..=2 {
                                    let nx = x as isize + kx;
                                    if nx >= 0 && (nx as usize) < w {
                                        grid[nx as usize][ny] += err * DIFF_KERNEL[(kx + 2) as usize][ky];
                                    }
                                }
                            }
                        }
                        out_mask[x][y] = u8::from(q == 0.0);
                    }
                }
                if y + 1 < h {
                    let y2 = y + 1;
                    for x in (0..w).rev() {
                        if grid[x][y2] <= filter_max {
                            let q = if grid[x][y2] > 127.5 { 255.0 } else { 0.0 };
                            let err = grid[x][y2] - q;
                            for (ky, _) in DIFF_KERNEL[0].iter().enumerate() {
                                let ny = y2 + ky;
                                if ny < h {
                                    for kx in -2isize..=2 {
                                        let nx = x as isize - kx;
                                        if nx >= 0 && (nx as usize) < w {
                                            grid[nx as usize][ny] += err * DIFF_KERNEL[(kx + 2) as usize][ky];
                                        }
                                    }
                                }
                            }
                            out_mask[x][y2] = u8::from(q == 0.0);
                        }
                    }
                }
                y += 2;
            }
        }
        DotMethod::RandomStipple => {
            // 确定性哈希伪高斯噪声，可重复验证
            let mut state = 0x9E37_79B9_7F4A_7C15_u64;
            let mut next_u01 = || -> f32 {
                state ^= state >> 12;
                state ^= state << 25;
                state ^= state >> 27;
                let v = state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40;
                (v as f32) / ((1u32 << 24) as f32)
            };
            for y in 0..h {
                for x in 0..w {
                    let g = grid[x][y];
                    if g <= filter_max {
                        let g_approx = (next_u01() + next_u01() + next_u01() - 1.5) * 1.414;
                        let sigma = (g * (255.0 - g)).max(0.0).sqrt();
                        out_mask[x][y] = u8::from(g + g_approx * sigma <= 127.5);
                    }
                }
            }
        }
    }

    let iscale = if opts.internal_scale.is_finite() && opts.internal_scale > 0.0 { opts.internal_scale } else { 1.0 };
    let scale = if opts.scale.is_finite() && opts.scale > 0.0 { opts.scale } else { 1.0 };
    let k = iscale * scale;
    let mut pts = Vec::new();
    let mut rev = false;
    let mut y = 0usize;
    while y < h {
        let mut x = 0usize;
        while x < w {
            let rx = if rev { w - 1 - x } else { x };
            if out_mask[rx][y] == 1 {
                pts.push([px2mm(rx as f32 * k, opts.dpi), px2mm(y as f32 * k, opts.dpi)]);
            }
            x += step;
        }
        rev = !rev;
        y += step;
    }
    pts
}

/// 将点阵转为画布预览/普通笔绘可用的极短落笔路径（像素坐标，每点 0.15px 短划）。
pub fn dot_preview_paths(img: &RasterCanvas, opts: &DotOpts) -> Vec<Path> {
    let mut unit_opts = opts.clone();
    unit_opts.internal_scale = 1.0;
    unit_opts.scale = 1.0;
    let pts_mm = dot_points_mm(img, &unit_opts);
    let mut out = Vec::with_capacity(pts_mm.len());
    for [mx, my] in pts_mm {
        let px = mm2px(mx, opts.dpi);
        let py = mm2px(my, opts.dpi);
        let mut b = bh_svg::jpath::Builder::new();
        b.move_to(px, py);
        let _ = b.line_to(px + 0.15, py);
        out.push(b.path);
    }
    out
}

fn push_custom_gcode(out: &mut String, raw: &str) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    if !trimmed.contains(';') {
        out.push_str(trimmed);
        out.push_str("\r\n");
        return;
    }
    for part in trimmed.split(['\n', ';']) {
        let p = part.trim_matches(|c| c == '\r' || c == ' ' || c == '\t');
        if !p.is_empty() {
            out.push_str(p);
            out.push_str("\r\n");
        }
    }
}

/// 生成激光/驻留打点专用 G-code（`G21`/`G90`/`F`/`M5`/`M3S0`、`G0`、`S<laser_s>`、`G4 P<dwell>`、`S0`、`M5`、`G90G0 X0Y0`）。
pub fn generate_dot_gcode(points_mm: &[[f32; 2]], dwell_sec: f32, laser_s: i32, gs: &GenSettings) -> String {
    let mut out = String::with_capacity(points_mm.len() * 42 + 128);
    push_custom_gcode(&mut out, &gs.start_gcode);
    out.push_str("G21\r\nG90\r\n");
    out.push_str(&format!("F{}\r\nM5\r\nM3S0\r\n", gs.feed_rate.max(1)));
    let rot_deg = if gs.rotate.is_finite() { gs.rotate } else { 0.0 };
    let safe_dwell = if dwell_sec.is_finite() && dwell_sec > 0.0 { dwell_sec } else { 0.0 };
    let safe_off_delay = if gs.tool_off_delay.is_finite() && gs.tool_off_delay > 0.0 { gs.tool_off_delay } else { 0.0 };
    let safe_s = laser_s.max(0);
    let rot_rad = rot_deg.to_radians();
    let (cr, sr) = (rot_rad.cos(), rot_rad.sin());
    let jog_f = gs.jog_speed.max(1);
    for &[x0, y0] in points_mm {
        if !x0.is_finite() || !y0.is_finite() {
            continue;
        }
        let rx = x0 * cr - y0 * sr;
        let ry = x0 * sr + y0 * cr;
        if !rx.is_finite() || !ry.is_finite() {
            continue;
        }
        let sx = bh_gcode::fmt::decimal3(rx);
        let sy = bh_gcode::fmt::decimal3(ry);
        out.push_str(&format!("G0 X{sx}Y{sy} F{jog_f}\r\n"));
        out.push_str(&format!("S{safe_s}\r\n"));
        if safe_dwell > 0.0 {
            out.push_str(&format!("G4 P{}\r\n", bh_serial::javafmt::java_float(safe_dwell)));
        }
        out.push_str("S0\r\n");
        if safe_off_delay > 0.0 {
            out.push_str(&format!("G4 P{}\r\n", bh_serial::javafmt::java_float(safe_off_delay)));
        }
    }
    out.push_str("M5\r\n");
    if safe_off_delay > 0.0 {
        out.push_str(&format!("G4 P{}\r\n", bh_serial::javafmt::java_float(safe_off_delay)));
    }
    out.push_str("G90G0 X0Y0\r\n");
    push_custom_gcode(&mut out, &gs.end_gcode);
    out
}

/// 将纸面正向打点坐标套用机器 `Axes` 或 `EBB` 坐标变换。
pub fn dot_machine_points_mm(
    img: &RasterCanvas,
    opts: &DotOpts,
    axes: &bh_svg::Axes,
    ebb: bool,
) -> Vec<[f32; 2]> {
    let raw = dot_points_mm(img, opts);
    let dpi = if opts.dpi > 0 { opts.dpi as f32 } else { 96.0 };
    let iscale = if opts.internal_scale.is_finite() && opts.internal_scale > 0.0 { opts.internal_scale } else { 1.0 };
    let scale = if opts.scale.is_finite() && opts.scale > 0.0 { opts.scale } else { 1.0 };
    let k = (25.4 / dpi) * iscale * scale;
    let w_mm = img.width as f32 * k;
    let h_mm = img.height as f32 * k;

    if ebb {
        return raw.into_iter().map(|[x0, y0]| [y0, w_mm - x0]).collect();
    }

    let (ox, oy) = match axes.origin {
        bh_svg::Origin::LeftUp => (0.0_f32, 0.0_f32),
        bh_svg::Origin::RightUp => (w_mm, 0.0),
        bh_svg::Origin::LeftDown => (0.0, -h_mm),
        bh_svg::Origin::RightDown => (w_mm, -h_mm),
    };
    let mut tx = -ox;
    let mut ty = -oy;
    if axes.swap_xy {
        if axes.x_rev { ty = -ty; }
        if axes.y_rev { tx = -tx; }
        std::mem::swap(&mut tx, &mut ty);
    } else {
        if axes.x_rev { tx = -tx; }
        if axes.y_rev { ty = -ty; }
    }

    raw.into_iter()
        .map(|[px, py]| {
            let mut x = px;
            let mut y = -py;
            if axes.swap_xy {
                std::mem::swap(&mut x, &mut y);
            }
            if axes.x_rev {
                x = -x;
            }
            if axes.y_rev {
                y = -y;
            }
            [x + tx, y + ty]
        })
        .collect()
}

/// 全固件兼容的点阵 G-code 生成：
/// - `Grbl` 激光模式使用 `generate_dot_gcode`（`M3S0` / `S<laser_s>` / `G4 P<dwell>` / `S0`）；
/// - 其余所有笔控固件（Grbl 步进/舵机、Marlin、K_AT、EBB）通过 `bh_gcode::generate` 输出各固件原生的落笔驻留与抬笔指令。
pub fn generate_dot_gcode_for_dialect(
    points_mm: &[[f32; 2]],
    dwell_sec: f32,
    gs: &GenSettings,
    dialect: &bh_gcode::Dialect,
) -> String {
    if let bh_gcode::Dialect::Grbl(g) = dialect {
        if g.pen_type == bh_serial::GrblPenType::Laser {
            return generate_dot_gcode(points_mm, dwell_sec, g.laser_s, gs);
        }
    }
    let mut dot_gs = gs.clone();
    if matches!(dialect, bh_gcode::Dialect::Kat(_)) {
        // K_AT 强制不输出 `G4` 抬落笔延时
        dot_gs.tool_on_delay = 0.0;
        dot_gs.tool_off_delay = 0.0;
    } else {
        dot_gs.tool_on_delay = gs.tool_on_delay + dwell_sec.max(0.0);
    }
    let micro_paths: Vec<bh_gcode::Path> = points_mm
        .iter()
        .map(|&[x, y]| {
            let mut p = bh_gcode::Path::new();
            p.move_to(x, y);
            p.line_to(x + 0.02, y);
            p
        })
        .collect();
    bh_gcode::generate(&micro_paths, bh_gcode::Options { near_dst: 0.0, sort: false }, &dot_gs, dialect)
}
