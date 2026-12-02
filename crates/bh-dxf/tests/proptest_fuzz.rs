use bh_dxf::{dxf_to_generator_paths, DxfEncoding, Options};
use bh_svg::{Axes, FontLibrary};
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
    fn fuzz_dxf_raw_and_binary_containers_never_panic(
        mode in 0u8..=3,
        pairs in prop::collection::vec((any::<u16>(), prop::collection::vec(any::<u8>(), 0..24)), 0..32),
        enc_idx in 0u8..=2,
    ) {
        let enc = match enc_idx {
            0 => DxfEncoding::Auto,
            1 => DxfEncoding::Utf8,
            _ => DxfEncoding::Gbk,
        };
        let opts = Options { encoding: enc, ..Options::default() };
        let fonts = FontLibrary::new(&[]);

        let mut buf = Vec::new();
        match mode {
            0 => {
                for (_, p) in &pairs {
                    buf.extend_from_slice(p);
                }
            }
            1 => {
                // R14+ 2-byte group code Binary DXF
                buf.extend_from_slice(b"AutoCAD Binary DXF\r\n\x1a\x00");
                for (code, p) in &pairs {
                    buf.extend_from_slice(&code.to_le_bytes());
                    buf.extend_from_slice(p);
                    buf.push(0);
                }
            }
            2 => {
                // R12 1-byte group code Binary DXF
                buf.extend_from_slice(b"AutoCAD Binary DXF\r\n\x1a\x00");
                buf.push(0); // first code 0 (< 255) triggers 1-byte mode
                buf.extend_from_slice(b"SECTION\0");
                for (code, p) in &pairs {
                    buf.push((*code & 0xFF) as u8);
                    buf.extend_from_slice(p);
                    buf.push(0);
                }
            }
            _ => {
                // AC1021 UTF-16LE Binary DXF
                buf.extend_from_slice(b"AutoCAD Binary DXF\r\n\x1a\x00");
                buf.extend_from_slice(&0u16.to_le_bytes());
                for u in "SECTION".encode_utf16().chain(std::iter::once(0)) {
                    buf.extend_from_slice(&u.to_le_bytes());
                }
                for (code, p) in &pairs {
                    buf.extend_from_slice(&code.to_le_bytes());
                    buf.extend_from_slice(p);
                    buf.extend_from_slice(&0u16.to_le_bytes());
                }
            }
        }

        if let Ok(paths) = dxf_to_generator_paths(&buf, &opts, &Axes::default(), &fonts) {
            for p in &paths {
                for &v in &p.coords {
                    prop_assert!(v.is_finite(), "non-finite DXF coord: {v}");
                }
            }
        }
    }

    #[test]
    fn fuzz_dxf_structured_ascii_entities_splines_bulges_and_blocks(
        acadver in prop_oneof![Just("AC1009"), Just("AC1015"), Just("AC1021"), Just("AC1027"), Just("AC2.10")],
        insunits in -2i32..=16,
        arc_vals in (-1e4f64..1e4, -1e4f64..1e4, -10.0f64..1e4, -1e8f64..1e8, -1e8f64..1e8),
        lw_verts in prop::collection::vec((-1e4f64..1e4, -1e4f64..1e4, -50.0f64..50.0), 0..10),
        spline_deg in 0usize..=6,
        spline_ctrls in prop::collection::vec((-1e3f64..1e3, -1e3f64..1e3, -2.0f64..10.0), 0..10),
        spline_knots in prop::collection::vec(-10.0f64..100.0, 0..18),
        mtext in "[a-zA-Z0-9\\\\P\\\\U+4E2D\\\\S+1^\\-2;{}\x01-\x1f\u{4e00}-\u{4e10}]{0,40}",
        insert_grid in (0i32..=8, 0i32..=8, -100.0f64..100.0, -180.0f64..180.0),
    ) {
        let mut s = String::new();
        s.push_str(&format!(
            "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\n{acadver}\n9\n$INSUNITS\n70\n{insunits}\n0\nENDSEC\n"
        ));
        s.push_str("0\nSECTION\n2\nBLOCKS\n0\nBLOCK\n2\nB1\n10\n0\n20\n0\n0\nLINE\n10\n0\n20\n0\n11\n10\n21\n5\n0\nINSERT\n2\nB1\n10\n2\n20\n2\n0\nENDBLK\n0\nENDSEC\n");
        s.push_str("0\nSECTION\n2\nENTITIES\n");

        let (cx, cy, r, a0, a1) = arc_vals;
        s.push_str(&format!("0\nARC\n10\n{cx}\n20\n{cy}\n40\n{r}\n50\n{a0}\n51\n{a1}\n"));

        if !lw_verts.is_empty() {
            s.push_str("0\nLWPOLYLINE\n70\n1\n");
            for (vx, vy, bulge) in &lw_verts {
                s.push_str(&format!("10\n{vx}\n20\n{vy}\n42\n{bulge}\n"));
            }
        }

        if !spline_ctrls.is_empty() {
            s.push_str(&format!("0\nSPLINE\n71\n{spline_deg}\n"));
            for k in &spline_knots {
                s.push_str(&format!("40\n{k}\n"));
            }
            for (px, py, w) in &spline_ctrls {
                s.push_str(&format!("10\n{px}\n20\n{py}\n41\n{w}\n"));
            }
        }

        let clean_line = mtext.replace(['\r', '\n'], " ");
        s.push_str(&format!("0\nMTEXT\n10\n5\n20\n5\n40\n8\n1\n{clean_line}\n"));

        let (cols, rows, sp, rot) = insert_grid;
        s.push_str(&format!(
            "0\nINSERT\n2\nB1\n10\n0\n20\n0\n50\n{rot}\n70\n{cols}\n71\n{rows}\n44\n{sp}\n45\n{sp}\n"
        ));
        s.push_str("0\nENDSEC\n0\nEOF\n");

        let fonts = FontLibrary::new(&[]);
        if let Ok(paths) = dxf_to_generator_paths(s.as_bytes(), &Options::default(), &Axes::default(), &fonts) {
            for p in &paths {
                for &v in &p.coords {
                    prop_assert!(v.is_finite(), "non-finite structured DXF coord: {v}");
                }
            }
        }
    }
}
