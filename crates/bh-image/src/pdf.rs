//! 纯 Rust PDF 光栅渲染（基于 `hayro` + `vello_cpu`，默认 200 DPI，无原生动态库依赖）。

use std::path::Path;
use std::sync::{Arc, OnceLock};

use hayro::hayro_interpret::font::{FontData, FontQuery};
use hayro::hayro_interpret::hayro_cmap::CidFamily;
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{render, PixmapSettings, RenderCache, RenderSettings};

use hayro::vello_cpu::peniko::ImageAlphaType;
use hayro::vello_cpu::Pixels;
use image::{RgbImage, RgbaImage};

use crate::{fit_rgb, gray_canvas, Error, RasterCanvas};

/// 渲染出来的单页 PDF 结果。
#[derive(Debug, Clone)]
pub struct RenderedPdfPage {
    pub page_index: usize,
    pub page_count: usize,
    pub render_dpi: f32,
    /// 传给 `ImageTab.internalScale` 后物理毫米尺寸与原 PDF 一致。
    pub internal_scale: f32,
    /// 渲染出来的原样（白底彩色）。
    pub image: RgbImage,
    pub canvas: RasterCanvas,
}

impl RenderedPdfPage {
    /// 存成 PNG（底图要存进模板；只看、只描线的用不着）。
    pub fn png(&self) -> Result<Vec<u8>, Error> {
        use image::codecs::png::{CompressionType, FilterType, PngEncoder};
        let mut out = Vec::new();
        self.image
            .write_with_encoder(PngEncoder::new_with_quality(&mut out, CompressionType::Default, FilterType::Adaptive))
            .map_err(|e| Error::Pdf(format!("编码 PDF 页面 PNG 失败：{e}")))?;
        Ok(out)
    }

    /// 缩小了给人看的，长边最多 `max`。
    pub fn thumbnail(&self, max: u32) -> RgbImage {
        let (w, h) = self.image.dimensions();
        if w.max(h) <= max {
            return self.image.clone();
        }
        let k = max as f64 / w.max(h) as f64;
        let side = |v: u32| ((v as f64 * k).round() as u32).max(1);
        image::imageops::thumbnail(&self.image, side(w), side(h))
    }
}

/// 系统中文字体：常规、粗体各读一次就记住。以前每遇到一个要回退的字体就把十几 MB 的字体文件整个重读一遍，
/// 中文多的 PDF 渲染一页能读上百次。
fn load_system_cjk_font(bold: bool) -> Option<(FontData, u32)> {
    static REGULAR: OnceLock<Option<FontData>> = OnceLock::new();
    static BOLD: OnceLock<Option<FontData>> = OnceLock::new();
    let cell = if bold { &BOLD } else { &REGULAR };
    cell.get_or_init(|| read_system_cjk_font(bold)).clone().map(|d| (d, 0))
}

fn read_system_cjk_font(bold: bool) -> Option<FontData> {
    let candidates: &[&str] = if bold {
        &[
            r"C:\Windows\Fonts\msyhbd.ttc",
            r"C:\Windows\Fonts\simhei.ttf",
            r"C:\Windows\Fonts\simsun.ttc",
        ]
    } else {
        &[
            r"C:\Windows\Fonts\simsun.ttc",
            r"C:\Windows\Fonts\msyh.ttc",
            r"C:\Windows\Fonts\simhei.ttf",
        ]
    };
    for p in candidates {
        if Path::new(p).is_file() {
            if let Ok(bytes) = std::fs::read(p) {
                return Some(Arc::new(bytes));
            }
        }
    }
    None
}

fn interpreter_settings() -> InterpreterSettings {
    InterpreterSettings {
        font_resolver: Arc::new(|query| match query {
            FontQuery::Standard(s) => Some(s.get_font_data()),
            FontQuery::Fallback(f) => {
                let is_cjk_cid = f.character_collection.as_ref().is_some_and(|cc| {
                    matches!(cc.family, CidFamily::AdobeGB1 | CidFamily::AdobeCNS1 | CidFamily::AdobeJapan1 | CidFamily::AdobeKorea1)
                });
                let is_cjk_name = is_cjk_font_name(f.post_script_name.as_deref().unwrap_or(""));
                if is_cjk_cid || is_cjk_name {
                    if let Some(cjk) = load_system_cjk_font(f.is_bold) {
                        return Some(cjk);
                    }
                }
                Some(f.pick_standard_font().get_font_data())
            }
        }),
        ..Default::default()
    }
}

/// 字体名看着像中日韩字体。以前光看有没有 `hei`、`ming`、`gothic`：Century Gothic、Fahrenheit、
/// Bookman 之类的西文字体也被换成宋体，英文排版全变了。现在只认中日韩字体名里才有的写法。
fn is_cjk_font_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    const KEYS: [&str; 30] = [
        "simsun", "simhei", "yahei", "msyh", "msjh", "kaiti", "stkai", "fangsong", "song", "heiti", "sthei", "fzhei",
        "dengxian", "mingliu", "pmingliu", "mincho", "msgothic", "ms-gothic", "mspgothic", "ms-pgothic", "msuigothic",
        "yugothic", "hiragino", "batang", "gulim", "dotum", "malgun", "cjk", "sourcehan", "notosanssc",
    ];
    KEYS.iter().any(|k| n.contains(k))
}

/// 读取 PDF 总页数。
pub fn pdf_page_count(bytes: &[u8]) -> Result<usize, Error> {
    let pdf = Pdf::new(bytes.to_vec()).map_err(|e| Error::Pdf(format!("{e:?}")))?;
    Ok(pdf.pages().len())
}

/// 将 PDF 第 `page_index`（0 基）页按 `render_dpi`栅格化为白底图像。
pub fn render_pdf_page(bytes: &[u8], page_index: usize, render_dpi: f32, settings_dpi: i32, max_image_size: u32) -> Result<RenderedPdfPage, Error> {
    let dpi = if render_dpi.is_finite() && render_dpi > 10.0 { render_dpi } else { 200.0 };
    let pdf = Pdf::new(bytes.to_vec()).map_err(|e| Error::Pdf(format!("{e:?}")))?;
    let pages = pdf.pages();
    if pages.is_empty() {
        return Err(Error::Pdf("PDF 没有任何页面".into()));
    }
    if page_index >= pages.len() {
        return Err(Error::Pdf(format!("页码越界：{page_index}（共 {} 页）", pages.len())));
    }
    let page = &pages[page_index];
    let (pw, ph) = page.render_dimensions();
    if !pw.is_finite() || !ph.is_finite() || !(1e-2..=1e7).contains(&pw) || !(1e-2..=1e7).contains(&ph) {
        return Err(Error::Pdf(format!("PDF 页面尺寸异常：({pw}, {ph})")));
    }
    let max_limit = max_image_size.clamp(256, 16384) as f32;
    let safe_dpi = if dpi.is_finite() && dpi > 0.0 { dpi.clamp(18.0, 2400.0) } else { 150.0 };
    let mut scale = safe_dpi / 72.0;
    let max_dim = pw.max(ph) * scale;
    let mut effective_dpi = safe_dpi;
    if max_dim > max_limit && pw.max(ph) > 0.0 {
        scale = max_limit / pw.max(ph);
        effective_dpi = scale * 72.0;
    }
    let min_dim = pw.min(ph) * scale;
    if min_dim < 1.0 {
        let boost = (1.0 / pw.min(ph)).max(scale);
        if !boost.is_finite() || pw.max(ph) * boost > 16384.0 {
            return Err(Error::Pdf(format!("PDF 页面长宽比超出可渲染范围：({pw}, {ph})")));
        }
        scale = boost;
        effective_dpi = scale * 72.0;
    }
    if !effective_dpi.is_finite() || effective_dpi <= 0.0 || (pw * scale) < 1.0 || (ph * scale) < 1.0 {
        return Err(Error::Pdf("PDF 渲染分辨率无效".into()));
    }

    let cache = RenderCache::new();
    let interp = interpreter_settings();
    let rsettings = RenderSettings::default();
    let psettings = PixmapSettings {
        x_scale: scale,
        y_scale: scale,
        bg_color: WHITE,
    };
    let pixmap = render(page, &cache, &interp, &rsettings, &psettings);
    let (w, h) = (pixmap.width() as u32, pixmap.height() as u32);
    let image = match pixmap.try_take_rgb8(ImageAlphaType::Alpha) {
        Pixels::Rgb8(v) => RgbImage::from_raw(w, h, v),
        Pixels::Rgba8(v) => RgbaImage::from_raw(w, h, v).map(|i| fit_rgb(i.into(), u32::MAX).0),
    }
    .ok_or_else(|| Error::Pdf("PDF 页面像素不全".into()))?;
    // 尺寸四舍五入后偶尔比上限多一个像素，才要再缩
    let mut canvas = if w.max(h) <= max_image_size.max(64) {
        gray_canvas(&image, 1.0)
    } else {
        let (small, k) = fit_rgb(image.clone().into(), max_image_size);
        gray_canvas(&small, k)
    };
    let sdpi = if settings_dpi > 0 { settings_dpi as f32 } else { 96.0 };
    let internal_scale = (sdpi / effective_dpi) * canvas.downsample_scale;
    canvas.downsample_scale = 1.0;

    Ok(RenderedPdfPage {
        page_index,
        page_count: pages.len(),
        render_dpi: effective_dpi,
        internal_scale,
        image,
        canvas,
    })
}

#[cfg(test)]
mod tests {
    use super::is_cjk_font_name;

    #[test]
    fn cjk_font_names_and_western_lookalikes() {
        for n in ["ABCDEF+SimSun", "MicrosoftYaHei-Bold", "STSong-Light", "AdobeHeitiStd-Regular", "MS-Gothic", "KozMinPr6N-Mincho", "NotoSansCJKsc-Regular"] {
            assert!(is_cjk_font_name(n), "{n}");
        }
        for n in ["CenturyGothic", "Fahrenheit-Bold", "Bookman-Light", "Helvetica", "TimesNewRomanPSMT", "Mingus"] {
            assert!(!is_cjk_font_name(n), "{n}");
        }
    }
}
