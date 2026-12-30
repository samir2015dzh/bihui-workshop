//! 本地 HTTP 接口：路由、请求/返回的 JSON 格式和原实现一致，
//! 外部脚本可以不改就对接。
//!
//! 文字框的新建、修改、批量排版（`/layout`）要排版：[`Doc`] 带上 [`Engine`]（字体目录、随机源、排版参数）时照 标准
//! 现排，框随字形收缩；没带时这几个操作返回 501。其余（读整页、读/删单框、改非文字框的
//! 位置/角度/名字、按模板格式加元素、整页替换）不需要排版。
//!
//! 单位和 标准 一样：接口里坐标、宽高是毫米，角度是度；模板（`/elements`）里 `x`/`y` 是 96 dpi 像素、`rotation` 是弧度。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use bh_config::model::{FontsSetData, PageInfo, WordContentFormat};
use bh_config::template::{Element, ElementKind, Template};
use bh_config::{from_value_with, DefaultConfig};
use bh_layout::flow::Diagram;
use bh_layout::layout::Ctx;
use bh_layout::textbox::TextBox;
use bh_layout::{Canvas, FontLib, Rngs};
use serde_json::{json, Map, Value};

pub const DEFAULT_PORT: u16 = 8899;

/// 12 个工作模式页签（2 = `"表格"`）。
pub const TAB_NAMES: [&str; 12] = [
    "笔记",
    "文字",
    "表格",
    "格子",
    "波浪线",
    "中心线",
    "边缘图",
    "实心图",
    "SVG矢量图",
    "CAD图纸",
    "点阵图",
    "素描图",
];
pub const EXCEL_TAB_INDEX: usize = 2;
const MAX_UNDO_STEPS: usize = 50;
const MAX_UNDO_BG_BYTES: usize = 100 << 20;
const MAX_HTTP_BODY_BYTES: u64 = 32 * 1024 * 1024;

/// `px / dpi * 25.4`，float 运算（默认 dpi = 96）。
fn px2mm(px: f32, dpi: i32) -> f32 {
    px / (dpi.max(1) as f32) * 25.4
}

fn mm2px(mm: f32, dpi: i32) -> f32 {
    mm * 0.039_370_08 * (dpi.max(1) as f32)
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                if let (Some(h), Some(l)) = (hi, lo) {
                    out.push(((h << 4) | l) as u8);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `Math.round(v * 100.0) / 100.0`（v 是 float）。
fn round2(v: f32) -> f64 {
    ((v as f64) * 100.0).round() / 100.0
}

/// 排版环境。
pub struct Engine {
    pub fonts: FontLib,
    pub rng: Rngs,
    pub fs: FontsSetData,
    pub d: DefaultConfig,
    pub canvas: Canvas,
}

impl Engine {
    fn ctx(&mut self) -> Ctx<'_> {
        Ctx { fonts: &mut self.fonts, rng: &mut self.rng, fs: &self.fs, dpi: self.canvas.dpi }
    }

    /// 画布像素宽高（）。
    fn page_px(&self) -> (f32, f32) {
        let c = &self.canvas;
        let px = |cm: f32| (cm * 10.0 * 0.039_370_08 * c.dpi.max(1) as f32) as i32 as f32;
        if c.landscape { (px(c.height_cm), px(c.width_cm)) } else { (px(c.width_cm), px(c.height_cm)) }
    }
}

/// `/open` 路由解析后的请求参数。
#[derive(Debug, Clone)]
pub struct OpenRequest {
    pub path: String,
    pub process: bool,
    pub page: Option<usize>,
    pub dpi: Option<f32>,
    pub active_tab: usize,
}

/// 桌面宿主可选注册的全页签文件打开钩子（单锁测试/嵌入模式用）。
pub type OpenHandler = Box<dyn FnMut(&mut Doc, &OpenRequest) -> Result<(), String> + Send>;

/// 桌面宿主在 HTTP 监听层注册的无 `doc` 外层锁 `/open` 钩子：使宿主按固定锁序（如 `inner -> doc`）拿锁，彻底根除 AB-BA 死锁。
pub type ExternalOpenHandler = Arc<dyn Fn(&OpenRequest) -> Result<(), String> + Send + Sync>;

/// 底图（文件和不透明度）。
type Bg = (Option<String>, Option<f32>);

/// 撤销、重做的一步。
struct Step {
    items: Vec<Arc<Element>>,
    /// 只有连底图一起换掉的那一步才带。
    bg: Option<Bg>,
}

/// 一页文档（带页签状态与 50 步撤销/重做栈）。
pub struct Doc {
    pub template: Template,
    /// 排版环境；`None` 时新建/改文字框、`/layout` 返回 501。
    pub engine: Option<Engine>,
    /// 当前选中页签序号（0..12，默认 `2 = "表格"`）。非表格页签下按框接口返回 503。
    pub active_tab: usize,
    /// 文档变更版本号：每次修改元素、撤销/重做、切换页签或更新模板时递增，供桌面前端精确增量同步。
    pub revision: u64,
    undo_stack: VecDeque<Step>,
    redo_stack: VecDeque<Step>,
    open_handler: Option<OpenHandler>,
}

impl Default for Doc {
    fn default() -> Self {
        Doc {
            template: Template::default(),
            engine: None,
            active_tab: EXCEL_TAB_INDEX,
            revision: 0,
            undo_stack: VecDeque::new(),
            redo_stack: VecDeque::new(),
            open_handler: None,
        }
    }
}

/// 一次请求的结果：状态码 + JSON。
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub status: u16,
    pub body: Value,
}

fn ok(body: Value) -> Reply {
    Reply { status: 200, body }
}

fn err(status: u16, msg: impl Into<String>) -> Reply {
    Reply { status, body: json!({ "error": msg.into() }) }
}

fn needs_layout(what: &str) -> Reply {
    err(501, format!("{what}需要排版引擎（启动时没有给字体目录）"))
}

/// 去掉首尾 ≤ U+0020 的字符。
fn java_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c <= ' ')
}

fn num(o: &Map<String, Value>, k: &str) -> Option<f64> {
    let v = o.get(k)?;
    v.as_f64()
        .or_else(|| v.as_str()?.trim().parse::<f64>().ok())
        .filter(|n| n.is_finite() && (*n as f32).is_finite())
}

fn check_finite_field(o: &Map<String, Value>, k: &str) -> Result<(), Reply> {
    if let Some(v) = o.get(k) {
        if !v.is_null() && num(o, k).is_none() {
            return Err(err(400, format!("invalid or non-finite numeric field: {k}")));
        }
    }
    Ok(())
}

/// 解析 `/open` 请求参数并校验目标文件存在。
pub fn parse_open_request(method: &str, query: &str, body: &str, active_tab: usize) -> Result<OpenRequest, Reply> {
    if method != "GET" && method != "POST" {
        return Err(err(405, "use GET or POST"));
    }
    let mut path_str: Option<String> = None;
    let mut process = false;
    let mut page: Option<usize> = None;
    let mut dpi: Option<f32> = None;

    for pair in query.split('&').filter(|s| !s.is_empty()) {
        let (raw_k, raw_v) = pair.split_once('=').unwrap_or((pair, ""));
        let k = percent_decode(raw_k);
        let v = percent_decode(raw_v);
        match k.trim() {
            "path" | "file" if !v.trim().is_empty() => path_str = Some(v.trim().to_string()),
            "process" => {
                let lv = v.trim().to_ascii_lowercase();
                process = lv == "1" || lv == "true";
            }
            "page" => page = v.trim().parse::<usize>().ok(),
            "dpi" => dpi = v.trim().parse::<f32>().ok().filter(|n| n.is_finite() && *n > 0.0),
            _ => {}
        }
    }
    if !body.trim().is_empty() {
        if let Ok(Value::Object(o)) = serde_json::from_str::<Value>(body) {
            if path_str.is_none() {
                if let Some(s) = o.get("path").or_else(|| o.get("file")).and_then(Value::as_str) {
                    if !s.trim().is_empty() {
                        path_str = Some(s.trim().to_string());
                    }
                }
            }
            if let Some(pv) = o.get("process") {
                process = pv.as_bool().unwrap_or(false)
                    || pv.as_i64() == Some(1)
                    || pv.as_str().is_some_and(|s| s == "1" || s.eq_ignore_ascii_case("true"));
            }
            if page.is_none() {
                page = num(&o, "page").map(|n| n.max(0.0) as usize);
            }
            if dpi.is_none() {
                dpi = num(&o, "dpi").map(|n| n as f32).filter(|n| *n > 0.0);
            }
        }
    }

    let Some(target_path) = path_str else {
        return Err(err(400, "missing path parameter"));
    };
    let fs_path = std::path::Path::new(&target_path);
    if !fs_path.is_file() {
        return Err(err(404, format!("file not found: {target_path}")));
    }

    Ok(OpenRequest {
        path: target_path,
        process,
        page,
        dpi,
        active_tab,
    })
}

fn percent_decode_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok().and_then(|s| u8::from_str_radix(s, 16).ok());
            if let Some(b) = hex {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Doc {
    /// 带排版环境的文档（默认在 `"表格"` 页签）。
    pub fn with_engine(engine: Engine) -> Doc {
        Doc { engine: Some(engine), ..Doc::default() }
    }

    pub fn dpi(&self) -> i32 {
        self.engine.as_ref().map_or(96, |e| e.canvas.dpi.max(1))
    }

    pub fn bump_revision(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    /// 注册桌面端全页签 `/open` 文件打开回调。
    pub fn set_open_handler(&mut self, handler: OpenHandler) {
        self.open_handler = Some(handler);
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// 现在的元素列表存成一份快照；和 `near` 里一样的元素共用同一份，不再拷贝。
    /// 一页抄好的字、描好的图有几兆，每步都整份拷贝的话 50 步就是几百兆。
    fn snap(items: &[Element], near: Option<&Vec<Arc<Element>>>) -> Vec<Arc<Element>> {
        let near = near.map_or(&[][..], Vec::as_slice);
        // 删掉、插入一个以后，后面的都错开一位：从头对一遍，再从尾对一遍
        let off = near.len() as isize - items.len() as isize;
        items
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let same = |j: isize| usize::try_from(j).ok().and_then(|j| near.get(j)).filter(|a| ***a == *e);
                same(i as isize).or_else(|| same(i as isize + off)).cloned().unwrap_or_else(|| Arc::new(e.clone()))
            })
            .collect()
    }

    /// 换成 `next` 的内容，返回原来的快照。
    fn swap_items(&mut self, next: Step) -> Step {
        let items = Self::snap(&self.template.items, Some(&next.items));
        self.template.items = next.items.into_iter().map(Arc::unwrap_or_clone).collect();
        let t = &mut self.template;
        let bg = next.bg.map(|(img, a)| (std::mem::replace(&mut t.bg_image, img), std::mem::replace(&mut t.bg_alpha, a)));
        Step { items, bg }
    }

    /// 改动元素列表前压一次快照（上限 50 步），并清空重做栈。
    pub fn push_undo(&mut self) {
        self.push_step(None);
    }

    /// 连底图一起换掉之前压快照：撤销时底图也回来。只改元素时用 [`push_undo`](Self::push_undo)，不带底图。
    pub fn push_undo_with_bg(&mut self) {
        self.push_step(Some((self.template.bg_image.clone(), self.template.bg_alpha)));
    }

    fn push_step(&mut self, bg: Option<Bg>) {
        let items = Self::snap(&self.template.items, self.undo_stack.front().map(|s| &s.items));
        self.undo_stack.push_front(Step { items, bg });
        self.redo_stack.clear();
        // 底图一张就有几兆：加起来太大就丢最早的几步，一路扫几十页也不会把内存吃光
        let heavy = |q: &VecDeque<Step>| q.iter().filter_map(|s| s.bg.as_ref()?.0.as_ref()).map(String::len).sum::<usize>() > MAX_UNDO_BG_BYTES;
        while self.undo_stack.len() > MAX_UNDO_STEPS || self.undo_stack.len() > 1 && heavy(&self.undo_stack) {
            self.undo_stack.pop_back();
        }
        self.bump_revision();
    }

    /// 清空撤销栈和重做栈（换了一份新模板以后调用：再撤销不该回到旧元素配新纸张的混合状态）。
    pub fn clear_history(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.bump_revision();
    }

    /// 换掉第 `i` 个元素，分组号跟着旧元素走（编辑、缩放都会重建元素，不能把它丢出组）。
    pub fn put_item(&mut self, i: usize, mut el: Element) {
        if let Some(g) = self.template.items[i].extra.get("group") {
            el.extra.insert("group".into(), g.clone());
        }
        self.template.items[i] = el;
    }

    /// 撤销一步；成功返回 `true`。
    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop_front() else {
            return false;
        };
        let cur = self.swap_items(prev);
        self.redo_stack.push_front(cur);
        while self.redo_stack.len() > MAX_UNDO_STEPS {
            self.redo_stack.pop_back();
        }
        self.bump_revision();
        true
    }

    /// 重做一步（）；成功返回 `true`。
    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop_front() else {
            return false;
        };
        let cur = self.swap_items(next);
        self.undo_stack.push_front(cur);
        while self.undo_stack.len() > MAX_UNDO_STEPS {
            self.undo_stack.pop_back();
        }
        self.bump_revision();
        true
    }

    fn has_canvas(&self) -> bool {
        self.active_tab == EXCEL_TAB_INDEX
    }

    fn no_canvas() -> Reply {
        err(503, "no canvas (switch to the 表格 tab first, or GET /tab?i=2)")
    }

    /// 画布像素宽高：有排版环境时取画布，否则按 A4 竖向。
    fn page_px(&self) -> (f32, f32) {
        match &self.engine {
            Some(e) => e.page_px(),
            None => (793.0, 1122.0),
        }
    }

    /// （供 `GET /doc` 内嵌 `page` 字段使用）。
    fn page(&self) -> Value {
        let dpi = self.dpi();
        let (w, h) = self.page_px();
        json!({ "number": 1, "width": px2mm(w, dpi) as f64, "height": px2mm(h, dpi) as f64 })
    }

    /// （供 `GET /page` 顶层扁平返回；非表格页签返回 `{}`）。
    fn flat_page(&self) -> Value {
        if !self.has_canvas() {
            return json!({});
        }
        let dpi = self.dpi();
        let (w, h) = self.page_px();
        let mut out = Map::new();
        out.insert("width".into(), json!(px2mm(w, dpi) as f64));
        out.insert("height".into(), json!(px2mm(h, dpi) as f64));
        out.insert("elements".into(), json!(self.template.items.len()));
        for el in &self.template.items {
            if el.kind() == ElementKind::Text {
                if let Some(pi) = &el.page_info {
                    for k in ["fontSize", "lineGap", "space", "lineGapOffset"] {
                        if let Some(v) = pi.get(k).and_then(Value::as_f64) {
                            out.insert(k.into(), json!((v as f32) as f64));
                        }
                    }
                    break;
                }
            }
        }
        Value::Object(out)
    }

    /// 归一化后的元素宽高均为画布像素（表格取列宽/行高之和），统一用 `px2mm` 转毫米。
    fn summary(&self, id: Option<usize>, el: &Element) -> Value {
        let dpi = self.dpi();
        let mut o = Map::new();
        if let Some(id) = id {
            o.insert("id".into(), json!(id));
        }
        o.insert("type".into(), json!(el.kind_name.clone().unwrap_or_default()));
        o.insert("name".into(), json!(el.name.clone().unwrap_or_default()));
        o.insert("x".into(), json!(round2(px2mm(el.x as f32, dpi))));
        o.insert("y".into(), json!(round2(px2mm(el.y as f32, dpi))));
        let dims_px = match (el.width(), el.height()) {
            (Some(w), Some(h)) => Some((w as f32, h as f32)),
            _ if el.kind() == ElementKind::Sheet => {
                let sum_arr = |k: &str| -> f32 {
                    el.extra
                        .get(k)
                        .and_then(Value::as_array)
                        .map(|a| a.iter().fold(0.0_f32, |acc, v| acc + v.as_f64().unwrap_or(0.0) as f32))
                        .unwrap_or(0.0)
                };
                Some((sum_arr("cellWidth"), sum_arr("cellHeight")))
            }
            _ => None,
        };
        if let Some((w_px, h_px)) = dims_px {
            o.insert("width".into(), json!(round2(px2mm(w_px, dpi))));
            o.insert("height".into(), json!(round2(px2mm(h_px, dpi))));
        }
        o.insert("rotation".into(), json!(round2((el.rotation.unwrap_or(0.0) as f32).to_degrees())));
        match el.kind() {
            ElementKind::Text => {
                o.insert("text".into(), json!(el.text().unwrap_or("")));
                if let Some(pi) = &el.page_info {
                    for (k, src) in [("size", "lineGap"), ("space", "space"), ("lineGapOffset", "lineGapOffset")] {
                        if let Some(v) = pi.get(src) {
                            o.insert(k.into(), v.clone());
                        }
                    }
                    o.insert("font".into(), pi.get("fontPath").cloned().filter(|v| !v.is_null()).unwrap_or(json!([])));
                }
            }
            ElementKind::Formula => {
                o.insert("latex".into(), json!(el.latex().unwrap_or("")));
                o.insert("sizeMm".into(), json!(el.size_mm()));
            }
            _ => {}
        }
        Value::Object(o)
    }

    fn summaries(&self) -> Value {
        Value::Array(self.template.items.iter().enumerate().map(|(i, e)| self.summary(Some(i), e)).collect())
    }

    /// + `b(JSONObject)`：把模板格式元素补全默认字段、转 float 精度、重算矢量像素包围盒与表格每格宽高。
    pub fn normalize_element(&mut self, mut el: Element) -> Result<Element, String> {
        let kind = el.kind();
        if let ElementKind::Other(t) = kind {
            return Err(format!("unknown element type: {t}"));
        }
        let dpi = self.dpi();
        let opt_locked = el.extra.get("locked").and_then(Value::as_bool).filter(|&b| b);
        let opt_group = el.extra.get("group").and_then(Value::as_i64);
        let opt_write_text = el.extra.get("writeText").and_then(Value::as_bool).filter(|&b| b);
        let opt_red_only = el.extra.get("redOnly").and_then(Value::as_bool);
        let opt_max_width_mm = el
            .extra
            .get("maxWidthMm")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0 && (*v as f32).is_finite());
        let opt_all_row_heights = el.extra.get("allRowHeights").filter(|v| v.is_array()).cloned();
        let opt_all_cell_range = el.extra.get("allCellRange").filter(|v| v.is_array()).cloned();
        let opt_all_infos = el.extra.get("allInfos").filter(|v| v.is_array()).cloned();

        let xf = el.x as f32;
        let yf = el.y as f32;
        let rot = 0.0_f32 + el.rotation.unwrap_or(0.0) as f32;
        if !xf.is_finite() || !yf.is_finite() || !rot.is_finite() {
            return Err("non-finite element position or rotation".into());
        }
        el.name = Some(el.name.unwrap_or_default());
        el.x = xf as f64;
        el.y = yf as f64;
        el.rotation = Some(rot as f64);

        let d = self.engine.as_ref().map(|eng| eng.d.clone()).unwrap_or_default();
        let mut pi: PageInfo = match el.page_info.take() {
            Some(v) if !v.is_null() => from_value_with(v, PageInfo::defaults(&d)).map_err(|e| e.to_string())?,
            _ => PageInfo::defaults(&d),
        };
        if let Some(eng) = &mut self.engine {
            if let Some(fp) = &pi.font_path {
                pi.font_path = Some(eng.fonts.resolve_missing(fp));
            }
        }

        match kind {
            ElementKind::Text => {
                let w = el.width().unwrap_or(0.0) as f32;
                let h = el.height().unwrap_or(0.0) as f32;
                if !w.is_finite() || !h.is_finite() {
                    return Err("non-finite text dimensions".into());
                }
                pi.page_width = px2mm(w + 1.0, dpi);
                pi.page_height = px2mm(h + 1.0, dpi);
                let text = el.text().unwrap_or("").to_string();
                let fmt: WordContentFormat = match el.content_format(&d) {
                    Some(Ok(f)) => f,
                    _ => WordContentFormat::defaults(&d),
                };
                let fmt_str = serde_json::to_string(&fmt).unwrap_or_else(|_| "{}".into());
                let mut clean = Map::new();
                clean.insert("width".into(), json!(w as f64));
                clean.insert("height".into(), json!(h as f64));
                clean.insert("text".into(), json!(text));
                clean.insert("contentFormat".into(), json!(fmt_str));
                if let Some(mw) = opt_max_width_mm {
                    clean.insert("maxWidthMm".into(), json!(mw));
                }
                el.extra = clean;
            }
            ElementKind::Vector => {
                let shape = el.extra.get("shape").and_then(Value::as_str).unwrap_or("polyline").to_string();
                let closed = el.extra.get("closed").and_then(Value::as_bool).unwrap_or(false);
                let lw_f = el.extra.get("lineWidth").and_then(Value::as_f64).unwrap_or(0.4) as f32;
                let lw = if lw_f.is_finite() && lw_f >= 0.0 { lw_f as f64 } else { 0.4 };
                let read_seg = |v: Option<&Value>| -> Vec<[f64; 2]> {
                    v.and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|pt| {
                            let arr = pt.as_array()?;
                            if arr.len() < 2 {
                                return None;
                            }
                            let x = arr[0].as_f64()?;
                            let y = arr[1].as_f64()?;
                            if !(x as f32).is_finite() || !(y as f32).is_finite() {
                                return None;
                            }
                            Some([x, y])
                        })
                        .collect()
                };
                let pts = read_seg(el.extra.get("pts"));
                let polys: Vec<Vec<[f64; 2]>> = el
                    .extra
                    .get("polys")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|seg| read_seg(Some(seg)))
                    .filter(|seg| !seg.is_empty())
                    .collect();
                let mut x0 = f64::MAX;
                let mut y0 = f64::MAX;
                let mut x1 = f64::MIN;
                let mut y1 = f64::MIN;
                for seg in polys.iter().chain(std::iter::once(&pts).filter(|s| !s.is_empty())) {
                    for p in seg {
                        if p[0] < x0 { x0 = p[0]; }
                        if p[1] < y0 { y0 = p[1]; }
                        if p[0] > x1 { x1 = p[0]; }
                        if p[1] > y1 { y1 = p[1]; }
                    }
                }
                let (w_px, h_px) = if x1 >= x0 {
                    (mm2px((x1 - x0) as f32, dpi) as f64, mm2px((y1 - y0) as f32, dpi) as f64)
                } else {
                    (0.0, 0.0)
                };
                let mut clean = Map::new();
                clean.insert("shape".into(), json!(shape));
                clean.insert("closed".into(), json!(closed));
                clean.insert("lineWidth".into(), json!(lw));
                clean.insert("width".into(), json!(w_px));
                clean.insert("height".into(), json!(h_px));
                if !pts.is_empty() {
                    clean.insert("pts".into(), json!(pts));
                }
                if !polys.is_empty() {
                    clean.insert("polys".into(), json!(polys));
                }
                el.extra = clean;
            }
            ElementKind::Flow => {
                let wf = el.width().unwrap_or(0.0) as f32;
                let hf = el.height().unwrap_or(0.0) as f32;
                let sf = el.extra.get("scale").and_then(Value::as_f64).unwrap_or(1.0) as f32;
                if !wf.is_finite() || !hf.is_finite() || !sf.is_finite() || sf <= 0.0 {
                    return Err("non-finite or invalid flow dimensions/scale".into());
                }
                let mut w_px = wf as f64;
                let mut h_px = hf as f64;
                let scale = sf as f64;
                let raw_diag = el.extra.get("diagram").and_then(Value::as_str).unwrap_or("");
                let diag_str = if raw_diag.is_empty() {
                    String::new()
                } else {
                    let diag = Diagram::from_json(raw_diag);
                    if w_px == 0.0 && h_px == 0.0 {
                        let [bw, bh] = diag.bounds();
                        let cw = mm2px(bw as f32 * scale as f32, dpi);
                        let ch = mm2px(bh as f32 * scale as f32, dpi);
                        if cw.is_finite() && ch.is_finite() {
                            w_px = cw as f64;
                            h_px = ch as f64;
                        }
                    }
                    diag.to_json()
                };
                let mut clean = Map::new();
                clean.insert("width".into(), json!(w_px));
                clean.insert("height".into(), json!(h_px));
                clean.insert("scale".into(), json!(scale));
                clean.insert("diagram".into(), json!(diag_str));
                if opt_write_text.is_some() {
                    clean.insert("writeText".into(), json!(true));
                }
                el.extra = clean;
            }
            ElementKind::Formula => {
                if let Some(raw_sm) = el.extra.get("sizeMm") {
                    match raw_sm.as_f64() {
                        Some(v) if v.is_finite() && (v as f32).is_finite() && v > 0.0 => {}
                        _ => return Err("non-finite or invalid formula dimensions/sizeMm".into()),
                    }
                }
                let latex = el.latex().unwrap_or("").to_string();
                let size_mm = el.size_mm();
                let wf = el.width().unwrap_or(0.0) as f32;
                let hf = el.height().unwrap_or(0.0) as f32;
                if !size_mm.is_finite() || !(size_mm as f32).is_finite() || size_mm <= 0.0 || !wf.is_finite() || !hf.is_finite() {
                    return Err("non-finite or invalid formula dimensions/sizeMm".into());
                }
                let mut w_px = wf as f64;
                let mut h_px = hf as f64;
                if w_px == 0.0 && h_px == 0.0 && !latex.is_empty() {
                    if let Ok(f) = bh_formula::outline_mm(&latex, size_mm) {
                        let cw = mm2px(f.width as f32, dpi);
                        let ch = mm2px(f.height as f32, dpi);
                        if cw.is_finite() && ch.is_finite() {
                            w_px = cw as f64;
                            h_px = ch as f64;
                        }
                    }
                }
                let mut clean = Map::new();
                clean.insert("width".into(), json!(w_px));
                clean.insert("height".into(), json!(h_px));
                clean.insert("latex".into(), json!(latex));
                clean.insert("sizeMm".into(), json!(size_mm));
                for k in ["hand", "handFont", "wobble"] {
                    if let Some(v) = el.extra.get(k) {
                        clean.insert(k.into(), v.clone());
                    }
                }
                el.extra = clean;
            }
            ElementKind::Sheet => {
                let data: Vec<Vec<Option<String>>> = el
                    .extra
                    .get("data")
                    .and_then(Value::as_array)
                    .map(|rows| {
                        rows.iter()
                            .map(|r| r.as_array().map(|c| c.iter().map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default())
                            .collect()
                    })
                    .unwrap_or_default();
                let nrow = el.extra.get("row").and_then(Value::as_i64).map(|v| v.max(0) as usize).unwrap_or(data.len());
                let ncol = el
                    .extra
                    .get("col")
                    .and_then(Value::as_i64)
                    .map(|v| v.max(0) as usize)
                    .unwrap_or_else(|| data.iter().map(Vec::len).max().unwrap_or(0));
                if nrow > 512 || ncol > 256 || nrow.saturating_mul(ncol) > 20_000 {
                    return Err("表格太大：最多 512 行、256 列、2 万格。行数多的在「每页行数」里填个数，分页放".into());
                }
                let widths_in: Vec<f32> = el
                    .extra
                    .get("cellWidth")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().map(|v| v.as_f64().unwrap_or(0.0) as f32).collect())
                    .unwrap_or_default();
                let heights_in: Vec<f32> = el
                    .extra
                    .get("cellHeight")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().map(|v| v.as_f64().unwrap_or(0.0) as f32).collect())
                    .unwrap_or_default();
                let cell_w: Vec<f32> = (0..ncol)
                    .map(|c| widths_in.get(c).copied().filter(|w| w.is_finite() && *w > 0.0).unwrap_or(50.0))
                    .collect();
                let cell_h: Vec<f32> = (0..nrow)
                    .map(|r| heights_in.get(r).copied().filter(|h| h.is_finite() && *h > 0.0).unwrap_or(30.0))
                    .collect();

                #[derive(Clone, Copy)]
                struct Rng { fc: usize, lc: usize, fr: usize, lr: usize }
                let cells = ncol * nrow;
                // 合并块不会比格子还多：多出来的条目一定是重复或互相压着的，直接拒绝（以前条数不限，下面的计算是格子数 × 条数，持着文档锁算很久）
                let raw_ranges = el.extra.get("cellRange").and_then(Value::as_array);
                if raw_ranges.is_some_and(|a| a.len() > cells.max(1)) {
                    return Err("too many cellRange entries (more than cells)".into());
                }
                let ranges: Vec<Rng> = raw_ranges
                    .into_iter()
                    .flatten()
                    .map(|r| {
                        let gi = |k: &str| r.get(k).and_then(Value::as_i64).unwrap_or(0).clamp(0, 65_535) as usize;
                        let fc = gi("firstCol");
                        let lc = gi("lastCol").max(fc);
                        let fr = gi("firstRow");
                        let lr = gi("lastRow").max(fr);
                        Rng { fc, lc, fr, lr }
                    })
                    .collect();

                let mut infos: Vec<Vec<PageInfo>> = vec![vec![pi.clone(); nrow]; ncol];
                if let Some(arr) = el.extra.get("infos").and_then(Value::as_array) {
                    for (c, col_val) in arr.iter().enumerate().take(ncol) {
                        for (r, v) in col_val.as_array().into_iter().flatten().enumerate().take(nrow) {
                            infos[c][r] = from_value_with(v.clone(), PageInfo::defaults(&d)).map_err(|e| e.to_string())?;
                        }
                    }
                }
                if let Some(eng) = &mut self.engine {
                    for col in &mut infos {
                        for cell_pi in col {
                            if let Some(fp) = &cell_pi.font_path {
                                cell_pi.font_path = Some(eng.fonts.resolve_missing(fp));
                            }
                        }
                    }
                }
                // 先建「格子 → 所在合并块」的表（同一格落在几块里时取最前面那块，和逐条查找一样）。
                // 只填格子范围内的部分；合并块正常不重叠，总共要填的格子数超过格子总数的 4 倍就说明压得一塌糊涂，后面的块不再填
                let mut owner: Vec<Option<u32>> = vec![None; cells];
                let mut budget = cells.saturating_mul(4);
                // 没有格子（0 行或 0 列）时什么都不填，免得下标越界
                'fill: for (ri, m) in ranges.iter().enumerate().filter(|_| cells > 0) {
                    for c in m.fc..=m.lc.min(ncol.saturating_sub(1)) {
                        for r in m.fr..=m.lr.min(nrow.saturating_sub(1)) {
                            if budget == 0 {
                                break 'fill;
                            }
                            budget -= 1;
                            let slot = &mut owner[c * nrow + r];
                            if slot.is_none() {
                                *slot = Some(ri as u32);
                            }
                        }
                    }
                }
                for col in 0..ncol {
                    for row in 0..nrow {
                        let m = owner[col * nrow + row].map(|ri| ranges[ri as usize]);
                        let (ac, ar) = m.map_or((col, row), |m| (m.fc, m.fr));
                        let has_text = data.get(ar).and_then(|r| r.get(ac)).and_then(|v| v.as_ref()).is_some();
                        if has_text && ac < ncol && ar < nrow {
                            let (nc, nr) = m.map_or((1, 1), |m| {
                                (
                                    m.lc.saturating_sub(m.fc).saturating_add(1),
                                    m.lr.saturating_sub(m.fr).saturating_add(1),
                                )
                            });
                            let mut w = 0.0_f32;
                            for &cw in &cell_w[ac..ac.saturating_add(nc).min(ncol)] {
                                w += cw;
                            }
                            let mut h = 0.0_f32;
                            for &ch in &cell_h[ar..ar.saturating_add(nr).min(nrow)] {
                                h += ch;
                            }
                            infos[ac][ar].page_width = px2mm(w, dpi);
                            infos[ac][ar].page_height = px2mm(h, dpi);
                        }
                    }
                }
                let range_json: Vec<Value> = ranges
                    .iter()
                    .map(|m| json!({ "firstCol": m.fc, "lastCol": m.lc, "firstRow": m.fr, "lastRow": m.lr }))
                    .collect();
                let page_line_num = el.extra.get("pageLineNum").and_then(Value::as_i64).unwrap_or(0);
                let page_index = el.extra.get("pageIndex").and_then(Value::as_i64).unwrap_or(0);
                let output_border = el.extra.get("outputBorder").and_then(Value::as_bool).unwrap_or(false);
                let all_data = el.extra.get("allData").filter(|v| v.is_array()).cloned();

                let mut clean = Map::new();
                clean.insert("col".into(), json!(ncol));
                clean.insert("row".into(), json!(nrow));
                clean.insert("cellWidth".into(), serde_json::to_value(&cell_w).unwrap_or(json!([])));
                clean.insert("cellHeight".into(), serde_json::to_value(&cell_h).unwrap_or(json!([])));
                clean.insert("data".into(), serde_json::to_value(&data).unwrap_or(json!([])));
                clean.insert("cellRange".into(), Value::Array(range_json));
                clean.insert("infos".into(), serde_json::to_value(&infos).unwrap_or(json!([])));
                if let Some(ad) = all_data {
                    clean.insert("allData".into(), ad);
                }
                if let Some(arh) = opt_all_row_heights {
                    clean.insert("allRowHeights".into(), arh);
                }
                if let Some(acr) = opt_all_cell_range {
                    clean.insert("allCellRange".into(), acr);
                }
                if let Some(ai) = opt_all_infos {
                    clean.insert("allInfos".into(), ai);
                }
                clean.insert("pageLineNum".into(), json!(page_line_num));
                clean.insert("pageIndex".into(), json!(page_index));
                clean.insert("outputBorder".into(), json!(output_border));
                if let Some(ro) = opt_red_only {
                    clean.insert("redOnly".into(), json!(ro));
                }
                el.extra = clean;
            }
            ElementKind::Other(_) => unreachable!(),
        }

        if opt_locked.is_some() {
            el.extra.insert("locked".into(), json!(true));
        }
        if let Some(g) = opt_group {
            el.extra.insert("group".into(), json!(g));
        }
        el.page_info = serde_json::to_value(&pi).ok();
        Ok(el)
    }

    fn switch_tab(&mut self, method: &str, query: &str, body: &str) -> Reply {
        if method != "GET" && method != "POST" {
            return err(405, "use GET or POST");
        }
        let mut target: Option<usize> = None;
        for pair in query.split('&').filter(|s| !s.is_empty()) {
            if let Some(val) = pair.strip_prefix("i=").or_else(|| pair.strip_prefix("index=")) {
                match percent_decode(val).trim().parse::<usize>() {
                    Ok(idx) => target = Some(idx),
                    Err(_) => return err(400, format!("invalid tab index: {val}")),
                }
            } else if let Some(val) = pair.strip_prefix("name=").or_else(|| pair.strip_prefix("tab=")) {
                let decoded = percent_decode(val);
                let trimmed = decoded.trim();
                match TAB_NAMES.iter().position(|&n| n == trimmed) {
                    Some(idx) => target = Some(idx),
                    None => return err(400, format!("unknown tab name: {trimmed}")),
                }
            }
        }
        if target.is_none() && !body.trim().is_empty() {
            if let Ok(Value::Object(o)) = serde_json::from_str::<Value>(body) {
                if let Some(v) = num(&o, "index").or_else(|| num(&o, "i")) {
                    if v < 0.0 || v.fract() != 0.0 {
                        return err(400, format!("invalid tab index: {v}"));
                    }
                    target = Some(v as usize);
                } else if let Some(name) = o.get("tab").or_else(|| o.get("name")).and_then(Value::as_str) {
                    let trimmed = name.trim();
                    match TAB_NAMES.iter().position(|&n| n == trimmed) {
                        Some(idx) => target = Some(idx),
                        None => return err(400, format!("unknown tab name: {trimmed}")),
                    }
                }
            }
        }
        if let Some(idx) = target {
            if idx >= TAB_NAMES.len() {
                return err(400, format!("tab index {idx} out of range (0..{})", TAB_NAMES.len() - 1));
            }
            if self.active_tab != idx {
                self.active_tab = idx;
                self.bump_revision();
            }
        }
        ok(json!({
            "ok": true,
            "index": self.active_tab,
            "tab": TAB_NAMES[self.active_tab],
            "revision": self.revision,
        }))
    }

    /// `GET/POST /open?path=...&process=1` 在当前激活页签打开指定文件，
    /// `process=1` 时立即执行排版/刀路处理。
    fn open_file(&mut self, method: &str, query: &str, body: &str) -> Reply {
        let req = match parse_open_request(method, query, body, self.active_tab) {
            Ok(r) => r,
            Err(rep) => return rep,
        };
        let fs_path = std::path::Path::new(&req.path);

        if self.open_handler.is_some() {
            struct RestoreOpenHandler<'a> {
                doc: &'a mut Doc,
                handler: Option<OpenHandler>,
            }
            impl Drop for RestoreOpenHandler<'_> {
                fn drop(&mut self) {
                    if let Some(h) = self.handler.take() {
                        self.doc.open_handler = Some(h);
                    }
                }
            }
            let mut h = self.open_handler.take().unwrap();
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| h(self, &req)));
            let guard = RestoreOpenHandler { doc: self, handler: Some(h) };
            drop(guard);
            return match res {
                Ok(Ok(())) => {
                    self.bump_revision();
                    ok(json!({ "ok": true, "path": req.path, "process": req.process }))
                }
                Ok(Err(msg)) => err(400, msg),
                Err(_) => err(500, "open handler panicked"),
            };
        }

        // 无宿主钩子时的独立 `bh-api` 默认行为：支持在表格页打开 `.json` 排版模板、位图底图或 PDF 底图（静默按 200 DPI 光栅化，绝不弹窗卡死）。
        let ext = fs_path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if self.active_tab == EXCEL_TAB_INDEX {
            match ext.as_str() {
                "json" => {
                    let text = match std::fs::read_to_string(fs_path) {
                        Ok(t) => t,
                        Err(e) => return err(400, format!("读取模板失败：{e}")),
                    };
                    let mut tpl: Template = match serde_json::from_str(&text) {
                        Ok(t) => t,
                        Err(e) => return err(400, format!("解析模板 JSON 失败：{e}")),
                    };
                    if let Some(eng) = &mut self.engine {
                        if let Some(w) = tpl.width.filter(|v| v.is_finite() && *v > 0.0) {
                            eng.canvas.width_cm = w as f32;
                        }
                        if let Some(h) = tpl.height.filter(|v| v.is_finite() && *v > 0.0) {
                            eng.canvas.height_cm = h as f32;
                        }
                        if let Some(ori) = tpl.orientation {
                            eng.canvas.landscape = ori == 1;
                        }
                    }
                    let mut norm = Vec::with_capacity(tpl.items.len());
                    for (i, el) in tpl.items.into_iter().enumerate() {
                        match self.normalize_element(el) {
                            Ok(n) => norm.push(n),
                            Err(e) => return err(400, format!("element {i}: {e}")),
                        }
                    }
                    tpl.items = norm;
                    self.push_undo();
                    self.template = tpl;
                }
                "png" | "jpg" | "jpeg" | "bmp" | "gif" | "webp" => {
                    let bytes = match std::fs::read(fs_path) {
                        Ok(b) => b,
                        Err(e) => return err(400, format!("读取底图失败：{e}")),
                    };
                    use base64::Engine as _;
                    self.template.bg_image = Some(base64::engine::general_purpose::STANDARD.encode(&bytes));
                    if self.template.bg_alpha.is_none() {
                        self.template.bg_alpha = Some(0.45);
                    }
                    self.bump_revision();
                }
                "pdf" => {
                    let bytes = match std::fs::read(fs_path) {
                        Ok(b) => b,
                        Err(e) => return err(400, format!("读取 PDF 失败：{e}")),
                    };
                    let render_dpi = req.dpi.unwrap_or(200.0).clamp(36.0, 600.0);
                    let pg = req.page.unwrap_or(0);
                    let rendered = match bh_image::pdf::render_pdf_page(&bytes, pg, render_dpi, self.dpi(), 4000) {
                        Ok(r) => r,
                        Err(e) => return err(400, format!("渲染 PDF 失败：{e}")),
                    };
                    let png = match rendered.png() {
                        Ok(b) => b,
                        Err(e) => return err(400, e.to_string()),
                    };
                    use base64::Engine as _;
                    // 直接保存全彩 RGB PNG 字节，保留 PDF 底图上的纯红定位锚点像素供表格自动对齐识别
                    self.template.bg_image = Some(base64::engine::general_purpose::STANDARD.encode(png));
                    if self.template.bg_alpha.is_none() {
                        self.template.bg_alpha = Some(0.45);
                    }
                    self.bump_revision();
                }
                _ => {
                    return err(400, format!("unsupported file extension .{ext} in standalone bh-api Excel tab"));
                }
            }
            if req.process {
                let old_items = std::mem::take(&mut self.template.items);
                let mut rebuilt = Vec::with_capacity(old_items.len());
                for el in old_items {
                    match self.normalize_element(el) {
                        Ok(n) => rebuilt.push(n),
                        Err(e) => return err(400, e),
                    }
                }
                self.template.items = rebuilt;
                self.bump_revision();
            }
            return ok(json!({ "ok": true, "path": req.path, "process": req.process }));
        }

        // 其他页签在独立无界面模式下校验文件存在后记录 revision 并返回成功
        self.bump_revision();
        ok(json!({ "ok": true, "path": req.path, "process": req.process }))
    }

    fn ui_status(&self) -> Reply {
        ok(json!({
            "ok": true,
            "tabEnabled": true,
            "tab": TAB_NAMES[self.active_tab],
            "tabIndex": self.active_tab,
            "tabCount": TAB_NAMES.len(),
            "elements": if self.has_canvas() { self.template.items.len() } else { 0 },
            "canUndo": self.can_undo(),
            "canRedo": self.can_redo(),
            "revision": self.revision,
        }))
    }

    /// `GET /addElement?kind=text|rect&...` 清空画布后放一个基线元素。
    fn add_baseline_element(&mut self, query: &str) -> Reply {
        if !self.has_canvas() {
            return Self::no_canvas();
        }
        let mut q = Map::new();
        for pair in query.split('&').filter(|s| !s.is_empty()) {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            q.insert(percent_decode(k), Value::String(percent_decode(v)));
        }
        let kind = q.get("kind").and_then(Value::as_str).unwrap_or("rect").to_ascii_lowercase();
        let name = q.get("name").and_then(Value::as_str).unwrap_or("基线元素").to_string();
        let text = q.get("text").and_then(Value::as_str).unwrap_or("Abc123").to_string();
        let x = num(&q, "x").unwrap_or(20.0);
        let y = num(&q, "y").unwrap_or(20.0);
        let size = num(&q, "size").unwrap_or(8.0);
        let w = num(&q, "w").unwrap_or(60.0);
        let h = num(&q, "h").unwrap_or(30.0);

        if kind == "text" {
            let mut it = Map::new();
            it.insert("name".into(), json!(name));
            it.insert("text".into(), json!(text));
            let dpi = self.dpi();
            it.insert("x".into(), json!(px2mm(x as f32, dpi) as f64));
            it.insert("y".into(), json!(px2mm(y as f32, dpi) as f64));
            it.insert("size".into(), json!(size));
            // `kind=text` 默认宽 210mm、行距增量 0
            it.insert("width".into(), json!(num(&q, "width").unwrap_or(210.0)));
            it.insert("lineGapOffset".into(), json!(num(&q, "lineGapOffset").unwrap_or(0.0)));
            match self.new_text(&it, None) {
                Ok(Some(el)) => {
                    self.push_undo();
                    self.template.items = vec![el];
                    ok(json!({ "ok": true, "kind": "text", "result": "ok", "elements": 1 }))
                }
                Ok(None) => err(400, "text is empty"),
                Err(r) => r,
            }
        } else {
            let raw = json!({
                "type": "vector",
                "name": name,
                "x": x,
                "y": y,
                "rotation": 0.0,
                "shape": "rect",
                "closed": true,
                "lineWidth": 0.4,
                "width": w,
                "height": h,
                "pts": [[0.0, 0.0], [w, 0.0], [w, h], [0.0, h]],
            });
            match serde_json::from_value::<Element>(raw).map_err(|e| e.to_string()).and_then(|el| self.normalize_element(el)) {
                Ok(el) => {
                    self.push_undo();
                    self.template.items = vec![el];
                    ok(json!({ "ok": true, "kind": "rect", "elements": 1 }))
                }
                Err(e) => err(400, e),
            }
        }
    }

    /// 处理一个请求。`path` 可以带查询串与 `#fragment`。
    pub fn handle(&mut self, method: &str, path: &str, body: &str) -> Reply {
        let path_no_frag = path.split_once('#').map_or(path, |(p, _)| p);
        let (raw_route, query) = path_no_frag.split_once('?').unwrap_or((path_no_frag, ""));
        let decoded_route = percent_decode_path(raw_route);
        let route = decoded_route.trim_end_matches('/');
        let m = method.to_ascii_uppercase();
        match (m.as_str(), route) {
            ("GET", "/ping") => ok(json!({
                "ok": true,
                "elements": if self.has_canvas() { self.template.items.len() } else { 0 },
            })),
            ("GET", "/ui") => self.ui_status(),
            (_, "/tab") => self.switch_tab(&m, query, body),
            (_, "/open") => self.open_file(&m, query, body),
            ("GET" | "POST", "/addElement") => self.add_baseline_element(query),
            ("POST", "/undo") => {
                if !self.has_canvas() {
                    return Self::no_canvas();
                }
                let changed = self.undo();
                ok(json!({
                    "ok": changed,
                    "elements": self.template.items.len(),
                    "canUndo": self.can_undo(),
                    "canRedo": self.can_redo(),
                }))
            }
            (_, "/undo") => err(405, "use POST"),
            ("POST", "/redo") => {
                if !self.has_canvas() {
                    return Self::no_canvas();
                }
                let changed = self.redo();
                ok(json!({
                    "ok": changed,
                    "elements": self.template.items.len(),
                    "canUndo": self.can_undo(),
                    "canRedo": self.can_redo(),
                }))
            }
            (_, "/redo") => err(405, "use POST"),
            ("GET", "/doc") => {
                if !self.has_canvas() {
                    return Self::no_canvas();
                }
                ok(json!({ "pages": 1, "page": self.page(), "boxes": self.summaries() }))
            }
            ("GET", "/page") => ok(self.flat_page()),
            ("GET", "/page/1") | ("GET", "/boxes") => {
                if !self.has_canvas() {
                    return Self::no_canvas();
                }
                ok(self.summaries())
            }
            (_, r) if r.starts_with("/page/") => err(404, "only page 1 exists"),
            ("GET", "/elements") => {
                if !self.has_canvas() {
                    return ok(json!([]));
                }
                ok(serde_json::to_value(&self.template.items).unwrap_or(json!([])))
            }
            ("POST", "/elements") => {
                if !self.has_canvas() {
                    return Self::no_canvas();
                }
                self.replace(body)
            }
            (_, "/elements") => err(405, "use GET or POST"),
            ("POST", "/boxes") => {
                if !self.has_canvas() {
                    return Self::no_canvas();
                }
                self.add(body)
            }
            (_, "/boxes") => err(405, "use POST"),
            ("POST", "/layout") => {
                if !self.has_canvas() {
                    return Self::no_canvas();
                }
                self.layout(body)
            }
            (_, "/layout") => err(405, "use POST"),
            (_, r) if r == "/box" || r.starts_with("/box/") => {
                if !self.has_canvas() {
                    return Self::no_canvas();
                }
                self.box_op(&m, r, body)
            }
            _ => err(404, format!("no route {route}")),
        }
    }

    fn replace(&mut self, body: &str) -> Reply {
        let raw_items: Vec<Element> = match serde_json::from_str::<Value>(body) {
            Ok(Value::Array(a)) => match a.into_iter().map(serde_json::from_value).collect::<Result<Vec<Element>, _>>() {
                Ok(v) => v,
                Err(e) => return err(400, format!("element: {e}")),
            },
            _ => return err(400, "body is not a JSON array"),
        };
        let mut items = Vec::with_capacity(raw_items.len());
        for (i, el) in raw_items.into_iter().enumerate() {
            match self.normalize_element(el) {
                Ok(n) => items.push(n),
                Err(e) => return err(400, format!("element {i}: {e}")),
            }
        }
        self.push_undo();
        self.template.items = items;
        ok(json!({ "ok": true, "elements": self.template.items.len() }))
    }

    /// 按参数新建文字框；`base` 非空时以它的排版参数、段落格式、位置宽度、旋转为底。
    /// 文字为空（或一个字都排不出来）返回 `Ok(None)`；没有排版环境返回 Err(501)。
    fn new_text(&mut self, it: &Map<String, Value>, base: Option<&Element>) -> Result<Option<Element>, Reply> {
        let dpi = self.dpi();
        let page_h = px2mm(self.page_px().1, dpi);
        let Some(eng) = self.engine.as_mut() else {
            return Err(needs_layout("文字框"));
        };
        let text = match it.get("text") {
            Some(v) => v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()),
            None => base.and_then(Element::text).unwrap_or("").to_string(),
        };
        if java_trim(&text).is_empty() {
            return Ok(None);
        }
        let d = &eng.d;
        let mut pi = match base {
            Some(b) => {
                let mut p: PageInfo = match &b.page_info {
                    Some(v) => from_value_with(v.clone(), PageInfo::defaults(d)).map_err(|e| err(400, e.to_string()))?,
                    None => PageInfo::defaults(d),
                };
                // 载入时 ) 已把缺的字体换成替代字体
                if let Some(n) = &p.font_path {
                    p.font_path = Some(eng.fonts.resolve_missing(n));
                }
                p
            }
            None => {
                // 与文字窗口新建时一致：字体大小 8、文字间隔 1、行间隔 1，默认字体（字体目录里第一个）
                let mut p = PageInfo::defaults(d);
                p.line_gap = 8.0;
                p.space = 1.0;
                p.line_gap_offset = 1.0;
                p.font_path = eng.fonts.file_names().next().map(|n| vec![n]);
                p.font_chance = Some(vec![1; p.font_path.as_ref().map_or(1, Vec::len)]);
                p
            }
        };
        for k in ["size", "space", "lineGapOffset", "x", "y", "width", "rotation"] {
            check_finite_field(it, k)?;
        }
        if let Some(v) = num(it, "size") {
            if !v.is_finite() || v <= 0.0 {
                return Err(err(400, "size must be positive"));
            }
            pi.line_gap = v as f32;
        }
        if let Some(v) = num(it, "space") {
            if v.is_finite() {
                pi.space = v as f32;
            }
        }
        if let Some(v) = num(it, "lineGapOffset") {
            if v.is_finite() {
                pi.line_gap_offset = v as f32;
            }
        }
        if let Some(f) = it.get("font") {
            let names: Vec<String> = match f {
                Value::Array(a) => a.iter().map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())).collect(),
                Value::String(s) => vec![s.clone()],
                other => vec![other.to_string()],
            };
            if !names.is_empty() {
                let mut chances = vec![1; names.len()];
                if let Some(Value::Array(ca)) = it.get("chance").or_else(|| it.get("fontChance")) {
                    for (idx, cv) in ca.iter().take(names.len()).enumerate() {
                        if let Some(iv) = cv.as_i64().or_else(|| cv.as_str().and_then(|s| s.trim().parse::<i64>().ok())) {
                            chances[idx] = (iv as i32).max(0);
                        }
                    }
                }
                pi.font_chance = Some(chances);
                pi.font_path = Some(names);
            }
        }
        let name = match it.get("name") {
            Some(Value::String(s)) => s.clone(),
            Some(v) if !v.is_null() => v.to_string(),
            _ => base.and_then(|b| b.name.clone()).unwrap_or_else(|| "接口文字".into()),
        };
        pi.name = Some(name.clone());
        let x_mm = num(it, "x").map(|v| v as f32).unwrap_or_else(|| base.map_or(15.0, |b| px2mm(b.x as f32, dpi)));
        let y_mm = num(it, "y").map(|v| v as f32).unwrap_or_else(|| base.map_or(15.0, |b| px2mm(b.y as f32, dpi)));
        let w_mm = num(it, "width")
            .map(|v| v as f32)
            .unwrap_or_else(|| base.map_or(90.0, |b| px2mm(b.width().unwrap_or(f64::NAN) as f32, dpi)));
        // 行数 0：行距保持设定值，行数由框高决定；框高先给到页底，排完按实际字形收缩（同文字窗口「添加」）
        pi.line_num = 0;
        pi.font_size = 100.0;
        pi.page_width = w_mm.max(5.0);
        pi.page_height = (page_h - y_mm).max(20.0);
        pi.left_gap = 0.0;
        pi.right_gap = 0.0;
        pi.top_gap = 0.0;
        pi.bottom_gap = 0.0;
        let fmt = match base.and_then(|b| b.content_format(d)) {
            Some(r) => r.map_err(|e| err(400, e.to_string()))?,
            None => WordContentFormat::defaults(d),
        };
        let mut ctx = eng.ctx();
        let Some(mut tb) = TextBox::create(&mut ctx, pi, &text, fmt) else {
            return Ok(None);
        };
        // 文字框会在字形外加一圈留白、再按加宽后的宽度重排，宽度会比请求的多出约 5mm；超出时收回到请求宽度
        let limit = mm2px(w_mm.max(5.0), dpi) - 1.0;
        if tb.width() > limit {
            let dx = limit - tb.width();
            tb.resize(&mut ctx, dx, 0.0);
        }
        let rot: f32 = match num(it, "rotation") {
            Some(r) => r.to_radians() as f32,
            None => base.map_or(0.0, |b| 0.0_f32 + b.rotation.unwrap_or(0.0) as f32),
        };
        // d.a(float)：旋转累加到初值 0 上
        let rotation = if rot != 0.0 { 0.0_f32 + rot } else { 0.0 };
        let mut out_el = tb.to_element(&name, mm2px(x_mm, dpi), mm2px(y_mm, dpi), rotation);
        let locked = match it.get("locked").and_then(Value::as_bool) {
            Some(flag) => flag,
            None => base.and_then(|b| b.extra.get("locked")).and_then(Value::as_bool) == Some(true),
        };
        if locked {
            out_el.extra.insert("locked".into(), json!(true));
        }
        Ok(Some(out_el))
    }

    /// `POST /boxes`：一个对象或数组。带 `type` 的按模板格式加入；不带 `type` 的是文字框，现排。
    fn add(&mut self, body: &str) -> Reply {
        let list = match serde_json::from_str::<Value>(body) {
            Ok(Value::Array(a)) => a,
            Ok(o @ Value::Object(_)) => vec![o],
            _ => return err(400, "body is not a JSON object or array"),
        };
        let mut made = Vec::new();
        for (i, it) in list.into_iter().enumerate() {
            let Value::Object(o) = it else {
                return err(400, format!("item {i} is not an object"));
            };
            if o.contains_key("type") {
                match serde_json::from_value::<Element>(Value::Object(o)).map_err(|e| e.to_string()).and_then(|el| self.normalize_element(el)) {
                    Ok(el) => made.push(el),
                    Err(_) => return err(400, format!("item {i}: cannot parse element")),
                }
            } else {
                match self.new_text(&o, None) {
                    Ok(Some(el)) => made.push(el),
                    Ok(None) => return err(400, format!("item {i}: text is empty")),
                    Err(r) => return r,
                }
            }
        }
        if !made.is_empty() {
            self.push_undo();
        }
        let first = self.template.items.len();
        let n = made.len();
        self.template.items.extend(made);
        let ids: Vec<usize> = (first..first + n).collect();
        let boxes: Vec<Value> = ids.iter().map(|&i| self.summary(Some(i), &self.template.items[i])).collect();
        ok(json!({ "ok": true, "ids": ids, "boxes": boxes, "elements": self.template.items.len() }))
    }

    /// `POST /layout`：从 (x, y) 起往下依次排文字框，框高按排出来的实际高度，框间距 `gap`；`apply=false` 只算不加。
    fn layout(&mut self, body: &str) -> Reply {
        let Ok(Value::Object(req)) = serde_json::from_str::<Value>(body) else {
            return err(400, "body is not a JSON object");
        };
        for k in ["x", "y", "gap", "width", "size", "space", "lineGapOffset"] {
            if let Err(r) = check_finite_field(&req, k) {
                return r;
            }
        }
        let items = match req.get("items") {
            Some(Value::Array(a)) if !a.is_empty() => a.clone(),
            _ => return err(400, "items is empty"),
        };
        if self.engine.is_none() {
            return needs_layout("批量排版");
        }
        let dpi = self.dpi();
        let page_h = px2mm(self.page_px().1, dpi);
        let x = num(&req, "x").map_or(15.0, |v| v as f32);
        let y = num(&req, "y").map_or(15.0, |v| v as f32);
        let gap = num(&req, "gap").map_or(3.0, |v| v as f32);
        if !x.is_finite() || !y.is_finite() || !gap.is_finite() || x.abs() > 1.0e6 || y.abs() > 1.0e6 || gap.abs() > 1.0e6 {
            return err(400, "x/y/gap out of finite bounds");
        }
        let apply = req.get("apply").and_then(Value::as_bool).unwrap_or(true);
        let first = self.template.items.len();
        let mut made = Vec::new();
        let mut out = Vec::new();
        let mut cursor = y;
        let mut overflow = false;
        for (i, item) in items.iter().enumerate() {
            let mut it = match item {
                Value::Object(o) => {
                    if let Err(r) = check_finite_field(o, "x") {
                        return r;
                    }
                    o.clone()
                }
                Value::String(s) => Map::from_iter([("text".to_string(), Value::from(s.clone()))]),
                Value::Null => Map::from_iter([("text".to_string(), Value::from(""))]),
                other => Map::from_iter([("text".to_string(), Value::from(other.to_string()))]),
            };
            // 批量公共参数，单项里写了的优先
            for key in ["width", "size", "space", "lineGapOffset", "font"] {
                if !it.contains_key(key) {
                    if let Some(v) = req.get(key) {
                        it.insert(key.into(), v.clone());
                    }
                }
            }
            let xi = num(&it, "x").unwrap_or(x as f64);
            if !xi.is_finite() || xi.abs() > 1.0e6 || !cursor.is_finite() || cursor.abs() > 1.0e7 {
                return err(400, "layout coordinates overflowed finite bounds");
            }
            it.insert("x".into(), json!(xi));
            it.insert("y".into(), json!(cursor as f64));
            let el = match self.new_text(&it, None) {
                Ok(Some(el)) => el,
                Ok(None) => return err(400, format!("item {i}: text is empty")),
                Err(r) => return r,
            };
            let h = px2mm(el.height().unwrap_or(0.0) as f32, dpi);
            let mut s = self.summary(apply.then_some(first + i), &el);
            if cursor + h > page_h {
                overflow = true;
                s["overflow"] = json!(true);
            }
            out.push(s);
            made.push(el);
            cursor += h + gap;
        }
        let bottom = (cursor - gap) as f64;
        if !bottom.is_finite() {
            return err(400, "layout bottom coordinate overflowed");
        }
        if apply {
            self.push_undo();
            self.template.items.extend(made);
        }
        ok(json!({
            "ok": true,
            "applied": apply,
            "boxes": out,
            "bottom": bottom,
            "pageHeight": page_h as f64,
            "overflow": overflow,
            "elements": self.template.items.len(),
        }))
    }

    fn box_op(&mut self, m: &str, route: &str, body: &str) -> Reply {
        let Some(seg) = route.strip_prefix("/box/") else {
            return err(400, "use /box/{id}, id = index in /elements");
        };
        let seg = seg.trim();
        if seg.is_empty() || seg.contains('/') {
            return err(400, "use /box/{id}, id = index in /elements");
        }
        let id = match seg.parse::<isize>() {
            Ok(v) if v >= 0 => v as usize,
            Ok(neg) => {
                let n = self.template.items.len();
                return err(404, format!("no box {neg} (there are {n})"));
            }
            Err(_) => return err(400, "use /box/{id}, id = index in /elements"),
        };
        let p = if m == "PUT" || m == "POST" {
            match serde_json::from_str::<Value>(body) {
                Ok(Value::Object(p)) => Some(p),
                _ => return err(400, "body is not a JSON object"),
            }
        } else {
            None
        };
        let n = self.template.items.len();
        if id >= n {
            return err(404, format!("no box {id} (there are {n})"));
        }
        let dpi = self.dpi();
        match m {
            "GET" => {
                let mut o = self.summary(Some(id), &self.template.items[id]);
                o["element"] = serde_json::to_value(&self.template.items[id]).unwrap_or(Value::Null);
                ok(o)
            }
            "DELETE" => {
                self.push_undo();
                self.template.items.remove(id);
                ok(json!({ "ok": true, "deleted": id, "elements": self.template.items.len() }))
            }
            "PUT" | "POST" => {
                let p = p.unwrap();
                let updated = if self.template.items[id].kind() == ElementKind::Text {
                    // 文字框整个按新参数重排
                    let base = self.template.items[id].clone();
                    match self.new_text(&p, Some(&base)) {
                        Ok(Some(el)) => el,
                        Ok(None) => return err(400, "text is empty"),
                        Err(r) => return r,
                    }
                } else {
                    for k in ["x", "y", "rotation", "sizeMm", "scale"] {
                        if let Err(r) = check_finite_field(&p, k) {
                            return r;
                        }
                    }
                    let mut el = self.template.items[id].clone();
                    if let Some(x) = num(&p, "x") {
                        el.x = mm2px(x as f32, dpi) as f64;
                    }
                    if let Some(y) = num(&p, "y") {
                        el.y = mm2px(y as f32, dpi) as f64;
                    }
                    if let Some(r) = num(&p, "rotation") {
                        // 标准 写回 JSON 的是 double 弧度，载入时再转 float
                        el.rotation = Some(r.to_radians() as f32 as f64);
                    }
                    if let Some(name) = p.get("name").and_then(Value::as_str) {
                        el.name = Some(name.to_string());
                    }
                    if let Some(locked) = p.get("locked").and_then(Value::as_bool) {
                        if locked {
                            el.extra.insert("locked".into(), json!(true));
                        } else {
                            el.extra.remove("locked");
                        }
                    }
                    if el.kind() == ElementKind::Formula {
                        let mut recalc = false;
                        if let Some(lx) = p.get("latex").and_then(Value::as_str) {
                            el.extra.insert("latex".into(), json!(lx));
                            recalc = true;
                        }
                        if let Some(sm) = num(&p, "sizeMm") {
                            el.extra.insert("sizeMm".into(), json!(sm));
                            recalc = true;
                        }
                        if recalc {
                            el.extra.insert("width".into(), json!(0.0));
                            el.extra.insert("height".into(), json!(0.0));
                        }
                    } else if el.kind() == ElementKind::Flow {
                        let mut recalc = false;
                        if let Some(dg) = p.get("diagram").and_then(Value::as_str) {
                            el.extra.insert("diagram".into(), json!(dg));
                            recalc = true;
                        }
                        if let Some(sc) = num(&p, "scale") {
                            el.extra.insert("scale".into(), json!(sc));
                            recalc = true;
                        }
                        if let Some(wt) = p.get("writeText").and_then(Value::as_bool) {
                            if wt {
                                el.extra.insert("writeText".into(), json!(true));
                            } else {
                                el.extra.remove("writeText");
                            }
                        }
                        if recalc {
                            el.extra.insert("width".into(), json!(0.0));
                            el.extra.insert("height".into(), json!(0.0));
                        }
                    }
                    match self.normalize_element(el) {
                        Ok(n) => n,
                        Err(e) => return err(400, e),
                    }
                };
                self.push_undo();
                self.put_item(id, updated);
                let s = self.summary(Some(id), &self.template.items[id]);
                ok(json!({ "ok": true, "box": s }))
            }
            _ => err(405, "use GET, PUT or DELETE"),
        }
    }
}

/// 主机名是不是本机回环（`127.0.0.1`、`localhost`、`[::1]`），`host` 不带端口。
fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "[::1]"
}

/// 拦住浏览器里别的网页发来的请求。接口只绑本机，但浏览器里随便一个网页都能往 `127.0.0.1:8899` 发请求
/// （`<img src>`、`fetch(..., {mode:"no-cors"})`、表单提交，或者用 DNS 重绑定把自己的域名指到 127.0.0.1），
/// 不拦的话就能清空画布、整页替换、打开任意文件。外部脚本不带这些头，照常能用：
/// - `Host` 必须是 `127.0.0.1:端口` / `localhost:端口`（没有 `Host` 头的本地工具也放行）——挡 DNS 重绑定；
/// - 带非空 `Origin`（包括 `"null"`）一律拒绝——浏览器跨站的 POST/PUT/DELETE、fetch 都会带；
/// - `Sec-Fetch-Site` 不是 `none`（地址栏直接敲）/ `same-origin` 的拒绝——新浏览器连 `<img>` 这类 GET 也会带；
/// - `Referer` 指向别的网站的拒绝——给不发 `Sec-Fetch-*` 的老浏览器兜底。
///
/// 没改成「修改类操作只收 POST」：README 写的就是 `GET /tab?i=N`，原实现验收脚本也用 `GET /addElement`，改了外部脚本就断了。
/// 返回 `Some(403 回复)` 表示要拒绝。`port` 是监听端口，拿不到时只核对主机名。
pub fn reject_foreign_request<'a>(headers: impl IntoIterator<Item = (&'a str, &'a str)>, port: Option<u16>) -> Option<Reply> {
    for (name, value) in headers {
        let v = value.trim();
        if name.eq_ignore_ascii_case("host") {
            let (h, p) = match v.rsplit_once(':') {
                // `[::1]` 里也有冒号：只有冒号后面全是数字才当端口
                Some((h, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => (h, p.parse::<u16>().ok()),
                _ => (v, Some(80)),
            };
            let port_ok = match port {
                Some(want) => p == Some(want),
                None => true,
            };
            if !is_loopback_host(h) || !port_ok {
                return Some(err(403, format!("rejected Host header: {v}")));
            }
        } else if name.eq_ignore_ascii_case("origin") {
            if !v.is_empty() {
                return Some(err(403, "cross-origin requests from browsers are not allowed"));
            }
        } else if name.eq_ignore_ascii_case("sec-fetch-site") {
            if !v.is_empty() && !v.eq_ignore_ascii_case("none") && !v.eq_ignore_ascii_case("same-origin") {
                return Some(err(403, "cross-site requests from browsers are not allowed"));
            }
        } else if name.eq_ignore_ascii_case("referer") && !v.is_empty() {
            let rest = v.split_once("://").map_or(v, |(_, r)| r);
            let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
            let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
            let host = match host.rsplit_once(':') {
                Some((h, p)) if p.bytes().all(|b| b.is_ascii_digit()) => h,
                _ => host,
            };
            if !is_loopback_host(host) {
                return Some(err(403, "requests referred by other sites are not allowed"));
            }
        }
    }
    None
}

/// 拿着文档锁处理一个请求。处理时 panic 了锁会中毒，以后每个请求都只能回 500：这里接住 panic、
/// 解除中毒标记，这次回 500，以后的请求照常处理。之前别处 panic 留下的中毒锁也照样拿来用（界面那边看到的也是这份数据）。
fn handle_locked(doc: &Mutex<Doc>, method: &str, url: &str, body: &str) -> Reply {
    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut d = doc.lock().unwrap_or_else(|p| p.into_inner());
        d.handle(method, url, body)
    }));
    doc.clear_poison();
    run.unwrap_or_else(|_| err(500, "internal error while handling request"))
}

/// 在已绑定的 `TcpListener` 上运行 HTTP 服务（阻塞当前线程，避免二次绑定竞态，支持并发短连接与截断请求体拦截）。
pub fn serve_listener(listener: std::net::TcpListener, doc: Arc<Mutex<Doc>>) -> std::io::Result<()> {
    serve_listener_with_open(listener, doc, None)
}

/// 带外层无锁 `/open` 分发钩子的 HTTP 服务入口：对 `/open` 先释放 `doc` 锁再调用 `ext_open`，使桌面宿主按固定顺序 `inner -> doc` 加锁，彻底消除跨线程 AB-BA 死锁。
pub fn serve_listener_with_open(
    listener: std::net::TcpListener,
    doc: Arc<Mutex<Doc>>,
    ext_open: Option<ExternalOpenHandler>,
) -> std::io::Result<()> {
    use std::io::Read;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let addr = listener.local_addr().ok();
    let port = addr.map(|a| a.port());
    let server = tiny_http::Server::from_listener(listener, None).map_err(std::io::Error::other)?;
    if let Some(a) = addr {
        eprintln!("HTTP API on http://{a}/ping");
    }
    let in_flight = Arc::new(AtomicUsize::new(0));
    for mut req in server.incoming_requests() {
        let ct_hdr = tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json; charset=utf-8"[..]).expect("固定头");
        let close_hdr = tiny_http::Header::from_bytes(&b"Connection"[..], &b"close"[..]).expect("固定头");

        if let Some(reply) = reject_foreign_request(req.headers().iter().map(|h| (h.field.as_str().as_str(), h.value.as_str())), port) {
            let resp = tiny_http::Response::from_string(reply.body.to_string())
                .with_status_code(reply.status)
                .with_header(ct_hdr)
                .with_header(close_hdr);
            let _ = req.respond(resp);
            continue;
        }
        let expected_len = req.body_length();
        if expected_len.is_some_and(|len| len as u64 > MAX_HTTP_BODY_BYTES) {
            let reply = err(413, "request body exceeds 32 MiB limit");
            let resp = tiny_http::Response::from_string(reply.body.to_string())
                .with_status_code(reply.status)
                .with_header(ct_hdr)
                .with_header(close_hdr);
            let _ = req.respond(resp);
            continue;
        }
        if in_flight.load(Ordering::Relaxed) >= 32 {
            let reply = err(503, "server busy");
            let resp = tiny_http::Response::from_string(reply.body.to_string())
                .with_status_code(reply.status)
                .with_header(ct_hdr)
                .with_header(close_hdr);
            let _ = req.respond(resp);
            continue;
        }

        in_flight.fetch_add(1, Ordering::AcqRel);
        let in_flight_ref = Arc::clone(&in_flight);
        let doc_ref = Arc::clone(&doc);
        let ext_open_ref = ext_open.clone();
        std::thread::spawn(move || {
            struct InFlightGuard(Arc<AtomicUsize>);
            impl Drop for InFlightGuard {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::AcqRel);
                }
            }
            let _guard = InFlightGuard(in_flight_ref);

            let mut raw = Vec::with_capacity(expected_len.unwrap_or(0).min(65536));
            let read_res = req.as_reader().take(MAX_HTTP_BODY_BYTES + 1).read_to_end(&mut raw);
            let (reply, force_close) = if let Err(e) = read_res {
                (err(400, format!("failed to read request body: {e}")), true)
            } else if raw.len() as u64 > MAX_HTTP_BODY_BYTES {
                (err(413, "request body exceeds 32 MiB limit"), true)
            } else if expected_len.is_some_and(|len| raw.len() < len) {
                (err(400, "truncated request body"), true)
            } else {
                match String::from_utf8(raw) {
                    Ok(body) => {
                        let raw_url = req.url().to_string();
                        let method_upper = req.method().as_str().to_ascii_uppercase();
                        let path_no_frag = raw_url.split_once('#').map_or(raw_url.as_str(), |(p, _)| p);
                        let (raw_route, query) = path_no_frag.split_once('?').unwrap_or((path_no_frag, ""));
                        let decoded_route = percent_decode_path(raw_route);
                        let route = decoded_route.trim_end_matches('/');

                        let rep = if let ("/open", Some(ext)) = (route, ext_open_ref.as_ref()) {
                            let active_tab = doc_ref.lock().map(|d| d.active_tab).unwrap_or(EXCEL_TAB_INDEX);
                            match parse_open_request(&method_upper, query, &body, active_tab) {
                                Ok(open_req) => {
                                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ext(&open_req))) {
                                        Ok(Ok(())) => {
                                            if let Ok(mut d) = doc_ref.lock() {
                                                d.bump_revision();
                                            }
                                            ok(json!({ "ok": true, "path": open_req.path, "process": open_req.process }))
                                        }
                                        Ok(Err(msg)) => err(400, msg),
                                        Err(_) => {
                                            doc_ref.clear_poison();
                                            err(500, "external open handler panicked")
                                        }
                                    }
                                }
                                Err(err_rep) => err_rep,
                            }
                        } else {
                            handle_locked(&doc_ref, &method_upper, &raw_url, &body)
                        };
                        (rep, false)
                    }
                    Err(_) => (err(400, "request body is not valid UTF-8"), true),
                }
            };
            let mut resp = tiny_http::Response::from_string(reply.body.to_string())
                .with_status_code(reply.status)
                .with_header(ct_hdr);
            if force_close {
                resp = resp.with_header(close_hdr);
            }
            let _ = req.respond(resp);
        });
    }
    Ok(())
}

/// 在 `127.0.0.1:port` 上起服务（阻塞当前线程）。
pub fn serve(doc: Arc<Mutex<Doc>>, port: u16) -> std::io::Result<()> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", port))?;
    serve_listener(listener, doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect() -> &'static str {
        r#"{"type":"vector","name":"矩形","x":75.5906,"y":75.5906,"rotation":0,"shape":"rect","closed":true,"lineWidth":0.4,"width":60,"height":30,"pts":[[0,0],[60,0],[60,30],[0,30]]}"#
    }

    #[test]
    fn add_get_put_delete() {
        let mut d = Doc::default();
        assert_eq!(d.handle("GET", "/ping", "").body["elements"], 0);
        let r = d.handle("POST", "/boxes", rect());
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(r.body["ids"], json!([0]));
        let b = &r.body["boxes"][0];
        assert_eq!(b["x"], json!(20.0));
        assert_eq!(b["width"], json!(60.0));

        let r = d.handle("PUT", "/box/0", r#"{"x":30,"rotation":15,"name":"新名字"}"#);
        assert_eq!(r.status, 200);
        assert_eq!(r.body["box"]["x"], json!(30.0));
        assert_eq!(r.body["box"]["rotation"], json!(15.0));
        assert_eq!(r.body["box"]["name"], "新名字");

        let g = d.handle("GET", "/box/0", "");
        assert_eq!(g.body["element"]["shape"], "rect");
        assert_eq!(d.handle("GET", "/box/5", "").status, 404);
        assert_eq!(d.handle("GET", "/box/-1", "").status, 404);
        assert_eq!(d.handle("GET", "/box/foo/0", "").status, 400);
        assert_eq!(d.handle("DELETE", "/box/0", "").body["elements"], 0);
    }

    #[test]
    fn text_without_engine_is_501() {
        let mut d = Doc::default();
        assert_eq!(d.handle("POST", "/boxes", r#"{"text":"你好","x":20,"y":20}"#).status, 501);
        assert_eq!(d.handle("POST", "/layout", r#"{"items":["你好"]}"#).status, 501);
        assert_eq!(d.handle("POST", "/layout", "{}").status, 400);
    }

    #[test]
    fn elements_replace_and_doc() {
        let mut d = Doc::default();
        let body = format!("[{}]", rect());
        assert_eq!(d.handle("POST", "/elements", &body).body["elements"], 1);
        let doc = d.handle("GET", "/doc", "");
        // 画布 793×1122 像素换回毫米
        assert_eq!(doc.body["page"]["width"], json!(px2mm(793.0, 96) as f64));
        assert_eq!(doc.body["boxes"][0]["type"], "vector");
        // GET /page 返回扁平对象
        let flat = d.handle("GET", "/page", "");
        assert_eq!(flat.body["width"], json!(px2mm(793.0, 96) as f64));
        assert_eq!(flat.body["elements"], 1);
        assert_eq!(d.handle("POST", "/elements", "{}").status, 400);
        assert_eq!(d.handle("GET", "/page/2", "").status, 404);
    }

    #[test]
    fn sample_elements_load_and_summarize() {
        let samples = [
            json!([
                {
                    "type": "vector",
                    "name": "外框",
                    "x": 10.0,
                    "y": 20.0,
                    "rotation": 0.0,
                    "shape": "rect",
                    "closed": true,
                    "lineWidth": 0.4,
                    "width": 50.0,
                    "height": 30.0,
                    "pts": [[0.0, 0.0], [50.0, 0.0], [50.0, 30.0], [0.0, 30.0]]
                }
            ]),
            json!([
                {
                    "type": "formula",
                    "name": "勾股定理",
                    "x": 15.0,
                    "y": 25.0,
                    "rotation": 0.0,
                    "latex": "a^2 + b^2 = c^2",
                    "fontSize": 8.0
                }
            ]),
        ];
        for s in samples {
            let mut d = Doc::default();
            let r = d.handle("POST", "/elements", &s.to_string());
            assert_eq!(r.status, 200, "{}", r.body);
            assert_eq!(d.handle("GET", "/doc", "").status, 200);
        }
    }

    #[test]
    fn tab_switching_and_undo_redo() {
        let mut d = Doc::default();
        assert_eq!(d.handle("GET", "/ui", "").body["tab"], "表格");
        assert_eq!(d.handle("POST", "/boxes", rect()).status, 200);
        assert_eq!(d.handle("PUT", "/box/0", r#"{"x":45,"name":"改名"}"#).status, 200);
        assert_eq!(d.handle("DELETE", "/box/0", "").body["elements"], 0);

        // 连续三次撤销：删除 -> 改名/移位 -> 新建
        assert_eq!(d.handle("POST", "/undo", "").body["elements"], 1);
        assert_eq!(d.handle("GET", "/box/0", "").body["name"], "改名");
        assert_eq!(d.handle("POST", "/undo", "").body["ok"], true);
        assert_eq!(d.handle("GET", "/box/0", "").body["name"], "矩形");
        assert_eq!(d.handle("GET", "/box/0", "").body["x"], json!(20.0));
        assert_eq!(d.handle("POST", "/undo", "").body["elements"], 0);
        assert_eq!(d.handle("POST", "/undo", "").body["ok"], false);

        // 重做回来
        assert_eq!(d.handle("POST", "/redo", "").body["elements"], 1);
        assert_eq!(d.handle("GET", "/box/0", "").body["name"], "矩形");

        // 切到非表格页签时画布接口按标准行为返回 503，GET /page 返回 {}，切回 2 恢复
        let sw = d.handle("GET", "/tab?i=0", "");
        assert_eq!(sw.status, 200);
        assert_eq!(sw.body["tab"], "笔记");
        assert_eq!(d.handle("GET", "/page", "").body, json!({}));
        assert_eq!(d.handle("GET", "/ping", "").body["elements"], 0);
        assert_eq!(d.handle("GET", "/doc", "").status, 503);
        assert_eq!(d.handle("POST", "/boxes", rect()).status, 503);
        assert_eq!(d.handle("GET", "/tab?i=99", "").status, 400);
        assert_eq!(d.handle("GET", "/tab?name=%E7%82%B9%E9%98%B5%E5%9B%BE", "").body["index"], 10);
        assert_eq!(d.handle("POST", "/tab", r#"{"tab":"表格"}"#).body["tab"], "表格");
        assert_eq!(d.handle("GET", "/doc", "").status, 200);
        assert_eq!(d.handle("GET", "/ping", "").body["elements"], 1);

        // 空数组 POST /boxes 不清空重做栈，URL #fragment 与路径百分号解码生效，非有限浮点返回 400 不污染画布
        assert_eq!(d.handle("GET", "/ping#section", "").status, 200);
        assert_eq!(d.handle("GET", "/box/%30#top", "").status, 200);
        assert_eq!(d.handle("PUT", "/box/0", r#"{"x":1e40}"#).status, 400);
        assert_eq!(d.handle("PUT", "/box/0", r#"{"rotation":"NaN"}"#).status, 400);
        assert_eq!(d.handle("GET", "/elements", "").body.as_array().unwrap().len(), 1);
        assert_eq!(d.handle("POST", "/undo", "").body["ok"], true);
        assert_eq!(d.handle("GET", "/ui", "").body["canRedo"], true);
        assert_eq!(d.handle("POST", "/boxes", "[]").status, 200);
        assert_eq!(d.handle("GET", "/ui", "").body["canRedo"], true);
    }

    #[test]
    fn round5_post_add_element_and_rect_kind() {
        let mut d = Doc::default();
        let r = d.handle("POST", "/addElement?kind=rect&x=10&y=15&w=30&h=20", "");
        assert_eq!(r.status, 200);
        assert_eq!(r.body["kind"], "rect");
        assert_eq!(r.body["elements"], 1);

        let r2 = d.handle("GET", "/addElement?kind=rect&name=rect2&x=5&y=5&w=10&h=10", "");
        assert_eq!(r2.status, 200);
        assert_eq!(r2.body["kind"], "rect");
        assert_eq!(r2.body["elements"], 1);
        assert_eq!(d.handle("GET", "/box/0", "").body["name"], "rect2");
    }

    #[test]
    fn foreign_browser_requests_are_rejected() {
        let rej = |h: &[(&str, &str)]| reject_foreign_request(h.iter().copied(), Some(8899)).map(|r| r.status);
        // 本地脚本：没有 Host 或 Host 是本机
        assert_eq!(rej(&[]), None);
        assert_eq!(rej(&[("Host", "127.0.0.1:8899")]), None);
        assert_eq!(rej(&[("host", "LOCALHOST:8899"), ("User-Agent", "curl/8")]), None);
        assert_eq!(rej(&[("Host", "127.0.0.1:8899"), ("Sec-Fetch-Site", "none")]), None, "地址栏直接敲");
        assert_eq!(rej(&[("Host", "127.0.0.1:8899"), ("Referer", "http://127.0.0.1:8899/ping")]), None);
        // DNS 重绑定、端口不对
        assert_eq!(rej(&[("Host", "evil.example:8899")]), Some(403));
        assert_eq!(rej(&[("Host", "127.0.0.1:9000")]), Some(403));
        assert_eq!(rej(&[("Host", "127.0.0.1")]), Some(403));
        // 浏览器跨站
        assert_eq!(rej(&[("Host", "127.0.0.1:8899"), ("Origin", "https://evil.example")]), Some(403));
        assert_eq!(rej(&[("Host", "127.0.0.1:8899"), ("Origin", "null")]), Some(403));
        assert_eq!(rej(&[("Host", "127.0.0.1:8899"), ("Sec-Fetch-Site", "cross-site")]), Some(403));
        assert_eq!(rej(&[("Host", "127.0.0.1:8899"), ("Referer", "https://evil.example/a?b")]), Some(403));
        assert_eq!(rej(&[("Host", "127.0.0.1:8899"), ("Referer", "http://127.0.0.1.evil.example/")]), Some(403));
    }

    fn http(port: u16, raw: &str) -> String {
        use std::io::{Read, Write};
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
        s.write_all(raw.as_bytes()).unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        out
    }

    #[test]
    fn server_rejects_origin_and_keeps_local_tools_working() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let doc = Arc::new(Mutex::new(Doc::default()));
        let d2 = Arc::clone(&doc);
        std::thread::spawn(move || serve_listener(listener, d2));
        let body = format!("[{}]", rect());
        // 网页的 no-cors fetch：带 Origin，必须拦住，画布不变
        let r = http(port, &format!("POST /elements HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: https://evil.example\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()));
        assert!(r.starts_with("HTTP/1.1 403"), "{r}");
        // <img src> 的 GET：新浏览器带 Sec-Fetch-Site
        let r = http(port, &format!("GET /addElement?kind=rect HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nSec-Fetch-Site: cross-site\r\nConnection: close\r\n\r\n"));
        assert!(r.starts_with("HTTP/1.1 403"), "{r}");
        assert_eq!(doc.lock().unwrap().template.items.len(), 0);
        // 本地脚本照常
        let r = http(port, &format!("POST /elements HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()));
        assert!(r.starts_with("HTTP/1.1 200"), "{r}");
        let r = http(port, &format!("GET /tab?i=2 HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n"));
        assert!(r.starts_with("HTTP/1.1 200"), "README 里写的 GET /tab 要能用：{r}");
        assert_eq!(doc.lock().unwrap().template.items.len(), 1);
    }

    #[test]
    fn poisoned_doc_lock_recovers() {
        let doc = Arc::new(Mutex::new(Doc::default()));
        let d2 = Arc::clone(&doc);
        let _ = std::thread::spawn(move || {
            let _g = d2.lock().unwrap();
            panic!("故意让锁中毒");
        })
        .join();
        assert!(doc.is_poisoned());
        let r = handle_locked(&doc, "GET", "/ping", "");
        assert_eq!(r.status, 200);
        assert!(!doc.is_poisoned(), "处理完要解除中毒，后面的请求不再一直 500");
    }

    #[test]
    fn sheet_cell_range_is_bounded_and_merges_still_apply() {
        let sheet = |ranges: Value| {
            json!({
                "type": "sheet", "name": "表", "x": 0, "y": 0, "rotation": 0,
                "col": 3, "row": 2, "cellWidth": [50, 50, 100], "cellHeight": [30, 30],
                "data": [["甲", null, "乙"], [null, null, null]],
                "cellRange": ranges,
            })
        };
        let mut d = Doc::default();
        // 合并块比格子还多：拒绝
        let many: Vec<Value> = (0..7).map(|_| json!({"firstCol": 0, "lastCol": 2, "firstRow": 0, "lastRow": 1})).collect();
        let r = d.handle("POST", "/elements", &json!([sheet(Value::Array(many))]).to_string());
        assert_eq!(r.status, 400, "{}", r.body);
        // 正常合并：左上 2×2 合并，(0,0) 那格的纸宽是两列之和
        let r = d.handle("POST", "/elements", &json!([sheet(json!([{"firstCol": 0, "lastCol": 1, "firstRow": 0, "lastRow": 1}]))]).to_string());
        assert_eq!(r.status, 200, "{}", r.body);
        let el = &d.template.items[0];
        let w00 = el.extra["infos"][0][0]["pageWidth"].as_f64().unwrap();
        let w20 = el.extra["infos"][2][0]["pageWidth"].as_f64().unwrap();
        assert!((w00 - px2mm(100.0, 96) as f64).abs() < 1e-3, "{w00}");
        assert!((w20 - px2mm(100.0, 96) as f64).abs() < 1e-3, "{w20}");
        // 越界的合并块不会越界访问
        let r = d.handle("POST", "/elements", &json!([sheet(json!([{"firstCol": 60000, "lastCol": 65535, "firstRow": 0, "lastRow": 65535}]))]).to_string());
        assert_eq!(r.status, 200, "{}", r.body);
    }

    #[test]
    fn clear_history_drops_undo_and_redo() {
        let mut d = Doc::default();
        assert_eq!(d.handle("POST", "/boxes", rect()).status, 200);
        assert_eq!(d.handle("POST", "/boxes", rect()).status, 200);
        assert_eq!(d.handle("POST", "/undo", "").status, 200);
        assert!(d.can_undo() && d.can_redo());
        let rev = d.revision;
        d.clear_history();
        assert!(!d.can_undo() && !d.can_redo());
        assert!(d.revision != rev);
    }
}
