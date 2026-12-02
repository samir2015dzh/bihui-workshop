use bh_svg::{rdp, svg_tab_paths, svg_to_generator_paths, to_generator_paths, Axes, FontLibrary, Options, Origin};
use proptest::prelude::*;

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
    fn fuzz_svg_raw_bytes_and_prologs_never_panic(
        raw in prop::collection::vec(any::<u8>(), 0..2048),
        slider in -10i32..=110,
        dpi in prop_oneof![Just(0), Just(-96), Just(72), Just(96), Just(300)],
    ) {
        let fonts = FontLibrary::new(&[]);
        let opts = Options {
            dpi,
            simplify_slider: slider,
            scale: 1.0,
            internal_scale: 1.0,
            reverse_y: true,
        };
        if let Ok(paths) = svg_to_generator_paths(&raw, &opts, &fonts) {
            for p in &paths {
                for &v in &p.xy {
                    prop_assert!(v.is_finite(), "non-finite coord in generator paths: {v}");
                }
            }
        }
    }

    #[test]
    fn fuzz_svg_structured_elements_transforms_and_axes(
        vb in prop::option::of((-1e12f64..1e12, -1e12f64..1e12, -10.0f64..1e12, -10.0f64..1e12)),
        tf_kind in 0u8..=6,
        tf_vals in prop::collection::vec(-1e6f64..1e6, 1..=6),
        path_cmds in prop::collection::vec((
            prop_oneof![
                Just('M'), Just('m'), Just('L'), Just('l'), Just('H'), Just('h'),
                Just('V'), Just('v'), Just('C'), Just('c'), Just('S'), Just('s'),
                Just('Q'), Just('q'), Just('T'), Just('t'), Just('A'), Just('a'), Just('Z'),
            ],
            prop::collection::vec(-5000.0f32..5000.0, 0..=7),
        ), 0..16),
        poly_pts in prop::collection::vec((-2000.0f32..2000.0, -2000.0f32..2000.0), 0..12),
        use_chain in 0usize..=6,
        slider in 0i32..=100,
        origin_idx in 0u8..=3,
        swap_xy in any::<bool>(),
        x_rev in any::<bool>(),
        y_rev in any::<bool>(),
    ) {
        let mut svg = String::from("<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" width=\"200mm\" height=\"200mm\"");
        if let Some((vx, vy, vw, vh)) = vb {
            svg.push_str(&format!(" viewBox=\"{vx} {vy} {vw} {vh}\""));
        }
        svg.push('>');

        let nums: String = tf_vals.iter().map(|v| format!("{v:.3}")).collect::<Vec<_>>().join(" ");
        let tf = match tf_kind {
            0 => format!("translate({nums})"),
            1 => format!("scale({nums})"),
            2 => format!("rotate({nums})"),
            3 => format!("skewX({})", tf_vals[0]),
            4 => format!("skewY({})", tf_vals[0]),
            5 => format!("matrix({nums})"),
            _ => String::new(),
        };

        svg.push_str("<defs><g id=\"u0\"><line x1=\"0\" y1=\"0\" x2=\"10\" y2=\"5\"/></g>");
        for idx in 1..=use_chain {
            svg.push_str(&format!("<g id=\"u{idx}\"><use xlink:href=\"#u{}\"/></g>", idx - 1));
        }
        svg.push_str("</defs>");

        svg.push_str(&format!("<g transform=\"{tf}\">"));
        if use_chain > 0 {
            svg.push_str(&format!("<use href=\"#u{use_chain}\" x=\"3\" y=\"4\"/>"));
        }

        let mut d = String::new();
        for (cmd, args) in &path_cmds {
            d.push(*cmd);
            for a in args {
                d.push_str(&format!("{a:.2} "));
            }
        }
        svg.push_str(&format!("<path d=\"{d}\"/>"));

        let pts_str: String = poly_pts.iter().map(|(x, y)| format!("{x:.2},{y:.2}")).collect::<Vec<_>>().join(" ");
        svg.push_str(&format!("<polyline points=\"{pts_str}\"/>"));
        svg.push_str("<text x=\"10\" y=\"20\" font-size=\"12\">Test<tspan dx=\"2\">123</tspan></text>");
        svg.push_str("</g></svg>");

        let fonts = FontLibrary::new(&[]);
        let opts = Options {
            dpi: 96,
            simplify_slider: slider,
            scale: 1.0,
            internal_scale: 1.0,
            reverse_y: true,
        };
        let axes = Axes {
            origin: match origin_idx {
                0 => Origin::LeftUp,
                1 => Origin::RightUp,
                2 => Origin::LeftDown,
                _ => Origin::RightDown,
            },
            swap_xy,
            x_rev,
            y_rev,
        };
        if let Ok(tab_paths) = svg_tab_paths(svg.as_bytes(), &opts, &fonts) {
            let gen = to_generator_paths(tab_paths, &axes);
            for p in &gen {
                for &v in &p.xy {
                    prop_assert!(v.is_finite(), "non-finite coord in structured SVG: {v}");
                }
            }
        }
    }

    #[test]
    fn fuzz_rdp_simplify_never_panics_or_loops(
        pts in prop::collection::vec(any::<f32>(), 0..128),
        eps in any::<f32>(),
    ) {
        let out = rdp::rdp(&pts, eps);
        prop_assert!(out.len() <= pts.len());
        prop_assert_eq!(out.len() % 2, 0);
    }
}
