#![no_main]

use bh_serial::{
    classify_grbl, commands, parse_grbl_setting, parse_grbl_status, parse_grbl_version,
    parse_marlin_version, GcodeLine, LineSplitter,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let mut splitter = LineSplitter::new("\n");
    for line in splitter.push(data) {
        let _ = GcodeLine::new(&line, 1);
        let _ = classify_grbl(&line);
        let _ = parse_grbl_status(&line);
        let _ = parse_grbl_setting(&line);
        let _ = parse_grbl_version(&line);
        let _ = parse_marlin_version(&line);
        let _ = commands::ebb::estimate_ms(&line);
    }
});
