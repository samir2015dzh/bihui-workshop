//! 路径来源：一页混排内容，每条路径、每行 G-code 都能查回是哪个元素、哪个字。

use std::path::PathBuf;

use bh_config::model::{AxesData, FontsSetData};
use bh_config::template::Element;
use bh_config::DefaultConfig;
use bh_gcode::{generate, generate_tagged, Dialect, GenSettings, Options, SrcKind};
use bh_layout::{page_paths, Canvas, FontLib, Rngs};
use serde_json::json;

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn every_gcode_line_knows_its_element_and_char() {
    let dir = repo().join("app/gcodeFonts");
    if !dir.is_dir() {
        eprintln!("跳过：没有 {}", dir.display());
        return;
    }
    let d = DefaultConfig::load(repo().join("config/default.properties")).unwrap();
    let mut fonts = FontLib::open(&dir).unwrap();
    let font = fonts.file_names().next().unwrap();
    let text = "天地，人";
    let cell = json!({"fontPath": [font], "lineGap": 8.0, "space": 1.0, "fontSize": 100.0});
    // 顺序故意和上下位置相反：输出按 y 排序后仍要查回原下标
    let items: Vec<Element> = serde_json::from_value(json!([
        {"type": "sheet", "name": "表", "x": 40.0, "y": 600.0, "rotation": 0.0, "pageInfo": cell, "row": 1, "col": 2,
         "cellWidth": [120.0, 120.0], "cellHeight": [60.0], "data": [["甲", "乙"]], "cellRange": [], "outputBorder": true},
        {"type": "vector", "name": "图", "x": 40.0, "y": 300.0, "rotation": 0.0, "shape": "line", "pts": [[0.0, 0.0], [20.0, 0.0]]},
        {"type": "text", "name": "字", "x": 40.0, "y": 40.0, "rotation": 0.0, "width": 600.0, "height": 80.0, "text": text, "pageInfo": cell},
    ]))
    .unwrap();
    let fs = FontsSetData::defaults(&d);
    let paths = page_paths(&items, &mut fonts, &mut Rngs::with_seed(1), &fs, &Canvas::a4(AxesData::defaults(&d)), &d).unwrap();

    let words: Vec<(u32, u32, SrcKind)> = paths.iter().filter(|p| p.src.el == 2).map(|p| (p.src.el, p.src.ch, p.src.kind)).collect();
    assert_eq!(words, [(2, 0, SrcKind::Text), (2, 1, SrcKind::Text), (2, 2, SrcKind::Punct), (2, 3, SrcKind::Text)]);
    assert!(paths.iter().any(|p| p.src.el == 1 && p.src.kind == SrcKind::Graphic));
    let cells: Vec<u32> = paths.iter().filter(|p| p.src.el == 0 && p.src.kind == SrcKind::Text).map(|p| p.src.cell).collect();
    assert_eq!(cells, [0, 1]);
    assert_eq!(paths.last().unwrap().src.kind, SrcKind::Border);

    let gs = GenSettings {
        feed_rate: 1500, jog_speed: 3000, tool_on_delay: 0.1, tool_off_delay: 0.1, rotate: 0.0, offset_x: 0.0, offset_y: 0.0,
        start_gcode: "M8;G4 P0".into(), end_gcode: "M9\nM2".into(),
        tip: None,
    };
    let opt = Options { near_dst: 0.3, sort: false };
    for dialect in [Dialect::Grbl(Default::default()), Dialect::Marlin(Default::default()), Dialect::Kat(Default::default()), Dialect::Ebb(Default::default())] {
        let (g, tags) = generate_tagged(&paths, opt, &gs, &dialect);
        assert_eq!(g, generate(&paths, opt, &gs, &dialect));
        let lines: Vec<&str> = g.lines().collect();
        assert_eq!(lines.len(), tags.len(), "{dialect:?} 行数和来源对不上");
        for (l, t) in lines.iter().zip(&tags) {
            if l.starts_with("G1 X") {
                let t = t.unwrap_or_else(|| panic!("{l} 没有来源"));
                assert!(t.src.el < 3 && t.src.kind != SrcKind::Unknown, "{l} 来源不完整：{t:?}");
            }
        }
        let used: std::collections::BTreeSet<u32> = tags.iter().flatten().map(|t| t.src.el).collect();
        assert_eq!(used.len(), 3);
    }
}

#[test]
fn flow_chart_text_is_tagged_as_text() {
    // 流程图框里的字算文字（笔锋认它），标点算标点，框线和连线是图形；同一个字的笔画编号相同
    let dir = repo().join("app/gcodeFonts");
    if !dir.is_dir() {
        eprintln!("跳过：没有 {}", dir.display());
        return;
    }
    let d = DefaultConfig::load(repo().join("config/default.properties")).unwrap();
    let mut fonts = FontLib::open(&dir).unwrap();
    let font = fonts.file_names().next().unwrap().to_string();
    let diagram = json!({"fonts": [font], "nodes": [
        {"id": "a", "x": 10, "y": 10, "w": 40, "h": 14, "text": "开始。"},
        {"id": "b", "x": 10, "y": 50, "w": 40, "h": 14, "text": "结束"}
    ], "links": [{"from": "a", "to": "b", "label": "是"}]})
    .to_string();
    let items: Vec<Element> = serde_json::from_value(json!([
        {"type": "flow", "name": "流程图", "x": 40.0, "y": 40.0, "rotation": 0.0, "diagram": diagram, "writeText": true},
    ]))
    .unwrap();
    let fs = FontsSetData::defaults(&d);
    let paths = page_paths(&items, &mut fonts, &mut Rngs::with_seed(1), &fs, &Canvas::a4(AxesData::defaults(&d)), &d).unwrap();
    let kinds = |k: SrcKind| paths.iter().filter(|p| p.src.kind == k).count();
    assert!(kinds(SrcKind::Graphic) >= 3, "框和连线");
    assert!(kinds(SrcKind::Punct) >= 1, "句号");
    let mut chars: Vec<u32> = paths.iter().filter(|p| p.src.kind == SrcKind::Text).map(|p| p.src.ch).collect();
    assert!(chars.len() > 5);
    chars.sort_unstable();
    chars.dedup();
    // 开、始、结、束、是 五个字
    assert_eq!(chars.len(), 5, "{chars:?}");
}

