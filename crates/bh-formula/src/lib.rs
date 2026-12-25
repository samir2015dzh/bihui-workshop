//! 公式排版引擎：LaTeX 数学子集 → OpenType MATH 排版 → 闭合轮廓折线（毫米）。
//!
//! 运行时从系统字体目录只读加载 Cambria Math（中文回退至宋体），输出单位为毫米，
//! 原点位于公式左上角，y 轴向下，`size_mm` 为 1em 的毫米尺寸，曲线按 0.05 像素展平。

pub mod chem;
pub mod font;
pub mod hand;
pub mod layout;
pub mod library;
pub mod parse;

use font::Seg;
use hand::{Hand, Rng, P};
use layout::{Kind, Layout};
use parse::Style;

/// 排好的公式。
#[derive(Debug, Clone)]
pub struct Formula {
    /// 折线（毫米，左上角原点，y 向下）。
    pub paths: Vec<Vec<[f64; 2]>>,
    /// 宽、高（毫米）。
    pub width: f64,
    pub height: f64,
    /// 基线离上边多远（毫米）：夹在文字里时照它对齐。
    pub baseline: f64,
}

/// 1mm 约 2.83pt（也是像素和毫米的换算）。
pub const PT_PER_MM: f64 = 2.83;

/// 四周留白（em）。原实现四周实测约 1.5~2.5mm（8mm 字号），留同样的白，
/// 公式放到页面上的位置才和原实现基本重合。
pub const PAD_EM: f64 = 0.2;

/// 排版并取轮廓。字号不是有限正数、公式为空、语法错误、系统里没有 Cambria Math 时返回错误。
pub fn outline_mm(latex: &str, size_mm: f64) -> Result<Formula, String> {
    render(latex, size_mm, None)
}

/// 手写版：位置和大小同 [`outline_mm`]，字形换成单线笔画。
pub fn hand_mm(latex: &str, size_mm: f64, hand: Hand) -> Result<Formula, String> {
    render(latex, size_mm, Some(hand))
}

fn render(latex: &str, size_mm: f64, mut hand: Option<Hand>) -> Result<Formula, String> {
    if !size_mm.is_finite() || size_mm <= 0.0 || size_mm > 10_000.0 {
        return Err(format!("字号必须为合理正数（毫米）：{size_mm}"));
    }
    if latex.trim().is_empty() {
        return Err("公式是空的".into());
    }
    let fonts = font::fonts().ok_or("系统里没有 Cambria Math 字体（C:\\Windows\\Fonts\\cambria.ttc）")?;
    let nodes = parse::parse(latex)?;
    let b = Layout { f: fonts }.list(&nodes, Style::D, false)?;
    let tol = 0.05 / (size_mm * PT_PER_MM); // em
    let mut lines = Vec::new();
    match &mut hand {
        None => draw(fonts, &b.items, (0.0, 0.0), tol, &mut lines),
        Some(h) => {
            let mut r = Rng(h.seed);
            draw_hand(fonts, &b.items, (0.0, 0.0), tol, h, &mut r, &mut lines);
        }
    }
    let to_mm = |(x, y): P| [(x + PAD_EM) * size_mm, (b.h - y + PAD_EM) * size_mm];
    Ok(Formula {
        paths: lines.into_iter().map(|l| l.into_iter().map(to_mm).collect()).collect(),
        width: (b.w.max(0.0) + 2.0 * PAD_EM) * size_mm,
        baseline: (b.h + PAD_EM) * size_mm,
        height: ((b.h + b.d).max(0.0) + 2.0 * PAD_EM) * size_mm,
    })
}

/// 印刷版折线，单位 em，y 向上。
fn draw(fonts: &font::Fonts, items: &[layout::Item], o: P, tol: f64, out: &mut Vec<Vec<P>>) {
    for it in items {
        let (ix, iy) = (o.0 + it.x, o.1 + it.y);
        match &it.kind {
            Kind::Char { items, .. } => draw(fonts, items, (ix, iy), tol, out),
            Kind::Rule { w, h } => {
                if *w > 0.0 && *h > 0.0 {
                    out.push(vec![(ix, iy), (ix + w, iy), (ix + w, iy + h), (ix, iy + h), (ix, iy)]);
                }
            }
            Kind::Line { dx, dy } => out.push(vec![(ix, iy), (ix + dx, iy + dy)]),
            Kind::Glyph { font, gid, scale, sx, sy } => {
                let tr = |x: f64, y: f64| (ix + x * scale * sx, iy + y * scale * sy);
                for contour in fonts.outline(*font, *gid) {
                    let mut pts: Vec<P> = Vec::new();
                    let mut cur = (0.0, 0.0);
                    for s in contour {
                        match s {
                            Seg::Move(x, y) | Seg::Line(x, y) => {
                                cur = tr(x, y);
                                pts.push(cur);
                            }
                            Seg::Quad(x1, y1, x, y) => {
                                let (c1, e) = (tr(x1, y1), tr(x, y));
                                // 二次曲线升成三次
                                let c1a = (cur.0 + 2.0 / 3.0 * (c1.0 - cur.0), cur.1 + 2.0 / 3.0 * (c1.1 - cur.1));
                                let c2a = (e.0 + 2.0 / 3.0 * (c1.0 - e.0), e.1 + 2.0 / 3.0 * (c1.1 - e.1));
                                flatten_cubic(cur, c1a, c2a, e, tol, 0, &mut pts);
                                cur = e;
                            }
                            Seg::Cubic(x1, y1, x2, y2, x, y) => {
                                let (c1, c2, e) = (tr(x1, y1), tr(x2, y2), tr(x, y));
                                flatten_cubic(cur, c1, c2, e, tol, 0, &mut pts);
                                cur = e;
                            }
                        }
                    }
                    if pts.len() >= 2 {
                        if pts.first() != pts.last() {
                            pts.push(pts[0]);
                        }
                        out.push(pts);
                    }
                }
            }
        }
    }
}

fn bounds<'a>(it: impl Iterator<Item = &'a P>) -> Option<(P, P)> {
    let (lo, hi) = it.fold(((f64::MAX, f64::MAX), (f64::MIN, f64::MIN)), |(a, b), p| ((a.0.min(p.0), a.1.min(p.1)), (b.0.max(p.0), b.1.max(p.1))));
    (lo.0 <= hi.0).then_some((lo, hi))
}

/// 手写版折线：每个字符落在印刷字形的外框里，所以上下标不会叠到一起。
fn draw_hand(fonts: &font::Fonts, items: &[layout::Item], o: P, tol: f64, h: &mut Hand, r: &mut Rng, out: &mut Vec<Vec<P>>) {
    let amp = h.wobble.clamp(0.0, 100.0) / 100.0 * 0.035;
    for it in items {
        let (ix, iy) = (o.0 + it.x, o.1 + it.y);
        match &it.kind {
            Kind::Rule { w, h } => {
                let l = if w >= h { [(ix, iy + h / 2.0), (ix + w, iy + h / 2.0)] } else { [(ix + w / 2.0, iy + h), (ix + w / 2.0, iy)] };
                out.push(hand::wobble(&l, amp, r));
            }
            Kind::Line { dx, dy } => out.push(hand::wobble(&[(ix, iy), (ix + dx, iy + dy)], amp, r)),
            Kind::Char { c, items } => {
                let mut ink = Vec::new();
                draw(fonts, items, (ix, iy), tol, &mut ink);
                let Some((lo, hi)) = bounds(ink.iter().flatten()) else { continue };
                let (w, ht) = (hi.0 - lo.0, hi.1 - lo.1);
                let c = hand::plain(*c);
                if let Some(v) = hand::strokes(c, w, ht) {
                    for s in v {
                        let s: Vec<P> = s.into_iter().map(|p| (lo.0 + p.0 * w, lo.1 + p.1 * ht)).collect();
                        out.push(hand::wobble(&s, amp * 0.7, r));
                    }
                    continue;
                }
                let g = (h.glyph)(c).filter(|g| g.iter().any(|s| s.len() > 1));
                let Some((g, (a, b))) = g.and_then(|g| bounds(g.iter().flatten()).map(|q| (g, q))) else {
                    out.append(&mut ink);
                    continue;
                };
                let (gw, gh) = ((b.0 - a.0).max(1e-9), (b.1 - a.1).max(1e-9));
                let k = (ht / gh).min(w * 1.12 / gw);
                let (cx, cy) = ((lo.0 + hi.0) / 2.0, (lo.1 + hi.1) / 2.0);
                for s in g.into_iter().filter(|s| s.len() > 1) {
                    out.push(s.into_iter().map(|p| (cx + (p.0 - (a.0 + b.0) / 2.0) * k, cy - (p.1 - (a.1 + b.1) / 2.0) * k)).collect());
                }
            }
            Kind::Glyph { .. } => draw(fonts, std::slice::from_ref(it), o, tol, out),
        }
    }
}

fn dist_sq_to_segment(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let l = dx * dx + dy * dy;
    let t = if l == 0.0 { 0.0 } else { (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / l).clamp(0.0, 1.0) };
    let (qx, qy) = (a.0 + t * dx, a.1 + t * dy);
    (p.0 - qx).powi(2) + (p.1 - qy).powi(2)
}

/// 三次曲线二分展平：两个控制点到弦的距离都小于 `tol` 就输出终点。
fn flatten_cubic(p0: (f64, f64), p1: (f64, f64), p2: (f64, f64), p3: (f64, f64), tol: f64, level: u32, out: &mut Vec<(f64, f64)>) {
    let flat = dist_sq_to_segment(p1, p0, p3).max(dist_sq_to_segment(p2, p0, p3));
    if level >= 10 || flat < tol * tol {
        out.push(p3);
        return;
    }
    let mid = |a: (f64, f64), b: (f64, f64)| ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
    let (a, b, c) = (mid(p0, p1), mid(p1, p2), mid(p2, p3));
    let (d, e) = (mid(a, b), mid(b, c));
    let m = mid(d, e);
    flatten_cubic(p0, a, d, m, tol, level + 1, out);
    flatten_cubic(m, e, c, p3, tol, level + 1, out);
}

#[cfg(test)]
mod round3_tests {
    use super::*;

    #[test]
    fn negative_kerning_formula_clamps_dimensions_non_negative() {
        let f = outline_mm(r"\!\!\!", 8.0).expect("negative spaces should succeed");
        assert!(f.width >= 0.0, "width must be >= 0, got {}", f.width);
        assert!(f.height >= 0.0, "height must be >= 0, got {}", f.height);
    }
    #[test]
    fn array_lines_are_drawn() {
        let strokes = |s: &str| outline_mm(s, 8.0).unwrap().paths.len();
        let plain = strokes(r"\begin{array}{ccc}1&2&3\\4&5&6\end{array}");
        assert_eq!(strokes(r"\begin{array}{cc|c}1&2&3\\4&5&6\end{array}"), plain + 1);
        assert_eq!(strokes(r"\begin{array}{|cc|c|}\hline 1&2&3\\\hline 4&5&6\\\hline\end{array}"), plain + 6);
    }
}
