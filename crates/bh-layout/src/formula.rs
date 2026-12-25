//! 公式用手写字写出来：位置由 `bh-formula` 排，字母、数字、汉字从手写字体里取。

use bh_config::template::Element;
use bh_formula::{hand::Hand, Formula};
use bh_gcode::Path;

use crate::layout::Ctx;
use crate::{geom, morph};

/// 手写公式的设置，存在公式元素的 `hand`、`handFont`、`wobble` 里；没有 `hand` 的是印刷体（旧文件都是）。
#[derive(Debug, Clone, PartialEq)]
pub struct HandSet {
    pub fonts: Vec<String>,
    /// 分数线、根号等的起伏，0～100。
    pub wobble: f64,
}

pub const WOBBLE: f64 = 40.0;

impl HandSet {
    pub fn read(el: &Element) -> Option<HandSet> {
        let e = &el.extra;
        e.get("hand").and_then(|v| v.as_bool()).filter(|b| *b)?;
        Some(HandSet {
            fonts: e.get("handFont").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect()).unwrap_or_default(),
            wobble: e.get("wobble").and_then(|v| v.as_f64()).filter(|v| v.is_finite()).unwrap_or(WOBBLE).clamp(0.0, 100.0),
        })
    }
}

/// 排一条公式；`hand` 为空时是印刷体。
pub fn outline(ctx: &mut Ctx, latex: &str, size_mm: f64, hand: Option<&HandSet>) -> Result<Formula, String> {
    let Some(h) = hand else { return bh_formula::outline_mm(latex, size_mm) };
    let names = ctx.fonts.resolve_missing(&h.fonts);
    let mut ids: Vec<usize> = names.iter().filter_map(|n| ctx.fonts.load(n)).collect();
    if ids.is_empty() {
        let first = ctx.fonts.file_names().next();
        ids.extend(first.and_then(|n| ctx.fonts.load(&n)));
    }
    let mut r = ctx.rng.jb.clone();
    let seed = r.next_long() as u64;
    let mut n = 0i64;
    let mut glyph = |c: char| {
        let u = u16::try_from(c as u32).ok()?;
        n += 1;
        let k = r.next_int(ids.len().max(1) as i32) as usize;
        let (tilt, t) = (ctx.fs.random_rotate.as_deref().map_or((0.0, 0.0), |v| if let [a, b, ..] = *v { (a, b) } else { (0.0, 0.0) }), r.next_float());
        for i in 0..ids.len() {
            let id = ids[(k + i) % ids.len()];
            let (size, cur) = (ctx.fonts.font(id).size as f32, ctx.fonts.font(id).cursive());
            let Some(mut p) = ctx.fonts.font(id).glyph_path(u).filter(|p| !p.is_empty()) else { continue };
            geom::rotate_about(&mut p, (tilt.0 + (tilt.1 - tilt.0) * t).clamp(-6.0, 6.0), 0.0, 0.0);
            morph::glyph(ctx, &mut p, size, true, cur, n);
            return Some(strokes(&p));
        }
        None
    };
    bh_formula::hand_mm(latex, size_mm, Hand { glyph: &mut glyph, wobble: h.wobble, seed })
}

fn strokes(p: &Path) -> Vec<Vec<(f64, f64)>> {
    let mut v: Vec<Vec<(f64, f64)>> = Vec::new();
    for (t, x, y) in p.iter() {
        if t == bh_gcode::MOVE || v.is_empty() {
            v.push(Vec::new());
        }
        v.last_mut().unwrap().push((x as f64, y as f64));
    }
    v
}
