//! 文档树 → 路径（）。
//!
//! 每个图形元素出一条路径（`<path>` 的多个子路径留在同一条里）。变换：从外到内把
//! 祖先 `<g>`/`<use>` 和图形自己的 `transform` 依次 `concatenate`，作用在展平后的点上。
//! 最后按根 `<svg>` 的 `width`/`viewBox` 整体缩放，再逐条做 RDP 简化。

use crate::affine::Affine;
use crate::jpath::{Builder, Path};
use crate::numparse::{unit_factor, Length, Unit};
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
    /// 出了多少个点。
    points: usize,
    /// 填充、描边有没有颜色，跟着遍历继承。
    paint: [bool; 2],
    /// 看不见的图形（不填充也不描边）跳过；跳过了几个。
    skip: bool,
    skipped: usize,
    /// `visibility`：子元素可以改回来，所以跟着遍历继承。
    visible: bool,
}

/// 一份 SVG 最多展开成多少个点（约 400 MB）。一段曲线约 200 个点，正常的描图几十万到几百万。
const MAX_POINTS: usize = 40_000_000;

pub fn document_paths(doc: &Document, dpi: f32, simplify: f32) -> Result<Vec<Path>, Error> {
    let root = doc.root.ok_or_else(|| Error::Parse("SVG document is empty".into()))?;
    let run = |skip: bool| {
        let mut w = Walker { doc, dpi, stack: Vec::new(), out: Vec::new(), depth: 0, visited: 0, points: 0, paint: [true, false], skip, skipped: 0, visible: true };
        w.node(root).map(|_| (w.out, w.skipped))
    };
    // 图标库常带一个看不见的底框（`fill="none"`、没描边）：不写。整份都看不见时多半是颜色写在别处，照样画
    let mut paths = match run(!doc.paint_unsure)? {
        (p, n) if p.is_empty() && n > 0 => run(false)?.0,
        (p, _) => p,
    };
    if let Kind::Svg { width, height, view_box } = &doc.nodes[root].kind {
        // 根上的 `width="100%"`、`em`/`ex` 换不成绝对尺寸（没有外层视口/字号可参照），
        // 原实现把 100% 当成 100 像素。这里视同没写，按 viewBox（或用户单位）的尺寸来。
        let absolute = |l: &Option<Length>| l.filter(|l| !matches!(l.unit, Unit::Percent | Unit::Em | Unit::Ex));
        let (width, height) = (&absolute(width), &absolute(height));
        if let Some(vb) = view_box {
            if vb[2] == 0.0 || vb[3] == 0.0 {
                return Ok(Vec::new());
            }
        }
        if width.is_some() || height.is_some() {
            // 没有 viewBox 时用户单位就是像素：`width="210mm"` 只说页面多大，不放大里面的图形
            let Some(vb) = view_box else { return finish(paths, simplify) };
            let k;
            {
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
    finish(paths, simplify)
}

fn finish(mut paths: Vec<Path>, simplify: f32) -> Result<Vec<Path>, Error> {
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
        if n.hidden {
            // `display="none"`：整棵都不画（隐藏的图层、参考线）
            self.depth -= 1;
            return Ok(());
        }
        let seen = self.visible;
        self.visible = n.visible.unwrap_or(seen);
        let paint = self.paint;
        self.inherit(i);
        let r = match &n.kind {
            Kind::Svg { .. } if n.parent.is_some() => self.nested(i),
            Kind::Svg { .. } => self.children(i),
            Kind::Use { .. } => self.use_ref(i),
            Kind::Defs => Ok(()),
            Kind::Group => self.group(i),
            Kind::Text => Ok(()),
            _ if !self.visible => Ok(()),
            _ => self.shape(i),
        };
        self.visible = seen;
        self.paint = paint;
        self.depth -= 1;
        r
    }

    /// 换成这个元素的填充、描边（没写的沿用外层）。
    fn inherit(&mut self, i: usize) {
        for (p, own) in self.paint.iter_mut().zip(self.doc.nodes[i].paint) {
            *p = own.unwrap_or(*p);
        }
    }

    fn children(&mut self, i: usize) -> Result<(), Error> {
        for &c in &self.doc.nodes[i].children {
            self.node(c)?;
        }
        Ok(())
    }

    /// 嵌在里面的 `<svg x y width height viewBox>`：先平移，再把 viewBox 缩放进去。
    fn nested(&mut self, i: usize) -> Result<(), Error> {
        let Kind::Svg { width, height, view_box } = &self.doc.nodes[i].kind else { return Ok(()) };
        let abs = |l: &Option<Length>| l.filter(|l| l.unit != Unit::Percent).map(|l| l.to_user(self.dpi));
        let (w, h) = (abs(width), abs(height));
        let [x, y] = self.doc.nodes[i].at;
        self.stack.push(Affine::translate_instance(x.to_user(self.dpi) as f64, y.to_user(self.dpi) as f64));
        let vb = view_box.and_then(|vb| symbol_view_box(vb, w, h, false));
        if let Some(t) = vb {
            self.stack.push(t);
        }
        let r = self.children(i);
        self.stack.truncate(self.stack.len() - 1 - usize::from(vb.is_some()));
        r
    }

    /// 遍历子元素。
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

    /// `a(aC_u)`：`<use>`。先套 use 自己的 transform，再按规范补一个 `translate(x, y)`（原实现不管 x/y）；
    /// 引用的是 `<symbol>` 时按组展开它的子元素，带 viewBox 的话再按 use 的 width/height 缩放进去。
    fn use_ref(&mut self, i: usize) -> Result<(), Error> {
        let Kind::Use { href, x, y, width, height } = &self.doc.nodes[i].kind else { return Ok(()) };
        // 没写指向谁的什么也不画
        let Some(href) = href.as_deref() else { return Ok(()) };
        let mut chars = href.chars();
        chars.next();
        let target = match self.doc.find_id(chars.as_str()) {
            Some(t) => t,
            None => return Ok(()),
        };
        let mut pushed = 0;
        if let Some(t) = self.doc.nodes[i].transform {
            self.stack.push(t);
            pushed += 1;
        }
        let (ux, uy) = (self.len(x).unwrap_or(0.0), self.len(y).unwrap_or(0.0));
        if ux != 0.0 || uy != 0.0 {
            self.stack.push(Affine::translate_instance(ux as f64, uy as f64));
            pushed += 1;
        }
        let paint = self.paint;
        self.inherit(target);
        let r = match &self.doc.nodes[target].kind {
            _ if self.doc.nodes[target].hidden => Ok(()),
            Kind::Group | Kind::Defs => self.group(target),
            Kind::Symbol { view_box, preserve_none } => {
                if let Some(vb) = view_box {
                    let (w, h) = (self.len(width), self.len(height));
                    if let Some(t) = symbol_view_box(*vb, w, h, *preserve_none) {
                        self.stack.push(t);
                        pushed += 1;
                    }
                }
                self.children(target)
            }
            // use 引用 use：走 node()，深度计数能挡住互相引用
            Kind::Use { .. } => self.node(target),
            Kind::Text | Kind::Svg { .. } => Ok(()),
            _ if !self.doc.nodes[target].visible.unwrap_or(self.visible) => Ok(()),
            _ => self.shape(target),
        };
        self.paint = paint;
        for _ in 0..pushed {
            self.stack.pop();
        }
        r
    }

    fn len(&self, l: &Option<Length>) -> Option<f32> {
        l.as_ref().map(|l| l.to_user(self.dpi))
    }

    /// 坐标没写就是 0（规范里的缺省值；很多工具写 0 时会省掉）。
    fn pos(&self, l: &Option<Length>) -> f32 {
        self.len(l).unwrap_or(0.0)
    }

    /// `b(al)`
    fn shape(&mut self, i: usize) -> Result<(), Error> {
        let n = &self.doc.nodes[i];
        if self.skip && self.paint == [false, false] {
            self.skipped += 1;
            return Ok(());
        }
        let mut b = Builder::new();
        let mm = |_| Error::Parse("missing initial moveto in path definition".into());
        match &n.kind {
            Kind::Path(d) => {
                // 没写 `d` 的不画，别的图形照常（浏览器也这样）
                for c in d.iter().flatten() {
                    if self.points + b.path.len() > MAX_POINTS {
                        return Err(Error::Parse("图形太复杂，展开后的点数超出上限".into()));
                    }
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
                let (a, bb, c, d) = (self.pos(x1), self.pos(y1), self.pos(x2), self.pos(y2));
                if (a, bb) != (c, d) {
                    b.move_to(a, bb);
                    b.line_to(c, d).map_err(mm)?;
                }
            }
            Kind::Ellipse { cx, cy, rx, ry } => {
                // 半径只写一个就两边一样；都没写不画
                if let Some((c, d)) = self.len(rx).or(self.len(ry)).zip(self.len(ry).or(self.len(rx))) {
                    b.ellipse(self.pos(cx), self.pos(cy), c, d, STEP);
                }
            }
            Kind::Rect { x, y, w, h, r } => {
                // 宽高都是百分比的是铺满画面的底色，不是要写的框
                let back = [w, h].iter().all(|l| l.is_some_and(|l| l.unit == Unit::Percent));
                if let (Some(c), Some(d), false) = (self.len(w), self.len(h), back) {
                    // 圆角只写一个方向就两边一样，最多到边长的一半
                    let [rx, ry] = [0, 1].map(|k| self.len(&r[k]).or(self.len(&r[1 - k])).unwrap_or(0.0));
                    b.rect(self.pos(x), self.pos(y), c, d, rx.min(c / 2.0), ry.min(d / 2.0), STEP);
                }
            }
            Kind::Poly { pts: Some(p), closed } => b.polyline(p, *closed),
            Kind::Poly { pts: None, .. } => {}
            Kind::Circle { cx, cy, r } => {
                if let Some(c) = self.len(r) {
                    b.ellipse(self.pos(cx), self.pos(cy), c, c, STEP);
                }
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
            self.points += path.len();
            if self.points > MAX_POINTS {
                return Err(Error::Parse("图形太复杂，展开后的点数超出上限".into()));
            }
            self.out.push(path);
            if own.is_some() {
                self.stack.pop();
            }
        }
        Ok(())
    }
}

/// symbol 的 viewBox → use 视口（宽高没写的那一边跟着另一边等比缩放；都没写只平移）。
/// preserveAspectRatio 默认 `xMidYMid meet`：取较小的缩放比并居中；`none` 两个方向各缩各的。
fn symbol_view_box(vb: [f32; 4], w: Option<f32>, h: Option<f32>, preserve_none: bool) -> Option<Affine> {
    let [minx, miny, vw, vh] = vb.map(|v| v as f64);
    if !(vw > 0.0 && vh > 0.0) {
        return None;
    }
    let (sx, sy, tx, ty) = match (w.map(|v| v as f64), h.map(|v| v as f64)) {
        (Some(w), Some(h)) if preserve_none => (w / vw, h / vh, 0.0, 0.0),
        (Some(w), Some(h)) => {
            let s = (w / vw).min(h / vh);
            (s, s, (w - vw * s) / 2.0, (h - vh * s) / 2.0)
        }
        (Some(w), None) => (w / vw, w / vw, 0.0, 0.0),
        (None, Some(h)) => (h / vh, h / vh, 0.0, 0.0),
        (None, None) => (1.0, 1.0, 0.0, 0.0),
    };
    if !(sx.is_finite() && sy.is_finite()) {
        return None;
    }
    let mut t = Affine::translate_instance(tx, ty);
    t.concatenate(&Affine::scale_instance(sx, sy));
    t.concatenate(&Affine::translate_instance(-minx, -miny));
    Some(t)
}

#[cfg(test)]
mod tests {
    use crate::font::FontLibrary;
    use crate::jpath::{bounds_of, Path};

    fn paths(svg: &str) -> Vec<Path> {
        crate::svg_pixel_paths(svg, 96, 0.0, &FontLibrary::new(&[])).unwrap()
    }

    fn bbox(p: &Path) -> [f32; 4] {
        bounds_of(std::slice::from_ref(p))
    }

    fn near(a: [f32; 4], b: [f32; 4]) -> bool {
        a.iter().zip(&b).all(|(x, y)| (x - y).abs() < 1e-3)
    }

    #[test]
    fn anchor_element_is_popped() {
        // <a> 带 transform：只作用在它自己的子元素上，后面的兄弟不能被套上
        let p = paths(
            r#"<svg xmlns="http://www.w3.org/2000/svg"><a transform="translate(100,0)"><rect x="0" y="0" width="10" height="10"/></a><rect x="0" y="0" width="10" height="10"/></svg>"#,
        );
        assert_eq!(p.len(), 2);
        assert!(near(bbox(&p[0]), [100.0, 0.0, 110.0, 10.0]), "{:?}", bbox(&p[0]));
        assert!(near(bbox(&p[1]), [0.0, 0.0, 10.0, 10.0]), "{:?}", bbox(&p[1]));
    }

    #[test]
    fn use_applies_x_y_after_transform() {
        let p = paths(
            r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"><defs><rect id="r" x="0" y="0" width="10" height="5"/></defs><use xlink:href="#r" x="20" y="30"/><use href="#r" x="10" transform="scale(2)"/></svg>"##,
        );
        assert_eq!(p.len(), 2);
        assert!(near(bbox(&p[0]), [20.0, 30.0, 30.0, 35.0]), "{:?}", bbox(&p[0]));
        // transform 在外、x/y 在内：scale(2) translate(10,0)
        assert!(near(bbox(&p[1]), [20.0, 0.0, 40.0, 10.0]), "{:?}", bbox(&p[1]));
    }

    #[test]
    fn use_expands_symbol_with_view_box() {
        let p = paths(
            r##"<svg xmlns="http://www.w3.org/2000/svg"><symbol id="s" viewBox="0 0 10 10"><rect x="0" y="0" width="10" height="10"/></symbol><use href="#s" x="5" y="5" width="20" height="20"/><use href="#s"/></svg>"##,
        );
        // symbol 自己不画，被引用两次画两次
        assert_eq!(p.len(), 2);
        assert!(near(bbox(&p[0]), [5.0, 5.0, 25.0, 25.0]), "{:?}", bbox(&p[0]));
        assert!(near(bbox(&p[1]), [0.0, 0.0, 10.0, 10.0]), "{:?}", bbox(&p[1]));
        // 宽高比不一样时默认 xMidYMid meet：等比缩放、居中
        let q = paths(
            r##"<svg xmlns="http://www.w3.org/2000/svg"><symbol id="s" viewBox="0 0 10 10"><rect x="0" y="0" width="10" height="10"/></symbol><use href="#s" width="40" height="20"/></svg>"##,
        );
        assert!(near(bbox(&q[0]), [10.0, 0.0, 30.0, 20.0]), "{:?}", bbox(&q[0]));
    }

    #[test]
    fn root_percent_width_falls_back_to_view_box() {
        let svg = |w: &str| {
            format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" viewBox="0 0 200 100"><rect x="0" y="0" width="200" height="100"/></svg>"#)
        };
        // 100% 不再被当成 100 像素（那样会缩成一半）
        let p = paths(&svg("100%"));
        assert!(near(bbox(&p[0]), [0.0, 0.0, 200.0, 100.0]), "{:?}", bbox(&p[0]));
        let e = paths(&svg("10em"));
        assert!(near(bbox(&e[0]), [0.0, 0.0, 200.0, 100.0]), "{:?}", bbox(&e[0]));
        // 绝对单位照常缩放
        let a = paths(&svg("100px"));
        assert!(near(bbox(&a[0]), [0.0, 0.0, 100.0, 50.0]), "{:?}", bbox(&a[0]));
    }

    #[test]
    fn skew_uses_single_tangent() {
        let p = paths(
            r#"<svg xmlns="http://www.w3.org/2000/svg"><g transform="skewX(45)"><line x1="0" y1="0" x2="0" y2="10"/></g><g transform="skewY(45)"><line x1="0" y1="0" x2="10" y2="0"/></g></svg>"#,
        );
        // tan(45°) = 1：竖线顶端 (0,10) 斜到 (10,10)
        assert!(near(bbox(&p[0]), [0.0, 0.0, 10.0, 10.0]), "{:?}", bbox(&p[0]));
        assert!(near(bbox(&p[1]), [0.0, 0.0, 10.0, 10.0]), "{:?}", bbox(&p[1]));
    }
}
