use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;

use bh_config::model::{AxesData, FontsSetData, GridTemplate, PageInfo, WordContentFormat};
use bh_config::template::Element;
use bh_config::DefaultConfig;
use bh_gcode::{generate, Dialect, GenSettings, Options as GcodeOpts};
use bh_gfont::{write_v4, FontKind, Glyph, Header, DEFAULT_MAKER};
use bh_layout::flow::Diagram;
use bh_layout::fontlib::FontLib;
use bh_layout::grid::{layout_grid_all_with_row_offsets, prepare_grid_content};
use bh_layout::layout::Ctx;
use bh_layout::page::{page_paths, Canvas};
use bh_layout::rng::Rngs;
use bh_layout::textbox::TextBox;
use bh_layout::word::{ParagraphIndent, WordDoc, WordLineAlign};
use bh_serial::GrblSettings;
use proptest::prelude::*;
use serde_json::json;

fn fuzz_fonts_dir() -> &'static PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("bh_layout_fuzz_fonts_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let make_glyph = |ch: char| Glyph {
            ch: ch as u16,
            coords: vec![-25.0, -30.0, 25.0, -30.0, 0.0, -45.0, 0.0, 25.0],
            types: vec![0, 1, 0, 1],
        };
        let gls: Vec<Glyph> = ['一', '二', '三', '甲', '乙', 'a', 'b', '1', '2', '，', '。']
            .into_iter()
            .map(make_glyph)
            .collect();
        for (fname, disp) in [("fuzz_a.gfont", "模糊甲体"), ("fuzz_b.gfont", "模糊乙体")] {
            let hdr = Header {
                version: 4,
                e: DEFAULT_MAKER.into(),
                kind: FontKind::Chinese2500,
                name: disp.into(),
                author: "proptest".into(),
                c: String::new(),
                size: 100,
                glyph_count: gls.len() as i32,
                n: String::new(),
                o: String::new(),
            };
            std::fs::write(dir.join(fname), write_v4(&hdr, &gls).unwrap()).unwrap();
        }
        dir
    })
}

fn fuzz_config() -> ProptestConfig {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(128);
    ProptestConfig {
        cases,
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

proptest! {
    #![proptest_config(fuzz_config())]

    #[test]
    fn fuzz_flow_diagram_json_and_paths_invariants(
        raw in "[{}\\[\\]\":,0-9a-zA-Z.\\-_ \n]{0,160}",
        nodes in prop::collection::vec((
            "[a-c]",
            prop_oneof![Just("rect"), Just("round"), Just("diamond"), Just("parallelogram"), Just("stadium"), Just("circle"), Just("unknown")],
            -500.0f64..500.0,
            -500.0f64..500.0,
            -10.0f64..300.0,
            -10.0f64..200.0,
        ), 0..6),
        links in prop::collection::vec((
            "[a-c]",
            "[a-c]",
            prop_oneof![Just("N"), Just("S"), Just("E"), Just("W"), Just("X")],
            prop_oneof![Just("N"), Just("S"), Just("E"), Just("W")],
        ), 0..6),
    ) {
        let d_raw = Diagram::from_json(&raw);
        let [rw, rh] = d_raw.bounds();
        prop_assert!(rw.is_finite() && rh.is_finite());
        for poly in d_raw.to_paths() {
            for [x, y] in poly {
                prop_assert!(x.is_finite() && y.is_finite());
            }
        }

        let j_nodes: Vec<_> = nodes
            .iter()
            .map(|(id, sh, x, y, w, h)| json!({"id": id, "shape": sh, "x": x, "y": y, "w": w, "h": h, "text": "节点"}))
            .collect();
        let j_links: Vec<_> = links
            .iter()
            .map(|(f, t, fs, ts)| json!({"from": f, "to": t, "fromSide": fs, "toSide": ts}))
            .collect();
        let s = json!({"nodes": j_nodes, "links": j_links}).to_string();
        let diag = Diagram::from_json(&s);
        let [bw, bh] = diag.bounds();
        prop_assert!(bw.is_finite() && bw >= 0.0 && bh.is_finite() && bh >= 0.0);
        for poly in diag.to_paths() {
            for [x, y] in poly {
                prop_assert!(x.is_finite() && y.is_finite());
            }
        }
    }

    #[test]
    fn fuzz_textbox_sheet_and_gcode_generation_finite(
        text in "[一二三abc123$,.!?()\\n\\t $+\\-=]{0,48}",
        w_mm in 4.0f32..200.0,
        h_mm in 6.0f32..260.0,
        line_gap in 3.0f32..24.0,
        rows in prop::collection::vec(prop::collection::vec(prop::option::of("[AB12一]{0,6}"), 0..5), 0..5),
        merges in prop::collection::vec((-2i32..6, -2i32..6, -2i32..6, -2i32..6), 0..4),
    ) {
        let d = DefaultConfig::default();
        let fs = FontsSetData::defaults(&d);
        let mut fonts = FontLib::empty();
        let mut rng = Rngs::with_seed(42);
        let canvas = Canvas::a4(AxesData::defaults(&d));

        let mut pi = PageInfo::defaults(&d);
        pi.page_width = w_mm;
        pi.page_height = h_mm;
        pi.line_num = 0;
        pi.line_gap = line_gap;

        let mut items: Vec<Element> = Vec::new();
        {
            let mut ctx = Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi: 96 };
            if let Some(tb) = TextBox::create(&mut ctx, pi.clone(), &text, WordContentFormat::defaults(&d)) {
                items.push(tb.to_element("t", 10.0, 10.0, 0.0));
            }
        }

        let ncol = rows.iter().map(Vec::len).max().unwrap_or(0);
        let nrow = rows.len();
        if nrow > 0 && ncol > 0 {
            let sh = bh_layout::sheet::imported_element(
                "s",
                5.0,
                5.0,
                &rows,
                &merges,
                &vec![40.0; ncol],
                &vec![24.0; nrow],
                &pi,
            );
            items.push(sh);
        }

        if let Ok(paths) = page_paths(&items, &mut fonts, &mut rng, &fs, &canvas, &d) {
            for p in &paths {
                for &v in &p.coords {
                    prop_assert!(v.is_finite());
                }
            }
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
            let gc = generate(
                &paths,
                GcodeOpts { near_dst: 0.2, sort: true },
                &gs,
                &Dialect::Grbl(GrblSettings::default()),
            );
            prop_assert!(!gc.contains("NaN") && !gc.contains("inf"));
        }
    }

    #[test]
    fn fuzz_word_doc_edits_json_and_grid_row_offsets_invariants(
        ops in prop::collection::vec(
            (
                0u8..=6,
                0usize..=48,
                0usize..=48,
                "[一二三甲乙ab12，。 \\t\\n\\x0c]{0,12}",
                -8.0f32..16.0,
                0.2f32..3.0,
                -2i32..=4,
            ),
            1..8
        ),
        grid_text in "[一二三甲乙ab12，。？！《》“”\\n ]{0,40}",
        custom_offsets in prop::collection::vec((0i32..8, -3i32..25), 0..5),
        raw_word_json in "[{}\\[\\]\":,0-9a-zA-Z.\\-_ \\n]{0,120}",
    ) {
        let d = DefaultConfig::default();
        let fs = FontsSetData::defaults(&d);
        let mut fonts = FontLib::open(fuzz_fonts_dir()).expect("open fuzz fonts");
        let names: Vec<String> = fonts.file_names().collect();
        let mut rng = Rngs::with_seed(20261201);
        let canvas = Canvas::a4(AxesData::defaults(&d));

        let mut pi = PageInfo::default_word_papers(&d).into_iter().next().unwrap();
        pi.font_path = Some(names.clone());
        pi.font_chance = Some(vec![20; names.len()]);

        let mut doc = {
            let mut ctx = Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi: 96 };
            let _ = WordDoc::from_word_json(&mut ctx, &raw_word_json, &d);
            WordDoc::new(&mut ctx, pi)
        };

        for (kind, a, b, txt, sp_mm, sz_ratio, extra_i) in &ops {
            let lo = (*a).min(*b);
            let hi = (*a).max(*b);
            let mut ctx = Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi: 96 };
            match kind {
                0 => doc.insert_text(&mut ctx, *a, txt, *sp_mm, *sz_ratio, None),
                1 => {
                    let mut fmt = WordContentFormat::defaults(&d);
                    fmt.auto_gp = extra_i % 2 == 0;
                    fmt.gp_num = (*extra_i).clamp(0, 5);
                    let _ = doc.insert_formatted_text(&mut ctx, *a, txt, &fmt, *sp_mm, *sz_ratio);
                }
                2 => doc.delete_range(&mut ctx, lo, hi),
                3 => {
                    let fname = &names[(*a) % names.len()];
                    let _ = doc.set_range_font(&mut ctx, lo, hi, fname);
                }
                4 => {
                    let _ = doc.set_range_char_space(&mut ctx, lo, hi, *sp_mm);
                    let _ = doc.set_range_text_size(&mut ctx, lo, hi, *sz_ratio);
                }
                5 => {
                    let align = match extra_i.rem_euclid(4) {
                        0 => WordLineAlign::Left,
                        1 => WordLineAlign::Center,
                        2 => WordLineAlign::Right,
                        _ => WordLineAlign::Disperse,
                    };
                    doc.set_selection_line_align(&mut ctx, lo, hi, *a, align);
                }
                _ => {
                    doc.set_selection_paragraphs_indent(
                        &mut ctx,
                        lo,
                        hi,
                        *a,
                        ParagraphIndent {
                            spe_type: *extra_i,
                            spe_value: *sp_mm,
                            left_value: sp_mm.max(0.0),
                            right_value: 2.0,
                        },
                    );
                }
            }
        }

        // 验证段落覆盖不重不漏且严格递增
        let flat_para_indices: Vec<usize> = doc.paragraphs.iter().flat_map(|p| p.chars.iter().copied()).collect();
        let expected_indices: Vec<usize> = (0..doc.chars.len()).collect();
        prop_assert_eq!(flat_para_indices, expected_indices);

        // 验证几何快照、Hit-test、机器路径与 .word JSON 往返均有限且不 panic
        for pg in 0..doc.page_count() {
            if let Some(geom) = doc.page_geom_mm(pg, 96) {
                prop_assert!(geom.page_w_mm.is_finite() && geom.page_h_mm.is_finite());
                for ln in &geom.lines {
                    prop_assert!(ln.line_tx_mm.is_finite() && ln.line_ty_mm.is_finite());
                    for ch in &ln.chars {
                        prop_assert!(ch.x_mm.is_finite() && ch.y_mm.is_finite() && ch.adv_mm.is_finite());
                    }
                }
            }
            let hit = doc.hit_test_page_mm(pg, 50.0, 60.0, 96);
            prop_assert!(hit <= doc.chars.len());
            for path in doc.machine_paths(pg, &canvas) {
                for &c in &path.coords {
                    prop_assert!(c.is_finite());
                }
            }
        }

        let word_json = doc.to_word_json(96);
        {
            let mut ctx = Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi: 96 };
            let round = WordDoc::from_word_json(&mut ctx, &word_json, &d).expect("to_word_json must round-trip");
            prop_assert_eq!(round.plain_text(), doc.plain_text());
        }

        // 验证格子页单行空格偏移与全页机器路径全部有限
        let tpl = GridTemplate::default_preset(&d);
        let fmt = WordContentFormat::defaults(&d);
        let (prepared, line_off) = prepare_grid_content(&grid_text, &fmt, tpl.f);
        let custom_map: HashMap<i32, i32> = custom_offsets.into_iter().collect();
        let gpages = {
            let mut ctx = Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi: 96 };
            layout_grid_all_with_row_offsets(&mut ctx, &prepared, &tpl, &line_off, &custom_map, &d)
        };
        for pg_paths in gpages.all_machine_paths_for(&tpl, &canvas, false) {
            for p in pg_paths {
                for &v in &p.coords {
                    prop_assert!(v.is_finite());
                }
            }
        }
    }
}
