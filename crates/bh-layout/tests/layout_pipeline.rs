//! 排版引擎端到端独立测试（文本框、表格批导与坐标系输出）。

use bh_config::model::{AxesData, FontsSetData};
use bh_config::template::Element;
use bh_config::DefaultConfig;
use bh_gcode::{generate, Dialect, GenSettings, Options};
use bh_gfont::{write_v4, FontKind, Glyph, Header, DEFAULT_MAKER};
use bh_layout::fontlib::FontLib;
use bh_layout::page::{page_paths, Canvas};
use bh_layout::rng::Rngs;
use bh_serial::{GrblPenType, GrblSettings};
use serde_json::json;

#[test]
fn layout_page_and_batch_sheet_export_end_to_end() {
    let tmp = std::env::temp_dir().join(format!("bh_layout_e2e_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();

    let glyphs: Vec<Glyph> = "笔绘工坊成绩表甲乙丙丁批导二123"
        .chars()
        .map(|ch| Glyph {
            ch: ch as u16,
            coords: vec![-25.0, -35.0, 25.0, -35.0, 0.0, -55.0, 0.0, 15.0],
            types: vec![0, 1, 0, 1],
        })
        .collect();
    let hdr = Header {
        version: 4,
        e: DEFAULT_MAKER.into(),
        kind: FontKind::Chinese2500,
        name: "合成测试体".into(),
        author: "test".into(),
        c: String::new(),
        size: 100,
        glyph_count: glyphs.len() as i32,
        n: String::new(),
        o: String::new(),
    };
    std::fs::write(tmp.join("test_font.gfont"), write_v4(&hdr, &glyphs).unwrap()).unwrap();

    let d = DefaultConfig::default();
    let axes = AxesData::defaults(&d);
    let fs = FontsSetData::defaults(&d);
    let mut fonts = FontLib::open(&tmp).unwrap();
    let canvas = Canvas::a4(axes);
    let mut rng = Rngs::with_seed(2026);

    let tpl_items: Vec<Element> = serde_json::from_value(json!([
        {
            "type": "sheet",
            "x": 15.0,
            "y": 20.0,
            "rotation": 0.0,
            "row": 2,
            "col": 2,
            "data": [["甲", "乙"], ["丙", "丁"]],
            "cellWidth": [150.0, 150.0],
            "cellHeight": [60.0, 60.0],
            "outputBorder": true,
            "pageInfo": {
                "fontPath": ["test_font.gfont"],
                "fontChance": [20],
                "lineGap": 6.0,
                "fontSize": 100.0
            }
        }
    ]))
    .unwrap();

    let paths = page_paths(&tpl_items, &mut fonts, &mut rng, &fs, &canvas, &d).unwrap();
    assert!(!paths.is_empty());

    let gs = GenSettings {
        feed_rate: 1500,
        jog_speed: 3000,
        tool_on_delay: 0.0,
        tool_off_delay: 0.0,
        rotate: 0.0,
        offset_x: 0.0,
        offset_y: 0.0,
        start_gcode: String::new(),
        end_gcode: String::new(),
        tip: None,
    };
    let dialect = Dialect::Grbl(GrblSettings { pen_type: GrblPenType::Servo, laser_s: 1000, ..Default::default() });
    let orig_data = vec![
        vec![Some("甲".into()), Some("乙".into())],
        vec![Some("丙".into()), Some("丁".into())],
    ];
    let sheet2 = vec![
        vec![Some("批导二".into()), Some("乙".into())],
        vec![Some("丙".into()), Some("丁".into())],
    ];
    let mismatch = vec![vec![Some("列数不对".into())]];

    let res = bh_layout::sheet::batch_export_sheets(
        &tpl_items,
        0,
        &[orig_data, mismatch, sheet2],
        &mut fonts,
        &mut rng,
        &fs,
        &canvas,
        &d,
        Options { near_dst: 0.3, sort: false },
        &gs,
        &dialect,
        "成绩表",
    )
    .unwrap();

    assert_eq!(res.skipped_mismatch, 1);
    assert_eq!(res.items.len(), 2);
    assert_eq!(res.items[0].file_name, "成绩表_1.gcode");
    assert_eq!(res.items[1].file_name, "成绩表_3.gcode");
    let direct_gc = generate(&paths, Options { near_dst: 0.3, sort: false }, &gs, &dialect);
    assert!(!direct_gc.is_empty());
    assert_ne!(res.items[0].gcode, res.items[1].gcode);

    let _ = std::fs::remove_dir_all(&tmp);
}
