//! 新变形和连笔：关着时输出不变，开着时不越界；连笔对照图用 `--ignored` 单独出。

use bh_config::model::{FontsSetData, Morph, PageInfo};
use bh_config::DefaultConfig;
use bh_gcode::Path;
use bh_layout::fontlib::FontLib;
use bh_layout::layout::{layout, Ctx};
use bh_layout::rng::Rngs;

fn fonts() -> Option<FontLib> {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../app/gcodeFonts");
    FontLib::open(dir).ok().filter(|l| l.file_names().next().is_some())
}

fn run(lib: &mut FontLib, font: &str, text: &str, m: Option<Morph>, seed: i64) -> Vec<Path> {
    let d = DefaultConfig::default();
    let mut fs = FontsSetData::defaults(&d);
    fs.morph = m;
    let mut pi = PageInfo::defaults(&d);
    (pi.page_width, pi.page_height, pi.line_gap, pi.line_num, pi.space, pi.font_size) = (180.0, 60.0, 10.0, 0, 1.0, 100.0);
    pi.font_path = Some(vec![font.into()]);
    pi.font_chance = Some(vec![20]);
    let mut rng = Rngs::with_seed(seed);
    let mut out = Vec::new();
    layout(&mut Ctx { fonts: lib, rng: &mut rng, fs: &fs, dpi: 96 }, text, &pi, &mut out, 0.0);
    out
}

#[test]
fn off_is_identical_and_every_kind_changes_something() {
    let Some(mut lib) = fonts() else { return };
    let text = "春风十里扬州路，卷上珠帘总不如。\n国国国国中中";
    let Some(f) = lib.file_names().next() else { return };
    let f = f.as_str();
    let base = run(&mut lib, f, text, None, 5);
    assert!(!base.is_empty());
    assert_eq!(run(&mut lib, f, text, Some(Morph::default()), 5), base);
    let on = |g: fn(&mut Morph)| {
        let mut m = Morph::default();
        g(&mut m);
        m
    };
    let kinds: [(&str, Morph); 7] = [
        ("slant", on(|m| m.slant = [-8.0, 8.0])),
        ("wave", on(|m| m.wave = 100.0)),
        ("lines", on(|m| m.lines = 100.0)),
        ("bend", on(|m| m.bend = 100.0)),
        ("ends", on(|m| m.ends = 100.0)),
        ("link", on(|m| (m.link, m.link_all) = (5, true))),
        ("corner", on(|m| m.corner = 8)),
    ];
    for (name, m) in kinds {
        let a = run(&mut lib, f, text, Some(m.clone()), 5);
        assert_eq!(a.len(), base.len(), "{name}");
        assert!(a != base, "{name}");
        assert!(a == run(&mut lib, f, text, Some(m.clone()), 5), "{name} 同一个种子要一样");
        assert!(a != run(&mut lib, f, text, Some(m), 6), "{name} 换种子要不一样");
        // 同一个点最多挪开小半个字
        let h = 10.0 / 25.4 * 96.0;
        for (p, q) in a.iter().zip(&base) {
            let (r, s) = (bh_layout::geom::bounds(p), bh_layout::geom::bounds(q));
            assert!((r.b - s.b).abs() < h * 0.4 && (r.d - s.d).abs() < h * 0.4 && (r.a - s.a).abs() < h * 2.5, "{name} {r:?} {s:?}");
        }
    }
}

/// 对照图的数据：五款字体、常用字、各档连笔。
#[test]
#[ignore]
fn link_sheet() {
    let mut lib = fonts().unwrap();
    let names: Vec<String> = lib.file_names().collect();
    let mut rep = String::new();
    for n in &names {
        let Some(id) = lib.load(n) else { continue };
        let f = lib.font(id);
        // 笔顺抽查：每笔的起点位置要按写字顺序来
        let starts = |f: &mut bh_layout::fontlib::Font, c: char| {
            f.glyph_path(c as u16).map(|p| p.iter().filter(|q| q.0 == 0).map(|q| (q.1, q.2)).collect::<Vec<_>>()).unwrap_or_default()
        };
        let mut ok = Vec::new();
        for (c, by_x) in [('三', false), ('川', true), ('二', false), ('小', false), ('八', true), ('言', false), ('主', false), ('州', true)] {
            let s = starts(f, c);
            if c != '小' && s.len() >= 2 {
                ok.push(s.windows(2).filter(|w| if by_x { w[1].0 > w[0].0 } else { w[1].1 > w[0].1 }).count() as f32 / (s.len() - 1) as f32);
            }
        }
        rep += &format!("{n}\t{}\t{:.2}\n", f.cursive(), ok.iter().sum::<f32>() / ok.len().max(1) as f32);
    }
    let text = "的一是在不了有和人这中大为上个国我以要他时来用们生到作地于出就分对成会可主发年动";
    let mut out = String::new();
    for f in std::env::var("BH_FONTS").unwrap_or_default().split(',').filter(|s| !s.is_empty()) {
        for (l, c) in [(0, 0), (2, 0), (3, 3), (4, 6)] {
            let m = Morph { link: l, corner: c, ..Default::default() };
            out += &format!("# {f} {l} {c}\n");
            for p in run(&mut lib, f, text, Some(m), 3) {
                let pts: Vec<String> = p.iter().enumerate().map(|(i, q)| format!("{},{:.1},{:.1},{}", q.0, q.1, q.2, p.joins.contains(&(i as u32)) as u8)).collect();
                out += &(pts.join(" ") + "\n");
            }
        }
    }
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/tmp");
    std::fs::write(format!("{dir}/link-fonts.txt"), rep).unwrap();
    std::fs::write(format!("{dir}/link-sheet.txt"), out).unwrap();
}
