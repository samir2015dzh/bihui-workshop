//! 三个文字编辑窗口：画布文字框、文字页「插入文字」、笔记 / 方格页「编辑内容」。

use crate::app::{app, excel, ok, word_apply, Sel};
use crate::dialogs::Vals;
use crate::dlg::{self, Dialog, View};
use crate::form::*;
use crate::js::{from, num, num_or, J};
use crate::rt::{call, clip_get, pick_open, sleep, spawn};
use crate::side::{idx, save_fmt, ALIGNS, ENCS};
use crate::U;
use serde_json::{json, Value};
use slint::ComponentHandle;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const SYMBOLS: [(&str, &str); 10] = [
    ("希腊字母", "αβγδεζηθικλμνξοπρστυφχψω\u{03C2}ΑΒΓΔΕΖΗΘΙΚΛΜΝΞΟΠΡΣΤΥΦΧΨΩ"),
    ("IPA 音标", "əɪʊæɑɔʌʃʒθðŋɹɾʔʰʲʷˈˌːˑɛɜɒɐɞɘɨɯɤɵøœɶɲɳɴɽʀʁħʕʢǀǁǂǃ"),
    ("罗马数字", "ⅠⅡⅢⅣⅤⅥⅦⅧⅨⅩⅪⅫⅰⅱⅲⅳⅴⅵⅶⅷⅸⅹⅺⅻ"),
    ("数学符号", "±×÷≠≈≡≤≥∞∑∏∫∮√∛∜∂∇∈∉⊂⊃⊆⊇∪∩∧∨¬∀∃∅∴∵∠⊥∥°′″‴℃"),
    ("电气单位", "Ωμµ∆∿⏚⏛⎓⌐∼≁≂≃≄≅‰‱Ǻ%㎡㎥㎜㎝㎞㎏"),
    ("机械制图", "⌀⌖⊥∥⌓⌭⌒∠∟⌐⊿△▽○□◇◎●◆※〓≌∽≅⊥⌇⌌⌍⌎⌏"),
    ("电气制图", "⏚⏛⎓⌁⊖⊕⊗⌬⌇⌦⌫⌧⌨⊥∠∟⌒℧℮⎔∘∙⏥⏦"),
    ("公差标注", "±∓≈≡≢⌓⌀⏤⅓⅔¼¾⅛⅜⅝⅞⁻⁺⁰¹²³⁴⁵⁶⁷⁸⁹₀₁₂₃₄₅₆₇₈₉"),
    ("箭头符号", "←↑→↓↔↕⇐⇑⇒⇓⇔⇕↖↗↘↙⇦⇧⇨⇩➔➜➤▶◀▲▼↺↻⟲⟳⤴⤵⇄⇆"),
    ("序号符号", "①②③④⑤⑥⑦⑧⑨⑩⑪⑫⑬⑭⑮⑴⑵⑶⑷⑸⑹⑺⑻⑼⑽⒈⒉⒊⒋⒌⒍⒎⒏⒐⒑"),
];

/// 两栏里左栏的宽度（宽弹窗内容区 926，中间隔 8）。
const HALF: f32 = 459.0;

type Done = Box<dyn FnOnce(String, Value)>;

enum Kind {
    /// 画布文字框；改已有的带元素编号。
    Box(Option<usize>),
    /// 插到文字页光标处。
    Insert,
    /// 整篇正文。
    Content(String, RefCell<Option<Done>>),
}

struct Editor {
    kind: Kind,
    v: Vals,
    fonts: RefCell<(Vec<String>, Vec<i64>)>,
    group: Cell<usize>,
    chars: RefCell<Vec<char>>,
    miss: RefCell<Vec<bool>>,
    seq: Cell<u64>,
    /// 点了符号、正等输入框报光标位置。
    pending: RefCell<String>,
    last: RefCell<String>,
    /// 刚导入、粘贴进来还没动过的正文：再换一份不用问。
    fresh: RefCell<String>,
    /// 刚打开时的样子。
    start: String,
}

fn word_fmt() -> Value {
    app().st.borrow().profile.get("wordFormat").cloned().unwrap_or_default()
}

fn not_empty(a: String, b: &str) -> String {
    if a.is_empty() {
        b.into()
    } else {
        a
    }
}

/// 请多行输入框报出光标位置，随后会收到 `ins.<id>` 动作。
pub fn ask_cursor(id: &str) {
    let a = app();
    let u = a.ui.global::<U>();
    u.set_ins_id(id.into());
    u.set_ins_seq(u.get_ins_seq() + 1);
}

/// 把 `ins` 插到输入框报来的位置（选中的文字被换掉），再把光标放到它后面。
pub fn insert_at(v: &Vals, key: &str, pos: &str, ins: &str) {
    let mut t = v.s(key);
    let mut p: Vec<usize> = pos.split(',').map(|x| x.trim().parse().unwrap_or(t.len()).min(t.len())).collect();
    p.resize(2, t.len());
    p.sort();
    if ins.is_empty() || !t.is_char_boundary(p[0]) || !t.is_char_boundary(p[1]) {
        return;
    }
    t.replace_range(p[0]..p[1], ins);
    let cur = (p[0] + ins.len()) as i32;
    v.set(key, t);
    put_caret(cur);
}

/// 正文框里的光标放到第 `pos` 个字节后面。
pub fn caret_to(id: &str, pos: usize) {
    app().ui.global::<U>().set_ins_id(id.into());
    put_caret(pos as i32);
}

fn put_caret(cur: i32) {
    spawn(async move {
        // 等新文字进了输入框再放光标
        sleep(30).await;
        let a = app();
        let u = a.ui.global::<U>();
        u.set_cur_pos(cur);
        u.set_cur_seq(u.get_cur_seq() + 1);
    });
}

impl Editor {
    fn new(kind: Kind, v: Value, fonts: (Vec<String>, Vec<i64>)) -> Rc<Self> {
        let v = Vals::new(v);
        Rc::new(Editor {
            kind,
            start: Self::mark(&v, &fonts),
            v,
            fonts: RefCell::new(fonts),
            group: Cell::new(0),
            chars: RefCell::default(),
            miss: RefCell::default(),
            seq: Cell::new(0),
            pending: RefCell::default(),
            last: RefCell::default(),
            fresh: RefCell::default(),
        })
    }

    /// 表单和字体连成一串。编码只管读文件，不算改动。
    fn mark(v: &Vals, fonts: &(Vec<String>, Vec<i64>)) -> String {
        let v: Vec<String> = v.mark().lines().filter(|l| !l.starts_with("enc=")).map(String::from).collect();
        format!("{}\n{fonts:?}", v.join("\n"))
    }

    fn groups() -> Vec<String> {
        std::iter::once("派生音标").chain(SYMBOLS.iter().map(|g| g.0)).map(String::from).collect()
    }

    /// 换了分类或字体：重查哪些符号写得出来。
    fn symbols(self: &Rc<Self>) {
        if !matches!(self.kind, Kind::Box(_)) {
            return;
        }
        let seq = self.seq.get() + 1;
        self.seq.set(seq);
        let chars: String = match self.group.get() {
            0 => app().st.borrow().derived.concat(),
            g => SYMBOLS[(g - 1).min(9)].1.into(),
        };
        let me = self.clone();
        spawn(async move {
            let (f, c) = (me.fonts.borrow().0.clone(), chars.clone());
            let have = call(move |s| bh_desk::check_symbol_support(s, f, c)).await.unwrap_or_default();
            if me.seq.get() == seq {
                let chars: Vec<char> = chars.chars().collect();
                *me.miss.borrow_mut() = (0..chars.len()).map(|i| have.get(i) == Some(&false)).collect();
                *me.chars.borrow_mut() = chars;
                app().touch();
            }
        });
    }

    /// 「首行对齐 / 段首缩进」两栏。
    fn format_row(&self) -> Row {
        let (last, auto_label, auto) = match self.kind {
            Kind::Box(_) => ("首行缩进", "段首自动空格缩进", "启用自动段首缩进"),
            Kind::Insert => ("制表缩进", "自动段落处理", "自动去除段首空白并缩进"),
            Kind::Content(..) => ("制表缩进", "自动段落处理", "自动段落缩进"),
        };
        // 没开自动段落、首行也不缩进：几格都用不上
        let dim = !self.v.b("autogp") && self.v.s("align") != ALIGNS[3];
        rowg(
            8.0,
            vec![
                seg("align", "首行对齐方式", &["左对齐", "居中", "右对齐", last], idx(&ALIGNS, &self.v.s("align"))).w(HALF),
                chk("autogp", auto, self.v.b("autogp")).label(auto_label),
                gap(),
                nums("gpnum", "", self.v.s("gpnum")).lim(1.0, 5.0, 1.0).live().w(58.0).label(" ").dim(dim),
                lbl("格").label(" ").dim(dim),
            ],
        )
    }

    /// 正文输入框上方的标题和按钮。
    fn text_rows(&self, title: &str, rows: f32, ph: &str) -> Vec<Row> {
        let big = matches!(self.kind, Kind::Box(_));
        let enc = idx(&ENCS, &self.v.s("enc"));
        let mut pick = sel("enc", "", &[if big { "自动探测编码" } else { "自动编码" }, "UTF-8", "GBK"], enc).xs().w(if big { 108.0 } else { 88.0 });
        pick.tip = "切换编码后会重新读取刚导入的文件".into();
        let mut imp = btn("import", if big { "导入 TXT / Word 正文" } else { "导入 TXT/Word" }).ico("folderOpen", 13.0);
        imp = if big { imp.sm() } else { imp.xs().st(2) };
        vec![
            rowg(6.0, vec![lbl(title), gap(), btn("clear", "清除").xs(), btn("paste", "粘贴").xs(), pick, imp]),
            row(vec![area("text", "", self.v.s("text"), rows, ph)]),
        ]
    }

    /// 要整段换掉（清掉）正文了：里面有自己写的字先问一句。这里没有撤销，换掉就找不回来。
    async fn swap_ok(&self) -> bool {
        let t = self.v.s("text");
        t.trim().is_empty() || t == *self.fresh.borrow() || dlg::confirm_with("换掉正文", "窗口里的正文会整段换掉，不能撤销。要继续吗？", "继续", "取消", true).await
    }

    fn put_text(&self, t: String) {
        *self.fresh.borrow_mut() = t.clone();
        self.v.set("text", t);
    }

    async fn load(self: Rc<Self>, path: String) {
        let enc = self.v.s("enc");
        let r = call(move |_| bh_desk::import_document_text(path, (!enc.is_empty()).then_some(enc))).await;
        let Some(t) = ok(r) else { return };
        if !self.swap_ok().await {
            return;
        }
        let a = app();
        let n = t.chars().count();
        if matches!(self.kind, Kind::Box(_)) {
            if t.trim().is_empty() {
                return a.toast("文档中没有可提取的正文文字");
            }
            a.toast(&format!("已导入 {n} 个字符"));
        } else {
            a.toast(&format!("已提取 {n} 个字符"));
        }
        self.put_text(t);
        a.touch();
    }

    fn insert_symbol(&self, pos: &str) {
        let ch = std::mem::take(&mut *self.pending.borrow_mut());
        insert_at(&self.v, "text", pos, &ch);
    }

    fn fmt(&self) -> Value {
        let cs = not_empty(self.v.s("enc"), &not_empty(word_fmt().s("charset"), "GBK"));
        json!({"charset":cs,"autoGp":self.v.b("autogp"),"gpNum":self.v.i("gpnum", 1).clamp(1, 5),"firstLineAlign":self.v.s("align")})
    }

    async fn submit(self: Rc<Self>) {
        // 连点两下只提交一次（不然画布上两个一样的文字框、正文插两遍）
        let Some(_g) = dlg::submitting(&*self) else { return };
        let text = self.v.s("text");
        let (f, c) = self.fonts.borrow().clone();
        match &self.kind {
            Kind::Box(id) => {
                let v = &self.v;
                let fmt = self.fmt();
                let cs = not_empty(v.s("enc"), &word_fmt().s("charset"));
                let req = json!({
                    "id": id, "name": not_empty(v.s("name").trim().into(), "文字框"), "text": text,
                    "xMm": v.n("x", 15.0), "yMm": v.n("y", 15.0), "widthMm": v.n("w", 120.0).max(5.0), "sizeMm": v.n("size", 8.0).max(0.1),
                    "spaceMm": v.n("space", 1.0), "lineGapOffsetMm": v.n("lgo", 1.0), "rotationDeg": v.n("rot", 0.0), "fonts": f, "chances": c,
                    "autoGp": fmt["autoGp"], "gpNum": fmt["gpNum"], "firstLineAlign": fmt["firstLineAlign"],
                    "charset": if cs.is_empty() { Value::Null } else { cs.into() },
                });
                let Some(q) = ok(from(req)) else { return };
                if !excel(move |s| bh_desk::excel_upsert_text(s, q)).await {
                    return;
                }
            }
            Kind::Insert => {
                if text.is_empty() {
                    return app().toast("请输入要插入的文字");
                }
                let fmt = self.fmt();
                save_fmt(fmt.clone());
                let op = {
                    let a = app();
                    let st = a.st.borrow();
                    let (p, w) = (&st.wordp, &st.word);
                    json!({
                        "op":"insertFormatted","pos":w.cursor,"selStart":w.start,"selEnd":w.end,"text":text,"fmt":fmt,
                        "charSpaceMm":num(p.n("charSpaceMm", 1.0)),"textSizePct":num(p.n("textSizePct", 100.0))
                    })
                };
                if ok(word_apply(op).await).is_none() {
                    return;
                }
            }
            Kind::Content(_, done) => {
                let fmt = self.fmt();
                save_fmt(fmt.clone());
                if let Some(done) = done.borrow_mut().take() {
                    done(text.clone(), fmt);
                }
            }
        }
        dlg::close(&self);
        dlg::warn_missing(f, text).await;
    }
}

impl Dialog for Editor {
    fn dirty(&self) -> bool {
        Self::mark(&self.v, &self.fonts.borrow()) != self.start
    }
    fn view(&self) -> View {
        let v = &self.v;
        let (title, cards, ok) = match &self.kind {
            Kind::Box(id) => {
                let nf = |id: &str, label: &str, step: f64| nums(id, label, v.s(id)).step(step).live();
                let mut rows = grid(
                    4,
                    vec![
                        txt("name", "元素名称", v.s("name")).live(),
                        nf("w", "排版框宽 (mm)", 1.0),
                        nf("x", "坐标 X (mm)", 1.0),
                        nf("y", "坐标 Y (mm)", 1.0),
                        nf("size", "字号 / 行高 (mm)", 0.5),
                        nf("space", "字间距 (mm)", 0.2),
                        nf("lgo", "行距微调 (mm)", 0.5),
                        nf("rot", "旋转角度 (°)", 1.0),
                    ],
                );
                rows.push(self.format_row());
                let (f, c) = self.fonts.borrow().clone();
                let tags = app().st.borrow().font_tags(&f, &c);
                let miss = self.miss.borrow();
                let n = miss.iter().filter(|x| **x).count();
                let note = match (miss.is_empty(), n) {
                    (true, _) => String::new(),
                    (_, 0) => "当前分类全部符号均可写出".into(),
                    _ => format!("置灰的 {n} 个符号在所选字体中缺字形"),
                };
                let cards = vec![
                    plain(rows),
                    plain(vec![
                        row(vec![
                            lbl("手写字体组合（支持多款字体按权重自然混排）"),
                            gap(),
                            btn("fonts", "打开真迹字体画廊选择...").xs().st(2).ico("font", 13.0),
                        ]),
                        row(vec![fonts("fonts", "", tags, "更换 / 混排")]),
                    ]),
                    plain(self.text_rows("文字内容", 5.0, "输入要书写的中英文段落...")),
                    card(
                        "专业符号面板（点击插入光标处）",
                        vec![lbl(note)],
                        vec![
                            row(vec![tabs("group", &Self::groups(), self.group.get())]),
                            row(vec![chips("chip", self.chars.borrow().iter().map(char::to_string).collect(), miss.clone())]),
                        ],
                    ),
                ];
                let edit = id.is_some();
                (if edit { "编辑手写文字框" } else { "添加手写文字框" }.to_string(), cards, if edit { "更新文字框" } else { "放入画布" })
            }
            Kind::Insert => {
                let ph = "在此输入或粘贴多段文字，确认后将插入当前画布光标处...";
                let cards = vec![plain(vec![self.format_row()]), plain(self.text_rows("待插入正文", 8.0, ph))];
                ("插入文字段落（支持自动分段与首行对齐）".into(), cards, "插入到光标处")
            }
            Kind::Content(t, _) => {
                (t.clone(), vec![plain(vec![self.format_row()]), plain(self.text_rows("正文内容", 10.0, ""))], "确定并排版")
            }
        };
        View { title, wide: true, protect: true, cards, foot: vec![btn("cancel", "取消"), btn("ok", ok).st(1)], ..Default::default() }
    }

    fn act(self: Rc<Self>, id: &str, v: &str) {
        let is_box = matches!(self.kind, Kind::Box(_));
        match id {
            "align" => self.v.set("align", ALIGNS[num_or(v, 0.0).clamp(0.0, 3.0) as usize]),
            "autogp" => self.v.set("autogp", v == "1"),
            "fonts" => {
                let (f, c) = self.fonts.borrow().clone();
                crate::fontcat::open(f, c, false, move |f, c| {
                    *self.fonts.borrow_mut() = (f, c);
                    self.symbols();
                    app().touch();
                });
            }
            "clear" => spawn(async move {
                if self.swap_ok().await {
                    self.put_text(String::new());
                    if !is_box {
                        self.last.borrow_mut().clear();
                    }
                    app().touch();
                }
            }),
            "paste" => match clip_get() {
                Some(t) if !t.is_empty() => spawn(async move {
                    if self.swap_ok().await {
                        self.put_text(t.replace("\r\n", "\n"));
                        app().touch();
                    }
                }),
                Some(_) => {}
                None => app().toast("无法读取剪贴板，请按 Ctrl+V"),
            },
            "enc" => {
                let e = ENCS[num_or(v, 0.0).clamp(0.0, 2.0) as usize];
                self.v.set("enc", e);
                if is_box && !e.is_empty() && word_fmt().is_object() {
                    let mut f = word_fmt();
                    f.put("charset", e);
                    save_fmt(f);
                }
                let last = self.last.borrow().clone();
                if !last.is_empty() && (is_box || last.to_lowercase().ends_with(".txt")) {
                    spawn(self.load(last));
                }
            }
            "import" => spawn(async move {
                let t = if is_box { "选择 TXT 或 Word 文档 (.txt / .docx / .doc)" } else { "导入 TXT / Word 文档" };
                if let Some(p) = pick_open(t, &["txt", "docx", "doc"], (!is_box).then_some("doc_text")).await {
                    *self.last.borrow_mut() = p.clone();
                    self.load(p).await;
                }
            }),
            "group" => {
                self.group.set(num_or(v, 0.0) as usize);
                self.symbols();
            }
            "chip" => {
                *self.pending.borrow_mut() = v.into();
                ask_cursor("d.text");
            }
            "ins.text" => self.insert_symbol(v),
            "cancel" => spawn(async move {
                dlg::quit(self).await;
            }),
            "ok" => spawn(self.submit()),
            "enter" => {}
            _ => self.v.set(id, v),
        }
    }
}

/// 新建（`None`）或修改画布文字框。
pub fn text_box(el: Option<Sel>) {
    let a = app();
    let st = a.st.borrow();
    let raw = el.as_ref().map(|e| (*e.raw).clone()).unwrap_or_default();
    let pi = raw.get("pageInfo").cloned().unwrap_or_default();
    // 新建时沿用「编辑内容」的格式
    let mut fmt = json!({"autoGp":true,"gpNum":1,"firstLineAlign":"LEFT"});
    fmt.merge(st.profile.get("wordFormat").cloned().unwrap_or_default());
    let cs = fmt.s("charset");
    fmt.merge(serde_json::from_str(&raw.s("contentFormat")).unwrap_or_default());
    let f = st.eff_fonts(&pi.strs("fontPath"));
    let c = st.eff_chances(&f, &pi.nums("fontChance"));
    let r1 = |x: f64| num((x * 10.0).round() / 10.0);
    let g = |k: fn(&Sel) -> f64, d: f64| el.as_ref().map_or(d, k);
    let v = json!({
        "name": el.as_ref().map_or("文字框", |e| e.name.as_str()),
        "w": r1(raw.n("maxWidthMm", g(|e| e.w, 120.0))), "x": r1(g(|e| e.x, 20.0)), "y": r1(g(|e| e.y, 20.0)), "rot": r1(g(|e| e.rot, 0.0)),
        "size": num(pi.n("lineGap", 8.0)), "space": num(pi.n("space", 1.0)), "lgo": num(pi.n("lineGapOffset", 1.0)),
        "align": not_empty(fmt.s("firstLineAlign"), "LEFT"), "autogp": fmt.b("autoGp"), "gpnum": fmt.i("gpNum", 1),
        "enc": if ENCS.contains(&cs.as_str()) { cs } else { String::new() },
        "text": if el.is_some() { raw.s("text") } else { "春眠不觉晓，处处闻啼鸟。\n夜来风雨声，花落知多少。".into() },
    });
    drop(st);
    let d = Editor::new(Kind::Box(el.map(|e| e.id)), v, (f, c));
    d.symbols();
    dlg::open(d);
}

fn start_vals(f: &Value, text: String) -> Value {
    let cs = word_fmt().s("charset");
    json!({
        "align": not_empty(f.s("firstLineAlign"), "LEFT"), "autogp": f.get("autoGp") != Some(&Value::Bool(false)), "gpnum": f.i("gpNum", 1),
        "enc": if ENCS.contains(&cs.as_str()) { cs } else { String::new() }, "text": text,
    })
}

/// 文字页「插入文字」。
pub fn word_insert(fonts: Vec<String>) {
    dlg::open(Editor::new(Kind::Insert, start_vals(&word_fmt(), String::new()), (fonts, vec![])));
}

/// 笔记 / 方格页「编辑内容」；确定后把正文和段落格式交给 `done`。
pub fn content(title: &str, p: &Value, fonts: Vec<String>, done: impl FnOnce(String, Value) + 'static) {
    let kind = Kind::Content(title.into(), RefCell::new(Some(Box::new(done))));
    dlg::open(Editor::new(kind, start_vals(p, p.s("text")), (fonts, vec![])));
}
