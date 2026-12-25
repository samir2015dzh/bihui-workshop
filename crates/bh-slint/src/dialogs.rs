//! 其余各个弹窗：选 PDF 页、纸张、格子行格式、导出、快捷键、关于、步进计算、字体转换。

pub use crate::editor::{content, text_box, word_insert};

use crate::app::{app, base_name, excel, ok, refresh};
use crate::dlg::{self, Dialog, View};
use crate::form::*;
use crate::js::{from, int_or, js, num, num_or, parse_f, J};
use crate::rt::{call, clip_set, free, pick_dir, pick_open, pick_save, sleep, spawn};
use crate::side::page_info;
use bh_desk::commands_ext as ext;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// 弹窗里各输入框的当前值，按控件 id 存，数字也按输入时的原样存字符串。
pub struct Vals(RefCell<Value>);

impl Vals {
    pub fn new(v: Value) -> Self {
        Self(RefCell::new(v))
    }
    /// 整个换成新的一组值。
    pub fn reset(&self, v: Value) {
        *self.0.borrow_mut() = v;
    }
    pub fn set(&self, k: &str, v: impl Into<Value>) {
        self.0.borrow_mut().put(k, v);
    }
    pub fn s(&self, k: &str) -> String {
        match self.0.borrow().get(k) {
            Some(Value::Number(n)) => crate::js::show(n.as_f64().unwrap_or(0.0)),
            _ => self.0.borrow().s(k),
        }
    }
    pub fn b(&self, k: &str) -> bool {
        self.0.borrow().b(k)
    }
    /// 现在的全部值连成一串，拿来看改过没有：数字不管是怎么存的，写法都一样。
    pub fn mark(&self) -> String {
        let v = self.0.borrow();
        let one = |(k, x): (&String, &Value)| match x {
            Value::Number(_) | Value::String(_) => format!("{k}={:?}", self.s(k)),
            _ => format!("{k}={x}"),
        };
        v.as_object().into_iter().flatten().map(one).collect::<Vec<_>>().join("\n")
    }
    pub fn n(&self, k: &str, d: f64) -> f64 {
        num_or(&self.s(k), d)
    }
    pub fn i(&self, k: &str, d: i64) -> i64 {
        int_or(&self.s(k), d)
    }
}

// ==================== 选 PDF 页 ====================

struct Pdf {
    path: String,
    /// 总页数。
    total: usize,
    page: Cell<usize>,
    dpi: RefCell<String>,
    seq: Cell<u64>,
    /// 真为图像页签选图，假为画布底图。
    for_image: bool,
}

impl Pdf {
    fn dpi(&self) -> f32 {
        num_or(&self.dpi.borrow(), 200.0).clamp(72.0, 2400.0) as f32
    }

    async fn preview(self: Rc<Self>) {
        let seq = self.seq.get() + 1;
        self.seq.set(seq);
        let (p, i, d) = (self.path.clone(), self.page.get(), self.dpi());
        // 预览只读文件，不动当前图像，点取消时原图还在
        let r = call(move |s| ext::inspect_pdf_file(s, p, Some(i), Some(d))).await;
        if self.seq.get() != seq {
            return;
        }
        if let Some(r) = ok(r) {
            app().ui.set_dlg_img(picture(&r.preview));
        }
    }

    async fn apply(self: Rc<Self>) {
        let Some(_once) = dlg::submitting(&*self) else { return };
        let (p, i, d) = (self.path.clone(), self.page.get(), self.dpi());
        let a = app();
        a.toast("正在载入这一页…");
        if self.for_image {
            let Some(m) = ok(call(move |s| bh_desk::load_media_for_image_tab(s, p, Some(i), Some(d))).await) else { return };
            a.st.borrow_mut().media = Some(m);
            a.set_title(&base_name(&self.path));
            dlg::close(&self);
            a.touch();
            refresh(false).await;
        } else if excel(move |s| bh_desk::excel_load_bg_image(s, p, Some(i), Some(d))).await {
            dlg::close(&self);
        }
    }
}

impl Dialog for Pdf {
    fn view(&self) -> View {
        let pages: Vec<String> = (1..=self.total).map(|i| format!("第 {i} / {} 页", self.total)).collect();
        View {
            title: "PDF 文档设置（选页与渲染精度）".into(),
            kind: 3,
            cards: vec![plain(vec![rowg(
                8.0,
                vec![
                    lbl("选择页码"),
                    sel("page", "", &pages, self.page.get()).w(146.0),
                    gap(),
                    lbl("分辨率 (DPI)"),
                    nums("dpi", "", &*self.dpi.borrow()).lim(72.0, 2400.0, 24.0).w(86.0),
                    btn("again", "重新渲染").sm(),
                ],
            )])],
            foot: vec![btn("cancel", "取消"), btn("ok", "使用此页").st(1)],
            ..Default::default()
        }
    }
    fn act(self: Rc<Self>, id: &str, v: &str) {
        match id {
            "page" => {
                self.page.set((int_or(v, 0).max(0) as usize).min(self.total - 1));
                spawn(self.preview());
            }
            "dpi" => {
                *self.dpi.borrow_mut() = v.into();
                spawn(self.preview());
            }
            "again" => spawn(self.preview()),
            "cancel" => dlg::close(&self),
            "ok" => spawn(self.apply()),
            _ => {}
        }
    }
    fn closed(self: Rc<Self>) {
        self.seq.set(self.seq.get() + 1);
        app().ui.set_dlg_img(Default::default());
    }
}

fn picture(i: &image::RgbImage) -> slint::Image {
    slint::Image::from_rgb8(slint::SharedPixelBuffer::clone_from_slice(i.as_raw(), i.width(), i.height()))
}

/// 读出 PDF 页数后打开选页窗口。
pub async fn pdf(path: String, page: usize, dpi: f32, for_image: bool) {
    let p = path.clone();
    let Some(r) = ok(call(move |s| ext::inspect_pdf_file(s, p, Some(page), Some(dpi))).await) else { return };
    app().ui.set_dlg_img(picture(&r.preview));
    let total = r.page_count.max(1);
    dlg::open(Rc::new(Pdf {
        path,
        total,
        page: Cell::new(r.page_index.min(total - 1)),
        dpi: RefCell::new(crate::js::show(r.dpi.round() as f64)),
        seq: Cell::new(0),
        for_image,
    }));
}

// ==================== 文字页纸张 ====================

type PaperDone = Box<dyn FnOnce(Vec<Value>, Value)>;

struct WordPaper {
    v: Vals,
    fonts: RefCell<(Vec<String>, Vec<i64>)>,
    space: f64,
    done: RefCell<Option<PaperDone>>,
}

const PAPER: [(&str, &str, &str, f64); 7] = [
    ("w", "纸宽 (mm)", "pageWidth", 210.0),
    ("h", "纸高 (mm)", "pageHeight", 297.0),
    ("ln", "每页行数", "lineNum", 26.0),
    ("lg", "左边距 (mm)", "leftGap", 25.0),
    ("rg", "右边距 (mm)", "rightGap", 25.0),
    ("tg", "上边距 (mm)", "topGap", 25.0),
    ("bg", "下边距 (mm)", "bottomGap", 25.0),
];

/// 纸张各项填得对不对；参数依次为宽、高、行数、左、右、上、下。
fn check_paper(x: [Option<f64>; 7]) -> Result<[f64; 7], &'static str> {
    let [w, h, ln, lg, rg, tg, bg] = x;
    let (Some(w), Some(h)) = (w.filter(|v| *v >= 20.0), h.filter(|v| *v >= 20.0)) else {
        return Err("纸张宽高必须为不小于 20 mm 的有效数字");
    };
    let gap = |v: Option<f64>| v.filter(|v| *v >= 0.0);
    let (Some(lg), Some(rg), Some(tg), Some(bg)) = (gap(lg), gap(rg), gap(tg), gap(bg)) else {
        return Err("上下左右边距不能为负数或空值");
    };
    if lg + rg >= w || tg + bg >= h {
        return Err("页边距之和不能大于或等于纸张尺寸");
    }
    let Some(ln) = ln.filter(|v| v.fract() == 0.0 && (1.0..=500.0).contains(v)) else {
        return Err("每页行数须为 1 ~ 500 之间的整数");
    };
    Ok([w, h, ln, lg, rg, tg, bg])
}

impl WordPaper {
    async fn save(self: Rc<Self>) {
        let a = app();
        let name = self.v.s("name").trim().to_string();
        if name.is_empty() {
            return a.toast("请输入纸张名称");
        }
        let x = match check_paper(PAPER.map(|p| parse_f(&self.v.s(p.0)))) {
            Ok(x) => x,
            Err(e) => return a.toast(e),
        };
        let (f, c) = self.fonts.borrow().clone();
        let mut paper = page_info(json!({"name":name,"space":num(self.space),"fontPath":f,"fontChance":c}));
        for (p, x) in PAPER.iter().zip(x) {
            paper.put(p.2, num(x));
        }
        paper.put("lineNum", x[2] as i64);
        // 同名纸张已存在时先问是否替换
        let exists = a.st.borrow().word_papers.iter().any(|p| p.s("name") == name);
        if exists && !dlg::confirm_with("替换", &format!("已存在此名称「{name}」，是否替换？原来的会被覆盖。"), "替换", "取消", true).await {
            return;
        }
        let Some(op) = ok(from(json!({"op":"upsert","paper":paper.clone()}))) else { return };
        let Some(l) = ok(call(move |s| ext::word_manage_paper(s, op)).await) else { return };
        let done = self.done.borrow_mut().take();
        dlg::close(&self);
        if let Some(done) = done {
            done(js(&l).as_array().cloned().unwrap_or_default(), paper);
        }
    }
}

impl Dialog for WordPaper {
    fn view(&self) -> View {
        let (f, c) = self.fonts.borrow().clone();
        let tags = app().st.borrow().font_tags(&f, &c);
        let mut rows = vec![row(vec![txt("name", "纸张名称", self.v.s("name")).live()])];
        rows.extend(grid(
            3,
            PAPER
                .iter()
                .map(|p| {
                    let x = nums(p.0, p.1, self.v.s(p.0)).live();
                    if p.0 == "ln" { x.lim(1.0, 500.0, 1.0) } else { x.step(0.5) }
                })
                .collect(),
        ));
        rows.push(row(vec![fonts("fonts", "此纸张关联的手写字体组合", tags, "选择")]));
        View {
            title: "新建 / 编辑文字页纸张规格".into(),
            protect: true,
            cards: vec![plain(rows)],
            foot: vec![btn("cancel", "取消"), btn("ok", "保存纸张预设").st(1)],
            ..Default::default()
        }
    }
    fn act(self: Rc<Self>, id: &str, v: &str) {
        match id {
            "fonts" => {
                let (f, c) = self.fonts.borrow().clone();
                crate::fontcat::open(f, c, false, move |f, c| {
                    *self.fonts.borrow_mut() = (f, c);
                    app().touch();
                });
            }
            "cancel" => dlg::close(&self),
            "ok" => spawn(self.save()),
            "enter" => {}
            _ => self.v.set(id, v),
        }
    }
}

/// 以 `base` 为底新建或修改纸张；保存后把新名单和这张纸交给 `done`。
pub fn word_paper(base: Option<Value>, done: impl FnOnce(Vec<Value>, Value) + 'static) {
    let src = base.unwrap_or_else(|| page_info(json!({"name":"自定义纸张","lineNum":26})));
    let name = match (src.b("isDefault"), src.s("name")) {
        (true, n) => format!("{}_自定义", if n.is_empty() { "纸张".into() } else { n }),
        (_, n) if n.is_empty() => "自定义纸张".into(),
        (_, n) => n,
    };
    let mut v = json!({ "name": name });
    for p in PAPER {
        v.put(p.0, num(src.n(p.2, p.3)));
    }
    let fonts = {
        let a = app();
        let st = a.st.borrow();
        let mut f = src.strs("fontPath");
        if f.is_empty() {
            f.extend(st.fonts.first().cloned());
        }
        let c = src.nums("fontChance");
        let c = if c.len() == f.len() { c.iter().map(|x| (*x as i64).max(0)).collect() } else { vec![20; f.len()] };
        (f, c)
    };
    dlg::open(Rc::new(WordPaper {
        v: Vals::new(v),
        fonts: RefCell::new(fonts),
        space: src.n("space", 1.0),
        done: RefCell::new(Some(Box::new(done))),
    }));
}

// ==================== 方格页逐行格式 ====================

/// 确定后只调一次的回调。
type Done = RefCell<Option<Box<dyn FnOnce(i64)>>>;

struct GridLine {
    row: usize,
    chars: i64,
    cols: i64,
    cur: i64,
    /// 0 左对齐 1 居中 2 右对齐。
    mode: Cell<usize>,
    indent: RefCell<String>,
    done: Done,
}

/// 行格式换算成起写的格数。
fn line_offset(mode: usize, cols: i64, chars: i64, indent: i64) -> i64 {
    let indent = indent.min(cols - 1).max(0);
    match mode {
        0 => indent,
        1 => (cols - chars).div_euclid(2).max(0),
        _ => (cols - chars - indent).max(0),
    }
}

impl Dialog for GridLine {
    fn view(&self) -> View {
        let hi = (self.cols - 1).max(0);
        let m = self.mode.get();
        let mut rows = vec![
            row(vec![para(format!("该行共有 {} 个字（每行总格数 {} 格）。", self.chars, self.cols), 0)]),
            row(vec![seg("mode", "本行对齐方式", &["左对齐（指定缩进）", "本行居中", "右对齐（指定留空）"], m)]),
        ];
        if m != 1 {
            let t = if m == 0 { format!("左对齐起写缩进格数 (0 ~ {hi})") } else { format!("右对齐右侧留空格数 (0 ~ {hi})") };
            rows.push(row(vec![nums("indent", &t, &*self.indent.borrow()).lim(0.0, hi as f64, 1.0).live()]));
        }
        View {
            title: format!("编辑稿纸第 {} 行格式", self.row + 1),
            cards: vec![plain(rows)],
            foot: vec![btn("cancel", "取消"), btn("ok", "应用行格式").st(1)],
            ..Default::default()
        }
    }
    fn act(self: Rc<Self>, id: &str, v: &str) {
        match id {
            "mode" => {
                let m = int_or(v, 1).clamp(0, 2) as usize;
                self.mode.set(m);
                let n = if m == 2 { self.cols - self.chars - self.cur } else { self.cur };
                *self.indent.borrow_mut() = n.max(0).to_string();
            }
            "indent" => *self.indent.borrow_mut() = v.into(),
            "cancel" => dlg::close(&self),
            "ok" => {
                let n = line_offset(self.mode.get(), self.cols, self.chars, int_or(&self.indent.borrow(), 0));
                let done = self.done.borrow_mut().take();
                dlg::close(&self);
                if let Some(done) = done {
                    done(n);
                }
            }
            _ => {}
        }
    }
}

pub fn grid_line(row: usize, chars: i64, cols: i64, cur: i64, done: impl FnOnce(i64) + 'static) {
    dlg::open(Rc::new(GridLine {
        row,
        chars,
        cols,
        cur,
        mode: Cell::new(1),
        indent: RefCell::new(cur.max(0).to_string()),
        done: RefCell::new(Some(Box::new(done))),
    }));
}

// ==================== 导出 ====================

struct Export {
    page: usize,
    pages: usize,
    v: Vals,
    busy: Cell<bool>,
    pct: Cell<f64>,
    status: RefCell<String>,
    open: Cell<bool>,
}

const PAGE_MODES: [&str; 3] = ["current", "all", "custom"];

fn is_full_path(p: &str) -> bool {
    let b = p.as_bytes();
    let sep = |c: Option<&u8>| matches!(c, Some(b'\\' | b'/'));
    (b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && sep(b.get(2))) || p.starts_with('/') || p.starts_with("\\\\")
}

impl Export {
    async fn run(self: Rc<Self>) {
        // 点击是延后执行的：第二下到达时 busy 还没置上，靠这个只跑一份
        let Some(_g) = dlg::submitting(&*self) else { return };
        let a = app();
        let (dir, name) = (self.v.s("dir").trim().to_string(), self.v.s("name").trim().to_string());
        if dir.is_empty() {
            return a.toast("请先选择保存目录");
        }
        if name.is_empty() {
            return a.toast("请输入保存文件名");
        }
        // 位置要是绝对路径、份数要在合理范围，不合规就提示不导出
        if !is_full_path(&dir) {
            return a.toast("保存位置要填完整路径（如 D:\\导出），或点「浏览」挑目录");
        }
        let Some(copies) = parse_f(&self.v.s("copies")).filter(|x| x.fract() == 0.0 && (1.0..=100.0).contains(x)) else {
            return a.toast("请输入合理的份数，过大或者过小（1–100）");
        };
        // 上一次导出还在后台跑（导出中关了窗口又开、刚打开还没查到）：别再起一份
        if free(ext::get_export_progress).await.is_ok_and(|p| p.running) {
            return a.toast("上一次导出还没完成，请等它完成或先取消");
        }
        let req = ext::ExportDocReq {
            format: ["gcode", "jpg"][self.v.i("fmt", 0).clamp(0, 1) as usize].into(),
            page_mode: PAGE_MODES[self.v.i("pmode", 0).clamp(0, 2) as usize].into(),
            range_spec: self.v.s("range").trim().into(),
            active_page: self.page,
            save_dir: dir.clone(),
            file_name: name,
            copies: copies as usize,
        };
        self.busy.set(true);
        self.pct.set(5.0);
        *self.status.borrow_mut() = "正在生成并写出文件…".into();
        a.touch();
        spawn(self.clone().poll(false));
        let r = free(move |s| ext::export_document(s, req)).await;
        self.busy.set(false);
        let msg = match r {
            Ok(p) => {
                if let Some(e) = a.st.borrow_mut().profile.get_mut("exportSet").filter(|e| e.is_object()) {
                    e.put("savePath", dir);
                }
                self.pct.set(100.0);
                p.status_text
            }
            Err(e) => e,
        };
        a.toast(&msg);
        *self.status.borrow_mut() = msg;
        if self.open.get() {
            a.touch();
        }
    }
}

impl Export {
    /// 导出中每 150ms 读一次进度。`adopted` 为真：是导出中关掉窗口后又打开的这个窗口，
    /// 手里没有那次导出的结果，后端说不跑了就自己收尾（显示结果、放开按钮）。
    async fn poll(self: Rc<Self>, adopted: bool) {
        loop {
            sleep(150).await;
            if !self.busy.get() {
                return;
            }
            let Ok(p) = free(ext::get_export_progress).await else { continue };
            if !self.busy.get() {
                return;
            }
            self.pct.set(if p.total > 0 { (p.done as f64 / p.total as f64 * 100.0).round() } else { 0.0 });
            if adopted && !p.running {
                self.busy.set(false);
                let msg = match &p.error {
                    Some(e) if !e.is_empty() => e.clone(),
                    _ => p.status_text.clone(),
                };
                if p.error.is_none() && !p.cancelled {
                    self.pct.set(100.0);
                }
                *self.status.borrow_mut() = msg;
                app().touch();
                return;
            }
            if !p.status_text.is_empty() {
                *self.status.borrow_mut() = p.status_text;
            }
            app().touch();
        }
    }
}

impl Dialog for Export {
    fn view(&self) -> View {
        let (v, busy) = (&self.v, self.busy.get());
        let mode = v.i("pmode", 0).clamp(0, 2) as usize;
        let modes =
            [format!("仅当前页（第 {} 页）", self.page + 1), format!("全部页面（1 ~ {}）", self.pages), "自定义页码范围".into()];
        let mut rows = grid(
            2,
            vec![
                sel("fmt", "导出文件格式", &["G-code 机器书写刀路 (.gcode)", "白底手写预览图片 (.jpg)"], v.i("fmt", 0) as usize),
                nums("copies", "导出份数 (1 ~ 100，多份每份重新随机字迹)", v.s("copies")).lim(1.0, 100.0, 1.0).live(),
                sel("pmode", &format!("页码选择（当前共 {} 页）", self.pages), &modes, mode),
                txt("range", "自定义范围（如 1~5、8、11-13）", v.s("range")).live().tip("例如：1~5、8").off(mode != 2),
            ],
        );
        rows.push(rowg(
            8.0,
            vec![
                txt("name", "文件名（不含扩展名）", v.s("name")).live().grow(1.0),
                txt("dir", "保存文件夹路径", v.s("dir")).live().tip("点击右侧浏览选择导出目录...").grow(1.8),
                btn("browse", "浏览…").sm().label(" "),
            ],
        ));
        View {
            title: "导出刀路或图片（支持页码范围与多份重随机手写）".into(),
            wide: true,
            cards: vec![plain(rows), card("", vec![], vec![row(vec![para(&*self.status.borrow(), 0)]), row(vec![bar(self.pct.get())])])],
            foot: vec![btn("stop", "取消导出").off(!busy), btn("close", "关闭"), btn("ok", "开始导出").st(1).off(busy)],
            ..Default::default()
        }
    }
    fn act(self: Rc<Self>, id: &str, v: &str) {
        match id {
            "browse" => spawn(async move {
                if let Some(d) = pick_dir("选择导出保存目录", None).await {
                    self.v.set("dir", d);
                    app().touch();
                }
            }),
            "stop" => spawn(async {
                let _ = free(ext::cancel_export).await;
            }),
            "close" => dlg::close(&self),
            "ok" => {
                if !self.busy.get() {
                    spawn(self.run());
                }
            }
            "enter" => {}
            _ => self.v.set(id, v),
        }
    }
    fn closed(self: Rc<Self>) {
        self.open.set(false);
    }
}

/// 导出时默认的文件名：标题栏上的文档名，去掉扩展名和文件名里不能用的字符。
pub fn doc_name() -> String {
    let t = app().ui.get_doc_title().to_string();
    let known = ["json", "word", "txt", "docx", "doc", "svg", "dxf", "pdf", "png", "jpg", "jpeg", "bmp", "gif", "webp", "gcode", "nc", "gco", "tap"];
    let stem = match t.rsplit_once('.') {
        Some((s, e)) if known.contains(&e.to_lowercase().as_str()) => s,
        _ => t.as_str(),
    };
    let s: String = stem.chars().map(|c| if "<>:\"/\\|?*".contains(c) { '_' } else { c }).collect();
    if s.trim().is_empty() || s == "未命名画布" { "未命名".into() } else { s.trim().to_string() }
}

pub fn export() {
    let a = app();
    let (page, pages, dir) = {
        let st = a.st.borrow();
        (st.page, st.pages.max(1), st.profile.get("exportSet").map(|e| e.s("savePath")).unwrap_or_default())
    };
    let d = Rc::new(Export {
        page,
        pages,
        v: Vals::new(json!({"fmt":0,"copies":"1","pmode":0,"range":"","name":doc_name(),"dir":dir})),
        busy: Cell::new(false),
        pct: Cell::new(0.0),
        status: RefCell::new("多页或多份导出时，将自动按 <文件名><份号>/<文件名><页码> 建立子目录归档。".into()),
        open: Cell::new(true),
    });
    dlg::open(d.clone());
    // 导出中关了窗口又打开：接上那次导出的进度，「取消导出」也还能点
    spawn(async move {
        let Ok(p) = free(ext::get_export_progress).await else { return };
        if p.running && d.open.get() && !d.busy.replace(true) {
            *d.status.borrow_mut() = if p.status_text.is_empty() { "上一次导出还在进行…".into() } else { p.status_text };
            app().touch();
            d.poll(true).await;
        }
    });
}

// ==================== 快捷键与关于 ====================

/// 只有一个按钮的说明窗口。
struct Info {
    title: &'static str,
    kind: i32,
    ok: &'static str,
    cards: Box<dyn Fn() -> Vec<Card>>,
}

impl Dialog for Info {
    fn view(&self) -> View {
        View { title: self.title.into(), kind: self.kind, cards: (self.cards)(), foot: vec![btn("ok", self.ok).st(1)], ..Default::default() }
    }
    fn act(self: Rc<Self>, id: &str, _v: &str) {
        if id == "ok" {
            dlg::close(&self);
        }
    }
}

const KEYS: [(&str, &str); 16] = [
    ("Ctrl + N / O / S (Ctrl + Shift + S)", "新建 / 打开 / 保存（另存为）；文字页存的是 .word 文档"),
    ("Ctrl + E / Ctrl + Shift + E", "导出当前页 G-code / 打开导出窗口"),
    ("Ctrl + 鼠标滚轮 / 触控板捏合", "以鼠标指针为锚点阻尼无级缩放"),
    ("空格 + 左键拖拽 / 鼠标中键拖拽", "抓手平移画布视野"),
    ("拖拽元素 (按住 Alt 键)", "实时移动元素（按住 Alt 临时关闭磁吸对齐）"),
    ("旋转手柄拖拽 (按住 Shift 键)", "自由旋转元素（按住 Shift 按 15° 整角吸附）"),
    ("Shift + 单击 / Shift + 拖动空白处", "画布页加选、减选元素 / 框选多个元素（也可以点顶部「框选」）"),
    ("Ctrl + A / Ctrl + G / Ctrl + Shift + G", "全选元素 / 把选中的元素成组 / 取消分组；双击组里的元素可单独编辑"),
    ("方向键 ↑ ↓ ← → (配合 Shift)", "选中画布页元素时：每次微调 0.5mm（按住 Shift 每次移动 5mm）"),
    ("方向键 ↑ ↓ ← →", "连着机器、未选中元素且不在书写时：按「手动控制」的步距点动 X/Y"),
    ("Ctrl + Z / Ctrl + Y", "撤销 / 重做：画布页的排版，笔记、文字、方格页的正文"),
    ("Ctrl + C / X / V / D", "复制 / 剪切 / 粘贴 / 快速克隆选中元素"),
    ("Delete / Backspace", "删除选中元素"),
    ("P 键", "开启或退出虚拟笔尖走刀仿真预览；播放时按空格暂停 / 继续"),
    ("Esc", "关闭弹窗；退出选区书写、取消选中"),
    ("[ 键 / ] 键", "丝滑收起或展开左侧参数栏 / 右侧设备栏"),
];

pub fn shortcuts() {
    dlg::open(Rc::new(Info {
        title: "快捷键与画布手势指南",
        kind: 0,
        ok: "知道了",
        cards: Box::new(|| {
            let mut rows = grid(2, KEYS.iter().map(|(k, d)| info(k, *d, true)).collect());
            rows.iter_mut().for_each(|r| r.gap = 14.0);
            vec![plain(rows)]
        }),
    }));
}

pub fn about() {
    dlg::open(Rc::new(Info {
        title: "关于笔绘工坊 (Rust Studio)",
        kind: 2,
        ok: "确定",
        cards: Box::new(|| {
            let a = app();
            let st = a.st.borrow();
            let t1 = format!("已加载 {} 款手写字库，支持多字体权重混排、57 种派生音标与 10 类专业符号实时检测。", st.fonts.len());
            let t2 = "内置波浪线、骨架细化、轮廓描边、平行扫描、灰度点阵、交叉素描及 SVG / DXF / PDF 解析。";
            vec![plain(vec![
                row(vec![para("笔绘工坊 Rust 原生工作台 — 基于 Slint 与 100% 纯 Rust 几何排版引擎构建。", 7)]),
                rowg(8.0, vec![info("真迹手写与混排内核", t1, false), info("纯 Rust 图像与工程图纸", t2, false)]),
                row(vec![note(format!("本地自动化 HTTP 接口：http://127.0.0.1:{}（与画布实时同步修订栈）", st.api_port))]),
                row(vec![note(format!("版本：{}", env!("BH_BUILD")))]),
            ])]
        }),
    }));
}

// ==================== 步进参数计算 ====================

struct Stepper(Vals);

/// 电机转一圈的步数 ÷ 一圈走的毫米数。
fn steps_per_mm(v: &Vals) -> f64 {
    let at = |k: &str, d: f64, lo: f64| v.n(k, d).max(lo);
    let rev = if v.b("servo") {
        at("ppr", 10000.0, 1.0) / (at("gnum", 1.0, 0.0001) / at("gden", 1.0, 0.0001))
    } else {
        360.0 / at("angle", 1.8, 0.01) * at("micro", 16.0, 1.0)
    };
    if v.b("screw") {
        rev * at("ratio", 1.0, 0.01) / at("lead", 8.0, 0.01)
    } else {
        rev / (v.n("pitch", 2.0) * v.n("teeth", 20.0)).max(0.01)
    }
}

impl Dialog for Stepper {
    fn view(&self) -> View {
        let v = &self.0;
        let f = |id: &str, label: &str, step: f64| nums(id, label, v.s(id)).step(step).live();
        let mut rows = vec![rowg(
            8.0,
            vec![
                seg("screw", "传动机构", &["同步带（皮带轮）", "丝杆（螺杆）"], v.b("screw") as usize),
                seg("servo", "电机驱动类型", &["驱动类型 1：步进电机", "驱动类型 2：伺服电机"], v.b("servo") as usize),
            ],
        )];
        rows.extend(if v.b("servo") {
            grid(3, vec![f("ppr", "编码器脉冲数/圈 (可手填)", 100.0), f("gnum", "电子齿轮分子", 1.0), f("gden", "电子齿轮分母", 1.0)])
        } else {
            grid(2, vec![f("angle", "步进电机步距角 (°，可手填)", 0.01), f("micro", "驱动器细分倍数 (1 ~ 256，可手填)", 1.0)])
        });
        rows.extend(if v.b("screw") {
            grid(2, vec![f("lead", "丝杆导程 / 螺距 (mm/圈，常见 T8=8.0)", 0.5), f("ratio", "减速传动比（电机轮齿数 ÷ 丝杆轮齿数）", 0.1)])
        } else {
            grid(2, vec![f("pitch", "皮带齿距 (mm，常见 GT2=2.0)", 0.1), f("teeth", "同步轮齿数 (常见 20 齿 / 16 齿)", 1.0)])
        });
        let n = steps_per_mm(v);
        rows.push(rowg(
            6.0,
            vec![
                stat("每毫米步数 (Grbl $100/$101 · Marlin M92 · EBB)", format!("{n:.3} 步/mm"), true),
                stat("单步脉冲位移分辨率", format!("{:.5} mm/步", 1.0 / n), false),
            ],
        ));
        View {
            title: "步进 / 伺服参数计算工具（同步带 / 丝杆螺杆）".into(),
            cards: vec![plain(rows)],
            foot: vec![btn("copy", "复制步数/毫米").st(2), btn("close", "关闭").st(1)],
            ..Default::default()
        }
    }
    fn act(self: Rc<Self>, id: &str, v: &str) {
        match id {
            "screw" | "servo" => self.0.set(id, v == "1"),
            "copy" => {
                let t = format!("{:.3}", steps_per_mm(&self.0));
                if clip_set(&t) {
                    app().toast(&format!("已复制 {t}"));
                }
            }
            "close" => dlg::close(&self),
            _ => self.0.set(id, v),
        }
    }
}

pub fn stepper() {
    dlg::open(Rc::new(Stepper(Vals::new(json!({
        "screw":false,"servo":false,"angle":"1.8","micro":"16","ppr":"10000","gnum":"1","gden":"1","pitch":"2.0","teeth":"20","lead":"8.0","ratio":"1.0"
    })))));
}

// ==================== 字体格式转换 ====================

struct FontConvert {
    tool: Cell<usize>,
    v: Vals,
    meta: RefCell<String>,
}

const TOOLS: [&str; 3] = ["shptool", "gfonttool", "oldtool"];

/// 换掉文件名的扩展名（大小写不限）。
fn swap_ext(path: &str, old: &str, new: &str) -> String {
    let n = base_name(path);
    let cut = n.len().saturating_sub(old.len());
    if n.is_char_boundary(cut) && n[cut..].eq_ignore_ascii_case(old) {
        format!("{}{new}", &n[..cut])
    } else {
        n
    }
}

impl FontConvert {
    fn base(&self, id: &str) -> i32 {
        self.v.i(id, 30).clamp(0, 100) as i32
    }

    async fn pick(self: Rc<Self>) {
        match self.tool.get() {
            0 => {
                let Some(p) = pick_open("选择 AutoCAD .shp 字体文件", &["shp"], Some("font_shp")).await else { return };
                self.v.set("shp", p.as_str());
                let q = p.clone();
                let m = match free(move |_| ext::font_tool_inspect_shp(q)).await {
                    Ok(m) => {
                        self.v.set("name", if m.default_name.is_empty() { swap_ext(&p, ".shp", "") } else { m.default_name });
                        self.v.set("author", if m.default_author.is_empty() { "CAD".into() } else { m.default_author });
                        let k = if m.is_bigfont { "BIGFONT 中文大字体" } else { "标准 ASCII/Unicode 形文件" };
                        format!("识别成功：{k} · 共 {} 个定义块（度量 {}×{}）", m.block_count, m.width_metric, m.height_metric)
                    }
                    Err(e) => e,
                };
                *self.meta.borrow_mut() = m;
            }
            1 => {
                if let Some(p) = pick_open("选择 .gfont 字体", &["gfont"], Some("font_gfont")).await {
                    self.v.set("gf", p);
                }
            }
            _ => {
                if let Some(p) = pick_open("选择旧版字体文件", &["gfont"], None).await {
                    self.v.set("old", p);
                }
            }
        }
        app().touch();
    }

    async fn run(self: Rc<Self>) {
        let a = app();
        let v = &self.v;
        let t = |k: &str| v.s(k).trim().to_string();
        match self.tool.get() {
            0 => {
                let src = t("shp");
                if src.is_empty() {
                    return a.toast("请先选择 .shp 文件");
                }
                let name = if t("name").is_empty() { "cad_font".into() } else { t("name") };
                let Some(out) = pick_save("保存转换后的 .gfont 字体", &format!("{name}.gfont"), "gfont", Some("font_gfont")).await else { return };
                let req = ext::GuiShpImportReq {
                    shp_path: src,
                    output_path: Some(out),
                    font_name: t("name"),
                    author: t("author"),
                    description: t("desc"),
                    baseline_slider: self.base("base"),
                };
                if let Some(r) = ok(free(move |_| ext::font_tool_shp_to_gfont(req)).await) {
                    let miss = match (r.missing_count, &r.missing_file) {
                        (0, _) => String::new(),
                        (n, Some(f)) => format!("（缺失 {n} 个常用字，写在「{f}」里）"),
                        (n, None) => format!("（缺失 {n} 个常用字，清单没写出来）"),
                    };
                    a.toast(&format!("转换完成：共导出 {} 个字形{miss} → {}", r.glyph_count, r.output_path));
                }
            }
            1 => {
                let src = t("gf");
                if src.is_empty() {
                    return a.toast("请先选择 .gfont 文件");
                }
                let def = swap_ext(&src, ".gfont", ".shp");
                let Some(out) = pick_save("保存 AutoCAD .shp 形文件", &def, "shp", Some("font_shp")).await else { return };
                let req = ext::GuiShpExportReq {
                    gfont_path: src,
                    output_path: Some(out),
                    target_size: v.i("size", 96) as i32,
                    baseline_slider: self.base("gbase"),
                };
                if let Some(r) = ok(free(move |_| ext::font_tool_gfont_to_shp(req)).await) {
                    let skip = match r.skipped_count {
                        0 => String::new(),
                        n => format!("（跳过 {n} 个非 GBK 字符）"),
                    };
                    a.toast(&format!("导出成功：共写出 {} 个字符{skip} → {}", r.exported_count, r.output_path));
                }
            }
            _ => {
                let src = t("old");
                if src.is_empty() {
                    return a.toast("请先选择旧版字体文件");
                }
                let def = swap_ext(&src, ".gfont", "_v5.gfont");
                let Some(out) = pick_save("保存升级后的 v5 .gfont 字体", &def, "gfont", None).await else { return };
                if let Some(r) = ok(free(move |_| ext::font_tool_upgrade_old(src, Some(out))).await) {
                    a.toast(&format!("旧版字体升级完成：{r}"));
                }
            }
        }
    }
}

impl Dialog for FontConvert {
    fn view(&self) -> View {
        let v = &self.v;
        let file = |id: &str, label: &str, ph: &str, b: &str| {
            row(vec![txt(id, label, v.s(id)).live().tip(ph), btn("pick", b).sm().label(" ")])
        };
        let base = |id: &str, def: &str| {
            [nums(id, "基线位置 (0 ~ 100，默认 30)", v.s(id)).lim(0.0, 100.0, 1.0).live(), btn(def, "默认").xs().label(" ")]
        };
        let run = |t: &str| row(vec![gap(), btn("run", t).st(1)]);
        let rows = match self.tool.get() {
            0 => {
                let mut r = vec![
                    txt("name", "生成字体名称", v.s("name")).live().tip("如：工程仿宋"),
                    txt("author", "作者标识", v.s("author")).live(),
                ];
                r.extend(base("base", "base-def"));
                vec![
                    file("shp", "选择 AutoCAD 形文件 (.shp，支持普通形文件与 BIGFONT 大字体)", "请选择 .shp 源文件...", "选择 SHP"),
                    row(vec![note(&*self.meta.borrow())]),
                    rowg(8.0, r),
                    row(vec![txt("desc", "字体简介", v.s("desc")).live()]),
                    run("转换为 .gfont (v5)"),
                ]
            }
            1 => {
                let mut r = vec![nums("size", "目标 CAD 字模高度 (10 ~ 250，默认 96)", v.s("size")).lim(10.0, 250.0, 1.0).live()];
                r.extend(base("gbase", "gbase-def"));
                vec![
                    file("gf", "选择源手写字库 (.gfont)", "请选择 .gfont 文件...", "选择 GFont"),
                    rowg(8.0, r),
                    run("导出为 AutoCAD BIGFONT (.shp)"),
                ]
            }
            _ => vec![
                row(vec![note(
                    "提示：Rust 版内核已支持直接透明读取旧版 v0 明文字库，您也可以在此将旧版字库升级保存为加密压缩的 v5 标准 .gfont。",
                )]),
                file("old", "选择旧版 v0 字体文件", "选择旧版字体文件...", "浏览…"),
                run("升级另存为 v5 .gfont"),
            ],
        };
        let names = ["SHP 转 GFont (shptool)", "GFont 转 SHP (gfonttool)", "旧版 v0 字体升级 (oldtool)"];
        View {
            title: "字体格式转换工具（AutoCAD SHP 互转 & 旧版字体升级）".into(),
            wide: true,
            cards: vec![plain(vec![row(vec![seg("tool", "", &names, self.tool.get())])]), plain(rows)],
            foot: vec![btn("close", "关闭")],
            ..Default::default()
        }
    }
    fn act(self: Rc<Self>, id: &str, v: &str) {
        match id {
            "tool" => self.tool.set(int_or(v, 0).clamp(0, 2) as usize),
            "pick" => spawn(self.pick()),
            "run" => spawn(self.run()),
            "base-def" => self.v.set("base", "30"),
            "gbase-def" => self.v.set("gbase", "30"),
            "close" => dlg::close(&self),
            "enter" => {}
            _ => self.v.set(id, v),
        }
    }
}

pub fn font_convert(tool: &str) {
    dlg::open(Rc::new(FontConvert {
        tool: Cell::new(crate::side::idx(&TOOLS, tool)),
        v: Vals::new(json!({
            "shp":"","name":"","author":"CAD","base":"30","desc":"由 AutoCAD SHP 转换生成","gf":"","size":"96","gbase":"30","old":""
        })),
        meta: RefCell::new("选择 .shp 文件后将自动解析字体头与字符块数量。".into()),
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_offsets_match_java() {
        assert_eq!(line_offset(0, 20, 5, 30), 19);
        assert_eq!(line_offset(1, 20, 5, 0), 7);
        assert_eq!(line_offset(1, 20, 25, 0), 0);
        assert_eq!(line_offset(2, 20, 5, 3), 12);
    }

    #[test]
    fn paper_limits() {
        let ok = [210.0, 297.0, 26.0, 25.0, 25.0, 25.0, 25.0];
        assert_eq!(check_paper(ok.map(Some)), Ok(ok));
        let with = |i: usize, v: Option<f64>| {
            let mut x = ok.map(Some);
            x[i] = v;
            check_paper(x).is_err()
        };
        assert!(with(0, Some(10.0)) && with(1, None) && with(2, Some(1.5)) && with(2, Some(501.0)));
        assert!(with(3, Some(-1.0)) && with(4, Some(185.0)) && with(5, Some(272.0)));
    }

    #[test]
    fn stepper_formula() {
        let v = Vals::new(json!({"screw":false,"servo":false,"angle":"1.8","micro":"16","pitch":"2.0","teeth":"20","lead":"8","ratio":"1"}));
        assert_eq!(steps_per_mm(&v), 80.0);
        v.set("screw", true);
        assert_eq!(steps_per_mm(&v), 400.0);
        v.set("servo", true);
        assert_eq!(steps_per_mm(&v), 1250.0);
    }

    #[test]
    fn paths_and_names() {
        assert!(is_full_path("D:\\导出") && is_full_path("\\\\nas\\x") && is_full_path("/a"));
        assert!(!is_full_path("导出") && !is_full_path("D:") && !is_full_path("D:x"));
        assert_eq!(swap_ext("D:\\a\\字.GFONT", ".gfont", ".shp"), "字.shp");
        assert_eq!(swap_ext("a", ".gfont", ".shp"), "a");
    }
}
