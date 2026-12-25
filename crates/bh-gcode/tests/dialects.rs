//! 多机型 G-code 方言输出、路径排序与旋转独立测试。

use bh_gcode::{generate, Dialect, GenSettings, Options, Path};
use bh_serial::{EbbSettings, GrblPenType, GrblSettings, MarlinPenType, MarlinSettings};

fn sample_paths() -> Vec<Path> {
    vec![
        Path {
            coords: vec![0.0, 0.0, 10.0, 0.0, 10.0, 10.0],
            types: vec![0, 1, 1],
            ..Default::default()
        },
        Path {
            coords: vec![20.0, 5.0, 30.0, 15.0],
            types: vec![0, 1],
            ..Default::default()
        },
    ]
}

fn base_settings() -> GenSettings {
    GenSettings {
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
    }
}

#[test]
fn all_dialects_generate_valid_gcode() {
    let paths = sample_paths();
    let gs = base_settings();
    let opts = Options { near_dst: 0.3, sort: true };

    let dialects = [
        Dialect::Grbl(GrblSettings { pen_type: GrblPenType::Servo, ..Default::default() }),
        Dialect::Grbl(GrblSettings { pen_type: GrblPenType::Stepper, ..Default::default() }),
        Dialect::Grbl(GrblSettings { pen_type: GrblPenType::Laser, laser_s: 1000, ..Default::default() }),
        Dialect::Grbl(GrblSettings { pen_type: GrblPenType::ServoBachin, ..Default::default() }),
        Dialect::Marlin(MarlinSettings { pen_type: MarlinPenType::Servo, ..Default::default() }),
        Dialect::Marlin(MarlinSettings { pen_type: MarlinPenType::Stepper, ..Default::default() }),
        Dialect::Marlin(MarlinSettings { pen_type: MarlinPenType::Fan, ..Default::default() }),
        Dialect::Marlin(MarlinSettings { pen_type: MarlinPenType::EStepper, ..Default::default() }),
        Dialect::Kat(MarlinSettings { pen_type: MarlinPenType::Stepper, ..Default::default() }),
        Dialect::Ebb(EbbSettings::default()),
    ];

    for d in &dialects {
        let out = generate(&paths, opts, &gs, d);
        assert!(!out.trim().is_empty(), "方言输出不应为空");
        assert!(!out.contains("NaN") && !out.contains("inf"), "方言输出不应含非法浮点");
    }
}

#[test]
fn rotation_and_offset_apply_cleanly() {
    let mut gs = base_settings();
    gs.rotate = 90.0;
    gs.offset_x = 5.0;
    gs.offset_y = 10.0;
    let out = generate(
        &sample_paths(),
        Options { near_dst: 0.1, sort: false },
        &gs,
        &Dialect::Grbl(GrblSettings { pen_type: GrblPenType::Servo, ..Default::default() }),
    );
    assert!(out.contains("G0") && out.contains("G1"));
    assert!(!out.contains("NaN"));
}
