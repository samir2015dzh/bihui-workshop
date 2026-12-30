//! 应用核心：界面状态、各页签的刷新、画布事件、遥测和主题，照 `app.js` 逐段对应。

use crate::dlg::{self, CvEv, Layer};
use crate::form::{icon, FormSync};
use crate::js::{from, int_or, js, num, show, J};
use crate::rt::{call, clip_get, clip_set, free, sleep, spawn};
use crate::stage::{Cursor, Ev, Palette, Stage, MODE_EXTERNAL};
use crate::{AppWindow, MenuDef, MenuItemDef, Op, QueueRow, RailItem, Tray, D, T, U};
use bh_desk::commands_ext as ext;
use bh_desk::{ExcelCanvasSnapshot, MediaInfoResp, MultiPagePreviewResp, PathStats, SharedState};
use bh_layout::grid::GridLineInfo;
use serde_json::{json, Value};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use slint::winit_030::{winit::platform::windows::WindowAttributesExtWindows, WinitWindowAccessor};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::future::Future;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// (短名, 标题, 说明, 图标)，下标就是页签号。
pub const MODES: [(&str, &str, &str, &str); 12] = [
    ("笔记", "笔记多页排版", "按行距与边距自动折行切页", "modeNote"),
    ("文字", "文字富段落排版", "支持段落缩进、对齐与 .word 文档", "modeWord"),
    ("画布", "自由混排画布", "多元素混排、磁吸对齐与套打填表", "modeExcel"),
    ("方格", "稿纸方格排版", "原稿纸对格书写与标点避头尾", "modeGrid"),
    ("波浪", "波浪线灰度画", "按明暗调制正弦振幅一笔成画", "modeSquiggle"),
    ("单线", "中心线骨架细化", "提取线稿单笔中心骨架路径", "modeThinning"),
    ("轮廓", "边缘轮廓描边", "提取明暗边界生成闭合轮廓线", "modeEdge"),
    ("扫描", "实心平行线填充", "横向或竖向蛇形扫描填充暗部", "modeLines"),
    ("点阵", "灰度抖动点阵", "拜耳 / 误差扩散 / 随机点阵雕刻", "modeDot"),
    ("素描", "四向交叉素描", "0° / 45° / 90° / 135° 多层排线素描", "modeSketch"),
    ("SVG", "SVG 矢量图纸", "解析矢量曲线与文字转轮廓", "modeSvg"),
    ("CAD", "CAD 工程图 (.dxf)", "自动识别单位并展开块与样条曲线", "modeDxf"),
];

/// 导航按钮的纵坐标：分组标签（排版 / 图像 / 矢量）占掉的高度已算进去。
const RAIL_Y: [f32; 12] = [27.0, 76.0, 125.0, 174.0, 247.0, 296.0, 345.0, 394.0, 443.0, 492.0, 565.0, 614.0];

const ACCENTS: [(&str, &str); 5] =
    [("靛青蓝", "#2b59c3"), ("松石青", "#0d8a7b"), ("朱砂赭", "#c2512d"), ("藤萝紫", "#684ce6"), ("泥金褐", "#9b6b24")];

/// 输出角度由后端旋转、画布按角度旋转显示的页签：笔记、文字、格子。
const PAGE_ROTATE_MODES: [i32; 3] = [0, 1, 3];

/// 选中元素的一份快照。
#[derive(Clone)]
pub struct Sel {
    pub id: usize,
    pub kind: String,
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub rot: f64,
    pub locked: bool,
    pub raw: Rc<Value>,
}

#[derive(Clone, Default)]
pub struct SnapMeta {
    pub width_cm: f32,
    pub height_cm: f32,
    pub landscape: bool,
    pub angle: f32,
    pub has_bg: bool,
    pub can_undo: bool,
    pub can_redo: bool,
    /// 元素个数。
    pub count: usize,
}

#[derive(Default)]
pub struct WordUi {
    pub init: bool,
    pub cursor: usize,
    pub start: usize,
    pub end: usize,
    pub total: usize,
    pub has_geom: bool,
    pub style: Value,
    pub text: String,
}

/// 笔记、方格页参数里属于正文的几项：不随页签参数存档，只进自动备份。
pub const TEXT_KEYS: [&str; 3] = ["text", "customLineOffsets", "customStartOffsets"];

/// 笔记、文字、方格三页一打开就摆着的示例文字。
const SAMPLES: [&str; 3] = [
    "笔记多页自动排版示例\n系统按照纸张尺寸、四周边距与每页行数自动折行切页，并完整支持多字体混排、派生音标字符与随机手写抖动。",
    "文字页富段落排版\n支持直接点击画布定位光标、拖选修改局部字体与字号，支持左中右与分散对齐、自然段缩进，并兼容 .word 文档读写。",
    "静夜思\n床前明月光，疑是地上霜。\n举头望明月，低头思故乡。",
];

/// 正文改一步时要跟着换回去的几项：「编辑内容」里和正文一起改的，和方格页的逐行微调。
const TEXT_SIDE: [&str; 5] = ["customLineOffsets", "customStartOffsets", "autoGp", "gpNum", "firstLineAlign"];

impl St {
    /// 改笔记（`note`）或方格页的参数。凡是会动正文的都走这里：正文变了就记一步，能撤销。
    pub fn change_sheet(&mut self, note: bool, f: impl FnOnce(&mut Value)) {
        let p = if note { &mut self.note } else { &mut self.gridp };
        let side = |p: &Value| TEXT_SIDE.map(|k| p.get(k).cloned().unwrap_or_default());
        let (old, before) = (p.s("text"), side(p));
        f(p);
        let new = p.s("text");
        if new != old {
            let c = |s: &str| s.chars().collect::<Vec<_>>();
            self.text_hist[usize::from(!note)].record(&c(&old), &c(&new), before, side(p), bh_desk::serial_mgr::now_ms(), |c| *c == '\n');
        }
    }

    /// 撤销（`undo`）或重做正文的一步，返回改动末尾在正文里的字节位置；没有可退的是 `None`。
    pub fn text_step(&mut self, note: bool, undo: bool) -> Option<usize> {
        let h = &mut self.text_hist[usize::from(!note)];
        let s = if undo { h.undo() } else { h.redo() }?;
        let p = if note { &mut self.note } else { &mut self.gridp };
        if !note {
            // 这一步以后单独调过的逐行微调：记下来，重做（撤销）回到这儿时还在
            let now = if undo { &mut s.after } else { &mut s.before };
            for (v, k) in now.iter_mut().zip(TEXT_SIDE).take(2) {
                *v = p.get(k).cloned().unwrap_or_default();
            }
        }
        let (gone, back, from, to) = if undo { (&s.new, &s.old, &s.after, &s.before) } else { (&s.old, &s.new, &s.before, &s.after) };
        let mut t: Vec<char> = p.s("text").chars().collect();
        t.splice(s.at..(s.at + gone.len()).min(t.len()), back.iter().copied());
        let cur = t[..s.at + back.len()].iter().map(|c| c.len_utf8()).sum();
        p.put("text", t.into_iter().collect::<String>());
        for (i, k) in TEXT_SIDE.iter().enumerate() {
            // 逐行微调只对得上那时的正文，总是换回去；别的那一步没改过就不动（可能是后来单独改的）
            if !note && i < 2 || from[i] != to[i] {
                p.put(k, to[i].clone());
            }
        }
        Some(cur)
    }
}

pub struct St {
    /// 笔记、方格页正文的撤销记录。
    pub text_hist: [bh_desk::history::History<char, [Value; 5]>; 2],
    /// 表格里正在改字的格子。
    pub cell_edit: Option<crate::sheet_cell::Editing>,
    /// 拖表格线：正在重排，和等着排的新尺寸。
    div_busy: bool,
    div_next: Option<(usize, Vec<f32>, Vec<f32>)>,
    pub mode: i32,
    pub fonts: Vec<String>,
    pub derived: Vec<String>,
    pub catalog: Vec<bh_desk::FontCatalogItem>,
    pub machines: Vec<Value>,
    pub profile: Value,
    pub word_papers: Vec<Value>,
    pub word_paper: String,
    pub snap: Option<SnapMeta>,
    /// 快照序号，选中元素的 JSON 按它缓存。
    snap_seq: u64,
    /// 上一次快照里字没排完的文字框（按内容指纹，见 [`elem_print`]）。只在新出现时提示一次，免得每拖一下都弹；
    /// 按下标记的话删掉前面的元素、调了层次，同一个框换了下标又会弹一次。
    truncated: Vec<u64>,
    pub tpl_path: String,
    /// 这份模板打开时缺字体或跳过了内容：存回原文件会丢东西，先问一句。
    pub tpl_lossy: bool,
    /// 复制的元素，可以是好几个。
    pub clip: Vec<Value>,
    /// 选区书写：各页记着的框和元素。
    pub picks: std::collections::BTreeMap<usize, bh_desk::Pick>,
    pub page: usize,
    pub pages: usize,
    pub media: Option<MediaInfoResp>,
    pub svg_path: String,
    pub dxf_path: String,
    pub ext_name: String,
    pub angles: HashMap<i32, f32>,
    pub rev: u64,
    /// 最近一次写进自动备份时的版本号（「已备份」，不是「已存成模板」）。
    saved_rev: u64,
    /// 画布现在的内容指纹（见 [`canvas_print`]）。
    canvas_print: u64,
    /// 同上，但不含底图浓淡：拖浓淡滑块时不用等整张画布的快照。
    canvas_core: u64,
    /// 最近一次存成模板（或打开模板、新建空白）时的画布指纹；和现在的不一样就是有没存的改动。
    /// 不拿版本号比：改设置、在别的页签排版也会让版本号变，画布没动也会说没保存。
    tpl_print: u64,
    pub locked_bachin: bool,
    pub auto_shutdown: bool,
    paper_prompt: bool,
    pub q_checked: BTreeSet<u64>,
    pub tel: Option<bh_desk::serial_mgr::TelemetrySnapshot>,
    pub note_tpl: String,
    pub grid_tpl: String,
    pub grid_lines: Vec<GridLineInfo>,
    pub word: WordUi,
    /// 缩进四项先改后点「应用缩进」，没应用前记在这里。
    pub indent: Option<Value>,
    /// 文字页打开或存过的 .word，Ctrl+S 直接写回它；空的就先问存到哪。
    pub word_path: String,
    /// 文字页改过几次（字、字号、纸张都算），和存盘时记下的不同就是有没存的。
    pub word_rev: u64,
    word_saved: u64,
    pub note: Value,
    pub wordp: Value,
    pub gridp: Value,
    pub img_scale: f64,
    /// 波浪、单线、轮廓、扫描、点阵、素描、SVG、CAD 的参数，下标 = 页签号 - 4。
    pub opts: [Value; 8],
    pub est: i64,
    pub ports: Vec<String>,
    pub bauds: Vec<String>,
    pub ebb_max: (i32, i32),
    pub api_port: u16,
    pub enc: usize,
    /// 笔记页、方格页各自上次导入的文件，和导入当时的正文（换编码时按它重新读）。
    pub last_import: [(String, String); 2],
    pub copies: i64,
    pub raw: String,
    pub jog: f64,
    pub zjog: f64,
    trace_fetch: u64,
    ins_err: String,
}

/// 图像页签的出厂参数（SVG / CAD 同一套）。
pub fn default_opts(i: usize) -> Value {
    match i {
        0 => json!({"linesPerMm":2,"sliderYmult":30,"sliderXstep":95,"sliderSmooth":50,"sliderMaxBrightness":100,"sliderMinBrightness":0,"dpi":96}),
        1 => json!({"sliderSmooth":5,"sliderOptimize":1,"sliderThreshold":30}),
        2 => json!({"thinFirst":false,"sliderThreshold":50,"sliderNoise":0,"simplifySlider":0}),
        3 => json!({"sliderToolsize":3,"scaleThreshold":60,"vertical":false,"dpi":96}),
        4 => json!({"method":"OrderedBayer","linesPerMm":4,"filterSlider":1,"dwellSec":0.2,"dpi":96,"scale":1.0,"internalScale":1.0}),
        5 => json!({"linesPerMm":2,"layers":4,"maxGray":200,"dpi":96}),
        _ => json!({"simplifySlider":0,"scale":1.0,"encoding":"Auto"}),
    }
}

impl Default for St {
    fn default() -> Self {
        St {
            cell_edit: None,
            div_busy: false,
            div_next: None,
            mode: 2,
            fonts: vec![],
            derived: vec![],
            catalog: vec![],
            machines: vec![],
            profile: Value::Null,
            word_papers: vec![],
            word_paper: String::new(),
            snap: None,
            snap_seq: 0,
            truncated: Vec::new(),
            tpl_path: String::new(),
            tpl_lossy: false,
            clip: Vec::new(),
            picks: Default::default(),
            page: 0,
            pages: 1,
            media: None,
            svg_path: String::new(),
            dxf_path: String::new(),
            ext_name: String::new(),
            angles: HashMap::new(),
            rev: 0,
            saved_rev: 0,
            canvas_print: 0,
            canvas_core: 0,
            tpl_print: 0,
            locked_bachin: false,
            auto_shutdown: false,
            paper_prompt: false,
            q_checked: BTreeSet::new(),
            tel: None,
            note_tpl: "默认".into(),
            grid_tpl: "默认".into(),
            grid_lines: vec![],
            text_hist: Default::default(),
            word: WordUi::default(),
            indent: None,
            word_path: String::new(),
            word_rev: 0,
            word_saved: 0,
            note: json!({
                "pageWidthMm":210,"pageHeightMm":297,"leftGapMm":31.8,"rightGapMm":31.8,"topGapMm":25.4,"bottomGapMm":25.4,
                "lineNum":30,"fontSizePct":95,"spaceMm":1.0,"autoGp":true,"gpNum":1,"firstLineAlign":"LEFT","showGuides":true,
                "fonts":[],"chances":[20],
                "text":SAMPLES[0]
            }),
            wordp: json!({
                "pageWidthMm":209,"pageHeightMm":296,"leftGapMm":31.8,"rightGapMm":31.8,"topGapMm":25.4,"bottomGapMm":25.4,
                "lineNum":26,"charSpaceMm":1.0,"textSizePct":100,"align":"Left","speType":0,"speValueMm":0,"leftIndentMm":0,"rightIndentMm":0,
                "fonts":[],"chances":[20],
                "text":SAMPLES[1]
            }),
            gridp: json!({
                "widthMm":157,"heightMm":215,"rowGapMm":2.9,"colGapMm":0.0,"cols":20,"rows":20,"fontSizePct":100,
                "autoGp":true,"gpNum":1,"firstLineAlign":"LEFT","showGuides":true,
                "fonts":[],"chances":[20],"customLineOffsets":{},"customStartOffsets":{},
                "text":SAMPLES[2]
            }),
            img_scale: 1.0,
            opts: std::array::from_fn(default_opts),
            est: 0,
            ports: vec![],
            bauds: vec!["115200".into(), "250000".into(), "9600".into()],
            ebb_max: (32767, 3000),
            api_port: 8899,
            enc: 0,
            last_import: Default::default(),
            copies: 1,
            raw: String::new(),
            jog: 1.0,
            zjog: 1.0,
            trace_fetch: 0,
            ins_err: String::new(),
        }
    }
}

impl St {
    pub fn kind(&self) -> String {
        let k = self.profile.get("machine").map(|m| m.s("type")).unwrap_or_default();
        if k.is_empty() {
            "Grbl".into()
        } else {
            k
        }
    }

    fn machine_name(&self, d: &str) -> String {
        let n = self.profile.get("machine").map(|m| m.s("name")).unwrap_or_default();
        if n.is_empty() {
            d.into()
        } else {
            n
        }
    }

    /// 没选字体时依次退到「默认混排字体」和第一款字体。
    pub fn eff_fonts(&self, picked: &[String]) -> Vec<String> {
        if !picked.is_empty() {
            return picked.to_vec();
        }
        let dlg = self.profile.get("fontsDialog").map(|d| d.strs("fontsName")).unwrap_or_default();
        if !dlg.is_empty() {
            return dlg;
        }
        self.fonts.first().cloned().into_iter().collect()
    }

    pub fn eff_chances(&self, fonts: &[String], chances: &[f64]) -> Vec<i64> {
        let ok = |v: &[f64]| v.len() == fonts.len();
        if ok(chances) {
            return chances.iter().map(|c| (*c as i64).max(0)).collect();
        }
        let dlg = self.profile.get("fontsDialog").map(|d| d.nums("chance")).unwrap_or_default();
        if ok(&dlg) {
            return dlg.iter().map(|c| (*c as i64).max(0)).collect();
        }
        vec![20; fonts.len()]
    }

    /// 某组参数实际用的字体和权重。
    pub fn pair(&self, p: &Value) -> (Vec<String>, Vec<i64>) {
        let f = self.eff_fonts(&p.strs("fonts"));
        let c = self.eff_chances(&f, &p.nums("chances"));
        (f, c)
    }

    pub fn font_name(&self, f: &str) -> String {
        match self.catalog.iter().find(|x| x.file_name == f) {
            Some(x) if !x.display_name.is_empty() => x.display_name.clone(),
            _ => {
                let cut = f.len().saturating_sub(6);
                if f.is_char_boundary(cut) && f[cut..].eq_ignore_ascii_case(".gfont") {
                    f[..cut].into()
                } else {
                    f.into()
                }
            }
        }
    }

    pub fn font_tags(&self, f: &[String], c: &[i64]) -> Vec<String> {
        f.iter()
            .enumerate()
            .map(|(i, x)| {
                let n = self.font_name(x);
                if f.len() > 1 {
                    format!("{n} ×{}", c.get(i).copied().unwrap_or(20))
                } else {
                    n
                }
            })
            .collect()
    }

    /// 带字体的请求参数（笔记 / 文字 / 格子页共用）。
    fn req(&self, p: &Value, reroll: bool) -> Value {
        let (f, c) = self.pair(p);
        let mut r = p.clone();
        r.merge(json!({"fonts": f, "chances": c, "activePage": self.page, "reroll": reroll}));
        r
    }
}

pub struct App {
    pub ui: AppWindow,
    pub tray: Option<Tray>,
    pub stage: RefCell<Stage>,
    pub st: RefCell<St>,
    pub dlgs: RefCell<Vec<Layer>>,
    side: RefCell<FormSync>,
    ops: Rc<VecModel<Op>>,
    over: Rc<VecModel<Op>>,
    timer: slint::Timer,
    last: Cell<Instant>,
    touched: Cell<bool>,
    seq: Cell<u64>,
    /// 文章页、方格页画着的是第几次重算的结果；和 `seq` 一样就说明没有要重排的改动。
    drawn: Cell<u64>,
    toast_seq: Cell<u64>,
    text_seq: Cell<u64>,
    text_dirty: Cell<bool>,
    /// 上次自动备份正文失败的原因。
    backup_err: RefCell<String>,
    tab_save: RefCell<HashMap<String, u64>>,
    /// 还在 420ms 防抖里、没写盘的页签参数；退出前要立刻写掉，不然最后那下改动丢了。
    tab_pending: RefCell<HashMap<String, Value>>,
    /// 页签序号：每切一次页签加一。后台调用发出前记下，结果回来时对一下，切走了就别把结果画到别的页签上。
    tab_seq: Cell<u64>,
    /// 已经安排了「把当前页签重算一遍」，还没跑。
    resync: Cell<bool>,
    busy: Cell<bool>,
    raw_cache: RefCell<Option<(usize, u64, Rc<Value>)>>,
    beats: RefCell<Vec<slint::Timer>>,
}

thread_local! {
    static APP: OnceCell<Rc<App>> = const { OnceCell::new() };
}

/// 不用系统标题栏：Win10 上它切到深色后底色仍可能是白的。窗口按钮画在顶栏里，这里留住系统阴影。
/// 要在建界面之前调。
pub fn setup_window() {
    let r = slint::BackendSelector::new()
        .backend_name("winit".into())
        .with_winit_window_attributes_hook(|a| a.with_decorations(false).with_undecorated_shadow(true))
        .select();
    if let Err(e) = r {
        bh_desk::errlog::log("启动", &format!("窗口后端设置失败：{e}"));
    }
}

/// 界面字体里没有的符号（✓、箭头、制图符号等）用 Segoe UI Symbol 补，不然显示成方块。要在建界面之前调。
pub fn setup_fonts() {
    use slint::fontique_012::{fontique::GenericFamily, shared_collection};
    let mut fonts = shared_collection();
    let id = fonts.family_id("Segoe UI Symbol");
    fonts.append_generic_families(GenericFamily::SansSerif, id.into_iter());
}

thread_local! {
    /// 主窗口的句柄；还没取到时是 0。
    static HWND: Cell<isize> = const { Cell::new(0) };
}

/// 窗口底色。
pub fn back_color() -> slint::Color {
    app().ui.global::<T>().get_bg()
}

/// 顶栏上的窗口动作。
pub fn window_act(what: &str) {
    let a = app();
    let w = a.ui.window();
    #[cfg(debug_assertions)]
    crate::probe::log(&format!("窗口动作 {what}"));
    match what {
        "drag" => {
            w.with_winit_window(|w| w.drag_window());
        }
        "min" => w.set_minimized(true),
        "max" => match HWND.get() {
            0 => w.set_maximized(!w.is_maximized()),
            h => crate::resize::toggle_max(h, w.is_maximized()),
        },
        _ => crate::confirm_exit(),
    }
}

pub fn app() -> Rc<App> {
    APP.with(|a| a.get().expect("界面还没建好").clone())
}

pub fn fmt_sec(s: i64) -> String {
    let s = s.max(0);
    format!("{:02}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
}

pub fn base_name(p: &str) -> String {
    p.rsplit(['/', '\\']).next().unwrap_or(p).to_string()
}

fn model(v: &[String]) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(v.iter().map(SharedString::from).collect::<Vec<_>>()))
}

fn api_tab_to_mode(i: usize) -> i32 {
    match i {
        8 => 10,
        9 => 11,
        10 => 8,
        11 => 9,
        n => n.min(11) as i32,
    }
}

fn empty_preview() -> MultiPagePreviewResp {
    MultiPagePreviewResp {
        page_width_mm: 210.0,
        page_height_mm: 297.0,
        page_count: 1,
        pages_polylines_mm: vec![vec![]],
        guide_polylines_mm: vec![],
        stats: PathStats { path_count: 0, point_count: 0, draw_length_mm: 0.0, travel_length_mm: 0.0, bbox_mm: [0.0; 4], est_seconds: 0 },
        grid_line_infos: None,
    }
}

thread_local! {
    /// 双击文件、把文件拖到程序图标上启动时要打开的文件，界面起来后打开。
    static STARTUP_FILES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// 这一次拖进窗口的文件（攒齐了一起处理）。
    static DROPPED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub fn set_startup_files(files: Vec<String>) {
    STARTUP_FILES.set(files);
}

/// 打开从外面来的文件（双击文件、拖到程序图标上、拖进窗口）：按扩展名切到对应页签再载入，
/// 和本地接口打开文件走同一套，切页签、提示缺字体和跳过的内容都由下一次心跳的打开事件接着做。
/// 一次只开一个：给了几个就开第一个，提示一句。
pub async fn open_files(files: Vec<String>) {
    let Some(first) = files.first().cloned() else { return };
    let a = app();
    if !may_replace(&first).await {
        return;
    }
    let p = first.clone();
    if ok(call(move |s| bh_desk::open_path(s, &p)).await).is_none() {
        return;
    }
    if files.len() > 1 {
        a.toast(&format!("一次只能打开一个文件，已打开「{}」", base_name(&first)));
    }
}

/// 拖进来、双击打开的文件会换掉现在的内容：有没保存的画布、写着的文字就先问一句。
async fn may_replace(path: &str) -> bool {
    let a = app();
    let ext = path.rsplit('.').next().unwrap_or("").to_lowercase();
    let what = match ext.as_str() {
        "json" if a.unsaved_canvas() => "画布上有没保存的改动",
        "txt" | "doc" | "docx" | "word" => {
            let on = if ext == "word" { 1 } else { a.st.borrow().mode as usize };
            if !a.own_text(if on == 0 || on == 3 { on } else { 1 }) {
                return true;
            }
            "这一页已经有文字了"
        }
        _ => return true,
    };
    dlg::confirm_with("打开文件", &format!("{what}，打开「{}」会把它换掉。要打开吗？", base_name(path)), "换掉并打开", "取消", true).await
}

/// 出错就弹提示，成功返回值。
pub fn ok<R>(r: Result<R, String>) -> Option<R> {
    r.map_err(|e| app().toast(&e)).ok()
}

impl App {
    pub fn create(ui: AppWindow, tray: Option<Tray>) -> Rc<App> {
        let a = Rc::new(App {
            tray,
            stage: RefCell::new(Stage::default()),
            st: RefCell::new(St::default()),
            dlgs: RefCell::new(vec![]),
            side: RefCell::new(FormSync::new("s.")),
            ops: Rc::new(VecModel::default()),
            over: Rc::new(VecModel::default()),
            timer: slint::Timer::default(),
            last: Cell::new(Instant::now()),
            touched: Cell::new(false),
            seq: Cell::new(0),
            drawn: Cell::new(0),
            toast_seq: Cell::new(0),
            text_seq: Cell::new(0),
            text_dirty: Cell::new(false),
            backup_err: RefCell::default(),
            tab_save: RefCell::new(HashMap::new()),
            tab_pending: RefCell::new(HashMap::new()),
            tab_seq: Cell::new(0),
            resync: Cell::new(false),
            busy: Cell::new(false),
            raw_cache: RefCell::new(None),
            beats: RefCell::new(vec![]),
            ui,
        });
        a.ui.set_ops(a.ops.clone().into());
        a.ui.set_over(a.over.clone().into());
        a.ui.set_side(a.side.borrow().model.clone().into());
        APP.with(|x| x.set(a.clone()).ok());
        a
    }

    // ==================== 小工具 ====================

    pub fn toast(self: &Rc<Self>, msg: &str) {
        #[cfg(debug_assertions)]
        crate::probe::log(msg);
        self.ui.set_toast(msg.into());
        self.ui.set_toast_on(true);
        let n = self.toast_seq.get() + 1;
        self.toast_seq.set(n);
        let a = self.clone();
        // 字多的多留一会儿，最多 8 秒
        let ms = (msg.chars().count() as u64 * 130).clamp(3000, 8000);
        slint::Timer::single_shot(Duration::from_millis(ms), move || {
            if a.toast_seq.get() == n {
                a.ui.set_toast_on(false);
            }
        });
    }

    pub fn set_title(&self, name: &str) {
        let n = if name.trim().is_empty() { "未命名画布" } else { name.trim() };
        self.ui.set_doc_title(n.into());
        self.ui.set_win_title(if n == "未命名画布" { "笔绘工坊".into() } else { slint::format!("{n} - 笔绘工坊") });
    }

    /// 状态改了就调：侧栏和弹窗在本轮事件处理完后统一刷新一次。
    pub fn touch(self: &Rc<Self>) {
        if !self.touched.replace(true) {
            let a = self.clone();
            slint::Timer::single_shot(Duration::ZERO, move || a.flush_ui());
        }
    }

    pub fn flush_ui(&self) {
        self.touched.set(false);
        // 菜单里哪些项能点跟着状态走：页签、有没有底图、机型、连没连机变了才重建
        thread_local! { static MENU_SIG: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) }; }
        let sig = {
            let st = self.st.borrow();
            format!("{}|{}|{}|{}", st.mode, st.snap.as_ref().is_some_and(|s| s.has_bg), st.kind(), st.tel.as_ref().is_some_and(|t| t.port_open))
        };
        if MENU_SIG.with(|m| m.replace(sig.clone()) != sig) {
            crate::menu::build(self);
        }
        let cards = crate::side::view(self);
        self.side.borrow_mut().update(cards);
        dlg::render(self);
        self.sync_toolbar();
    }

    pub fn sel(&self) -> Option<Sel> {
        let seq = self.st.borrow().snap_seq;
        let stage = self.stage.borrow();
        let v = &stage.selected_elem()?.view;
        let mut cache = self.raw_cache.borrow_mut();
        let raw = match &*cache {
            Some((i, s, r)) if (*i, *s) == (v.id, seq) => r.clone(),
            _ => {
                let r = Rc::new(js(&v.raw));
                *cache = Some((v.id, seq, r.clone()));
                r
            }
        };
        Some(Sel {
            id: v.id,
            kind: v.kind.clone(),
            name: v.name.clone(),
            x: v.x_mm as f64,
            y: v.y_mm as f64,
            w: v.w_mm as f64,
            h: v.h_mm as f64,
            rot: v.rotation_deg as f64,
            locked: v.locked,
            raw,
        })
    }

    fn sync_toolbar(&self) {
        let st = self.st.borrow();
        let stage = self.stage.borrow();
        let ids = stage.ids();
        let sel = (!ids.is_empty()).then(|| ids.iter().all(|&i| stage.elements[i].view.locked));
        let ui = &self.ui;
        ui.set_tb_undo(st.snap.as_ref().is_some_and(|s| s.can_undo));
        ui.set_tb_redo(st.snap.as_ref().is_some_and(|s| s.can_redo));
        ui.set_tb_paste(!st.clip.is_empty());
        ui.set_tb_sel(sel.is_some());
        ui.set_tb_locked(sel == Some(true));
        ui.set_tb_multi(ids.len() > 1);
        ui.set_tb_group(ids.len() > 1 && ids.iter().all(|&i| stage.elements[i].group.is_some() && stage.elements[i].group == stage.elements[ids[0]].group));
        ui.set_tb_box(stage.box_select);
    }

    // ==================== 画布 ====================

    /// 操作画布，随后处理它发出的事件并安排重画。
    pub fn on_stage<R>(self: &Rc<Self>, f: impl FnOnce(&mut Stage) -> R) -> R {
        let (r, evs) = {
            let mut s = self.stage.borrow_mut();
            let r = f(&mut s);
            (r, std::mem::take(&mut s.evs))
        };
        for e in evs {
            self.stage_event(e);
        }
        self.sync_cursor();
        self.kick();
        r
    }

    /// 指针形状单独更新：移到控制柄、表格线上时画面没有要重画的，等重画就一直不变。
    fn sync_cursor(&self) {
        self.ui.set_cursor(match self.stage.borrow().cursor {
            Cursor::Default => 0,
            Cursor::Grab => 1,
            Cursor::Grabbing => 2,
            Cursor::Move => 3,
            Cursor::Text => 4,
            Cursor::Crosshair => 5,
            Cursor::ColResize => 6,
            Cursor::RowResize => 7,
            Cursor::EwResize => 8,
            Cursor::NsResize => 9,
            Cursor::NwseResize => 10,
        });
    }

    fn kick(self: &Rc<Self>) {
        if self.timer.running() {
            return;
        }
        self.last.set(Instant::now());
        let a = self.clone();
        self.timer.start(slint::TimerMode::Repeated, Duration::from_millis(8), move || a.frame());
    }

    fn frame(self: &Rc<Self>) {
        let now = Instant::now();
        let dt = (now - self.last.replace(now)).as_secs_f32();
        let (alive, evs) = {
            let mut s = self.stage.borrow_mut();
            let alive = s.tick(dt);
            (alive, std::mem::take(&mut s.evs))
        };
        for e in evs {
            self.stage_event(e);
        }
        if alive || self.stage.borrow().dirty {
            self.paint();
        } else {
            self.timer.stop();
        }
    }

    fn palette(&self) -> Palette {
        let t = self.ui.global::<T>();
        Palette {
            paper: t.get_paper(),
            ink: t.get_ink(),
            panel: t.get_panel(),
            line: t.get_line(),
            muted: t.get_muted(),
            accent: t.get_accent(),
            snap: t.get_snap(),
            guide: t.get_guide(),
        }
    }

    /// 有没画的改动就现在画，不等下一拍。
    pub fn paint_now(&self) {
        if self.stage.borrow().dirty {
            self.paint();
        }
    }

    pub fn paint(&self) {
        let pal = self.palette();
        let mut s = self.stage.borrow_mut();
        let (p, o) = s.paint(&pal);
        s.dirty = false;
        put_ops(&self.ops, p.ops);
        put_ops(&self.over, o.ops);
        let k = s.px_per_mm();
        let ui = &self.ui;
        ui.set_angle(s.visual_angle);
        ui.set_page_cx(s.pan[0] + s.page_w * k / 2.0);
        ui.set_page_cy(s.pan[1] + s.page_h * k / 2.0);
        match &s.hud {
            Some((x, y, t)) => {
                ui.set_hud(t.into());
                ui.set_hud_x(*x);
                ui.set_hud_y(*y);
            }
            None => ui.set_hud("".into()),
        }
        if let Some([x, y, h]) = s.word_caret() {
            ui.set_caret_x(x);
            ui.set_caret_y(y);
            ui.set_caret_h(h);
        }
        drop(s);
        self.sync_cursor();
    }

    fn stage_event(self: &Rc<Self>, e: Ev) {
        let ui = &self.ui;
        match e {
            Ev::Zoom => {
                crate::sheet_cell::commit();
                ui.set_zoom(slint::format!("{}%", (self.stage.borrow().zoom * 100.0).round()));
            }
            Ev::AutoFit => ui.set_vb_fit(self.stage.borrow().auto_fit),
            Ev::Coords(c) => ui.set_st_coords(match c {
                Some((x, y)) => slint::format!("X {x:.1} Y {y:.1} mm"),
                None => "X — Y —".into(),
            }),
            Ev::Live => self.touch(),
            Ev::Selection => {
                ui.set_st_sel(match self.sel() {
                    Some(s) => slint::format!("已选 {} ({:.1}×{:.1}mm)", s.name, s.w, s.h),
                    None => match self.stage.borrow().multi.len() {
                        0 => "".into(),
                        n => slint::format!("已选 {n} 个元素"),
                    },
                });
                self.st.borrow_mut().ins_err.clear();
                self.touch();
            }
            Ev::Sim => {
                let s = self.stage.borrow();
                ui.set_sim_on(s.sim_active);
                ui.set_sim_playing(s.sim_playing);
                ui.set_sim_progress(s.sim_progress as f32);
            }
            Ev::OriginEnd(x, y) => {
                let mark = self.tab_mark();
                spawn(async move {
                    let r = call(move |s| bh_desk::excel_set_origin_offset(s, x, y)).await;
                    if let Some(snap) = ok(r) {
                        let a = app();
                        a.apply_snap_if(snap, mark);
                        a.toast(&format!("坐标原点偏移 X {x:.1} mm，Y {y:.1} mm（随模板保存，影响书写位置）"));
                    }
                })
            }
            Ev::Commit(id, op) => {
                spawn(async move {
                    // 等结果时可能已经点了别的元素：别把选中拉回来，不然接着按 Delete 删的是它
                    if !excel_at(id, move |s| bh_desk::excel_transform_box(s, id, op)).await {
                        refresh(false).await;
                    }
                })
            }
            Ev::Place(pos) => multi(json!({"op":"place","pos":pos})),
            Ev::Pick => self.pick_changed(),
            Ev::Divider { id, widths, heights } => self.divider(id, widths, heights),
            Ev::DividerLive { id, widths, heights } => self.divider_live(id, widths, heights),
            Ev::Cell(id, r, c) => {
                // 等这次点击收起旧的文字框以后再开新的
                spawn(async move { crate::sheet_cell::edit(id, r, c) });
            }
            Ev::BgChanged => spawn(async {
                let src = app().stage.borrow().bg_src();
                if let Some(src) = src {
                    let s2 = src.clone();
                    let px = crate::rt::free(move |_| Ok(crate::stage::decode_pixels(&s2))).await.ok().flatten();
                    app().on_stage(|s| s.set_bg(&src, px.map(slint::Image::from_rgba8)));
                }
                if let Ok(l) = call(bh_desk::table::excel_bg_lines).await {
                    app().stage.borrow_mut().bg_lines = l;
                }
            }),
            Ev::Edit(id) => {
                self.on_stage(|s| s.select(Some(id)));
                if let Some(s) = self.sel() {
                    crate::side::open_editor(s);
                }
            }
            Ev::Context { x, y, grid_row, cell } => crate::menu::open_context(self, x, y, grid_row.map(|r| r.max(0) as usize), cell),
            Ev::Dismiss => {
                ui.set_ctx_open(false);
                crate::sheet_cell::commit();
            }
            Ev::WordFocus => ui.invoke_focus_ime(),
            Ev::WordCommit { cursor, start, end } => {
                {
                    let mut st = self.st.borrow_mut();
                    (st.word.cursor, st.word.start, st.word.end) = (cursor, start, end);
                }
                let action = json!({"op":"selectOrMove","activePage":self.st.borrow().page,"cursor":cursor,"selStart":start,"selEnd":end});
                word_queue(move || Some((action, true)));
                ui.invoke_focus_ime();
            }
        }
    }

    /// 拖表格线时格里的字跟着重排；算不过来就只算最新的尺寸。
    fn divider_live(&self, id: usize, w: Vec<f32>, h: Vec<f32>) {
        {
            let mut st = self.st.borrow_mut();
            st.div_next = Some((id, w, h));
            if std::mem::replace(&mut st.div_busy, true) {
                return;
            }
        }
        spawn(async {
            loop {
                let next = app().st.borrow_mut().div_next.take();
                let Some((id, w, h)) = next else { break };
                if let Ok(p) = call(move |s| bh_desk::table::excel_preview_sheet_sizes(s, id, w, h)).await {
                    app().on_stage(|s| s.set_divider_polys(id, &p));
                }
            }
            app().st.borrow_mut().div_busy = false;
        });
    }

    /// 拖完表格的行列分隔线：把新列宽、行高连同原内容一起存回去。
    fn divider(self: &Rc<Self>, id: usize, widths: Vec<f32>, heights: Vec<f32>) {
        let Some(s) = self.sel().filter(|s| s.id == id) else { return };
        let raw = &s.raw;
        let pi = raw.get("pageInfo").cloned().unwrap_or_default();
        let pick = |a: &str, b: &str| {
            let v = raw.list(a);
            if raw.get(a).is_some_and(Value::is_array) {
                v
            } else {
                raw.list(b)
            }
        };
        let data = pick("allData", "data");
        if data.is_empty() {
            return;
        }
        let pln = raw.i("pageLineNum", 0).max(0) as usize;
        let pidx = raw.i("pageIndex", 0).max(0) as usize;
        let off = if pln > 0 && pln < data.len() { pidx * pln } else { 0 };
        let mut full = raw.nums("allRowHeights");
        if full.len() != data.len() {
            full = raw.nums("cellHeight");
        }
        if full.len() != data.len() {
            full = vec![36.0; data.len()];
        }
        for (i, h) in heights.iter().enumerate() {
            if let Some(x) = full.get_mut(off + i) {
                *x = *h as f64;
            }
        }
        let (f, c) = {
            let st = self.st.borrow();
            let f = st.eff_fonts(&pi.strs("fontPath"));
            let c = st.eff_chances(&f, &pi.nums("fontChance"));
            (f, c)
        };
        let align = pi.s("contentAlign");
        let req = json!({
            "id": s.id, "name": if s.name.is_empty() { "表格".into() } else { s.name.clone() },
            "xMm": s.x, "yMm": s.y, "rotationDeg": s.rot, "colWidthsPx": js(&widths), "rowHeightsPx": full, "allData": data,
            "merges": pick("allCellRange", "cellRange"), "outputBorder": raw.b("outputBorder"), "autoGp": false, "gpNum": 1,
            "pageLineNum": pln, "pageIndex": pidx, "fontSizeMm": pi.n("lineGap", 5.5).max(0.1), "spaceMm": pi.n("space", 1.0),
            "lineGapOffsetMm": pi.n("lineGapOffset", 1.0), "cellRotationDeg": pi.n("rotation", 0.0),
            "alignOffsetX": pi.n("alignOffsetX", 0.0), "alignOffsetXMax": pi.n("alignOffsetXMax", 0.0),
            "alignOffsetY": pi.n("alignOffsetY", 0.0), "alignOffsetYMax": pi.n("alignOffsetYMax", 0.0),
            "contentAlign": if align.is_empty() { "Center".into() } else { align }, "fonts": f, "chances": c,
            "redOnly": raw.get("redOnly").filter(|v| v.is_boolean()), "formatAll": false,
        });
        let mark = self.tab_mark();
        spawn(async move {
            let r = match from(req) {
                Ok(q) => call(move |s| bh_desk::excel_upsert_sheet(s, q)).await,
                Err(e) => Err(e),
            };
            match r {
                Ok(snap) => {
                    app().apply_snap_if(snap, mark);
                }
                Err(e) => {
                    app().toast(&e);
                    refresh(false).await;
                }
            }
        });
    }

    // ==================== 页签与快照 ====================

    pub fn show_mode(&self) {
        let m = self.st.borrow().mode as usize;
        let (_, t, d, _) = MODES[m];
        self.ui.set_mode(m as i32);
        self.ui.set_pill_y(RAIL_Y[m]);
        self.ui.set_side_title(t.into());
        self.ui.set_side_desc(d.into());
    }

    fn mark_rotation(&self, angle: f32) {
        let a = angle.round() as i32 % 360;
        self.ui.set_vb_rot90(a == 90 || a == 270);
        self.ui.set_vb_rot180(a == 180 || a == 270);
    }

    /// 当前页签序号，后台调用发出前记下，回来交给 [`apply_snap_if`](Self::apply_snap_if)。
    pub fn tab_mark(&self) -> u64 {
        self.tab_seq.get()
    }

    /// 页签变了：还在路上的旧页签结果（带快照的回调、重算）都作废。
    fn tab_changed(&self) {
        self.tab_seq.set(self.tab_seq.get() + 1);
        self.seq.set(self.seq.get() + 1);
    }

    /// 只记下快照里的撤销状态、纸张和版本号，不动画布。版本号要记：不然心跳看到版本对不上，
    /// 会照后端的活动页签（刚算过画布，是画布页）把界面拽过去。
    fn snap_meta(&self, snap: &ExcelCanvasSnapshot) {
        let core = canvas_print(snap);
        let mut st = self.st.borrow_mut();
        st.rev = snap.revision;
        st.canvas_core = core;
        st.canvas_print = with_alpha(core, snap.bg_image.is_some(), snap.bg_alpha);
        st.snap = Some(SnapMeta {
            width_cm: snap.width_cm,
            height_cm: snap.height_cm,
            landscape: snap.landscape,
            angle: snap.angle_deg,
            has_bg: snap.bg_image.is_some(),
            can_undo: snap.can_undo,
            can_redo: snap.can_redo,
            count: snap.elements.len(),
        });
    }

    /// 后台算出来的是别的页签（画布、文字页），界面已经不在那一页：把当前页签重算一遍。
    /// 书写用的是后端最后算的那份刀路，不重算的话点「开始书写」会写成画布 / 文字页的内容。
    /// 一轮里来好几个只算一次。
    fn resync_tab(self: &Rc<Self>) {
        if self.resync.replace(true) {
            return;
        }
        let a = self.clone();
        slint::Timer::single_shot(Duration::ZERO, move || {
            a.resync.set(false);
            spawn(refresh(false));
        });
    }

    /// 画布改动的结果回来了：发出后没切过页签（或者现在就在画布页）才套到画布上，否则只记撤销状态和版本号、
    /// 当前页签重算一遍。返回套上了没有。
    pub fn apply_snap_if(self: &Rc<Self>, snap: ExcelCanvasSnapshot, mark: u64) -> bool {
        if mark == self.tab_seq.get() || self.st.borrow().mode == 2 {
            self.apply_snap(snap);
            return true;
        }
        self.snap_meta(&snap);
        self.resync_tab();
        false
    }

    /// 套用画布快照并切到画布页（打开模板、恢复备份、在别的页签从弹窗往画布里放东西都是要切过去的）。
    /// 后台回来的结果要先对页签，用 [`apply_snap_if`](Self::apply_snap_if)。
    pub fn apply_snap(self: &Rc<Self>, snap: ExcelCanvasSnapshot) {
        if self.st.borrow().mode != 2 {
            // 从别的页签切过来：那一页还在算的结果回来别画到画布上
            self.pick_mode(false, false);
            self.tab_changed();
        }
        self.snap_meta(&snap);
        {
            let mut st = self.st.borrow_mut();
            st.mode = 2;
            st.ext_name.clear();
            st.snap_seq += 1;
        }
        let cut: Vec<u64> = snap.elements.iter().filter(|e| e.truncated).map(|e| elem_print(&e.raw)).collect();
        let fresh = {
            let mut st = self.st.borrow_mut();
            let fresh = cut.iter().any(|i| !st.truncated.contains(i));
            st.truncated = cut;
            fresh
        };
        if fresh {
            self.toast("文字框太小，后面的字没排进去（也不会写出来），请把框拉大一点");
        }
        self.show_mode();
        self.ui.set_ext_name("".into());
        self.mark_rotation(snap.angle_deg);
        let stats = snap.stats.clone();
        self.on_stage(|s| s.set_snapshot(snap));
        self.sync_pick();
        self.apply_stats(&stats, 1);
        self.touch();
    }

    pub fn apply_stats(&self, s: &PathStats, pages: usize) {
        let mut st = self.st.borrow_mut();
        st.est = s.est_seconds;
        st.pages = pages.max(1);
        st.page = st.page.min(st.pages - 1);
        let d = self.ui.global::<D>();
        d.set_st_paths(slint::format!("{} / {}", s.path_count, s.point_count));
        d.set_st_len(slint::format!("{:.1} mm", s.draw_length_mm));
        let b = s.bbox_mm;
        let (mut x, mut y) = (b[0].abs().max(b[2].abs()), b[1].abs().max(b[3].abs()));
        if st.profile.get("axes").is_some_and(|a| a.b("revxy")) {
            std::mem::swap(&mut x, &mut y);
        }
        d.set_st_bbox(slint::format!("{x:.1} × {y:.1} mm"));
        d.set_eta(slint::format!("预计用时 {}", fmt_sec(s.est_seconds)));
        d.set_ext(!st.ext_name.is_empty());
        self.ui.set_pages(st.pages as i32);
        self.ui.set_page(st.page as i32 + 1);
        // 只写现在看着的这一页：有好几页时按钮上写明是第几页
        d.set_write_page(if st.pages > 1 { st.page as i32 + 1 } else { 0 });
    }

    // ==================== 选区书写 ====================

    /// 进入或退出选区书写。
    pub fn pick_mode(self: &Rc<Self>, on: bool, carry: bool) {
        if self.stage.borrow().pick.is_some() == on {
            return;
        }
        self.st.borrow_mut().picks.clear();
        self.ui.set_pick_on(on);
        self.ui.global::<D>().set_pick_on(on);
        self.ui.set_pick_info("".into());
        if !on {
            spawn(async {
                ok(call(bh_desk::clear_picks).await);
            });
        }
        self.on_stage(|s| {
            s.sim_stop();
            s.set_pick_mode(on, carry);
        });
    }

    pub fn pick_clear(self: &Rc<Self>) {
        self.st.borrow_mut().picks.clear();
        spawn(async {
            ok(call(bh_desk::clear_picks).await);
        });
        self.on_stage(|s| s.load_pick(Vec::new(), Vec::new()));
        self.ui.set_pick_info("".into());
    }

    /// 画布上的框变了：记下来，再问后端选中了哪些笔画。
    fn pick_changed(self: &Rc<Self>) {
        let p = {
            let s = self.stage.borrow();
            let Some(p) = &s.pick else { return };
            bh_desk::Pick { rects: p.rects.clone(), els: p.els.clone() }
        };
        let page = self.st.borrow().page;
        {
            let mut st = self.st.borrow_mut();
            if p.is_empty() { st.picks.remove(&page) } else { st.picks.insert(page, p.clone()) };
        }
        self.pick_query(page, p);
    }

    /// 内容重排或翻页之后，把这一页记着的选区重新套上。
    fn sync_pick(self: &Rc<Self>) {
        if self.stage.borrow().pick.is_none() {
            return;
        }
        let (page, mut p) = {
            let st = self.st.borrow();
            (st.page, st.picks.get(&st.page).cloned().unwrap_or_default())
        };
        // 增删过元素后编号对不上，画布那边已经清掉了
        if self.st.borrow().mode == 2 {
            p.els = self.stage.borrow().pick.as_ref().map(|x| x.els.clone()).unwrap_or_default();
        }
        self.on_stage(|s| s.load_pick(p.rects.clone(), p.els.clone()));
        self.pick_query(page, p);
    }

    fn pick_query(self: &Rc<Self>, page: usize, p: bh_desk::Pick) {
        spawn(async move {
            let empty = p.is_empty();
            let Some(v) = ok(call(move |s| bh_desk::set_pick(s, page, p)).await) else { return };
            let a = app();
            if a.st.borrow().page != page {
                return;
            }
            let pages = a.st.borrow().picks.len();
            let more = if pages > 1 { format!("，共 {pages} 页有选区") } else { String::new() };
            a.ui.set_pick_info(if empty { "".into() } else { slint::format!("已选 {} 笔，约 {}{more}", v.strokes, fmt_sec(v.est_seconds)) });
            a.on_stage(|s| s.set_pick_view(v.polylines_mm, v.strokes));
        });
    }

    fn hints(&self, m: i32) {
        self.ui.set_st_hints(
            match m {
                2 => "单击选中（Shift 加选 / 框选） / 双击编辑 / 表格：再点一下选格子、双击改字、直接拖线 / 磁吸对齐(按住 Alt 关闭) / 方向键微调 / Ctrl+滚轮缩放 / P 走刀模拟",
                1 => "单击定位光标 / 拖拽框选修改局部字体字号 / 直接键入中英文 / 右键复制粘贴 / Ctrl+滚轮缩放",
                3 => "右侧方格稿纸预览 / 画布右键逐行设置对齐与缩进 / 点「刷新」重新随机手写笔迹 / Ctrl+滚轮缩放 / P 走刀模拟",
                0 => "左侧配置信纸边距与多字体混排 / 点「刷新」重新随机手写笔迹 / Ctrl+滚轮缩放 / P 走刀模拟",
                4..=9 => "支持 PNG/JPG/BMP/GIF/WebP/PDF / 调节阈值与密度实时生成刀路 / 底栏可旋转 90°/180° / Ctrl+滚轮缩放 / P 走刀模拟",
                _ => "打开 SVG 或 CAD DXF 矢量图纸 / 调节曲线简化、缩放与文本编码 / Ctrl+滚轮缩放 / P 走刀模拟",
            }
            .into(),
        );
    }

    fn set_preview(self: &Rc<Self>, m: i32, resp: MultiPagePreviewResp, page: usize) {
        let (stats, n) = (resp.stats.clone(), resp.page_count);
        self.on_stage(|s| s.set_preview(m, resp, page));
        self.apply_stats(&stats, n);
        self.sync_pick();
    }

    fn apply_word(self: &Rc<Self>, r: ext::WordCanvasResp) {
        // 文字页动作回来时已经切到别的页签：只记下文字页的状态（回来时接着用），不往画布上画，
        // 页码也是别的页签的，不能改；后端刚算的是文字页，把当前页签重算一遍
        let here = self.st.borrow().mode == 1;
        {
            let mut st = self.st.borrow_mut();
            st.word = WordUi {
                init: true,
                cursor: r.cursor,
                start: r.sel_start,
                end: r.sel_end,
                total: r.page_geom.as_ref().map_or(0, |g| g.total_chars),
                has_geom: r.page_geom.is_some(),
                style: js(&r.selection_style),
                text: r.plain_text.clone(),
            };
            if here {
                st.page = r.active_page;
            }
            st.wordp.put("text", r.plain_text.as_str());
            st.indent = None;
            if let Some(g) = &r.page_geom {
                let r2 = |x: f32| num((x as f64 * 100.0).round() / 100.0);
                st.wordp.merge(json!({
                    "pageWidthMm": r2(g.page_w_mm), "pageHeightMm": r2(g.page_h_mm), "leftGapMm": r2(g.left_gap_mm),
                    "rightGapMm": r2(g.right_gap_mm), "topGapMm": r2(g.top_gap_mm), "bottomGapMm": r2(g.bottom_gap_mm),
                    "lineNum": g.line_num.max(1),
                }));
            }
        }
        if !here {
            self.resync_tab();
            return;
        }
        let focused = self.stage.borrow().word.focused;
        let (stats, n) = (r.preview.stats.clone(), r.preview.page_count);
        self.on_stage(|s| {
            // 只挪了光标：画面照旧
            if !(r.same && s.mode == 1 && s.active_page == r.active_page && !s.pages.is_empty()) {
                s.set_preview(1, r.preview, r.active_page);
            }
            s.word.geom = r.page_geom;
            s.set_word_selection(r.cursor, r.sel_start, r.sel_end, focused);
        });
        self.apply_stats(&stats, n);
        self.touch();
    }

    pub async fn goto_mode(self: Rc<Self>, m: i32) {
        if self.st.borrow().mode == m {
            if !self.ui.get_left_open() {
                self.toggle_panel(true, Some(true));
            }
            return;
        }
        flush_pending().await;
        self.pick_mode(false, false);
        self.tab_changed();
        {
            let mut st = self.st.borrow_mut();
            st.mode = m;
            st.page = 0;
        }
        self.show_mode();
        self.ui.set_side_pos(0.0);
        self.touch();
        refresh(false).await;
    }

    pub fn toggle_panel(&self, left: bool, open: Option<bool>) {
        if left {
            let v = open.unwrap_or(!self.ui.get_left_open());
            self.ui.set_left_open(v);
        } else {
            let v = open.unwrap_or(!self.ui.get_right_open());
            self.ui.set_right_open(v);
        }
        self.save_view();
    }

    // ==================== 外观 ====================

    fn view_path() -> Option<std::path::PathBuf> {
        let sh = crate::rt::shared();
        let inner = sh.inner.lock().ok()?;
        Some(inner.config_dir.as_ref()?.root.join("SlintView.json"))
    }

    fn save_view(&self) {
        let t = self.ui.global::<T>();
        let c = t.get_accent();
        let v = json!({
            "dark": t.get_dark(), "whitePaper": t.get_white_paper(),
            "accent": format!("#{:02x}{:02x}{:02x}", c.red(), c.green(), c.blue()),
            "leftCollapsed": !self.ui.get_left_open(), "rightCollapsed": !self.ui.get_right_open(),
        });
        // 后台正算着时状态锁拿不到，在界面线程等会卡住窗口
        spawn(async move {
            let _ = call(move |s| {
                let p = s.inner.lock().map_err(|_| "状态锁异常")?.config_dir.as_ref().map(|d| d.root.join("SlintView.json"));
                p.map_or(Ok(()), |p| std::fs::write(p, v.to_string()).map_err(|e| e.to_string()))
            })
            .await;
        });
    }

    fn load_view(&self) {
        let v: Value = Self::view_path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let t = self.ui.global::<T>();
        t.set_dark(v.b("dark"));
        t.set_white_paper(v.b("whitePaper"));
        if let Some(c) = parse_color(&v.s("accent")) {
            t.set_accent(c);
        }
        self.ui.set_left_open(!v.b("leftCollapsed"));
        self.ui.set_right_open(!v.b("rightCollapsed"));
    }

    pub fn set_accent(self: &Rc<Self>, name: &str) {
        if let Some(c) = ACCENTS.iter().find(|a| a.0 == name).and_then(|a| parse_color(a.1)) {
            self.ui.global::<T>().set_accent(c);
            self.theme_changed();
        }
    }

    pub fn toggle_white_paper(self: &Rc<Self>) {
        let t = self.ui.global::<T>();
        t.set_white_paper(!t.get_white_paper());
        self.theme_changed();
    }

    fn theme_changed(self: &Rc<Self>) {
        self.save_view();
        self.paint();
        crate::menu::build(self);
    }

    /// 新颜色画出来以后，再恢复底色的渐变。
    fn moving_again(self: &Rc<Self>) {
        let a = self.clone();
        slint::Timer::single_shot(Duration::from_millis(120), move || {
            if !a.ui.get_wiping() {
                a.ui.global::<T>().set_still(false);
            }
        });
    }

    /// 换深浅主题；给了坐标就从那里圆形扩开（先按新主题拍一张，再让圆越来越大盖住旧画面）。
    pub fn set_theme(self: &Rc<Self>, dark: bool, at: Option<(f32, f32)>) {
        let t = self.ui.global::<T>();
        if t.get_dark() == dark || self.ui.get_wiping() {
            return;
        }
        t.set_still(true);
        t.set_dark(dark);
        self.paint();
        let shot = at.and_then(|p| Some((p, self.ui.window().take_snapshot().ok()?)));
        if let Some(((x, y), buf)) = shot {
            t.set_dark(!dark);
            self.paint();
            let ui = &self.ui;
            ui.set_shot(slint::Image::from_rgba8(buf));
            ui.set_wipe_x(x);
            ui.set_wipe_y(y);
            ui.set_wiping(true);
            let a = self.clone();
            slint::Timer::single_shot(Duration::from_millis(440), move || {
                a.ui.global::<T>().set_dark(dark);
                a.theme_changed();
                a.ui.set_wiping(false);
                a.ui.set_shot(slint::Image::default());
                a.moving_again();
            });
        } else {
            self.theme_changed();
            self.moving_again();
        }
    }

    // ==================== 参数存档 ====================

    /// 420ms 内多次改动只存最后一次。
    pub fn save_tab(self: &Rc<Self>, tab: &str, data: Value) {
        let n = {
            let mut m = self.tab_save.borrow_mut();
            let n = m.entry(tab.into()).or_insert(0);
            *n += 1;
            *n
        };
        self.tab_pending.borrow_mut().insert(tab.into(), data);
        let (a, tab) = (self.clone(), tab.to_string());
        slint::Timer::single_shot(Duration::from_millis(420), move || {
            if a.tab_save.borrow().get(&tab) != Some(&n) {
                return;
            }
            // 退出前已经被 `flush_tabs` 写掉的就没了
            let Some(data) = a.tab_pending.borrow_mut().remove(&tab) else { return };
            spawn(async move {
                let _ = call(move |s| ext::save_tab_state(s, tab, data)).await;
            });
        });
    }

    /// 把还在防抖里的页签参数立刻写掉（退出前用），等写完再返回。
    pub async fn flush_tabs(&self) {
        let all: Vec<(String, Value)> = self.tab_pending.borrow_mut().drain().collect();
        for (tab, data) in all {
            let _ = call(move |s| ext::save_tab_state(s, tab, data)).await;
        }
    }

    /// 正在书写：在往机器发内容、书写队列在跑、或者等着换纸。这时不能断开、换机型、导入设置，退出要先停笔。
    pub fn writing_busy(&self) -> bool {
        let tel = self.st.borrow().tel.as_ref().is_some_and(|t| t.is_streaming || t.queue_running || t.waiting_paper_change);
        // 遥测 300ms 才来一次，刚点开始书写的那一下还没反映出来：再问一下后端
        tel || bh_desk::is_writing(&crate::rt::shared())
    }

    /// 写字机正在自己从 SD 卡打印。
    pub fn sd_printing(&self) -> bool {
        self.st.borrow().tel.as_ref().is_some_and(|t| t.sd_printing)
    }

    /// 画布上有东西、又有没存成模板的改动。
    /// 笔记（0）、文字（1）、方格（3）页里有没有用户自己的字：开头的示例、刚存过的 .word 不算。
    pub fn own_text(&self, m: usize) -> bool {
        let st = self.st.borrow();
        let (t, sample) = match m {
            0 => (st.note.s("text"), SAMPLES[0]),
            3 => (st.gridp.s("text"), SAMPLES[2]),
            1 if !st.word.text.is_empty() => (st.word.text.clone(), SAMPLES[1]),
            1 => (st.wordp.s("text"), SAMPLES[1]),
            _ => return false,
        };
        let t = t.trim();
        !t.is_empty() && t != sample && (m != 1 || st.word_rev != st.word_saved)
    }

    /// 第 `rev` 次改动时的文档已经和文件 `path` 一致（刚存成 .word、刚打开）。存的时候又改了的，仍算没存。
    pub fn word_kept(&self, path: &str, rev: u64) {
        let mut st = self.st.borrow_mut();
        st.word_path = path.into();
        st.word_saved = rev;
    }

    /// 笔记、文字、方格页里自己写的字写一份自动备份；写了返回时刻。没有改动时后端比一下内容就返回，不写盘。
    pub async fn backup_text(&self) -> Option<String> {
        let own = [0, 1, 3].map(|m| self.own_text(m));
        let p = {
            let st = self.st.borrow();
            let pick = |p: &Value| {
                let v: serde_json::Map<String, Value> =
                    TEXT_KEYS.iter().filter_map(|k| Some((k.to_string(), p.get(*k)?.clone()))).collect();
                Value::Object(v)
            };
            bh_desk::textsave::TextPages {
                note: own[0].then(|| pick(&st.note)),
                word: own[1].then(|| if st.word.init { None } else { from(st.req(&st.wordp, false)).ok() }),
                grid: own[2].then(|| pick(&st.gridp)),
            }
        };
        match call(move |s| bh_desk::textsave::text_autosave_tick(s, p)).await {
            Ok(t) => t,
            Err(e) => {
                // 每 30 秒一次，同一个原因只记一回
                if *self.backup_err.borrow() != e {
                    bh_desk::errlog::log("自动备份", &e);
                    *self.backup_err.borrow_mut() = e;
                }
                None
            }
        }
    }

    pub fn unsaved_canvas(&self) -> bool {
        let st = self.st.borrow();
        let work = st.snap.as_ref().is_some_and(|s| s.count > 0 || s.has_bg);
        work && st.canvas_print != st.tpl_print
    }

    /// 退出前：自上次备份后画布改过就马上写一份自动备份（下次启动能恢复），再把待写的页签参数写掉。都等写完。
    ///
    /// 走顺序线程：刚拖完元素就点 ×，那次改动排在前面，备份里才有它。顺序线程上要是压着很久的活
    /// （识别、训练），最多等 8 秒，不能让程序关不掉。
    pub async fn save_before_exit(self: &Rc<Self>) {
        let changed = {
            let st = self.st.borrow();
            st.rev != st.saved_rev
        };
        let open: Vec<_> = self.dlgs.borrow().iter().map(|l| l.d.clone()).collect();
        open.into_iter().for_each(|d| d.leaving());
        let a = self.clone();
        let work = async move {
            // 先来先做：这一句回来，上面窗口里要存的就都写完了
            let _ = call(|_| Ok(())).await;
            if changed {
                if let Err(e) = call(bh_desk::excel_autosave_tick).await {
                    bh_desk::errlog::log("退出", &format!("退出前自动备份失败：{e}"));
                }
            }
            a.backup_text().await;
            a.flush_tabs().await;
        };
        if !within(8000, work).await {
            bh_desk::errlog::log("退出", "后台还有没做完的活，退出前的自动备份没等到");
        }
    }

    /// 图像和矢量页签参数存档：波浪 / 描边 / 实心线按原实现的文件名与键名写，Rust 独有参数另存，保证原实现也能读。
    pub fn save_opts(self: &Rc<Self>, mode: i32) {
        let st = self.st.borrow();
        let o = st.opts[mode as usize - 4].clone();
        let g = |k: &str| o.get(k).cloned().unwrap_or_default();
        match mode {
            4 => self.save_tab(
                "squiggle",
                json!({"sliderYmult":g("sliderYmult"),"sliderXStep":g("sliderXstep"),"sliderSmooth":g("sliderSmooth"),
                    "sliderMaxBrightness":g("sliderMaxBrightness"),"sliderMinBrightness":g("sliderMinBrightness"),"spinnerLinesPreMM":g("linesPerMm")}),
            ),
            5 => self.save_tab("thinning", o.clone()),
            6 => {
                self.save_tab("edge", json!({"sliderThreshold":g("sliderThreshold"),"sliderNoise":g("sliderNoise")}));
                self.save_tab("edgeExtra", json!({"thinFirst":g("thinFirst"),"simplifySlider":g("simplifySlider")}));
            }
            7 => self.save_tab(
                "line",
                json!({"scaleThreshold":g("scaleThreshold"),"radioBtnHori":!o.b("vertical"),"radioBtnVer":o.b("vertical"),"sliderToolsize":g("sliderToolsize")}),
            ),
            8 => self.save_tab("dot", o.clone()),
            9 => self.save_tab("sketch", o.clone()),
            10 => self.save_tab(
                "svg",
                json!({"sliderSimplify":g("simplifySlider"),"comboBoxEncoder":g("encoding"),"simplifySlider":g("simplifySlider"),"scale":g("scale"),"encoding":g("encoding")}),
            ),
            _ => self.save_tab("dxf", o.clone()),
        }
        if mode <= 9 {
            self.save_tab("imageCommon", json!({"imgScale": num(st.img_scale)}));
        }
    }

    /// 后台改了设置里的某几项（摄像头标定、造字……）：先抄进界面这份配置再存盘，
    /// 不然下次从界面存设置时会被旧的盖掉。
    pub fn keep_extra(&self, keys: &'static [&'static str]) {
        spawn(async move {
            let vals = call(move |s| {
                let i = s.inner.lock().map_err(|_| "状态锁异常")?;
                Ok(keys.iter().map(|k| (*k, i.profile.settings.extra.get(*k).cloned())).collect::<Vec<_>>())
            })
            .await;
            let a = app();
            if let Ok(vals) = vals {
                if let Some(s) = a.st.borrow_mut().profile.get_mut("settings") {
                    for (k, v) in vals {
                        if let Some(v) = v {
                            s.put(k, v);
                        }
                    }
                }
            }
            a.save_keys("settings", keys);
        });
    }

    /// 界面这份配置（`st.profile`）里 `section` 小节的这几个键改过了：内存里整份换上，
    /// 磁盘上只把这几个键并进文件里原有的那份再写回。
    ///
    /// 不能把整个小节写盘：「仅本次会话生效」改过的别的项也在这个小节里，顺手一写就变成永久的了。
    pub fn save_keys(&self, section: &'static str, keys: &[&str]) {
        let (p, vals) = {
            let st = self.st.borrow();
            let sec = st.profile.get(section).cloned().unwrap_or_default();
            let vals: Vec<(String, Value)> = keys.iter().filter_map(|k| Some((k.to_string(), sec.get(*k)?.clone()))).collect();
            (st.profile.clone(), vals)
        };
        spawn(async move {
            // 存不上要说一声：不然看着改了，重开程序又变回去
            let r = match from(p) {
                Ok(p) => call(move |s| save_section_keys(s, p, section, vals)).await,
                Err(e) => Err(e.to_string()),
            };
            if let Err(e) = r {
                app().toast(&format!("设置没存上：{e}"));
            }
        });
    }

    /// 打字后 240ms 没再动就重排。
    pub fn text_changed(self: &Rc<Self>) {
        self.text_dirty.set(true);
        let n = self.text_seq.get() + 1;
        self.text_seq.set(n);
        let a = self.clone();
        slint::Timer::single_shot(Duration::from_millis(240), move || {
            if a.text_seq.get() == n {
                spawn(flush_pending());
            }
        });
    }

    // ==================== 机型与设备栏 ====================

    pub fn status_info(&self) {
        let st = self.st.borrow();
        self.ui.set_st_info(slint::format!("字体库 {} 款 机型 {}", st.fonts.len(), st.machine_name("默认")));
        self.ui.global::<D>().set_machine(st.machine_name("写字机").into());
        drop(st);
        crate::tempo::sync();
    }

    pub fn sync_ports(&self) {
        let st = self.st.borrow();
        let d = self.ui.global::<D>();
        d.set_ports(model(&st.ports));
        let want = st.profile.get("controller").map(|c| c.s("port")).unwrap_or_default();
        // 上次的端口不在就停在模拟端口，点「连接」时会先说一声
        let i = st.ports.iter().position(|p| *p == want.trim()).unwrap_or(0);
        d.set_port_index(i as i32);
    }

    pub fn sync_bauds(&self) {
        let mut st = self.st.borrow_mut();
        let b = st.profile.get("controller").map(|c| c.s("baud")).unwrap_or_default().trim().to_string();
        if !b.is_empty() && !st.bauds.contains(&b) {
            st.bauds.push(b.clone());
        }
        let mut v: Vec<String> = st.bauds.iter().map(|x| format!("{x} bps")).collect();
        v.push("自定义…".into());
        let d = self.ui.global::<D>();
        d.set_bauds(model(&v));
        d.set_baud_index(st.bauds.iter().position(|x| *x == b).unwrap_or(0) as i32);
    }

    /// 机器配置变了：波特率、端口、步距、机型相关的显隐都跟着变。
    pub fn sync_controller(self: &Rc<Self>) {
        self.sync_ports();
        self.sync_bauds();
        {
            let mut st = self.st.borrow_mut();
            let j = st.profile.get("controller").map_or(0.0, |c| c.n("jogDist", 0.0));
            let z = st.profile.get("advanced").map_or(0.0, |c| c.n("zJogStepp", 0.0));
            if j > 0.0 {
                st.jog = j;
            }
            if z > 0.0 {
                st.zjog = z;
            }
            let d = self.ui.global::<D>();
            d.set_jog_step(show(st.jog).into());
            d.set_z_step(show(st.zjog).into());
            let k = st.kind();
            let macros = ["macro1", "macro2", "macro3"].map(|m| {
                let c = st.profile.get("advanced").map(|a| a.s(m)).unwrap_or_default();
                match c.trim() {
                    "" => "还没设置，到「设置 → 起止 G-code 与快捷宏」里填".to_string(),
                    c => format!("会发送：{}", c.replace(['\r', '\n'], " ")),
                }
            });
            d.set_macros(model(&macros));
            d.set_hide_jog(k == "K_AT");
            d.set_hide_ebb(k == "Ebb");
            let axes = st.profile.get("axes").cloned().unwrap_or_default();
            let mut s = self.stage.borrow_mut();
            s.origin_drag = k != "Ebb"; // EBB 机型不能拖坐标原点
            s.axes = from(axes).ok();
            s.dirty = true;
        }
        crate::menu::build(self);
        self.status_info();
        self.kick();
    }

    pub async fn apply_machine(self: Rc<Self>, machines: Vec<Value>, profile: Value) {
        {
            let mut st = self.st.borrow_mut();
            st.machines = machines;
            st.profile = profile;
        }
        self.sync_controller();
        self.pull_revision().await;
        refresh(false).await;
    }

    pub async fn pull_revision(self: &Rc<Self>) {
        if let Ok(h) = crate::rt::beat_call(bh_desk::get_telemetry).await {
            self.st.borrow_mut().rev = h.api_revision;
            // 遥测读一次就清掉「写完了」「报警」这些一次性的消息：读到了就得照常处理，不然就漏了
            self.apply_tel(h.telemetry);
        }
    }

    /// 字库增删后，把各处已选字体里没有了的去掉。
    pub fn fonts_reloaded(self: &Rc<Self>, next: Vec<String>) {
        {
            let mut guard = self.st.borrow_mut();
            let st = &mut *guard;
            st.fonts = next;
            let avail = st.fonts.clone();
            let prune = |v: &mut Value, fk: &str, ck: &str| {
                let f = v.strs(fk);
                if f.is_empty() {
                    return;
                }
                let c = v.nums(ck);
                let mut kept: Vec<(String, i64)> = f
                    .into_iter()
                    .enumerate()
                    .filter(|(_, n)| avail.contains(n))
                    .map(|(i, n)| (n, c.get(i).map_or(20, |x| (*x as i64).max(0))))
                    .collect();
                if kept.is_empty() {
                    kept.extend(avail.first().map(|n| (n.clone(), 20)));
                }
                let (f, c): (Vec<_>, Vec<_>) = kept.into_iter().unzip();
                v.put(fk, f);
                v.put(ck, c);
            };
            prune(&mut st.note, "fonts", "chances");
            prune(&mut st.wordp, "fonts", "chances");
            prune(&mut st.gridp, "fonts", "chances");
            if let Some(d) = st.profile.get_mut("fontsDialog") {
                prune(d, "fontsName", "chance");
            }
        }
        self.status_info();
        self.touch();
        spawn(refresh(false));
    }

    pub async fn load_catalog(self: Rc<Self>) {
        if let Ok(v) = call(bh_desk::list_font_catalog).await {
            self.st.borrow_mut().catalog = v;
            self.touch();
        }
    }

    // ==================== 遥测 ====================

    pub fn apply_tel(self: &Rc<Self>, tel: bh_desk::serial_mgr::TelemetrySnapshot) {
        let ui = &self.ui;
        let d = ui.global::<D>();
        ui.set_conn_online(tel.port_open);
        ui.set_conn_text(if tel.port_name.starts_with("MOCK") { "模拟演练（没连真机器）".into() } else { slint::format!("已连接 {}", tel.port_name) });
        d.set_online(tel.port_open);
        d.set_streaming(tel.is_streaming);
        d.set_paused(tel.is_paused);
        d.set_waiting_paper(tel.waiting_paper_change);
        d.set_sd_printing(tel.sd_printing);
        d.set_status(slint::format!("状态：{}", tel.status_text));
        ui.set_st_fw(match &tel.firmware_version {
            Some(v) if tel.port_open && !v.is_empty() => slint::format!("固件版本：{v}"),
            _ => "".into(),
        });
        let from_i = tel.logs.len().saturating_sub(100);
        let log = if tel.logs.is_empty() { "就绪。".into() } else { tel.logs[from_i..].join("\n") };
        if d.get_log() != log.as_str() {
            d.set_log(log.into());
        }
        d.set_pct(tel.progress_pct);
        d.set_resume(tel.resume.as_ref().map_or(Default::default(), |r| slint::format!("接着上次写（{}，已写 {}%）", r.label, r.pct)));
        d.set_queue_running(tel.queue_running);
        let mut fetch = None;
        let (mut paper, mut done, mut paper_gone) = (false, 0, false);
        {
            let mut st = self.st.borrow_mut();
            if tel.grbl_locked_bachin {
                st.locked_bachin = true;
            }
            if let Some(g) = st.profile.get_mut("grbl").filter(|g| g.is_object()) {
                if tel.grbl_locked_bachin {
                    g.put("type", "Servo_bachin");
                }
                if let Some(v) = tel.grbl_pen_up_pos {
                    g.put("penUpPos", v);
                }
                if let Some(v) = tel.grbl_pen_down_pos {
                    g.put("penDownPos", v);
                }
                if let Some(v) = tel.grbl_eco_servo {
                    g.put("ecoServo", v);
                }
            }
            if tel.is_streaming {
                d.set_elapsed(slint::format!("已用时 {}", fmt_sec(tel.elapsed_sec)));
                if tel.eta_total_sec > 0 {
                    d.set_eta(slint::format!("预计总时 {}", fmt_sec(tel.eta_total_sec)));
                }
                let cur = self.stage.borrow().live_run_id();
                if tel.stream_run_id != 0 && tel.stream_run_id != cur && st.trace_fetch != tel.stream_run_id {
                    st.trace_fetch = tel.stream_run_id;
                    fetch = Some((tel.stream_run_id, tel.acked_line));
                }
            } else {
                d.set_elapsed("已用时 00:00:00".into());
                d.set_eta(slint::format!("预计用时 {}", fmt_sec(st.est)));
            }
            if tel.waiting_paper_change && !st.paper_prompt {
                st.paper_prompt = true;
                paper = true;
            }
            // 不等换纸了（在设备栏点了终止、机器断开、本地接口继续了）：换纸窗口自己关掉
            if !tel.waiting_paper_change && st.paper_prompt {
                paper_gone = true;
            }
            if tel.just_completed && !tel.waiting_paper_change && !tel.queue_running {
                let alert = st.profile.get("settings").is_none_or(|s| s.get("alertFileComplete") != Some(&Value::Bool(false)));
                done = if st.auto_shutdown { 1 } else { alert as i32 * 2 };
            }
        }
        if tel.is_streaming {
            self.on_stage(|s| s.set_live_acked(tel.acked_line));
        } else if self.stage.borrow().live_run_id() != 0 {
            self.on_stage(|s| s.clear_live());
        }
        if let Some((run, acked)) = fetch {
            let a = self.clone();
            spawn(async move {
                if let Ok(t) = free(|s| ext::get_active_stream_trace(s, None)).await {
                    a.on_stage(|s| s.set_live(t.run_id, t.segs, acked));
                }
                let mut st = a.st.borrow_mut();
                if st.trace_fetch == run {
                    st.trace_fetch = 0;
                }
            });
        }
        let alert = tel.last_alert.clone().filter(|s| !s.is_empty());
        let stop = tel.alert_stop;
        let online = tel.port_open;
        let before = self.st.borrow_mut().tel.replace(tel).is_some_and(|t| t.port_open);
        if before != online {
            // 「设置」菜单里的「读写机器固件参数」跟着连接状态变灰、变亮
            self.touch();
        }
        self.render_queue();
        if paper {
            crate::device::paper_prompt();
        }
        if paper_gone {
            crate::device::paper_gone();
        }
        match done {
            1 => crate::device::shutdown_countdown(),
            2 => crate::device::write_complete(),
            _ => {}
        }
        if let Some(t) = alert {
            if stop {
                // 报警、重启、断线这些要人马上处理：几秒就消失的提示条会错过，藏在托盘时更看不见
                crate::bring_back();
                spawn(async move { dlg::alert(&t).await });
            } else {
                self.toast(&t);
            }
        }
    }

    pub fn paper_prompt_closed(&self) {
        self.st.borrow_mut().paper_prompt = false;
    }

    pub fn render_queue(&self) {
        let mut st = self.st.borrow_mut();
        let Some(tel) = &st.tel else { return };
        let ids: BTreeSet<u64> = tel.queue.iter().map(|q| q.id).collect();
        let rows: Vec<QueueRow> = tel
            .queue
            .iter()
            .map(|q| {
                let s = js(&q.status);
                let (n, t) = match s.as_str().unwrap_or("wait") {
                    "drawing" => (1, "书写中"),
                    "finished" => (2, "已完成"),
                    _ => (0, "待写"),
                };
                QueueRow {
                    id: slint::format!("{}", q.id),
                    label: (&q.label).into(),
                    tip: q.file.as_ref().unwrap_or(&q.label).into(),
                    copies: slint::format!("{}/{}份", q.num, q.total_num),
                    status: t.into(),
                    state: n,
                    checked: st.q_checked.contains(&q.id),
                }
            })
            .collect();
        st.q_checked.retain(|i| ids.contains(i));
        let d = self.ui.global::<D>();
        let cur = d.get_queue();
        if cur.row_count() != rows.len() {
            d.set_queue(ModelRc::new(VecModel::from(rows)));
        } else {
            for (i, r) in rows.into_iter().enumerate() {
                if cur.row_data(i).as_ref() != Some(&r) {
                    cur.set_row_data(i, r);
                }
            }
        }
    }

    // ==================== 启动 ====================

    /// 读入启动数据或导入的设置包。
    pub fn apply_init(self: &Rc<Self>, b: bh_desk::InitStateResp) {
        let b = js(&b);
        let mut st = self.st.borrow_mut();
        st.fonts = b.strs("fonts");
        st.derived = b.strs("derivedChars");
        st.machines = b.list("machines");
        st.profile = b.get("profile").cloned().unwrap_or_default();
        st.word_papers = b.list("wordPapers");
        st.ebb_max = (b.i("ebbMaxPenValue", 32767) as i32, b.i("ebbMaxPenSpeed", 3000) as i32);
        st.word_paper = st.word_papers.first().map(|p| p.s("name")).unwrap_or_default();
        st.ports = b.strs("ports");
        st.api_port = b.i("apiPort", 8899) as u16;
        let f = st.eff_fonts(&[]);
        let c = st.eff_chances(&f, &[]);
        let fc = json!({"fonts": f, "chances": c});
        st.note.merge(fc.clone());
        st.wordp.merge(fc.clone());
        st.gridp.merge(fc);
        if let Some(w) = st.profile.get("wordFormat").filter(|w| w.is_object()).cloned() {
            let al = w.s("firstLineAlign");
            let v = json!({"autoGp": w.get("autoGp") != Some(&Value::Bool(false)), "gpNum": w.i("gpNum", 1),
                "firstLineAlign": if al.is_empty() { "LEFT".into() } else { al }});
            st.note.merge(v.clone());
            st.gridp.merge(v);
        }
        if let Some(p) = st.word_papers.first().cloned() {
            crate::side::apply_word_paper(&mut st.wordp, &p, false);
        }
        // 参数先按下拉框第一个模板填，再用页签存档覆盖
        if let Some(t) = st.profile.list("noteTemplates").first() {
            st.note_tpl = t.s("name");
            crate::side::apply_note_tpl(&mut st.note, t);
        }
        if let Some(t) = st.profile.list("gridTemplates").first() {
            st.grid_tpl = t.s("a");
            crate::side::apply_grid_tpl(&mut st.gridp, t);
        }
        load_tab_states(&mut st, b.get("tabStates").unwrap_or(&Value::Null));
        let dpi = (96.0 * self.ui.window().scale_factor()).round().max(72.0) as i64;
        if let Some(s) = st.profile.get_mut("settings") {
            if s.b("useSysDpi") && s.i("dpi", 0) != dpi {
                s.put("dpi", dpi);
                if let Ok(p) = from(st.profile.clone()) {
                    spawn(async move {
                        let _ = call(move |s| bh_desk::save_profile_config(s, p, false, None)).await;
                    });
                }
            }
        }
        drop(st);
        let d = self.ui.global::<D>();
        let (p, bound) = (b.i("apiPort", 8899), b.b("apiBound"));
        d.set_api(if bound { slint::format!("API :{p}") } else { slint::format!("API :{p} 占用") });
        self.sync_controller();
        self.touch();
    }

    pub async fn start(self: Rc<Self>) {
        // 记下主窗口句柄：后端弹的选文件框挂在它上面，开着时主窗口点不动
        self.ui.window().with_winit_window(|w| {
            use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(RawWindowHandle::Win32(h)) = w.window_handle().map(|h| h.as_raw()) {
                bh_desk::set_dialog_parent(h.hwnd.get());
                HWND.set(h.hwnd.get());
                crate::resize::install(h.hwnd.get());
            }
        });
        // 从资源管理器把文件拖进窗口：一次拖几个时系统一个个报，攒一下再一起处理
        self.ui.window().on_winit_window_event(|_, ev| {
            use slint::winit_030::{winit::event::WindowEvent, EventResult};
            match ev {
                WindowEvent::Resized(_) => crate::resize::told(),
                WindowEvent::Focused(false) => {
                    app().on_stage(|s| s.blur());
                    // 弹窗里的画板也一样：松手收不到了，拖到一半的到此为止
                    let _ = slint::invoke_from_event_loop(|| {
                        if let Some(d) = dlg::top() {
                            d.blur();
                        }
                    });
                }
                _ => {}
            }
            let WindowEvent::DroppedFile(p) = ev else { return EventResult::Propagate };
            let first = DROPPED.with(|d| {
                let mut d = d.borrow_mut();
                d.push(p.display().to_string());
                d.len() == 1
            });
            if first {
                slint::Timer::single_shot(std::time::Duration::from_millis(60), || {
                    let files = DROPPED.take();
                    // 弹窗开着时在底下换掉画布的话，弹窗再保存就写到新画布的别的元素上了
                    if dlg::top().is_some() {
                        return app().toast("先关掉当前窗口，再把文件拖进来");
                    }
                    spawn(open_files(files));
                });
            }
            EventResult::PreventDefault
        });
        self.load_view();
        self.ui.set_rail(ModelRc::new(VecModel::from(
            MODES
                .iter()
                .enumerate()
                .map(|(i, m)| RailItem { id: i as i32, short: m.0.into(), tip: slint::format!("{} — {}", m.1, m.2), icon: icon(m.3), y: RAIL_Y[i] })
                .collect::<Vec<_>>(),
        )));
        crate::menu::build(&self);
        let Some(init) = ok(call(bh_desk::get_init_state).await) else { return };
        let (tool, pick) = (init.startup_tool.clone(), init.startup_machine_pick);
        self.apply_init(init);
        spawn(self.clone().load_catalog());
        self.show_mode();
        refresh(false).await;
        self.on_stage(|s| s.fit_to_view(false));
        self.beats();
        if pick {
            let before = self.st.borrow().machine_name("");
            crate::machine::startup_pick().await;
            if self.st.borrow().machine_name("") != before {
                self.on_stage(|s| s.fit_to_view(false));
            }
        }
        let canvas = call(bh_desk::excel_check_autosave).await.ok().flatten();
        let text = call(bh_desk::textsave::text_check_autosave).await.ok().flatten();
        let restored = (canvas.is_some() || text.is_some()).then(|| crate::device::offer_restore(canvas, text));
        if let Ok(h) = crate::rt::beat_call(bh_desk::get_telemetry).await {
            let resume = h.telemetry.resume.clone();
            // 读一次就清掉的「写完了」「报警」也要照常处理
            self.apply_tel(h.telemetry);
            if let Some(r) = resume {
                self.toast(&format!("上次有一页没写完（{}，已写 {}%），点右下角「接着上次写」可以续写", r.label, r.pct));
            }
        }
        if let Some(t) = tool {
            sleep(160).await;
            crate::menu::font_convert(&t);
        }
        crate::machine::warn_config().await;
        let files = STARTUP_FILES.take();
        if !files.is_empty() {
            // 恢复提示答完、恢复好了再打开双击的文件：先打开的话，恢复的内容会顶着那份文件的名字，一按 Ctrl+S 就把它盖掉
            if let Some(r) = restored {
                r.await;
            }
            open_files(files).await;
        }
    }

    /// 300ms 遥测，30 秒自动备份画布和三页正文。
    fn beats(self: &Rc<Self>) {
        let t = slint::Timer::default();
        let a = self.clone();
        t.start(slint::TimerMode::Repeated, Duration::from_millis(300), move || {
            if !a.busy.replace(true) {
                let a = a.clone();
                spawn(async move {
                    // 遥测走专用的常驻线程：不用每 300ms 新开一个系统线程，也不排在顺序线程的长任务后面
                    if let Ok(h) = crate::rt::beat_call(bh_desk::get_telemetry).await {
                        a.beat(h);
                    }
                    a.busy.set(false);
                });
            }
        });
        let t2 = slint::Timer::default();
        let a = self.clone();
        t2.start(slint::TimerMode::Repeated, Duration::from_secs(30), move || {
            let b = a.clone();
            spawn(async move {
                if let Some(t) = b.backup_text().await {
                    if matches!(b.st.borrow().mode, 0 | 1 | 3) {
                        b.ui.set_doc_sub(slint::format!("已自动备份 {t}"));
                    }
                }
            });
            let rev = a.st.borrow().rev;
            if rev == a.st.borrow().saved_rev {
                return;
            }
            let a = a.clone();
            spawn(async move {
                // 真写了才记成已保存：恢复提示还没答复、画布是空的时候后端不写（返回 None），
                // 记成已保存的话，这期间的改动要等下次再编辑才会备份
                if let Ok(Some(t)) = call(bh_desk::excel_autosave_tick).await {
                    a.st.borrow_mut().saved_rev = rev;
                    if a.st.borrow().mode == 2 {
                        a.ui.set_doc_sub(slint::format!("已自动备份 {t}"));
                    }
                }
            });
        });
        *self.beats.borrow_mut() = vec![t, t2];
    }

    /// 只改了底图浓淡：后端不回快照，「改没改」的记号在这里跟上。
    pub fn alpha_changed(&self, rev: u64, alpha: f32) {
        let mut st = self.st.borrow_mut();
        st.rev = rev;
        let bg = st.snap.as_ref().is_some_and(|s| s.has_bg);
        st.canvas_print = with_alpha(st.canvas_core, bg, alpha);
    }

    /// 存成模板了：既不用再备份，也没有没存的改动。
    pub fn mark_saved(&self) {
        let mut st = self.st.borrow_mut();
        st.saved_rev = st.rev;
        st.tpl_print = st.canvas_print;
    }

    /// 刚打开模板 / 新建空白：画布和文件一致，退出时不用提示没保存。
    pub fn mark_clean(&self) {
        let mut st = self.st.borrow_mut();
        st.tpl_print = st.canvas_print;
    }

    /// 心跳：套遥测，再看本地接口有没有开文件、改内容。
    ///
    /// 要重算、读图的部分另起任务不等它：等的话这期间 `busy` 一直为真，遥测就停了
    /// （顺序线程上有长任务时能停好几秒，进度条、报警、换纸提示都跟着卡住）。
    fn beat(self: &Rc<Self>, h: bh_desk::HeartbeatResp) {
        self.apply_tel(h.telemetry);
        if let Some(ev) = h.api_open_event {
            // 先记下版本号，免得后面几下心跳以为又改了、再重算一遍
            self.st.borrow_mut().rev = h.api_revision;
            spawn(self.clone().api_open(ev, h.api_revision));
        } else if h.api_revision != self.st.borrow().rev && !self.stage.borrow().is_dragging() {
            let m = api_tab_to_mode(h.api_active_tab);
            let switch = {
                let mut st = self.st.borrow_mut();
                st.rev = h.api_revision;
                let switch = st.mode != m;
                if switch {
                    st.mode = m;
                    st.page = 0;
                }
                switch
            };
            if switch {
                self.pick_mode(false, false);
                self.tab_changed();
            }
            self.show_mode();
            self.touch();
            spawn(refresh(false));
        }
    }

    /// 本地接口打开了文件：切到对应页签、载入。
    async fn api_open(self: Rc<Self>, ev: bh_desk::ApiOpenSyncEvent, revision: u64) {
        let m = api_tab_to_mode(ev.tab_index);
        // 坏的 SVG、图纸：提示一句，页签上原来那张和标题都不动
        if m >= 10 && !crate::side::vector_ok(m == 11, &ev.path).await {
            return;
        }
        if !ev.skipped_types.is_empty() || !ev.missing_fonts.is_empty() {
            let (sk, miss) = (ev.skipped_types.clone(), ev.missing_fonts.clone());
            spawn(async move { crate::menu::warn_template(&miss, &sk).await });
        }
        let name = base_name(&ev.path);
        let ext_s = ev.path.rsplit('.').next().unwrap_or("").to_lowercase();
        // 外部 G-code 只是预览，另有名字显示；当底图的图片也不是文档：Ctrl+S 存的还是原来那份，标题不改
        let gcode = ["gcode", "gco", "nc", "tap"].contains(&ext_s.as_str());
        if !gcode && (m != 2 || ext_s == "json") {
            self.set_title(if name.is_empty() { "外部文件" } else { &name });
        }
        if gcode {
            self.load_external(ev.path).await;
            self.st.borrow_mut().rev = revision;
            return;
        }
        // 选区框是照原来的内容画的，换了内容就不能再套上去
        self.pick_mode(false, false);
        if self.st.borrow().mode != m {
            self.tab_changed();
        }
        {
            let mut st = self.st.borrow_mut();
            st.ext_name.clear();
            st.mode = m;
            st.page = 0;
            match (m, ev.text_content) {
                (0, Some(t)) => {
                    st.last_import[0] = (ev.path.clone(), t.clone());
                    st.change_sheet(true, |p| p.put("text", t));
                }
                (3, Some(t)) => {
                    st.last_import[1] = (ev.path.clone(), t.clone());
                    st.change_sheet(false, |p| p.merge(json!({"text": t, "customLineOffsets": {}, "customStartOffsets": {}})));
                }
                (1, _) if ev.word.is_some() => {}
                (1, Some(t)) => {
                    st.wordp.put("text", t);
                    st.word.init = false;
                    // 整篇换成了别处来的字，不能写回原来那个文件
                    st.word_path.clear();
                    st.word_rev += 1;
                }
                (2, _) if ext_s == "json" => {
                    st.tpl_path = ev.path.clone();
                    st.tpl_lossy = !ev.skipped_types.is_empty() || !ev.missing_fonts.is_empty();
                }
                (10, _) => st.svg_path = ev.path.clone(),
                (11, _) => st.dxf_path = ev.path.clone(),
                _ => {}
            }
        }
        // .word 和「打开」一样抄：不抄字体池的话，侧栏还是上一份的，改一下边距就写进这份文档
        let miss = ev.word.as_deref().map(crate::side::put_word).unwrap_or_default();
        if (4..=9).contains(&m) {
            let info = match ev.media_info {
                Some(i) => Some(i),
                None => {
                    let p = ev.path.clone();
                    call(move |s| bh_desk::load_media_for_image_tab(s, p, Some(0), Some(200.0))).await.ok()
                }
            };
            self.st.borrow_mut().media = info;
        } else if m >= 10 {
            self.reset_vector_rotation(m).await;
            if m == 11 {
                crate::side::warn_dxf(ev.path.clone());
            }
        }
        self.ui.set_ext_name("".into());
        self.show_mode();
        self.touch();
        self.st.borrow_mut().rev = revision;
        if m == 2 && ext_s == "json" {
            self.mark_clean();
        }
        // .word 后台载入时字形已经排好（不让它重新随机，所以 process 是关的），这里只把排好的取出来显示，
        // 不然切到文字页了中间还是空的
        if ev.process || (m == 1 && ext_s == "word") {
            refresh(false).await;
        }
        if m == 1 && ext_s == "word" {
            let rev = self.st.borrow().word_rev;
            self.word_kept(&ev.path, rev);
            crate::side::warn_word_fonts(&miss).await;
            crate::side::warn_word().await;
        }
    }

    pub async fn load_external(self: &Rc<Self>, path: String) {
        let name = base_name(&path);
        let Some(resp) = ok(call(move |s| bh_desk::load_external_gcode(s, path)).await) else { return };
        self.pick_mode(false, false);
        self.st.borrow_mut().ext_name = name.clone();
        self.ui.set_ext_name((&name).into());
        self.mark_rotation(0.0);
        self.on_stage(|s| {
            s.sim_stop();
            s.set_angle(0.0);
        });
        self.set_preview(MODE_EXTERNAL, resp, 0);
        self.toast(&format!("已载入外部 G-code：{name}"));
    }

    /// 换了 SVG/CAD 文件后旋转归零。
    pub async fn reset_vector_rotation(&self, m: i32) {
        if self.st.borrow().angles.get(&m).is_none_or(|a| *a == 0.0) {
            return;
        }
        self.st.borrow_mut().angles.insert(m, 0.0);
        let _ = call(move |s| bh_desk::set_output_angle(s, m as usize, 0.0)).await;
    }

    /// 底栏「旋转90°」「旋转180°」：转的是实际书写内容，不只是视图。
    pub async fn rotate(self: Rc<Self>, delta: f32) {
        let m = self.st.borrow().mode;
        if !self.st.borrow().ext_name.is_empty() {
            return self.toast("外部 G-code 不能旋转，请在生成它的软件里旋转");
        }
        self.on_stage(|s| s.sim_stop());
        if m == 2 {
            let Some(s) = self.st.borrow().snap.clone() else { return };
            let ang = (s.angle + delta) % 360.0;
            let mark = self.tab_mark();
            let r = call(move |x| bh_desk::excel_set_paper(x, s.width_cm, s.height_cm, s.landscape, ang)).await;
            let Some(snap) = ok(r) else { return };
            if !self.apply_snap_if(snap, mark) {
                return;
            }
        } else if (4..=9).contains(&m) {
            if self.st.borrow().media.is_none() {
                return self.toast("请先打开图片或 PDF");
            }
            let Some(i) = ok(call(move |s| bh_desk::rotate_image_media(s, delta)).await) else { return };
            self.st.borrow_mut().media = Some(i);
            self.touch();
            refresh(false).await;
        } else {
            if (m == 10 && self.st.borrow().svg_path.is_empty()) || (m == 11 && self.st.borrow().dxf_path.is_empty()) {
                return self.toast(if m == 11 { "请先打开 DXF 图纸" } else { "请先打开 SVG 文件" });
            }
            let ang = self.st.borrow().angles.get(&m).copied().unwrap_or(0.0) + delta;
            let Some(v) = ok(call(move |s| bh_desk::set_output_angle(s, m as usize, ang)).await) else { return };
            self.st.borrow_mut().angles.insert(m, v);
            refresh(false).await;
        }
        self.on_stage(|s| s.fit_to_view(true));
    }

    pub fn ins_err(&self) -> String {
        self.st.borrow().ins_err.clone()
    }

    pub fn set_ins_err(self: &Rc<Self>, t: &str) {
        self.st.borrow_mut().ins_err = t.into();
        if !t.is_empty() {
            self.toast(t);
        }
        self.touch();
    }
}

pub fn parse_color(s: &str) -> Option<slint::Color> {
    let h = s.strip_prefix('#').filter(|h| h.len() == 6)?;
    let v = u32::from_str_radix(h, 16).ok()?;
    Some(slint::Color::from_rgb_u8((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

/// 只改变了的行，画布不用整体重建。
pub fn put_ops(m: &VecModel<Op>, new: Vec<Op>) {
    let n = new.len();
    for (i, o) in new.into_iter().enumerate() {
        if i >= m.row_count() {
            m.push(o);
        } else if m.row_data(i).as_ref() != Some(&o) {
            m.set_row_data(i, o);
        }
    }
    while m.row_count() > n {
        m.remove(m.row_count() - 1);
    }
}

/// 等 `f` 做完，最多等 `ms` 毫秒；超时返回 `false`（`f` 还在后台接着做）。
async fn within(ms: u64, f: impl Future<Output = ()> + 'static) -> bool {
    let done = Rc::new(Cell::new(false));
    let d = done.clone();
    spawn(async move {
        f.await;
        d.set(true);
    });
    let mut waited = 0;
    while !done.get() {
        if waited >= ms {
            return false;
        }
        sleep(50).await;
        waited += 50;
    }
    true
}

/// 元素内容的指纹：去掉位置、旋转、框的大小，只看内容（字、字体、格式……）。
/// 拖动、缩放、删掉别的元素、调层次都不变，改了内容才变。
pub fn elem_print(e: &bh_config::template::Element) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut e = e.clone();
    (e.x, e.y, e.rotation) = (0.0, 0.0, None);
    for k in ["width", "height"] {
        e.extra.remove(k);
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    serde_json::to_string(&e).unwrap_or_default().hash(&mut h);
    h.finish()
}

/// 画布指纹里再掺上底图浓淡；没有底图时浓淡看不见，不算。
fn with_alpha(core: u64, bg: bool, alpha: f32) -> u64 {
    if bg { core ^ (alpha.to_bits() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) } else { core }
}

/// 整张画布的指纹（不含底图浓淡）：所有元素（含位置）、纸张、原点偏移、有没有底图。底图本身可能好几兆，只取长度和头尾。
fn canvas_print(snap: &ExcelCanvasSnapshot) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for e in &snap.elements {
        serde_json::to_string(&e.raw).unwrap_or_default().hash(&mut h);
    }
    let f = |x: f32| x.to_bits();
    (f(snap.width_cm), f(snap.height_cm), snap.landscape, f(snap.angle_deg), f(snap.origin_offset_mm[0]), f(snap.origin_offset_mm[1])).hash(&mut h);
    if let Some(b) = &snap.bg_image {
        let cut = |i: usize| (0..=i.min(b.len())).rev().find(|&j| b.is_char_boundary(j)).unwrap_or(0);
        (b.len(), &b[..cut(64)], &b[cut(b.len().saturating_sub(64))..]).hash(&mut h);
    }
    h.finish()
}

/// 小节对应的机器配置文件名（和 `bh_desk::save_profile_config` 单节保存时一样）。
fn section_file(section: &str) -> Option<&'static str> {
    match section {
        "controller" => Some("MachineControllerData.json"),
        "advanced" => Some("AdvancedViewData.json"),
        "settings" => Some("settings.json"),
        _ => None,
    }
}

/// 把这几个键并进磁盘上读出来的那份小节；读出来的不是对象就从空的开始。
fn patch_keys(disk: Value, vals: &[(String, Value)]) -> Value {
    let mut disk = if disk.is_object() { disk } else { json!({}) };
    for (k, v) in vals {
        disk.put(k, v.clone());
    }
    disk
}

/// 在顺序后台线程里跑：内存里换上整份配置（含「仅本次会话生效」的临时值），磁盘上只改这几个键。
fn save_section_keys(
    s: &SharedState,
    p: bh_config::MachineProfileConfig,
    section: &str,
    vals: Vec<(String, Value)>,
) -> Result<(), String> {
    let file = section_file(section).ok_or_else(|| format!("不认识的配置小节：{section}"))?;
    let mem = serde_json::to_value(&p).ok().and_then(|v| v.get(section).cloned()).unwrap_or_default();
    bh_desk::save_profile_config(s, p, false, None)?;
    let inner = s.inner.lock().map_err(|_| "状态锁异常")?;
    let Some(dir) = &inner.config_dir else { return Ok(()) };
    let name = inner.profile.machine.name.clone().unwrap_or_default();
    let path = dir.machine_dir(if name.trim().is_empty() { "默认Grbl机器" } else { &name }).join(file);
    // 盘上还没有这个文件（从没存过）或读不懂才拿内存那份打底（和后端换快慢档时一样）
    let disk = bh_config::load_file(&path, json!({})).ok().flatten().unwrap_or(mem);
    dir.save_machine_file(&name, file, &patch_keys(disk, &vals)).map_err(|e| e.to_string())
}

/// 只覆盖目标里已有的键。
fn assign(dst: &mut Value, src: Option<&Value>, skip: &[&str], rename: &[(&str, &str)]) {
    let Some(Value::Object(m)) = src else { return };
    for (k, v) in m {
        let k = rename.iter().find(|r| r.0 == k).map_or(k.as_str(), |r| r.1);
        if !v.is_null() && !skip.contains(&k) && dst.get(k).is_some() {
            dst.put(k, v.clone());
        }
    }
}

/// 页签存档 → 参数。波浪 / 描边 / 实心线和原实现共用同一文件、用原实现控件字段名作键。
fn load_tab_states(st: &mut St, t: &Value) {
    let g = |k: &str| t.get(k).filter(|v| v.is_object());
    assign(&mut st.note, g("note"), &["text"], &[]);
    assign(&mut st.wordp, g("word"), &["text"], &[]);
    assign(&mut st.gridp, g("grid"), &["text", "customLineOffsets"], &[]);
    let o = &mut st.opts;
    assign(&mut o[0], g("squiggle"), &[], &[("sliderXStep", "sliderXstep"), ("spinnerLinesPreMM", "linesPerMm")]);
    assign(&mut o[1], g("thinning"), &[], &[]);
    assign(&mut o[2], g("edge"), &[], &[]);
    assign(&mut o[2], g("edgeExtra"), &[], &[]);
    if let Some(l) = g("line") {
        assign(&mut o[3], Some(l), &[], &[]);
        if let Some(v) = l.get("radioBtnVer").filter(|v| v.is_boolean()) {
            o[3].put("vertical", v.clone());
        }
    } else {
        assign(&mut o[3], g("lines"), &[], &[]); // 旧版 Rust 存的 lines.json
    }
    assign(&mut o[4], g("dot"), &[], &[]);
    assign(&mut o[5], g("sketch"), &[], &[]);
    match g("svg") {
        Some(s) => assign(&mut o[6], Some(s), &[], &[("sliderSimplify", "simplifySlider"), ("comboBoxEncoder", "encoding")]),
        None => assign(&mut o[6], g("vector"), &[], &[]),
    }
    assign(&mut o[7], g("dxf").or(g("vector")), &[], &[]);
    if let Some(v) = g("imageCommon").and_then(|c| c.get("imgScale")).and_then(Value::as_f64) {
        st.img_scale = v;
    }
}

/// 正文还有没重排的改动就先排完。
pub async fn flush_pending() {
    let a = app();
    a.text_seq.set(a.text_seq.get() + 1);
    if a.text_dirty.replace(false) {
        refresh(false).await;
    }
}

/// 翻到第 `page` 页（页码已经改好）。整篇早就排好、又没有改动时只换显示的那一页，不重排。
pub async fn flip() {
    let a = app();
    let (m, page) = {
        let st = a.st.borrow();
        (st.mode, st.page)
    };
    let seq = a.seq.get();
    if matches!(m, 0 | 3) && seq != 0 && a.drawn.get() == seq && !a.text_dirty.get() {
        if let Ok(Some(stats)) = call(move |s| bh_desk::flip_page(s, m as usize, page)).await {
            // 等的时候又翻了页、改了字：由后来的那次管
            if a.seq.get() == seq && a.st.borrow().mode == m && a.st.borrow().page == page {
                let n = a.st.borrow().pages;
                a.on_stage(|s| s.flip(page));
                a.apply_stats(&stats, n);
                a.sync_pick();
            }
            return;
        }
    }
    refresh(false).await;
}

/// 最近一次 [`refresh`] 的编号，后台线程看得到。
static LATEST: AtomicU64 = AtomicU64::new(0);

/// 排队等着重算的任务轮到时，如果后面又来了新的一次，就不白算了。
fn fresh<R: Send + 'static>(seq: u64, reroll: bool, f: impl FnOnce(&bh_desk::SharedState) -> Result<R, String> + Send + 'static) -> impl Future<Output = Result<R, String>> {
    call(move |s| {
        // 重新随机的那次不能跳：笔迹要靠它换
        if !reroll && LATEST.load(Ordering::Relaxed) != seq {
            return Err("已经有新的改动".into());
        }
        f(s)
    })
}

/// 重算当前页签；`reroll` 为真时重新随机手写笔迹。
pub fn refresh(reroll: bool) -> impl Future<Output = ()> {
    let a = app();
    if reroll {
        a.text_dirty.set(false);
    }
    let seq = a.seq.get() + 1;
    a.seq.set(seq);
    LATEST.store(seq, Ordering::Relaxed);
    async move {
        if let Err(e) = refresh_inner(&a, reroll, seq).await {
            if a.seq.get() == seq {
                a.toast(&e);
                // 没算出来：后端留着的还是上一页、上一张的刀路，点「开始书写」会写成那个。清成空白
                let m = a.st.borrow().mode;
                if m != 2 {
                    let _ = blank(&a, m, seq).await;
                }
            }
        }
    }
}

async fn refresh_inner(a: &Rc<App>, reroll: bool, seq: u64) -> Result<(), String> {
    let stale = || a.seq.get() != seq;
    let m = a.st.borrow().mode;
    a.st.borrow_mut().ext_name.clear();
    a.ui.set_ext_name("".into());
    a.ui.global::<D>().set_ext(false);
    a.ui.set_pdf_btn((4..=9).contains(&m) && a.st.borrow().media.as_ref().is_some_and(|i| i.is_pdf));
    a.hints(m);
    if m != 2 {
        let ang = a.st.borrow().angles.get(&m).copied().unwrap_or(0.0);
        a.on_stage(|s| {
            if s.sim_active && s.mode != m {
                s.sim_stop();
            }
            s.set_angle(if PAGE_ROTATE_MODES.contains(&m) { ang } else { 0.0 });
        });
        a.mark_rotation(ang);
    }
    a.ui.set_doc_sub(MODES[m as usize].1.into());
    let page = a.st.borrow().page;
    match m {
        2 => {
            let snap = call(if reroll { bh_desk::excel_reroll } else { bh_desk::get_excel_canvas }).await?;
            if !stale() {
                a.apply_snap(snap);
            }
        }
        0 => {
            let req = {
                let st = a.st.borrow();
                from(st.req(&st.note, reroll))?
            };
            let resp = fresh(seq, reroll, move |s| bh_desk::render_note_tab(s, req)).await?;
            if !stale() {
                a.set_preview(0, resp, page);
                a.drawn.set(seq);
            }
        }
        1 => {
            let (init, req, act) = {
                let st = a.st.borrow();
                let w = &st.word;
                let op = if reroll && w.init { "rerollRandom" } else { "selectOrMove" };
                (
                    w.init,
                    st.req(&st.wordp, reroll),
                    json!({"op": op, "activePage": page, "cursor": w.cursor, "selStart": w.start, "selEnd": w.end}),
                )
            };
            if !init {
                let req = from(req)?;
                call(move |s| bh_desk::render_word_tab(s, req)).await?;
            }
            let act = from(act)?;
            let r = call(move |s| ext::word_apply_action(s, act)).await?;
            if !stale() {
                a.apply_word(r);
            }
        }
        3 => {
            let req = {
                let st = a.st.borrow();
                let p = &st.gridp;
                a.stage.borrow_mut().set_grid_spec(
                    p.i("cols", 20) as i32,
                    p.i("rows", 20) as i32,
                    p.n("rowGapMm", 2.9) as f32,
                    p.n("colGapMm", 0.0) as f32,
                );
                from(st.req(p, reroll))?
            };
            let mut resp = fresh(seq, reroll, move |s| bh_desk::render_grid_tab(s, req)).await?;
            if !stale() {
                a.st.borrow_mut().grid_lines = resp.grid_line_infos.take().unwrap_or_default();
                a.set_preview(3, resp, page);
                a.drawn.set(seq);
            }
        }
        4..=9 => {
            if a.st.borrow().media.is_none() {
                return blank(a, m, seq).await;
            }
            let kind = ["squiggle", "thinning", "edge", "lines", "dot", "sketch"][m as usize - 4];
            let (mode, scale) = {
                let st = a.st.borrow();
                let mut v = json!({"mode": kind});
                v.merge(st.opts[m as usize - 4].clone());
                (from(v)?, st.img_scale as f32)
            };
            let resp = fresh(seq, reroll, move |s| bh_desk::render_image_tab(s, m as usize, mode, scale)).await?;
            if !stale() {
                a.set_preview(m, resp, 0);
            }
        }
        _ => {
            let (kind, path, o) = {
                let st = a.st.borrow();
                if m == 11 {
                    ("dxf", st.dxf_path.clone(), st.opts[7].clone())
                } else {
                    ("svg", st.svg_path.clone(), st.opts[6].clone())
                }
            };
            if path.is_empty() {
                return blank(a, m, seq).await;
            }
            let (simp, scale, enc) = (o.i("simplifySlider", 0) as i32, o.n("scale", 1.0) as f32, o.s("encoding"));
            let resp = fresh(seq, reroll, move |s| bh_desk::render_vector_file_tab(s, kind.into(), path, simp, scale, enc)).await?;
            if !stale() {
                a.set_preview(m, resp, 0);
            }
        }
    }
    Ok(())
}

/// 还没打开文件的图像 / 矢量页签：显示一张空白 A4。
async fn blank(a: &Rc<App>, m: i32, seq: u64) -> Result<(), String> {
    let rev = call(move |s| bh_desk::activate_empty_mode(s, m as usize)).await?;
    if a.seq.get() == seq {
        a.st.borrow_mut().rev = rev;
        a.set_preview(m, empty_preview(), 0);
    }
    Ok(())
}

// ==================== 文字页编辑 ====================

pub async fn word_apply(action: Value) -> Result<(), String> {
    let edit = !matches!(action["op"].as_str(), Some("selectOrMove" | "rerollRandom"));
    let act = from(action)?;
    let r = call(move |s| ext::word_apply_action(s, act)).await?;
    let a = app();
    if edit {
        a.st.borrow_mut().word_rev += 1;
    }
    a.apply_word(r);
    Ok(())
}

/// 等排着队的打字、改格式都落定：刚打完字就按 Ctrl+S，最后几个字也要存进去。
pub async fn word_settled() {
    while WORD_BUSY.get() {
        crate::rt::sleep(15).await;
    }
}

/// 轮到时才算出的文字页动作；真表示出错不提示。
type WordOp = Box<dyn FnOnce() -> Option<(Value, bool)>>;

thread_local! {
    static WORD_OPS: RefCell<VecDeque<WordOp>> = const { RefCell::new(VecDeque::new()) };
    static WORD_BUSY: Cell<bool> = const { Cell::new(false) };
}

/// 文字页动作排队执行：上一个落定、光标更新后才算下一个，连着快打字序才不会乱。
fn word_queue(op: impl FnOnce() -> Option<(Value, bool)> + 'static) {
    WORD_OPS.with(|q| q.borrow_mut().push_back(Box::new(op)));
    if WORD_BUSY.replace(true) {
        return;
    }
    spawn(async {
        while let Some(op) = WORD_OPS.with(|q| q.borrow_mut().pop_front()) {
            if let Some((action, quiet)) = op() {
                let r = word_apply(action).await;
                if !quiet {
                    ok(r);
                }
            }
        }
        WORD_BUSY.set(false);
    });
}

/// 执行文字页动作，出错弹提示。
pub fn word_do(action: Value) {
    word_queue(move || Some((action, false)));
}

fn insert_op(text: &str) -> Value {
    let a = app();
    let st = a.st.borrow();
    let (w, p) = (&st.word, &st.wordp);
    json!({"op":"insertText","pos":w.cursor,"selStart":w.start,"selEnd":w.end,"text":text,
        "charSpaceMm":p.n("charSpaceMm",1.0),"textSizePct":p.n("textSizePct",100.0)})
}

/// 在光标处插入文字（有选区则替换）。
pub fn word_insert(text: &str) {
    let text = text.to_string();
    word_queue(move || Some((insert_op(&text), false)));
}

/// 选中的文字。下标是 Unicode 字符序号。
pub fn word_selected() -> String {
    let a = app();
    let st = a.st.borrow();
    let w = &st.word;
    // 光标、选区按 UTF-16 数（和后端一致），表情、生僻字占两格
    let t: Vec<u16> = w.text.encode_utf16().skip(w.start).take(w.end.saturating_sub(w.start)).collect();
    String::from_utf16_lossy(&t)
}

/// 文字页右键菜单和快捷键共用的动作。
pub fn word_cmd(cmd: &str) {
    let cmd = cmd.to_string();
    word_queue(move || word_op(&cmd));
}

fn word_op(cmd: &str) -> Option<(Value, bool)> {
    let a = app();
    let (cur, s, e, total, page) = {
        let st = a.st.borrow();
        let w = &st.word;
        (w.cursor, w.start, w.end, if w.has_geom { w.total } else { w.text.encode_utf16().count() }, st.page)
    };
    let go = |c: usize, x: usize, y: usize| json!({"op":"selectOrMove","activePage":page,"cursor":c,"selStart":x,"selEnd":y});
    // 键盘移动：光标走到哪一页就翻到哪一页
    let walk = |c: usize, x: usize, y: usize| json!({"op":"selectOrMove","activePage":page,"cursor":c,"selStart":x,"selEnd":y,"follow":true});
    // 往左、往右一格；一个表情占两格，别停在中间
    let step = |right: bool| {
        let n = if right { (cur + 1).min(total) } else { cur.saturating_sub(1) };
        let mid = a.st.borrow().word.text.encode_utf16().nth(n).is_some_and(|u| (0xDC00..0xE000).contains(&u));
        match (mid, right) {
            (true, true) => (n + 1).min(total),
            (true, false) => n.saturating_sub(1),
            _ => n,
        }
    };
    let anchor = if s < e {
        if cur == s {
            e
        } else {
            s
        }
    } else {
        cur
    };
    let action = match cmd {
        "copy" | "cut" if s < e => {
            let t = word_selected();
            // 剪贴板被别的程序占着、没放进去：剪切就别删
            if !t.is_empty() && !clip_set(&t) {
                a.toast("剪贴板被别的程序占用，没复制上，选中的文字没动");
                return None;
            }
            if cmd == "copy" {
                a.toast("已复制选中文字");
                return None;
            }
            json!({"op":"deleteRange","start":s,"end":e})
        }
        "paste" => match clip_get() {
            Some(t) if !t.is_empty() => return Some((insert_op(&t.replace("\r\n", "\n")), false)),
            Some(_) => return None,
            None => {
                a.toast("无法读取剪贴板，请直接按 Ctrl+V");
                return None;
            }
        },
        "all" => go(total, 0, total),
        "undo" | "redo" => return Some((json!({"op": cmd}), false)),
        "del" if s < e => json!({"op":"deleteRange","start":s,"end":e}),
        "del-next" => json!({"op":"deleteRange","start":cur,"end":cur + 1,"next":true}),
        "back" => json!({"op":"backspace","cursor":cur,"selStart":s,"selEnd":e}),
        _ => {
            let to = cmd.trim_end_matches('+');
            let n = match to {
                "left" | "right" => step(to == "right"),
                "up" | "down" | "home" | "end" => a.stage.borrow_mut().word_goto(to)?.min(total),
                _ => return None,
            };
            if cmd.ends_with('+') {
                walk(n, anchor.min(n), anchor.max(n))
            } else {
                walk(n, n, n)
            }
        }
    };
    Some((action, true))
}

// ==================== 画布元素 ====================

/// 执行一次画布改动并套用返回的快照；返回改成了没有。
///
/// 等结果的时候切走了页签就不把画布画到别的页签上（只记撤销状态，见 [`App::apply_snap_if`]）；
/// 没切过的话照旧切到画布页（在别的页签从弹窗往画布里放了东西，要切过去看）。
pub async fn excel<F>(f: F) -> bool
where
    F: FnOnce(&SharedState) -> Result<ExcelCanvasSnapshot, String> + Send + 'static,
{
    let mark = app().tab_mark();
    match ok(call(f).await) {
        Some(s) => {
            app().apply_snap_if(s, mark);
            true
        }
        None => false,
    }
}

/// 改第 `id` 个元素。等结果时已经换选了别的（或什么都不选）的话，不把选中拉回来。
pub async fn excel_at<F>(id: usize, f: F) -> bool
where
    F: FnOnce(&SharedState) -> Result<ExcelCanvasSnapshot, String> + Send + 'static,
{
    let mark = app().tab_mark();
    let Some(mut s) = ok(call(f).await) else { return false };
    if app().sel().is_none_or(|x| x.id != id) {
        s.focus_id = None;
        s.focus_ids.clear();
    }
    app().apply_snap_if(s, mark);
    true
}

pub async fn transform(id: usize, op: Value) -> bool {
    match from(op) {
        Ok(op) => excel(move |s| bh_desk::excel_transform_box(s, id, op)).await,
        Err(e) => {
            app().toast(&e);
            false
        }
    }
}

/// 顶部编辑条、右键菜单和快捷键共用。
pub fn element_cmd(cmd: &str) {
    let a = app();
    let cmd = cmd.to_string();
    match cmd.as_str() {
        // 撤销 / 重做回来的画面不带选中：元素顺序可能变了（撤销置顶、撤销克隆），留着原来的下标会指到别的元素上，再按 Delete 就删错了
        "undo" | "redo" => {
            let redo = cmd == "redo";
            return spawn(async move {
                if excel(if redo { bh_desk::excel_redo } else { bh_desk::excel_undo }).await {
                    app().on_stage(|s| s.select(None));
                    app().touch();
                }
            });
        }
        "el-paste" => {
            let els = a.st.borrow().clip.clone();
            if els.is_empty() {
                return;
            }
            return multi(json!({"op":"paste","elements":els}));
        }
        "el-all" => return a.on_stage(|s| s.select_many((0..s.elements.len()).collect())),
        "el-box" => {
            a.on_stage(|s| s.box_select = !s.box_select);
            return a.touch();
        }
        _ => {}
    }
    if a.stage.borrow().multi.len() > 1 {
        return multi_cmd(&a, &cmd);
    }
    let Some(sel) = a.sel() else { return };
    match cmd.as_str() {
        "el-edit" => crate::side::open_editor(sel),
        "el-copy" => {
            a.st.borrow_mut().clip = vec![(*sel.raw).clone()];
            a.touch();
            a.toast(&format!("已复制「{}」", sel.name));
        }
        "el-cut" => {
            if sel.locked {
                return a.toast("元素已锁定，请先解锁");
            }
            a.st.borrow_mut().clip = vec![(*sel.raw).clone()];
            spawn(async move {
                a.on_stage(|s| s.select(None));
                if transform(sel.id, json!({"op":"delete"})).await {
                    a.toast(&format!("已剪切「{}」", sel.name));
                }
            });
        }
        "el-del" => {
            if sel.locked {
                return a.toast("元素已锁定，请先解锁");
            }
            spawn(async move {
                a.on_stage(|s| s.select(None));
                transform(sel.id, json!({"op":"delete"})).await;
            });
        }
        _ => {
            let op = match cmd.as_str() {
                "el-dup" => "duplicate",
                "el-front" => "bringToFront",
                "el-back" => "sendToBack",
                "el-lock" => "toggleLock",
                _ => return,
            };
            spawn(async move { transform(sel.id, json!({"op":op})).await; });
        }
    }
}

/// 对当前选中的全部元素做一次操作，撤销时一起退回。
pub fn multi(op: Value) {
    multi_say(op, String::new());
}

/// 同 [`multi`]，做成了才提示 `done`。
fn multi_say(op: Value, done: String) {
    let ids = app().stage.borrow().ids();
    // 只挪位置、上锁：编号和个数都不变，等结果时又选了别的就不拉回来
    let still = matches!(op.get("op").and_then(Value::as_str), Some("place" | "lock"));
    let mark = app().tab_mark();
    if op.get("op").and_then(Value::as_str) == Some("delete") {
        // 马上放掉选中：编号是按现在的顺序算的，删完前面的往前挪，连按两下 Delete 第二下会删到别的元素
        app().on_stage(|s| s.select(None));
    }
    spawn(async move {
        match from::<bh_desk::MultiOp>(op) {
            Ok(op) => {
                let was = ids.clone();
                let Some(mut s) = ok(call(move |s| bh_desk::excel_multi(s, ids, op)).await) else {
                    return refresh(false).await;
                };
                if still && app().stage.borrow().ids() != was {
                    s.focus_id = None;
                    s.focus_ids.clear();
                }
                app().apply_snap_if(s, mark);
                if !done.is_empty() {
                    app().toast(&done);
                }
            }
            Err(e) => app().toast(&e),
        }
    });
}

/// 选中多个元素时的命令。
fn multi_cmd(a: &Rc<App>, cmd: &str) {
    let (n, raws, all_locked) = {
        let s = a.stage.borrow();
        let v: Vec<_> = s.multi.iter().map(|&i| &s.elements[i].view).collect();
        (v.len(), v.iter().map(|v| js(&v.raw)).collect::<Vec<_>>(), v.iter().all(|v| v.locked))
    };
    if all_locked && matches!(cmd, "el-cut" | "el-del") {
        return a.toast("选中的元素都已锁定，请先解锁");
    }
    if let Some(how) = cmd.strip_prefix("el-align-") {
        let pos = a.stage.borrow().arrange(how);
        return multi(json!({"op":"place","pos":pos}));
    }
    match cmd {
        "el-copy" | "el-cut" => {
            a.st.borrow_mut().clip = raws;
            a.touch();
            a.toast(&format!("已{} {n} 个元素", if cmd == "el-cut" { "剪切" } else { "复制" }));
            if cmd == "el-cut" {
                multi(json!({"op":"delete"}));
            }
        }
        "el-del" => multi(json!({"op":"delete"})),
        "el-dup" => multi(json!({"op":"duplicate"})),
        "el-front" => multi(json!({"op":"bringToFront"})),
        "el-back" => multi(json!({"op":"sendToBack"})),
        "el-lock" => multi(json!({"op":"lock","on":!all_locked})),
        "el-group" => {
            multi_say(json!({"op":"group"}), format!("{n} 个元素已成组，拖动其中一个会整组移动"));
        }
        "el-ungroup" => {
            multi_say(json!({"op":"ungroup"}), "已取消分组，可以单独拖动".into());
        }
        _ => {}
    }
}

// ==================== 快捷键 ====================

/// 画布没被输入框占着焦点时的快捷键；返回是否用掉了。
pub fn hotkey(key: &str, ctrl: bool, shift: bool, alt: bool) -> bool {
    use slint::platform::Key;
    let a = app();
    let is = |k: Key| key == SharedString::from(k).as_str();
    let k = key.to_lowercase();
    let file_key = |id: &str| {
        crate::menu::act(id, "");
        true
    };
    // 新建、打开、保存、导出：正在改的格子、输入框里的数先交上去再做，不然存的是改之前的
    let doc_key = |id: &'static str| {
        crate::sheet_cell::commit();
        if !(a.st.borrow().mode == 1 && a.stage.borrow().word.focused) {
            a.ui.invoke_focus_root();
        }
        slint::Timer::single_shot(std::time::Duration::from_millis(40), move || crate::menu::act(id, ""));
        true
    };
    // 方向键挪的位置停手一会儿才交给后端；按了别的键（撤销、删除、复制……）先把它交掉，免得后面的操作跑在它前头
    let arrow = [Key::LeftArrow, Key::RightArrow, Key::UpArrow, Key::DownArrow].into_iter().any(is);
    if !arrow && a.stage.borrow().nudge_pending() {
        a.on_stage(|s| s.flush_nudge());
    }
    if ctrl {
        match k.as_str() {
            "n" => return doc_key("menu-new-tpl"),
            "o" => return doc_key("menu-open-file"),
            "s" if a.st.borrow().mode == 1 => return doc_key(if shift { "menu-save-word-as" } else { "menu-save-word" }),
            "s" if a.st.borrow().mode != 2 => {
                // 模板只存画布：在别的页按了，提示「已保存」会让人以为这一页的内容存好了
                a.toast("这一页的内容不会存进模板。要留下来请导出 G-code，或切到画布页再保存");
                return true;
            }
            "s" if shift => return doc_key("menu-save-tpl-as"),
            "s" => return doc_key("menu-save-tpl"),
            "e" if shift => return doc_key("menu-export-dialog"),
            "e" => return doc_key("menu-export-gcode"),
            // 笔记、文字、方格页：退回正文的上一步（画布页的在下面）
            "z" | "y" if matches!(a.st.borrow().mode, 0 | 1 | 3) && a.st.borrow().ext_name.is_empty() => {
                crate::side::act(if k == "y" || shift { "t-redo" } else { "t-undo" }, "");
                return true;
            }
            _ => {}
        }
    } else {
        match key {
            "[" => return file_key("panel-left"),
            "]" => return file_key("panel-right"),
            "p" | "P" => return file_key("sim-toggle"),
            "?" | "？" => return file_key("menu-shortcuts"),
            // 走刀模拟时空格是播放 / 暂停（模拟条上就是这么写的），平时按住空格拖画布
            " " if a.stage.borrow().sim_active => return file_key("sim-play"),
            " " => {
                a.on_stage(|s| s.set_space(true));
                return true;
            }
            _ => {}
        }
    }
    let dir = if is(Key::LeftArrow) {
        Some((-1.0, 0.0))
    } else if is(Key::RightArrow) {
        Some((1.0, 0.0))
    } else if is(Key::UpArrow) {
        Some((0.0, -1.0))
    } else if is(Key::DownArrow) {
        Some((0.0, 1.0))
    } else {
        None
    };
    let on_canvas = {
        let st = a.st.borrow();
        // 书写中画面上看不见元素：画布快捷键（删除、撤销、克隆、方向键挪）都不接
        st.mode == 2 && st.ext_name.is_empty() && !a.stage.borrow().sim_active && a.stage.borrow().live.is_none()
    };
    let movable = on_canvas && {
        let s = a.stage.borrow();
        s.pick.is_none() && s.ids().iter().any(|&i| !s.elements[i].view.locked)
    };
    if let (Some((dx, dy)), false) = (dir, ctrl) {
        if movable {
            let step = if shift { 5.0 } else { 0.5 };
            a.on_stage(|s| s.nudge(dx * step, dy * step));
            return true;
        }
        // 选着锁定的元素、开着模拟或选区时按方向键，不是要动机器
        let (locked, other) = {
            let s = a.stage.borrow();
            (on_canvas && s.pick.is_none() && !s.ids().is_empty(), s.sim_active || s.pick.is_some())
        };
        if locked {
            a.toast("元素已锁定，请先解锁再移动");
            return true;
        }
        if other {
            return true;
        }
        let (live, kat) = {
            let st = a.st.borrow();
            (st.tel.as_ref().is_some_and(|t| t.connected && !t.is_streaming), st.kind() == "K_AT")
        };
        if live && !kat && !alt {
            crate::device::jog(dx as f64, -dy as f64);
            return true;
        }
        return false;
    }
    if is(Key::Escape) {
        if a.stage.borrow().pick.is_some() && !a.stage.borrow().is_dragging() {
            a.pick_mode(false, false);
        }
        if !a.stage.borrow().is_dragging() && a.stage.borrow().cells().is_some() {
            a.on_stage(|s| s.clear_cells());
            return true;
        }
        a.on_stage(|s| s.cancel());
        return true;
    }
    if !on_canvas {
        return false;
    }
    // 选中了表格里的格子：删除键清空格里的字，回车改字
    if a.stage.borrow().cells().is_some() {
        if is(Key::Delete) || is(Key::Backspace) {
            crate::menu::act("sh.clear", "");
            return true;
        }
        if is(Key::Return) || key == "\n" {
            let s = a.stage.borrow().cells().zip(a.stage.borrow().selected);
            if let Some((c, id)) = s {
                crate::sheet_cell::edit(id, c[0], c[2]);
            }
            return true;
        }
    }
    let cmd = match (ctrl, k.as_str()) {
        (true, "z") if shift => "redo",
        (true, "z") => "undo",
        (true, "y") => "redo",
        (true, "c") => "el-copy",
        (true, "x") => "el-cut",
        (true, "v") => "el-paste",
        (true, "d") => "el-dup",
        (true, "a") => "el-all",
        (true, "g") if shift => "el-ungroup",
        (true, "g") => "el-group",
        _ if is(Key::Delete) || is(Key::Backspace) => "el-del",
        _ => return false,
    };
    element_cmd(cmd);
    true
}

/// 文字页画布上的按键（可见字符走输入法通道，不在这里）。
pub fn ime_key(key: &str, ctrl: bool, shift: bool) -> bool {
    use slint::platform::Key;
    let is = |k: Key| key == SharedString::from(k).as_str();
    if app().st.borrow().mode != 1 {
        return false;
    }
    if ctrl {
        match key.to_lowercase().as_str() {
            "a" => word_cmd("all"),
            "c" => word_cmd("copy"),
            "x" => word_cmd("cut"),
            "v" => word_cmd("paste"),
            "z" if shift => word_cmd("redo"),
            "z" => word_cmd("undo"),
            "y" => word_cmd("redo"),
            "n" | "o" | "s" | "e" => return hotkey(key, ctrl, shift, false),
            _ => return false,
        }
        return true;
    }
    if is(Key::Backspace) {
        word_cmd("back")
    } else if is(Key::Delete) {
        let has = {
            let a = app();
            let st = a.st.borrow();
            st.word.start < st.word.end
        };
        word_cmd(if has { "del" } else { "del-next" })
    } else if is(Key::Return) {
        word_insert("\n")
    } else if is(Key::Tab) {
        word_insert("\t")
    } else if is(Key::LeftArrow) {
        word_cmd(if shift { "left+" } else { "left" })
    } else if is(Key::RightArrow) {
        word_cmd(if shift { "right+" } else { "right" })
    } else if let Some((_, c)) = [(Key::UpArrow, "up"), (Key::DownArrow, "down"), (Key::Home, "home"), (Key::End, "end")].into_iter().find(|(k, _)| is(*k)) {
        word_cmd(&if shift { format!("{c}+") } else { c.to_string() })
    } else {
        return false;
    }
    true
}

/// 页码框回车。
pub fn page_jump(v: &str) {
    let a = app();
    let (cur, n) = {
        let st = a.st.borrow();
        (st.page as i64 + 1, st.pages as i64)
    };
    let t = int_or(v, cur).clamp(1, n);
    a.ui.set_page(0);
    a.ui.set_page(t as i32);
    if t != cur {
        a.st.borrow_mut().page = t as usize - 1;
        spawn(flip());
    }
}

pub fn menu_items(v: Vec<MenuItemDef>) -> ModelRc<MenuItemDef> {
    ModelRc::new(VecModel::from(v))
}

pub fn menu_defs(v: Vec<(&str, Vec<MenuItemDef>)>) -> ModelRc<MenuDef> {
    ModelRc::new(VecModel::from(
        v.into_iter().map(|(t, i)| MenuDef { title: t.into(), items: menu_items(i) }).collect::<Vec<_>>(),
    ))
}

/// 把界面的各个回调接到上面这些函数。
pub fn wire(a: &Rc<App>) {
    let ui = &a.ui;
    let u = ui.global::<U>();
    u.on_act(|id, v| {
        // 属性栏的值要改到「提交那一刻」选中的元素上：点画布换选会在下面排队的 route 之前发生
        let pin = if id.contains("s.ins-") { crate::side::pin_now() } else { 0 };
        // 点击类动作排到本轮事件之后，免得在控件自己的回调里把它拆掉
        let _ = slint::invoke_from_event_loop(move || crate::side::with_pin(pin, || route(&id, &v)));
    });
    u.on_put(|id, v| route(&id, &v));
    u.on_blur(|| {
        // 点画布换选以后输入框才交数：记下点之前选的是谁
        crate::side::pin_blur();
        crate::sheet_cell::commit();
        app().ui.invoke_focus_root();
    });
    ui.on_stage_resized(|w, h| app().on_stage(|s| s.resize(w, h)));
    ui.on_stage_pointer(|kind, button, x, y, shift, alt| {
        app().on_stage(|s| match (kind, button) {
            (0, _) => s.mouse_move(x, y, shift, alt),
            (1, 2) => s.right_press(x, y),
            (1, b) => s.press(x, y, b == 1, shift),
            (2, _) => s.release(),
            (3, _) => s.leave(),
            _ => s.cancel(),
        })
    });
    // Slint 一格滚轮 60px，浏览器 100px
    // 界面给的滚动量向上、向左为正，和画布一致；弹窗里的画板（下面的 on_wheel）按网页的规矩反过来
    ui.on_stage_wheel(|x, y, dx, dy, ctrl, shift| app().on_stage(|s| s.wheel(x, y, dx / 0.6, dy / 0.6, ctrl, shift)));
    ui.on_stage_double(|x, y| app().on_stage(|s| s.double_click(x, y)));
    ui.on_hotkey(|k, c, s, alt| hotkey(&k, c, s, alt));
    ui.on_dlg_key(|k, c, s| dlg::top().is_some_and(|d| d.key(&k, c, s)));
    let cv = ui.global::<crate::Cv>();
    // 画布事件排到本轮之后再处理：弹窗可能正借着内容
    let send = |e: CvEv| {
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(d) = dlg::top() {
                d.canvas(e);
            }
        });
    };
    cv.on_size(move |w, h| send(CvEv::Size(w, h)));
    cv.on_ev(move |kind, button, x, y, _shift, alt| match (kind, button) {
        (0, _) => send(CvEv::Move(x, y)),
        (1, 0) => send(CvEv::Press { x, y, alt }),
        (1, 1) => send(CvEv::Middle(x, y)),
        (2 | 4, _) => send(CvEv::Release),
        _ => {}
    });
    cv.on_double(move |x, y| send(CvEv::Double(x, y)));
    cv.on_wheel(move |x, y, dy| send(CvEv::Wheel { x, y, dy: -dy / 0.6 }));
    let grid = || {
        let _ = slint::invoke_from_event_loop(|| {
            if let Some(d) = dlg::top() {
                d.grid();
            }
        });
    };
    let gd = ui.global::<crate::Gd>();
    gd.on_view(move |w, h| {
        crate::board::set_grid_view(w, h);
        grid();
    });
    gd.on_scrolled(grid);
    ui.on_hotkey_up(|k| {
        if k == " " {
            app().on_stage(|s| s.set_space(false));
        }
    });
    ui.on_ime_text(|t| {
        if app().st.borrow().mode == 1 {
            word_insert(&t);
        }
    });
    ui.on_ime_key(|k, c, s| ime_key(&k, c, s));
    ui.on_ime_focus(|f| {
        app().on_stage(|s| {
            s.word.focused = f;
            s.dirty = true;
        })
    });
}

/// 动作分发：`s.` 侧栏，`d.` 弹窗，`fc-` 字体画廊，其余是固定按钮和菜单。
fn route(id: &str, v: &str) {
    if id == "dlg-close" {
        return dlg::close_top();
    }
    if id == "enter" {
        if let Some(x) = v.strip_prefix("d.") {
            dlg::act("enter", x);
        }
        return;
    }
    let (pre, rest) = ["in.", "ins."].iter().find_map(|p| id.strip_prefix(p).map(|r| (*p, r))).unwrap_or(("", id));
    if let Some(x) = rest.strip_prefix("d.") {
        dlg::act(&format!("{pre}{x}"), v);
    } else if id.starts_with("fc-") {
        dlg::act(id, v);
    } else if let Some(x) = rest.strip_prefix("s.") {
        crate::side::act(&format!("{pre}{x}"), v);
        app().touch();
    } else {
        crate::menu::act(id, v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(v: Value) -> bh_config::template::Element {
        serde_json::from_value(v).expect("元素")
    }

    #[test]
    fn elem_print_ignores_position_and_size() {
        let a = el(json!({"type":"text","x":10,"y":20,"rotation":0.3,"width":100,"height":40,"text":"你好"}));
        let moved = el(json!({"type":"text","x":99,"y":1,"width":180,"height":60,"text":"你好"}));
        let edited = el(json!({"type":"text","x":10,"y":20,"rotation":0.3,"width":100,"height":40,"text":"你好啊"}));
        assert_eq!(elem_print(&a), elem_print(&moved), "拖动、拉框不算新的");
        assert_ne!(elem_print(&a), elem_print(&edited), "改了字算新的");
    }

    #[test]
    fn sheet_text_undo_brings_line_tweaks_back() {
        let mut st = St::default();
        let sample = st.gridp.s("text");
        st.change_sheet(false, |p| p.merge(json!({"customLineOffsets":{"1":2}})));
        assert!(st.text_step(false, true).is_none(), "只调了行，正文没动，不算一步");
        // 全选后误打一个字：正文和逐行微调一起没了
        let clear = |t: &str| json!({"text": t, "customLineOffsets": {}, "customStartOffsets": {}});
        st.change_sheet(false, |p| p.merge(clear("啊")));
        // 自动段落是后来单独改的，撤销正文不动它
        st.change_sheet(false, |p| p.put("autoGp", false));
        assert!(st.text_step(true, true).is_none(), "笔记页各记各的");
        assert!(st.text_step(false, true).is_some());
        assert_eq!((st.gridp.s("text"), &st.gridp["customLineOffsets"], &st.gridp["autoGp"]), (sample, &json!({"1":2}), &json!(false)));
        assert_eq!(st.text_step(false, false), Some(3), "光标在「啊」后面，一个汉字三个字节");
        assert_eq!((st.gridp.s("text"), &st.gridp["customLineOffsets"]), ("啊".to_string(), &json!({})));
    }

    #[test]
    fn patch_keys_only_touches_given_keys() {
        // 盘上那份没有「仅本次会话」的临时改动（feedRate 还是 1500），只并进这次要存的键
        let disk = json!({"feedRate":1500,"alertFileComplete":true,"tip":{"on":false}});
        let out = patch_keys(disk, &[("alertFileComplete".into(), json!(false))]);
        assert_eq!(out, json!({"feedRate":1500,"alertFileComplete":false,"tip":{"on":false}}));
        // 盘上读出来的不是对象：从空的开始
        assert_eq!(patch_keys(Value::Null, &[("a".into(), json!(1))]), json!({"a":1}));
    }

    #[test]
    fn section_files_match_backend() {
        assert_eq!(section_file("settings"), Some("settings.json"));
        assert_eq!(section_file("controller"), Some("MachineControllerData.json"));
        assert_eq!(section_file("advanced"), Some("AdvancedViewData.json"));
        assert_eq!(section_file("grbl"), None);
    }
}
