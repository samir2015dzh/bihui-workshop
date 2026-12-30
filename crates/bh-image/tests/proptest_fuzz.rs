use bh_gcode::{Dialect, GenSettings};
use bh_image::{
    decode_image_or_pdf, dot, edge, lines, otsu_threshold_slider, trace_mode,
    render_polylines_to_jpeg, sketch, squiggle, table_detect, thinning, ImageModeConfig,
    RasterCanvas, TransformOpts,
};
use bh_serial::{EbbSettings, GrblPenType, GrblSettings, MarlinPenType, MarlinSettings};
use bh_svg::Axes;
use proptest::prelude::*;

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
    fn fuzz_decode_image_or_pdf_raw_bytes_never_panic(
        is_pdf in any::<bool>(),
        payload in prop::collection::vec(any::<u8>(), 0..2048),
        pdf_page in 0usize..=4,
        pdf_dpi in prop_oneof![Just(96.0f32), Just(0.0), Just(-72.0), Just(f32::NAN), Just(1200.0)],
        settings_dpi in prop_oneof![Just(96), Just(0), Just(-10), Just(300)],
        max_sz in 0u32..=512,
    ) {
        let mut buf = if is_pdf { b"%PDF-1.4\n".to_vec() } else { Vec::new() };
        buf.extend_from_slice(&payload);
        let _ = decode_image_or_pdf(&buf, pdf_page, pdf_dpi, settings_dpi, max_sz);
    }

    #[test]
    fn fuzz_all_six_image_algorithms_and_dot_gcode_invariants(
        w in 1usize..=28,
        h in 1usize..=28,
        pixels in prop::collection::vec(any::<u8>(), 1..=784),
        mode_idx in 0u8..=5,
        s1 in -20i32..=120,
        s2 in -20i32..=120,
        s3 in -20i32..=120,
        flag in any::<bool>(),
        scale in 0.1f32..5.0,
    ) {
        let total = w * h;
        let mut gray = Vec::with_capacity(total);
        for i in 0..total {
            gray.push(pixels[i % pixels.len()]);
        }
        let canvas = RasterCanvas {
            width: w,
            height: h,
            dot_gray: gray.clone(),
            gray,
            downsample_scale: 1.0,
        };

        let mode = match mode_idx {
            0 => ImageModeConfig::Squiggle(squiggle::SquiggleOpts {
                lines_per_mm: (s1.abs() % 6) + 1,
                slider_ymult: s2,
                slider_xstep: s3,
                slider_smooth: 20,
                slider_min_brightness: 10,
                slider_max_brightness: 90,
                dpi: 96,
            }),
            1 => ImageModeConfig::Thinning(thinning::ThinningOpts {
                slider_smooth: s1,
                slider_optimize: s2,
                slider_threshold: s3,
            }),
            2 => ImageModeConfig::Edge(edge::EdgeOpts {
                thin_first: flag,
                slider_threshold: s1,
                slider_noise: s2,
                simplify_slider: s3,
            }),
            3 => ImageModeConfig::Lines(lines::LinesOpts {
                slider_toolsize: s1,
                scale_threshold: s2,
                vertical: flag,
                dpi: 96,
            }),
            4 => ImageModeConfig::Dot(dot::DotOpts {
                method: match s3.rem_euclid(3) {
                    0 => dot::DotMethod::OrderedBayer,
                    1 => dot::DotMethod::ErrorDiffusion,
                    _ => dot::DotMethod::RandomStipple,
                },
                lines_per_mm: (s1.abs() % 6) + 1,
                filter_slider: s2,
                dwell_sec: 0.05,
                dpi: 96,
                scale,
                internal_scale: 1.0,
            }),
            _ => ImageModeConfig::Sketch(sketch::SketchOpts {
                lines_per_mm: (s1.abs() % 6) + 1,
                layers: ((s2.abs() % 4) + 1) as usize,
                max_gray: (s3.clamp(0, 250)) as u8,
                dpi: 96,
            }),
        };

        let tr = TransformOpts { scale, ..TransformOpts::default() };
        let paths = trace_mode(&canvas, &mode, &tr).map(|t| t.place(&tr)).unwrap_or_default();
        for p in &paths {
            for &v in &p.coords {
                prop_assert!(v.is_finite(), "non-finite image path coord: {v}");
            }
        }

        if let ImageModeConfig::Dot(ref d_opts) = mode {
            let pts = dot::dot_machine_points_mm(&canvas, d_opts, &Axes::default(), flag);
            for &[x, y] in &pts {
                prop_assert!(x.is_finite() && y.is_finite());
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
            let dialect = if flag {
                Dialect::Ebb(EbbSettings::default())
            } else {
                Dialect::Grbl(GrblSettings { pen_type: GrblPenType::Laser, laser_s: 500, ..Default::default() })
            };
            let gc = dot::generate_dot_gcode_for_dialect(&pts, 0.05, &gs, &dialect);
            prop_assert!(!gc.contains("NaN") && !gc.contains("inf"));
            let _ = MarlinSettings { pen_type: MarlinPenType::Servo, ..Default::default() };
        }
    }

    #[test]
    fn fuzz_table_detect_otsu_and_jpeg_renderer_invariants(
        w in 8u32..=72,
        h in 8u32..=72,
        bg in 180u8..=255,
        grid_step_x in 8u32..=24,
        grid_step_y in 8u32..=24,
        draw_grid in any::<bool>(),
        red_anchor in prop::option::of((0u32..72, 0u32..72)),
        scale in -10i32..=260,
        otsu_samples in prop::collection::vec(any::<u8>(), 0..256),
        polys in prop::collection::vec(
            prop::collection::vec(
                (
                    prop_oneof![-120.0f32..320.0, Just(f32::NAN), Just(f32::INFINITY), Just(f32::NEG_INFINITY)],
                    prop_oneof![-120.0f32..320.0, Just(f32::NAN), Just(f32::INFINITY)],
                ),
                0..6
            ),
            0..5
        ),
    ) {
        let slider = otsu_threshold_slider(&otsu_samples);
        prop_assert!((0..=100).contains(&slider));

        let mut rgb = image::RgbImage::from_pixel(w, h, image::Rgb([bg, bg, bg]));
        if draw_grid {
            let mut x = 2;
            while x < w - 1 {
                for y in 2..(h - 2) {
                    rgb.put_pixel(x, y, image::Rgb([15, 15, 15]));
                }
                x += grid_step_x;
            }
            let mut y = 2;
            while y < h - 1 {
                for x in 2..(w - 2) {
                    rgb.put_pixel(x, y, image::Rgb([15, 15, 15]));
                }
                y += grid_step_y;
            }
        }
        if let Some((rx, ry)) = red_anchor {
            rgb.put_pixel(rx % w, ry % h, image::Rgb([220, 0, 0]));
        }

        if let Ok(det) = table_detect::detect_table_from_rgb(&rgb, scale) {
            let cols = det.col_widths_px.len();
            let rows = det.row_heights_px.len();
            prop_assert!(cols >= 1 && rows >= 1);
            prop_assert!(det.origin_x_px.is_finite() && det.origin_y_px.is_finite());
            prop_assert!(det.start_col < cols && det.start_row < rows);
            for &cw in &det.col_widths_px {
                prop_assert!(cw.is_finite() && cw > 0.0);
            }
            for &rh in &det.row_heights_px {
                prop_assert!(rh.is_finite() && rh > 0.0);
            }
            for (i, m) in det.merges.iter().enumerate() {
                prop_assert!(m.first_row <= m.last_row && m.last_row < rows);
                prop_assert!(m.first_col <= m.last_col && m.last_col < cols);
                prop_assert!(m.last_row > m.first_row || m.last_col > m.first_col);
                for prev in &det.merges[..i] {
                    let row_ov = m.first_row <= prev.last_row && prev.first_row <= m.last_row;
                    let col_ov = m.first_col <= prev.last_col && prev.first_col <= m.last_col;
                    prop_assert!(!(row_ov && col_ov), "overlapping merges detected: {prev:?} vs {m:?}");
                }
            }
        }

        let poly_arr: Vec<Vec<[f32; 2]>> = polys
            .into_iter()
            .map(|seg| seg.into_iter().map(|(x, y)| [x, y]).collect())
            .collect();
        let jpg = render_polylines_to_jpeg(&poly_arr, 60.0, 60.0, 72, [20, 40, 80], 85)
            .expect("render_polylines_to_jpeg must succeed");
        prop_assert!(jpg.starts_with(&[0xFF, 0xD8]));
    }
}
