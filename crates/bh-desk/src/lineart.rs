//! 图片转线稿窗口的后台：读图、出线稿、估用时、放到画布、存取预设。

use crate::{common, excel_upsert_vector, tempo, ExcelCanvasSnapshot, SharedState};
use bh_gcode::Path as GcodePath;
pub use bh_image::lineart::{preset, LineArtOpts, Source, Stats, PRESETS};
use bh_image::lineart::{Job, Memo, Sketch};
use bh_image::RasterCanvas;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// 原图最长边：细节框按这个分辨率处理。
const FULL: u32 = 3000;
/// 窗口里显示原图用的小图最长边。
const THUMB: u32 = 900;

/// 一张已经读进来的图。
pub struct Picture {
    pub canvas: RasterCanvas,
    /// 彩色原图，线稿模型用。
    rgb: image::RgbImage,
    /// 线稿模型画过的稿子，按范围（万分之一）记着：拖滑块重出线稿不用再跑模型。
    drawn: Mutex<HashMap<[u32; 4], Arc<Sketch>>>,
    /// 描线的中间结果：加个细节框、拖拖滑块不用从头算。
    memo: Memo,
    /// 显示用的彩色小图（RGBA）。
    pub thumb: Vec<u8>,
    pub thumb_w: u32,
    pub thumb_h: u32,
    pub name: String,
}

impl Picture {
    pub fn from_bytes(bytes: &[u8], name: &str) -> Result<Picture, String> {
        Ok(Picture::from_image(bh_image::decode_upright(bytes).map_err(|e| format!("读图片失败：{e}"))?, name))
    }

    /// 从 RGBA 像素来（粘贴、截图、摄像头）。
    pub fn from_rgba(rgba: Vec<u8>, w: u32, h: u32, name: &str) -> Result<Picture, String> {
        let img = image::RgbaImage::from_raw(w, h, rgba).filter(|_| w > 0 && h > 0).ok_or("图片数据不完整")?;
        Ok(Picture::from_image(image::DynamicImage::ImageRgba8(img), name))
    }

    fn from_image(img: image::DynamicImage, name: &str) -> Picture {
        // thumbnail 会把小图放大，小图原样用
        let t = if img.width().max(img.height()) > THUMB {
            img.thumbnail(THUMB, THUMB).to_rgba8()
        } else {
            img.to_rgba8()
        };
        let (rgb, scale) = bh_image::fit_rgb(img, FULL);
        Picture {
            canvas: bh_image::gray_canvas(&rgb, scale),
            rgb,
            drawn: Mutex::default(),
            memo: Memo::default(),
            thumb_w: t.width(),
            thumb_h: t.height(),
            thumb: t.into_raw(),
            name: name.to_string(),
        }
    }

    /// 让线稿模型画图上的一块（归一到 0..1 的左上右下）。
    fn sketch(&self, dir: &std::path::Path, b: [f32; 4]) -> Result<Arc<Sketch>, String> {
        let key = b.map(|v| (v * 10000.0).round() as u32);
        if let Some(s) = self.drawn.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return Ok(s.clone());
        }
        let (w, h) = (self.rgb.width() as f32, self.rgb.height() as f32);
        let (x, y) = ((b[0] * w).round() as u32, (b[1] * h).round() as u32);
        let (cw, ch) = (((b[2] - b[0]) * w).round().max(1.0), ((b[3] - b[1]) * h).round().max(1.0));
        let part = image::imageops::crop_imm(&self.rgb, x, y, cw as u32, ch as u32).to_image();
        // 小图放得太大，压缩的毛边也会被当成线；太大的图跑得慢，细节也不会更多
        let long = cw.max(ch);
        let k = (long * 2.0).clamp(640.0, 1024.0) / long;
        let four = |v: f32| ((v * k / 4.0).round() as u32 * 4).max(16);
        let part = image::imageops::resize(&part, four(cw), four(ch), image::imageops::FilterType::Lanczos3);
        let (pw, ph) = (part.width() as usize, part.height() as usize);
        let s = Arc::new(Sketch { gray: bh_ocr::local::sketch(dir, &part, pw, ph)?, w: pw, h: ph });
        let mut g = self.drawn.lock().unwrap_or_else(|e| e.into_inner());
        if g.len() > 40 {
            // 整图那份每次都要用，留着
            g.retain(|k, _| *k == [0, 0, 10000, 10000]);
        }
        g.insert(key, s.clone());
        Ok(s)
    }
}

/// 模型放在哪儿；用不了时返回原因，和是不是下载一份就行。
fn model_dir(state: &SharedState) -> Result<PathBuf, (String, bool)> {
    let d = PathBuf::from(crate::ocr::settings(state).local_dir.trim());
    if !bh_ocr::local::have(&d, &bh_ocr::local::LINEART) {
        return Err(("没装线稿模型".into(), true));
    }
    if bh_ocr::local::runtime_dll(&d).is_none() {
        return Err((format!("线稿模型装了，但{NO_DLL}"), false));
    }
    Ok(d)
}

const NO_DLL: &str = "程序旁边缺推理库 onnxruntime.dll，重新解压一遍程序包试试";

/// 关掉窗口后把线稿模型从内存里放掉（别在界面线程里调：可能要等正在跑的那次推理）。
pub fn unload_model(state: &SharedState) {
    bh_ocr::local::unload(&PathBuf::from(crate::ocr::settings(state).local_dir.trim()), &bh_ocr::local::LINEART);
}

/// 线稿模型装好了没有。
pub fn has_model(state: &SharedState) -> bool {
    model_dir(state).is_ok()
}

/// 下载线稿模型（约 9 MB，别在界面线程里调）。
pub fn get_model(state: &SharedState) -> Result<(), String> {
    crate::ocr::download_pack(state, bh_ocr::local::LINEART.id, &mut |_, _, _| true)?;
    model_dir(state).map(|_| ()).map_err(|e| if e.1 { e.0 } else { format!("模型下好了，但{NO_DLL}") })
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LineArtResp {
    /// 毫米，左上角为原点。
    pub polys: Vec<Vec<[f32; 2]>>,
    pub size_mm: [f32; 2],
    pub stats: Stats,
    /// 按当前机器速度估的用时。
    pub est_seconds: i64,
    pub draw_m: f64,
    /// 照片、铅笔画没用上线稿模型的原因；用上了、或者用不着时为空。
    pub no_model: String,
    /// 是因为没装，下载一份就行；装了但跑不起来的，再下载也没用。
    pub need_model: bool,
}

/// 出线稿。`details` 是细节框，按图的宽高归一到 0..1。`stop` 返回真就半路停下，返回 `None`。
pub fn run(
    state: &SharedState,
    pic: &Picture,
    opts: &LineArtOpts,
    details: &[[f32; 4]],
    stop: &dyn Fn() -> bool,
) -> Result<Option<LineArtResp>, String> {
    let (dir, why, need_model) = match (opts.source != Source::Lines).then(|| model_dir(state)) {
        None => (None, String::new(), false),
        Some(Ok(d)) => (Some(d), String::new(), false),
        Some(Err((e, need))) => (None, e, need),
    };
    let failed = std::cell::RefCell::new(why);
    let draw = |b| {
        let dir = dir.as_deref()?;
        // 前面一块已经跑不起来了，别每个细节框再试一遍；叫停了也别再去跑模型
        if stop() || !failed.borrow().is_empty() {
            return None;
        }
        pic.sketch(dir, b).map_err(|e| *failed.borrow_mut() = explain(dir, e)).ok()
    };
    let Some(r) = bh_image::lineart::convert_job(&pic.canvas, opts, details, &Job { draw: &draw, stop, memo: &pic.memo }) else {
        return Ok(None);
    };
    let paths: Vec<GcodePath> = r
        .polys
        .iter()
        .map(|l| {
            let mut p = GcodePath::new();
            p.move_to(l[0][0], l[0][1]);
            for q in &l[1..] {
                p.line_to(q[0], q[1]);
            }
            p
        })
        .collect();
    let st = {
        let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
        tempo::stats(&paths, &inner.profile)
    };
    Ok(Some(LineArtResp {
        polys: r.polys,
        size_mm: r.size_mm,
        stats: r.stats,
        est_seconds: st.est_seconds,
        draw_m: st.draw_length_mm / 1000.0,
        no_model: failed.into_inner(),
        need_model,
    }))
}

/// 模型装了但跑不起来：文件坏了的说清楚怎么换一份，不然怎么点都是同一个错。
fn explain(dir: &std::path::Path, e: String) -> String {
    let m = &bh_ocr::local::LINEART;
    if bh_ocr::local::intact(dir, m) {
        format!("线稿模型出错（{e}）")
    } else {
        format!("线稿模型文件坏了（{e}）。删掉 {} 再点「重新生成」，就会出现下载按钮", dir.join(m.files[0].path).display())
    }
}

/// 放到画布页：成品放得下就按原大小、原位置（拉正过的纸正好对上画布的纸），放不下就缩到纸的九成，居中。
pub fn place(
    state: &SharedState,
    r: &LineArtResp,
    name: &str,
) -> Result<ExcelCanvasSnapshot, String> {
    if r.polys.is_empty() {
        return Err("没有线条可放".into());
    }
    let (pw, ph) = {
        let doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        match &doc.engine {
            Some(eng) => {
                let (w, h) = if eng.canvas.landscape {
                    (eng.canvas.height_cm, eng.canvas.width_cm)
                } else {
                    (eng.canvas.width_cm, eng.canvas.height_cm)
                };
                ((w * 10.0).max(20.0), (h * 10.0).max(20.0))
            }
            None => (210.0, 297.0),
        }
    };
    let [w, h] = r.size_mm;
    let k = if w <= pw + 0.5 && h <= ph + 0.5 {
        1.0
    } else {
        (pw * 0.9 / w.max(0.1)).min(ph * 0.9 / h.max(0.1))
    };
    let b = r.polys.iter().flatten().fold([f32::MAX, f32::MAX], |b, p| {
        [b[0].min(p[0]), b[1].min(p[1])]
    });
    // 元素左上角放在线条的左上角，线条在成品里的位置不变
    let (x, y) = (
        ((pw - w * k) / 2.0).max(0.0) + b[0] * k,
        ((ph - h * k) / 2.0).max(0.0) + b[1] * k,
    );
    let polys = r
        .polys
        .iter()
        .map(|l| {
            l.iter()
                .map(|p| [((p[0] - b[0]) * k) as f64, ((p[1] - b[1]) * k) as f64])
                .collect()
        })
        .collect();
    let name = if name.is_empty() {
        "线稿".to_string()
    } else {
        format!("{name} 线稿")
    };
    excel_upsert_vector(
        state,
        None,
        name,
        "svg".into(),
        false,
        0.4,
        Vec::new(),
        polys,
        x,
        y,
        0.0,
    )
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    presets: Vec<(String, LineArtOpts)>,
    #[serde(default)]
    last: Option<LineArtOpts>,
}

fn saved(state: &SharedState) -> Result<Saved, String> {
    let v = common::get(state, common::LINEART)?;
    Ok(v.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default())
}

fn put(state: &SharedState, s: &Saved) -> Result<(), String> {
    common::put(state, common::LINEART, serde_json::to_value(s).map_err(|e| e.to_string())?)
}

/// 内置预设加上自己存的，名称和参数。
pub fn presets(state: &SharedState) -> Vec<(String, LineArtOpts)> {
    let mut v: Vec<(String, LineArtOpts)> = PRESETS
        .iter()
        .enumerate()
        .map(|(i, p)| (p.0.to_string(), preset(i)))
        .collect();
    v.extend(saved(state).unwrap_or_default().presets);
    v
}

/// 存成自己的预设；和内置预设同名的不让存，和自己的同名就覆盖。
pub fn save_preset(state: &SharedState, name: &str, opts: &LineArtOpts) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("给预设起个名字".into());
    }
    if PRESETS.iter().any(|p| p.0 == name) {
        return Err("这是内置预设的名字，换一个".into());
    }
    let mut s = saved(state)?;
    match s.presets.iter_mut().find(|p| p.0 == name) {
        Some(p) => p.1 = opts.clone(),
        None => s.presets.push((name.to_string(), opts.clone())),
    }
    put(state, &s)
}

pub fn delete_preset(state: &SharedState, name: &str) -> Result<(), String> {
    let mut s = saved(state)?;
    s.presets.retain(|p| p.0 != name);
    put(state, &s)
}

/// 上次用的参数，下次打开接着用。
pub fn last(state: &SharedState) -> Option<LineArtOpts> {
    saved(state).ok()?.last
}

pub fn remember(state: &SharedState, opts: &LineArtOpts) -> Result<(), String> {
    let mut s = saved(state)?;
    s.last = Some(opts.clone());
    put(state, &s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::kit;
    use bh_config::model::MachineType;

    fn png(w: u32, h: u32, f: impl Fn(u32, u32) -> u8) -> Vec<u8> {
        let img = image::GrayImage::from_fn(w, h, |x, y| image::Luma([f(x, y)]));
        let mut out = Vec::new();
        image::DynamicImage::ImageLuma8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn convert_estimate_and_place_centered() {
        let k = kit("lineart_place", MachineType::Grbl);
        let pic = Picture::from_bytes(
            &png(300, 200, |x, y| {
                if y.abs_diff(100) <= 2 && (50..250).contains(&x)
                    || x.abs_diff(150) <= 2 && (40..160).contains(&y)
                {
                    0
                } else {
                    240
                }
            }),
            "十字",
        )
        .unwrap();
        assert_eq!((pic.thumb_w, pic.thumb_h), (300, 200));
        let o = LineArtOpts {
            width_mm: 60.0,
            ..preset(1)
        };
        let r = run(&k.state, &pic, &o, &[], &|| false).unwrap().unwrap();
        assert!(r.stats.paths >= 1 && r.stats.paths <= 3, "{:?}", r.stats);
        assert!(r.est_seconds > 0 && r.draw_m > 0.05);
        assert!((r.size_mm[0] - 60.0).abs() < 0.01 && (r.size_mm[1] - 40.0).abs() < 0.01);
        let s = place(&k.state, &r, &pic.name).unwrap();
        let v = s.elements.last().unwrap();
        let b = v.polylines_mm.iter().flatten().fold(
            [f32::MAX, f32::MAX, f32::MIN, f32::MIN],
            |b, p| {
                [
                    b[0].min(p[0]),
                    b[1].min(p[1]),
                    b[2].max(p[0]),
                    b[3].max(p[1]),
                ]
            },
        );
        let (cx, cy) = ((b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0);
        assert!(
            (cx - s.page_width_mm / 2.0).abs() < 3.0 && (cy - s.page_height_mm / 2.0).abs() < 3.0,
            "{b:?} {}x{}",
            s.page_width_mm,
            s.page_height_mm
        );
    }

    #[test]
    fn straightened_page_lands_at_true_size_and_place() {
        let k = kit("lineart_a4", MachineType::Grbl);
        let r = LineArtResp {
            polys: vec![vec![[50.0, 100.0], [150.0, 100.0], [150.0, 160.0]]],
            size_mm: [210.0, 297.0],
            ..Default::default()
        };
        let s = place(&k.state, &r, "").unwrap();
        let v = s.elements.last().unwrap();
        let b = v.polylines_mm.iter().flatten().fold(
            [f32::MAX, f32::MAX, f32::MIN, f32::MIN],
            |b, p| {
                [
                    b[0].min(p[0]),
                    b[1].min(p[1]),
                    b[2].max(p[0]),
                    b[3].max(p[1]),
                ]
            },
        );
        let (ox, oy) = (
            (s.page_width_mm - 210.0).max(0.0) / 2.0,
            (s.page_height_mm - 297.0).max(0.0) / 2.0,
        );
        let want = [ox + 50.0, oy + 100.0, ox + 150.0, oy + 160.0];
        for (a, b) in b.iter().zip(want) {
            assert!(
                (a - b).abs() < 0.3,
                "{b:?} 应为 {want:?}，纸 {}×{}",
                s.page_width_mm,
                s.page_height_mm
            );
        }
    }

    /// 模型文件大小对、内容坏了：说清楚怎么换，不叫人再下载（下载时看大小对得上，会直接跳过）。
    #[test]
    fn broken_model_says_how_to_replace_it() {
        let k = kit("lineart_broken", MachineType::Grbl);
        let m = &bh_ocr::local::LINEART.files[0];
        let f = k.dir.join(m.path);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(&f, vec![0; m.size as usize]).unwrap();
        assert!(bh_ocr::local::have(&k.dir, &bh_ocr::local::LINEART));
        let t = explain(&k.dir, "解析失败".into());
        assert!(t.contains("坏了") && t.contains("anime.onnx") && t.contains("解析失败"), "{t}");
    }

    #[test]
    fn presets_save_overwrite_and_refuse_builtin_names() {
        let k = kit("lineart_presets", MachineType::Grbl);
        assert_eq!(presets(&k.state).len(), PRESETS.len());
        let mine = LineArtOpts {
            edge: 70,
            ..preset(0)
        };
        save_preset(&k.state, "我的讲义", &mine).unwrap();
        save_preset(
            &k.state,
            "我的讲义",
            &LineArtOpts {
                edge: 71,
                ..mine.clone()
            },
        )
        .unwrap();
        assert!(save_preset(&k.state, "照片", &mine).is_err());
        assert!(save_preset(&k.state, " ", &mine).is_err());
        let all = presets(&k.state);
        assert_eq!(all.len(), PRESETS.len() + 1);
        assert_eq!(all.last().unwrap().1.edge, 71);
        remember(&k.state, &mine).unwrap();
        assert_eq!(last(&k.state).unwrap().edge, 70);
        delete_preset(&k.state, "我的讲义").unwrap();
        assert_eq!(presets(&k.state).len(), PRESETS.len());
    }
}
