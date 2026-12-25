//! 笔绘工坊图像页签与纯 Rust PDF 渲染。
//!
//! 覆盖全部 6 种图像矢量化模式与 PDF 光栅化：
//! - [`squiggle`]：波浪图
//! - [`thinning`]：单线字 / 中心线骨架细化
//! - [`edge`]：边缘轮廓闭合多边形追踪
//! - [`lines`]：实心填充排线
//! - [`dot`]：灰度点阵抖动与激光驻留 G-code
//! - [`sketch`]：四向交叉素描排线
//! - [`pdf`]：基于 `hayro` 的纯 Rust PDF 页数读取与高分辨率页面光栅化

pub mod dot;
pub mod edge;
pub mod lineart;
pub mod lines;
pub mod pdf;
mod pencil;
pub mod rectify;
pub mod sketch;
pub mod squiggle;
pub mod table_detect;
pub mod thinning;

use bh_gcode::Path as GcodePath;
use bh_svg::{Axes, Origin, Path as SvgPath, LINE, MOVE};
use image::imageops::FilterType;
use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("解码图像失败：{0}")]
    Image(#[from] image::ImageError),
    #[error("解析/渲染 PDF 失败：{0}")]
    Pdf(String),
    #[error("{0}")]
    TooManyPoints(String),
}

/// 白底合成后的光栅画布，预存标准灰度与 `DotTab` 灰度（`0.3R + 0.59G + 0.11B`）。
#[derive(Debug, Clone)]
pub struct RasterCanvas {
    pub width: usize,
    pub height: usize,
    pub gray: Vec<u8>,
    pub dot_gray: Vec<u8>,
    /// 超 `max_image_size` 自动缩图时的补偿倍率（使输出物理毫米尺寸保持原图一致）。
    pub downsample_scale: f32,
}

impl RasterCanvas {
    pub fn gray_at(&self, x: usize, y: usize) -> u8 {
        self.gray[y * self.width + x]
    }

    pub fn dot_gray_at(&self, x: usize, y: usize) -> u8 {
        self.dot_gray[y * self.width + x]
    }

    /// 按屏幕方向顺时针旋转 90° 的整数倍。
    /// `quarter_turns` 取 0..=3 以外的值时按模 4 处理。
    pub fn rotated_cw(&self, quarter_turns: u32) -> Self {
        let q = quarter_turns % 4;
        if q == 0 {
            return self.clone();
        }
        let (w, h) = (self.width, self.height);
        let (nw, nh) = if q % 2 == 1 { (h, w) } else { (w, h) };
        // 新图 (nx, ny) 取自原图哪一点
        let src = |nx: usize, ny: usize| -> usize {
            let (x, y) = match q {
                1 => (ny, h - 1 - nx),
                2 => (w - 1 - nx, h - 1 - ny),
                _ => (w - 1 - ny, nx),
            };
            y * w + x
        };
        let mut gray = Vec::with_capacity(nw * nh);
        let mut dot_gray = Vec::with_capacity(nw * nh);
        for ny in 0..nh {
            for nx in 0..nw {
                let i = src(nx, ny);
                gray.push(self.gray[i]);
                dot_gray.push(self.dot_gray[i]);
            }
        }
        Self { width: nw, height: nh, gray, dot_gray, downsample_scale: self.downsample_scale }
    }
}

#[cfg(test)]
mod rotate_tests {
    use super::RasterCanvas;

    fn canvas_2x3() -> RasterCanvas {
        // 2 宽 3 高：
        // 1 2
        // 3 4
        // 5 6
        let g = vec![1, 2, 3, 4, 5, 6];
        RasterCanvas { width: 2, height: 3, gray: g.clone(), dot_gray: g, downsample_scale: 1.0 }
    }

    #[test]
    fn rotate_cw_quarter_turns() {
        let c = canvas_2x3();
        let r1 = c.rotated_cw(1);
        assert_eq!((r1.width, r1.height), (3, 2));
        // 顺时针 90°：
        // 5 3 1
        // 6 4 2
        assert_eq!(r1.gray, vec![5, 3, 1, 6, 4, 2]);
        assert_eq!(r1.dot_gray, r1.gray);
        let r2 = c.rotated_cw(2);
        assert_eq!((r2.width, r2.height), (2, 3));
        assert_eq!(r2.gray, vec![6, 5, 4, 3, 2, 1]);
        let r3 = c.rotated_cw(3);
        assert_eq!(r3.gray, vec![2, 4, 6, 1, 3, 5]);
        assert_eq!(r1.rotated_cw(3).gray, c.gray);
        assert_eq!(c.rotated_cw(4).gray, c.gray);
    }
}

pub fn mm2px(mm: f32, dpi: i32) -> f32 {
    let d = if dpi > 0 { dpi as f32 } else { 96.0 };
    mm * 0.039_370_08 * d
}

pub fn px2mm(px: f32, dpi: i32) -> f32 {
    let d = if dpi > 0 { dpi as f32 } else { 96.0 };
    px / d * 25.4
}

/// 原图一个像素画到纸上要放大多少倍：内部缩放（PDF 渲染、大图缩小的补偿）× 用户缩放。不合法的按 1。
pub(crate) fn paper_k(internal_scale: f32, scale: f32) -> f32 {
    let i = if internal_scale.is_finite() && internal_scale > 0.0 { internal_scale } else { 1.0 };
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    i * s
}

/// 「每毫米 lpm 行」换成原图上的行距（原图像素，可以带小数）。
///
/// 原图像素换到纸面毫米时要再乘 `k`（[`paper_k`]），所以行距要先除掉 `k`，纸上才真是 1/lpm 毫米一行。
/// 以前按「1 毫米几个像素」取整、也不除 `k`：PDF、大图、放大缩小以后线距全不对，小数部分也被吃掉。
pub(crate) fn paper_step_px(lpm: f32, dpi: i32, k: f32) -> f32 {
    mm2px(1.0 / lpm.max(1e-3), dpi) / k
}

pub fn slider_map(val: i32, s_min: i32, s_max: i32, out_min: f32, out_max: f32, invert: bool) -> f32 {
    if s_min >= s_max {
        return out_min;
    }
    let v = val.clamp(s_min, s_max) as f32;
    let (a, b) = (s_min as f32, s_max as f32);
    let mapped = (v - a) / (b - a) * (out_max - out_min) + out_min;
    if invert {
        out_max + out_min - mapped
    } else {
        mapped
    }
}

/// 解码图片字节，并按 EXIF 里的拍摄方向转正。
///
/// 手机竖着拍的照片，像素是横着存的，另记一个「要转多少度」；不按它转，读进来就是躺着的。
/// 显示缩略图、识别表格、转刀路都要用这个，几处转法一致，框选和识别出来的位置才对得上。
pub fn decode_upright(bytes: &[u8]) -> image::ImageResult<image::DynamicImage> {
    decode_upright_inner(bytes).map_err(|e| match unsupported_photo_format(bytes) {
        // 苹果手机默认存 HEIC，读不了时原来只报一句英文「格式不支持」，用户不知道该怎么办
        Some(name) => image::ImageError::IoError(std::io::Error::other(format!(
            "不支持 {name} 格式（苹果手机等默认的照片格式），请先转成 JPG 再打开"
        ))),
        None => e,
    })
}

/// 解开后最多占多少内存（1 GB，约 3.5 亿像素的彩色图）。
const MAX_DECODED: u64 = 1 << 30;

fn decode_upright_inner(bytes: &[u8]) -> image::ImageResult<image::DynamicImage> {
    use image::ImageDecoder;
    let mut dec = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()?
        .into_decoder()?;
    // 读不到方向（没有 EXIF、格式不支持）就当是正的
    let ori = dec.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    // 几百 KB 的文件也能写着四万乘四万像素：先看解开要多少内存，太大就报错。真去申请，申请不到整个程序会直接退出
    if dec.total_bytes() > MAX_DECODED {
        let (w, h) = dec.dimensions();
        return Err(image::ImageError::IoError(std::io::Error::other(format!("图片太大（{w}×{h} 像素），请先缩小再打开"))));
    }
    let mut img = image::DynamicImage::from_decoder(dec)?;
    img.apply_orientation(ori);
    Ok(img)
}

/// 看文件头是不是 HEIC / AVIF（ISO 媒体文件，第 4..8 字节是 `ftyp`，后面跟品牌）。这两种本程序都解不了。
fn unsupported_photo_format(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return None;
    }
    match &bytes[8..12] {
        b"heic" | b"heix" | b"hevc" | b"hevx" | b"heim" | b"heis" | b"hevm" | b"hevs" | b"mif1" | b"msf1" => Some("HEIC"),
        b"avif" | b"avis" => Some("AVIF"),
        _ => None,
    }
}

/// 透明的地方叠到白底上，变成 RGB；给了 `size` 就同时缩到这个大小。
///
/// 要缩的时候先缩后叠：颜色先乘上不透明度再缩，缩完把缺的部分补成白。缩放是线性的，这样和
/// 「先铺一张原图大小的白底图再缩」结果一样（只差舍入），却省掉整张原图大小的中间图——大照片解码时内存少一大截。
pub(crate) fn white_rgb(img: image::DynamicImage, size: Option<(u32, u32)>) -> image::RgbImage {
    if !img.color().has_alpha() {
        let rgb = img.into_rgb8();
        return match size {
            Some((w, h)) => image::imageops::resize(&rgb, w, h, FilterType::Triangle),
            None => rgb,
        };
    }
    let mut rgba = img.into_rgba8();
    let (w, h) = rgba.dimensions();
    let Some((nw, nh)) = size else {
        let mut out = image::RgbImage::new(w, h);
        for (o, px) in out.pixels_mut().zip(rgba.pixels()) {
            let a = px[3] as f32 / 255.0;
            for ch in 0..3 {
                o[ch] = (px[ch] as f32 * a + 255.0 * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
            }
        }
        return out;
    };
    for px in rgba.pixels_mut() {
        let a = px[3] as f32 / 255.0;
        for ch in 0..3 {
            px[ch] = (px[ch] as f32 * a).round() as u8;
        }
    }
    let small = image::imageops::resize(&rgba, nw, nh, FilterType::Triangle);
    drop(rgba);
    let mut out = image::RgbImage::new(nw, nh);
    for (o, px) in out.pixels_mut().zip(small.pixels()) {
        for ch in 0..3 {
            o[ch] = (px[ch] as u16 + 255 - px[3] as u16).min(255) as u8;
        }
    }
    out
}

/// 解码 PNG/JPEG/BMP/GIF/WebP 字节（按 EXIF 方向转正），透明通道叠在纯白底上，超过上限的按比例缩小（透明边缘不出灰边）。
pub fn decode_raster_bytes(bytes: &[u8], max_image_size: u32) -> Result<RasterCanvas, Error> {
    let (rgb, scale) = fit_rgb(decode_upright(bytes)?, max_image_size);
    Ok(gray_canvas(&rgb, scale))
}

/// 透明处垫白，最长边超过 `max` 就缩小；返回彩色图和缩了几倍。
pub fn fit_rgb(img: image::DynamicImage, max: u32) -> (image::RgbImage, f32) {
    let (w, h, max) = (img.width(), img.height(), max.max(64));
    if w.max(h) <= max {
        return (white_rgb(img, None), 1.0);
    }
    let k = max as f32 / w.max(h) as f32;
    let size = (((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1));
    (white_rgb(img, Some(size)), 1.0 / k)
}

/// 彩色图转成灰度画布。
pub fn gray_canvas(rgb: &image::RgbImage, downsample_scale: f32) -> RasterCanvas {
    let (w, h) = (rgb.width() as usize, rgb.height() as usize);
    let mut gray = Vec::with_capacity(w * h);
    let mut dot_gray = Vec::with_capacity(w * h);
    for px in rgb.pixels() {
        let (r, g, b) = (px[0] as f32, px[1] as f32, px[2] as f32);
        gray.push((0.299 * r + 0.587 * g + 0.114 * b).round().clamp(0.0, 255.0) as u8);
        dot_gray.push((0.3 * r + 0.59 * g + 0.11 * b).round().clamp(0.0, 255.0) as u8);
    }
    RasterCanvas { width: w, height: h, gray, dot_gray, downsample_scale }
}

/// 自动识别输入字节是 PDF（`%PDF-` 头）还是位图并解码为 `RasterCanvas` + `internal_scale`。
pub fn decode_image_or_pdf(bytes: &[u8], pdf_page: usize, pdf_dpi: f32, settings_dpi: i32, max_image_size: u32) -> Result<(RasterCanvas, f32), Error> {
    if bytes.starts_with(b"%PDF-") {
        let rendered = pdf::render_pdf_page(bytes, pdf_page, pdf_dpi, settings_dpi, max_image_size)?;
        Ok((rendered.canvas, rendered.internal_scale))
    } else {
        let mut canvas = decode_raster_bytes(bytes, max_image_size)?;
        let scale = canvas.downsample_scale;
        canvas.downsample_scale = 1.0;
        Ok((canvas, scale))
    }
}

/// 公共缩放与坐标系参数。
#[derive(Debug, Clone)]
pub struct TransformOpts {
    pub dpi: i32,
    pub scale: f32,
    pub internal_scale: f32,
    pub axes: Axes,
}

impl Default for TransformOpts {
    fn default() -> Self {
        TransformOpts {
            dpi: 96,
            scale: 1.0,
            internal_scale: 1.0,
            axes: Axes::default(),
        }
    }
}

/// 对齐 `ImageTab.drawScaledPath(paths, true, q(0,0,w,h))` + + `coordinate.a.a(paths)`：
/// 保留整幅图的像素画幅（白边不裁掉），像素 `(x, y)` 转为机器毫米路径。
pub fn image_tab_to_generator_paths(mut paths: Vec<SvgPath>, img_w: usize, img_h: usize, tr: &TransformOpts) -> Vec<GcodePath> {
    if paths.is_empty() {
        return Vec::new();
    }
    let dpi = if tr.dpi > 0 { tr.dpi as f32 } else { 96.0 };
    let k = (25.4 / dpi) * tr.internal_scale * tr.scale;
    for p in &mut paths {
        p.scale(k, -k);
    }
    let w = img_w as f32 * k;
    let h = img_h as f32 * k;
    let axes = &tr.axes;
    let (ox, oy) = match axes.origin {
        Origin::LeftUp => (0.0_f32, 0.0_f32),
        Origin::RightUp => (w, 0.0),
        Origin::LeftDown => (0.0, -h),
        Origin::RightDown => (w, -h),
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

    let mut out = Vec::with_capacity(paths.len());
    for p in &paths {
        let mut gp = GcodePath::new();
        let n_pts = p.kinds.len().min(p.xy.len() / 2);
        for (i, &kind) in p.kinds[..n_pts].iter().enumerate() {
            let (mut x, mut y) = (p.xy[2 * i], p.xy[2 * i + 1]);
            if axes.swap_xy {
                std::mem::swap(&mut x, &mut y);
            }
            if axes.x_rev {
                x = -x;
            }
            if axes.y_rev {
                y = -y;
            }
            x += tx;
            y += ty;
            if kind == MOVE {
                gp.move_to(x, y);
            } else if kind == LINE {
                gp.line_to(x, y);
            }
        }
        if !gp.types.is_empty() {
            out.push(gp);
        }
    }
    out
}

/// 对齐 `EdgeTab extends SvgTab`：缩放为毫米后将路径自身包围盒左上角移到原点再应用坐标系。
pub fn edge_tab_to_generator_paths(mut paths: Vec<SvgPath>, tr: &TransformOpts) -> Vec<GcodePath> {
    if paths.is_empty() {
        return Vec::new();
    }
    let dpi = if tr.dpi > 0 { tr.dpi as f32 } else { 96.0 };
    let k = (25.4 / dpi) * tr.internal_scale * tr.scale;
    for p in &mut paths {
        p.scale(k, -k);
    }
    bh_svg::to_generator_paths(paths, &tr.axes)
        .into_iter()
        .map(|p| GcodePath { coords: p.xy, types: p.kinds, ..Default::default() })
        .collect()
}

/// 统一图像模式配置，供桌面端 UI 与批处理直接序列化调用。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum ImageModeConfig {
    Squiggle(squiggle::SquiggleOpts),
    Thinning(thinning::ThinningOpts),
    Edge(edge::EdgeOpts),
    Lines(lines::LinesOpts),
    Dot(dot::DotOpts),
    Sketch(sketch::SketchOpts),
}

/// 按给定图像模式一键生成毫米刀路。
pub fn process_image_mode(img: &RasterCanvas, mode: &ImageModeConfig, tr: &TransformOpts) -> Vec<GcodePath> {
    try_process_image_mode(img, mode, tr).unwrap_or_default()
}

/// 按给定图像模式生成毫米刀路（波浪图超 80 万点上限时返回错误中止）。
pub fn try_process_image_mode(img: &RasterCanvas, mode: &ImageModeConfig, tr: &TransformOpts) -> Result<Vec<GcodePath>, Error> {
    // 行距按纸面毫米算，要知道原图一个像素在纸上多大
    let k = paper_k(tr.internal_scale, tr.scale);
    Ok(match mode {
        ImageModeConfig::Squiggle(o) => {
            let mut o = o.clone();
            o.dpi = tr.dpi;
            image_tab_to_generator_paths(squiggle::try_squiggle_paths_scaled(img, &o, k)?, img.width, img.height, tr)
        }
        ImageModeConfig::Thinning(o) => image_tab_to_generator_paths(thinning::thinning_paths(img, o), img.width, img.height, tr),
        ImageModeConfig::Edge(o) => edge_tab_to_generator_paths(edge::edge_paths(img, o), tr),
        ImageModeConfig::Lines(o) => {
            let mut o = o.clone();
            o.dpi = tr.dpi;
            image_tab_to_generator_paths(lines::lines_paths_scaled(img, &o, k), img.width, img.height, tr)
        }
        ImageModeConfig::Dot(o) => {
            let mut o = o.clone();
            o.dpi = tr.dpi;
            // 预览和机器打点（`dot_machine_points_mm`）用同一套格子，缩放以这里为准
            o.scale = tr.scale;
            o.internal_scale = tr.internal_scale;
            image_tab_to_generator_paths(dot::dot_preview_paths(img, &o), img.width, img.height, tr)
        }
        ImageModeConfig::Sketch(o) => {
            let mut o = o.clone();
            o.dpi = tr.dpi;
            image_tab_to_generator_paths(sketch::sketch_paths_scaled(img, &o, k), img.width, img.height, tr)
        }
    })
}

/// 生成始终处于屏幕正向纸面坐标系 `[0..w_mm, 0..h_mm]`（左上角为原点，X 向右，Y 向下）的预览毫米路径，
/// 与 `process_image_mode` 的机器坐标系严格解耦，避免用户更改机器轴向后预览画面飞出纸外或颠倒。
pub fn process_image_preview_paths(img: &RasterCanvas, mode: &ImageModeConfig, dpi: i32, scale: f32, internal_scale: f32) -> Vec<GcodePath> {
    try_process_image_preview_paths(img, mode, dpi, scale, internal_scale).unwrap_or_default()
}

/// 同 `process_image_preview_paths`，超 80 万点时返回错误中止。
pub fn try_process_image_preview_paths(img: &RasterCanvas, mode: &ImageModeConfig, dpi: i32, scale: f32, internal_scale: f32) -> Result<Vec<GcodePath>, Error> {
    let screen_tr = TransformOpts {
        dpi,
        scale,
        internal_scale,
        axes: Axes {
            origin: Origin::LeftUp,
            swap_xy: false,
            x_rev: false,
            y_rev: true,
        },
    };
    try_process_image_mode(img, mode, &screen_tr)
}

/// EBB 机器在图像/SVG/DXF 页签下的坐标轴变换（在 `MachineType.Ebb` 分支的 `(x0, y0) -> (-y0, w - x0)`，其中输入为正向纸面 `[0..w, 0..h]` 毫米路径）。
pub fn screen_paths_to_ebb(paths: &[GcodePath], width_mm: f32) -> Vec<GcodePath> {
    let mut out = Vec::with_capacity(paths.len());
    for p in paths {
        let mut np = GcodePath::new();
        for (ty, x0, y0) in p.iter() {
            // 图像/SVG 在进 `coordinate.a` 前经历了 `(x, -y)`，所以 `y_pre = -y0`，EBB 纵向公式 `(-y_pre, qw - x0)` = `(y0, width_mm - x0)`，最终加 `(-oy, ox - qw) = (0, 0)`
            let nx = y0;
            let ny = width_mm - x0;
            if ty == MOVE {
                np.move_to(nx, ny);
            } else if ty == LINE {
                np.line_to(nx, ny);
            }
        }
        if !np.types.is_empty() {
            out.push(np);
        }
    }
    out
}

/// 计算灰度图的 Otsu 最大类间方差阈值并折算到 `0..=100` 滑块值。
pub fn otsu_threshold_slider(gray: &[u8]) -> i32 {
    if gray.is_empty() {
        return 50;
    }
    let mut hist = [0u64; 256];
    for &g in gray {
        hist[g as usize] += 1;
    }
    let total = gray.len() as f64;
    let sum_all: f64 = hist.iter().enumerate().map(|(i, &c)| (i as f64) * (c as f64)).sum();
    let mut w_b = 0.0f64;
    let mut sum_b = 0.0f64;
    let mut max_var = -1.0f64;
    let mut best_start = 128usize;
    let mut best_end = 128usize;
    for (t, &cnt) in hist.iter().enumerate() {
        w_b += cnt as f64;
        if w_b == 0.0 {
            continue;
        }
        let w_f = total - w_b;
        if w_f <= 0.0 {
            break;
        }
        sum_b += (t as f64) * (cnt as f64);
        let m_b = sum_b / w_b;
        let m_f = (sum_all - sum_b) / w_f;
        let var_between = w_b * w_f * (m_b - m_f) * (m_b - m_f);
        let eps = max_var.abs() * 1e-11 + 1e-12;
        if var_between > max_var + eps {
            max_var = var_between;
            best_start = t;
            best_end = t;
        } else if (var_between - max_var).abs() <= eps {
            best_end = t;
        }
    }
    if max_var <= 0.0 {
        return 50;
    }
    let best_t = (best_start + best_end) as f32 * 0.5;
    ((best_t / 255.0) * 100.0).round().clamp(0.0, 100.0) as i32
}

/// 将屏幕正向纸面毫米折线抗锯齿光栅化为纯白底 JPEG 图片。
pub fn render_polylines_to_jpeg(
    polylines_mm: &[Vec<[f32; 2]>],
    page_w_mm: f32,
    page_h_mm: f32,
    dpi: i32,
    stroke_rgb: [u8; 3],
    quality: u8,
) -> Result<Vec<u8>, Error> {
    render_polylines_with_guides_to_jpeg(polylines_mm, &[], page_w_mm, page_h_mm, dpi, stroke_rgb, [196, 202, 212], quality)
}

/// 将屏幕正向纸面毫米折线（及可选的纸张横线/方格辅助线）抗锯齿光栅化为纯白底 JPEG 图片。
#[allow(clippy::too_many_arguments)]
pub fn render_polylines_with_guides_to_jpeg(
    polylines_mm: &[Vec<[f32; 2]>],
    guide_polylines_mm: &[Vec<[f32; 2]>],
    page_w_mm: f32,
    page_h_mm: f32,
    dpi: i32,
    stroke_rgb: [u8; 3],
    guide_rgb: [u8; 3],
    quality: u8,
) -> Result<Vec<u8>, Error> {
    let safe_dpi = dpi.clamp(36, 600) as f32;
    let mut scale = safe_dpi / 25.4;
    let (page_w, page_h) = (page_w_mm.max(5.0), page_h_mm.max(5.0));
    // 图最大 8192 像素：以前超了直接把宽高夹到 8192，右边、下边的内容被裁掉；现在整页一起按比例缩小
    let longest = page_w.max(page_h);
    if longest.is_finite() && longest * scale > 8192.0 {
        scale = 8192.0 / longest;
    }
    let width = ((page_w * scale).round() as u32).clamp(16, 8192);
    let height = ((page_h * scale).round() as u32).clamp(16, 8192);

    let mut img = image::RgbImage::from_pixel(width, height, image::Rgb([255, 255, 255]));
    let feather = 0.75f32;

    if !guide_polylines_mm.is_empty() {
        let guide_half_w = (0.10 * scale).clamp(0.4, 1.4);
        let guide_r_bound = guide_half_w + feather;
        for poly in guide_polylines_mm {
            for seg in poly.windows(2) {
                let x0 = seg[0][0] * scale;
                let y0 = seg[0][1] * scale;
                let x1 = seg[1][0] * scale;
                let y1 = seg[1][1] * scale;
                if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
                    continue;
                }
                draw_aa_segment(&mut img, x0, y0, x1, y1, guide_half_w, feather, guide_r_bound, guide_rgb);
            }
        }
    }

    let half_w = (0.18 * scale).clamp(0.55, 2.6);
    let r_bound = half_w + feather;

    for poly in polylines_mm {
        if poly.is_empty() {
            continue;
        }
        if poly.len() == 1 {
            let cx = poly[0][0] * scale;
            let cy = poly[0][1] * scale;
            if !cx.is_finite() || !cy.is_finite() {
                continue;
            }
            draw_aa_segment(&mut img, cx, cy, cx, cy, half_w, feather, r_bound, stroke_rgb);
            continue;
        }
        for seg in poly.windows(2) {
            let x0 = seg[0][0] * scale;
            let y0 = seg[0][1] * scale;
            let x1 = seg[1][0] * scale;
            let y1 = seg[1][1] * scale;
            if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
                continue;
            }
            draw_aa_segment(&mut img, x0, y0, x1, y1, half_w, feather, r_bound, stroke_rgb);
        }
    }

    let mut out = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality.clamp(50, 100));
    enc.encode(
        img.as_raw(),
        width,
        height,
        image::ExtendedColorType::Rgb8,
    )?;
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn draw_aa_segment(
    img: &mut image::RgbImage,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    half_w: f32,
    feather: f32,
    r_bound: f32,
    stroke: [u8; 3],
) {
    if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
        return;
    }
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return;
    }
    let raw_min_x = (x0.min(x1) - r_bound).floor();
    let raw_max_x = (x0.max(x1) + r_bound).ceil();
    let raw_min_y = (y0.min(y1) - r_bound).floor();
    let raw_max_y = (y0.max(y1) + r_bound).ceil();
    if raw_max_x < 0.0 || raw_min_x > (w - 1) as f32 || raw_max_y < 0.0 || raw_min_y > (h - 1) as f32 {
        return;
    }
    let min_x = raw_min_x.max(0.0) as u32;
    let max_x = raw_max_x.min((w - 1) as f32) as u32;
    let min_y = raw_min_y.max(0.0) as u32;
    let max_y = raw_max_y.min((h - 1) as f32) as u32;
    if min_x > max_x || min_y > max_y {
        return;
    }
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len_sq = dx * dx + dy * dy;
    let len = len_sq.sqrt();

    for py in min_y..=max_y {
        let fy = py as f32 + 0.5;
        // 这一行上离线段不到 r_bound 的像素只是一小段，只算这一段：长斜线以前要把整个外接矩形
        // 逐个像素算一遍，几千像素长的线要算上千万次。范围故意多放 1 个像素，逐点判断照旧，结果不变
        let (lo, hi) = if len_sq <= 1e-6 || dy.abs() * 64.0 < len {
            // 很短或接近水平：外接矩形本来就只有几行，整行算
            (min_x as f32, max_x as f32)
        } else {
            // 到这条直线的垂直距离 < r 的那一段：以穿过点为中心、半宽 r·L/|dy|
            let cx = x0 + (fy - y0) * dx / dy;
            let half = r_bound * len / dy.abs();
            (cx - half - 1.0, cx + half + 1.0)
        };
        let row_min = (lo - 0.5).floor().max(min_x as f32) as u32;
        let row_max = (hi - 0.5).ceil().min(max_x as f32);
        if row_max < row_min as f32 {
            continue;
        }
        let row_max = row_max as u32;
        for px in row_min..=row_max {
            let fx = px as f32 + 0.5;
            let dist = if len_sq <= 1e-6 {
                ((fx - x0) * (fx - x0) + (fy - y0) * (fy - y0)).sqrt()
            } else {
                let t = (((fx - x0) * dx + (fy - y0) * dy) / len_sq).clamp(0.0, 1.0);
                let proj_x = x0 + t * dx;
                let proj_y = y0 + t * dy;
                ((fx - proj_x) * (fx - proj_x) + (fy - proj_y) * (fy - proj_y)).sqrt()
            };
            if dist >= r_bound {
                continue;
            }
            let alpha = if dist <= half_w - feather * 0.5 {
                1.0
            } else {
                ((r_bound - dist) / (r_bound - (half_w - feather * 0.5).max(0.0))).clamp(0.0, 1.0)
            };
            if alpha <= 0.0 {
                continue;
            }
            let cur = img.get_pixel_mut(px, py);
            for ch in 0..3 {
                let blended = stroke[ch] as f32 * alpha + cur[ch] as f32 * (1.0 - alpha);
                // 取更深像素避免相邻线段端点二次混合产生深色小圆点
                cur[ch] = cur[ch].min(blended.round().clamp(0.0, 255.0) as u8);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bh_gcode::{Dialect, GenSettings};
    use bh_serial::{EbbSettings, GrblPenType, GrblSettings, MarlinPenType, MarlinSettings};

    #[test]
    fn dot_gcode_supports_all_dialects_and_thin_vertical_edge_kept() {
        let mut canvas = RasterCanvas {
            width: 24,
            height: 24,
            gray: vec![255; 24 * 24],
            dot_gray: vec![255; 24 * 24],
            downsample_scale: 1.0,
        };
        // 画一条 1px 宽的竖直黑线，验证边缘轮廓在 simplify > 0 时不会因首尾重合被 RDP 整条抹掉
        for y in 4..20 {
            canvas.gray[y * 24 + 12] = 0;
            canvas.dot_gray[y * 24 + 12] = 0;
        }
        let edge_opts = edge::EdgeOpts {
            thin_first: false,
            slider_threshold: 50,
            slider_noise: 0,
            simplify_slider: 30,
        };
        let preview = process_image_preview_paths(&canvas, &ImageModeConfig::Edge(edge_opts), 96, 1.0, 1.0);
        assert!(!preview.is_empty(), "1px vertical stroke contour must survive RDP simplification");

        // 验证点阵图在 Grbl Stepper / Grbl Laser / Marlin / EBB 四类固件下均输出合法落笔指令
        let dot_opts = dot::DotOpts {
            method: dot::DotMethod::ErrorDiffusion,
            lines_per_mm: 2,
            filter_slider: 10,
            dwell_sec: 0.1,
            dpi: 96,
            scale: 1.0,
            internal_scale: 1.0,
        };
        let pts = dot::dot_machine_points_mm(
            &canvas,
            &dot_opts,
            &Axes { origin: Origin::RightDown, swap_xy: false, x_rev: true, y_rev: false },
            false,
        );
        assert!(!pts.is_empty());
        let gs = GenSettings {
            feed_rate: 1500,
            jog_speed: 3000,
            tool_on_delay: 0.05,
            tool_off_delay: 0.05,
            rotate: 0.0,
            offset_x: 0.0,
            offset_y: 0.0,
            start_gcode: String::new(),
            end_gcode: String::new(),
            tip: None,
        };
        let laser_gc = dot::generate_dot_gcode_for_dialect(
            &pts,
            0.1,
            &gs,
            &Dialect::Grbl(GrblSettings { pen_type: GrblPenType::Laser, laser_s: 800, ..Default::default() }),
        );
        assert!(laser_gc.contains("S800") && laser_gc.contains("G4 P0.1"));

        let stepper_gc = dot::generate_dot_gcode_for_dialect(
            &pts,
            0.1,
            &gs,
            &Dialect::Grbl(GrblSettings { pen_type: GrblPenType::Stepper, z_on: 3.0, z_off: 0.0, z_speed: 2000, ..Default::default() }),
        );
        assert!(stepper_gc.contains("Z3") && stepper_gc.contains("Z0"), "Grbl Stepper dot should use Z pen up/down: {stepper_gc}");

        let marlin_gc = dot::generate_dot_gcode_for_dialect(
            &pts,
            0.1,
            &gs,
            &Dialect::Marlin(MarlinSettings { pen_type: MarlinPenType::Servo, pen_up_pos: 50, pen_down_pos: 10, ..Default::default() }),
        );
        assert!(marlin_gc.contains("M280"), "Marlin Servo dot should emit M280: {marlin_gc}");

        let ebb_pts = dot::dot_machine_points_mm(&canvas, &dot_opts, &Axes::default(), true);
        let ebb_gc = dot::generate_dot_gcode_for_dialect(&ebb_pts, 0.1, &gs, &Dialect::Ebb(EbbSettings::default()));
        assert!(ebb_gc.contains("SP,0") && ebb_gc.contains("XM,"), "EBB dot should emit SP/XM commands: {ebb_gc}");
    }

    /// 原来逐个算外接矩形里每个像素的写法，留着对照。
    #[allow(clippy::too_many_arguments)]
    fn draw_aa_segment_full(
        img: &mut image::RgbImage,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        half_w: f32,
        feather: f32,
        r_bound: f32,
        stroke: [u8; 3],
    ) {
        let (w, h) = img.dimensions();
        let raw_min_x = (x0.min(x1) - r_bound).floor();
        let raw_max_x = (x0.max(x1) + r_bound).ceil();
        let raw_min_y = (y0.min(y1) - r_bound).floor();
        let raw_max_y = (y0.max(y1) + r_bound).ceil();
        if raw_max_x < 0.0 || raw_min_x > (w - 1) as f32 || raw_max_y < 0.0 || raw_min_y > (h - 1) as f32 {
            return;
        }
        let (dx, dy) = (x1 - x0, y1 - y0);
        let len_sq = dx * dx + dy * dy;
        for py in raw_min_y.max(0.0) as u32..=raw_max_y.min((h - 1) as f32) as u32 {
            let fy = py as f32 + 0.5;
            for px in raw_min_x.max(0.0) as u32..=raw_max_x.min((w - 1) as f32) as u32 {
                let fx = px as f32 + 0.5;
                let dist = if len_sq <= 1e-6 {
                    ((fx - x0) * (fx - x0) + (fy - y0) * (fy - y0)).sqrt()
                } else {
                    let t = (((fx - x0) * dx + (fy - y0) * dy) / len_sq).clamp(0.0, 1.0);
                    let (px_, py_) = (x0 + t * dx, y0 + t * dy);
                    ((fx - px_) * (fx - px_) + (fy - py_) * (fy - py_)).sqrt()
                };
                if dist >= r_bound {
                    continue;
                }
                let alpha = if dist <= half_w - feather * 0.5 {
                    1.0
                } else {
                    ((r_bound - dist) / (r_bound - (half_w - feather * 0.5).max(0.0))).clamp(0.0, 1.0)
                };
                if alpha <= 0.0 {
                    continue;
                }
                let cur = img.get_pixel_mut(px, py);
                for ch in 0..3 {
                    let blended = stroke[ch] as f32 * alpha + cur[ch] as f32 * (1.0 - alpha);
                    cur[ch] = cur[ch].min(blended.round().clamp(0.0, 255.0) as u8);
                }
            }
        }
    }

    #[test]
    fn aa_segment_row_span_matches_full_scan() {
        let mut seed = 0x1234_5678_9abc_def1u64;
        let mut rnd = |k: f32| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % 1_000_000) as f32 / 1_000_000.0 * k
        };
        for case in 0..400 {
            let (w, h) = (160u32, 120u32);
            let mut a = image::RgbImage::from_pixel(w, h, image::Rgb([255, 255, 255]));
            let mut b = a.clone();
            // 各种方向、长短，有的伸出图外，有的是一个点、有的几乎水平/竖直
            let (x0, y0) = (rnd(220.0) - 30.0, rnd(180.0) - 30.0);
            let (x1, y1) = match case % 5 {
                0 => (x0, y0),
                1 => (x0 + rnd(200.0) - 100.0, y0 + rnd(0.5)),
                2 => (x0 + rnd(0.5), y0 + rnd(200.0) - 100.0),
                _ => (rnd(220.0) - 30.0, rnd(180.0) - 30.0),
            };
            let half_w = 0.4 + rnd(2.4);
            let feather = 0.75;
            let r = half_w + feather;
            draw_aa_segment(&mut a, x0, y0, x1, y1, half_w, feather, r, [10, 20, 30]);
            draw_aa_segment_full(&mut b, x0, y0, x1, y1, half_w, feather, r, [10, 20, 30]);
            assert!(a == b, "第 {case} 条线 ({x0},{y0})-({x1},{y1}) 半宽 {half_w} 画得不一样");
        }
    }

    #[test]
    fn decode_turns_phone_photo_upright() {
        // 手机竖着拍、EXIF 写「顺时针转 90°」的照片：读进来要是转正的（宽高互换）
        let mut img = image::RgbImage::from_pixel(40, 20, image::Rgb([255, 255, 255]));
        for y in 0..20 {
            for x in 0..8 {
                img.put_pixel(x, y, image::Rgb([0, 0, 0]));
            }
        }
        let mut jpg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 95)
            .encode(img.as_raw(), 40, 20, image::ExtendedColorType::Rgb8)
            .unwrap();
        let plain = decode_upright(&jpg).unwrap();
        assert_eq!((plain.width(), plain.height()), (40, 20), "没有方向信息原样读");
        // 在 SOI 后面塞一个 APP1/Exif 段：Orientation=6（要顺时针转 90° 才是正的）
        let tiff: Vec<u8> = [
            &b"MM\0\x2a\0\0\0\x08"[..],
            &[0, 1],
            &[0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 6, 0, 0],
            &[0, 0, 0, 0],
        ]
        .concat();
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend(&tiff);
        let len = (app1.len() + 2) as u16;
        let mut with = jpg[..2].to_vec();
        with.extend([0xFF, 0xE1]);
        with.extend(len.to_be_bytes());
        with.extend(&app1);
        with.extend(&jpg[2..]);
        let up = decode_upright(&with).unwrap();
        assert_eq!((up.width(), up.height()), (20, 40), "要按 EXIF 方向转正");
        // 原来左边的黑条，顺时针转 90° 后在上边
        let g = up.to_luma8();
        assert!(g.get_pixel(10, 2)[0] < 60 && g.get_pixel(10, 37)[0] > 200);
        let c = decode_raster_bytes(&with, 4000).unwrap();
        assert_eq!((c.width, c.height), (20, 40));
    }

    #[test]
    fn otsu_bimodal_plateau_and_jpeg_negative_cull() {
        // 纯黑白双峰图（灰度 10 与 250 各占一半）：Otsu 平台中点应在 ~130（滑块 ~51），绝不能落在暗端 4
        let mut bimodal = vec![10u8; 500];
        bimodal.extend(std::iter::repeat_n(250u8, 500));
        let slider = otsu_threshold_slider(&bimodal);
        assert!((48..=54).contains(&slider), "双峰灰度图 Otsu 滑块应居中 (~51)，实际为 {slider}");
        assert_eq!(otsu_threshold_slider(&[200u8; 128]), 50, "纯色灰度图应安全回退 50");

        // 含负坐标与 NaN 的折线光栅化为白底 JPEG 时不应污染左/上边缘像素
        let polys = vec![
            vec![[-50.0, -50.0], [-20.0, -20.0]],
            vec![[f32::NAN, 10.0], [20.0, 20.0]],
        ];
        let jpg = render_polylines_to_jpeg(&polys, 50.0, 50.0, 96, [0, 0, 0], 95).unwrap();
        let decoded = image::load_from_memory(&jpg).unwrap().to_rgb8();
        assert_eq!(*decoded.get_pixel(0, 0), image::Rgb([255, 255, 255]));
    }

    #[test]
    fn round5_squiggle_zero_amp_overflow_kat_dot_no_g4_and_jpeg_guides() {
        // 1) slider_ymult = 0 应将波浪振幅压平为 0（水平直线）
        let dark = RasterCanvas {
            width: 80,
            height: 40,
            gray: vec![20; 80 * 40],
            dot_gray: vec![20; 80 * 40],
            downsample_scale: 1.0,
        };
        let flat_opts = squiggle::SquiggleOpts {
            slider_ymult: 0,
            lines_per_mm: 1,
            slider_xstep: 80,
            ..Default::default()
        };
        let flat_paths = squiggle::try_squiggle_paths(&dark, &flat_opts).unwrap();
        assert!(!flat_paths.is_empty());
        for p in &flat_paths {
            let y0 = p.xy[1];
            for i in 0..p.kinds.len() {
                assert!((p.xy[2 * i + 1] - y0).abs() < 1e-4, "ymult=0 应保持水平直线");
            }
        }

        // 2) 点阵图 K_AT 方言强制去除 G4 延时；Grbl 保留 G4 并按分号拆分起止宏
        let gs = GenSettings {
            feed_rate: 1500,
            jog_speed: 3000,
            tool_on_delay: 0.1,
            tool_off_delay: 0.1,
            rotate: 0.0,
            offset_x: 0.0,
            offset_y: 0.0,
            start_gcode: "M8;G21".into(),
            end_gcode: "M9;G0 X0Y0".into(),
            tip: None,
        };
        let pts = vec![[10.0_f32, 12.0_f32], [15.0_f32, 12.0_f32]];
        let kat_gc = dot::generate_dot_gcode_for_dialect(
            &pts,
            0.2,
            &gs,
            &Dialect::Kat(MarlinSettings::default()),
        );
        assert!(!kat_gc.contains("G4 "), "K_AT 点阵图不应输出 G4 延时: {kat_gc}");

        let grbl_dot = dot::generate_dot_gcode(&pts, 0.2, 1000, &gs);
        assert!(grbl_dot.contains("M8\r\nG21\r\n"), "点阵图 start_gcode 应按分号拆行: {grbl_dot}");
        assert!(grbl_dot.contains("G4 P0.2"), "点阵图延时应按最短浮点格式输出: {grbl_dot}");
        assert!(grbl_dot.contains("M9\r\nG0 X0Y0\r\n"), "点阵图 end_gcode 应按分号拆行: {grbl_dot}");

        // 3) 带参考线的 JPEG 渲染会把辅助线画到白底纸面上
        let guides = vec![vec![[5.0, 25.0], [45.0, 25.0]]];
        let jpg = render_polylines_with_guides_to_jpeg(&[], &guides, 50.0, 50.0, 96, [0, 0, 0], [180, 180, 180], 92).unwrap();
        let img = image::load_from_memory(&jpg).unwrap().to_rgb8();
        let mid_px = img.get_pixel(img.width() / 2, img.height() / 2);
        assert!(mid_px[0] < 230, "参考线应渲染在 JPEG 中央横线上，实际像素={mid_px:?}");
    }

    fn solid(w: usize, h: usize, f: impl Fn(usize, usize) -> u8) -> RasterCanvas {
        let g: Vec<u8> = (0..w * h).map(|i| f(i % w, i / w)).collect();
        RasterCanvas { width: w, height: h, gray: g.clone(), dot_gray: g, downsample_scale: 1.0 }
    }

    /// 横线的 y（毫米）去重排好。
    fn flat_rows(paths: &[GcodePath]) -> Vec<f32> {
        let mut ys: Vec<f32> = paths
            .iter()
            .filter(|p| {
                let c = &p.coords;
                c.len() >= 4 && (1..c.len() / 2).all(|i| (c[2 * i + 1] - c[1]).abs() < 1e-4) && (c[c.len() - 2] - c[0]).abs() > 1e-3
            })
            .map(|p| p.coords[1])
            .collect();
        ys.sort_by(f32::total_cmp);
        ys.dedup_by(|a, b| (*a - *b).abs() < 1e-3);
        ys
    }

    #[test]
    fn line_spacing_is_paper_mm_under_internal_scale_and_scale() {
        // 原图一个像素画到纸上 2 × 1.5 = 3 倍：每毫米 2 行，纸上就该 0.5mm 一行。
        // 以前按原图像素取整（3.78/2 → 2 像素）又不乘缩放，纸上成了 2 × 3 像素 ≈ 1.59mm 一行
        let img = solid(120, 80, |_, _| 0);
        let modes = [
            ("素描", ImageModeConfig::Sketch(sketch::SketchOpts { lines_per_mm: 2, layers: 1, ..Default::default() })),
            ("实心", ImageModeConfig::Lines(lines::LinesOpts { slider_toolsize: 2, ..Default::default() })),
            ("波浪", ImageModeConfig::Squiggle(squiggle::SquiggleOpts { lines_per_mm: 2, slider_ymult: 0, ..Default::default() })),
        ];
        for (name, mode) in modes {
            let paths = try_process_image_preview_paths(&img, &mode, 96, 1.5, 2.0).unwrap();
            let ys = flat_rows(&paths);
            assert!(ys.len() > 20, "{name} 行数 {}", ys.len());
            for w in ys.windows(2) {
                assert!((w[1] - w[0] - 0.5).abs() < 0.01, "{name} 行距 {}", w[1] - w[0]);
            }
        }
    }

    #[test]
    fn solid_fill_lines_meet_the_outline() {
        // 实心图：排线和外框用同一套坐标（像素角为整数）。以前排线在像素序号上，比外框偏左上半个像素、右端短一个像素
        let img = solid(40, 40, |x, y| if (10..30).contains(&x) && (10..30).contains(&y) { 0 } else { 255 });
        for vertical in [false, true] {
            let paths = lines::lines_paths(&img, &lines::LinesOpts { vertical, ..Default::default() });
            let (outline, fill): (Vec<_>, Vec<_>) = paths.iter().partition(|p| p.kinds.len() > 2);
            assert_eq!(outline.len(), 1);
            let xs = outline[0].xy.iter().step_by(2).copied();
            let (lo, hi) = xs.fold((f32::MAX, f32::MIN), |(a, b), v| (a.min(v), b.max(v)));
            assert_eq!((lo, hi), (10.0, 30.0));
            assert!(fill.len() > 10);
            for p in fill {
                let (a, b) = if vertical { (p.xy[1], p.xy[3]) } else { (p.xy[0], p.xy[2]) };
                let across = if vertical { p.xy[0] } else { p.xy[1] };
                assert_eq!((a.min(b), a.max(b)), (10.0, 30.0), "排线两头要正好到外框");
                assert!(across > 10.0 && across < 30.0 && across.fract() != 0.0, "排线在像素中间，不压在像素边上：{across}");
            }
        }
    }

    #[test]
    fn squiggle_rows_stay_in_their_lane() {
        // 弯曲强度拉满、全黑：每行的波浪不超过半个行距，相邻两行不交叉、也不出图
        let img = solid(200, 60, |_, _| 0);
        let o = squiggle::SquiggleOpts { lines_per_mm: 1, slider_ymult: 100, ..Default::default() };
        let paths = squiggle::try_squiggle_paths(&img, &o).unwrap();
        let step = mm2px(1.0, 96);
        let mut prev_max = f32::MIN;
        for p in &paths {
            let ys: Vec<f32> = p.xy.iter().skip(1).step_by(2).copied().collect();
            let (lo, hi) = ys.iter().fold((f32::MAX, f32::MIN), |(a, b), &v| (a.min(v), b.max(v)));
            assert!(hi - lo <= step + 1e-3, "一行的起伏 {} 超过行距 {step}", hi - lo);
            assert!(lo >= 0.0 && hi <= 60.0);
            assert!(lo >= prev_max - 1e-3, "和上一行交叉了");
            prev_max = hi;
            // 振荡最快（全黑）时也要每一波有足够的点：相邻两点相位差不超过 0.8 弧度
            let xs: Vec<f32> = p.xy.iter().step_by(2).copied().collect();
            assert!(xs.windows(2).all(|w| (w[1] - w[0]).abs() <= 0.8 / ((0.35 + 1.85) / 3.0) + 1e-3));
        }
        assert!(paths.len() >= 3);
    }

    #[test]
    fn jpeg_export_shrinks_instead_of_cropping() {
        // 1000mm 宽、300dpi 要 11811 像素，超过 8192：整页按比例缩，右边的线还在图里（以前被裁掉）
        let polys = vec![vec![[990.0, 10.0], [996.0, 10.0]]];
        let jpg = render_polylines_to_jpeg(&polys, 1000.0, 20.0, 300, [0, 0, 0], 90).unwrap();
        let img = image::load_from_memory(&jpg).unwrap().to_luma8();
        assert_eq!(img.width(), 8192);
        assert_eq!(img.height(), (20.0f32 * 8192.0 / 1000.0).round() as u32);
        let x = (993.0 / 1000.0 * 8192.0) as u32;
        assert!(img.get_pixel(x, img.height() / 2)[0] < 128, "右端的线要在图里");
    }

    #[test]
    fn transparent_png_shrinks_like_white_then_resize() {
        // 先缩后叠白底（省内存）和原来「先叠白底再缩」结果只差舍入
        let (w, h) = (300u32, 200u32);
        let mut rgba = image::RgbaImage::new(w, h);
        for (x, y, p) in rgba.enumerate_pixels_mut() {
            let a = if x < 100 { 0 } else if x < 200 { (y * 255 / h) as u8 } else { 255 };
            *p = image::Rgba([(x % 7 * 30) as u8, 0, (y % 5 * 50) as u8, a]);
        }
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(rgba.clone())
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let c = decode_raster_bytes(&png, 100).unwrap();
        assert_eq!((c.width, c.height), (100, 67));
        let mut white = image::RgbImage::new(w, h);
        for (o, p) in white.pixels_mut().zip(rgba.pixels()) {
            let a = p[3] as f32 / 255.0;
            for ch in 0..3 {
                o[ch] = (p[ch] as f32 * a + 255.0 * (1.0 - a)).round() as u8;
            }
        }
        let old = image::imageops::resize(&white, 100, 67, FilterType::Triangle);
        for (i, p) in old.pixels().enumerate() {
            let g = (0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32).round() as i32;
            assert!((g - c.gray[i] as i32).abs() <= 2, "第 {i} 个像素 {g} / {}", c.gray[i]);
        }
        // 全透明的一边是白的
        assert_eq!(c.gray[0], 255);
    }

    #[test]
    fn heic_gets_a_plain_hint() {
        let mut heic = vec![0, 0, 0, 0x18];
        heic.extend(b"ftypheic");
        heic.extend([0u8; 40]);
        let e = decode_raster_bytes(&heic, 4000).unwrap_err().to_string();
        assert!(e.contains("HEIC") && e.contains("JPG"), "{e}");
        let e = table_detect::detect_table_from_bytes(&heic, 60).unwrap_err();
        assert!(e.contains("HEIC"), "{e}");
    }
}
