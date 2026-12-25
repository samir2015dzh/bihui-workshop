//! 单元测试用的小字库：每个字都是同样大小的方框（字号 100，宽 80），排出来每个字一样宽，好算断行位置。
//! 字库文件写在项目 target 目录下（不写系统临时目录）。

use std::path::PathBuf;

use bh_gfont::{write_v4, FontKind, Glyph, Header, DEFAULT_MAKER};

/// 建一个只含 `chars` 这些字的字库目录，返回目录（里面一个 `test.gfont`）。
pub(crate) fn font_dir(tag: &str, chars: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/bhl-test-fonts")
        .join(format!("{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut units: Vec<u16> = chars.encode_utf16().collect();
    units.sort_unstable();
    units.dedup();
    let glyphs: Vec<Glyph> = units
        .into_iter()
        .map(|ch| Glyph { ch, coords: vec![0.0, -80.0, 80.0, -80.0, 80.0, 0.0, 0.0, 0.0], types: vec![0, 1, 1, 1] })
        .collect();
    let hdr = Header {
        version: 4,
        e: DEFAULT_MAKER.into(),
        kind: FontKind::Chinese2500,
        name: "方框体".into(),
        author: "单元测试".into(),
        c: String::new(),
        size: 100,
        glyph_count: glyphs.len() as i32,
        n: String::new(),
        o: String::new(),
    };
    std::fs::write(dir.join("test.gfont"), write_v4(&hdr, &glyphs).unwrap()).unwrap();
    dir
}
