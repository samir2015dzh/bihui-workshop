//! 纯 Rust PDF 光栅化与六种图像转路径模式独立集成测试。

use bh_gcode::{generate, Dialect, GenSettings, Options as GcodeOpts, Path};
use bh_image::dot::{dot_points_mm, generate_dot_gcode, DotMethod, DotOpts};
use bh_image::edge::EdgeOpts;
use bh_image::lines::LinesOpts;
use bh_image::pdf::{pdf_page_count, render_pdf_page};
use bh_image::sketch::SketchOpts;
use bh_image::squiggle::SquiggleOpts;
use bh_image::thinning::ThinningOpts;
use bh_image::{
    decode_image_or_pdf, trace_mode, ImageModeConfig, RasterCanvas, TransformOpts,
};
use bh_serial::{GrblPenType, GrblSettings};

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

/// 构造一份合法的 2 页矢量 PDF（第 1 页含实心黑矩形，第 2 页含实心黑条）。
fn build_two_page_pdf() -> Vec<u8> {
    let mut pdf = Vec::new();
    let mut offsets = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");

    let push_obj = |pdf: &mut Vec<u8>, offsets: &mut Vec<usize>, id: usize, body: &str| {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{id} 0 obj\n{body}\nendobj\n").as_bytes());
    };

    push_obj(&mut pdf, &mut offsets, 1, "<< /Type /Catalog /Pages 2 0 R >>");
    push_obj(&mut pdf, &mut offsets, 2, "<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 >>");
    push_obj(&mut pdf, &mut offsets, 3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R >>");
    let s1 = "0 0 0 rg\n40 40 120 120 re\nf\n";
    push_obj(&mut pdf, &mut offsets, 4, &format!("<< /Length {} >>\nstream\n{s1}endstream", s1.len()));
    push_obj(&mut pdf, &mut offsets, 5, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 6 0 R >>");
    let s2 = "0 0 0 rg\n20 80 160 40 re\nf\n";
    push_obj(&mut pdf, &mut offsets, 6, &format!("<< /Length {} >>\nstream\n{s2}endstream", s2.len()));

    let xref_pos = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes());
    for off in offsets {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(format!("trailer\n<< /Size 7 /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n").as_bytes());
    pdf
}

#[test]
fn six_image_modes_end_to_end_on_synthetic_canvas() {
    let w = 160usize;
    let h = 120usize;
    let mut gray = vec![255u8; w * h];
    for y in 24..96 {
        for x in 32..128 {
            gray[y * w + x] = 20;
        }
    }
    let canvas = RasterCanvas {
        width: w,
        height: h,
        dot_gray: gray.clone(),
        gray,
        downsample_scale: 1.0,
    };
    let tr = TransformOpts::default();

    let sq = trace_mode(&canvas, &ImageModeConfig::Squiggle(SquiggleOpts::default()), &tr).unwrap().place(&tr);
    let th = trace_mode(&canvas, &ImageModeConfig::Thinning(ThinningOpts::default()), &tr).unwrap().place(&tr);
    let ed = trace_mode(&canvas, &ImageModeConfig::Edge(EdgeOpts::default()), &tr).unwrap().place(&tr);
    let ln = trace_mode(&canvas, &ImageModeConfig::Lines(LinesOpts::default()), &tr).unwrap().place(&tr);
    let sk = trace_mode(&canvas, &ImageModeConfig::Sketch(SketchOpts::default()), &tr).unwrap().place(&tr);
    assert!(!sq.is_empty());
    assert!(!th.is_empty());
    assert!(!ed.is_empty());
    assert!(!ln.is_empty());
    assert!(!sk.is_empty());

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
    let gcode = generate(
        &ln,
        GcodeOpts { near_dst: 0.3, sort: true },
        &gs,
        &Dialect::Grbl(GrblSettings { pen_type: GrblPenType::Servo, ..GrblSettings::default() }),
    );
    assert!(gcode.lines().count() > 20);

    for method in [DotMethod::OrderedBayer, DotMethod::ErrorDiffusion, DotMethod::RandomStipple] {
        let pts = dot_points_mm(&canvas, &DotOpts { method, ..DotOpts::default() });
        assert!(!pts.is_empty(), "{method:?} produced 0 dots");
        let dot_gc = generate_dot_gcode(&pts[..pts.len().min(20)], 0.2, 1000, &gs);
        assert!(dot_gc.contains("M3S0") && dot_gc.contains("S1000") && dot_gc.contains("G4 P0.2"));
    }
}

#[test]
fn pure_rust_pdf_rendering_and_pipeline() {
    let pdf_bytes = build_two_page_pdf();
    assert_eq!(pdf_page_count(&pdf_bytes).unwrap(), 2);

    let p0 = render_pdf_page(&pdf_bytes, 0, 200.0, 96, 4000).unwrap();
    assert_eq!(p0.page_count, 2);
    assert!((p0.internal_scale - 96.0 / 200.0).abs() < 1e-4);
    assert!(p0.canvas.width > 500 && p0.canvas.height > 500);
    assert!(p0.canvas.gray_at(p0.canvas.width / 2, p0.canvas.height / 2) < 10);
    assert_eq!(p0.canvas.gray_at(5, 5), 255);

    // 存出来的 PNG 就是那些像素；预览按比例缩小
    let png = image::load_from_memory(&p0.png().unwrap()).unwrap().into_rgb8();
    assert_eq!(png, p0.image);
    let t = p0.thumbnail(300);
    assert_eq!(t.width().max(t.height()), 300);
    assert_eq!(t.get_pixel(t.width() / 2, t.height() / 2).0, [0; 3]);
    // 上限小于页面时按上限渲染，画布不超
    let small = render_pdf_page(&pdf_bytes, 0, 200.0, 96, 512).unwrap();
    assert!(small.canvas.width.max(small.canvas.height) <= 512);

    // 第 2 页直接送入边缘轮廓管线，验证输出物理毫米尺寸 = 160pt × 25.4/72 = 56.44mm 宽、40pt = 14.11mm 高
    let (canvas1, internal_scale) = decode_image_or_pdf(&pdf_bytes, 1, 200.0, 96, 4000).unwrap();
    let tr = TransformOpts { internal_scale, ..TransformOpts::default() };
    let paths = trace_mode(&canvas1, &ImageModeConfig::Edge(EdgeOpts::default()), &tr).unwrap().place(&tr);
    assert_eq!(paths.len(), 1);
    let b = bbox(&paths);
    let w_mm = b[2] - b[0];
    let h_mm = b[3] - b[1];
    assert!((w_mm - 160.0 * 25.4 / 72.0).abs() < 0.8);
    assert!((h_mm - 40.0 * 25.4 / 72.0).abs() < 0.8);
}
