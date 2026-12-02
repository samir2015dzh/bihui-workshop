//! DXF 图元解析、块展开、B 样条与单位换算独立测试。

use bh_dxf::{dxf_to_generator_paths, insunits_to_mm, DxfDocument, DxfEncoding, Options};
use bh_gcode::Path;
use bh_svg::{Axes, FontLibrary};

fn bbox(paths: &[Path]) -> [f32; 4] {
    let mut b = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
    for p in paths {
        for xy in p.coords.as_chunks::<2>().0 {
            b[0] = b[0].min(xy[0]);
            b[1] = b[1].min(xy[1]);
            b[2] = b[2].max(xy[0]);
            b[3] = b[3].max(xy[1]);
        }
    }
    b
}

#[test]
fn blocks_insert_spline_ellipse_and_units() {
    assert_eq!(insunits_to_mm(0), 1.0);
    assert_eq!(insunits_to_mm(1), 25.4);
    assert_eq!(insunits_to_mm(5), 10.0);
    assert_eq!(insunits_to_mm(6), 1000.0);

    let dxf = "\
0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n5\n0\nENDSEC\n\
0\nSECTION\n2\nBLOCKS\n\
0\nBLOCK\n2\nCROSS\n10\n0.0\n20\n0.0\n\
0\nLINE\n10\n-1.0\n20\n0.0\n11\n1.0\n21\n0.0\n\
0\nLINE\n10\n0.0\n20\n-1.0\n11\n0.0\n21\n1.0\n\
0\nENDBLK\n\
0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n\
0\nINSERT\n2\nCROSS\n10\n5.0\n20\n5.0\n41\n2.0\n42\n2.0\n\
0\nELLIPSE\n10\n5.0\n20\n5.0\n11\n3.0\n21\n0.0\n40\n0.5\n41\n0.0\n42\n6.2831853\n\
0\nSPLINE\n70\n0\n71\n3\n10\n0.0\n20\n0.0\n10\n2.0\n20\n4.0\n10\n6.0\n20\n4.0\n10\n10.0\n20\n0.0\n\
0\nENDSEC\n0\nEOF\n";
    let doc = DxfDocument::parse(dxf.as_bytes(), DxfEncoding::Utf8).unwrap();
    assert_eq!(doc.unit_mm(), 10.0);
    let paths = dxf_to_generator_paths(
        dxf.as_bytes(),
        &Options::default(),
        &Axes::default(),
        &FontLibrary::new(&[]),
    )
    .unwrap();
    assert_eq!(paths.len(), 4);
    let b = bbox(&paths);
    // SPLINE x: 0..10 cm => 0..100 mm
    assert!((b[2] - b[0] - 100.0).abs() < 0.1, "bbox: {b:?}");
}
