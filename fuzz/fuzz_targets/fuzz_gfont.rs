#![no_main]

use bh_gfont::{tea, GFont};
use libfuzzer_sys::fuzz_target;

const FUZZ_KEY: [u8; 16] = *b"BIHUI_FUZZ_KEY01";

fuzz_target!(|data: &[u8]| {
    let _ = tea::decrypt(data, &FUZZ_KEY);
    if let Ok(mut gf) = GFont::from_bytes_with_key(data.to_vec(), Some(&FUZZ_KEY)) {
        let _ = gf.glyphs();
        let _ = gf.glyph_checksum();
    }
});
