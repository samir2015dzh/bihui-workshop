//! SVG 矢量图处理管线：SVG 源码 → 毫米级折线路径。
//!
//! 处理流程：
//! 1. 按 UTF-8 读取文件；若含 `<text>`，先利用系统 TTF/OTF 字体将其转为 `<path>` 轮廓（见 [`text`]）；
//! 2. 解析文档树与样式属性（见 [`svgtree`]）；
//! 3. 遍历图形树、按变换栈展平曲线并缩放到目标 DPI 像素，随后按容差执行 RDP 折线简化（见 [`walk`]、[`jpath`]、[`rdp`]）；
//! 4. 换算至毫米坐标并应用 Y 轴方向与画布缩放；
//! 5. 归零包围盒左上角并按机器坐标系配置变换，交付给 G-code 生成器（[`to_generator_paths`]）。

pub mod affine;
pub mod css;
pub mod flatten;
pub mod font;
pub mod jpath;
pub mod numparse;
pub mod rdp;
pub mod svgtree;
pub mod text;
pub mod walk;

pub use font::{FontLibrary, ResolvedFont};
pub use jpath::{Path, LINE, MOVE};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// 原实现这时弹「解析svg失败」
    #[error("解析svg失败：{0}")]
    Parse(String),
}

impl From<svgtree::ParseError> for Error {
    fn from(e: svgtree::ParseError) -> Self {
        Error::Parse(e.0)
    }
}

/// 页签参数。
#[derive(Clone, Debug)]
pub struct Options {
    /// `Settings.dpi`（对照集固定 96）
    pub dpi: i32,
    /// 「简化路径」滑块 0..=100
    pub simplify_slider: i32,
    /// 页签缩放
    pub scale: f32,
    pub internal_scale: f32,
    /// 是否翻转 Y 轴（SVG 页签默认 `true`）
    pub reverse_y: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { dpi: 96, simplify_slider: 0, scale: 1.0, internal_scale: 1.0, reverse_y: true }
    }
}

impl Options {
    /// 一个像素合多少毫米（算上页签缩放）。
    pub fn mm_per_px(&self) -> f32 {
        let dpi = if self.dpi > 0 { self.dpi } else { 96 };
        1.0f32 / dpi as f32 * 25.4f32 * self.scale * self.internal_scale
    }
}

/// 滑块值 → RDP 阈值（像素）。
pub fn simplify_from_slider(v: i32) -> f32 {
    (v as f32 - 0.0) / (100.0f32 - 0.0) * (5.0f32 - 0.01f32) + 0.01f32
}

/// 步骤 1：`<text>` 改写（`SvgTextPath.rewrite`），返回改写后的 SVG 源码。
pub fn rewrite_text(svg: &str, fonts: &FontLibrary) -> String {
    if svg.contains("<text") || svg.contains("<TEXT") {
        text::rewrite(svg, fonts)
    } else {
        svg.to_string()
    }
}

/// 步骤 1~3：SVG 源码 → 像素路径。`simplify <= 0` 不简化。
pub fn svg_pixel_paths(svg: &str, dpi: i32, simplify: f32, fonts: &FontLibrary) -> Result<Vec<Path>, Error> {
    let safe_dpi = if dpi > 0 { dpi } else { 96 };
    let src = rewrite_text(svg, fonts);
    let src = src.strip_prefix('\u{FEFF}').unwrap_or(&src);
    let doc = parse_lenient(src)?;
    walk::document_paths(&doc, safe_dpi as f32, simplify)
}

/// roxmltree 遇到没声明的命名空间前缀会报错，标准 SAX（不感知命名空间）不会。
/// 这里在根元素上补声明再解析；补进去的是 `xmlns:` 属性，不影响结果。
fn parse_lenient(src: &str) -> Result<svgtree::Document, Error> {
    let mut s = std::borrow::Cow::Borrowed(src);
    for _ in 0..32 {
        match svgtree::parse(&s) {
            Ok(d) => return Ok(d),
            Err(e) => {
                let msg = e.0.clone();
                let Some(prefix) = unknown_prefix(&s) else { return Err(e.into()) };
                let Some(pos) = root_insert_pos(&s) else { return Err(Error::Parse(msg)) };
                let mut t = s.into_owned();
                t.insert_str(pos, &format!(" xmlns:{prefix}=\"urn:bh-svg:{prefix}\""));
                s = std::borrow::Cow::Owned(t);
            }
        }
    }
    Err(Error::Parse("命名空间前缀太多".into()))
}

fn unknown_prefix(src: &str) -> Option<String> {
    match bh_xml::parse(src) {
        Err(bh_xml::Error::Xml(roxmltree::Error::UnknownNamespace(p, _))) => Some(p),
        _ => None,
    }
}

/// 根元素名后面的位置。
fn root_insert_pos(src: &str) -> Option<usize> {
    let mut i = 0;
    while let Some(p) = src[i..].find('<') {
        let at = i + p;
        let rest = &src[at + 1..];
        if rest.starts_with('?') {
            i = rest.find("?>").map_or(src.len(), |e| at + 1 + e + 2);
            continue;
        }
        if let Some(after_comment) = rest.strip_prefix("!--") {
            i = after_comment.find("-->").map_or(src.len(), |e| at + 4 + e + 3);
            continue;
        }
        if let Some(after_cdata) = rest.strip_prefix("![CDATA[") {
            i = after_cdata.find("]]>").map_or(src.len(), |e| at + 9 + e + 3);
            continue;
        }
        if rest.starts_with('!') {
            let mut depth_sq = 0i32;
            let mut k = 1usize;
            let bytes = rest.as_bytes();
            while k < bytes.len() {
                match bytes[k] {
                    b'[' => depth_sq += 1,
                    b']' => depth_sq = (depth_sq - 1).max(0),
                    b'>' if depth_sq == 0 => {
                        k += 1;
                        break;
                    }
                    _ => {}
                }
                k += 1;
            }
            i = at + 1 + k;
            continue;
        }
        let end = rest.find(|c: char| c.is_whitespace() || c == '>' || c == '/')?;
        return Some(at + 1 + end);
    }
    None
}

/// 步骤 1~4：SVG 文件内容 → 毫米路径列表。
pub fn svg_tab_paths(bytes: &[u8], opts: &Options, fonts: &FontLibrary) -> Result<Vec<Path>, Error> {
    let svg = String::from_utf8_lossy(bytes);
    let mut paths = svg_pixel_paths(&svg, opts.dpi, 0.0, fonts)?;
    finish_tab(&mut paths, opts.simplify_slider, opts.mm_per_px(), opts.reverse_y);
    Ok(paths)
}

/// 页签的最后一步：先按滑块简化，再缩放、翻 Y。前面的解析跟滑块、缩放都无关，可以留着反复用。
pub fn finish_tab(paths: &mut [Path], simplify_slider: i32, k: f32, reverse_y: bool) {
    let eps = simplify_from_slider(simplify_slider);
    for p in paths {
        p.simplify(eps);
        p.scale(k, if reverse_y { -k } else { k });
    }
}

/// 坐标系设置，出厂值：原点左上（`Position.values()[0]`）、只反 Y。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Axes {
    pub origin: Origin,
    pub swap_xy: bool,
    pub x_rev: bool,
    pub y_rev: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    LeftUp,
    RightUp,
    LeftDown,
    RightDown,
}

impl Default for Axes {
    fn default() -> Self {
        Axes { origin: Origin::LeftUp, swap_xy: false, x_rev: false, y_rev: true }
    }
}

impl Axes {
    /// 点按轴向互换、反向（原点另算，见 [`Self::offset`]）。
    pub fn turn(&self, mut x: f32, mut y: f32) -> (f32, f32) {
        if self.swap_xy {
            std::mem::swap(&mut x, &mut y);
        }
        (if self.x_rev { -x } else { x }, if self.y_rev { -y } else { y })
    }

    /// 宽 `w` 高 `h` 的画面按原点角要平移多少，加在 [`Self::turn`] 之后。
    pub fn offset(&self, w: f32, h: f32) -> (f32, f32) {
        let (ox, oy) = match self.origin {
            Origin::LeftUp => (0.0, 0.0),
            Origin::RightUp => (w, 0.0),
            Origin::LeftDown => (0.0, -h),
            Origin::RightDown => (w, -h),
        };
        self.turn(-ox, -oy)
    }
}

/// 步骤 5：包围盒的 `(minx, maxy)` 挪到原点，再按坐标轴设置换算
/// （非 EBB 机器）。返回交给 G-code 生成器的路径（生成器自己还会排序）。
pub fn to_generator_paths(mut paths: Vec<Path>, axes: &Axes) -> Vec<Path> {
    if paths.is_empty() {
        return paths;
    }
    let q = jpath::bounds_of(&paths);
    let (w, h) = (q[2] - q[0], q[3] - q[1]);
    for p in &mut paths {
        p.translate(-q[0], -q[1] - h);
    }
    let (tx, ty) = axes.offset(w, h);
    for p in &mut paths {
        p.remap(|x, y| axes.turn(x, y));
        p.translate(tx, ty);
    }
    paths
}

/// 一步到位：SVG 文件内容 → 交给 G-code 生成器的路径（出厂坐标系）。
pub fn svg_to_generator_paths(bytes: &[u8], opts: &Options, fonts: &FontLibrary) -> Result<Vec<Path>, Error> {
    Ok(to_generator_paths(svg_tab_paths(bytes, opts, fonts)?, &Axes::default()))
}
