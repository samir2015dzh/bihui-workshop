#![no_main]

use bh_svg::{svg_to_generator_paths, FontLibrary, Options};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let fonts = FontLibrary::new(&[]);
    if let Ok(paths) = svg_to_generator_paths(data, &Options::default(), &fonts) {
        for p in &paths {
            for &v in &p.xy {
                assert!(v.is_finite());
            }
        }
    }
});
