//! 本地 HTTP 接口独立集成测试（不依赖外部字库或对照目录）。

use bh_api::{Doc, Engine};
use bh_config::model::{AxesData, FontsSetData};
use bh_config::DefaultConfig;
use bh_gfont::{write_v4, FontKind, Glyph, Header, DEFAULT_MAKER};
use bh_layout::fontlib::FontLib;
use bh_layout::page::Canvas;
use bh_layout::rng::Rngs;

#[test]
fn open_endpoint_supports_template_raster_hook_and_errors() {
    let mut doc = Doc::default();
    assert_eq!(doc.handle("PUT", "/open", "").status, 405);
    assert_eq!(doc.handle("GET", "/open", "").status, 400);
    assert_eq!(doc.handle("GET", "/open?path=__nonexistent_bh_open_test__.json", "").status, 404);

    let tmp = std::env::temp_dir().join(format!("bh_api_open_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();

    let tpl_path = tmp.join("sample_tpl.json");
    std::fs::write(
        &tpl_path,
        serde_json::json!({
            "items": [{
                "type": "vector",
                "name": "外框",
                "x": 10.0,
                "y": 15.0,
                "rotation": 0.0,
                "shape": "rect",
                "closed": true,
                "lineWidth": 0.4,
                "width": 50.0,
                "height": 30.0,
                "pts": [[0.0, 0.0], [50.0, 0.0], [50.0, 30.0], [0.0, 30.0]]
            }]
        })
        .to_string(),
    )
    .unwrap();

    let r_tpl = doc.handle(
        "POST",
        "/open",
        &serde_json::json!({ "path": tpl_path.display().to_string(), "process": true }).to_string(),
    );
    assert_eq!(r_tpl.status, 200, "{}", r_tpl.body);
    assert_eq!(doc.template.items.len(), 1);

    let png_path = tmp.join("bg.png");
    let img = image::GrayImage::from_pixel(16, 16, image::Luma([240u8]));
    img.save(&png_path).unwrap();
    let r_bg = doc.handle(
        "POST",
        "/open",
        &serde_json::json!({ "path": png_path.display().to_string() }).to_string(),
    );
    assert_eq!(r_bg.status, 200, "{}", r_bg.body);
    assert!(doc.template.bg_image.as_deref().is_some_and(|s| !s.is_empty()));

    let captured = std::sync::Arc::new(std::sync::Mutex::new(None));
    let cap_clone = std::sync::Arc::clone(&captured);
    doc.set_open_handler(Box::new(move |_doc, req: &bh_api::OpenRequest| {
        *cap_clone.lock().unwrap() = Some((req.path.clone(), req.process, req.active_tab));
        Ok(())
    }));
    assert_eq!(doc.handle("POST", "/tab?i=1", "").status, 200);
    let r_hook = doc.handle(
        "POST",
        "/open",
        &serde_json::json!({ "path": tpl_path.display().to_string(), "process": 1 }).to_string(),
    );
    assert_eq!(r_hook.status, 200);
    let got = captured.lock().unwrap().clone().expect("hook invoked");
    assert_eq!(got.0, tpl_path.display().to_string());
    assert!(got.1);
    assert_eq!(got.2, 1);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn new_text_preserves_multi_font_chance_including_zero_fallback() {
    let tmp = std::env::temp_dir().join(format!("bh_api_fonts_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let glyphs: Vec<Glyph> = "多字体权重兜底测试"
        .chars()
        .map(|ch| Glyph {
            ch: ch as u16,
            coords: vec![-25.0, -35.0, 25.0, -35.0, 0.0, -55.0, 0.0, 15.0],
            types: vec![0, 1, 0, 1],
        })
        .collect();
    for (file, disp) in [("f1.gfont", "主字体"), ("f2.gfont", "兜底字体")] {
        let hdr = Header {
            version: 4,
            e: DEFAULT_MAKER.into(),
            kind: FontKind::Chinese2500,
            name: disp.into(),
            author: "test".into(),
            c: String::new(),
            size: 100,
            glyph_count: glyphs.len() as i32,
            n: String::new(),
            o: String::new(),
        };
        std::fs::write(tmp.join(file), write_v4(&hdr, &glyphs).unwrap()).unwrap();
    }

    let d = DefaultConfig::default();
    let fonts = FontLib::open(&tmp).unwrap();
    let names: Vec<String> = fonts.file_names().collect();
    assert_eq!(names.len(), 2);
    let engine = Engine {
        fonts,
        rng: Rngs::with_seed(42),
        fs: FontsSetData::defaults(&d),
        d: d.clone(),
        canvas: Canvas::a4(AxesData::defaults(&d)),
    };
    let mut doc = Doc::with_engine(engine);
    let r = doc.handle(
        "POST",
        "/boxes",
        &serde_json::json!({
            "text": "多字体权重兜底测试",
            "font": names,
            "chance": [25, 0]
        })
        .to_string(),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let els = doc.handle("GET", "/elements", "").body;
    assert_eq!(els[0]["pageInfo"]["fontChance"], serde_json::json!([25, 0]));
    let _ = std::fs::remove_dir_all(&tmp);
}
