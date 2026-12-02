//! 文档树 → 路径（）。
//!
//! 每个图形元素出一条路径（`<path>` 的多个子路径留在同一条里）。变换：从外到内把
//! 祖先 `<g>`/`<use>` 和图形自己的 `transform` 依次 `concatenate`，作用在展平后的点上。
//! 最后按根 `<svg>` 的 `width`/`viewBox` 整体缩放，再逐条做 RDP 简化。

use crate::affine::Affine;
use crate::jpath::{Builder, Path};
use crate::numparse::{unit_factor, Length};
use crate::svgtree::{Cmd, Document, Kind};
use crate::Error;

/// 曲线展平步长（`h` 构造时固定 0.005，圆也是 0.005）。
const STEP: f32 = 0.005;

struct Walker<'d> {
    doc: &'d Document,
    dpi: f32,
    stack: Vec<Affine>,
    out: Vec<Path>,
    depth: usize,
    visited: usize,
}

pub fn document_paths(doc: &Document, dpi: f32, simplify: f32) -> Result<Vec<Path>, Error> {
    let root = doc.root.ok_or_else(|| Error::Parse("SVG document is empty".into()))?;
    let mut w = Walker { doc, dpi, stack: Vec::new(), out: Vec::new(), depth: 0, visited: 0 };
    w.node(root)?;
    let mut paths = w.out;
    if let Kind::Svg { width, height, view_box } = &doc.nodes[root].kind {
        if let Some(vb) = view_box {
            if vb[2] == 0.0 || vb[3] == 0.0 {
                return Ok(Vec::new());
            }
        }
        if width.is_some() || height.is_some() {
            let mut k = 1.0f32;
            if let Some(vb) = view_box {
                // r.a()：q(minx, miny, minx+w, miny+h)，宽高再相减回来
                let q = [vb[0], vb[1], vb[0] + vb[2], vb[1] + vb[3]];
                let vw = q[2] - q[0];
                let vh = q[3] - q[1];
                if !vw.is_finite() || !vh.is_finite() || vw <= 0.0 || vh <= 0.0 {
                    return Ok(Vec::new());
                }
                k = match width {
                    Some(w) => w.value / vw,
                    None => height.unwrap().value / vh,
                };
            }
            let unit = width.or(*height).map(|l: Length| l.unit).unwrap();
            let s = unit_factor(unit, dpi) * k;
            if !s.is_finite() {
                return Ok(Vec::new());
            }
            for p in &mut paths {
                p.scale(s, s);
            }
        }
    }
    if simplify.is_finite() && simplify > 0.0 {
        for p in &mut paths {
            p.simplify(simplify);
        }
    }
    Ok(paths)
}

impl<'d> Walker<'d> {
    fn node(&mut self, i: usize) -> Result<(), Error> {
        self.visited += 1;
        if self.visited > 500_000 || self.out.len() > 200_000 {
            return Err(Error::Parse("SVG 元素或 <use> 展开数量超出上限".into()));
        }
        self.depth += 1;
        if self.depth > 256 {
            // 标准 这里会栈溢出（<use> 互相引用）
            return Err(Error::Parse("元素嵌套或 <use> 引用太深".into()));
        }
        let n = &self.doc.nodes[i];
        let r = match &n.kind {
            Kind::Svg { .. } => self.children(i),
            Kind::Use { href } => self.use_ref(i, href.as_deref()),
            Kind::Defs => Ok(()),
            Kind::Group => self.group(i),
            Kind::Text => Ok(()),
            _ => self.shape(i),
        };
        self.depth -= 1;
        r
    }

    fn children(&mut self, i: usize) -> Result<(), Error> {
        for &c in &self.doc.nodes[i].children {
            self.node(c)?;
        }
        Ok(())
    }

    /// `a(D_u)`
    fn group(&mut self, i: usize) -> Result<(), Error> {
        let t = self.doc.nodes[i].transform;
        if let Some(t) = t {
            self.stack.push(t);
        }
        let r = self.children(i);
        if t.is_some() {
            self.stack.pop();
        }
        r
    }

    /// `a(aC_u)`：`<use>` 的 x/y/width/height 原版不管，只认 transform。
    fn use_ref(&mut self, i: usize, href: Option<&str>) -> Result<(), Error> {
        let href = href.ok_or_else(|| Error::Parse("<use> 缺少 href".into()))?;
        let mut chars = href.chars();
        if chars.next().is_none() {
            return Err(Error::Parse("<use> 的 href 是空的".into()));
        }
        let target = match self.doc.find_id(chars.as_str()) {
            Some(t) => t,
            None => return Ok(()),
        };
        let t = self.doc.nodes[i].transform;
        if let Some(t) = t {
            self.stack.push(t);
        }
        let r = match &self.doc.nodes[target].kind {
            Kind::Group | Kind::Defs | Kind::Use { .. } => self.group(target),
            Kind::Text => Ok(()),
            _ => self.shape(target),
        };
        if t.is_some() {
            self.stack.pop();
        }
        r
    }

    fn len(&self, l: &Option<Length>) -> Option<f32> {
        l.as_ref().map(|l| l.to_user(self.dpi))
    }

    fn need(&self, l: &Option<Length>, what: &str) -> Result<f32, Error> {
        self.len(l).ok_or_else(|| Error::Parse(format!("{what} 缺少必需的属性")))
    }

    /// `b(al)`
    fn shape(&mut self, i: usize) -> Result<(), Error> {
        let n = &self.doc.nodes[i];
        let mut b = Builder::new();
        let mm = |_| Error::Parse("missing initial moveto in path definition".into());
        match &n.kind {
            Kind::Path(d) => {
                let d = d.as_ref().ok_or_else(|| Error::Parse("<path> 缺少 d".into()))?;
                for c in d {
                    match *c {
                        Cmd::Move(x, y) => b.move_to(x, y),
                        Cmd::Line(x, y) => b.line_to(x, y).map_err(mm)?,
                        Cmd::Cubic(a, bb, c2, d2, e, f) => b.cubic_to(a, bb, c2, d2, e, f, STEP).map_err(mm)?,
                        Cmd::Quad(a, bb, c2, d2) => b.quad_to(a, bb, c2, d2, STEP).map_err(mm)?,
                        Cmd::Arc { rx, ry, rot, large, sweep, x, y } => {
                            b.arc_to(rx, ry, rot, large, sweep, x, y, STEP).map_err(mm)?
                        }
                        Cmd::Close => b.close().map_err(mm)?,
                    }
                }
            }
            Kind::Line { x1, y1, x2, y2 } => {
                if let (Some(a), Some(bb), Some(c), Some(d)) = (self.len(x1), self.len(y1), self.len(x2), self.len(y2)) {
                    b.move_to(a, bb);
                    b.line_to(c, d).map_err(mm)?;
                }
            }
            Kind::Ellipse { cx, cy, rx, ry } => {
                let (a, bb) = (self.need(cx, "<ellipse>")?, self.need(cy, "<ellipse>")?);
                let (c, d) = (self.need(rx, "<ellipse>")?, self.need(ry, "<ellipse>")?);
                b.ellipse(a, bb, c, d, STEP);
            }
            Kind::Rect { x, y, w, h } => {
                if let (Some(a), Some(bb), Some(c), Some(d)) = (self.len(x), self.len(y), self.len(w), self.len(h)) {
                    b.rect(a, bb, c, d);
                }
            }
            Kind::Poly(p) => {
                let p = p.as_ref().ok_or_else(|| Error::Parse("<polyline>/<polygon> 缺少 points".into()))?;
                if p.is_empty() {
                    return Err(Error::Parse("<polyline>/<polygon> 的 points 是空的".into()));
                }
                b.polyline(p);
            }
            Kind::Circle { cx, cy, r } => {
                let (a, bb, c) = (self.need(cx, "<circle>")?, self.need(cy, "<circle>")?, self.need(r, "<circle>")?);
                b.ellipse(a, bb, c, c, STEP);
            }
            _ => {}
        }
        let mut path = b.path;
        if !path.xy.is_empty() {
            let own = n.transform;
            if let Some(t) = own {
                self.stack.push(t);
            }
            let mut m = Affine::identity();
            for t in &self.stack {
                m.concatenate(t);
            }
            path.transform(&m);
            self.out.push(path);
            if own.is_some() {
                self.stack.pop();
            }
        }
        Ok(())
    }
}
