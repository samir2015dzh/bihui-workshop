//! 取图窗口的后台：文件、剪贴板、截屏、摄像头取到的图，转方向、裁剪、拉正纸张。都只在内存里，不存盘。

pub use bh_capture::{cameras, clipboard_image, screen, Camera, Frame, BUSY, DENIED, NO_CAMERA};
use bh_image::rectify::{find_paper, gray_of, try_flatten};
pub use bh_image::rectify::{Paper, SIZES};

/// 读图片文件。
pub fn load_file(path: &str) -> Result<Frame, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("读取图片失败：{e}"))?;
    // 手机竖着拍的照片像素是横的，靠 EXIF 记方向：按方向转正，不然打开就是躺着的
    let img = bh_image::decode_upright(&bytes)
        .map_err(|e| format!("这个文件不是能识别的图片：{e}"))?
        .to_rgba8();
    Ok(Frame {
        w: img.width(),
        h: img.height(),
        rgba: img.into_raw(),
    })
}

/// 顺时针转 90° 的 `q` 倍。
pub fn rotate(f: &Frame, q: u32) -> Frame {
    let img = image::RgbaImage::from_raw(f.w, f.h, f.rgba.clone()).unwrap_or_default();
    let img = match q % 4 {
        1 => image::imageops::rotate90(&img),
        2 => image::imageops::rotate180(&img),
        3 => image::imageops::rotate270(&img),
        _ => img,
    };
    Frame {
        w: img.width(),
        h: img.height(),
        rgba: img.into_raw(),
    }
}

/// 裁剪，`r` 是像素 `[x0, y0, x1, y1]`。
pub fn crop(f: &Frame, r: [u32; 4]) -> Frame {
    // 空图（或像素不够数的坏图）没东西可裁：原样还回去，不 panic
    if f.w == 0 || f.h == 0 || f.rgba.len() < (f.w * f.h * 4) as usize {
        return f.clone();
    }
    let (x0, y0) = (
        r[0].min(f.w.saturating_sub(1)),
        r[1].min(f.h.saturating_sub(1)),
    );
    let (x1, y1) = (r[2].clamp(x0 + 1, f.w), r[3].clamp(y0 + 1, f.h));
    let (w, h) = (x1 - x0, y1 - y0);
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in y0..y1 {
        let s = ((y * f.w + x0) * 4) as usize;
        rgba.extend_from_slice(&f.rgba[s..s + (w * 4) as usize]);
    }
    Frame { w, h, rgba }
}

/// 长边超过 `max` 就缩小，没超过原样返回。
pub fn limit(f: Frame, max: u32) -> Frame {
    if f.w.max(f.h) <= max {
        return f;
    }
    preview(&f, max)
}

/// 缩小到长边不超过 `max`（显示用）。
pub fn preview(f: &Frame, max: u32) -> Frame {
    if f.w.max(f.h) <= max {
        return f.clone();
    }
    let Some(img) = image::ImageBuffer::<image::Rgba<u8>, &[u8]>::from_raw(f.w, f.h, &f.rgba[..]) else { return f.clone() };
    let k = max as f32 / f.w.max(f.h) as f32;
    let img = image::imageops::resize(
        &img,
        ((f.w as f32 * k) as u32).max(1),
        ((f.h as f32 * k) as u32).max(1),
        image::imageops::FilterType::Triangle,
    );
    Frame {
        w: img.width(),
        h: img.height(),
        rgba: img.into_raw(),
    }
}

/// 自动找纸；找不到就给一个往里缩一圈的框，让人自己拖。
pub fn paper_of(f: &Frame) -> (Paper, bool) {
    match find_paper(&gray_of(&f.rgba), f.w as usize, f.h as usize) {
        Some(p) => (p, true),
        None => {
            let (w, h) = (f.w as f32, f.h as f32);
            (
                Paper {
                    corners: [
                        [w * 0.1, h * 0.1],
                        [w * 0.9, h * 0.1],
                        [w * 0.9, h * 0.9],
                        [w * 0.1, h * 0.9],
                    ],
                    k1: 0.0,
                },
                false,
            )
        }
    }
}

/// 拉正，返回图和纸张宽度（毫米）。四个角拖成交叉或凹进去的形状时返回提示。
pub fn straighten(f: &Frame, p: &Paper, short_mm: f32, long_mm: f32) -> Result<(Frame, f32), String> {
    let r = try_flatten(
        &f.rgba,
        f.w as usize,
        f.h as usize,
        p,
        short_mm,
        long_mm,
        3000,
    )?;
    Ok((
        Frame {
            w: r.w,
            h: r.h,
            rgba: r.rgba,
        },
        r.size_mm[0],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotate_crop_preview_and_paper() {
        let f = bh_capture::fake_frame(400, 300, 0);
        let r = rotate(&f, 1);
        assert_eq!((r.w, r.h), (300, 400));
        assert_eq!(rotate(&rotate(&r, 2), 1).rgba, f.rgba);
        let c = crop(&f, [10, 20, 110, 70]);
        assert_eq!((c.w, c.h, c.rgba.len()), (100, 50, 100 * 50 * 4));
        assert_eq!(
            &c.rgba[..4],
            &f.rgba[((20 * 400 + 10) * 4) as usize..((20 * 400 + 10) * 4 + 4) as usize]
        );
        assert_eq!(preview(&f, 200).w, 200);
        // 假画面里有一张斜放的白纸
        let (p, found) = paper_of(&f);
        assert!(found, "{p:?}");
        let (flat, w) = straighten(&f, &p, 210.0, 297.0).unwrap();
        // 假画面里的纸横着放
        assert_eq!(w, 297.0);
        assert!(flat.w > flat.h);
    }
}
