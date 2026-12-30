//! LaTeX 公式窗口（网页版 `openFormulaModal`）。

use crate::app::{app, excel, Sel};
use crate::board;
use crate::dialogs::Vals;
use crate::dlg::{self, CvEv, Dialog, View};
use crate::editor::{ask_cursor, insert_at};
use crate::form::*;
use crate::js::{from, num, parse_f, J};
use crate::painter::{polys_f64, Painter};
use crate::grab;
use crate::rt::{call, spawn};
use crate::formula_lib::{Hit, Lib};
use bh_desk::{FormulaPreviewResp, HandSet};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// 片段：按钮字、插入的源码、悬停说明。
const SNIPPETS: [(&str, &str, &str); 12] = [
    ("a⁄b 分式", r"\frac{a}{b}", r"分式 \frac{分子}{分母}"),
    ("√ 根号", r"\sqrt{x}", r"平方根 \sqrt{x}，n 次根 \sqrt[n]{x}"),
    ("xⁿ 上标", "x^{2}", "上标 x^{2}"),
    ("x_i 下标", "x_{i}", "下标 x_{i}"),
    ("Σ 求和", r"\sum_{i=1}^{n} ", r"求和 \sum_{下限}^{上限}"),
    ("∫ 积分", r"\int_{a}^{b} f(x)\,dx", r"定积分 \int_{a}^{b}"),
    ("lim 极限", r"\lim_{x\to 0} ", r"极限 \lim_{x\to 0}"),
    ("( ) 矩阵", r"\begin{pmatrix} a & b \\ c & d \end{pmatrix}", r"2×2 矩阵；& 分列，\\ 换行"),
    ("αβ 希腊", r"\alpha \beta \gamma \theta \pi", r"希腊字母 \alpha \beta …"),
    ("化学式", r"\ce{2H2 + O2 ->[点燃] 2H2O}", "化学方程式 \\ce{…}：箭头后面方括号写条件，^ 气体，v 沉淀"),
    ("条件箭头", r"\xrightarrow[\Delta]{\text{催化剂}} ", "箭头上下都能写条件"),
    ("≤ ≠ ±", r"\leq \geq \neq \pm ", r"比较与正负号 \leq \geq \neq \pm"),
];

const QUAD: &str = r"x = \frac{-b \pm \sqrt{b^2 - 4ac}}{2a}";

const PRESETS: [(&str, &str); 5] = [
    ("求根公式", QUAD),
    ("二项式与数集", r"(x+y)^n = \sum_{k=0}^{n} \binom{n}{k} x^{n-k} y^k, \quad x \in \mathbb{R}"),
    ("极限与导数", r"f'(x) \xrightarrow[\Delta x \to 0]{\text{limit}} \frac{df}{dx}"),
    ("上下花括号", r"\underbrace{a_1 + a_2 + \cdots + a_n}_{n\text{ terms}} = S_n"),
    ("多行积分方程", r"a^2 + b^2 = c^2 \\ \int_0^{\infty} e^{-x^2} dx = \frac{\sqrt{\pi}}{2}"),
];

struct Formula {
    id: Option<usize>,
    v: Vals,
    seq: Cell<u64>,
    /// 点了片段、正等输入框报光标位置。
    pending: Cell<usize>,
    /// 还不能确定的原因；第二项为真是填错了，为假是还没填。
    problem: RefCell<(String, bool)>,
    shown: RefCell<Option<FormulaPreviewResp>>,
    size: Cell<(f32, f32)>,
    lib: Rc<Lib>,
    /// 手写时用的字体。
    fonts: Vec<String>,
    /// 源码是自己写的（或认出来的、原来就有的）：换成示例、模板之前先问。
    wrote: Cell<bool>,
    /// 刚打开时的样子。
    start: String,
}

impl Formula {
    fn hand(&self) -> Option<HandSet> {
        self.v.b("hand").then(|| HandSet { fonts: self.fonts.clone(), wobble: self.v.n("wobble", 40.0) })
    }

    fn size_mm(&self) -> f64 {
        self.v.n("size", 8.0).max(1.0)
    }

    fn set_problem(&self, t: &str, bad: bool) {
        *self.problem.borrow_mut() = (t.into(), bad);
        app().touch();
    }

    /// 公式识图：图发到云端认成 LaTeX，填进输入框给人核对。
    async fn scan(self: Rc<Self>, gb: grab::Grabbed) {
        let Some(_once) = crate::dlg::submitting(&*self) else { return app().toast("上一张还在识别，稍等") };
        self.preview();
        let local = call(|s| Ok(bh_desk::ocr::settings(s).engine == bh_desk::ocr::Engine::Local)).await.unwrap_or(false);
        if !local && crate::ocr::cloud_ok().await.is_none() {
            return;
        }
        let f = gb.frame;
        let r = crate::ocr::waiting("正在识别公式…", move |s, stop| bh_desk::ocr::formula(s, &f.rgba, f.w, f.h, stop)).await;
        match r {
            Ok((t, yuan)) => {
                let now = self.v.s("latex");
                let t = if !self.wrote.get() || now.trim().is_empty() {
                    t
                } else {
                    match dlg::choose("公式认出来了", "输入框里已经有公式。认出来的这条放哪儿？换掉的不能撤销。", "接在后面", "换掉原来的", false).await {
                        Some(true) => format!("{now} {t}"),
                        Some(false) => t,
                        None => return,
                    }
                };
                self.v.set("latex", t);
                self.wrote.set(true);
                self.preview();
                app().toast(&if local {
                    "公式已在本机认出来，核对一下再放入画布".to_string()
                } else {
                    format!("公式已认出来，核对一下再放入画布（本次约 ¥{yuan:.4}）")
                });
            }
            Err(e) if e == bh_desk::ocr::HALTED => app().toast(&e),
            Err(e) if e == bh_desk::ocr::NO_KEY => crate::ocr::no_key().await,
            Err(e) => app().toast(&format!("公式识别没成功：{e}")),
        }
    }

    fn preview(self: &Rc<Self>) {
        let seq = self.seq.get() + 1;
        self.seq.set(seq);
        let tex = self.v.s("latex");
        if tex.trim().is_empty() {
            *self.shown.borrow_mut() = None;
            return self.set_problem("输入 LaTeX 公式，或点上面的模板", false);
        }
        if parse_f(&self.v.s("size")).is_none_or(|x| x <= 0.0) {
            return self.set_problem("字号要填大于 0 的数字（毫米）", true);
        }
        let (me, mm, hand) = (self.clone(), self.size_mm(), self.hand());
        spawn(async move {
            let r = call(move |s| bh_desk::excel_preview_formula_hand(s, tex, mm, hand)).await;
            if me.seq.get() != seq {
                return;
            }
            match r {
                Ok(r) => {
                    *me.shown.borrow_mut() = Some(r);
                    if !crate::dlg::is_open(&*me) {
                        return;
                    }
                    if crate::dlg::paint_ok(&*me) {
                        me.paint();
                    }
                    me.set_problem("", false);
                }
                Err(e) => {
                    *me.shown.borrow_mut() = None;
                    me.set_problem(&format!("公式语法有误（检查括号 {{ }} 是否成对、命令是否拼错）：{e}"), true);
                }
            }
        });
    }

    /// 换成示例、模板里的一条；自己写过的先问，换掉就找不回来。
    async fn swap(self: Rc<Self>, t: String) {
        let now = self.v.s("latex");
        if self.wrote.get() && !now.trim().is_empty() && now != t && !dlg::confirm_with("换掉公式", "输入框里的公式会整条换掉，不能撤销。要继续吗？", "换掉", "取消", true).await {
            return;
        }
        self.v.set("latex", t);
        self.wrote.set(false);
        self.back();
        self.preview();
        app().touch();
    }

    /// 从模板库回到编辑页。
    fn back(&self) {
        if self.lib.on.replace(false) {
            board::scroll_to(0.0, 0.0, (1.0, 1.0), (1.0, 1.0));
            self.paint();
        }
    }

    fn paint(&self) {
        if self.lib.on.get() {
            return self.lib.paint();
        }
        let (w, h) = self.size.get();
        let mut p = Painter::new(w, h);
        if let Some(r) = &*self.shown.borrow() {
            fit_polys(&mut p, &polys_f64(&r.paths), r.width_mm as f32, r.height_mm as f32, w, h);
        }
        board::show(p, w, h);
    }

    async fn submit(self: Rc<Self>) {
        if !self.problem.borrow().0.is_empty() {
            return;
        }
        let Some(_once) = crate::dlg::submitting(&*self) else { return };
        let v = &self.v;
        let name = Some(v.s("name").trim().to_string()).filter(|s| !s.is_empty()).unwrap_or("公式".into());
        let (id, tex, mm) = (self.id, v.s("latex"), self.size_mm());
        let (x, y, rot) = (v.n("x", 25.0) as f32, v.n("y", 40.0) as f32, v.n("rot", 0.0) as f32);
        let hand = self.hand();
        if excel(move |s| bh_desk::excel_upsert_formula(s, id, name, tex, mm, x, y, rot, hand)).await {
            dlg::close(&self);
        }
    }
}

/// 把折线居中缩放进 `w × h`（网页版 `drawPolysOnCanvas`）。
fn fit_polys(p: &mut Painter, polys: &[Vec<[f32; 2]>], wmm: f32, hmm: f32, w: f32, h: f32) {
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for q in polys.iter().flatten() {
        (x0, y0, x1, y1) = (x0.min(q[0]), y0.min(q[1]), x1.max(q[0]), y1.max(q[1]));
    }
    if x0 > x1 {
        return;
    }
    let (sw, sh) = ((x1 - x0).max(1.0).max(wmm * 0.35), (y1 - y0).max(1.0).max(hmm * 0.5));
    let k = ((w - 20.0) / sw).min((h - 12.0) / sh).max(0.001);
    p.stroke_color(board::colors().ink);
    p.width(1.25);
    p.round_caps();
    let (ox, oy) = ((w - (x1 - x0) * k) * 0.5 - x0 * k, (h - (y1 - y0) * k) * 0.5 - y0 * k);
    p.stroke_world(&crate::painter::polys_to_cmds(polys), ox, oy, k);
}

impl Dialog for Formula {
    /// 在模板库里点 ×、按 Esc 是回编辑页，不是关窗口。
    fn on_x(&self) -> bool {
        let on = self.lib.on.get();
        if on {
            self.back();
            app().touch();
        }
        on
    }
    fn dirty(&self) -> bool {
        self.v.mark() != self.start
    }
    fn repaint(self: Rc<Self>) {
        self.paint();
    }
    fn view(&self) -> View {
        if self.lib.on.get() {
            return View { title: "公式模板库".into(), cards: self.lib.cards(), foot: vec![btn("lib.back", "返回编辑")], ..Default::default() };
        }
        let v = &self.v;
        let snip = |r: std::ops::Range<usize>| {
            rowg(6.0, r.map(|i| btn(&format!("sn{i}"), SNIPPETS[i].0).sm().tip(SNIPPETS[i].2).grow(1.0)).collect())
        };
        let nf = |id: &str, label: &str, step: f64| nums(id, label, v.s(id)).step(step).live();
        let (problem, bad) = self.problem.borrow().clone();
        let dim = match &*self.shown.borrow() {
            Some(r) if problem.is_empty() => {
                format!("{:.1} × {:.1} mm（{} 笔）", r.width_mm, r.height_mm, r.paths.len())
            }
            _ => String::new(),
        };
        let mut presets: Vec<C> = PRESETS.iter().enumerate().map(|(i, p)| btn(&format!("pr{i}"), p.0).sm()).collect();
        presets.push(gap());
        let mut prev = Vec::new();
        if !problem.is_empty() {
            prev.push(row(vec![para(&problem, if bad { 11 } else { 10 })]));
        }
        prev.push(row(vec![board(150.0, false)]));
        let edit = self.id.is_some();
        View {
            title: if edit { "编辑数学公式" } else { "添加 LaTeX 数学公式" }.into(),
            protect: true,
            cards: vec![
                card(
                    "插入到光标处",
                    vec![
                        btn("scan", "识图").sm().ico("camera", 13.0).tip("拍照、截图或打开图片，把印刷或手写的公式认成 LaTeX（云端）"),
                        btn("lib", format!("公式模板库（{} 条）", bh_desk::formula_library::all().len())).sm().st(2),
                    ],
                    vec![snip(0..6), snip(6..12).pad(-1.0)],
                ),
                plain(vec![row(vec![lbl("整条示例（替换输入框）")]), rowg(5.0, presets).pad(-5.0)]),
                plain(vec![row(vec![area("latex", r"LaTeX 公式源码（多行公式请用 \\ 分隔）", v.s("latex"), 3.0, "").mono()])]),
                plain(grid(
                    5,
                    vec![
                        txt("name", "元素名称", v.s("name")).live(),
                        nf("size", "字号 (mm)", 0.5),
                        nf("rot", "旋转 (°)", 1.0),
                        nf("x", "坐标 X (mm)", 1.0),
                        nf("y", "坐标 Y (mm)", 1.0),
                    ],
                )),
                plain(vec![rowg(
                    14.0,
                    vec![
                        segmini("hand", &["印刷体", "手写体"], v.b("hand") as usize),
                        range("wobble", "横线起伏", v.n("wobble", 40.0), 0.0, 100.0).step(5.0).off(!v.b("hand")).grow(1.0),
                        C { s: 0.0, ..para("手写体用「字体」里选的手写字体，缺的符号自动补单线笔画", 0) },
                    ],
                )]),
                card("实时预览", vec![para(dim, 0).grow(0.0)], prev),
            ],
            foot: vec![
                btn("keep", "存为模板").off(!problem.is_empty()),
                btn("cancel", "取消"),
                btn("ok", if edit { "更新公式" } else { "放入画布" }).st(1).off(!problem.is_empty()),
            ],
            ..Default::default()
        }
    }

    fn act(self: Rc<Self>, id: &str, v: &str) {
        let raw = id.strip_prefix("in.").unwrap_or(id);
        if raw == "lib.back" {
            return self.back();
        }
        if raw.starts_with("lib.") {
            return self.lib.act(raw, v);
        }
        let n = |p: &str| id.strip_prefix(p).and_then(|x| x.parse::<usize>().ok());
        if let Some(i) = n("sn") {
            self.pending.set(i);
            return ask_cursor("d.latex");
        }
        if let Some(i) = n("pr") {
            return spawn(self.swap(PRESETS[i].1.into()));
        }
        match id {
            "ins.latex" => {
                insert_at(&self.v, "latex", v, SNIPPETS[self.pending.get()].1);
                self.wrote.set(true);
                self.preview();
            }
            "lib" => self.lib.open(),
            "scan" => {
                if crate::dlg::is_submitting(&*self) {
                    return app().toast("上一张还在识别，稍等");
                }
                let me = self.clone();
                grab::open("取图：公式识图", "下一步：识别公式", move |gb| {
                    spawn(me.clone().scan(gb));
                });
            }
            "keep" => self.lib.keep(self.v.s("name"), self.v.s("latex")),
            "hand" => {
                self.v.set("hand", v == "1");
                self.preview();
            }
            "wobble" | "in.wobble" => {
                self.v.set("wobble", v);
                self.preview();
            }
            "cancel" => spawn(async move {
                dlg::quit(self).await;
            }),
            "ok" | "ctrl-enter" => spawn(self.submit()),
            "enter" => {}
            _ => {
                self.v.set(id, v);
                if id == "latex" {
                    self.wrote.set(true);
                }
                if id == "latex" || id == "size" {
                    self.preview();
                }
            }
        }
    }

    fn canvas(self: Rc<Self>, e: CvEv) {
        if self.lib.on.get() {
            match e {
                CvEv::Size(w, h) => self.lib.resize(w, h),
                CvEv::Move(x, y) => self.lib.hover(x, y),
                CvEv::Press { x, y, .. } => {
                    if let Hit::Use(t) = self.lib.press(x, y) {
                        spawn(self.swap(t));
                    }
                }
                _ => {}
            }
        } else if let CvEv::Size(w, h) = e {
            self.size.set((w, h));
            self.paint();
        }
    }

    fn closed(self: Rc<Self>) {
        self.seq.set(self.seq.get() + 1);
        // 模板还在后台排：别再往画板上画，那时画板可能已经是别的窗口的了
        self.lib.on.set(false);
        board::clear();
    }
}

/// 新建（`None`）或修改公式。
pub fn open(el: Option<Sel>) {
    board::clear();
    let raw = el.as_ref().map(|e| (*e.raw).clone()).unwrap_or_default();
    let g = |k: fn(&Sel) -> f64, d: f64| num(el.as_ref().map_or(d, k));
    let v = json!({
        "name": el.as_ref().map_or("公式", |e| e.name.as_str()),
        "latex": if raw.get("latex").is_some() { raw.s("latex") } else { QUAD.into() },
        "size": num(raw.n("sizeMm", 8.0)), "rot": g(|e| e.rot, 0.0), "x": g(|e| e.x, 25.0), "y": g(|e| e.y, 40.0),
        "hand": if el.is_some() { raw.b("hand") } else { true }, "wobble": num(raw.n("wobble", 40.0)),
    });
    let fonts = raw.get("handFont").and_then(|f| from(f.clone()).ok()).filter(|_| raw.b("hand")).unwrap_or_else(|| {
        let a = app();
        let st = a.st.borrow();
        st.profile.get("fontsDialog").and_then(|f| f.get("fontsName")).and_then(|f| from(f.clone()).ok()).unwrap_or_default()
    });
    let v = Vals::new(v);
    let d = Rc::new(Formula {
        lib: Lib::new(),
        wrote: Cell::new(el.is_some()),
        start: v.mark(),
        fonts,
        id: el.map(|e| e.id),
        v,
        seq: Cell::new(0),
        pending: Cell::new(0),
        problem: RefCell::default(),
        shown: RefCell::default(),
        size: Cell::new((780.0, 148.0)),
    });
    d.preview();
    dlg::open(d);
}
