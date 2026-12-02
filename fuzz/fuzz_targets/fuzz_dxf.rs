#![no_main]

use bh_dxf::{dxf_to_generator_paths, Options};
use bh_svg::{Axes, FontLibrary};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let fonts = FontLibrary::new(&[]);
    if let Ok(paths) = dxf_to_generator_paths(data, &Options::default(), &Axes::default(), &fonts) {
        for p in &paths {
            for &v in &p.coords {
                assert!(v.is_finite());
            }
        }
    }
});
