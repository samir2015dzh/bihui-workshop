use bh_api::Doc;
use proptest::prelude::*;
use serde_json::json;

fn fuzz_config() -> ProptestConfig {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(256);
    ProptestConfig {
        cases,
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

proptest! {
    #![proptest_config(fuzz_config())]

    #[test]
    fn fuzz_api_routes_and_arbitrary_json_bodies_never_panic(
        ops in prop::collection::vec((
            prop_oneof![Just("GET"), Just("POST"), Just("PUT"), Just("DELETE"), Just("PATCH")],
            prop_oneof![
                Just("/ping".to_string()),
                Just("/ui".to_string()),
                Just("/doc".to_string()),
                Just("/page".to_string()),
                Just("/elements".to_string()),
                Just("/boxes".to_string()),
                Just("/layout".to_string()),
                Just("/undo".to_string()),
                Just("/redo".to_string()),
                "/box/[-0-9a-z%#]{0,8}",
                "/tab\\?[i=0-9name=%A-F0-9&#]{0,16}",
            ],
            "[{}\\[\\]\":,0-9a-zA-Z.\\-_#%/\\\\ ]{0,120}",
        ), 1..16),
    ) {
        let mut doc = Doc::default();
        for (m, url, body) in &ops {
            let rep = doc.handle(m, url, body);
            prop_assert!((200..600).contains(&rep.status));
            let serialized = rep.body.to_string();
            prop_assert!(!serialized.contains("NaN") && !serialized.contains("Infinity"));
        }
    }

    #[test]
    fn fuzz_api_structured_sheet_vector_formula_and_flow_bounds(
        row in prop_oneof![-5i64..=20, 500i64..=3000],
        col in prop_oneof![-5i64..=16, 250i64..=3000],
        fc in -5i64..=100_000,
        lc in -5i64..=100_000,
        fr in -5i64..=100_000,
        lr in -5i64..=100_000,
        size_mm in prop_oneof![-10.0f64..50.0, Just(0.0), Just(1e39)],
        scale in prop_oneof![-2.0f64..10.0, Just(0.0)],
    ) {
        let mut doc = Doc::default();
        let sheet = json!({
            "type": "sheet",
            "x": 10.0,
            "y": 15.0,
            "row": row,
            "col": col,
            "data": [["A"], ["B", "C"]],
            "cellWidth": [0.0, -5.0, 40.0],
            "cellHeight": [0.0, 25.0],
            "cellRange": [{"firstCol": fc, "lastCol": lc, "firstRow": fr, "lastRow": lr}],
        });
        let r1 = doc.handle("POST", "/boxes", &sheet.to_string());
        prop_assert!(r1.status == 200 || r1.status == 400);

        let formula = json!({
            "type": "formula",
            "x": 20.0,
            "y": 30.0,
            "latex": "\\frac{1}{x+1}",
            "sizeMm": size_mm,
        });
        let r2 = doc.handle("POST", "/boxes", &formula.to_string());
        if size_mm <= 0.0 || !(size_mm as f32).is_finite() {
            prop_assert_eq!(r2.status, 400);
        }

        let flow = json!({
            "type": "flow",
            "x": 5.0,
            "y": 5.0,
            "scale": scale,
            "diagram": r#"{"nodes":[{"id":"a","shape":"rect","x":0,"y":0,"w":30,"h":15}],"links":[]}"#,
        });
        let r3 = doc.handle("POST", "/boxes", &flow.to_string());
        if scale <= 0.0 {
            prop_assert_eq!(r3.status, 400);
        }

        let doc_rep = doc.handle("GET", "/doc", "");
        prop_assert_eq!(doc_rep.status, 200);
    }
}
