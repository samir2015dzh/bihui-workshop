#![no_main]

use bh_formula::outline_mm;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &str| {
    if let Ok(f) = outline_mm(data, 8.0) {
        assert!(f.width.is_finite() && f.width >= 0.0);
        assert!(f.height.is_finite() && f.height >= 0.0);
        for poly in &f.paths {
            for &[x, y] in poly {
                assert!(x.is_finite() && y.is_finite());
            }
        }
    }
});
