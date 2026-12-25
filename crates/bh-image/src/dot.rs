//! 灰度点阵页签。
//!
//! 有意和原实现不同的地方：原实现整幅原图逐像素抖动后再隔几个像素取一个点，会混叠出条纹、深浅不对，
//! 反向行的列也和正向行错开；这里先按行距把原图求平均缩成格子，在格子上抖动，每格一个点（见 `dot_points_px`）。
//! 行距按纸面毫米算（乘上内部缩放和用户缩放），收尾回到带偏移的起点。

use bh_gcode::GenSettings;
use bh_svg::Path;
use serde::{Deserialize, Serialize};

use crate::{paper_k, paper_step_px, px2mm, slider_map, RasterCanvas};
#[cfg(test)]
use crate::mm2px;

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

/// 格子最多这么多个（4000×4000），再多 G-code 也没法写；超了就把格子放大。
const MAX_DOT_CELLS: usize = 16_000_000;

/// 打点位置，单位是原图像素（像素角是整数，`(0,0)` 是左上角），按写的顺序排好（蛇形）。
///
/// 以前先在原图每个像素上抖动，再每隔 `step` 个像素取一个点：拜耳矩阵每次只取到同一两个阈值
/// （50% 灰可能一个点都不出）、误差扩散的误差也被隔点丢掉，出来是混叠条纹、深浅全不对；
/// 反向行又是从右往左倒数 `step`，和正向行的列对不齐。现在先把原图按格子（边长 = 纸上的行距）
/// 求平均缩小，在缩小后的格子上抖动，每格最多一个点，点放在格子中心；正反向行用的是同一组格子。
fn dot_points_px(img: &RasterCanvas, opts: &DotOpts) -> Vec<[f32; 2]> {
    let (w, h) = (img.width, img.height);
    if w == 0 || h == 0 || img.dot_gray.len() < w * h {
        return Vec::new();
    }
    let filter_max = slider_map(opts.filter_slider, 0, 100, 0.0, 255.0, true) as i32 as f32;
    let lpm = opts.lines_per_mm.clamp(1, 10) as f32;
    let k = paper_k(opts.internal_scale, opts.scale);
    let mut step = paper_step_px(lpm, opts.dpi, k);
    let count = |s: f32| ((w as f32 / s).ceil() as usize).max(1).saturating_mul(((h as f32 / s).ceil() as usize).max(1));
    if !step.is_finite() || step <= 0.0 {
        step = 1.0;
    }
    while count(step) > MAX_DOT_CELLS {
        step *= 1.25;
    }
    let nc = ((w as f32 / step).ceil() as usize).max(1);
    let nr = ((h as f32 / step).ceil() as usize).max(1);
    // 每个格子覆盖的原图像素范围 [a, b)；格子比像素还小时取它落在的那个像素
    let span = |i: usize, n: usize| -> (usize, usize) {
        let a = ((i as f32 * step) as usize).min(n - 1);
        let b = (((i + 1) as f32 * step) as usize).clamp(a + 1, n);
        (a, b)
    };
    let cols: Vec<(usize, usize)> = (0..nc).map(|i| span(i, w)).collect();
    let rows: Vec<(usize, usize)> = (0..nr).map(|j| span(j, h)).collect();
    // 格子中心（最后一格可能不满，取它实际盖住部分的中点）
    let center = |i: usize, n: usize| -> f32 { (i as f32 * step + ((i + 1) as f32 * step).min(n as f32)) * 0.5 };

    // grid[j * nc + i]：格子平均灰度
    let mut grid = vec![0.0_f32; nc * nr];
    let mut col_sum = vec![0u64; nc];
    for (j, &(y0, y1)) in rows.iter().enumerate() {
        col_sum.iter_mut().for_each(|v| *v = 0);
        for y in y0..y1 {
            let row = &img.dot_gray[y * w..(y + 1) * w];
            for (i, &(x0, x1)) in cols.iter().enumerate() {
                col_sum[i] += row[x0..x1].iter().map(|&g| g as u64).sum::<u64>();
            }
        }
        for (i, &(x0, x1)) in cols.iter().enumerate() {
            grid[j * nc + i] = col_sum[i] as f32 / ((x1 - x0) * (y1 - y0)) as f32;
        }
    }

    let mut out_mask = vec![0u8; nc * nr];
    match opts.method {
        DotMethod::OrderedBayer => {
            let denom = 65.0_f32;
            for j in 0..nr {
                for i in 0..nc {
                    let g = grid[j * nc + i];
                    if g <= filter_max {
                        let thr = (BAYER_8X8[i % 8][j % 8] / denom) * 255.0;
                        out_mask[j * nc + i] = u8::from(g <= thr);
                    }
                }
            }
        }
        DotMethod::ErrorDiffusion => {
            // 蛇形：偶数行从左往右、奇数行从右往左，误差核跟着左右翻
            for j in 0..nr {
                let rev = j % 2 == 1;
                for n in 0..nc {
                    let i = if rev { nc - 1 - n } else { n };
                    let g = grid[j * nc + i];
                    if g > filter_max {
                        continue;
                    }
                    let q = if g > 127.5 { 255.0 } else { 0.0 };
                    let err = g - q;
                    for (ky, _) in DIFF_KERNEL[0].iter().enumerate() {
                        let ny = j + ky;
                        if ny >= nr {
                            continue;
                        }
                        for kx in -2isize..=2 {
                            let nx = if rev { i as isize - kx } else { i as isize + kx };
                            if nx >= 0 && (nx as usize) < nc {
                                grid[ny * nc + nx as usize] += err * DIFF_KERNEL[(kx + 2) as usize][ky];
                            }
                        }
                    }
                    out_mask[j * nc + i] = u8::from(q == 0.0);
                }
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
            for (m, &g) in out_mask.iter_mut().zip(&grid) {
                if g <= filter_max {
                    let g_approx = (next_u01() + next_u01() + next_u01() - 1.5) * 1.414;
                    let sigma = (g * (255.0 - g)).max(0.0).sqrt();
                    *m = u8::from(g + g_approx * sigma <= 127.5);
                }
            }
        }
    }

    let mut pts = Vec::new();
    for j in 0..nr {
        let rev = j % 2 == 1;
        let cy = center(j, h);
        for n in 0..nc {
            let i = if rev { nc - 1 - n } else { n };
            if out_mask[j * nc + i] == 1 {
                pts.push([center(i, w), cy]);
            }
        }
    }
    pts
}

/// 生成毫米坐标下的打点序列 `[x, y]`（原点左上，y 向下，正值毫米）。
pub fn dot_points_mm(img: &RasterCanvas, opts: &DotOpts) -> Vec<[f32; 2]> {
    let k = paper_k(opts.internal_scale, opts.scale);
    dot_points_px(img, opts)
        .into_iter()
        .map(|[x, y]| [px2mm(x * k, opts.dpi), px2mm(y * k, opts.dpi)])
        .collect()
}

/// 将点阵转为画布预览/普通笔绘可用的极短落笔路径（原图像素坐标，每点 0.15px 短划）。
///
/// 格子大小按 `opts.scale` × `opts.internal_scale` 算，和 [`dot_points_mm`] / [`dot_machine_points_mm`] 是同一批点；
/// 调用方再按同样的倍数换成毫米（[`crate::image_tab_to_generator_paths`]）。
pub fn dot_preview_paths(img: &RasterCanvas, opts: &DotOpts) -> Vec<Path> {
    let pts = dot_points_px(img, opts);
    let mut out = Vec::with_capacity(pts.len());
    for [px, py] in pts {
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

/// 生成激光/驻留打点专用 G-code（`G21`/`G90`/`F`/`M5`/`M3S0`、`G0`、`S<laser_s>`、`G4 P<dwell>`、`S0`、`M5`、回到起点 `G90G0 X{偏移}Y{偏移}`）。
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
    out.push_str(&home_line(gs));
    out.push_str("\r\n");
    push_custom_gcode(&mut out, &gs.end_gcode);
    out
}

/// 写完回到开头笔所在的地方。开头设零把那里定成 (偏移 X, 偏移 Y)，回 X0Y0 就差一个偏移量，
/// 连打几页越打越偏。和 `bh_gcode::generate` 的收尾（`home_line`）一样：偏移是 0 时照旧 `G90G0 X0Y0`。
fn home_line(gs: &GenSettings) -> String {
    let plain = bh_serial::commands::grbl::home();
    let (ox, oy) = (gs.offset_x, gs.offset_y);
    if (ox == 0.0 && oy == 0.0) || !ox.is_finite() || !oy.is_finite() {
        return plain;
    }
    let xy = format!("X{}Y{}", bh_gcode::fmt::decimal3(ox), bh_gcode::fmt::decimal3(oy));
    plain.replacen("X0Y0", &xy, 1)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn canvas(w: usize, h: usize, f: impl Fn(usize, usize) -> u8) -> RasterCanvas {
        let g: Vec<u8> = (0..w * h).map(|i| f(i % w, i / w)).collect();
        RasterCanvas { width: w, height: h, gray: g.clone(), dot_gray: g, downsample_scale: 1.0 }
    }

    fn opts(method: DotMethod, lpm: i32) -> DotOpts {
        DotOpts { method, lines_per_mm: lpm, filter_slider: 0, ..DotOpts::default() }
    }

    /// 格子数（96dpi、1 倍）。
    fn cells(img: &RasterCanvas, lpm: i32) -> usize {
        let s = mm2px(1.0 / lpm as f32, 96);
        (img.width as f32 / s).ceil() as usize * (img.height as f32 / s).ceil() as usize
    }

    #[test]
    fn half_gray_and_fine_pattern_give_half_the_dots() {
        // 50% 灰、以及 2 像素一周期的黑白细纹（平均也是 50%）：一半左右的格子出点。
        // 以前隔 4 个像素取一个点，拜耳矩阵每次只取到 2/3/4/1 这几个最小的阈值，50% 灰一个点都不出；
        // 细纹每次都取到同一种颜色，要么全黑要么全白
        let gray = canvas(200, 200, |_, _| 128);
        let stripes = canvas(200, 200, |x, _| if x % 2 == 0 { 0 } else { 255 });
        let checker = canvas(200, 200, |x, y| if (x + y) % 2 == 0 { 0 } else { 255 });
        for img in [&gray, &stripes, &checker] {
            for m in [DotMethod::OrderedBayer, DotMethod::ErrorDiffusion, DotMethod::RandomStipple] {
                let n = dot_points_mm(img, &opts(m, 1)).len() as f32 / cells(img, 1) as f32;
                assert!((0.4..=0.6).contains(&n), "{m:?} 出点比例 {n}");
            }
        }
        // 全黑每格一个点，全白一个都没有
        let black = canvas(100, 60, |_, _| 0);
        assert_eq!(dot_points_mm(&black, &opts(DotMethod::ErrorDiffusion, 2)).len(), cells(&black, 2));
        let white = canvas(100, 60, |_, _| 255);
        assert!(dot_points_mm(&white, &opts(DotMethod::OrderedBayer, 2)).is_empty());
    }

    #[test]
    fn dot_pitch_follows_paper_mm_and_rows_line_up() {
        // 原图一个像素画到纸上 2 倍（PDF/大图内部缩放）× 用户缩放 1.5：每毫米 2 行就是纸上 0.5mm 一个点。
        // 以前按原图像素取整（1.89 → 2 像素）又不管缩放，点距成了 2px × 3 ≈ 1.59mm
        let img = canvas(90, 40, |_, _| 0);
        let o = DotOpts { internal_scale: 2.0, scale: 1.5, ..opts(DotMethod::OrderedBayer, 2) };
        let pts = dot_points_mm(&img, &o);
        let row0: Vec<f32> = pts.iter().filter(|p| (p[1] - pts[0][1]).abs() < 1e-4).map(|p| p[0]).collect();
        assert!(row0.len() > 10);
        // 最后一格不满，点在它实际盖住部分的中间，不算
        for w in row0[..row0.len() - 1].windows(2) {
            assert!(((w[1] - w[0]).abs() - 0.5).abs() < 0.01, "点距 {}", (w[1] - w[0]).abs());
        }
        // 蛇形：第二行倒着走，但和第一行是同一组列（以前倒着从右边数步长，列错开）
        let y1 = pts.iter().map(|p| p[1]).find(|&y| y > pts[0][1] + 1e-3).unwrap();
        assert!((y1 - pts[0][1] - 0.5).abs() < 0.01, "行距 {}", y1 - pts[0][1]);
        let mut row1: Vec<f32> = pts.iter().filter(|p| (p[1] - y1).abs() < 1e-4).map(|p| p[0]).collect();
        assert!(row1[0] > row1[1], "第二行倒着走");
        row1.reverse();
        assert_eq!(row0, row1, "正反两行的列要对齐");
        // 点都在图里（纸上宽 90px × 3 倍）
        let w_mm = px2mm(90.0 * 3.0, 96);
        assert!(pts.iter().all(|p| p[0] > 0.0 && p[0] < w_mm));
        // 预览（原图像素）乘同样的倍数就是机器上的点
        let pv = dot_preview_paths(&img, &o);
        assert_eq!(pv.len(), pts.len());
        for (p, q) in pv.iter().zip(&pts) {
            assert!((px2mm(p.xy[0] * 3.0, 96) - q[0]).abs() < 1e-3 && (px2mm(p.xy[1] * 3.0, 96) - q[1]).abs() < 1e-3);
        }
    }

    #[test]
    fn laser_dot_gcode_returns_to_offset_origin() {
        let gs = GenSettings {
            feed_rate: 1500,
            jog_speed: 3000,
            tool_on_delay: 0.0,
            tool_off_delay: 0.0,
            rotate: 0.0,
            offset_x: 5.0,
            offset_y: -3.0,
            start_gcode: String::new(),
            end_gcode: String::new(),
            tip: None,
        };
        let g = generate_dot_gcode(&[[1.0, 2.0]], 0.1, 800, &gs);
        assert!(g.contains("G90G0 X5.000Y-3.000\r\n") && !g.contains("X0Y0"), "{g}");
        let z = generate_dot_gcode(&[[1.0, 2.0]], 0.1, 800, &GenSettings { offset_x: 0.0, offset_y: 0.0, ..gs });
        assert!(z.contains("G90G0 X0Y0\r\n"));
    }
}
