use std::io::{Cursor, Write};

use bh_gfont::shp::{gfont_to_shp, inspect_shp, shp_to_gfont, ShpExportOptions, ShpImportOptions};
use bh_gfont::{tea, GFont, Glyph};
use proptest::prelude::*;
use zip::write::SimpleFileOptions;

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

/// QQ-TEA 加密（测试用，与 `tea::decrypt` 互逆，用于构造 v5 加密头喂给解析器）。
fn tea_encrypt(plain: &[u8], key: &[u8; 16]) -> Vec<u8> {
    const DELTA: u32 = 0x9E37_79B9;
    let mut k = [0u32; 4];
    for (i, w) in k.iter_mut().enumerate() {
        *w = u32::from_be_bytes([key[4 * i], key[4 * i + 1], key[4 * i + 2], key[4 * i + 3]]);
    }
    let encipher = |block: [u8; 8]| -> [u8; 8] {
        let mut y = u32::from_be_bytes([block[0], block[1], block[2], block[3]]);
        let mut z = u32::from_be_bytes([block[4], block[5], block[6], block[7]]);
        let mut sum = 0u32;
        for _ in 0..16 {
            sum = sum.wrapping_add(DELTA);
            y = y.wrapping_add(
                (z << 4).wrapping_add(k[0]) ^ z.wrapping_add(sum) ^ (z >> 5).wrapping_add(k[1]),
            );
            z = z.wrapping_add(
                (y << 4).wrapping_add(k[2]) ^ y.wrapping_add(sum) ^ (y >> 5).wrapping_add(k[3]),
            );
        }
        let mut out = [0u8; 8];
        out[..4].copy_from_slice(&y.to_be_bytes());
        out[4..].copy_from_slice(&z.to_be_bytes());
        out
    };

    let rem = (plain.len() + 10) % 8;
    let pad = if rem == 0 { 0 } else { 8 - rem };
    let mut buf = Vec::with_capacity(1 + pad + 2 + plain.len() + 7);
    buf.push((pad as u8) & 7);
    buf.extend(std::iter::repeat_n(0xA5u8, pad));
    buf.extend_from_slice(&[0x12, 0x34]); // 2-byte salt
    buf.extend_from_slice(plain);
    buf.extend_from_slice(&[0u8; 7]); // 7-byte zero tail
    assert_eq!(buf.len() % 8, 0);

    let mut out = Vec::with_capacity(buf.len());
    let mut prev_cipher = [0u8; 8];
    let mut prev_state = [0u8; 8];
    for chunk in buf.as_chunks::<8>().0 {
        let mut plain_blk = [0u8; 8];
        for i in 0..8 {
            plain_blk[i] = chunk[i] ^ prev_cipher[i];
        }
        let c = encipher(plain_blk);
        let mut c_chained = [0u8; 8];
        for i in 0..8 {
            c_chained[i] = c[i] ^ prev_state[i];
        }
        out.extend_from_slice(&c_chained);
        prev_cipher = c_chained;
        prev_state = plain_blk;
    }
    out
}

fn push_java_utf(out: &mut Vec<u8>, s: &str) {
    let mut m = Vec::with_capacity(s.len());
    for u in s.encode_utf16() {
        if (0x0001..=0x007F).contains(&u) {
            m.push(u as u8);
        } else if u <= 0x07FF {
            m.push(0xC0 | ((u >> 6) as u8 & 0x1F));
            m.push(0x80 | (u as u8 & 0x3F));
        } else {
            m.push(0xE0 | ((u >> 12) as u8 & 0x0F));
            m.push(0x80 | ((u >> 6) as u8 & 0x3F));
            m.push(0x80 | (u as u8 & 0x3F));
        }
    }
    let len = m.len().min(u16::MAX as usize);
    out.extend_from_slice(&(len as u16).to_be_bytes());
    out.extend_from_slice(&m[..len]);
}

fn encode_glyph_raw(ch: u16, coords: &[f32], types: &[u8]) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&ch.to_be_bytes());
    b.extend_from_slice(&(coords.len() as i32).to_be_bytes());
    for &c in coords {
        b.extend_from_slice(&c.to_be_bytes());
    }
    b.extend_from_slice(&(types.len() as i32).to_be_bytes());
    b.extend_from_slice(types);
    b
}

const DERIVED_TARGETS: &[char] = &[
    'ā', 'á', 'ǎ', 'à', 'ō', 'ó', 'ǒ', 'ò', 'ē', 'é', 'ě', 'è', 'ī', 'í', 'ǐ', 'ì', 'ū', 'ú', 'ǔ',
    'ù', 'ü', 'ǖ', 'ǘ', 'ǚ', 'ǜ', 'ń', 'ň', 'ǹ', 'Ā', 'Á', 'Ǎ', 'À', 'Ō', 'Ó', 'Ǒ', 'Ò', 'Ē', 'É',
    'Ě', 'È', 'Ī', 'Í', 'Ǐ', 'Ì', 'Ū', 'Ú', 'Ǔ', 'Ù', 'Ü', 'Ǖ', 'Ǘ', 'Ǚ', 'Ǜ', 'ɑ', 'ɡ', 'ɪ', 'ʊ',
    'ə', 'ɜ', 'ɔ', 'æ', 'ʌ', 'ɒ', 'ʃ', 'ʒ', 'θ', 'ð', 'ŋ', 'ː', 'ˈ', 'ˌ',
];

const FUZZ_KEY: [u8; 16] = *b"BIHUI_FUZZ_KEY01";

proptest! {
    #![proptest_config(fuzz_config())]

    #[test]
    fn fuzz_gfont_raw_bytes_never_panic(bytes in prop::collection::vec(any::<u8>(), 0..4096)) {
        let _ = tea::decrypt(&bytes, &FUZZ_KEY);
        if let Ok(mut f) = GFont::from_bytes_with_key(bytes, Some(&FUZZ_KEY)) {
            let _ = f.glyphs();
            let _ = f.glyph_checksum();
        }
    }

    #[test]
    fn fuzz_gfont_structured_v1_to_v5_and_derived_glyphs(
        version in 1i32..=5,
        kind in -2i32..=8,
        name in "[a-zA-Z0-9_\u{4e00}-\u{4e20}\u{0000}]{0,16}",
        size in -5i32..=500,
        preview_specs in prop::collection::vec((any::<u16>(), prop::collection::vec(any::<f32>(), 0..16), prop::collection::vec(0u8..=3, 0..10)), 0..4),
        zip_specs in prop::collection::vec((prop_oneof![
            Just('a' as u16), Just('o' as u16), Just('e' as u16), Just('i' as u16),
            Just('u' as u16), Just('v' as u16), Just('n' as u16), Just('g' as u16),
            Just('A' as u16), Just('E' as u16), Just('I' as u16), Just('O' as u16),
            Just('U' as u16), Just('-' as u16), Just('/' as u16), Just('\\' as u16),
            Just(':' as u16), Just('\'' as u16), Just(',' as u16), Just('3' as u16),
            Just('c' as u16), Just('z' as u16), Just('0' as u16), any::<u16>(),
        ], prop::collection::vec(any::<f32>(), 0..14), prop::collection::vec(0u8..=2, 0..8)), 0..10),
    ) {
        let mut hdr = Vec::new();
        push_java_utf(&mut hdr, "bihui");
        hdr.extend_from_slice(&kind.to_be_bytes());
        push_java_utf(&mut hdr, &name);
        push_java_utf(&mut hdr, "fuzz");
        push_java_utf(&mut hdr, "desc");
        hdr.extend_from_slice(&size.to_be_bytes());
        let gcount = zip_specs.len() as i32;
        hdr.extend_from_slice(&gcount.to_be_bytes());
        if version >= 2 {
            push_java_utf(&mut hdr, "extra_n");
        }
        if version >= 4 {
            push_java_utf(&mut hdr, "extra_o");
        }

        let mut file = Vec::new();
        file.extend_from_slice(&version.to_be_bytes());
        if version >= 5 {
            let enc = tea_encrypt(&hdr, &FUZZ_KEY);
            file.extend_from_slice(&(enc.len() as i32).to_be_bytes());
            file.extend_from_slice(&enc);
        } else {
            file.extend_from_slice(&hdr);
        }

        file.extend_from_slice(&(preview_specs.len() as i32).to_be_bytes());
        for (ch, coords, types) in &preview_specs {
            file.extend_from_slice(&encode_glyph_raw(*ch, coords, types));
        }

        if gcount > 0 {
            let mut zbuf = Cursor::new(Vec::new());
            {
                let mut zw = zip::ZipWriter::new(&mut zbuf);
                for (i, (ch, coords, types)) in zip_specs.iter().enumerate() {
                    let ename = if version < 3 {
                        char::from_u32(*ch as u32)
                            .filter(|c| !matches!(c, '/' | '\\' | '\0'))
                            .map(|c| c.to_string())
                            .unwrap_or_else(|| format!("g{i}"))
                    } else {
                        ch.to_string()
                    };
                    if zw.start_file(ename, SimpleFileOptions::default()).is_ok() {
                        let _ = zw.write_all(&encode_glyph_raw(*ch, coords, types));
                    }
                }
                let _ = zw.finish();
            }
            file.extend_from_slice(&zbuf.into_inner());
        }

        if let Ok(mut gf) = GFont::from_bytes_with_key(file, Some(&FUZZ_KEY)) {
            if let Ok(list) = gf.glyphs() {
                for g in &list {
                    let _ = g.strokes();
                }
            }
            let _ = gf.glyph_checksum();
            for &dc in DERIVED_TARGETS {
                let u = dc as u16;
                let _ = gf.can_derive(u);
                if let Ok(Some(dg)) = gf.glyph(u) {
                    if !gf.real_has(u) {
                        // 凡由 derived 合成出的字形，strokes 坐标必须全部有限且偶数对齐
                        prop_assert_eq!(dg.coords.len(), dg.types.len() * 2);
                        for s in dg.strokes() {
                            for (x, y) in s {
                                prop_assert!(x.is_finite() && y.is_finite());
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn fuzz_glyph_strokes_handles_mismatched_lengths(
        ch in any::<u16>(),
        coords in prop::collection::vec(any::<f32>(), 0..40),
        types in prop::collection::vec(any::<u8>(), 0..30),
    ) {
        let g = Glyph { ch, coords, types };
        let _ = g.strokes();
    }

    #[test]
    fn fuzz_shp_inspect_import_and_export_never_panic_or_loop(
        raw_bytes in prop::collection::vec(any::<u8>(), 0..512),
        is_big in any::<bool>(),
        is_ext in any::<bool>(),
        lx in -10i32..=300,
        ly in -10i32..=300,
        slider in -20i32..=120,
        blocks in prop::collection::vec(
            (
                prop_oneof![
                    Just("*00041".to_string()),
                    Just("*05341".to_string()),
                    Just("*65".to_string()),
                    Just("*0B0A1".to_string()),
                    Just("*08140".to_string()),
                ],
                prop::collection::vec(-300i32..=300, 0..32),
            ),
            0..6
        ),
    ) {
        let _ = inspect_shp(&raw_bytes);
        let _ = shp_to_gfont(&raw_bytes, &ShpImportOptions::default());

        let mut shp_txt = String::new();
        if is_big {
            shp_txt.push_str("*BIGFONT 10,1,081,0FE\n");
        }
        shp_txt.push_str("*0,5,FuzzFont\n");
        shp_txt.push_str(&format!("{lx},0,2,{ly},{},0\n", if is_ext { 2 } else { 0 }));
        for (hdr, toks) in &blocks {
            shp_txt.push_str(&format!("{hdr},{},g\n", toks.len() + 1));
            let body: Vec<String> = toks
                .iter()
                .map(|&t| {
                    if t < 0 {
                        format!("-0{:X}", t.unsigned_abs())
                    } else if t % 3 == 0 {
                        format!("0{t:X}")
                    } else {
                        t.to_string()
                    }
                })
                .collect();
            shp_txt.push_str(&body.join(","));
            shp_txt.push_str(",0\n");
        }

        let _ = inspect_shp(shp_txt.as_bytes());
        let opts = ShpImportOptions {
            baseline_slider: slider,
            ..ShpImportOptions::default()
        };
        if let Ok(imported) = shp_to_gfont(shp_txt.as_bytes(), &opts) {
            let mut gf = GFont::from_bytes(imported.gfont_bytes).expect("imported gfont must parse");
            let glyphs = gf.glyphs().expect("imported glyphs must decode");
            for g in &glyphs {
                prop_assert_eq!(g.coords.len(), g.types.len() * 2);
                for &c in &g.coords {
                    prop_assert!(c.is_finite(), "non-finite SHP glyph coord: {c}");
                }
            }
            let exported = gfont_to_shp(
                &mut gf,
                &ShpExportOptions {
                    target_size: 96,
                    baseline_slider: slider,
                },
            )
            .expect("gfont_to_shp must succeed");
            let round = shp_to_gfont(&exported.shp_bytes, &ShpImportOptions::default())
                .expect("round-trip shp_to_gfont must succeed");
            let _ = GFont::from_bytes(round.gfont_bytes).expect("round-trip gfont must parse");
        }
    }
}
