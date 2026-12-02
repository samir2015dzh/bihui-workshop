use bh_serial::{
    classify_grbl, commands, parse_grbl_setting, parse_grbl_status, parse_grbl_version,
    parse_marlin_version, Dialect, GcodeLine, LineSplitter, Machine, MockTransport,
};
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
    fn fuzz_serial_parsers_and_estimators_never_panic(
        line in "[^\0]{0,120}",
        seq in -5i32..=1000,
    ) {
        let gl = GcodeLine::new(&line, seq);
        let _ = gl.text.is_empty();
        let _ = classify_grbl(&line);
        let _ = parse_grbl_status(&line);
        let _ = parse_grbl_setting(&line);
        let _ = parse_grbl_version(&line);
        let _ = parse_marlin_version(&line);
        let _ = commands::ebb::estimate_ms(&line);
    }

    #[test]
    fn fuzz_line_splitter_and_machine_streamer_all_dialects(
        dialect_idx in 0u8..=3,
        rx_chunks in prop::collection::vec(prop::collection::vec(any::<u8>(), 0..64), 0..16),
        gcode_lines in prop::collection::vec("[G0123M35S0-9XYZF.,;() -]{0,36}", 1..12),
    ) {
        let dialect = match dialect_idx {
            0 => Dialect::Grbl,
            1 => Dialect::Marlin,
            2 => Dialect::KAt,
            _ => Dialect::Ebb,
        };
        let mut splitter = LineSplitter::new(dialect.rx_delimiter());
        for chunk in &rx_chunks {
            let _ = splitter.push(chunk);
        }

        let mut machine = Machine::with_defaults(dialect);
        machine.connect(Box::new(MockTransport::new()), "MOCK", 115200, 1000);
        let _ = machine.take_events();

        let text = gcode_lines.join("\n");
        if dialect == Dialect::KAt {
            let refs: Vec<&str> = gcode_lines.iter().map(String::as_str).collect();
            machine.streamer.load_numbered(&machine.controller, &refs);
            machine.streamer.start(&mut machine.controller, &mut machine.port, 1010);
        } else {
            machine.stream_text(&text, 1010);
        }

        let mut now = 1020i64;
        for chunk in &rx_chunks {
            let s = String::from_utf8_lossy(chunk);
            for ln in s.split('\n') {
                machine.handle_line(ln, now);
                let _ = machine.take_events();
                now += 10;
            }
        }
        machine.status_tick();
        machine.timer_tick(now + 5000);
        let _ = machine.take_events();

        let p = machine.streamer.progress();
        prop_assert!(p.is_finite() && (0.0..=1.0).contains(&p));
        let _ = machine.streamer.eta_ms(now);
        machine.disconnect();
    }
}
