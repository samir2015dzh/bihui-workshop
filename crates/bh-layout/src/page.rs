//! 表格页：文字框+ 画布+ 坐标系（`coordinate.a`），
//! 得到交给 G-code 生成器的路径（毫米）。
//!
//! 支持文字框、矢量图形、流程图、公式、Excel 表格（`sheet`）。

use bh_config::model::{AxesData, FontsSetData, PageInfo, Position, WordContentFormat};
use bh_config::template::{Element, ElementKind};
use bh_config::{from_value_with, DefaultConfig};
use bh_gcode::{Path, Src, SrcKind, LINE, MOVE};

use crate::fontlib::FontLib;
use crate::geom;
use crate::layout::{first_line_offset, indent_paragraphs, layout_checked, Ctx};
use crate::rng::Rngs;

#[derive(Debug)]
pub enum Error {
    /// 这种元素还没移植。
    Unsupported(String),
    Json(serde_json::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Unsupported(k) => write!(f, "元素类型 {k} 还没移植"),
            Error::Json(e) => write!(f, "元素 JSON 不对：{e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Json(e)
    }
}

/// 一个排好的元素：局部像素坐标的路径 + 位置和角度。
#[derive(Debug, Clone)]
pub struct Placed {
    pub x: f32,
    pub y: f32,
    /// 弧度。
    pub rotation: f32,
    pub paths: Vec<Path>,
}

impl Placed {
    /// 复制 → 绕原点转（弧度换成度用 float 算）→ 平移到 (x, y)。
    pub fn world_paths(&self) -> Vec<Path> {
        let deg = self.rotation * (180.0_f32 / std::f32::consts::PI);
        let mut out = self.paths.clone();
        for p in &mut out {
            geom::rotate_about(p, deg, 0.0, 0.0);
        }
        for p in &mut out {
            geom::translate(p, self.x, self.y);
        }
        out
    }
}

/// 载入一个文字框并排版（）。
pub fn load_text(ctx: &mut Ctx, el: &Element, d: &DefaultConfig) -> Result<Placed, Error> {
    load_text_checked(ctx, el, d).map(|(p, _)| p)
}

/// 同 [`load_text`]，另外返回框里是不是装不下、有字被截掉了。
/// 随机数消耗和 [`load_text`] 完全一样。
pub fn load_text_checked(ctx: &mut Ctx, el: &Element, d: &DefaultConfig) -> Result<(Placed, bool), Error> {
    let mut pi: PageInfo = match &el.page_info {
        Some(v) => from_value_with(v.clone(), PageInfo::defaults(d))?,
        None => PageInfo::defaults(d),
    };
    // )：缺的字体换成替代字体
    if let Some(names) = &pi.font_path {
        pi.font_path = Some(ctx.fonts.resolve_missing(names));
    }
    let fmt: WordContentFormat = match el.content_format(d) {
        Some(r) => r?,
        None => WordContentFormat::defaults(d),
    };
    let text = el.text().unwrap_or("").to_string();
    let l = if fmt.auto_gp { indent_paragraphs(&text, fmt.gp_num, false) } else { text };
    // c(0,0)：页宽页高按框的宽高（像素，左上角是 0）各加 1 再换成毫米
    let w = el.width().unwrap_or(f64::NAN) as f32;
    let h = el.height().unwrap_or(f64::NAN) as f32;
    pi.page_width = ctx.px2mm(w + 1.0);
    pi.page_height = ctx.px2mm(h + 1.0);
    // i()：先算首行缩进（会单独排一遍首行），再排全文
    let off = first_line_offset(ctx, &pi, &l, &fmt);
    let mut paths = Vec::new();
    let (_, truncated) = layout_checked(ctx, &l, &pi, &mut paths, off);
    // d.a(JSONObject)：旋转是累加到初值 0 上的 float
    let rotation = 0.0_f32 + el.rotation.unwrap_or(0.0) as f32;
    Ok((Placed { x: el.x as f32, y: el.y as f32, rotation, paths }, truncated))
}

fn placed(el: &Element, paths: Vec<Path>) -> Placed {
    placed_with(el, paths)
}

fn placed_with(el: &Element, paths: Vec<Path>) -> Placed {
    Placed { x: el.x as f32, y: el.y as f32, rotation: 0.0_f32 + el.rotation.unwrap_or(0.0) as f32, paths }
}

/// 矢量图形（）：每条至少 2 个点的折线，毫米先转 float 再换像素；闭合的回到起点。
pub fn load_vector(ctx: &Ctx, el: &Element) -> Placed {
    let closed = crate::vector::closed(&el.extra);
    let px = |v: f64| ctx.mm2px(v as f32);
    let mut paths = Vec::new();
    for seg in crate::vector::segs(&el.extra) {
        if seg.len() < 2 {
            continue;
        }
        let mut p = Path::new();
        p.move_to(px(seg[0][0]), px(seg[0][1]));
        for pt in &seg[1..] {
            p.line_to(px(pt[0]), px(pt[1]));
        }
        if closed {
            p.line_to(px(seg[0][0]), px(seg[0][1]));
        }
        p.src = Src::new(SrcKind::Graphic, paths.len());
        paths.push(p);
    }
    placed(el, paths)
}

/// 流程图（）：默认输出 `Diagram.toPaths()` 节点外框与连线；若设置了 `writeText: true` 则一并输出框内文字、双格右栏、公式与箭头刀路。
pub fn load_flow(ctx: &mut Ctx, el: &Element) -> Placed {
    let scale = el.extra.get("scale").and_then(serde_json::Value::as_f64).unwrap_or(1.0) as f32;
    let diagram = match el.extra.get("diagram").and_then(serde_json::Value::as_str) {
        Some(s) if !s.is_empty() => crate::flow::Diagram::from_json(s),
        _ => crate::flow::Diagram::default(),
    };
    let write_text = el.extra.get("writeText").and_then(serde_json::Value::as_bool).unwrap_or(false);
    // 框里的字标成文字（笔锋、选区按整字都认），框线和连线是图形
    let raw_lines: Vec<(Vec<[f64; 2]>, crate::flow::Tag)> =
        if write_text { diagram.to_rich_tagged(ctx) } else { diagram.to_paths().into_iter().enumerate().map(|(i, l)| (l, (SrcKind::Graphic, i as u32))).collect() };
    let px = |v: f64| ctx.mm2px(v as f32 * scale);
    let mut paths = Vec::new();
    for (line, (kind, ch)) in raw_lines {
        if line.len() < 2 {
            continue;
        }
        let mut p = Path::new();
        p.move_to(px(line[0][0]), px(line[0][1]));
        for pt in &line[1..] {
            p.line_to(px(pt[0]), px(pt[1]));
        }
        p.src = Src::new(kind, if kind == SrcKind::Graphic { paths.len() } else { ch as usize });
        paths.push(p);
    }
    placed(el, paths)
}

/// 公式：`bh-formula` 排出的毫米折线，转 float 再换像素。字号不合法按 8mm；
/// 排不出来（语法错、系统没有 Cambria Math）时是空元素，和原实现一样。
/// 注意：公式是自己排的，不是 jlatexmath，和原实现外观有差异（见 `bh-formula`）。
pub fn load_formula(ctx: &mut Ctx, el: &Element) -> Placed {
    let size = el.size_mm();
    let res = crate::formula::outline(ctx, el.latex().unwrap_or(""), size, crate::formula::HandSet::read(el).as_ref());
    let px = |v: f64| ctx.mm2px(v as f32);
    let mut paths = Vec::new();
    if let Ok(f) = res {
        for line in f.paths {
            if line.len() < 2 {
                continue;
            }
            let mut p = Path::new();
            p.move_to(px(line[0][0]), px(line[0][1]));
            for pt in &line[1..] {
                p.line_to(px(pt[0]), px(pt[1]));
            }
            p.src = Src::new(SrcKind::Formula, paths.len());
            paths.push(p);
        }
    }
    placed(el, paths)
}

/// 表格页画布的设置（和角度 `g`）。
#[derive(Debug, Clone)]
pub struct Canvas {
    /// 纸张原始宽高（厘米，未按横竖向互换，与模板 JSON 的 `width`/`height` 及 一致；
    /// `landscape == true` 时会在 `to_machine` / `to_machine_ebb` 内互换为 `(height_cm, width_cm)`）。
    pub width_cm: f32,
    pub height_cm: f32,
    /// 横向。
    pub landscape: bool,
    /// 画布旋转角度。
    pub angle: f32,
    pub axes: AxesData,
    pub dpi: i32,
    /// 坐标原点偏移。
    /// 出图时整体平移 `-origin_offset`，让拖到的位置成为机器原点。其余页签恒为 0。
    pub origin_offset: [f32; 2],
}

impl Canvas {
    pub fn a4(axes: AxesData) -> Canvas {
        Canvas { width_cm: 21.0, height_cm: 29.7, landscape: false, angle: 0.0, axes, dpi: 96, origin_offset: [0.0, 0.0] }
    }

    fn mm2px(&self, v: f32) -> f32 {
        v * 0.039_370_08_f32 * self.dpi.max(1) as f32
    }

    /// 表格页画布：`pw`、`ph` 按 方向宽高（厘米 × 10）取整到像素，`landscape` 传给 `coordinate.a`。
    pub fn to_machine(&self, list: Vec<Path>) -> Vec<Path> {
        let (w_cm, h_cm) = if self.landscape {
            (self.height_cm, self.width_cm)
        } else {
            (self.width_cm, self.height_cm)
        };
        let pw = (self.mm2px(w_cm * 10.0)) as i32 as f32;
        let ph = (self.mm2px(h_cm * 10.0)) as i32 as f32;
        self.to_machine_raw(pw, ph, self.landscape, false, list)
    }

    /// 通用画布（，用于笔记页、文字页、格子页）：像素宽高保留 `f32` 不取整，方向恒为 0。
    pub fn to_machine_mm(&self, width_mm: f32, height_mm: f32, list: Vec<Path>) -> Vec<Path> {
        let pw = self.mm2px(width_mm);
        let ph = self.mm2px(height_mm);
        self.to_machine_raw(pw, ph, false, false, list)
    }

    /// 通用画布在 EBB 机器下的坐标变换（保留浮点像素宽高，纵向 `landscape = false`，走 EBB 轴映射）。
    pub fn to_machine_mm_ebb(&self, width_mm: f32, height_mm: f32, list: Vec<Path>) -> Vec<Path> {
        let pw = self.mm2px(width_mm);
        let ph = self.mm2px(height_mm);
        self.to_machine_raw(pw, ph, false, true, list)
    }

    /// EBB 机器下的画布坐标变换（对应 `coordinate.a` 在 `MachineType.Ebb` 分支的行为）。
    pub fn to_machine_ebb(&self, list: Vec<Path>) -> Vec<Path> {
        let (w_cm, h_cm) = if self.landscape {
            (self.height_cm, self.width_cm)
        } else {
            (self.width_cm, self.height_cm)
        };
        let pw = (self.mm2px(w_cm * 10.0)) as i32 as f32;
        let ph = (self.mm2px(h_cm * 10.0)) as i32 as f32;
        self.to_machine_raw(pw, ph, self.landscape, true, list)
    }

    fn to_machine_raw(&self, pw: f32, ph: f32, landscape: bool, ebb: bool, mut list: Vec<Path>) -> Vec<Path> {
        // d（画布偏移）：角度不是 180 的整数倍时 d.a = (i - h) / 2，d.b = -d.a
        let (da, db) = if self.angle % 180.0 != 0.0 { let a = (ph - pw) / 2.0; (a, -a) } else { (0.0, 0.0) };
        for p in &mut list {
            geom::rotate_about(p, self.angle, pw / 2.0, ph / 2.0);
        }
        for p in &mut list {
            // c 是原点偏移
            geom::translate(p, da - self.origin_offset[0], db - self.origin_offset[1]);
        }
        for p in &mut list {
            geom::scale(p, 1.0, -1.0);
        }
        // 坐标系页面：角度为 180 整数倍时 (0,0,宽,高)，否则宽高互换
        let (qw, qh) = if self.angle % 180.0 == 0.0 { (pw, ph) } else { (ph, pw) };
        let mut list = if ebb {
            Self::axes_transform_ebb(list, qw, landscape)
        } else {
            self.axes_transform_with(list, qw, qh, landscape)
        };
        let k = 1.0_f32 / self.dpi.max(1) as f32 * 25.4_f32;
        for p in &mut list {
            geom::scale(p, k, k);
        }
        list
    }

    fn axes_transform_ebb(list: Vec<Path>, qw: f32, landscape: bool) -> Vec<Path> {
        let (ox, oy) = if landscape { (0.0_f32, 0.0_f32) } else { (qw, 0.0_f32) };
        let mut out = Vec::with_capacity(list.len());
        for p in &list {
            let mut np = p.like();
            for (t, x0, y0) in p.iter() {
                let (x, y) = if landscape { (x0, -y0) } else { (-y0, qw - x0) };
                if t == MOVE {
                    np.move_to(x, y);
                } else if t == LINE {
                    np.line_to(x, y);
                }
            }
            out.push(np);
        }
        let (tx, ty) = if landscape { (-ox, -oy) } else { (-oy, ox - qw) };
        for p in &mut out {
            geom::translate(p, tx, ty);
        }
        out
    }

    /// （非 EBB 机器）：先按方向得到实际用的 AxesData，再逐点互换/反向（重建路径时连续移动只留最后一个），
    /// 最后按原点平移。
    fn axes_transform_with(&self, list: Vec<Path>, qw: f32, qh: f32, landscape: bool) -> Vec<Path> {
        let mut ax = self.axes.clone();
        if landscape {
            // a(q, 1)：原点角换一个，XY 是否互换取反，相应的轴反向
            ax.pos = match self.axes.pos {
                Position::LeftUp => Position::LeftDown,
                Position::RightUp => Position::LeftUp,
                Position::LeftDown => Position::RightDown,
                Position::RightDown => Position::RightUp,
            };
            if self.axes.revxy {
                ax.revxy = false;
                ax.x_axe_rev = !self.axes.x_axe_rev;
            } else {
                ax.revxy = true;
                ax.y_axe_rev = !self.axes.y_axe_rev;
            }
        }
        // a(1)：原点
        let (ox, oy) = match ax.pos {
            Position::LeftUp => (0.0, 0.0),
            Position::RightUp => (qw, 0.0),
            Position::LeftDown => (0.0, -qh * 1.0),
            Position::RightDown => (qw, -qh * 1.0),
        };
        let mut out = Vec::with_capacity(list.len());
        for p in &list {
            let mut np = p.like();
            for (t, x0, y0) in p.iter() {
                let (mut x, mut y) = (x0, y0);
                if ax.revxy {
                    std::mem::swap(&mut x, &mut y);
                }
                if ax.x_axe_rev {
                    x = -x;
                }
                if ax.y_axe_rev {
                    y = -y;
                }
                if t == MOVE {
                    np.move_to(x, y);
                } else if t == LINE {
                    np.line_to(x, y);
                }
            }
            out.push(np);
        }
        let (mut tx, mut ty) = (-ox, -oy);
        if ax.revxy {
            if ax.x_axe_rev {
                ty = -ty;
            }
            if ax.y_axe_rev {
                tx = -tx;
            }
            std::mem::swap(&mut tx, &mut ty);
        } else {
            if ax.x_axe_rev {
                tx = -tx;
            }
            if ax.y_axe_rev {
                ty = -ty;
            }
        }
        for p in &mut out {
            geom::translate(p, tx, ty);
        }
        out
    }
}

/// 整页：按模板元素排版，返回交给 G-code 生成器的路径（毫米，里的列表）。
pub fn page_paths(
    items: &[Element],
    fonts: &mut FontLib,
    rng: &mut Rngs,
    fs: &FontsSetData,
    canvas: &Canvas,
    d: &DefaultConfig,
) -> Result<Vec<Path>, Error> {
    page_paths_inner(items, fonts, rng, fs, canvas, d, false)
}

/// EBB 机器下的整页路径（走 `Canvas::to_machine_ebb`）。
pub fn page_paths_ebb(
    items: &[Element],
    fonts: &mut FontLib,
    rng: &mut Rngs,
    fs: &FontsSetData,
    canvas: &Canvas,
    d: &DefaultConfig,
) -> Result<Vec<Path>, Error> {
    page_paths_inner(items, fonts, rng, fs, canvas, d, true)
}

fn page_paths_inner(
    items: &[Element],
    fonts: &mut FontLib,
    rng: &mut Rngs,
    fs: &FontsSetData,
    canvas: &Canvas,
    d: &DefaultConfig,
    ebb: bool,
) -> Result<Vec<Path>, Error> {
    let mut ctx = Ctx { fonts, rng, fs, dpi: canvas.dpi };
    // 载入顺序 = 排版顺序 = 随机数消耗顺序
    let mut placed = Vec::with_capacity(items.len());
    for el in items {
        match el.kind() {
            ElementKind::Text => placed.push(load_text(&mut ctx, el, d)?),
            ElementKind::Vector => placed.push(load_vector(&ctx, el)),
            ElementKind::Flow => placed.push(load_flow(&mut ctx, el)),
            ElementKind::Formula => placed.push(load_formula(&mut ctx, el)),
            ElementKind::Sheet => {
                let paths = crate::sheet::load_sheet(&mut ctx, el, d)?;
                placed.push(placed_with(el, paths));
            }
            other => return Err(Error::Unsupported(format!("{other:?}"))),
        }
    }
    let worlds = placed.iter().map(|p| (p.y, p.world_paths())).collect();
    Ok(assemble(worlds, canvas, ebb))
}

/// 已经排好的元素（y 和整页坐标的路径，按元素先后）拼成整页的机器路径。
pub fn assemble(mut placed: Vec<(f32, Vec<Path>)>, canvas: &Canvas, ebb: bool) -> Vec<Path> {
    // 记下元素下标：排序之后仍能查回是哪个元素
    for (i, p) in placed.iter_mut().enumerate() {
        for path in &mut p.1 {
            path.src.el = i as u32;
        }
    }
    // 合法全序稳定排序（避免 `((a.y - b.y) as i32)` 违反传递性在 Rust 1.81+ driftsort 下触发 Panic）
    placed.sort_by(|a, b| a.0.total_cmp(&b.0));
    let all = placed.into_iter().flat_map(|p| p.1).collect();
    if ebb {
        canvas.to_machine_ebb(all)
    } else {
        canvas.to_machine(all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bh_config::model::AxesData;
    use serde_json::json;

    #[test]
    fn subpixel_y_elements_sort_without_panic() {
        // 25+ 个亚像素间隔的 Y 坐标在旧版 `((a.y - b.y) as i32)` 下违反严格弱序并触发 Rust 1.81+ driftsort panic
        let mut items = Vec::new();
        for i in 0..32 {
            let y = if i % 2 == 0 { (i as f64) * 0.4 } else { 12.8 - (i as f64) * 0.35 };
            let el: Element = serde_json::from_value(json!({
                "type": "vector",
                "name": format!("v{i}"),
                "x": 10.0,
                "y": y,
                "rotation": 0.0,
                "shape": "rect",
                "closed": true,
                "pts": [[0.0, 0.0], [10.0, 0.0], [10.0, 5.0], [0.0, 5.0]]
            }))
            .unwrap();
            items.push(el);
        }
        let d = DefaultConfig::default();
        let fs = FontsSetData::defaults(&d);
        let canvas = Canvas::a4(AxesData::defaults(&d));
        let mut fonts = FontLib::empty();
        let mut rng = Rngs::with_seed(1);
        let paths = page_paths(&items, &mut fonts, &mut rng, &fs, &canvas, &d).expect("sort 32 subpixel elements");
        assert_eq!(paths.len(), 32);
    }
}
