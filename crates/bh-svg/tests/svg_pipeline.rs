//! SVG 矢量解析、曲线展平、单位换算与 RDP 折线简化独立测试。

use bh_svg::{svg_to_generator_paths, FontLibrary, Options};

#[test]
fn svg_shapes_curves_and_transforms_convert_to_mm_paths() {
    let svg = r##"<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" width="100mm" height="80mm" viewBox="0 0 100 80">
  <rect x="10" y="10" width="40" height="20" fill="none" stroke="#000"/>
  <path d="M 10 50 C 30 20, 60 80, 90 50" fill="none" stroke="#000"/>
  <g transform="translate(5, 5) scale(1.2)">
    <circle cx="20" cy="20" r="8" fill="none" stroke="#000"/>
  </g>
</svg>"##;

    let paths = svg_to_generator_paths(
        svg.as_bytes(),
        &Options::default(),
        &FontLibrary::new(&[]),
    )
    .unwrap();
    assert!(paths.len() >= 3, "应至少生成 3 条矢量路径");
    for p in &paths {
        assert!(p.xy.len() >= 4);
        assert!(p.xy.iter().all(|v| v.is_finite()));
    }
}

#[test]
fn rdp_reduces_collinear_points() {
    let pts = [0.0f32, 0.0, 2.5, 0.01, 5.0, -0.01, 7.5, 0.0, 10.0, 0.0];
    let kept = bh_svg::rdp::rdp(&pts, 0.1);
    assert_eq!(kept, vec![0.0, 0.0, 10.0, 0.0]);
}
