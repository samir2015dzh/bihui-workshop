//! SVG、CAD 图纸页签：打开、改参数、出图。

use super::*;
use crate::kept::{stamp, Kept, Stamp};

/// 解析好的一份：没简化、没缩放的毫米路径（SVG 是像素），外加要提醒的话。
pub struct Opened {
    paths: Vec<bh_svg::Path>,
    notes: Vec<String>,
}

/// 哪份文件、按什么编码和分辨率读的。简化、缩放、旋转、坐标轴都是后面的事，不在里面。
#[derive(PartialEq)]
pub struct Key {
    file: Stamp,
    dxf: bool,
    encoding: String,
    dpi: i32,
}

/// 最近打开的那份图。
pub type Cache = Kept<Key, Opened>;

fn open_vector(state: &SharedState, dxf: bool, path: &str, encoding: &str, dpi: i32, fonts: &TtfFonts) -> Result<Arc<Opened>, String> {
    let file = stamp(path).map_err(|e| format!("读取矢量文件失败：{e}"))?;
    state.vector.get(Key { file, dxf, encoding: encoding.into(), dpi }, || {
        let bytes = std::fs::read(path).map_err(|e| format!("读取矢量文件失败：{e}"))?;
        if dxf {
            read_dxf(&bytes, encoding, dpi, fonts)
        } else {
            // 默认 Auto 与 GBK 均做 UTF-8 合法性检测并自动回退 GBK，防止 GBK 编码 SVG 中文 `<text>` 变乱码
            let bytes = if encoding == "UTF-8" { bytes } else { encoding_rs_gbk_fallback(&bytes) };
            let paths = bh_svg::svg_pixel_paths(&String::from_utf8_lossy(&bytes), dpi, 0.0, fonts).map_err(|e| e.to_string())?;
            Ok(Opened { paths, notes: Vec::new() })
        }
    })
}

fn read_dxf(bytes: &[u8], encoding: &str, dpi: i32, fonts: &TtfFonts) -> Result<Opened, String> {
    let enc = match encoding {
        "UTF-8" => DxfEncoding::Utf8,
        "GBK" => DxfEncoding::Gbk,
        _ => DxfEncoding::Auto,
    };
    let d = bh_dxf::open(bytes, enc, dpi, fonts).map_err(|e| e.to_string())?;
    let mut notes = Vec::new();
    if !d.skipped.is_empty() {
        notes.push(format!("图纸里的{}画不出来，已跳过", d.skipped.join("、")));
    }
    if d.hidden_layers {
        notes.push("关掉、冻结、不打印的图层和隐藏的图形没有画".into());
    }
    if d.too_many {
        notes.push("图形太多，只画了前面一部分".into());
    }
    Ok(Opened { paths: d.paths, notes })
}

/// 这份图纸里有哪些东西程序不会画（填充图案、图片……），打开时提示。和出图用的是同一次解析。
pub fn dxf_skipped(state: &SharedState, path: &str, encoding: &str) -> Result<Vec<String>, String> {
    Ok(parse(state, true, path, encoding)?.notes.clone())
}

/// 换文件之前先试着读一遍：坏的就报错，页签上原来那张不动。读好的那份留着，接着出图不用再读。
pub fn check_vector(state: &SharedState, dxf: bool, path: &str, encoding: &str) -> Result<(), String> {
    parse(state, dxf, path, encoding).map(|_| ())
}

fn parse(state: &SharedState, dxf: bool, path: &str, encoding: &str) -> Result<Arc<Opened>, String> {
    let (dpi, fonts) = {
        let i = state.inner.lock().map_err(|_| "状态锁异常")?;
        (i.profile.settings.dpi.max(1), i.ttf_fonts.clone())
    };
    open_vector(state, dxf, path, encoding, dpi, &fonts)
}

pub fn render_vector_file_tab(
    state: &SharedState,
    kind: String,
    path: String,
    simplify_slider: i32,
    scale: f32,
    encoding: String,
) -> Result<MultiPagePreviewResp, String> {
    let dxf = kind == "dxf";
    let mode = if dxf { 11 } else { 10 };
    // 大图纸要解析好几秒，只把要用的抄出来，不占着锁
    let (profile, fonts, angle) = {
        let i = state.inner.lock().map_err(|_| "状态锁异常")?;
        (i.profile.clone(), i.ttf_fonts.clone(), i.output_angle(mode))
    };
    let dpi = profile.settings.dpi.max(1);
    let sc = scale.clamp(0.05, 50.0);
    if let Ok(mut doc) = state.doc.lock() {
        doc.active_tab = if dxf { 9 } else { 8 };
    }

    let mut paths = open_vector(state, dxf, &path, &encoding, dpi, &fonts)?.paths.clone();
    // 图纸的路径已经是毫米，SVG 还是像素
    let k = if dxf { sc } else { SvgOpts { dpi, scale: sc, ..Default::default() }.mm_per_px() };
    bh_svg::finish_tab(&mut paths, simplify_slider.clamp(0, 100), k, true);
    rotate_raw_svg_paths_cw(&mut paths, angle);

    let screen = SvgAxes { origin: SvgOrigin::LeftUp, swap_xy: false, x_rev: false, y_rev: true };
    let preview_paths = svg_paths_to_gcode(&to_generator_paths(paths.clone(), &screen));
    let preview_stats = tempo::stats(&preview_paths, &profile);
    let raw_w = (preview_stats.bbox_mm[2] - preview_stats.bbox_mm[0]).max(0.1);
    let raw_h = (preview_stats.bbox_mm[3] - preview_stats.bbox_mm[1]).max(0.1);
    let pw = raw_w.max(20.0);
    let ph = raw_h.max(20.0);

    // EBB 使用真实未夹紧宽度 `raw_w`，避免 `<20mm` 矢量图形坐标偏移
    let machine_paths = if profile.machine.kind == Some(MachineType::Ebb) {
        screen_paths_to_ebb(&preview_paths, raw_w)
    } else {
        svg_paths_to_gcode(&to_generator_paths(paths, &axes_to_svg(&profile.axes)))
    };

    let stats = tempo::stats(&machine_paths, &profile);
    let polylines = paths_to_polylines(&preview_paths);
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    inner.last_pages_machine = vec![machine_paths];
    inner.last_pages_preview_mm = vec![polylines.clone()];
    inner.last_guide_polylines_mm.clear();
    inner.last_page_size_mm = (pw, ph);
    inner.last_transform_size_mm = (raw_w, raw_h);
    inner.last_ext_shift = (0.0, 0.0);
    inner.last_active_frontend_mode = mode;
    inner.last_sort_paths = true;
    inner.last_dot_points = None;
    inner.external_gcode = None;

    Ok(MultiPagePreviewResp {
        page_width_mm: pw,
        page_height_mm: ph,
        page_count: 1,
        pages_polylines_mm: vec![polylines],
        guide_polylines_mm: Vec::new(),
        stats,
        grid_line_infos: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::kit;

    const WAVE: &str = r#"<svg xmlns="http://www.w3.org/2000/svg"><path d="M0 0 L10 1 L20 0 L30 9 L40 0 L90 40"/><circle cx="50" cy="50" r="30"/></svg>"#;

    fn draw(s: &SharedState, p: &str, slider: i32, scale: f32) -> Vec<GcodePath> {
        render_vector_file_tab(s, "svg".into(), p.into(), slider, scale, "自动".into()).unwrap();
        s.inner.lock().unwrap().last_pages_machine[0].clone()
    }

    #[test]
    fn sliders_reuse_the_parsed_file() {
        let k = kit("vector_keep", MachineType::Grbl);
        let p = k.dir.join("a.svg").display().to_string();
        std::fs::write(&p, WAVE).unwrap();
        let fonts = TtfFonts::none();
        let open = || open_vector(&k.state, false, &p, "自动", 96, &fonts).unwrap();
        let a = draw(&k.state, &p, 0, 1.0);
        let one = open();
        // 拖过滑块、改过缩放再拖回来，和直接用那组参数打开的一模一样
        let b = draw(&k.state, &p, 40, 2.0);
        assert_eq!(draw(&k.state, &p, 0, 1.0), a);
        assert!(Arc::ptr_eq(&one, &open()), "改参数不该重新解析");
        let fresh = kit("vector_fresh", MachineType::Grbl);
        assert_eq!(draw(&fresh.state, &p, 40, 2.0), b);
        assert_ne!(a, b);
        // 文件在外面改过了就要重读
        std::fs::write(&p, WAVE.replace("r=\"30\"", "r=\"300\"")).unwrap();
        assert!(!Arc::ptr_eq(&one, &open()));
        assert_ne!(draw(&k.state, &p, 0, 1.0), a);
        std::fs::remove_file(&p).unwrap();
        assert!(render_vector_file_tab(&k.state, "svg".into(), p.clone(), 0, 1.0, "自动".into()).err().unwrap().contains("读取矢量文件失败"));
    }

    #[test]
    fn dxf_reminders_come_from_the_same_parse() {
        let k = kit("vector_dxf", MachineType::Grbl);
        let p = k.dir.join("a.dxf").display().to_string();
        let dxf = "0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nLAYER\n0\nLAYER\n2\n关\n62\n-7\n0\nENDTAB\n0\nENDSEC\n0\nSECTION\n2\nENTITIES\n\
            0\nLINE\n8\n0\n10\n0\n20\n0\n11\n50\n21\n50\n0\nLINE\n8\n关\n10\n0\n20\n0\n11\n9\n21\n5\n0\nHATCH\n8\n0\n0\nENDSEC\n0\nEOF\n";
        std::fs::write(&p, dxf.replace("\n            ", "\n")).unwrap();
        let notes = dxf_skipped(&k.state, &p, "自动").unwrap();
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes[0].contains("画不出来") && notes[1].contains("图层"));
        let held = open_vector(&k.state, true, &p, "自动", 96, &TtfFonts::none()).unwrap();
        render_vector_file_tab(&k.state, "dxf".into(), p.clone(), 0, 1.0, "自动".into()).unwrap();
        assert!(Arc::ptr_eq(&held, &open_vector(&k.state, true, &p, "自动", 96, &TtfFonts::none()).unwrap()));
    }
}
