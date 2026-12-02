//! 公式排版引擎：LaTeX 数学子集 → OpenType MATH 排版 → 闭合轮廓折线（毫米）。
//!
//! 运行时从系统字体目录只读加载 Cambria Math（中文回退至宋体），输出单位为毫米，
//! 原点位于公式左上角，y 轴向下，`size_mm` 为 1em 的毫米尺寸，曲线按 0.05 像素展平。

pub mod font;
pub mod layout;
pub mod parse;

use font::Seg;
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
}

/// 1mm 约 2.83pt（也是像素和毫米的换算）。
pub const PT_PER_MM: f64 = 2.83;

/// 四周留白（em）。原实现四周实测约 1.5~2.5mm（8mm 字号），留同样的白，
/// 公式放到页面上的位置才和 原实现基本重合。
pub const PAD_EM: f64 = 0.2;

/// 排版并取轮廓。字号不是有限正数、公式为空、语法错误、系统里没有 Cambria Math 时返回错误。
pub fn outline_mm(latex: &str, size_mm: f64) -> Result<Formula, String> {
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
    let mut paths = Vec::new();
    let to_mm = |x: f64, y: f64| [(x + PAD_EM) * size_mm, (b.h - y + PAD_EM) * size_mm];
    for it in &b.items {
        match &it.kind {
            Kind::Rule { w, h } => {
                if *w > 0.0 && *h > 0.0 {
                    let (x0, y0, x1, y1) = (it.x, it.y, it.x + w, it.y + h);
                    paths.push(vec![to_mm(x0, y0), to_mm(x1, y0), to_mm(x1, y1), to_mm(x0, y1), to_mm(x0, y0)]);
                }
            }
            Kind::Line { dx, dy } => {
                paths.push(vec![to_mm(it.x, it.y), to_mm(it.x + dx, it.y + dy)]);
            }
            Kind::Glyph { font, gid, scale, sx, sy } => {
                let tr = |x: f64, y: f64| (it.x + x * scale * sx, it.y + y * scale * sy);
                for contour in fonts.outline(*font, *gid) {
                    let mut pts: Vec<(f64, f64)> = Vec::new();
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
                        paths.push(pts.into_iter().map(|(x, y)| to_mm(x, y)).collect());
                    }
                }
            }
        }
    }
    Ok(Formula {
        paths,
        width: (b.w.max(0.0) + 2.0 * PAD_EM) * size_mm,
        height: ((b.h + b.d).max(0.0) + 2.0 * PAD_EM) * size_mm,
    })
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
}
