//! 画布引擎：相机、命中测试、拖拽、磁吸、走刀模拟和绘制，逐段照以前网页版的 `bh-app/ui/canvas.js` 移植（已删除，见 git 历史）。
//!
//! 只管几何和状态，不碰界面控件；要通知外面的事都放进 [`Ev`] 队列，由 `app.rs` 取走处理。

use std::collections::HashMap;

use bh_config::model::{AxesData, Position};
use bh_desk::porting_ext::StreamTraceSeg;
use bh_desk::{BoxTransformOp, ExcelCanvasSnapshot, ExcelElementView, MultiPagePreviewResp};
use bh_layout::word::WordPageGeomMm;
use serde_json::Value;
use slint::{Color, SharedString};

use crate::painter::{polys_to_cmds, rgba, Painter};

const ZOOM_STEPS: [f32; 13] = [0.2, 0.25, 0.33, 0.5, 0.67, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0, 4.0, 5.0];
const BASE_PX_PER_MM: f32 = 3.2;
const MM_PER_PX96: f32 = 25.4 / 96.0;
/// 外部 G-code 预览用的模式号。
pub const MODE_EXTERNAL: i32 = 99;

/// 同 JS `Math.round`：.5 一律向上。
fn jsr(x: f32) -> f32 {
    (x + 0.5).floor()
}
fn r1(x: f32) -> f32 {
    jsr(x * 10.0) / 10.0
}

#[derive(Clone, Copy)]
pub struct Palette {
    pub paper: Color,
    pub ink: Color,
    pub panel: Color,
    pub line: Color,
    pub muted: Color,
    pub accent: Color,
    pub snap: Color,
    pub guide: Color,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cursor {
    Default,
    Grab,
    Grabbing,
    Move,
    Text,
    Crosshair,
    ColResize,
    RowResize,
    EwResize,
    NsResize,
    NwseResize,
}

/// 画布发给外面的事件。
#[derive(Debug)]
pub enum Ev {
    Zoom,
    AutoFit,
    Coords(Option<(f32, f32)>),
    Live,
    Selection,
    Sim,
    OriginEnd(f32, f32),
    Commit(usize, BoxTransformOp),
    Divider { id: usize, widths: Vec<f32>, heights: Vec<f32> },
    /// 正在拖表格线：按现在的尺寸把格里的字重排一遍。
    DividerLive { id: usize, widths: Vec<f32>, heights: Vec<f32> },
    /// 底图换了，重新找上面的线。
    BgChanged,
    /// 双击表格里的一格：就地改字。
    Cell(usize, usize, usize),
    /// 几个元素一起挪到新位置（编号、左上角毫米坐标）。
    Place(Vec<(usize, f32, f32)>),
    /// 选区书写的框或选中元素变了。
    Pick,
    Edit(usize),
    Context { x: f32, y: f32, grid_row: Option<i32>, cell: Option<(usize, usize)> },
    Dismiss,
    WordFocus,
    WordCommit { cursor: usize, start: usize, end: usize },
}

/// 表格元素画格子、拖行高列宽要用的数据，载入快照时从原始 JSON 取一次。
#[derive(Clone, Debug, Default)]
pub struct SheetInfo {
    pub widths: Vec<f32>,
    pub heights: Vec<f32>,
    pub col: usize,
    pub row: usize,
    /// (首行, 末行, 首列, 末列)
    pub merges: Vec<(usize, usize, usize, usize)>,
    pub output_border: bool,
}

impl SheetInfo {
    fn from_raw(raw: &Value) -> Self {
        let nums = |k: &str| -> Vec<f32> {
            raw.get(k)
                .and_then(Value::as_array)
                .map(|a| a.iter().map(|v| v.as_f64().unwrap_or(0.0) as f32).collect())
                .unwrap_or_default()
        };
        let int = |v: &Value, k: &str| v.get(k).and_then(Value::as_f64).unwrap_or(0.0).max(0.0) as usize;
        let (widths, heights) = (nums("cellWidth"), nums("cellHeight"));
        let pick = |n: usize, len: usize| if n > 0 { n } else { len }.max(1);
        SheetInfo {
            col: pick(int(raw, "col"), widths.len()),
            row: pick(int(raw, "row"), heights.len()),
            merges: raw
                .get("cellRange")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(|m| (int(m, "firstRow"), int(m, "lastRow"), int(m, "firstCol"), int(m, "lastCol"))).collect())
                .unwrap_or_default(),
            output_border: raw.get("outputBorder").and_then(Value::as_bool).unwrap_or(false),
            widths,
            heights,
        }
    }

    /// 这一格所在的整块：首行、末行、首列、末列。
    pub fn block(&self, r: usize, c: usize) -> [usize; 4] {
        let m = self.merges.iter().find(|m| r >= m.0 && r <= m.1 && c >= m.2 && c <= m.3);
        m.map_or([r, r, c, c], |m| [m.0, m.1.min(self.row - 1), m.2, m.3.min(self.col - 1)])
    }

    /// 把两块连同中间的格子圈在一起，不切开合并格。
    fn join(&self, a: [usize; 4], b: [usize; 4]) -> [usize; 4] {
        let or = |a: [usize; 4], b: [usize; 4]| [a[0].min(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].max(b[3])];
        let mut s = or(a, b);
        loop {
            let old = s;
            for r in s[0]..=s[1] {
                for c in s[2]..=s[3] {
                    s = or(s, self.block(r, c));
                }
            }
            if s == old {
                return s;
            }
        }
    }

    /// 选区在表格里的位置（毫米）：左、上、右、下。
    fn area(&self, s: [usize; 4]) -> [f32; 4] {
        let (w, h) = self.metrics();
        let sum = |v: &[f32], n: usize| v[..n.min(v.len())].iter().sum::<f32>() * MM_PER_PX96;
        [sum(&w, s[2]), sum(&h, s[0]), sum(&w, s[3] + 1), sum(&h, s[1] + 1)]
    }

    /// 每列宽、每行高（96dpi 像素），长度补齐到行列数。
    fn metrics(&self) -> (Vec<f32>, Vec<f32>) {
        let fix = |v: &[f32], n: usize, def: f32| -> Vec<f32> {
            (0..n)
                .map(|i| match v.get(i) {
                    Some(&x) if x != 0.0 => x.max(8.0),
                    _ => def,
                })
                .collect()
        };
        (fix(&self.widths, self.col, 50.0), fix(&self.heights, self.row, 30.0))
    }
}

pub struct Elem {
    pub view: ExcelElementView,
    pub sheet: Option<SheetInfo>,
    /// 分组号，没成组是 `None`。
    pub group: Option<i64>,
    cmds: SharedString,
}

impl Elem {
    fn new(view: ExcelElementView) -> Self {
        let sheet = (view.kind == "sheet")
            .then(|| SheetInfo::from_raw(&serde_json::to_value(&view.raw).unwrap_or(Value::Null)));
        let group = bh_desk::multi::group_of(&view.raw);
        Elem { group, cmds: polys_to_cmds(&view.polylines_mm), sheet, view }
    }
}

#[derive(Clone)]
enum Drag {
    Pan { sx: f32, sy: f32, ox: f32, oy: f32 },
    WordSelect { anchor: usize, cur: usize },
    Origin { sx: f32, sy: f32, orig: [f32; 2], moved: bool },
    /// 拖表格线。`inner` 是直接拖表格里的线：只挪这一条，另一边的格子补回来；`at` 是鼠标在线上的位置（毫米）。
    Divider { col: bool, id: usize, index: usize, widths: Vec<f32>, heights: Vec<f32>, orig: Vec<f32>, sx: f32, sy: f32, inner: bool, at: f32, moved: bool },
    Resize { axis: Handle, id: usize, sx: f32, sy: f32, w: f32, h: f32, moved: bool },
    Rotate { id: usize, orig: [f32; 3], center: [f32; 2], sx: f32, sy: f32, c: [f32; 2], start: f32, rot: f32, moved: bool },
    /// `again`：按下前就选中了它，没拖就松手是点里面的格子。
    Move { id: usize, mx: f32, my: f32, orig: [f32; 2], again: bool, moved: bool },
    /// 多选一起拖：`at` 是各元素原来的左上角，`hit` 是按下的那个。
    Many { hit: usize, mx: f32, my: f32, at: Vec<(usize, f32, f32)>, box0: [f32; 4], moved: bool },
    /// 框选元素（`pick` 为真时是画选区书写的框），纸面毫米。
    Marquee { x0: f32, y0: f32, x1: f32, y1: f32, pick: bool, add: bool, moved: bool },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Handle {
    Rotate,
    Se,
    E,
    S,
}

#[derive(Default, Clone)]
pub struct WordState {
    pub geom: Option<WordPageGeomMm>,
    pub cursor: usize,
    pub start: usize,
    pub end: usize,
    pub focused: bool,
    /// 光标在这个位置时算在上一行的行尾（自动折行的地方，行尾和下一行行首是同一个位置）。
    pub eol: Option<usize>,
}

struct Seg {
    a: [f32; 2],
    b: [f32; 2],
    travel: bool,
    start: f64,
    end: f64,
}

struct SimCache {
    cmds: SharedString,
    segs: Vec<Seg>,
    total: f64,
    trail: Trail,
}

/// 已经写过的线，按固定段数分块拼成路径字符串：写完的块不会再变，拼一次就留着，
/// 每次刷新只重拼最后没满的一块（整页几万段，每次从头拼会越写越卡）。
#[derive(Default)]
struct Trail(std::cell::RefCell<Vec<SharedString>>);

const CHUNK: usize = 1000;

impl Trail {
    /// 描前 `n` 段；`seg(i)` 给出第 `i` 段（不画的给 `None`），最后一段可以只有半截。
    fn stroke(&self, p: &mut Painter, n: usize, at: [f32; 2], s: f32, seg: impl Fn(usize) -> Option<[[f32; 2]; 2]>) {
        let join = |r: std::ops::Range<usize>| {
            let mut v: Vec<Vec<[f32; 2]>> = Vec::new();
            let mut fresh = true;
            for i in r {
                match seg(i) {
                    None => fresh = true,
                    Some([a, b]) => match v.last_mut() {
                        Some(l) if !fresh && l.last() == Some(&a) => l.push(b),
                        _ => {
                            v.push(vec![a, b]);
                            fresh = false;
                        }
                    },
                }
            }
            polys_to_cmds(&v)
        };
        let full = n.saturating_sub(1) / CHUNK;
        let mut c = self.0.borrow_mut();
        for k in c.len()..full {
            c.push(join(k * CHUNK..(k + 1) * CHUNK));
        }
        for k in &c[..full] {
            p.stroke_world(k, at[0], at[1], s);
        }
        p.stroke_world(&join(full * CHUNK..n), at[0], at[1], s);
    }
}

/// 选区书写：框住或点选的内容，其余变灰。
#[derive(Default)]
pub struct PickUi {
    pub rects: Vec<[f32; 4]>,
    pub els: Vec<usize>,
    cmds: SharedString,
    polys: Vec<Vec<[f32; 2]>>,
    pub strokes: usize,
}

#[derive(Default)]
pub struct Live {
    run_id: u64,
    acked: usize,
    segs: Vec<StreamTraceSeg>,
    ghost: SharedString,
    trail: Trail,
}

pub struct Stage {
    pub mode: i32,
    pub page_w: f32,
    pub page_h: f32,
    pub angle: f32,
    pub visual_angle: f32,
    pub zoom: f32,
    pub pan: [f32; 2],
    target_zoom: f32,
    target_pan: [f32; 2],
    pub auto_fit: bool,
    pub show_rulers: bool,
    pub show_grid: bool,
    pub axes: Option<AxesData>,
    pub origin_drag: bool,
    origin_offset: [f32; 2],
    pub bg_alpha: f32,
    bg_src: Option<String>,
    bg_img: Option<slint::Image>,
    pub elements: Vec<Elem>,
    pub selected: Option<usize>,
    /// 同时选中的多个元素（从小到大）；不足两个时为空，用 `selected`。
    pub multi: Vec<usize>,
    /// 打开后在空白处拖动是框选，不是平移。
    pub box_select: bool,
    /// 表格里选中的格子：元素编号和首行、末行、首列、末列。
    cells: Option<(usize, [usize; 4])>,
    /// 底图上的长直线：竖线的 x、横线的 y（毫米），拖表格线时吸附。
    pub bg_lines: (Vec<f32>, Vec<f32>),
    /// 选区书写；关着是 `None`。
    pub pick: Option<PickUi>,
    hover: Option<usize>,
    select_pop: f32,
    pub pages: Vec<Vec<Vec<[f32; 2]>>>,
    guides: SharedString,
    pub active_page: usize,
    page_cmds: SharedString,
    /// 图像页签高密线条的半透明系数用：(总长, 包围盒面积)。
    density: Option<(f32, f32)>,
    pub word: WordState,
    grid: (i32, i32, f32, f32),
    pub live: Option<Live>,
    pub space_down: bool,
    drag: Option<Drag>,
    snap: (Option<f32>, Option<f32>),
    pub sim_active: bool,
    pub sim_playing: bool,
    pub sim_progress: f64,
    pub sim_speed: f64,
    pub sim_travel: bool,
    sim: Option<SimCache>,
    pub w: f32,
    pub h: f32,
    sized: bool,
    pub cursor: Cursor,
    /// 跟随鼠标的小提示：(x, y, 文字)。
    pub hud: Option<(f32, f32, String)>,
    pub evs: Vec<Ev>,
    pub dirty: bool,
    /// 方向键微调攒着、还没交给后端的位置（见 [`Stage::nudge`]）。
    nudge: Option<PendingNudge>,
}

/// 方向键连按时先只改界面，停手一会儿再一次交给后端：
/// 每按一下就提交的话，落后的快照回来会把元素拉回旧位置（来回跳、丢步），还会一下压一步撤销。
struct PendingNudge {
    /// 元素编号和要挪到的位置（毫米）
    to: Vec<(usize, f32, f32)>,
    /// 多选一起挪走 `Place`，单个走 `Commit`
    many: bool,
    /// 离最后一次按键过了多久（秒）
    idle: f32,
}

/// 方向键停手多久算这一串按完了（秒）。
const NUDGE_IDLE: f32 = 0.15;

impl Default for Stage {
    fn default() -> Self {
        Stage {
            mode: 2,
            page_w: 210.0,
            page_h: 297.0,
            angle: 0.0,
            visual_angle: 0.0,
            zoom: 1.0,
            pan: [60.0, 48.0],
            target_zoom: 1.0,
            target_pan: [60.0, 48.0],
            auto_fit: true,
            show_rulers: true,
            show_grid: false,
            axes: None,
            origin_drag: true,
            origin_offset: [0.0; 2],
            bg_alpha: 0.45,
            bg_src: None,
            bg_img: None,
            elements: Vec::new(),
            selected: None,
            multi: Vec::new(),
            box_select: false,
            cells: None,
            bg_lines: Default::default(),
            pick: None,
            hover: None,
            select_pop: 1.0,
            pages: vec![Vec::new()],
            guides: SharedString::new(),
            active_page: 0,
            page_cmds: SharedString::new(),
            density: None,
            word: WordState::default(),
            grid: (20, 20, 2.9, 0.0),
            live: None,
            space_down: false,
            drag: None,
            snap: (None, None),
            sim_active: false,
            sim_playing: false,
            sim_progress: 0.0,
            sim_speed: 4.0,
            sim_travel: true,
            sim: None,
            w: 800.0,
            h: 600.0,
            sized: false,
            cursor: Cursor::Default,
            hud: None,
            evs: Vec::new(),
            dirty: true,
            nudge: None,
        }
    }
}

fn rot2(x: f32, y: f32, deg: f32) -> [f32; 2] {
    let (s, c) = deg.to_radians().sin_cos();
    [x * c - y * s, x * s + y * c]
}

/// 绕左上角旋转后外框相对左上角的 [x0, x1, y0, y1]。
fn rotated_offsets(w: f32, h: f32, deg: f32) -> [f32; 4] {
    if deg.to_radians().abs() < 0.0005 {
        return [0.0, w, 0.0, h];
    }
    let pts = [[0.0, 0.0], rot2(w, 0.0, deg), rot2(w, h, deg), rot2(0.0, h, deg)];
    let f = |i: usize, max: bool| {
        pts.iter().map(|p| p[i]).fold(pts[0][i], |a, b| if max { a.max(b) } else { a.min(b) })
    };
    [f(0, false), f(0, true), f(1, false), f(1, true)]
}

impl Stage {
    pub fn px_per_mm(&self) -> f32 {
        BASE_PX_PER_MM * self.zoom
    }

    fn set_auto_fit(&mut self, on: bool) {
        if self.auto_fit != on {
            self.auto_fit = on;
            self.evs.push(Ev::AutoFit);
        }
    }

    fn mm_to_screen(&self, x: f32, y: f32) -> [f32; 2] {
        let s = self.px_per_mm();
        let (cx, cy) = (self.page_w * 0.5, self.page_h * 0.5);
        let d = rot2(x - cx, y - cy, self.visual_angle);
        [self.pan[0] + (cx + d[0]) * s, self.pan[1] + (cy + d[1]) * s]
    }

    fn screen_to_mm_with(&self, sx: f32, sy: f32, target: bool) -> [f32; 2] {
        let (z, pan, ang) = if target {
            (self.target_zoom, self.target_pan, self.angle)
        } else {
            (self.zoom, self.pan, self.visual_angle)
        };
        let s = BASE_PX_PER_MM * z;
        let (cx, cy) = (self.page_w * 0.5, self.page_h * 0.5);
        let d = rot2((sx - pan[0]) / s - cx, (sy - pan[1]) / s - cy, -ang);
        [cx + d[0], cy + d[1]]
    }

    #[cfg(debug_assertions)]
    pub fn paper_to_screen(&self, x: f32, y: f32) -> [f32; 2] {
        self.mm_to_screen(x, y)
    }

    pub fn screen_to_mm(&self, sx: f32, sy: f32) -> [f32; 2] {
        self.screen_to_mm_with(sx, sy, false)
    }

    // ==================== 相机 ====================

    /// 画布尺寸变化：自动适应时重新居中，手动缩放时保持视野中心不动。
    pub fn resize(&mut self, w: f32, h: f32) {
        let (w, h) = (w.max(100.0), h.max(100.0));
        if self.sized && (self.w - w).abs() < 0.01 && (self.h - h).abs() < 0.01 {
            return;
        }
        let (dx, dy) = ((w - self.w) * 0.5, (h - self.h) * 0.5);
        self.w = w;
        self.h = h;
        if !self.sized || self.auto_fit {
            self.sized = true;
            self.fit_to_view(false);
        } else {
            self.pan[0] += dx;
            self.pan[1] += dy;
            self.target_pan[0] += dx;
            self.target_pan[1] += dy;
            // 纸挪了位置：正开着的就地编辑框要收起来，不然停在老地方
            self.evs.push(Ev::Zoom);
        }
        self.dirty = true;
    }

    fn fit_camera(&self) -> (f32, [f32; 2]) {
        let (left, top) = if self.show_rulers { (24.0, 22.0) } else { (0.0, 0.0) };
        let top_bar = if self.mode == 2 { 56.0 } else { 28.0 };
        let bottom = if self.sim_active { 104.0 } else { 62.0 };
        let pad = (self.w * 0.06).clamp(28.0, 72.0);
        let avail_w = (self.w - left - pad * 2.0).max(100.0);
        let avail_h = (self.h - top - top_bar - bottom).max(100.0);
        // 旋转 90°/270° 时纸张在屏幕上宽高互换
        let (vw, vh) = if self.is_quarter(self.angle) { (self.page_h, self.page_w) } else { (self.page_w, self.page_h) };
        let z = (avail_w / (vw.max(10.0) * BASE_PX_PER_MM)).min(avail_h / (vh.max(10.0) * BASE_PX_PER_MM)).clamp(0.14, 4.0);
        let s = BASE_PX_PER_MM * z;
        let (pw, ph) = (self.page_w * s, self.page_h * s);
        (
            z,
            [left + (self.w - left - pw) * 0.5, top + top_bar + (self.h - top - top_bar - bottom - ph) * 0.5],
        )
    }

    fn is_quarter(&self, deg: f32) -> bool {
        jsr(deg / 90.0) as i32 % 2 != 0
    }

    pub fn fit_to_view(&mut self, animate: bool) {
        self.set_auto_fit(true);
        let (z, pan) = self.fit_camera();
        self.target_zoom = z;
        self.target_pan = pan;
        if !animate {
            self.zoom = z;
            self.pan = pan;
            self.visual_angle = self.angle;
            self.evs.push(Ev::Zoom);
        }
        self.dirty = true;
    }

    pub fn reset_zoom(&mut self) {
        self.zoom_around(1.0, self.w * 0.5, self.h * 0.5);
    }

    pub fn step_zoom(&mut self, up: bool) {
        let t = self.target_zoom;
        let next = if up {
            ZOOM_STEPS.iter().copied().find(|&s| s > t + 0.015)
        } else {
            ZOOM_STEPS.iter().rev().copied().find(|&s| s < t - 0.015)
        };
        self.zoom_around(next.unwrap_or(t), self.w * 0.5, self.h * 0.5);
    }

    fn zoom_around(&mut self, zoom: f32, sx: f32, sy: f32) {
        self.set_auto_fit(false);
        let m = self.screen_to_mm_with(sx, sy, true);
        self.target_zoom = zoom.clamp(0.1, 6.0);
        let s = BASE_PX_PER_MM * self.target_zoom;
        let (cx, cy) = (self.page_w * 0.5, self.page_h * 0.5);
        let d = rot2(m[0] - cx, m[1] - cy, self.angle);
        self.target_pan = [sx - (cx + d[0]) * s, sy - (cy + d[1]) * s];
        self.dirty = true;
    }

    pub fn set_angle(&mut self, deg: f32) {
        self.angle = deg.rem_euclid(360.0);
        self.dirty = true;
    }

    /// 滚轮：`dy` 为正表示向上滚。按着 Shift 是左右挪。
    pub fn wheel(&mut self, sx: f32, sy: f32, dx: f32, dy: f32, ctrl: bool, shift: bool) {
        let (dx, dy) = if shift && !ctrl && dx == 0.0 { (dy, 0.0) } else { (dx, dy) };
        if ctrl {
            self.zoom_around(self.target_zoom * (dy * 0.0018).exp(), sx, sy);
        } else {
            self.set_auto_fit(false);
            self.target_pan[0] += dx;
            self.target_pan[1] += dy;
            self.dirty = true;
        }
    }

    // ==================== 走刀模拟 ====================

    fn build_sim(&mut self) {
        let polys: Vec<&Vec<[f32; 2]>> = if let Some(p) = self.pick.as_ref().filter(|p| !p.polys.is_empty()) {
            p.polys.iter().filter(|p| p.len() >= 2).collect()
        } else if self.mode == 2 {
            self.elements.iter().flat_map(|e| e.view.polylines_mm.iter()).filter(|p| p.len() >= 2).collect()
        } else {
            self.pages.get(self.active_page).map(|p| p.iter().filter(|p| p.len() >= 2).collect()).unwrap_or_default()
        };
        let dist = |a: [f32; 2], b: [f32; 2]| ((b[0] - a[0]) as f64).hypot((b[1] - a[1]) as f64);
        let mut segs = Vec::new();
        let mut cum = 0.0_f64;
        let mut prev = [0.0_f32; 2];
        for poly in &polys {
            let t = dist(prev, poly[0]);
            if t > 0.05 {
                // 空移按 0.35 折算，免得长空移拖慢观看
                let eff = t * 0.35;
                segs.push(Seg { a: prev, b: poly[0], travel: true, start: cum, end: cum + eff });
                cum += eff;
            }
            for w in poly.windows(2) {
                let d = dist(w[0], w[1]);
                if d > 0.00005 {
                    segs.push(Seg { a: w[0], b: w[1], travel: false, start: cum, end: cum + d });
                    cum += d;
                }
            }
            prev = poly[poly.len() - 1];
        }
        self.sim = Some(SimCache { cmds: polys_to_cmds(polys), segs, total: cum.max(0.001), trail: Trail::default() });
    }

    fn invalidate_sim(&mut self) {
        self.sim = None;
        if self.sim_active {
            self.build_sim();
        }
    }

    fn sim_has_paths(&self) -> bool {
        self.sim.as_ref().is_some_and(|s| !s.segs.is_empty())
    }

    pub fn sim_start(&mut self) {
        self.build_sim();
        self.sim_active = true;
        self.sim_playing = self.sim_has_paths();
        if self.sim_progress >= 0.999 {
            self.sim_progress = 0.0;
        }
        if self.auto_fit {
            self.fit_to_view(true);
        }
        self.evs.push(Ev::Sim);
        self.dirty = true;
    }

    pub fn sim_toggle_play(&mut self) {
        if !self.sim_active {
            return self.sim_start();
        }
        if self.sim.is_none() {
            self.build_sim();
        }
        if !self.sim_has_paths() {
            return;
        }
        if !self.sim_playing && self.sim_progress >= 0.999 {
            self.sim_progress = 0.0;
        }
        self.sim_playing = !self.sim_playing;
        self.evs.push(Ev::Sim);
        self.dirty = true;
    }

    pub fn sim_seek(&mut self, p: f64) {
        self.sim_progress = p.clamp(0.0, 1.0);
        self.sim_playing = false;
        self.evs.push(Ev::Sim);
        self.dirty = true;
    }

    pub fn sim_stop(&mut self) {
        self.sim_active = false;
        self.sim_playing = false;
        if self.auto_fit {
            self.fit_to_view(true);
        }
        self.evs.push(Ev::Sim);
        self.dirty = true;
    }

    // ==================== 数据注入 ====================

    fn drop_edit_drag(&mut self) {
        if matches!(self.drag, Some(ref d) if !matches!(d, Drag::Pan { .. })) {
            self.drag = None;
            self.snap = (None, None);
            self.hud = None;
            if !self.space_down {
                self.cursor = Cursor::Default;
            }
        }
    }

    /// 刚改完数字、格子就去拖，结果回来时正拖到一半：能对上号就接着拖，返回新快照里要用的拖动。
    /// 以快照里的新数据为底，已经拖出来的那一段照样保留。对不上（元素换了次序、多选的位置变了）返回 `None`。
    fn rebase_drag(&self, snap: &mut ExcelCanvasSnapshot) -> Option<Drag> {
        if self.mode != 2 || snap.elements.len() != self.elements.len() {
            return None;
        }
        if (self.page_w - snap.page_width_mm).abs() > 1.0 || (self.page_h - snap.page_height_mm).abs() > 1.0 || self.angle != snap.angle_deg {
            return None;
        }
        // 同一个编号还是不是同一个元素：内容没变就是；内容变了，但原来的内容跑到别的编号去了，说明次序变了
        let same = |id: usize| {
            let (a, b) = (&self.elements[id].view, &snap.elements[id]);
            let old = crate::app::elem_print(&a.raw);
            a.kind == b.kind && (old == crate::app::elem_print(&b.raw) || !snap.elements.iter().any(|e| e.kind == a.kind && crate::app::elem_print(&e.raw) == old))
        };
        let close = |a: f32, b: f32| (a - b).abs() < 0.06;
        match self.drag.clone()? {
            d @ (Drag::Pan { .. } | Drag::Marquee { .. }) => Some(d),
            Drag::WordSelect { .. } => None,
            Drag::Origin { orig, moved, .. } => {
                let ok = close(orig[0], snap.origin_offset_mm[0]) && close(orig[1], snap.origin_offset_mm[1]);
                if ok && moved {
                    snap.origin_offset_mm = self.origin_offset;
                }
                self.drag.clone().filter(|_| ok)
            }
            Drag::Move { id, mx, my, orig, again, moved } => {
                if id >= snap.elements.len() || !same(id) || snap.elements[id].locked {
                    return None;
                }
                let base = [snap.elements[id].x_mm, snap.elements[id].y_mm];
                if !moved {
                    return Some(Drag::Move { id, mx, my, orig: base, again, moved });
                }
                // 画面上的位置不跳：起点跟着新底子一起挪
                let v = &self.elements[id].view;
                (snap.elements[id].x_mm, snap.elements[id].y_mm) = (v.x_mm, v.y_mm);
                Some(Drag::Move { id, mx: mx + base[0] - orig[0], my: my + base[1] - orig[1], orig: base, again, moved })
            }
            Drag::Many { ref at, moved, .. } => {
                let ok = at.iter().all(|&(i, x, y)| i < snap.elements.len() && same(i) && close(snap.elements[i].x_mm, x) && close(snap.elements[i].y_mm, y));
                if ok && moved {
                    for &(i, ..) in at {
                        (snap.elements[i].x_mm, snap.elements[i].y_mm) = (self.elements[i].view.x_mm, self.elements[i].view.y_mm);
                    }
                }
                self.drag.clone().filter(|_| ok)
            }
            Drag::Resize { axis, id, sx, sy, w, h, moved } => {
                if id >= snap.elements.len() || !same(id) {
                    return None;
                }
                let (w, h) = if moved { (w, h) } else { (snap.elements[id].w_mm, snap.elements[id].h_mm) };
                Some(Drag::Resize { axis, id, sx, sy, w, h, moved })
            }
            Drag::Rotate { id, orig, moved, .. } => {
                let e = snap.elements.get_mut(id)?;
                let v = &self.elements[id].view;
                let ok = close(e.x_mm, orig[0]) && close(e.y_mm, orig[1]) && close(e.rotation_deg, orig[2]) && close(e.w_mm, v.w_mm) && close(e.h_mm, v.h_mm);
                if ok && moved {
                    (e.x_mm, e.y_mm, e.rotation_deg) = (v.x_mm, v.y_mm, v.rotation_deg);
                }
                self.drag.clone().filter(|_| ok)
            }
            Drag::Divider { col, id, index, widths, heights, sx, sy, inner, at, moved, .. } => {
                if id >= snap.elements.len() || !same(id) {
                    return None;
                }
                let sheet = SheetInfo::from_raw(&serde_json::to_value(&snap.elements[id].raw).ok()?);
                let (mut w, mut h) = sheet.metrics();
                if w.len() != widths.len() || h.len() != heights.len() {
                    return None;
                }
                let orig = if col { w.clone() } else { h.clone() };
                if moved {
                    let (arr, old) = if col { (&mut w, &widths) } else { (&mut h, &heights) };
                    arr[index] = old[index];
                    if inner {
                        arr[index + 1] = old[index + 1];
                    }
                }
                Some(Drag::Divider { col, id, index, widths: w, heights: h, orig, sx, sy, inner, at, moved })
            }
        }
    }

    pub fn set_snapshot(&mut self, mut snap: ExcelCanvasSnapshot) {
        match self.rebase_drag(&mut snap) {
            Some(d) => {
                // 正拖着的就是选中的，别让结果把选中拉到别处
                snap.focus_id = None;
                snap.focus_ids.clear();
                self.drag = Some(d);
            }
            None => self.drop_edit_drag(),
        }
        let refit = self.mode != 2
            || (self.page_w - snap.page_width_mm).abs() > 1.0
            || (self.page_h - snap.page_height_mm).abs() > 1.0;
        self.mode = 2;
        self.page_w = snap.page_width_mm;
        self.page_h = snap.page_height_mm;
        self.angle = snap.angle_deg;
        self.origin_offset = snap.origin_offset_mm;
        self.bg_alpha = snap.bg_alpha;
        let prev = self.selected;
        let count = self.elements.len();
        self.elements = snap.elements.into_iter().map(Elem::new).collect();
        let n = self.elements.len();
        // 方向键挪的位置还没交给后端：这份快照是别的操作的结果，里面还是旧位置，
        // 照它画会把元素拉回去，所以把还没提交的位置再盖上去。元素个数变了就对不上号了，丢掉不提交
        if let Some(p) = self.nudge.take() {
            if n == count && p.to.iter().all(|&(i, ..)| i < n) {
                for &(i, x, y) in &p.to {
                    let v = &mut self.elements[i].view;
                    let (ox, oy) = (v.x_mm, v.y_mm);
                    (v.x_mm, v.y_mm) = (x, y);
                    self.shift_polys(i, x - ox, y - oy);
                }
                self.nudge = Some(p);
            }
        }
        self.hover = self.hover.filter(|&h| h < n);
        if snap.focus_id.is_some() || !snap.focus_ids.is_empty() || n != count {
            self.multi = if snap.focus_ids.len() > 1 { snap.focus_ids } else { Vec::new() };
            if !self.multi.is_empty() {
                self.selected = None;
            }
        }
        if n != count {
            if let Some(p) = &mut self.pick {
                p.els.clear();
            }
        }
        self.selected = match (snap.focus_id, self.selected) {
            (Some(f), _) if f < n => Some(f),
            (_, Some(s)) if s >= n => n.checked_sub(1),
            (_, s) => s,
        };
        if self.selected != prev && self.selected.is_some() {
            self.select_pop = 0.25;
        }
        let fits = |c: &(usize, [usize; 4])| self.elements.get(c.0).and_then(|e| e.sheet.as_ref()).is_some_and(|s| c.1[1] < s.row && c.1[3] < s.col);
        self.cells = self.cells.filter(|c| n == count && fits(c));
        self.invalidate_sim();
        if snap.bg_image != self.bg_src {
            self.evs.push(Ev::BgChanged);
            // 几千万像素的底图解码要一两秒，由 BgChanged 放到后台做
            if snap.bg_image.is_none() {
                self.bg_img = None;
            }
            self.bg_src = snap.bg_image;
        }
        if refit {
            self.fit_to_view(true);
        }
        self.evs.push(Ev::Selection);
        self.dirty = true;
    }

    pub fn set_preview(&mut self, mode: i32, resp: MultiPagePreviewResp, page: usize) {
        self.drop_edit_drag();
        let refit = self.mode != mode
            || (self.page_w - resp.page_width_mm).abs() > 1.0
            || (self.page_h - resp.page_height_mm).abs() > 1.0;
        self.mode = mode;
        self.page_w = resp.page_width_mm;
        self.page_h = resp.page_height_mm;
        self.pages = resp.pages_polylines_mm;
        self.guides = polys_to_cmds(&resp.guide_polylines_mm);
        self.flip(page);
        if refit {
            self.fit_to_view(true);
        }
    }

    /// 换到已经排好的另一页。
    pub fn flip(&mut self, page: usize) {
        self.active_page = page.min(self.pages.len().saturating_sub(1));
        let empty = Vec::new();
        let polys = self.pages.get(self.active_page).unwrap_or(&empty);
        self.page_cmds = polys_to_cmds(polys);
        self.density = ((4..=9).contains(&self.mode) && polys.len() > 40).then(|| density_of(polys));
        self.invalidate_sim();
        self.dirty = true;
    }

    /// 后台把底图解好了；这期间又换了底图就不要。
    pub fn set_bg(&mut self, src: &str, img: Option<slint::Image>) {
        if self.bg_src.as_deref() == Some(src) {
            self.bg_img = img;
            self.dirty = true;
        }
    }

    pub fn bg_src(&self) -> Option<String> {
        self.bg_src.clone()
    }

    pub fn set_word_selection(&mut self, cursor: usize, a: usize, b: usize, focused: bool) {
        self.word.cursor = cursor;
        self.word.eol = self.word.eol.filter(|e| *e == cursor);
        self.word.start = a.min(b);
        self.word.end = a.max(b);
        self.word.focused = focused;
        self.dirty = true;
    }

    pub fn set_grid_spec(&mut self, cols: i32, rows: i32, row_gap: f32, col_gap: f32) {
        self.grid = (cols.max(1), rows.max(1), row_gap.max(0.0), col_gap.max(0.0));
    }

    pub fn set_live(&mut self, run_id: u64, segs: Vec<StreamTraceSeg>, acked: usize) {
        let ghost: Vec<Vec<[f32; 2]>> =
            segs.iter().filter(|s| !s.is_travel).map(|s| vec![[s.x0, s.y0], [s.x1, s.y1]]).collect();
        self.live = Some(Live { run_id, acked, ghost: polys_to_cmds(&ghost), segs, trail: Trail::default() });
        self.dirty = true;
    }

    pub fn live_run_id(&self) -> u64 {
        self.live.as_ref().map_or(0, |l| l.run_id)
    }

    pub fn set_live_acked(&mut self, acked: usize) {
        if let Some(l) = &mut self.live {
            if l.acked != acked {
                l.acked = acked;
                self.dirty = true;
            }
        }
    }

    pub fn clear_live(&mut self) {
        if self.live.take().is_some() {
            self.dirty = true;
        }
    }

    pub fn select(&mut self, id: Option<usize>) {
        if self.mode != 2 {
            return;
        }
        self.flush_nudge();
        self.multi.clear();
        self.selected = id.filter(|&i| i < self.elements.len());
        if self.selected.is_some() {
            self.select_pop = 0.25;
        }
        self.evs.push(Ev::Selection);
        self.dirty = true;
    }

    pub fn selected_elem(&self) -> Option<&Elem> {
        if self.mode != 2 {
            return None;
        }
        self.selected.and_then(|i| self.elements.get(i))
    }

    /// 当前选中的全部元素。
    pub fn ids(&self) -> Vec<usize> {
        if self.mode != 2 {
            Vec::new()
        } else if self.multi.is_empty() {
            self.selected.into_iter().filter(|&i| i < self.elements.len()).collect()
        } else {
            self.multi.clone()
        }
    }

    /// 改成选中这几个：一个走单选，两个以上走多选。
    pub fn select_many(&mut self, mut ids: Vec<usize>) {
        ids.sort_unstable();
        ids.dedup();
        ids.retain(|&i| i < self.elements.len());
        if ids.len() < 2 {
            return self.select(ids.first().copied());
        }
        self.selected = None;
        self.multi = ids;
        self.select_pop = 0.25;
        self.evs.push(Ev::Selection);
        self.dirty = true;
    }

    /// 和第 `i` 个同组的全部元素；没成组就是它自己。
    fn mates(&self, i: usize) -> Vec<usize> {
        match self.elements[i].group {
            Some(g) => (0..self.elements.len()).filter(|&k| self.elements[k].group == Some(g)).collect(),
            None => vec![i],
        }
    }

    /// 几个元素合起来的外框 [x0, y0, x1, y1]。
    pub fn bounds(&self, ids: &[usize]) -> [f32; 4] {
        let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for &i in ids {
            let v = &self.elements[i].view;
            let [x0, x1, y0, y1] = rotated_offsets(v.w_mm, v.h_mm, v.rotation_deg);
            b = [b[0].min(v.x_mm + x0), b[1].min(v.y_mm + y0), b[2].max(v.x_mm + x1), b[3].max(v.y_mm + y1)];
        }
        b
    }

    /// 对齐和等距。成组的当一个整体，锁定的不动；返回各元素的新位置。
    pub fn arrange(&self, how: &str) -> Vec<(usize, f32, f32)> {
        let ids = self.ids();
        let all = self.bounds(&ids);
        let mut units: Vec<(Vec<usize>, [f32; 4])> = Vec::new();
        for &i in &ids {
            let g = self.elements[i].group;
            match units.iter_mut().find(|u| g.is_some() && self.elements[u.0[0]].group == g) {
                Some(u) => u.0.push(i),
                None => units.push((vec![i], [0.0; 4])),
            }
        }
        for u in &mut units {
            u.1 = self.bounds(&u.0);
        }
        // 整个选择就是一组时，对齐组里的元素才有意义
        if units.len() == 1 {
            units = ids.iter().map(|&i| (vec![i], self.bounds(&[i]))).collect();
        }
        let mut shift = vec![[0.0_f32; 2]; units.len()];
        let axis = usize::from(matches!(how, "top" | "middle" | "bottom" | "vgap"));
        if matches!(how, "hgap" | "vgap") {
            let mut order: Vec<usize> = (0..units.len()).collect();
            order.sort_by(|&a, &b| units[a].1[axis].total_cmp(&units[b].1[axis]));
            let used: f32 = units.iter().map(|u| u.1[axis + 2] - u.1[axis]).sum();
            let gap = (all[axis + 2] - all[axis] - used) / (units.len().max(2) - 1) as f32;
            let mut at = all[axis];
            for k in order {
                shift[k][axis] = at - units[k].1[axis];
                at += units[k].1[axis + 2] - units[k].1[axis] + gap;
            }
        } else {
            for (k, u) in units.iter().enumerate() {
                shift[k][axis] = match how {
                    "left" | "top" => all[axis] - u.1[axis],
                    "right" | "bottom" => all[axis + 2] - u.1[axis + 2],
                    _ => (all[axis] + all[axis + 2] - u.1[axis] - u.1[axis + 2]) * 0.5,
                };
            }
        }
        let mut out = Vec::new();
        for (u, d) in units.iter().zip(shift) {
            for &i in &u.0 {
                let v = &self.elements[i].view;
                if !v.locked {
                    out.push((i, v.x_mm + d[0], v.y_mm + d[1]));
                }
            }
        }
        out
    }

    // ==================== 选区书写 ====================

    pub fn set_pick_mode(&mut self, on: bool, carry: bool) {
        self.pick = on.then(PickUi::default);
        self.drag = None;
        self.cursor = Cursor::Default;
        if on && self.mode == 2 {
            // 从右键「只写选中的内容」进来时，把选中的元素带上
            let ids = if carry { self.ids() } else { Vec::new() };
            self.select(None);
            if let (Some(p), false) = (&mut self.pick, ids.is_empty()) {
                p.els = ids;
                self.evs.push(Ev::Pick);
            }
        }
        self.dirty = true;
    }

    /// 换上某一页记着的选区。
    pub fn load_pick(&mut self, rects: Vec<[f32; 4]>, els: Vec<usize>) {
        if let Some(p) = &mut self.pick {
            *p = PickUi { rects, els, ..Default::default() };
            self.dirty = true;
        }
    }

    pub fn set_pick_view(&mut self, polys: Vec<Vec<[f32; 2]>>, strokes: usize) {
        if let Some(p) = &mut self.pick {
            p.cmds = polys_to_cmds(&polys);
            p.polys = polys;
            p.strokes = strokes;
            self.invalidate_sim();
            self.dirty = true;
        }
    }

    fn pick_release(&mut self, r: [f32; 4], moved: bool) {
        let hit = (self.mode == 2).then(|| self.hit_elem(r[0], r[1])).flatten();
        let mates = hit.map(|h| self.mates(h)).unwrap_or_default();
        let Some(p) = &mut self.pick else { return };
        if moved {
            p.rects.push([r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])]);
        } else if let Some(i) = p.rects.iter().rposition(|q| r[0] >= q[0] && r[0] <= q[2] && r[1] >= q[1] && r[1] <= q[3]) {
            // 点一下已有的框就去掉它
            p.rects.remove(i);
        } else if !mates.is_empty() {
            if mates.iter().all(|i| p.els.contains(i)) {
                p.els.retain(|i| !mates.contains(i));
            } else {
                p.els.extend(mates);
                p.els.sort_unstable();
                p.els.dedup();
            }
        } else {
            return;
        }
        self.evs.push(Ev::Pick);
    }

    /// 拖动时元素左上角允许的范围：至少留半个身位在纸内。
    fn move_limits(&self, e: &ExcelElementView) -> [f32; 4] {
        let [x0, x1, y0, y1] = rotated_offsets(e.w_mm, e.h_mm, e.rotation_deg);
        let (sw, sh) = ((x1 - x0).max(4.0), (y1 - y0).max(4.0));
        [-x0 - sw * 0.5, self.page_w - x0 - 2.0, -y0 - sh * 0.5, self.page_h - y0 - 2.0]
    }

    /// 方向键微调：按屏幕方向移动，纸张转过也对。
    pub fn nudge(&mut self, dx: f32, dy: f32) {
        let q = (jsr(self.angle / 90.0) as i32).rem_euclid(4);
        let (px, py) = match q {
            0 => (dx, dy),
            1 => (dy, -dx),
            2 => (-dx, -dy),
            _ => (-dy, dx),
        };
        if !self.multi.is_empty() {
            let ids: Vec<usize> = self.multi.iter().copied().filter(|&i| !self.elements[i].view.locked).collect();
            if ids.is_empty() {
                return;
            }
            // 多选一起挪也要限位（和单选、多选拖动一样）：按挪得最受限的那个元素收住，整组一起停
            let (mut px, mut py) = (px, py);
            for &i in &ids {
                let v = &self.elements[i].view;
                let lim = self.move_limits(v);
                px = px.min((lim[1] - v.x_mm).max(0.0)).max((lim[0] - v.x_mm).min(0.0));
                py = py.min((lim[3] - v.y_mm).max(0.0)).max((lim[2] - v.y_mm).min(0.0));
            }
            if px == 0.0 && py == 0.0 {
                return;
            }
            let to: Vec<_> = ids.iter().map(|&i| (i, r1(self.elements[i].view.x_mm + px), r1(self.elements[i].view.y_mm + py))).collect();
            self.put_many(&to);
            self.evs.push(Ev::Live);
            return self.stash_nudge(to, true);
        }
        let Some(id) = self.selected_elem().filter(|e| !e.view.locked).map(|e| e.view.id) else { return };
        let lim = self.move_limits(&self.elements[id].view);
        let e = &mut self.elements[id].view;
        // 与 JS `Math.max(min, Math.min(max, v))` 同序，范围颠倒时也不会 panic
        let nx = r1(e.x_mm + px).min(lim[1]).max(lim[0]);
        let ny = r1(e.y_mm + py).min(lim[3]).max(lim[2]);
        let (ox, oy) = (e.x_mm, e.y_mm);
        e.x_mm = nx;
        e.y_mm = ny;
        self.shift_polys(id, nx - ox, ny - oy);
        self.evs.push(Ev::Live);
        self.stash_nudge(vec![(id, nx, ny)], false);
    }

    /// 记下这次微调的位置，停手 [`NUDGE_IDLE`] 秒后由 `tick` 交给后端；换了一批元素就先把上一批交掉。
    fn stash_nudge(&mut self, to: Vec<(usize, f32, f32)>, many: bool) {
        let same = self.nudge.as_ref().is_some_and(|p| p.many == many && p.to.iter().map(|t| t.0).eq(to.iter().map(|t| t.0)));
        if !same {
            self.flush_nudge();
        }
        self.nudge = Some(PendingNudge { to, many, idle: 0.0 });
        self.dirty = true;
    }

    /// 方向键挪了还没交给后端的话现在就交（点别处、按别的键之前调用，免得后面的操作跑在它前头）。
    pub fn flush_nudge(&mut self) {
        let Some(p) = self.nudge.take() else { return };
        let n = self.elements.len();
        if p.to.iter().any(|&(i, ..)| i >= n) {
            return;
        }
        if p.many {
            self.evs.push(Ev::Place(p.to));
        } else if let Some(&(id, x, y)) = p.to.first() {
            self.evs.push(Ev::Commit(id, BoxTransformOp::Move { x_mm: x, y_mm: y }));
        }
    }

    /// 有没有方向键挪了还没交给后端的位置。
    pub fn nudge_pending(&self) -> bool {
        self.nudge.is_some()
    }

    /// 先在界面上挪到位（连笔画一起），后端快照回来之前不闪。
    fn put_many(&mut self, to: &[(usize, f32, f32)]) {
        for &(i, x, y) in to {
            let v = &mut self.elements[i].view;
            let (ox, oy) = (v.x_mm, v.y_mm);
            (v.x_mm, v.y_mm) = (x, y);
            self.shift_polys(i, x - ox, y - oy);
        }
        self.dirty = true;
    }

    fn shift_polys(&mut self, id: usize, dx: f32, dy: f32) {
        let e = &mut self.elements[id];
        for p in e.view.polylines_mm.iter_mut().flatten() {
            p[0] += dx;
            p[1] += dy;
        }
        e.cmds = polys_to_cmds(&e.view.polylines_mm);
    }

    /// 窗口失焦或按 Esc：撤掉没做完的拖动。
    pub fn cancel(&mut self) {
        match self.drag.take() {
            Some(Drag::Move { id, orig, .. }) => {
                if let Some(e) = self.elements.get_mut(id) {
                    [e.view.x_mm, e.view.y_mm] = orig;
                    self.evs.push(Ev::Live);
                }
            }
            Some(Drag::Rotate { id, orig, .. }) => {
                if let Some(e) = self.elements.get_mut(id) {
                    [e.view.x_mm, e.view.y_mm, e.view.rotation_deg] = orig;
                    self.evs.push(Ev::Live);
                }
            }
            Some(Drag::Resize { .. }) => self.evs.push(Ev::Live),
            Some(Drag::Divider { id, moved: true, .. }) => {
                if let Some(e) = self.elements.get_mut(id) {
                    e.cmds = polys_to_cmds(&e.view.polylines_mm);
                }
            }
            Some(Drag::Many { at, .. }) => {
                for (i, x, y) in at {
                    if let Some(e) = self.elements.get_mut(i) {
                        (e.view.x_mm, e.view.y_mm) = (x, y);
                    }
                }
                self.evs.push(Ev::Live);
            }
            // 拖坐标原点拖到一半按 Esc：放回原处（后端还没收到新位置）
            Some(Drag::Origin { orig, .. }) => {
                self.origin_offset = orig;
                self.evs.push(Ev::Live);
            }
            _ => {}
        }
        self.space_down = false;
        self.snap = (None, None);
        self.hud = None;
        self.cursor = Cursor::Default;
        self.dirty = true;
    }

    pub fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// 拖动缩放时的预览尺寸，左栏检查器实时显示用。
    pub fn live_size(&self, id: usize) -> Option<(f32, f32)> {
        match &self.drag {
            Some(Drag::Resize { id: i, w, h, .. }) if *i == id => Some((*w, *h)),
            _ => None,
        }
    }

    // ==================== 命中测试与磁吸 ====================

    fn local_mm(e: &ExcelElementView, mx: f32, my: f32) -> [f32; 2] {
        rot2(mx - e.x_mm, my - e.y_mm, -e.rotation_deg)
    }

    fn elem_point(&self, e: &ExcelElementView, lx: f32, ly: f32) -> [f32; 2] {
        let d = rot2(lx, ly, e.rotation_deg);
        self.mm_to_screen(e.x_mm + d[0], e.y_mm + d[1])
    }

    fn hit_handle(&self, e: &ExcelElementView, sx: f32, sy: f32) -> Option<Handle> {
        // 小元素：手柄往里只占四分之一，不然整个元素都是手柄，拖不动位置
        let m = self.screen_to_mm(sx, sy);
        let [ix, iy] = Self::local_mm(e, m[0], m[1]);
        let inside = ix >= 0.0 && ix <= e.w_mm && iy >= 0.0 && iy <= e.h_mm;
        let cap = if inside { e.w_mm.min(e.h_mm) * self.px_per_mm() * 0.25 } else { f32::MAX };
        let near = |lx: f32, ly: f32, r: f32| {
            let r = r.min(cap);
            let p = self.elem_point(e, lx, ly);
            (sx - p[0]).hypot(sy - p[1]) <= r
        };
        let off = 18.0 / self.px_per_mm().max(0.4);
        if near(e.w_mm * 0.5, -off, 10.0) {
            Some(Handle::Rotate)
        } else if near(e.w_mm, e.h_mm, 10.0) {
            Some(Handle::Se)
        } else if near(e.w_mm, e.h_mm * 0.5, 8.5) {
            Some(Handle::E)
        } else if near(e.w_mm * 0.5, e.h_mm, 8.5) {
            Some(Handle::S)
        } else {
            None
        }
    }

    fn hit_elem(&self, mx: f32, my: f32) -> Option<usize> {
        self.elements.iter().rposition(|e| {
            let [lx, ly] = Self::local_mm(&e.view, mx, my);
            lx >= -1.8 && lx <= e.view.w_mm + 1.8 && ly >= -1.8 && ly <= e.view.h_mm + 1.8
        })
    }

    fn hit_cell(&self, e: &Elem, mx: f32, my: f32) -> Option<(usize, usize)> {
        let sh = e.sheet.as_ref()?;
        let [lx, ly] = Self::local_mm(&e.view, mx, my);
        let (w, h) = (e.view.w_mm, e.view.h_mm);
        if lx < -0.5 || lx > w + 0.5 || ly < -0.5 || ly > h + 0.5 || sh.widths.is_empty() || sh.heights.is_empty() {
            return None;
        }
        let find = |v: &[f32], span: f32, p: f32| {
            let total: f32 = v.iter().map(|x| x.max(1.0)).sum();
            let mut acc = 0.0;
            v.iter()
                .position(|x| {
                    acc += x.max(1.0) / total * span;
                    p <= acc + 1e-4
                })
                .unwrap_or(v.len() - 1)
        };
        let col = find(&sh.widths, w, lx.clamp(0.0, w.max(0.0)));
        let row = find(&sh.heights, h, ly.clamp(0.0, h.max(0.0)));
        let merged = sh.merges.iter().find(|m| row >= m.0 && row <= m.1 && col >= m.2 && col <= m.3);
        Some(merged.map_or((row, col), |m| (m.0, m.2)))
    }

    fn hit_grid_row(&self, mx: f32, my: f32) -> Option<i32> {
        if self.mode != 3 || mx < -2.0 || mx > self.page_w + 2.0 || my < -2.0 || my > self.page_h + 2.0 {
            return None;
        }
        let (_, rows, rg, _) = self.grid;
        let ch = (self.page_h - (rows - 1) as f32 * rg) / rows as f32;
        let stride = (ch + rg).max(0.5);
        Some(((my.min(self.page_h - 0.01).max(0.0) / stride).floor() as i32).clamp(0, rows - 1))
    }

    /// 点在一行末尾的后面：光标留在这一行。
    fn hit_eol(&self, idx: usize, my: f32) -> Option<usize> {
        let g = self.word.geom.as_ref()?;
        let line = g.lines.iter().find(|l| my <= g.top_gap_mm + l.line_ty_mm + g.line_h_mm.max(1.0)).or(g.lines.last())?;
        line.chars.last().filter(|c| c.index + 1 == idx && !matches!(c.ch, 10 | 12)).map(|_| idx)
    }

    fn hit_word(&self, mx: f32, my: f32) -> usize {
        let Some(g) = self.word.geom.as_ref() else { return 0 };
        let lh = g.line_h_mm.max(1.0);
        let Some(line) = g.lines.iter().find(|l| my <= g.top_gap_mm + l.line_ty_mm + lh).or(g.lines.last()) else {
            return 0;
        };
        Self::char_at(line, mx).unwrap_or(g.total_chars)
    }

    /// 一行里离横坐标 `mx` 最近的光标位置。
    fn char_at(line: &bh_layout::word::WordLineGeomMm, mx: f32) -> Option<usize> {
        let hit = line.chars.iter().find(|c| c.ch == 10 || c.ch == 12 || mx <= c.x_mm + c.adv_mm.max(0.5) * 0.5);
        hit.map(|c| c.index).or_else(|| line.chars.last().map(|c| c.index + 1))
    }

    /// 文字页上下方向键、Home、End 要把光标挪到哪。没有内容返回 `None`。
    pub fn word_goto(&mut self, to: &str) -> Option<usize> {
        let eol = self.word.eol.take() == Some(self.word.cursor);
        let (n, tail) = self.goto_line(to, eol)?;
        self.word.eol = tail.then_some(n);
        Some(n)
    }

    /// 新位置，和它是不是算在那一行的行尾。
    fn goto_line(&self, to: &str, eol: bool) -> Option<(usize, bool)> {
        let g = self.word.geom.as_ref()?;
        let cur = self.word.cursor;
        let lines: Vec<_> = g.lines.iter().filter(|l| !l.chars.is_empty()).collect();
        let has = |l: &&bh_layout::word::WordLineGeomMm| l.chars.iter().any(|c| c.index == cur);
        let last = |l: &bh_layout::word::WordLineGeomMm| l.chars[l.chars.len() - 1].clone();
        // 光标在某个字前面，或者在一行最后一个字后面
        let (i, x) = match lines.iter().position(has).filter(|_| !eol) {
            Some(i) => (i, lines[i].chars.iter().find(|c| c.index == cur)?.x_mm),
            None => {
                let i = lines.iter().position(|l| last(l).index + 1 == cur)?;
                let c = last(lines[i]);
                // 全文以换行结尾：光标在下面那个空行的开头
                if matches!(c.ch, 10 | 12) {
                    let n = match to {
                        "up" => lines[i].chars[0].index,
                        "down" => cur + 1,
                        _ => cur,
                    };
                    return Some((n, false));
                }
                (i, c.x_mm + c.adv_mm)
            }
        };
        let tail = |l: &bh_layout::word::WordLineGeomMm, n: usize| (n, last(l).index + 1 == n);
        match to {
            "home" => Some((lines[i].chars[0].index, false)),
            "end" => {
                let c = last(lines[i]);
                Some(tail(lines[i], if matches!(c.ch, 10 | 12) { c.index } else { c.index + 1 }))
            }
            // 到了这一页的头尾就走到上一页末尾、下一页开头
            "up" if i == 0 => Some((lines[0].chars[0].index.saturating_sub(1), false)),
            "up" => Self::char_at(lines[i - 1], x).map(|n| tail(lines[i - 1], n)),
            _ if i + 1 < lines.len() => Self::char_at(lines[i + 1], x).map(|n| tail(lines[i + 1], n)),
            _ => Some((last(lines[i]).index + 1, false)),
        }
    }

    fn hit_divider(&self, e: &Elem, sx: f32, sy: f32) -> Option<(bool, usize)> {
        let (ws, hs) = e.sheet.as_ref()?.metrics();
        let m = self.screen_to_mm(sx, sy);
        let [lx, ly] = Self::local_mm(&e.view, m[0], m[1]);
        let s = self.px_per_mm().max(0.5);
        let tol = 7.0 / s;
        let find = |v: &[f32], p: f32| {
            let mut acc = 0.0;
            v.iter().position(|w| {
                acc += w * MM_PER_PX96;
                (p - acc).abs() <= tol
            })
        };
        if (ly + 4.0 / s).abs() <= tol * 1.4 {
            if let Some(c) = find(&ws, lx) {
                return Some((true, c));
            }
        }
        if (lx + 4.0 / s).abs() <= tol * 1.4 {
            if let Some(r) = find(&hs, ly) {
                return Some((false, r));
            }
        }
        None
    }

    /// 点在表格里看得见的线上（含右边和下边的边线）：列线还是行线、第几条。
    fn hit_line(&self, e: &Elem, mx: f32, my: f32) -> Option<(bool, usize)> {
        let sh = e.sheet.as_ref()?;
        let [lx, ly] = Self::local_mm(&e.view, mx, my);
        let (ws, hs) = sh.metrics();
        let tol = (4.0 / self.px_per_mm().max(0.5)).min(1.6);
        let near = |v: &[f32], p: f32| {
            let mut acc = 0.0;
            let d = v.iter().map(|w| {
                acc += w * MM_PER_PX96;
                (p - acc).abs()
            });
            d.enumerate().min_by(|a, b| a.1.total_cmp(&b.1)).filter(|x| x.1 <= tol).map(|x| x.0)
        };
        let cell = |v: &[f32], p: f32| {
            let mut acc = 0.0;
            v.iter().position(|w| {
                acc += w * MM_PER_PX96;
                p <= acc
            })
        };
        if lx < 0.0 || ly < 0.0 {
            return None;
        }
        if let (Some(i), Some(r)) = (near(&ws, lx), cell(&hs, ly)) {
            if sh.block(r, i)[3] == i {
                return Some((true, i));
            }
        }
        if let (Some(i), Some(c)) = (near(&hs, ly), cell(&ws, lx)) {
            if sh.block(i, c)[1] == i {
                return Some((false, i));
            }
        }
        None
    }

    /// 拖表格线的落点（表格里的毫米）：先吸附底图线、其他元素和其他表格的线、纸边，都不近就取整数毫米的宽度。
    /// 第二项是吸到的纸面位置。按住 Alt 不吸附。
    fn line_snap(&self, id: usize, col: bool, p: f32, prev: f32, off: bool) -> (f32, Option<f32>) {
        if off {
            return (p, None);
        }
        let v = &self.elements[id].view;
        let k = if col { 0 } else { 1 };
        let base = [v.x_mm, v.y_mm][k];
        if v.rotation_deg == 0.0 {
            let page = [self.page_w, self.page_h][k];
            let mut list = vec![0.0, 15.0, page * 0.5, page - 15.0, page];
            list.extend(if col { &self.bg_lines.0 } else { &self.bg_lines.1 });
            for (_, o) in self.elements.iter().enumerate().filter(|(i, o)| *i != id && o.view.rotation_deg == 0.0) {
                let (at, len) = [(o.view.x_mm, o.view.w_mm), (o.view.y_mm, o.view.h_mm)][k];
                list.extend([at, at + len]);
                if let Some(sh) = &o.sheet {
                    let (w, h) = sh.metrics();
                    let mut acc = at;
                    for x in if col { w } else { h } {
                        acc += x * MM_PER_PX96;
                        list.push(acc);
                    }
                }
            }
            let tol = (6.0 / self.px_per_mm()).clamp(0.6, 2.0);
            let hit = list.into_iter().min_by(|a, b| (a - base - p).abs().total_cmp(&(b - base - p).abs()));
            if let Some(x) = hit.filter(|x| (x - base - p).abs() <= tol) {
                return (x - base, Some(x));
            }
        }
        (prev + (p - prev).round().max(1.0), None)
    }

    /// 表格里选中的格子；选的已经不是这张表就没有。
    pub fn cells(&self) -> Option<[usize; 4]> {
        self.cells.filter(|c| self.mode == 2 && self.selected == Some(c.0) && self.multi.is_empty()).map(|c| c.1)
    }

    pub fn set_cells(&mut self, id: usize, s: [usize; 4]) {
        self.cells = Some((id, s));
        self.dirty = true;
        self.evs.push(Ev::Selection);
    }

    pub fn clear_cells(&mut self) -> bool {
        self.dirty = true;
        let had = self.cells().is_some();
        self.cells = None;
        if had {
            self.evs.push(Ev::Selection);
        }
        had
    }

    /// 表格 `id` 的一块格子在画布上的外框（像素）：左、上、宽、高。
    pub fn cells_box(&self, id: usize, s: [usize; 4]) -> Option<[f32; 4]> {
        let e = self.elements.get(id)?;
        let [x0, y0, x1, y1] = e.sheet.as_ref()?.area(s);
        let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for (x, y) in [(x0, y0), (x1, y0), (x1, y1), (x0, y1)] {
            let p = self.elem_point(&e.view, x, y);
            b = [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])];
        }
        Some([b[0], b[1], b[2] - b[0], b[3] - b[1]])
    }

    /// 拖线过程中重排好的笔画；已经松手就不要了。
    pub fn set_divider_polys(&mut self, id: usize, polys: &[Vec<[f32; 2]>]) {
        if matches!(self.drag, Some(Drag::Divider { id: i, moved: true, .. }) if i == id) {
            if let Some(e) = self.elements.get_mut(id) {
                e.cmds = polys_to_cmds(polys);
                self.dirty = true;
            }
        }
    }

    /// 吸附到纸边、15mm 边距、纸中线和其他元素的边与中线。
    fn magnet(&mut self, ids: &[usize], x: f32, y: f32, [x0, x1, y0, y1]: [f32; 4], off: bool) -> [f32; 2] {
        if off {
            self.snap = (None, None);
            return [x, y];
        }
        let thresh = (6.5 / self.px_per_mm()).clamp(1.2, 3.0);
        let mut cx = vec![0.0, 15.0, self.page_w * 0.5, self.page_w - 15.0, self.page_w];
        let mut cy = vec![0.0, 15.0, self.page_h * 0.5, self.page_h - 15.0, self.page_h];
        for (i, o) in self.elements.iter().enumerate() {
            if ids.contains(&i) {
                continue;
            }
            let o = &o.view;
            let [x0, x1, y0, y1] = rotated_offsets(o.w_mm, o.h_mm, o.rotation_deg);
            cx.extend([o.x_mm + x0, o.x_mm + (x0 + x1) * 0.5, o.x_mm + x1]);
            cy.extend([o.y_mm + y0, o.y_mm + (y0 + y1) * 0.5, o.y_mm + y1]);
        }
        // 往表格上放图时，格子的线和格子正中都能对
        for (_, e) in self.elements.iter().enumerate().filter(|(i, e)| !ids.contains(i) && e.view.rotation_deg == 0.0) {
            if let Some(sh) = &e.sheet {
                let (w, h) = sh.metrics();
                for (v, at, out) in [(w, e.view.x_mm, &mut cx), (h, e.view.y_mm, &mut cy)] {
                    let mut acc = at;
                    for x in v {
                        out.push(acc + x * MM_PER_PX96 * 0.5);
                        acc += x * MM_PER_PX96;
                        out.push(acc);
                    }
                }
            }
        }
        let best = |raw: f32, a: f32, b: f32, cand: &[f32]| {
            let mut hit: Option<(f32, f32)> = None;
            for anchor in [a, (a + b) * 0.5, b] {
                for &c in cand {
                    let d = c - (raw + anchor);
                    if d.abs() <= thresh && hit.is_none_or(|(bd, _)| d.abs() < bd.abs()) {
                        hit = Some((d, c));
                    }
                }
            }
            hit
        };
        let (hx, hy) = (best(x, x0, x1, &cx), best(y, y0, y1, &cy));
        self.snap = (hx.map(|v| v.1), hy.map(|v| v.1));
        [x + hx.map_or(0.0, |v| v.0), y + hy.map_or(0.0, |v| v.0)]
    }

    // ==================== 鼠标 ====================

    fn start_pan(&mut self, sx: f32, sy: f32) {
        self.set_auto_fit(false);
        self.cursor = Cursor::Grabbing;
        self.drag = Some(Drag::Pan { sx, sy, ox: self.pan[0], oy: self.pan[1] });
    }

    pub fn press(&mut self, sx: f32, sy: f32, middle: bool, shift: bool) {
        self.flush_nudge();
        self.evs.push(Ev::Dismiss);
        let [mx, my] = self.screen_to_mm(sx, sy);
        // 正在书写时画面上只有这次的刀路、看不见元素：只许拖着看，别选中、拖动、删掉看不见的东西
        if middle || self.space_down || (self.live.is_some() && !self.sim_active) {
            return self.start_pan(sx, sy);
        }
        if self.pick.is_some() && !self.sim_active && self.live.is_none() {
            self.drag = Some(Drag::Marquee { x0: mx, y0: my, x1: mx, y1: my, pick: true, add: true, moved: false });
            return;
        }
        if self.mode == 1
            && !self.sim_active
            && self.live.is_none()
            && mx >= -5.0
            && mx <= self.page_w + 5.0
            && my >= -5.0
            && my <= self.page_h + 5.0
        {
            let idx = self.hit_word(mx, my);
            let w = &self.word;
            let anchor = match shift {
                false => idx,
                // 已经有选区：从选区的另一头接着选
                true if w.start < w.end && w.cursor == w.start => w.end,
                true if w.start < w.end => w.start,
                true => w.cursor,
            };
            self.set_word_selection(idx, anchor, idx, true);
            self.word.eol = self.hit_eol(idx, my);
            self.drag = Some(Drag::WordSelect { anchor, cur: idx });
            self.evs.push(Ev::WordFocus);
            return;
        }
        if self.mode == 2 && !self.sim_active {
            // 拖坐标原点手柄（EBB 机型不能拖）
            if self.origin_drag {
                let o = self.axes_origin();
                if (sx - o[0]).hypot(sy - o[1]) <= 10.0 {
                    self.drag = Some(Drag::Origin { sx, sy, orig: self.origin_offset, moved: false });
                    self.cursor = Cursor::Move;
                    return;
                }
            }
            if let Some(e) = self.selected_elem().filter(|e| !e.view.locked) {
                let v = &e.view;
                let id = v.id;
                match self.hit_handle(v, sx, sy) {
                    Some(Handle::Rotate) => {
                        let d = rot2(v.w_mm * 0.5, v.h_mm * 0.5, v.rotation_deg);
                        let center = [v.x_mm + d[0], v.y_mm + d[1]];
                        let c = self.mm_to_screen(center[0], center[1]);
                        self.drag = Some(Drag::Rotate {
                            id,
                            orig: [v.x_mm, v.y_mm, v.rotation_deg],
                            center,
                            sx,
                            sy,
                            c,
                            start: (sy - c[1]).atan2(sx - c[0]),
                            rot: v.rotation_deg,
                            moved: false,
                        });
                        return;
                    }
                    Some(axis) => {
                        self.drag = Some(Drag::Resize { axis, id, sx, sy, w: v.w_mm, h: v.h_mm, moved: false });
                        return;
                    }
                    None => {}
                }
                // 手柄先判断（悬停也是手柄优先）：表格的旋转手柄就在顶上，下半截和列线拖动区重叠，先判列线会把手柄抢走
                if let Some((col, index)) = self.hit_divider(e, sx, sy) {
                    let (widths, heights) = e.sheet.as_ref().map(SheetInfo::metrics).unwrap_or_default();
                    let orig = if col { widths.clone() } else { heights.clone() };
                    self.drag = Some(Drag::Divider { col, id, index, widths, heights, orig, sx, sy, inner: false, at: 0.0, moved: false });
                    self.cursor = if col { Cursor::ColResize } else { Cursor::RowResize };
                    return;
                }
                if let Some((col, index)) = self.hit_line(e, mx, my).filter(|_| !shift) {
                    let (widths, heights) = e.sheet.as_ref().map(SheetInfo::metrics).unwrap_or_default();
                    let orig = if col { widths.clone() } else { heights.clone() };
                    let inner = index + 1 < orig.len();
                    self.drag = Some(Drag::Divider { col, id, index, widths, heights, orig, sx, sy, inner, at: 0.0, moved: false });
                    self.cursor = if col { Cursor::ColResize } else { Cursor::RowResize };
                    return;
                }
            }
            if let Some(hit) = self.hit_elem(mx, my) {
                if shift && self.selected == Some(hit) {
                    // 选中的表格里按住 Shift 点：从已选的格子扩到这一格
                    let e = &self.elements[hit];
                    if let (Some(sh), Some((r, c))) = (&e.sheet, self.hit_cell(e, mx, my)) {
                        let b = sh.block(r, c);
                        let s = self.cells().map_or(b, |old| sh.join(old, b));
                        self.set_cells(hit, s);
                        return;
                    }
                }
                let mates = self.mates(hit);
                if shift {
                    let mut ids = self.ids();
                    if mates.iter().all(|i| ids.contains(i)) {
                        ids.retain(|i| !mates.contains(i));
                    } else {
                        ids.extend(mates);
                    }
                    return self.select_many(ids);
                }
                // 双击进组单独选中的那个，可以单独拖
                let alone = self.selected == Some(hit);
                if self.multi.contains(&hit) || (mates.len() > 1 && !alone) {
                    if !self.multi.contains(&hit) {
                        self.select_many(mates);
                    }
                    let at: Vec<_> = self
                        .multi
                        .iter()
                        .map(|&i| &self.elements[i].view)
                        .filter(|v| !v.locked)
                        .map(|v| (v.id, v.x_mm, v.y_mm))
                        .collect();
                    if !at.is_empty() {
                        let box0 = self.bounds(&at.iter().map(|a| a.0).collect::<Vec<_>>());
                        self.drag = Some(Drag::Many { hit, mx, my, at, box0, moved: false });
                    }
                    return;
                }
                let again = self.selected == Some(hit);
                if !again {
                    self.select_pop = 0.3;
                    self.cells = None;
                }
                self.multi.clear();
                self.selected = Some(hit);
                self.evs.push(Ev::Selection);
                let v = &self.elements[hit].view;
                if !v.locked {
                    self.drag = Some(Drag::Move { id: hit, mx, my, orig: [v.x_mm, v.y_mm], again, moved: false });
                }
                self.dirty = true;
                return;
            }
            if shift || self.box_select {
                self.drag = Some(Drag::Marquee { x0: mx, y0: my, x1: mx, y1: my, pick: false, add: shift, moved: false });
                return;
            }
            self.cells = None;
            if self.selected.take().is_some() | !std::mem::take(&mut self.multi).is_empty() {
                self.evs.push(Ev::Selection);
                self.dirty = true;
            }
        }
        self.start_pan(sx, sy);
    }

    pub fn right_press(&mut self, sx: f32, sy: f32) {
        self.flush_nudge();
        self.evs.push(Ev::Dismiss);
        // 和左键一样：正在书写时画面上看不见元素，别选中看不见的东西、也别弹出删除之类的菜单
        if self.live.is_some() && !self.sim_active {
            return;
        }
        let [mx, my] = self.screen_to_mm(sx, sy);
        let mut cell = None;
        if self.pick.is_some() {
            return self.evs.push(Ev::Context { x: sx, y: sy, grid_row: None, cell: None });
        }
        match self.mode {
            2 => {
                if let Some(hit) = self.hit_elem(mx, my).filter(|h| Some(*h) != self.selected && !self.multi.contains(h)) {
                    self.select_many(self.mates(hit));
                }
                cell = self.selected_elem().and_then(|e| self.hit_cell(e, mx, my));
                if let (Some((r, c)), Some(id)) = (cell, self.selected) {
                    let out = self.cells().is_none_or(|s| r < s[0] || r > s[1] || c < s[2] || c > s[3]);
                    if let Some(b) = self.elements[id].sheet.as_ref().filter(|_| out).map(|sh| sh.block(r, c)) {
                        self.set_cells(id, b);
                    }
                }
            }
            1 => self.word.focused = true,
            3 => {}
            _ => return,
        }
        let grid_row = self.hit_grid_row(mx, my);
        self.evs.push(Ev::Context { x: sx, y: sy, grid_row, cell });
    }

    pub fn double_click(&mut self, sx: f32, sy: f32) {
        self.flush_nudge();
        if self.mode != 2 || self.sim_active || self.pick.is_some() || self.live.is_some() {
            return;
        }
        let [mx, my] = self.screen_to_mm(sx, sy);
        if let Some(hit) = self.hit_elem(mx, my) {
            self.drag = None;
            self.multi.clear();
            self.selected = Some(hit);
            self.evs.push(Ev::Selection);
            let e = &self.elements[hit];
            if let Some((r, c)) = self.hit_cell(e, mx, my).filter(|_| !e.view.locked) {
                return self.evs.push(Ev::Cell(hit, r, c));
            }
            self.evs.push(Ev::Edit(hit));
        }
    }

    pub fn leave(&mut self) {
        if self.hover.take().is_some() {
            self.dirty = true;
        }
        self.evs.push(Ev::Coords(None));
    }

    fn update_hover(&mut self, sx: f32, sy: f32, mx: f32, my: f32) {
        self.cursor = if self.pick.is_some() && !self.sim_active {
            Cursor::Crosshair
        } else if self.mode == 2 && !self.sim_active {
            let handle = self.selected_elem().filter(|e| !e.view.locked).and_then(|e| self.hit_handle(&e.view, sx, sy));
            let line = self.selected_elem().filter(|e| !e.view.locked).and_then(|e| self.hit_divider(e, sx, sy).or_else(|| self.hit_line(e, mx, my)));
            let line = line.map(|(col, _)| if col { Cursor::ColResize } else { Cursor::RowResize });
            let hit = self.hit_elem(mx, my);
            if hit != self.hover {
                self.hover = hit;
                self.dirty = true;
            }
            match handle {
                Some(Handle::Se) => Cursor::NwseResize,
                Some(Handle::E) => Cursor::EwResize,
                Some(Handle::S) => Cursor::NsResize,
                Some(Handle::Rotate) => Cursor::Crosshair,
                None if line.is_some() => line.unwrap_or(Cursor::Move),
                None if hit.is_some() => Cursor::Move,
                None if self.box_select => Cursor::Crosshair,
                None => Cursor::Default,
            }
        } else if self.mode == 1 && !self.sim_active && self.live.is_none() {
            let on = mx >= 0.0 && mx <= self.page_w && my >= 0.0 && my <= self.page_h;
            if on { Cursor::Text } else { Cursor::Default }
        } else {
            Cursor::Default
        };
    }

    pub fn mouse_move(&mut self, sx: f32, sy: f32, shift: bool, alt: bool) {
        let [mx, my] = self.screen_to_mm(sx, sy);
        if sx >= 0.0 && sy >= 0.0 && sx <= self.w && sy <= self.h {
            self.evs.push(Ev::Coords(Some((mx, my))));
            if self.drag.is_none() && !self.space_down {
                self.update_hover(sx, sy, mx, my);
            }
        }
        let Some(mut drag) = self.drag.take() else { return };
        let mut draw = true;
        match &mut drag {
            Drag::WordSelect { anchor, cur } => {
                let idx = self.hit_word(mx, my);
                draw = idx != *cur;
                if draw {
                    *cur = idx;
                    self.set_word_selection(idx, *anchor, idx, true);
                }
            }
            Drag::Origin { sx: x0, sy: y0, orig, moved } => {
                let s = self.px_per_mm();
                self.origin_offset = [r1(orig[0] + (sx - *x0) / s), r1(orig[1] + (sy - *y0) / s)];
                *moved = true;
            }
            Drag::Pan { sx: x0, sy: y0, ox, oy } => {
                self.pan = [*ox + sx - *x0, *oy + sy - *y0];
                self.target_pan = self.pan;
            }
            Drag::Move { id, mx: x0, my: y0, orig, moved, .. } => {
                let (dx, dy) = (mx - *x0, my - *y0);
                *moved |= dx.hypot(dy) > 0.2;
                draw = *moved && *id < self.elements.len();
                if draw {
                    let (lim, w, h, rot) = {
                        let v = &self.elements[*id].view;
                        (self.move_limits(v), v.w_mm, v.h_mm, v.rotation_deg)
                    };
                    let x = (orig[0] + dx).min(lim[1]).max(lim[0]);
                    let y = (orig[1] + dy).min(lim[3]).max(lim[2]);
                    let p = self.magnet(&[*id], x, y, rotated_offsets(w, h, rot), alt);
                    let v = &mut self.elements[*id].view;
                    v.x_mm = r1(p[0]);
                    v.y_mm = r1(p[1]);
                    self.hud = Some((sx, sy, format!("X {:.1}   Y {:.1} mm", v.x_mm, v.y_mm)));
                    self.evs.push(Ev::Live);
                }
            }
            Drag::Many { mx: x0, my: y0, at, box0, moved, .. } => {
                let (dx, dy) = (mx - *x0, my - *y0);
                *moved |= dx.hypot(dy) > 0.2;
                draw = *moved && at.iter().all(|a| a.0 < self.elements.len());
                if draw {
                    let (w, h) = (box0[2] - box0[0], box0[3] - box0[1]);
                    // 整块至少留半个身位在纸内
                    let x = (box0[0] + dx).min(self.page_w - 2.0).max(-w * 0.5);
                    let y = (box0[1] + dy).min(self.page_h - 2.0).max(-h * 0.5);
                    let ids: Vec<usize> = at.iter().map(|a| a.0).collect();
                    let p = self.magnet(&ids, x, y, [0.0, w, 0.0, h], alt);
                    let (dx, dy) = (r1(p[0] - box0[0]), r1(p[1] - box0[1]));
                    for &(i, ox, oy) in at.iter() {
                        let v = &mut self.elements[i].view;
                        (v.x_mm, v.y_mm) = (ox + dx, oy + dy);
                    }
                    self.hud = Some((sx, sy, format!("{} 个元素  移动 {dx:.1}, {dy:.1} mm", at.len())));
                    self.evs.push(Ev::Live);
                }
            }
            Drag::Marquee { x0, y0, x1, y1, moved, .. } => {
                (*x1, *y1) = (mx, my);
                let s = self.px_per_mm();
                *moved |= ((mx - *x0) * s).hypot((my - *y0) * s) > 4.0;
                if *moved {
                    self.hud = Some((sx, sy, format!("{:.1} × {:.1} mm", (mx - *x0).abs(), (my - *y0).abs())));
                }
            }
            Drag::Divider { col, id, index, widths, heights, orig, sx: x0, sy: y0, inner, at, moved } => {
                *moved |= (sx - *x0).hypot(sy - *y0) > 2.0;
                draw = *moved && *id < self.elements.len();
                if draw {
                    let l = Self::local_mm(&self.elements[*id].view, mx, my);
                    let (along, across) = if *col { (l[0], l[1]) } else { (l[1], l[0]) };
                    *at = across;
                    let prev = orig[..*index].iter().sum::<f32>() * MM_PER_PX96;
                    let (to, hit) = self.line_snap(*id, *col, along, prev, alt);
                    let mut v = ((to - prev) / MM_PER_PX96).max(8.0);
                    let arr = if *col { &mut *widths } else { &mut *heights };
                    let mut more = String::new();
                    if *inner {
                        let both = orig[*index] + orig[*index + 1];
                        v = v.min(both - 8.0);
                        arr[*index + 1] = both - v;
                        more = format!("｜{} {:.1} mm", if *col { "右边" } else { "下边" }, (both - v) * MM_PER_PX96);
                    }
                    arr[*index] = v;
                    let what = if *col { "列宽" } else { "行高" };
                    let snap = if hit.is_some() { "  已对齐" } else { "" };
                    self.hud = Some((sx, sy, format!("第 {} {what}：{:.1} mm{more}{snap}", *index + 1, v * MM_PER_PX96)));
                    self.snap = if *col { (hit, None) } else { (None, hit) };
                    self.evs.push(Ev::DividerLive { id: *id, widths: widths.clone(), heights: heights.clone() });
                }
            }
            Drag::Resize { axis, id, sx: x0, sy: y0, w, h, moved } => {
                *moved |= (sx - *x0).hypot(sy - *y0) > 2.0;
                draw = *moved && *id < self.elements.len();
                if draw {
                    let l = Self::local_mm(&self.elements[*id].view, mx, my);
                    if *axis != Handle::S {
                        *w = r1(l[0].max(5.0));
                    }
                    if *axis != Handle::E {
                        *h = r1(l[1].max(5.0));
                    }
                    self.hud = Some((sx, sy, format!("{w:.1} × {h:.1} mm")));
                    self.evs.push(Ev::Live);
                }
            }
            Drag::Rotate { id, orig, center, sx: x0, sy: y0, c, start, rot, moved } => {
                *moved |= (sx - *x0).hypot(sy - *y0) > 2.0;
                draw = *moved && *id < self.elements.len();
                if draw {
                    let a = (sy - c[1]).atan2(sx - c[0]) - *start;
                    let deg = orig[2] + a.sin().atan2(a.cos()).to_degrees();
                    *rot = if shift { jsr(deg / 15.0) * 15.0 } else { jsr(deg * 2.0) / 2.0 };
                    let v = &mut self.elements[*id].view;
                    let d = rot2(v.w_mm * 0.5, v.h_mm * 0.5, *rot);
                    v.x_mm = r1(center[0] - d[0]);
                    v.y_mm = r1(center[1] - d[1]);
                    v.rotation_deg = *rot;
                    let tip = if shift { " (15°吸附)" } else { "" };
                    self.hud = Some((sx, sy, format!("{rot:.1}°{tip}")));
                    self.evs.push(Ev::Live);
                }
            }
        }
        self.drag = Some(drag);
        self.dirty |= draw;
    }

    pub fn release(&mut self) {
        let Some(drag) = self.drag.take() else { return };
        self.snap = (None, None);
        self.hud = None;
        if !self.space_down {
            self.cursor = Cursor::Default;
        }
        self.dirty = true;
        match drag {
            Drag::Origin { moved: true, .. } => {
                self.evs.push(Ev::OriginEnd(self.origin_offset[0], self.origin_offset[1]));
            }
            Drag::WordSelect { anchor, cur } => {
                self.evs.push(Ev::WordCommit { cursor: cur, start: anchor.min(cur), end: anchor.max(cur) });
            }
            Drag::Divider { moved: true, id, widths, heights, .. } => {
                self.evs.push(Ev::Divider { id, widths, heights });
            }
            Drag::Move { id, moved: false, again: true, mx, my, .. } if id < self.elements.len() => {
                let e = &self.elements[id];
                if let (Some(sh), Some((r, c))) = (&e.sheet, self.hit_cell(e, mx, my)) {
                    let b = sh.block(r, c);
                    self.set_cells(id, b);
                }
            }
            Drag::Move { id, moved: true, orig, .. } => {
                let v = &self.elements[id].view;
                let (x, y) = (v.x_mm, v.y_mm);
                // 后端快照回来之前先把笔画挪到新位置，避免闪回
                self.shift_polys(id, x - orig[0], y - orig[1]);
                self.evs.push(Ev::Commit(id, BoxTransformOp::Move { x_mm: x, y_mm: y }));
            }
            Drag::Many { hit, at, moved, .. } => {
                if moved {
                    let to: Vec<_> = at.iter().map(|a| (a.0, self.elements[a.0].view.x_mm, self.elements[a.0].view.y_mm)).collect();
                    for &(i, x, y) in &at {
                        (self.elements[i].view.x_mm, self.elements[i].view.y_mm) = (x, y);
                    }
                    self.put_many(&to);
                    self.evs.push(Ev::Place(to));
                } else {
                    // 没拖就松手：在多选里点一下，改成只选这一个（或它那一组）
                    let mates = self.mates(hit);
                    if mates != self.multi {
                        self.select_many(mates);
                    }
                }
            }
            Drag::Marquee { x0, y0, x1, y1, pick: true, moved, .. } => self.pick_release([x0, y0, x1, y1], moved),
            Drag::Marquee { x0, y0, x1, y1, add, moved, .. } => {
                let mut ids = if add { self.ids() } else { Vec::new() };
                if moved {
                    let (a, b) = ([x0.min(x1), y0.min(y1)], [x0.max(x1), y0.max(y1)]);
                    for i in 0..self.elements.len() {
                        let q = self.bounds(&[i]);
                        // 碰到就算选中
                        if q[0] < b[0] && q[2] > a[0] && q[1] < b[1] && q[3] > a[1] {
                            ids.extend(self.mates(i));
                        }
                    }
                }
                self.select_many(ids);
            }
            Drag::Resize { axis, id, w, h, moved: true, .. } if id < self.elements.len() => {
                // 外框先停在新尺寸上（拖的时候就是这么画的），等后端重排完的快照来了再换；
                // 不然一松手 `live_size` 没了，外框会先缩回旧尺寸再跳过去
                let v = &mut self.elements[id].view;
                (v.w_mm, v.h_mm) = (w, h);
                let op = BoxTransformOp::Resize { new_w_mm: w, new_h_mm: h, auto_height: axis == Handle::E };
                self.evs.push(Ev::Commit(id, op));
            }
            Drag::Rotate { id, orig, center, rot, moved: true, .. } if id < self.elements.len() => {
                // 拖的时候笔画是整体转着画的，松手后按同样的角度把笔画本身转过去，免得快照回来前闪回没转的样子
                let da = rot - orig[2];
                let e = &mut self.elements[id];
                for q in e.view.polylines_mm.iter_mut().flatten() {
                    let d = rot2(q[0] - center[0], q[1] - center[1], da);
                    *q = [center[0] + d[0], center[1] + d[1]];
                }
                e.cmds = polys_to_cmds(&e.view.polylines_mm);
                let v = &e.view;
                let op = BoxTransformOp::Rotate { rotation_deg: rot, x_mm: Some(v.x_mm), y_mm: Some(v.y_mm) };
                self.evs.push(Ev::Commit(id, op));
            }
            _ => {}
        }
    }

    /// 窗口失去焦点：空格、鼠标的松开都收不到了，做到一半的先撤掉，免得回来以后画布还粘在鼠标上。
    pub fn blur(&mut self) {
        if self.drag.is_some() || self.space_down {
            self.cancel();
        }
    }

    pub fn set_space(&mut self, down: bool) {
        self.space_down = down;
        if self.drag.is_none() {
            self.cursor = if down { Cursor::Grab } else { Cursor::Default };
        }
    }

    // ==================== 帧推进 ====================

    /// 推进 `dt` 秒的动画，返回是否还要继续出帧。
    pub fn tick(&mut self, dt: f32) -> bool {
        let dt = dt.clamp(0.001, 0.05);
        let mut alive = false;
        if let Some(p) = &mut self.nudge {
            p.idle += dt;
            if p.idle >= NUDGE_IDLE {
                self.flush_nudge();
            } else {
                alive = true;
            }
        }
        let d = [self.target_zoom - self.zoom, self.target_pan[0] - self.pan[0], self.target_pan[1] - self.pan[1]];
        if d[0].abs() > 0.0004 || d[1].abs() > 0.12 || d[2].abs() > 0.12 {
            let damp = 1.0 - (-20.0 * dt).exp();
            self.zoom += d[0] * damp;
            self.pan[0] += d[1] * damp;
            self.pan[1] += d[2] * damp;
            self.evs.push(Ev::Zoom);
            alive = true;
        } else if d != [0.0; 3] {
            self.zoom = self.target_zoom;
            self.pan = self.target_pan;
            self.evs.push(Ev::Zoom);
        }
        let mut da = self.angle - self.visual_angle;
        if da > 180.0 {
            da -= 360.0;
        } else if da < -180.0 {
            da += 360.0;
        }
        if da.abs() > 0.12 {
            self.visual_angle = (self.visual_angle + da * (1.0 - (-16.0 * dt).exp())).rem_euclid(360.0);
            alive = true;
        } else {
            self.visual_angle = self.angle;
        }
        if self.select_pop < 0.995 {
            self.select_pop += (1.0 - self.select_pop) * (1.0 - (-24.0 * dt).exp());
            alive = true;
        } else {
            self.select_pop = 1.0;
        }
        if self.sim_active && self.sim_playing {
            if self.sim.is_none() {
                self.build_sim();
            }
            match &self.sim {
                Some(c) if !c.segs.is_empty() => {
                    self.sim_progress += 36.0 * self.sim_speed * dt as f64 / c.total;
                    if self.sim_progress >= 1.0 {
                        self.sim_progress = 1.0;
                        self.sim_playing = false;
                    } else {
                        alive = true;
                    }
                    self.evs.push(Ev::Sim);
                }
                _ => self.sim_playing = false,
            }
        }
        alive
    }

    // ==================== 绘制 ====================

    /// 画一帧。返回两组指令：随纸旋转的一组，和不旋转的一组（原点指示、标尺）。
    pub fn paint(&mut self, c: &Palette) -> (Painter, Painter) {
        let s = self.px_per_mm();
        let (pw, ph) = (self.page_w * s, self.page_h * s);
        let [px, py] = self.pan;
        let mut p = Painter::new(self.w, self.h);
        p.paper(px, py, pw, ph, c.paper, c.line);
        self.paint_ticks(&mut p, pw, ph, c);
        if let (2, Some(img)) = (self.mode, &self.bg_img) {
            p.image(img, px, py, pw, ph, self.bg_alpha);
        }
        if self.show_grid {
            self.paint_grid(&mut p, pw, ph, s, c);
        }
        if self.sim_active {
            self.paint_guides(&mut p, s, c);
            if self.sim.is_none() {
                self.build_sim();
            }
            self.paint_sim(&mut p, s, c);
        } else if self.live.as_ref().is_some_and(|l| !l.segs.is_empty()) {
            self.paint_guides(&mut p, s, c);
            self.paint_live(&mut p, s, c);
        } else if self.mode == 2 {
            self.paint_elements(&mut p, s, c);
            self.paint_marquee(&mut p, s, c);
            self.paint_snap(&mut p, pw, ph, s, c);
        } else {
            self.paint_preview(&mut p, s, c);
            if self.mode == 1 {
                self.paint_word(&mut p, s, c);
            }
            self.paint_marquee(&mut p, s, c);
        }
        let mut o = Painter::new(self.w, self.h);
        self.paint_axes(&mut o);
        if self.show_rulers {
            self.paint_rulers(&mut o, s, c);
        }
        (p, o)
    }

    fn paint_ticks(&self, p: &mut Painter, pw: f32, ph: f32, c: &Palette) {
        let [x0, y0] = self.pan;
        p.save();
        p.stroke_color(c.muted);
        p.alpha(0.34);
        p.begin();
        for (x, dx) in [(x0, -1.0), (x0 + pw, 1.0)] {
            for (y, dy) in [(y0, -1.0), (y0 + ph, 1.0)] {
                p.move_to(x + 5.0 * dx, y);
                p.line_to(x + 12.0 * dx, y);
                p.move_to(x, y + 5.0 * dy);
                p.line_to(x, y + 12.0 * dy);
            }
        }
        p.stroke();
        p.restore();
    }

    fn paint_grid(&self, p: &mut Painter, pw: f32, ph: f32, s: f32, c: &Palette) {
        if 10.0 * s < 5.0 {
            return;
        }
        let [x0, y0] = self.pan;
        p.save();
        p.stroke_color(c.guide);
        for (major, width) in [(false, 0.7), (true, 1.15)] {
            p.width(width);
            p.begin();
            let lines = |span: f32| {
                (1..).map(|i| i * 10).take_while(move |&v| (v as f32) < span).filter(move |v| (v % 50 == 0) == major)
            };
            for x in lines(self.page_w) {
                p.move_to(x0 + x as f32 * s, y0);
                p.line_to(x0 + x as f32 * s, y0 + ph);
            }
            for y in lines(self.page_h) {
                p.move_to(x0, y0 + y as f32 * s);
                p.line_to(x0 + pw, y0 + y as f32 * s);
            }
            p.stroke();
        }
        p.restore();
    }

    fn paint_guides(&self, p: &mut Painter, s: f32, c: &Palette) {
        if self.mode == 2 {
            return;
        }
        p.save();
        p.stroke_color(c.guide);
        p.width(0.9);
        p.stroke_world(&self.guides, self.pan[0], self.pan[1], s);
        p.restore();
    }

    /// 表格不输出边框时也用浅虚线画出格子，只显示不出图。
    fn paint_cells(&self, p: &mut Painter, e: &Elem, c: &Palette) {
        let Some(sh) = &e.sheet else { return };
        if sh.widths.is_empty() || sh.heights.is_empty() {
            return;
        }
        let edges = |v: &[f32], span: f32| {
            let total: f32 = v.iter().map(|x| x.max(1.0)).sum();
            let mut out = vec![0.0];
            for x in v {
                out.push(out[out.len() - 1] + x.max(1.0) / total * span);
            }
            out
        };
        let mut xs = edges(&sh.widths, e.view.w_mm);
        let mut ys = edges(&sh.heights, e.view.h_mm);
        if let Some(Drag::Divider { id, widths, heights, moved: true, .. }) = &self.drag {
            if *id == e.view.id {
                let sum = |v: &[f32]| v.iter().sum::<f32>() * MM_PER_PX96;
                (xs, ys) = (edges(widths, sum(widths)), edges(heights, sum(heights)));
            }
        }
        p.save();
        p.stroke_color(c.muted);
        p.alpha(0.55);
        p.dash(4.0, 3.0);
        p.begin();
        let s = self.px_per_mm();
        for r in 0..sh.heights.len() {
            for k in 0..sh.widths.len() {
                let m = sh.merges.iter().find(|m| r >= m.0 && r <= m.1 && k >= m.2 && k <= m.3);
                let (r1, c1) = match m {
                    Some(m) if (r, k) != (m.0, m.2) => continue,
                    Some(m) => ((m.1 + 1).min(sh.heights.len()), (m.3 + 1).min(sh.widths.len())),
                    None => (r + 1, k + 1),
                };
                for (i, (lx, ly)) in [(xs[k], ys[r]), (xs[c1], ys[r]), (xs[c1], ys[r1]), (xs[k], ys[r1])].into_iter().enumerate() {
                    let d = rot2(lx, ly, e.view.rotation_deg);
                    let (x, y) = (self.pan[0] + (e.view.x_mm + d[0]) * s, self.pan[1] + (e.view.y_mm + d[1]) * s);
                    if i == 0 { p.move_to(x, y) } else { p.line_to(x, y) }
                }
                p.close();
            }
        }
        p.stroke();
        p.restore();
    }

    /// 正在拖的框、多选的总外框、选区书写的框和选中内容。
    fn paint_marquee(&self, p: &mut Painter, s: f32, c: &Palette) {
        let [x0, y0] = self.pan;
        let frame = |p: &mut Painter, r: [f32; 4], solid: bool| {
            p.save();
            p.fill_color(c.accent);
            p.alpha(0.08);
            p.begin();
            let (x, y) = (x0 + r[0].min(r[2]) * s, y0 + r[1].min(r[3]) * s);
            let (w, h) = ((r[2] - r[0]).abs() * s, (r[3] - r[1]).abs() * s);
            p.rect(x, y, w, h);
            p.fill();
            p.alpha(0.9);
            p.stroke_color(c.accent);
            p.width(1.2);
            if !solid {
                p.dash(5.0, 3.0);
            }
            p.stroke_rect(x, y, w, h);
            p.restore();
        };
        if let Some(k) = &self.pick {
            if self.mode == 2 {
                for &i in k.els.iter().filter(|&&i| i < self.elements.len()) {
                    frame(p, self.bounds(&[i]), false);
                }
            }
            for r in &k.rects {
                frame(p, *r, true);
            }
            p.save();
            p.stroke_color(c.accent);
            p.width((0.36 * s).max(1.25));
            p.round_caps();
            p.stroke_world(&k.cmds, x0, y0, s);
            p.restore();
        } else if !self.multi.is_empty() && self.mode == 2 {
            let b = self.bounds(&self.multi);
            p.save();
            p.stroke_color(c.accent);
            p.width(1.2);
            p.dash(6.0, 4.0);
            p.stroke_rect(x0 + b[0] * s - 8.0, y0 + b[1] * s - 8.0, (b[2] - b[0]) * s + 16.0, (b[3] - b[1]) * s + 16.0);
            p.restore();
        }
        if let Some(Drag::Marquee { x0, y0, x1, y1, moved: true, .. }) = self.drag {
            frame(p, [x0, y0, x1, y1], false);
        }
    }

    fn paint_elements(&self, p: &mut Painter, s: f32, c: &Palette) {
        if self.elements.is_empty() && self.bg_img.is_none() {
            self.paint_empty_hint(p, s, c);
        }
        for (i, e) in self.elements.iter().enumerate() {
            let v = &e.view;
            if e.sheet.as_ref().is_some_and(|sh| !sh.output_border) {
                self.paint_cells(p, e, c);
            }
            p.save();
            p.stroke_color(c.ink);
            p.width((0.32 * s).max(1.05));
            p.round_caps();
            if self.pick.is_some() {
                p.alpha(0.22);
            }
            match &self.drag {
                Some(Drag::Many { at, moved: true, .. }) if at.iter().any(|a| a.0 == i) => {
                    let (dx, dy) = at.iter().find(|a| a.0 == i).map_or((0.0, 0.0), |a| (v.x_mm - a.1, v.y_mm - a.2));
                    p.stroke_world(&e.cmds, self.pan[0] + dx * s, self.pan[1] + dy * s, s);
                }
                Some(Drag::Move { id, orig, .. }) if *id == i => {
                    let (dx, dy) = (v.x_mm - orig[0], v.y_mm - orig[1]);
                    p.stroke_world(&e.cmds, self.pan[0] + dx * s, self.pan[1] + dy * s, s);
                }
                Some(Drag::Rotate { id, orig, center, rot, moved: true, .. }) if *id == i => {
                    let (cx, cy) = (self.pan[0] + center[0] * s, self.pan[1] + center[1] * s);
                    p.translate(cx, cy);
                    p.rotate_deg(rot - orig[2]);
                    p.translate(-cx, -cy);
                    p.begin();
                    for poly in v.polylines_mm.iter().filter(|q| q.len() >= 2) {
                        p.move_to(self.pan[0] + poly[0][0] * s, self.pan[1] + poly[0][1] * s);
                        for q in &poly[1..] {
                            p.line_to(self.pan[0] + q[0] * s, self.pan[1] + q[1] * s);
                        }
                    }
                    p.stroke();
                }
                _ => p.stroke_world(&e.cmds, self.pan[0], self.pan[1], s),
            }
            p.restore();
            if self.pick.is_none() {
                self.paint_frame(p, i, e, s, c);
            }
        }
    }

    /// 元素外框：选中时带手柄，悬停时虚线，平时浅灰。
    fn paint_frame(&self, p: &mut Painter, i: usize, e: &Elem, s: f32, c: &Palette) {
        let v = &e.view;
        let (w, h) = self.live_size(i).unwrap_or((v.w_mm, v.h_mm));
        let (bw, bh) = (w * s, h * s);
        p.save();
        p.translate(self.pan[0] + v.x_mm * s, self.pan[1] + v.y_mm * s);
        p.rotate_deg(v.rotation_deg);
        if self.selected == Some(i) {
            p.fill_color(rgba(43, 89, 195, 0.045));
            p.stroke_color(c.accent);
            p.width(1.5);
            p.begin();
            p.rect(-3.0, -3.0, bw + 6.0, bh + 6.0);
            p.fill_stroke();
            if v.locked {
                p.fill_color(rgba(0xd9, 0x77, 0x06, 1.0));
                p.begin();
                p.round_rect(-3.0, -21.0, 44.0, 16.0, 4.0);
                p.fill();
                p.fill_color(rgba(255, 255, 255, 1.0));
                p.font(10.0, 600);
                p.text("已锁定", 5.0, -9.0);
            } else {
                let pop = self.select_pop;
                p.begin();
                p.move_to(bw * 0.5, -3.0);
                p.line_to(bw * 0.5, -18.0);
                p.stroke();
                p.fill_color(rgba(255, 255, 255, 1.0));
                p.width(2.0);
                p.begin();
                p.circle(bw * 0.5, -18.0, (5.0 * pop).max(1.0));
                p.fill_stroke();
                p.begin();
                let z = 9.0 * pop;
                p.round_rect(bw + 3.0 - z * 0.5, bh + 3.0 - z * 0.5, z, z, 2.5);
                p.fill_stroke();
                let pill = |p: &mut Painter, cx: f32, cy: f32, w: f32, h: f32| {
                    p.width(1.6);
                    p.begin();
                    p.round_rect(cx - w * 0.5, cy - h * 0.5, w, h, 3.0);
                    p.fill_stroke();
                };
                pill(p, bw + 3.0, bh * 0.5, 4.5 * pop, 12.0 * pop);
                pill(p, bw * 0.5, bh + 3.0, 12.0 * pop, 4.5 * pop);
                if let Some(sh) = &e.sheet {
                    let (ws, hs) = match &self.drag {
                        Some(Drag::Divider { id, widths, heights, .. }) if *id == i => (widths.clone(), heights.clone()),
                        _ => sh.metrics(),
                    };
                    let mut acc = 0.0;
                    for x in ws {
                        acc += x * MM_PER_PX96 * s;
                        if acc > 6.0 && acc < bw + 12.0 {
                            pill(p, acc, -4.0, 5.0, 11.0);
                        }
                    }
                    acc = 0.0;
                    for y in hs {
                        acc += y * MM_PER_PX96 * s;
                        if acc > 6.0 && acc < bh + 12.0 {
                            pill(p, -4.0, acc, 11.0, 5.0);
                        }
                    }
                    self.paint_line_drag(p, i, sh, bw, bh, s, c);
                }
            }
        } else if self.multi.contains(&i) {
            p.fill_color(rgba(43, 89, 195, 0.045));
            p.stroke_color(if v.locked { rgba(0xd9, 0x77, 0x06, 1.0) } else { c.accent });
            p.width(1.3);
            p.begin();
            p.rect(-3.0, -3.0, bw + 6.0, bh + 6.0);
            p.fill_stroke();
        } else if self.hover == Some(i) {
            p.stroke_color(c.accent);
            p.alpha(0.65);
            p.width(1.25);
            p.dash(4.0, 3.0);
            p.stroke_rect(-1.5, -1.5, bw + 3.0, bh + 3.0);
        } else {
            p.stroke_color(rgba(148, 163, 184, 0.36));
            p.width(0.9);
            p.stroke_rect(0.0, 0.0, bw, bh);
        }
        p.restore();
    }

    /// 选中的格子，和正在拖的表格线：虚线是原来的位置，红线是现在的位置。坐标已经转到元素上。
    #[allow(clippy::too_many_arguments)]
    fn paint_line_drag(&self, p: &mut Painter, i: usize, sh: &SheetInfo, bw: f32, bh: f32, s: f32, c: &Palette) {
        let Some(Drag::Divider { col, id, index, widths, heights, orig, at, moved: true, .. }) = &self.drag else {
            if let Some(b) = self.cells().map(|b| sh.area(b)) {
                p.save();
                p.fill_color(c.accent);
                p.stroke_color(c.accent);
                p.width(1.6);
                let [x, y, w, h] = [b[0] * s, b[1] * s, (b[2] - b[0]) * s, (b[3] - b[1]) * s];
                p.stroke_rect(x, y, w, h);
                p.alpha(0.16);
                p.fill_rect(x, y, w, h);
                p.restore();
            }
            return;
        };
        if *id != i {
            return;
        }
        let pos = |v: &[f32]| v[..=*index].iter().sum::<f32>() * MM_PER_PX96 * s;
        let (was, now) = (pos(orig), pos(if *col { widths } else { heights }));
        let len = if *col { bh } else { bw };
        let xy = |a: f32, b: f32| if *col { (a, b) } else { (b, a) };
        let line = |p: &mut Painter, a: f32| {
            let ((x0, y0), (x1, y1)) = (xy(a, 0.0), xy(a, len));
            p.begin();
            p.move_to(x0, y0);
            p.line_to(x1, y1);
            p.stroke();
        };
        p.save();
        p.stroke_color(c.muted);
        p.width(1.2);
        p.dash(4.0, 3.0);
        line(p, was);
        p.dash(0.0, 0.0);
        p.stroke_color(rgba(0xe5, 0x39, 0x35, 1.0));
        p.width(1.8);
        line(p, now);
        p.fill_color(rgba(255, 255, 255, 1.0));
        p.begin();
        let (x, y) = xy(now, (at * s).clamp(0.0, len));
        p.circle(x, y, 5.5);
        p.fill_stroke();
        p.restore();
    }

    fn paint_snap(&self, p: &mut Painter, pw: f32, ph: f32, s: f32, c: &Palette) {
        if self.snap == (None, None) {
            return;
        }
        let [x0, y0] = self.pan;
        p.save();
        p.stroke_color(c.snap);
        p.width(1.2);
        p.dash(4.0, 3.0);
        p.begin();
        if let Some(x) = self.snap.0 {
            p.move_to(x0 + x * s, y0 - 8.0);
            p.line_to(x0 + x * s, y0 + ph + 8.0);
        }
        if let Some(y) = self.snap.1 {
            p.move_to(x0 - 8.0, y0 + y * s);
            p.line_to(x0 + pw + 8.0, y0 + y * s);
        }
        p.stroke();
        p.restore();
    }

    fn paint_preview(&self, p: &mut Painter, s: f32, c: &Palette) {
        self.paint_guides(p, s, c);
        let [x0, y0] = self.pan;
        let (pw, ph) = (self.page_w * s, self.page_h * s);
        if self.page_cmds.is_empty() && (4..=11).contains(&self.mode) {
            p.save();
            p.text_center(true);
            p.fill_color(c.muted);
            p.font(14.0, 600);
            let t = if self.mode >= 10 {
                "请从左侧打开 SVG 或 CAD (.dxf) 文件"
            } else {
                "请从左侧打开图片或 PDF 文件生成刀路"
            };
            p.text(t, x0 + pw * 0.5, y0 + ph * 0.42);
            p.restore();
            return;
        }
        // 笔记页四角对位角标
        if self.mode == 0 {
            let m = 50.0 * MM_PER_PX96 * s;
            let t = (4.5 * s).clamp(6.0, 14.0);
            if pw > m * 2.2 && ph > m * 2.2 {
                p.save();
                p.stroke_color(rgba(100, 116, 139, 0.45));
                p.begin();
                for (x, dx) in [(x0 + m, -1.0), (x0 + pw - m, 1.0)] {
                    for (y, dy) in [(y0 + m, -1.0), (y0 + ph - m, 1.0)] {
                        p.move_to(x, y);
                        p.line_to(x + dx * t, y);
                        p.move_to(x, y);
                        p.line_to(x, y + dy * t);
                    }
                }
                p.stroke();
                p.restore();
            }
        }
        if self.mode == 3 {
            let (cols, rows, rg, cg) = self.grid;
            let cw = (self.page_w - (cols - 1) as f32 * cg) / cols as f32;
            let ch = (self.page_h - (rows - 1) as f32 * rg) / rows as f32;
            p.save();
            p.fill_color(rgba(0xdc, 0x26, 0x26, 1.0));
            p.font(11.5, 600);
            p.text(&format!("格子宽度(mm)：{cw:.2}，格子高度(mm)：{ch:.2}"), x0, y0 - 7.0);
            p.restore();
        }
        p.save();
        p.stroke_color(c.ink);
        // 高密线条按密度变淡，防止整页糊成黑块
        if let Some((len, area)) = self.density {
            let lines_per_px = len / area / s.max(0.05);
            if lines_per_px > 0.6 {
                p.alpha((0.15 / lines_per_px).clamp(0.05, 1.0));
            }
        }
        if self.pick.is_some() {
            p.alpha(0.22);
        }
        p.width((0.28 * s).max(0.95));
        p.round_caps();
        p.stroke_world(&self.page_cmds, x0, y0, s);
        p.restore();
    }

    fn paint_sim(&self, p: &mut Painter, s: f32, c: &Palette) {
        let Some(sim) = &self.sim else { return };
        let [x0, y0] = self.pan;
        p.save();
        p.stroke_color(c.ink);
        p.alpha(0.12);
        p.width((0.28 * s).max(0.9));
        p.stroke_world(&sim.cmds, x0, y0, s);
        p.restore();
        if sim.segs.is_empty() {
            return;
        }
        let dist = self.sim_progress * sim.total;
        let at = |g: &Seg| {
            let f = if g.end <= dist { 1.0 } else { ((dist - g.start) / (g.end - g.start).max(0.0001)) as f32 };
            [g.a[0] + (g.b[0] - g.a[0]) * f, g.a[1] + (g.b[1] - g.a[1]) * f]
        };
        let n = sim.segs.partition_point(|g| g.start < dist || g.start == 0.0);
        if self.sim_travel {
            p.save();
            p.stroke_color(rgba(14, 165, 233, 0.5));
            p.width(1.05);
            p.dash(4.0, 4.0);
            p.begin();
            for g in sim.segs[..n].iter().filter(|g| g.travel) {
                let e = at(g);
                p.move_to(x0 + g.a[0] * s, y0 + g.a[1] * s);
                p.line_to(x0 + e[0] * s, y0 + e[1] * s);
            }
            p.stroke();
            p.restore();
        }
        p.save();
        p.stroke_color(c.ink);
        p.width((0.32 * s).max(1.1));
        p.round_caps();
        sim.trail.stroke(p, n, [x0, y0], s, |i| {
            let g = &sim.segs[i];
            (!g.travel).then(|| [g.a, at(g)])
        });
        let pen = n.checked_sub(1).map_or(([0.0, 0.0], false), |i| (at(&sim.segs[i]), !sim.segs[i].travel));
        p.restore();
        let (x, y) = (x0 + pen.0[0] * s, y0 + pen.0[1] * s);
        p.save();
        if pen.1 {
            p.fill_color(c.accent);
            p.alpha(0.22);
            p.begin();
            p.circle(x, y, 11.0);
            p.fill();
            p.alpha(1.0);
            p.stroke_color(rgba(255, 255, 255, 1.0));
            p.width(2.0);
            p.begin();
            p.circle(x, y, 4.5);
            p.fill_stroke();
        } else {
            p.stroke_color(rgba(0x0e, 0xa5, 0xe9, 1.0));
            p.fill_color(rgba(255, 255, 255, 0.9));
            p.width(2.0);
            p.begin();
            p.circle(x, y - 3.0, 5.0);
            p.fill_stroke();
        }
        p.restore();
    }

    fn paint_live(&self, p: &mut Painter, s: f32, c: &Palette) {
        let Some(l) = &self.live else { return };
        let [x0, y0] = self.pan;
        p.save();
        p.stroke_color(c.ink);
        p.alpha(0.16);
        p.width((0.28 * s).max(0.95));
        p.stroke_world(&l.ghost, x0, y0, s);
        p.restore();
        let green = rgba(0x16, 0xa3, 0x4a, 1.0);
        p.save();
        p.stroke_color(green);
        p.width((0.36 * s).max(1.25));
        p.round_caps();
        let n = l.segs.partition_point(|g| g.line_no as usize <= l.acked);
        l.trail.stroke(p, n, [x0, y0], s, |i| {
            let g = &l.segs[i];
            (!g.is_travel).then_some([[g.x0, g.y0], [g.x1, g.y1]])
        });
        let tip = n.checked_sub(1).map(|i| (l.segs[i].x1, l.segs[i].y1));
        p.restore();
        if let Some((tx, ty)) = tip {
            let (x, y) = (x0 + tx * s, y0 + ty * s);
            p.save();
            p.fill_color(rgba(22, 163, 74, 0.24));
            p.begin();
            p.circle(x, y, 10.0);
            p.fill();
            p.fill_color(green);
            p.stroke_color(rgba(255, 255, 255, 1.0));
            p.width(2.0);
            p.begin();
            p.circle(x, y, 4.5);
            p.fill_stroke();
            p.restore();
        }
    }

    fn paint_empty_hint(&self, p: &mut Painter, s: f32, c: &Palette) {
        let cx = self.pan[0] + self.page_w * s * 0.5;
        let cy = self.pan[1] + self.page_h * s * 0.36;
        p.save();
        p.text_center(true);
        p.fill_color(c.accent);
        p.alpha(0.85);
        p.font(15.0, 700);
        p.text("自由混排画布", cx, cy);
        p.fill_color(c.muted);
        p.alpha(0.78);
        p.font(12.0, 400);
        p.text("从左侧磁贴放入手写文字框、Excel/Word 表格、数学公式、矢量画板、SVG 或流程图", cx, cy + 26.0);
        p.text("拖拽自动磁吸中心与边缘 / 右下缩放重排 / 顶部手柄旋转 / 双击元素进入编辑", cx, cy + 47.0);
        p.restore();
    }

    /// 坐标原点的屏幕位置：旋转后纸张外框的对应角，加上表格页的原点偏移。
    fn axes_origin(&self) -> [f32; 2] {
        let s = self.px_per_mm();
        let (pw, ph) = (self.page_w * s, self.page_h * s);
        let (bw, bh) = if self.is_quarter(self.visual_angle) { (ph, pw) } else { (pw, ph) };
        let left = self.pan[0] + (pw - bw) / 2.0;
        let top = self.pan[1] + (ph - bh) / 2.0;
        let pos = self.axes.as_ref().map_or(Position::LeftUp, |a| a.pos);
        let off = if self.mode == 2 { self.origin_offset } else { [0.0; 2] };
        let right = matches!(pos, Position::RightUp | Position::RightDown);
        let down = matches!(pos, Position::LeftDown | Position::RightDown);
        [left + if right { bw } else { 0.0 } + off[0] * s, top + if down { bh } else { 0.0 } + off[1] * s]
    }

    fn paint_axes(&self, p: &mut Painter) {
        let [ox, oy] = self.axes_origin();
        let (rev, xr, yr) = self.axes.as_ref().map_or((false, false, true), |a| (a.revxy, a.x_axe_rev, a.y_axe_rev));
        let (hx, vy) = (if xr { -1.0 } else { 1.0 }, if yr { 1.0 } else { -1.0 });
        // EBB：纵向为 X+，横向为 Y+
        let (xd, yd) = if !self.origin_drag {
            ((0.0, 1.0), (1.0, 0.0))
        } else if rev {
            ((0.0, vy), (hx, 0.0))
        } else {
            ((hx, 0.0), (0.0, vy))
        };
        p.save();
        p.width(2.0);
        p.round_caps();
        p.font(10.5, 700);
        p.font_mono(true);
        p.text_center(true);
        p.text_middle(true);
        for ((dx, dy), col, label) in [(xd, rgba(0xe5, 0x48, 0x4d, 1.0), "X"), (yd, rgba(0x10, 0xb9, 0x81, 1.0), "Y")] {
            let (ex, ey) = (ox + dx * 28.0, oy + dy * 28.0);
            p.stroke_color(col);
            p.fill_color(col);
            p.begin();
            p.move_to(ox, oy);
            p.line_to(ex, ey);
            p.stroke();
            let a = f32::atan2(dy, dx);
            p.begin();
            p.move_to(ex, ey);
            p.line_to(ex - 6.0 * (a - 0.45).cos(), ey - 6.0 * (a - 0.45).sin());
            p.line_to(ex - 6.0 * (a + 0.45).cos(), ey - 6.0 * (a + 0.45).sin());
            p.close();
            p.fill();
            p.text(label, ex + dx * 9.0, ey + dy * 9.0);
        }
        p.fill_color(rgba(0xe5, 0x48, 0x4d, 1.0));
        p.stroke_color(rgba(255, 255, 255, 1.0));
        p.width(1.5);
        p.begin();
        p.circle(ox, oy, 3.8);
        p.fill_stroke();
        p.restore();
    }

    /// 文字页光标的屏幕位置和高度（未旋转的纸面坐标），输入法候选框跟着它走。
    pub fn word_caret(&self) -> Option<[f32; 3]> {
        let g = self.word.geom.as_ref()?;
        let s = self.px_per_mm();
        let lh = g.line_h_mm.max(2.0);
        let at = |x: f32, y: f32| Some([self.pan[0] + x * s, self.pan[1] + y * s, lh * s]);
        let eol = self.word.eol == Some(self.word.cursor);
        for c in g.lines.iter().flat_map(|l| &l.chars).filter(|_| !eol) {
            if c.index == self.word.cursor {
                return at(c.x_mm, c.y_mm);
            }
        }
        for l in g.lines.iter().filter_map(|l| l.chars.last()) {
            if self.word.cursor == l.index + 1 {
                return if l.ch == 10 { at(g.left_gap_mm, l.y_mm + lh) } else { at(l.x_mm + l.adv_mm, l.y_mm) };
            }
        }
        at(g.left_gap_mm, g.top_gap_mm)
    }

    fn paint_word(&self, p: &mut Painter, s: f32, c: &Palette) {
        let Some(g) = &self.word.geom else { return };
        let [x0, y0] = self.pan;
        let sh = g.line_h_mm.max(2.0) * s;
        let (start, end) = (self.word.start, self.word.end);
        p.save();
        // 选区合成一条路径，少画很多小方块
        p.fill_color(rgba(43, 89, 195, 0.20));
        p.begin();
        for ch in g.lines.iter().flat_map(|l| &l.chars) {
            if ch.index >= start && ch.index < end {
                p.rect(x0 + ch.x_mm * s, y0 + ch.y_mm * s, (ch.adv_mm * s).max(2.5), sh);
            }
        }
        p.fill();
        for ch in g.lines.iter().flat_map(|l| &l.chars) {
            let (sx, sy) = (x0 + ch.x_mm * s, y0 + ch.y_mm * s);
            if ch.ch == 10 {
                p.save();
                // 界面字体没有「↵」，用线条画
                let f = (sh * 0.45).clamp(9.0, 13.0);
                let (x, y) = (sx + 1.0 + f * 0.08, sy + sh * 0.72 - f * 0.25);
                p.stroke_color(c.muted);
                p.alpha(0.45);
                p.width(1.0);
                p.begin();
                p.move_to(x + f * 0.5, y - f * 0.35);
                p.line_to(x + f * 0.5, y);
                p.line_to(x, y);
                p.move_to(x + f * 0.2, y - f * 0.18);
                p.line_to(x, y);
                p.line_to(x + f * 0.2, y + f * 0.18);
                p.stroke();
                p.restore();
            } else if ch.ch == 12 {
                p.save();
                p.stroke_color(c.accent);
                p.fill_color(c.accent);
                p.alpha(0.55);
                p.dash(3.0, 3.0);
                p.begin();
                p.move_to(x0 + g.left_gap_mm * s, sy + sh - 1.0);
                p.line_to(x0 + (g.page_w_mm - g.right_gap_mm) * s, sy + sh - 1.0);
                p.stroke();
                p.font(9.0, 600);
                p.text("分页符", sx + 2.0, sy + sh * 0.68);
                p.restore();
            } else if !ch.has_glyph && ch.ch > 32 {
                p.save();
                p.stroke_color(rgba(0xdc, 0x35, 0x45, 1.0));
                p.dash(2.0, 2.0);
                p.stroke_rect(sx + 0.5, sy + sh * 0.14, (ch.w_mm * s).max(4.0), sh * 0.74);
                p.restore();
            }
        }
        if start == end {
            if let Some([x, y, h]) = self.word_caret() {
                p.stroke_color(if self.word.focused { rgba(0xe5, 0x48, 0x4d, 1.0) } else { c.accent });
                p.width(2.0);
                p.begin();
                p.move_to(x, y + 1.0);
                p.line_to(x, y + h - 1.0);
                p.stroke();
            }
        }
        p.restore();
    }

    fn paint_rulers(&self, p: &mut Painter, s: f32, c: &Palette) {
        let (w, h) = (self.w, self.h);
        // 纸转了 90°/270° 时屏幕上横竖对调：刻度按转完以后的纸张外框画，读数从转完后纸的左上角量起
        let fr = ruler_frame(self.pan, self.page_w, self.page_h, s, self.visual_angle);
        let tint = rgba(43, 89, 195, 0.05);
        p.save();
        let (mut step_mm, mut step) = (10.0_f32, 10.0 * s);
        while step > 0.0 && step < 28.0 {
            step *= 2.0;
            step_mm *= 2.0;
        }
        while step > 100.0 && step_mm > 1.0 {
            step /= 2.0;
            step_mm = (step_mm / 2.0).max(1.0);
        }
        p.font(9.5, 400);
        // 先画左标尺，再画顶标尺，最后盖左上角：省掉裁剪
        for vertical in [true, false] {
            let (len, thick, pan, lead) = if vertical { (h, 24.0, fr[1], 22.0) } else { (w, 22.0, fr[0], 24.0) };
            let page = if vertical { fr[3] } else { fr[2] };
            let r = |p: &mut Painter, along: f32, across: f32, l: f32, t: f32| {
                if vertical { p.fill_rect(across, along, t, l) } else { p.fill_rect(along, across, l, t) }
            };
            p.fill_color(c.panel);
            r(p, 0.0, 0.0, len, thick);
            let (a, b) = (pan.max(lead), (pan + page).min(len));
            if b > a {
                p.fill_color(tint);
                r(p, a, 0.0, b - a, thick - 1.0);
            }
            p.fill_color(c.line);
            r(p, lead, thick - 1.0, len - lead, 1.0);
            if step <= 2.0 {
                continue;
            }
            // 刻度合成一条路径
            let first = ((lead - pan) / step).floor() as i32;
            let marks: Vec<(i32, f32)> =
                (first..).map(|n| (n, pan + n as f32 * step)).take_while(|m| m.1 < len).collect();
            p.begin();
            for &(n, at) in &marks {
                let at = jsr(at);
                if at < lead {
                    continue;
                }
                let long = if n % 5 == 0 { thick - 12.0 + if vertical { -1.0 } else { 0.0 } } else { thick - 17.0 + if vertical { 0.0 } else { 1.0 } };
                if vertical { p.rect(thick - 1.0 - long, at, long, 1.0) } else { p.rect(at, thick - 1.0 - long, 1.0, long) }
            }
            p.fill();
            p.fill_color(c.muted);
            for &(_, at) in &marks {
                let x = jsr(at);
                let mm = ruler_mm(at, pan, s);
                if vertical {
                    if x < lead + 4.0 {
                        continue;
                    }
                    p.save();
                    p.translate(10.0, x - 2.0);
                    p.rotate_deg(-90.0);
                    p.text(&format!("{}", jsr(mm) as i32), 0.0, 0.0);
                    p.restore();
                } else {
                    p.text(&format!("{}", jsr(mm) as i32), x + 3.0, 10.0);
                }
            }
        }
        p.fill_color(c.panel);
        p.fill_rect(0.0, 0.0, 24.0, 22.0);
        p.fill_color(c.accent);
        p.alpha(0.72);
        p.font(8.5, 600);
        p.text("mm", 4.0, 14.0);
        p.restore();
    }
}

/// 标尺对着的纸张外框（屏幕像素）：纸绕中心转 `deg` 度以后的外接框，[左, 上, 宽, 高]。
fn ruler_frame(pan: [f32; 2], page_w: f32, page_h: f32, s: f32, deg: f32) -> [f32; 4] {
    let (w, h) = (page_w * s, page_h * s);
    let (cx, cy) = (pan[0] + w * 0.5, pan[1] + h * 0.5);
    let (sn, cs) = deg.to_radians().sin_cos();
    let (vw, vh) = (w * cs.abs() + h * sn.abs(), w * sn.abs() + h * cs.abs());
    [cx - vw * 0.5, cy - vh * 0.5, vw, vh]
}

/// 标尺上屏幕位置 `at` 的读数（毫米）：从外框起点 `start` 量起。
fn ruler_mm(at: f32, start: f32, s: f32) -> f32 {
    (at - start) / s.max(1e-6)
}

fn density_of(polys: &[Vec<[f32; 2]>]) -> (f32, f32) {
    let (mut len, mut b) = (0.0, [f32::MAX, f32::MAX, f32::MIN, f32::MIN]);
    for p in polys {
        for (i, q) in p.iter().enumerate() {
            b = [b[0].min(q[0]), b[1].min(q[1]), b[2].max(q[0]), b[3].max(q[1])];
            if i > 0 {
                len += (q[0] - p[i - 1][0]).hypot(q[1] - p[i - 1][1]);
            }
        }
    }
    (len, ((b[2] - b[0]) * (b[3] - b[1])).max(1.0))
}

/// 后端给的底图是 `data:image/...;base64,` 形式，解码成像素（能放到后台线程做）。
pub fn decode_pixels(url: &str) -> Option<slint::SharedPixelBuffer<slint::Rgba8Pixel>> {
    use base64::Engine as _;
    let b64 = url.split_once("base64,")?.1;
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    // 和表格识别用同一个解码（按拍摄方向转正）：旧模板里带方向标记的 JPEG 底图，显示和识别出的格子才对得上
    let img = bh_desk::decode_upright(&bytes).ok()?.into_rgba8();
    Some(slint::SharedPixelBuffer::clone_from_slice(img.as_raw(), img.width(), img.height()))
}

/// 界面上需要的按元素编号取名字之类的小查询。
pub fn kind_labels() -> HashMap<&'static str, &'static str> {
    HashMap::from([("text", "文字"), ("sheet", "表格"), ("formula", "公式"), ("vector", "图形"), ("flow", "流程")])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 分块拼的已写轨迹和从头拼的画出来一样；写完的块不再重拼。
    #[test]
    fn trail_chunks_draw_the_same_line() {
        let n = CHUNK * 2 + 300;
        let pt = |i: usize| [i as f32 * 0.5, (i % 7) as f32];
        // 每 50 段抬一次笔
        let seg = |i: usize| (!i.is_multiple_of(50)).then(|| [pt(i), pt(i + 1)]);
        let t = Trail::default();
        let lines = |ops: &[crate::Op]| -> Vec<String> {
            // 拆成一段一段比，块的接缝处多一个起点不算不同
            let mut v = Vec::new();
            for op in ops {
                for sub in op.cmds.as_str().split('M').skip(1) {
                    let p: Vec<&str> = sub.split('L').collect();
                    v.extend(p.windows(2).map(|w| format!("{}-{}", w[0], w[1])));
                }
            }
            v
        };
        for upto in [0, 1, 40, CHUNK, CHUNK + 1, n] {
            let mut p = Painter::new(100.0, 100.0);
            t.stroke(&mut p, upto, [0.0, 0.0], 1.0, seg);
            let want: Vec<String> = (0..upto).filter_map(seg).map(|[a, b]| format!("{:.3} {:.3}-{:.3} {:.3}", a[0], a[1], b[0], b[1])).collect();
            assert_eq!(lines(&p.ops), want, "{upto}");
        }
        assert_eq!(t.0.borrow().len(), 2);
        // 往回拖进度条：只画前面的块
        let mut p = Painter::new(100.0, 100.0);
        t.stroke(&mut p, 10, [0.0, 0.0], 1.0, seg);
        assert_eq!(lines(&p.ops).len(), 9);
    }

    fn elem(id: usize, x: f32, y: f32, w: f32, h: f32) -> ExcelElementView {
        ExcelElementView {
            id,
            kind: "text".into(),
            name: format!("元素{id}"),
            x_mm: x,
            y_mm: y,
            w_mm: w,
            h_mm: h,
            rotation_deg: 0.0,
            locked: false,
            polylines_mm: vec![vec![[x, y], [x + w, y + h]]],
            raw: serde_json::from_value(serde_json::json!({})).expect("空元素"),
            truncated: false,
        }
    }

    fn stage(elems: Vec<ExcelElementView>) -> Stage {
        let mut s = Stage { elements: elems.into_iter().map(Elem::new).collect(), ..Default::default() };
        s.resize(1000.0, 800.0);
        s.origin_drag = false;
        s.evs.clear();
        s
    }

    /// 文字页：两行字、一个空行、一行字。
    #[test]
    fn arrow_keys_move_between_lines() {
        let mut s = stage(vec![]);
        s.mode = 1;
        s.word.geom = Some(word_geom(&["abcd\n", "ef\n", "\n", "ghi"]));
        let mut go = |from: usize, to: &str| {
            s.word.cursor = from;
            s.word_goto(to).unwrap()
        };
        assert_eq!([go(3, "down"), go(1, "down"), go(6, "up"), go(6, "down"), go(8, "down")], [7, 6, 1, 8, 9]);
        assert_eq!([go(3, "home"), go(1, "end"), go(9, "end"), go(12, "home"), go(12, "up")], [0, 4, 12, 9, 8]);
        // 头一行再往上、末一行再往下
        assert_eq!([go(2, "up"), go(10, "down")], [0, 12]);
        // 自动折行的行尾：按 End 停在这一行，再往上从这一行算
        s.word.geom = Some(word_geom(&["abc", "def", "gh"]));
        s.set_word_selection(4, 4, 4, true);
        assert_eq!(s.word_goto("end"), Some(6));
        s.set_word_selection(6, 6, 6, true);
        let end = s.word_caret().unwrap();
        assert_eq!(s.word_goto("up"), Some(3));
        s.set_word_selection(3, 3, 3, true);
        assert!(s.word_caret().unwrap()[1] < end[1] && s.word_caret().unwrap()[0] == end[0], "上键到了上一行行尾");
        s.set_word_selection(6, 6, 6, true);
        assert!(s.word_caret().unwrap()[1] > end[1], "没按 End 的同一个位置在下一行行首");
        s.word.geom = Some(word_geom(&["abcd\n", "ef\n", "\n", "ghi"]));
        // Shift+点击接着原来的选区选：从另一头算起
        (s.word.start, s.word.end, s.word.cursor) = (1, 6, 1);
        let p = s.mm_to_screen(20.1, 25.0);
        s.press(p[0], p[1], false, true);
        assert_eq!((s.word.start, s.word.end), (0, 6));
    }

    fn word_geom(text: &[&str]) -> WordPageGeomMm {
        let mut lines = vec![];
        let mut i = 0;
        for (row, t) in text.iter().enumerate() {
            let chars: Vec<_> = t
                .encode_utf16()
                .enumerate()
                .map(|(k, ch)| serde_json::json!({"index": i + k, "ch": ch, "xMm": 20.0 + k as f32 * 5.0, "yMm": 20.0 + row as f32 * 10.0, "wMm": 5.0, "advMm": 5.0, "hMm": 8.0, "hasGlyph": true}))
                .collect();
            i += chars.len();
            lines.push(serde_json::json!({"row": row, "lineTxMm": 0.0, "lineTyMm": row as f32 * 10.0, "align": "Left", "chars": chars}));
        }
        let g = serde_json::json!({"pageIndex":0,"pageWMm":210.0,"pageHMm":297.0,"leftGapMm":20.0,"rightGapMm":20.0,"topGapMm":20.0,"bottomGapMm":20.0,"lineHMm":10.0,"lineNum":20,"totalChars":i,"lines":lines});
        serde_json::from_value(g).expect("行几何")
    }

    /// 很小的元素：点中间是拖位置，不是拉大小。
    #[test]
    fn tiny_elements_can_still_be_moved() {
        let s = stage(vec![elem(0, 60.0, 100.0, 4.0, 4.0)]);
        let e = &s.elements[0].view;
        let at = |x: f32, y: f32| {
            let p = s.mm_to_screen(x, y);
            s.hit_handle(e, p[0], p[1])
        };
        assert!(at(62.0, 102.0).is_none());
        assert!(matches!(at(64.0, 104.0), Some(Handle::Se)));
    }

    #[test]
    fn screen_and_mm_round_trip_with_rotation() {
        let mut s = stage(vec![]);
        for a in [0.0, 90.0, 180.0, 270.0] {
            s.set_angle(a);
            s.fit_to_view(false);
            let p = s.mm_to_screen(30.0, 200.0);
            let m = s.screen_to_mm(p[0], p[1]);
            assert!((m[0] - 30.0).abs() < 1e-2 && (m[1] - 200.0).abs() < 1e-2, "{a}°：{m:?}");
        }
    }

    #[test]
    fn zoom_keeps_point_under_cursor() {
        let mut s = stage(vec![]);
        let (before, z) = (s.screen_to_mm(400.0, 300.0), s.zoom);
        s.wheel(400.0, 300.0, 0.0, 120.0, true, false);
        while s.tick(0.016) {}
        let after = s.screen_to_mm(400.0, 300.0);
        assert!(s.zoom > z && (before[0] - after[0]).abs() < 0.2 && (before[1] - after[1]).abs() < 0.2);
        assert!(!s.auto_fit, "手动缩放后不再自动适应");
        // 不按 Ctrl 向上滚：纸往下走，看到上面的内容
        let y = s.pan[1];
        s.wheel(400.0, 300.0, 0.0, 120.0, false, false);
        while s.tick(0.016) {}
        assert!(s.pan[1] > y);
        // 按着 Shift 只左右挪
        let p = s.pan;
        s.wheel(400.0, 300.0, 0.0, 120.0, false, true);
        while s.tick(0.016) {}
        assert!(s.pan[0] > p[0] && s.pan[1] == p[1]);
        // 改窗口大小时要通知一声，开着的就地编辑框才会收
        s.evs.clear();
        s.resize(900.0, 700.0);
        assert!(s.evs.iter().any(|e| matches!(e, Ev::Zoom)));
    }

    #[test]
    fn losing_focus_drops_the_drag_and_the_space_key() {
        let mut s = stage(vec![elem(0, 60.0, 100.0, 40.0, 10.0)]);
        let a = s.mm_to_screen(70.0, 105.0);
        s.press(a[0], a[1], false, false);
        s.mouse_move(a[0] + 80.0, a[1] + 40.0, false, true);
        s.blur();
        assert!(!s.is_dragging() && s.elements[0].view.x_mm == 60.0);
        s.set_space(true);
        s.blur();
        assert!(!s.space_down);
    }

    #[test]
    fn drag_snaps_to_page_center_and_commits() {
        // 纸宽 210，宽 40 的元素居中时 x = 85
        let mut s = stage(vec![elem(0, 60.0, 100.0, 40.0, 10.0)]);
        let a = s.mm_to_screen(70.0, 105.0);
        s.press(a[0], a[1], false, false);
        let b = s.mm_to_screen(70.0 + 24.5, 105.0);
        s.mouse_move(b[0], b[1], false, false);
        assert!((s.elements[0].view.x_mm - 85.0).abs() < 0.06, "应吸到纸中线：{}", s.elements[0].view.x_mm);
        assert!(s.hud.is_some());
        s.release();
        let hit = s.evs.iter().any(|e| matches!(e, Ev::Commit(0, BoxTransformOp::Move { x_mm, .. }) if (x_mm - 85.0).abs() < 0.06));
        assert!(hit, "松手要提交移动：{:?}", s.evs);
        assert!((s.elements[0].view.polylines_mm[0][0][0] - 85.0).abs() < 0.06, "笔画要跟着挪，免得闪回");
    }

    #[test]
    fn alt_disables_snap() {
        let mut s = stage(vec![elem(0, 60.0, 100.0, 40.0, 10.0)]);
        let a = s.mm_to_screen(70.0, 105.0);
        s.press(a[0], a[1], false, false);
        let b = s.mm_to_screen(70.0 + 24.5, 105.0);
        s.mouse_move(b[0], b[1], false, true);
        assert!((s.elements[0].view.x_mm - 84.5).abs() < 0.11);
    }

    #[test]
    fn cancel_restores_position() {
        let mut s = stage(vec![elem(0, 60.0, 100.0, 40.0, 10.0)]);
        let a = s.mm_to_screen(70.0, 105.0);
        s.press(a[0], a[1], false, false);
        s.mouse_move(a[0] + 80.0, a[1] + 40.0, false, true);
        s.cancel();
        assert_eq!((s.elements[0].view.x_mm, s.elements[0].view.y_mm), (60.0, 100.0));
        assert!(!s.evs.iter().any(|e| matches!(e, Ev::Commit(..))));
    }

    #[test]
    fn nudge_follows_screen_direction_when_rotated() {
        let mut s = stage(vec![elem(0, 60.0, 100.0, 40.0, 10.0)]);
        s.selected = Some(0);
        s.angle = 90.0;
        s.nudge(1.0, 0.0);
        let v = &s.elements[0].view;
        assert_eq!((v.x_mm, v.y_mm), (60.0, 99.0), "纸顺时针转 90° 后，屏幕向右是纸面向上");
    }

    fn snap_of(elems: Vec<ExcelElementView>) -> ExcelCanvasSnapshot {
        ExcelCanvasSnapshot {
            missing_fonts: Vec::new(),
            skipped_types: Vec::new(),
            page_width_mm: 210.0,
            page_height_mm: 297.0,
            width_cm: 21.0,
            height_cm: 29.7,
            landscape: false,
            angle_deg: 0.0,
            origin_offset_mm: [0.0; 2],
            bg_image: None,
            bg_alpha: 0.45,
            can_undo: true,
            can_redo: false,
            revision: 1,
            focus_id: None,
            focus_ids: Vec::new(),
            elements: elems,
            stats: bh_desk::compute_stats(&[], 1000, 1000),
        }
    }

    #[test]
    fn held_arrow_commits_once_after_pause_and_stale_snapshot_does_not_pull_back() {
        let mut s = stage(vec![elem(0, 60.0, 100.0, 40.0, 10.0)]);
        s.selected = Some(0);
        for _ in 0..4 {
            s.nudge(0.5, 0.0);
            s.tick(0.016);
        }
        assert_eq!(s.elements[0].view.x_mm, 62.0);
        assert!(!s.evs.iter().any(|e| matches!(e, Ev::Commit(..))), "连按时不该每下都提交");
        // 中途来了一份别的操作的快照，里面还是旧位置：不能把元素拉回去
        s.set_snapshot(snap_of(vec![elem(0, 60.0, 100.0, 40.0, 10.0)]));
        assert_eq!(s.elements[0].view.x_mm, 62.0, "还没提交的微调要盖在快照上");
        assert!((s.elements[0].view.polylines_mm[0][0][0] - 62.0).abs() < 1e-4, "笔画也跟着");
        s.nudge(0.5, 0.0);
        s.evs.clear();
        for _ in 0..20 {
            s.tick(0.016);
        }
        let commits: Vec<_> = s.evs.iter().filter(|e| matches!(e, Ev::Commit(..))).collect();
        assert_eq!(commits.len(), 1, "停手后只提交一次：{:?}", s.evs);
        assert!(matches!(commits[0], Ev::Commit(0, BoxTransformOp::Move { x_mm, .. }) if (*x_mm - 62.5).abs() < 1e-4));
        assert!(!s.nudge_pending());
        // 交出去以后再来的快照就照常用
        s.set_snapshot(snap_of(vec![elem(0, 62.5, 100.0, 40.0, 10.0)]));
        assert_eq!(s.elements[0].view.x_mm, 62.5);
    }

    /// 改完别的元素（或自己）的数字马上去拖：结果回来时接着拖，松手只交一次，位置是手拖到的地方。
    #[test]
    fn drag_survives_a_snapshot_that_lands_midway() {
        let mut s = stage(vec![elem(0, 60.0, 100.0, 40.0, 10.0), elem(1, 20.0, 200.0, 40.0, 10.0)]);
        let a = s.mm_to_screen(70.0, 105.0);
        let b = s.mm_to_screen(90.0, 105.0);
        s.press(a[0], a[1], false, false);
        s.mouse_move(b[0], b[1], false, true);
        assert!((s.elements[0].view.x_mm - 80.0).abs() < 0.11);
        // 另一个元素的改动、它自己的旧改动（x 改成 65）一起回来，还想把选中拉走
        let mut snap = snap_of(vec![elem(0, 65.0, 100.0, 40.0, 10.0), elem(1, 25.0, 200.0, 40.0, 10.0)]);
        snap.focus_id = Some(1);
        s.set_snapshot(snap);
        assert!((s.elements[0].view.x_mm - 80.0).abs() < 0.11, "画面不跳");
        assert_eq!((s.elements[1].view.x_mm, s.selected), (25.0, Some(0)));
        let c = s.mm_to_screen(100.0, 105.0);
        s.mouse_move(c[0], c[1], false, true);
        s.evs.clear();
        s.release();
        assert!(s.evs.iter().any(|e| matches!(e, Ev::Commit(0, BoxTransformOp::Move { x_mm, .. }) if (x_mm - 90.0).abs() < 0.11)), "{:?}", s.evs);
        assert!((s.elements[0].view.polylines_mm[0][0][0] - 90.0).abs() < 0.11, "笔画跟着到新位置");
        // 元素少了一个：对不上号，这一下不算
        s.press(a[0] + 80.0, a[1], false, false);
        s.set_snapshot(snap_of(vec![elem(0, 60.0, 100.0, 40.0, 10.0)]));
        assert!(!s.is_dragging());
    }

    #[test]
    fn click_elsewhere_flushes_pending_nudge_first() {
        let mut s = stage(vec![elem(0, 60.0, 100.0, 40.0, 10.0)]);
        s.selected = Some(0);
        s.nudge(0.0, 0.5);
        s.evs.clear();
        let a = s.mm_to_screen(5.0, 5.0);
        s.press(a[0], a[1], false, false);
        assert!(matches!(s.evs.first(), Some(Ev::Commit(0, BoxTransformOp::Move { y_mm, .. })) if (*y_mm - 100.5).abs() < 1e-4), "{:?}", s.evs);
    }

    #[test]
    fn right_click_while_writing_does_not_select() {
        let mut s = stage(vec![elem(0, 60.0, 100.0, 40.0, 10.0)]);
        s.live = Some(Live::default());
        let a = s.mm_to_screen(70.0, 105.0);
        s.right_press(a[0], a[1]);
        assert_eq!(s.selected, None);
        assert!(!s.evs.iter().any(|e| matches!(e, Ev::Context { .. })));
    }

    #[test]
    fn rotate_release_turns_strokes_locally() {
        let mut s = stage(vec![elem(0, 60.0, 100.0, 40.0, 10.0)]);
        s.selected = Some(0);
        let off = 18.0 / s.px_per_mm().max(0.4);
        let h = {
            let v = &s.elements[0].view;
            s.elem_point(v, v.w_mm * 0.5, -off)
        };
        s.press(h[0], h[1], false, false);
        assert!(matches!(s.drag, Some(Drag::Rotate { .. })));
        // 绕中心转到右边：90°
        let c = s.mm_to_screen(80.0, 105.0);
        let r = (h[1] - c[1]).abs();
        s.mouse_move(c[0] + r, c[1], false, false);
        s.release();
        assert!(s.evs.iter().any(|e| matches!(e, Ev::Commit(0, BoxTransformOp::Rotate { .. }))));
        // 原来左上角 (60,100) 绕中心 (80,105) 转 90° 到 (85,85)
        let q = s.elements[0].view.polylines_mm[0][0];
        assert!((q[0] - 85.0).abs() < 0.3 && (q[1] - 85.0).abs() < 0.3, "{q:?}");
    }

    #[test]
    fn ruler_frame_follows_rotated_paper() {
        let mut s = stage(vec![]);
        for a in [0.0_f32, 90.0, 180.0, 270.0] {
            s.set_angle(a);
            s.visual_angle = a;
            s.fit_to_view(false);
            let k = s.px_per_mm();
            let fr = ruler_frame(s.pan, s.page_w, s.page_h, k, a);
            let pts: Vec<[f32; 2]> = [[0.0, 0.0], [210.0, 0.0], [0.0, 297.0], [210.0, 297.0]].iter().map(|p| s.mm_to_screen(p[0], p[1])).collect();
            let minx = pts.iter().map(|p| p[0]).fold(f32::MAX, f32::min);
            let miny = pts.iter().map(|p| p[1]).fold(f32::MAX, f32::min);
            let maxx = pts.iter().map(|p| p[0]).fold(f32::MIN, f32::max);
            assert!((fr[0] - minx).abs() < 0.5 && (fr[1] - miny).abs() < 0.5 && (fr[0] + fr[2] - maxx).abs() < 0.5, "{a}°：{fr:?}");
            // 读数：外框左边是 0，右边是转完后纸的宽（90°/270° 时是 297）
            let want_w = if a == 90.0 || a == 270.0 { 297.0 } else { 210.0 };
            assert!((ruler_mm(fr[0] + fr[2], fr[0], k) - want_w).abs() < 0.1, "{a}°");
            assert!(ruler_mm(fr[0], fr[0], k).abs() < 1e-3);
        }
    }

    #[test]
    fn rotate_handle_wins_over_column_divider() {
        let mut s = table();
        let k = s.px_per_mm();
        let off = 18.0 / k.max(0.4);
        // 旋转手柄下半截（离手柄中心 8 像素往下），也在第 2 条列线（x=40mm）的拖动区里
        let h = {
            let v = &s.elements[0].view;
            s.elem_point(v, v.w_mm * 0.5, -off + 8.0 / k)
        };
        s.press(h[0], h[1], false, false);
        assert!(matches!(s.drag, Some(Drag::Rotate { .. })), "应该是旋转手柄");
    }

    #[test]
    fn sim_advances_and_finishes() {
        let mut s = stage(vec![elem(0, 10.0, 10.0, 30.0, 40.0)]);
        s.sim_start();
        assert!(s.sim_playing);
        for _ in 0..2000 {
            s.tick(0.016);
        }
        assert!(!s.sim_playing && s.sim_progress == 1.0);
    }

    #[test]
    fn sheet_cell_hit_returns_merge_origin() {
        let sh = SheetInfo::from_raw(&serde_json::json!({
            "cellWidth": [50, 50, 100], "cellHeight": [30, 30],
            "cellRange": [{ "firstRow": 0, "lastRow": 1, "firstCol": 0, "lastCol": 1 }]
        }));
        assert_eq!((sh.col, sh.row), (3, 2));
        let mut e = Elem::new(elem(0, 0.0, 0.0, 100.0, 20.0));
        e.sheet = Some(sh);
        let s = stage(vec![]);
        assert_eq!(s.hit_cell(&e, 40.0, 15.0), Some((0, 0)), "合并格返回左上角那格");
        assert_eq!(s.hit_cell(&e, 80.0, 15.0), Some((1, 2)));
        assert_eq!(s.hit_cell(&e, 120.0, 15.0), None);
    }

    /// 一张 3 列 2 行、左上四格合并的表（毫米：列 20/20/40，行 10/10），放在 (50, 60)，已经选中。
    fn table() -> Stage {
        let px = |v: f64| v / MM_PER_PX96 as f64;
        let mut e = elem(0, 50.0, 60.0, 80.0, 20.0);
        e.kind = "sheet".into();
        e.raw = serde_json::from_value(serde_json::json!({
            "cellWidth": [px(20.0), px(20.0), px(40.0)], "cellHeight": [px(10.0), px(10.0)], "outputBorder": true,
            "cellRange": [{ "firstRow": 0, "lastRow": 1, "firstCol": 0, "lastCol": 1 }]
        }))
        .expect("表格");
        let mut s = stage(vec![e, elem(1, 94.0, 200.0, 40.0, 10.0)]);
        s.mode = 2;
        s.selected = Some(0);
        s
    }

    fn click(s: &mut Stage, x: f32, y: f32, shift: bool) {
        let a = s.mm_to_screen(x, y);
        s.press(a[0], a[1], false, shift);
        s.release();
    }

    #[test]
    fn click_picks_cell_and_shift_extends() {
        let mut s = table();
        s.selected = None;
        click(&mut s, 110.0, 65.0, false);
        assert_eq!((s.selected, s.cells()), (Some(0), None), "头一下只选中表格");
        click(&mut s, 110.0, 65.0, false);
        assert_eq!(s.cells(), Some([0, 0, 2, 2]));
        click(&mut s, 60.0, 75.0, true);
        assert_eq!(s.cells(), Some([0, 1, 0, 2]), "带上整个合并格");
        assert!(s.clear_cells() && s.cells().is_none());
        // 拖动表格不算点格子
        let (a, b) = (s.mm_to_screen(110.0, 65.0), s.mm_to_screen(120.0, 80.0));
        s.press(a[0], a[1], false, false);
        s.mouse_move(b[0], b[1], false, true);
        s.release();
        assert!(s.cells().is_none() && s.evs.iter().any(|e| matches!(e, Ev::Commit(..))));
    }

    #[test]
    fn only_visible_lines_can_be_dragged() {
        let s = table();
        let e = &s.elements[0];
        assert_eq!(s.hit_line(e, 90.0, 65.0), Some((true, 1)));
        assert_eq!(s.hit_line(e, 110.0, 70.0), Some((false, 0)));
        assert_eq!(s.hit_line(e, 70.0, 65.0), None, "合并格里面没有线");
        assert_eq!(s.hit_line(e, 60.0, 70.0), None);
        assert_eq!(s.hit_line(e, 130.0, 65.0), Some((true, 2)), "右边线");
    }

    #[test]
    fn dragging_a_line_keeps_total_and_snaps() {
        for (alt, want) in [(false, 44.0), (true, 43.4)] {
            let mut s = table();
            let (a, b) = (s.mm_to_screen(90.0, 65.0), s.mm_to_screen(93.4, 66.0));
            s.press(a[0], a[1], false, false);
            s.mouse_move(b[0], b[1], false, alt);
            s.release();
            let Some(Ev::Divider { widths, heights, .. }) = s.evs.iter().find(|e| matches!(e, Ev::Divider { .. })) else { panic!("没有改列宽") };
            let w: Vec<f32> = widths.iter().map(|v| v * MM_PER_PX96).collect();
            assert!((w.iter().sum::<f32>() - 80.0).abs() < 0.01 && (w[0] - 20.0).abs() < 0.01, "{w:?}");
            assert!((w[0] + w[1] - want).abs() < 0.05, "吸附到下面那个元素的左边：{w:?}");
            assert!(heights.iter().all(|h| (h * MM_PER_PX96 - 10.0).abs() < 0.01));
        }
    }

    #[test]
    fn line_snaps_to_background_rule_and_cancel_keeps_table() {
        let mut s = table();
        s.bg_lines.0 = vec![86.3];
        let (a, b) = (s.mm_to_screen(90.0, 65.0), s.mm_to_screen(86.8, 65.0));
        s.press(a[0], a[1], false, false);
        s.mouse_move(b[0], b[1], false, false);
        assert_eq!(s.snap.0, Some(86.3));
        s.cancel();
        s.release();
        assert!(!s.evs.iter().any(|e| matches!(e, Ev::Divider { .. })));
    }
}
