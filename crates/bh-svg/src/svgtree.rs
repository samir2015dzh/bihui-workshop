//! SVG 文档树。
//!
//! 标准 用的是不感知命名空间的 SAX：元素名、属性名都按源码里写的原样（带前缀）比较，
//! 所以 `<svg:rect>` 不认识（整棵子树跳过），`xlink:href` 只在 `<use>` 上去掉前缀。
//! 这里用 roxmltree 解析，再从源码切片取回带前缀的原名，按 SAX 事件顺序重放。
//!
//! 只解析几何相关的属性。样式属性（fill、stroke、display…）标准 会解析，非法值会让整份
//! 文件失败；这里不做这层校验（见 crate 文档“没覆盖的”）。

use crate::affine::{to_radians, Affine};
use crate::numparse::{java_trim, parse_float, parse_length, Length, Scanner};
use std::collections::HashMap;

/// 路径数据命令。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cmd {
    Move(f32, f32),
    Line(f32, f32),
    Cubic(f32, f32, f32, f32, f32, f32),
    Quad(f32, f32, f32, f32),
    Arc { rx: f32, ry: f32, rot: f32, large: bool, sweep: bool, x: f32, y: f32 },
    Close,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// `<svg>`
    Svg { width: Option<Length>, height: Option<Length>, view_box: Option<[f32; 4]> },
    /// `<g>`、`<a>`、`<switch>`
    Group,
    /// `<defs>`、`<clipPath>`（裁剪框只是定义，不写出来）
    Defs,
    /// `<use>`。x/y 按规范是在 transform 之后再平移一次；width/height 只在引用
    /// `<symbol>` 时用来把 viewBox 缩放进去。
    Use { href: Option<String>, x: Option<Length>, y: Option<Length>, width: Option<Length>, height: Option<Length> },
    /// `<symbol>`：平时不画，只在被 `<use>` 引用时按组展开（带 viewBox 的话按 use 的宽高缩放）。
    Symbol { view_box: Option<[f32; 4]>, preserve_none: bool },
    /// `<text>`。`<text>` 在解析前已经被 `SvgTextPath` 换成 `<path>`，正常走不到这里。
    Text,
    Path(Option<Vec<Cmd>>),
    /// `r` 是圆角半径 `[rx, ry]`。
    Rect { x: Option<Length>, y: Option<Length>, w: Option<Length>, h: Option<Length>, r: [Option<Length>; 2] },
    Circle { cx: Option<Length>, cy: Option<Length>, r: Option<Length> },
    Ellipse { cx: Option<Length>, cy: Option<Length>, rx: Option<Length>, ry: Option<Length> },
    Line { x1: Option<Length>, y1: Option<Length>, x2: Option<Length>, y2: Option<Length> },
    Poly { pts: Option<Vec<f32>>, closed: bool },
    /// 其它认识的元素（symbol、marker、mask、pattern、image、渐变……）：不出路径，
    /// 是容器的话子元素也不画，但按 id 查找时照样会被搜到。
    Other { container: bool },
}

#[derive(Clone, Debug)]
pub struct Node {
    pub kind: Kind,
    pub id: Option<String>,
    pub transform: Option<Affine>,
    /// `display: none`。
    pub hidden: bool,
    /// 自己写了 `visibility` 的：看不看得见。
    pub visible: Option<bool>,
    /// 自己写了 `fill`、`stroke` 的：有没有颜色（`none`、`transparent` 是没有）。
    pub paint: [Option<bool>; 2],
    /// 嵌套 `<svg>` 的 x、y。
    pub at: [Length; 2],
    pub parent: Option<usize>,
    pub children: Vec<usize>,
}

#[derive(Debug, Default)]
pub struct Document {
    pub nodes: Vec<Node>,
    pub root: Option<usize>,
    /// id → 第一个带这个 id 的元素。解析完建一次，`<use>` 多的文件不用每次全树搜索。
    pub ids: HashMap<String, usize>,
    /// 样式表里有认不全的 `fill`、`stroke` 规则：说不准哪些图形没有颜色。
    pub paint_unsure: bool,
}

impl Document {
    pub fn is_container(&self, i: usize) -> bool {
        matches!(
            self.nodes[i].kind,
            Kind::Svg { .. }
                | Kind::Group
                | Kind::Defs
                | Kind::Use { .. }
                | Kind::Symbol { .. }
                | Kind::Text
                | Kind::Other { container: true }
        )
    }

    /// 按 id 找元素（根本身，或深度优先先序第一个）。
    ///
    /// 节点是按文档顺序（也就是深度优先先序）压进 `nodes` 的，所以「先序第一个」就是下标最小的那个；
    /// 解析完用 [`Document::build_ids`] 建好表，这里直接查表。
    pub fn find_id(&self, id: &str) -> Option<usize> {
        self.root?;
        if id.is_empty() {
            return None;
        }
        if self.ids.is_empty() && !self.nodes.is_empty() {
            // 手工拼出来、没建表的文档：退回顺序查找，语义一样
            return self.nodes.iter().position(|n| n.id.as_deref() == Some(id));
        }
        self.ids.get(id).copied()
    }

    /// 建 id 表；同一个 id 出现多次时保留第一个（和原来的深度优先查找一致）。
    pub fn build_ids(&mut self) {
        self.ids.clear();
        for (i, n) in self.nodes.iter().enumerate() {
            if let Some(id) = &n.id {
                self.ids.entry(id.clone()).or_insert(i);
            }
        }
    }
}

/// 元素名 → 分类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum El {
    Svg,
    A,
    Circle,
    ClipPath,
    Defs,
    Desc,
    Ellipse,
    G,
    Image,
    Line,
    LinearGradient,
    Marker,
    Mask,
    Path,
    Pattern,
    Polygon,
    Polyline,
    RadialGradient,
    Rect,
    SolidColor,
    Stop,
    Style,
    Switch,
    Symbol,
    Text,
    TextPath,
    Title,
    Tref,
    Tspan,
    Use,
    View,
    Unsupported,
}

fn classify(name: &str) -> El {
    match name {
        "svg" => El::Svg,
        "a" => El::A,
        "circle" => El::Circle,
        "clipPath" => El::ClipPath,
        "defs" => El::Defs,
        "desc" => El::Desc,
        "ellipse" => El::Ellipse,
        "g" => El::G,
        "image" => El::Image,
        "line" => El::Line,
        "linearGradient" => El::LinearGradient,
        "marker" => El::Marker,
        "mask" => El::Mask,
        "path" => El::Path,
        "pattern" => El::Pattern,
        "polygon" => El::Polygon,
        "polyline" => El::Polyline,
        "radialGradient" => El::RadialGradient,
        "rect" => El::Rect,
        "solidColor" => El::SolidColor,
        "stop" => El::Stop,
        "style" => El::Style,
        "SWITCH" | "switch" => El::Switch,
        "symbol" => El::Symbol,
        "text" => El::Text,
        "textPath" => El::TextPath,
        "title" => El::Title,
        "tref" => El::Tref,
        "tspan" => El::Tspan,
        "use" => El::Use,
        "view" => El::View,
        _ => El::Unsupported,
    }
}

/// 源码里的原名（带前缀）：从 `<` 后面取到空白、`/` 或 `>`。
fn raw_name(src: &str, start: usize) -> &str {
    let s = &src[start..];
    let s = s.strip_prefix('<').unwrap_or(s);
    let end = s
        .find(|c: char| c.is_whitespace() || c == '/' || c == '>' || c == '=')
        .unwrap_or(s.len());
    &s[..end]
}

/// 属性（原名，值）。roxmltree 不给命名空间声明，原实现那边它们也不起作用。空着的（`width=""`）当没写。
fn attributes<'a>(src: &'a str, node: roxmltree::Node<'a, 'a>) -> Vec<(&'a str, &'a str)> {
    node.attributes()
        .map(|a| (raw_name(src, a.range().start), a.value()))
        .filter(|a| !java_trim(a.1).is_empty())
        .collect()
}

#[derive(Debug)]
pub struct ParseError(pub String);

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn err<T>(m: impl Into<String>) -> Result<T, ParseError> {
    Err(ParseError(m.into()))
}

struct Builder<'s> {
    src: &'s str,
    doc: Document,
    current: Option<usize>,
    xml_depth: usize,
    tree_depth: usize,
    css: crate::css::Css,
    /// 正在加的元素的 `hidden`、`visible`、`at`、`paint`。
    look: (bool, Option<bool>, [Length; 2], [Option<bool>; 2]),
}

const ZERO: Length = Length { value: 0.0, unit: crate::numparse::Unit::Px };

pub fn parse(src: &str) -> Result<Document, ParseError> {
    let xml = bh_xml::parse(src).map_err(|e| ParseError(format!("SVG parse error: {e}")))?;
    let mut b = Builder { src, doc: Document::default(), current: None, xml_depth: 0, tree_depth: 0, css: crate::css::Css::parse(src), look: (false, None, [ZERO; 2], [None; 2]) };
    b.element(xml.root_element())?;
    let mut doc = b.doc;
    doc.paint_unsure = b.css.unsure();
    doc.build_ids();
    Ok(doc)
}

impl<'s> Builder<'s> {
    fn add(&mut self, kind: Kind, id: Option<String>, transform: Option<Affine>, push: bool) -> Result<usize, ParseError> {
        if push && self.tree_depth >= 512 {
            return err("SVG container nesting too deep");
        }
        if self.doc.nodes.len() >= 500_000 {
            return err("SVG node count exceeds limit");
        }
        let idx = self.doc.nodes.len();
        self.doc.nodes.push(Node { kind, id, transform, hidden: self.look.0, visible: self.look.1, at: self.look.2, paint: self.look.3, parent: self.current, children: Vec::new() });
        match self.current {
            Some(p) => self.doc.nodes[p].children.push(idx),
            None => {
                if self.doc.root.is_none() {
                    self.doc.root = Some(idx);
                }
            }
        }
        if push {
            self.current = Some(idx);
            self.tree_depth += 1;
        }
        Ok(idx)
    }

    fn element(&mut self, node: roxmltree::Node<'s, 's>) -> Result<(), ParseError> {
        if self.xml_depth >= 512 {
            return err("SVG XML nesting too deep");
        }
        self.xml_depth += 1;
        let res = self.element_inner(node);
        self.xml_depth -= 1;
        res
    }

    fn element_inner(&mut self, node: roxmltree::Node<'s, 's>) -> Result<(), ParseError> {
        let name = raw_name(self.src, node.range().start);
        let el = classify(name);
        if el == El::Unsupported {
            // this.c = true，整棵子树忽略
            return Ok(());
        }
        let attrs = attributes(self.src, node);
        if self.current.is_none() && !matches!(el, El::Svg | El::Desc | El::Title | El::Style) {
            return err("Invalid document. Root element must be <svg>");
        }
        let id = element_id(&attrs)?;
        let get = |k: &str| attrs.iter().find(|a| a.0 == k).map(|a| a.1);
        let decl = |k: &str| self.css.value(name, get, k);
        let paint = |k: &str| decl(k).filter(|v| v != "inherit").map(|v| v != "none" && v != "transparent");
        self.look = (decl("display").as_deref() == Some("none"), decl("visibility").filter(|v| v != "inherit").map(|v| v == "visible"), [ZERO; 2], [paint("fill"), paint("stroke")]);
        // 变换：所有实现 E_u 的元素
        let has_transform = !matches!(
            el,
            El::Svg
                | El::LinearGradient
                | El::Marker
                | El::Mask
                | El::Pattern
                | El::RadialGradient
                | El::SolidColor
                | El::Stop
                | El::Symbol
                | El::TextPath
                | El::Tref
                | El::Tspan
                | El::View
                | El::Desc
                | El::Title
                | El::Style
        );
        let transform = if has_transform { element_transform(&attrs)? } else { None };
        match el {
            El::Svg => {
                let mut width = None;
                let mut height = None;
                let mut view_box = None;
                for &(k, v) in &attrs {
                    let v = java_trim(v);
                    match k {
                        "height" => {
                            let l = parse_length(v).map_err(ParseError)?;
                            if l.value < 0.0 {
                                return err("Invalid <svg> element. height cannot be negative");
                            }
                            height = Some(l);
                        }
                        "width" => {
                            let l = parse_length(v).map_err(ParseError)?;
                            if l.value < 0.0 {
                                return err("Invalid <svg> element. width cannot be negative");
                            }
                            width = Some(l);
                        }
                        "x" | "y" => self.look.2[usize::from(k == "y")] = parse_length(v).map_err(ParseError)?,
                        "viewBox" => view_box = Some(parse_view_box(v)?),
                        _ => {}
                    }
                }
                self.add(Kind::Svg { width, height, view_box }, id, None, true)?;
            }
            El::A | El::G | El::Switch => {
                self.add(Kind::Group, id, transform, true)?;
            }
            El::Defs | El::ClipPath => {
                self.add(Kind::Defs, id, transform, true)?;
            }
            El::Use => {
                let mut href = None;
                let (mut ux, mut uy, mut uw, mut uh) = (None, None, None, None);
                for &(k, v) in &attrs {
                    let v = java_trim(v);
                    let local = match k.find(':') {
                        Some(i) => &k[i + 1..],
                        None => k,
                    };
                    match local {
                        "href" => href = Some(v.to_string()),
                        "width" | "height" => {
                            let l = parse_length(v).map_err(ParseError)?;
                            if l.value < 0.0 {
                                return err("Invalid <use> element. width/height cannot be negative");
                            }
                            if local == "width" {
                                uw = Some(l);
                            } else {
                                uh = Some(l);
                            }
                        }
                        "x" => ux = Some(parse_length(v).map_err(ParseError)?),
                        "y" => uy = Some(parse_length(v).map_err(ParseError)?),
                        _ => {}
                    }
                }
                self.add(Kind::Use { href, x: ux, y: uy, width: uw, height: uh }, id, transform, true)?;
            }
            El::Text => {
                self.add(Kind::Text, id, transform, true)?;
            }
            El::Path => {
                let mut d = None;
                for &(k, v) in &attrs {
                    match k {
                        "d" => d = Some(parse_path_data(java_trim(v))),
                        "pathLength" => {
                            let f = parse_float(java_trim(v)).map_err(ParseError)?;
                            if f < 0.0 {
                                return err("Invalid <path> element. pathLength cannot be negative");
                            }
                        }
                        _ => {}
                    }
                }
                self.add(Kind::Path(d), id, transform, false)?;
            }
            El::Rect => {
                let (mut x, mut y, mut w, mut h, mut r) = (None, None, None, None, [None, None]);
                for &(k, v) in &attrs {
                    let v = java_trim(v);
                    match k {
                        "height" => h = Some(nonneg(v, "rect", "height")?),
                        "width" => w = Some(nonneg(v, "rect", "width")?),
                        // `auto` 等于没写：跟另一个方向一样
                        "rx" | "ry" if v != "auto" => r[(k == "ry") as usize] = Some(nonneg(v, "rect", k)?),
                        "x" => x = Some(parse_length(v).map_err(ParseError)?),
                        "y" => y = Some(parse_length(v).map_err(ParseError)?),
                        _ => {}
                    }
                }
                self.add(Kind::Rect { x, y, w, h, r }, id, transform, false)?;
            }
            El::Circle => {
                let (mut cx, mut cy, mut r) = (None, None, None);
                for &(k, v) in &attrs {
                    let v = java_trim(v);
                    match k {
                        "cx" => cx = Some(parse_length(v).map_err(ParseError)?),
                        "cy" => cy = Some(parse_length(v).map_err(ParseError)?),
                        "r" => r = Some(nonneg(v, "circle", "r")?),
                        _ => {}
                    }
                }
                self.add(Kind::Circle { cx, cy, r }, id, transform, false)?;
            }
            El::Ellipse => {
                let (mut cx, mut cy, mut rx, mut ry) = (None, None, None, None);
                for &(k, v) in &attrs {
                    let v = java_trim(v);
                    match k {
                        "cx" => cx = Some(parse_length(v).map_err(ParseError)?),
                        "cy" => cy = Some(parse_length(v).map_err(ParseError)?),
                        "rx" => rx = Some(nonneg(v, "ellipse", "rx")?),
                        "ry" => ry = Some(nonneg(v, "ellipse", "ry")?),
                        _ => {}
                    }
                }
                self.add(Kind::Ellipse { cx, cy, rx, ry }, id, transform, false)?;
            }
            El::Line => {
                let (mut x1, mut y1, mut x2, mut y2) = (None, None, None, None);
                for &(k, v) in &attrs {
                    let v = java_trim(v);
                    match k {
                        "x1" => x1 = Some(parse_length(v).map_err(ParseError)?),
                        "y1" => y1 = Some(parse_length(v).map_err(ParseError)?),
                        "x2" => x2 = Some(parse_length(v).map_err(ParseError)?),
                        "y2" => y2 = Some(parse_length(v).map_err(ParseError)?),
                        _ => {}
                    }
                }
                self.add(Kind::Line { x1, y1, x2, y2 }, id, transform, false)?;
            }
            El::Polygon | El::Polyline => {
                let what = if el == El::Polygon { "polygon" } else { "polyline" };
                let mut pts = None;
                for &(k, v) in &attrs {
                    if k == "points" {
                        pts = Some(parse_points(v, what)?).filter(|p| !p.is_empty());
                    }
                }
                self.add(Kind::Poly { pts, closed: el == El::Polygon }, id, transform, false)?;
            }
            El::Symbol => {
                let mut view_box = None;
                let mut preserve_none = false;
                for &(k, v) in &attrs {
                    match k {
                        "viewBox" => view_box = Some(parse_view_box(java_trim(v))?),
                        "preserveAspectRatio" => preserve_none = java_trim(v).starts_with("none"),
                        _ => {}
                    }
                }
                self.add(Kind::Symbol { view_box, preserve_none }, id, None, true)?;
            }
            El::Image
            | El::LinearGradient
            | El::Marker
            | El::Mask
            | El::Pattern
            | El::RadialGradient
            | El::SolidColor
            | El::Stop
            | El::TextPath
            | El::Tspan
            | El::View => {
                self.add(Kind::Other { container: true }, id, transform, true)?;
            }
            El::Tref => {
                self.add(Kind::Other { container: false }, id, transform, false)?;
            }
            El::Desc | El::Title | El::Style | El::Unsupported => {}
        }
        for c in node.children().filter(|c| c.is_element()) {
            self.element(c)?;
        }
        // endElement：这些出栈。`<a>` 原实现漏了出栈（后面的兄弟元素全成了它的子元素，
        // `<a transform=…>` 的变换会错套到后面所有图形上），这里补上。
        let pops = matches!(
            el,
            El::Svg
                | El::A
                | El::ClipPath
                | El::Defs
                | El::G
                | El::Image
                | El::LinearGradient
                | El::Marker
                | El::Mask
                | El::Pattern
                | El::RadialGradient
                | El::SolidColor
                | El::Stop
                | El::Switch
                | El::Symbol
                | El::Text
                | El::TextPath
                | El::Tspan
                | El::Use
                | El::View
        );
        if pops {
            if let Some(c) = self.current {
                self.current = self.doc.nodes[c].parent;
                self.tree_depth = self.tree_depth.saturating_sub(1);
            }
        }
        Ok(())
    }
}

fn nonneg(v: &str, el: &str, attr: &str) -> Result<Length, ParseError> {
    let l = parse_length(v).map_err(ParseError)?;
    if l.value < 0.0 {
        return err(format!("Invalid <{el}> element. {attr} cannot be negative"));
    }
    Ok(l)
}

/// 第一个 `id`/`xml:id` 或 `xml:space` 属性就结束。
fn element_id(attrs: &[(&str, &str)]) -> Result<Option<String>, ParseError> {
    for &(k, v) in attrs {
        if k == "id" || k == "xml:id" {
            return Ok(Some(java_trim(v).to_string()));
        }
        if k == "xml:space" {
            let v = java_trim(v);
            if v == "default" || v == "preserve" {
                return Ok(None);
            }
            return err(format!("Invalid value for \"xml:space\" attribute: {v}"));
        }
    }
    Ok(None)
}

fn element_transform(attrs: &[(&str, &str)]) -> Result<Option<Affine>, ParseError> {
    let mut t = None;
    for &(k, v) in attrs {
        if k == "transform" {
            t = Some(parse_transform(v)?);
        }
    }
    Ok(t)
}

/// viewBox。
fn parse_view_box(v: &str) -> Result<[f32; 4], ParseError> {
    let mut s = Scanner::new(v);
    s.skip_ws();
    let a = s.next_float();
    s.skip_comma_ws();
    let b = s.next_float();
    s.skip_comma_ws();
    let c = s.next_float();
    s.skip_comma_ws();
    let d = s.next_float();
    if a.is_nan() || b.is_nan() || c.is_nan() || d.is_nan() {
        return err("Invalid viewBox definition - should have four numbers");
    }
    if c < 0.0 {
        return err("Invalid viewBox. width cannot be negative");
    }
    if d < 0.0 {
        return err("Invalid viewBox. height cannot be negative");
    }
    Ok([a, b, c, d])
}

/// points 列表。
fn parse_points(v: &str, what: &str) -> Result<Vec<f32>, ParseError> {
    let mut s = Scanner::new(v);
    let mut out = Vec::new();
    s.skip_ws();
    while !s.empty() {
        let x = s.next_float();
        if x.is_nan() {
            return err(format!("Invalid <{what}> points attribute. Non-coordinate content found in list."));
        }
        s.skip_comma_ws();
        let y = s.next_float();
        if y.is_nan() {
            return err(format!("Invalid <{what}> points attribute. There should be an even number of coordinates."));
        }
        s.skip_comma_ws();
        out.push(x);
        out.push(y);
    }
    Ok(out)
}

/// transform 列表。
pub fn parse_transform(v: &str) -> Result<Affine, ParseError> {
    let mut m = Affine::identity();
    let mut s = Scanner::new(v);
    let bad = || ParseError(format!("Invalid transform list: {v}"));
    s.skip_ws();
    while !s.empty() {
        let name = match s.function_name() {
            Some(n) => n,
            None => return err(format!("Bad transform function encountered in transform list: {v}")),
        };
        match name {
            "matrix" => {
                s.skip_ws();
                let mut f = [0f32; 6];
                for (i, slot) in f.iter_mut().enumerate() {
                    if i > 0 {
                        s.skip_comma_ws();
                    }
                    *slot = s.next_float();
                }
                s.skip_ws();
                if f[5].is_nan() || !s.consume(b')') {
                    return Err(bad());
                }
                m.concatenate(&Affine::from_flat(f));
            }
            "translate" => {
                s.skip_ws();
                let tx = s.next_float();
                let ty = s.comma_float();
                s.skip_ws();
                if tx.is_nan() || !s.consume(b')') {
                    return Err(bad());
                }
                let ty = if ty.is_nan() { 0.0 } else { ty };
                m.concatenate(&Affine::translate_instance(tx as f64, ty as f64));
            }
            "scale" => {
                s.skip_ws();
                let sx = s.next_float();
                let sy = s.comma_float();
                s.skip_ws();
                if sx.is_nan() || !s.consume(b')') {
                    return Err(bad());
                }
                let sy = if sy.is_nan() { sx } else { sy };
                m.concatenate(&Affine::scale_instance(sx as f64, sy as f64));
            }
            "rotate" => {
                s.skip_ws();
                let a = s.next_float();
                let cx = s.comma_float();
                let cy = s.comma_float();
                s.skip_ws();
                if a.is_nan() || !s.consume(b')') {
                    return Err(bad());
                }
                if cx.is_nan() {
                    m.concatenate(&Affine::rotate_instance(to_radians(a as f64)));
                } else {
                    if cy.is_nan() {
                        return Err(bad());
                    }
                    m.concatenate(&Affine::rotate_instance_about(to_radians(a as f64), cx as f64, cy as f64));
                }
            }
            "skewX" | "skewY" => {
                s.skip_ws();
                let a = s.next_float();
                s.skip_ws();
                if a.is_nan() || !s.consume(b')') {
                    return Err(bad());
                }
                // 剪切系数就是 tan(角度)。原实现先 tan 一次传进 j.a.e()，那里又 tan(toRadians(..))
                // 一次，skewX(20) 实际只斜了约 0.36°；这里只做一次。
                let t = to_radians(a as f64).tan();
                let (sx, sy) = if name == "skewX" { (t, 0.0) } else { (0.0, t) };
                m.concatenate(&Affine::shear_instance(sx, sy));
            }
            other => return err(format!("Invalid transform list fn: {other})")),
        }
        if s.empty() {
            break;
        }
        s.skip_comma_ws();
    }
    Ok(m)
}

/// 里 `d` 属性的解析。遇到错误就停，保留已解析的部分。
pub fn parse_path_data(v: &str) -> Vec<Cmd> {
    let mut s = Scanner::new(v);
    let mut out = Vec::new();
    let (mut x, mut y) = (0f32, 0f32); // 当前点 var5/var6
    let (mut cx, mut cy) = (0f32, 0f32); // 上一个控制点 var9/var10
    let (mut sx, mut sy) = (0f32, 0f32); // 子路径起点 var7/var8
    if s.empty() {
        return out;
    }
    let mut cmd = match s.next_char() {
        Some(c @ (b'M' | b'm')) => c,
        _ => return out,
    };
    loop {
        if out.len() >= 1_000_000 {
            break;
        }
        s.skip_ws();
        let iter_pos = s.pos;
        match cmd {
            b'A' | b'a' => {
                let rx = s.next_float();
                let ry = s.checked_float(rx);
                let rot = s.checked_float(ry);
                let large = s.checked_flag(true);
                let sweep = s.checked_flag(large.is_some());
                let (mut ex, mut ey) = match sweep {
                    None => (f32::NAN, f32::NAN),
                    Some(_) => {
                        let ex = s.comma_float();
                        (ex, s.checked_float(ex))
                    }
                };
                // 负半径按规范取绝对值（arc_to 里会取），不再让整段路径到这里就断掉
                if ey.is_nan() {
                    break;
                }
                if cmd == b'a' {
                    ex += x;
                    ey += y;
                }
                out.push(Cmd::Arc { rx, ry, rot, large: large.unwrap(), sweep: sweep.unwrap(), x: ex, y: ey });
                cx = ex;
                x = ex;
                cy = ey;
                y = ey;
            }
            b'C' | b'c' => {
                let mut x1 = s.next_float();
                let mut y1 = s.checked_float(x1);
                let mut x2 = s.checked_float(y1);
                let mut y2 = s.checked_float(x2);
                let mut ex = s.checked_float(y2);
                let mut ey = s.checked_float(ex);
                if ey.is_nan() {
                    break;
                }
                if cmd == b'c' {
                    ex += x;
                    ey += y;
                    x1 += x;
                    y1 += y;
                    x2 += x;
                    y2 += y;
                }
                out.push(Cmd::Cubic(x1, y1, x2, y2, ex, ey));
                cx = x2;
                cy = y2;
                x = ex;
                y = ey;
            }
            b'H' | b'h' => {
                let mut nx = s.next_float();
                if nx.is_nan() {
                    break;
                }
                if cmd == b'h' {
                    nx += x;
                }
                out.push(Cmd::Line(nx, y));
                // 直线后面的 `S`、`T` 从当前点起弯：控制点两个坐标都要跟过来（原实现只跟了一个）
                cx = nx;
                cy = y;
                x = nx;
            }
            b'L' | b'l' => {
                let mut nx = s.next_float();
                let mut ny = s.checked_float(nx);
                if ny.is_nan() {
                    break;
                }
                if cmd == b'l' {
                    nx += x;
                    ny += y;
                }
                out.push(Cmd::Line(nx, ny));
                cx = nx;
                x = nx;
                cy = ny;
                y = ny;
            }
            b'M' | b'm' => {
                let mut nx = s.next_float();
                let mut ny = s.checked_float(nx);
                if ny.is_nan() {
                    break;
                }
                if cmd == b'm' && !out.is_empty() {
                    nx += x;
                    ny += y;
                }
                out.push(Cmd::Move(nx, ny));
                cx = nx;
                sx = nx;
                x = nx;
                cy = ny;
                sy = ny;
                y = ny;
                cmd = if cmd == b'm' { b'l' } else { b'L' };
            }
            b'Q' | b'q' => {
                let mut x1 = s.next_float();
                let mut y1 = s.checked_float(x1);
                let mut ex = s.checked_float(y1);
                let mut ey = s.checked_float(ex);
                if ey.is_nan() {
                    break;
                }
                if cmd == b'q' {
                    ex += x;
                    ey += y;
                    x1 += x;
                    y1 += y;
                }
                out.push(Cmd::Quad(x1, y1, ex, ey));
                cx = x1;
                cy = y1;
                x = ex;
                y = ey;
            }
            b'S' | b's' => {
                let rx1 = x * 2.0 - cx;
                let ry1 = y * 2.0 - cy;
                let mut x2 = s.next_float();
                let mut y2 = s.checked_float(x2);
                let mut ex = s.checked_float(y2);
                let mut ey = s.checked_float(ex);
                if ey.is_nan() {
                    break;
                }
                if cmd == b's' {
                    ex += x;
                    ey += y;
                    x2 += x;
                    y2 += y;
                }
                out.push(Cmd::Cubic(rx1, ry1, x2, y2, ex, ey));
                cx = x2;
                cy = y2;
                x = ex;
                y = ey;
            }
            b'T' | b't' => {
                let rx1 = x * 2.0 - cx;
                let ry1 = y * 2.0 - cy;
                let mut ex = s.next_float();
                let mut ey = s.checked_float(ex);
                if ey.is_nan() {
                    break;
                }
                if cmd == b't' {
                    ex += x;
                    ey += y;
                }
                out.push(Cmd::Quad(rx1, ry1, ex, ey));
                cx = rx1;
                cy = ry1;
                x = ex;
                y = ey;
            }
            b'V' | b'v' => {
                let mut ny = s.next_float();
                if ny.is_nan() {
                    break;
                }
                if cmd == b'v' {
                    ny += y;
                }
                out.push(Cmd::Line(x, ny));
                cx = x;
                cy = ny;
                y = ny;
            }
            b'Z' | b'z' => {
                out.push(Cmd::Close);
                cx = sx;
                x = sx;
                cy = sy;
                y = sy;
            }
            _ => break,
        }
        s.skip_comma_ws();
        if s.empty() {
            break;
        }
        if s.has_letter() {
            cmd = s.next_char().unwrap();
        } else if matches!(cmd, b'Z' | b'z') || s.pos == iter_pos {
            // SVG closepath (Z/z) 不接受后续隐式数值参数；若未前进必须立即停止，防止死循环与内存耗尽
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_relative() {
        let d = parse_path_data("m90 95 h20 v15 h-20 z m30 0 l10 15");
        assert_eq!(d[0], Cmd::Move(90.0, 95.0));
        assert_eq!(d[1], Cmd::Line(110.0, 95.0));
        assert_eq!(d[4], Cmd::Close);
        assert_eq!(d[5], Cmd::Move(120.0, 95.0));
        assert_eq!(d[6], Cmd::Line(130.0, 110.0));
    }

    #[test]
    fn attr_names_keep_prefix() {
        let doc = parse(r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:s="http://www.w3.org/2000/svg"><s:rect x="1"/><rect id="r" x="1" y="2" width="3" height="4"/></svg>"##).unwrap();
        assert_eq!(doc.nodes.len(), 2);
        assert_eq!(doc.find_id("r"), Some(1));
    }

    #[test]
    fn path_close_followed_by_number_terminates_cleanly() {
        let d = parse_path_data("M0 0 L10 10 Z 12.34 56.78");
        assert_eq!(d, vec![Cmd::Move(0.0, 0.0), Cmd::Line(10.0, 10.0), Cmd::Close]);
    }
}
