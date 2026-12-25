//! 左侧参数栏：12 个页签的内容和动作，照 `app.js` 的 `renderSidePanel`。

use crate::app::{app, base_name, default_opts, excel, flush_pending, ok, refresh, word_apply, word_do, word_insert, App, Sel, St};
use crate::dialogs as dg;
use crate::dlg;
use crate::form::*;
use crate::js::{from, int_or, js, num, num_or, show, J};
use crate::rt::{call, clip_get, pick_open, pick_save, spawn};
use bh_desk::commands_ext as ext;
use serde_json::{json, Value};

pub const ALIGNS: [&str; 4] = ["LEFT", "CENTER", "RIGHT", "TAB"];
const WALIGNS: [&str; 4] = ["Left", "Center", "Right", "Disperse"];
pub const ENCS: [&str; 3] = ["", "UTF-8", "GBK"];
const PRESETS: [(f32, f32); 5] = [(21.0, 29.7), (14.8, 21.0), (17.6, 25.0), (18.4, 26.0), (13.0, 18.4)];
const DOTS: [&str; 3] = ["OrderedBayer", "ErrorDiffusion", "RandomStipple"];
const VENCS: [&str; 3] = ["Auto", "UTF-8", "GBK"];
const IMG_EXT: [&str; 7] = ["png", "jpg", "jpeg", "bmp", "gif", "webp", "pdf"];

pub fn idx(list: &[&str], v: &str) -> usize {
    list.iter().position(|x| *x == v).unwrap_or(0)
}

/// 完整的纸张信息，`over` 里的项盖过默认值。
pub fn page_info(over: Value) -> Value {
    let mut v = json!({
        "name":"默认","pageWidth":210,"pageHeight":297,"leftGap":25,"rightGap":25,"topGap":25,"bottomGap":25,"lineGap":0,"lineNum":28,
        "fontSize":100,"baseLine":0,"isDefault":false,"fontPath":null,"fontChance":null,"space":1.0,"lineGapOffset":0,
        "contentAlign":"Center","alignOffsetX":0,"alignOffsetY":0,"alignOffsetXMax":0,"alignOffsetYMax":0,"rotation":0
    });
    v.merge(over);
    v
}

fn take_fonts(p: &mut Value, src: &Value) {
    for (k, s) in [("fonts", "fontPath"), ("chances", "fontChance")] {
        let l = src.list(s);
        if !l.is_empty() {
            p.put(k, l);
        }
    }
}

/// 文字页纸张 → 参数（`keep` 为真时行数直接取，不把 0 补成 26）。
pub fn apply_word_paper(p: &mut Value, h: &Value, keep: bool) {
    for (k, s) in [
        ("pageWidthMm", "pageWidth"),
        ("pageHeightMm", "pageHeight"),
        ("leftGapMm", "leftGap"),
        ("rightGapMm", "rightGap"),
        ("topGapMm", "topGap"),
        ("bottomGapMm", "bottomGap"),
    ] {
        p.put(k, num(h.n(s, 0.0)));
    }
    let n = h.i("lineNum", 26);
    p.put("lineNum", if n == 0 && !keep { 26 } else { n });
    take_fonts(p, h);
}

/// 信纸模板 → 笔记页参数。
pub fn apply_note_tpl(p: &mut Value, h: &Value) {
    apply_word_paper(p, h, true);
    let f = h.n("fontSize", 0.0);
    p.put("fontSizePct", num(if f == 0.0 { 95.0 } else { f }));
    p.put("spaceMm", num(h.n("space", 1.0)));
}

/// 格子模板 → 格子页参数。
pub fn apply_grid_tpl(p: &mut Value, t: &Value) {
    for (k, s) in [("widthMm", "b"), ("heightMm", "c"), ("rowGapMm", "d"), ("colGapMm", "e"), ("cols", "f"), ("rows", "g")] {
        p.put(k, num(t.n(s, 0.0)));
    }
    let h = t.get("h").cloned().unwrap_or_default();
    let f = h.n("fontSize", 0.0);
    p.put("fontSizePct", num(if f == 0.0 { 100.0 } else { f }));
    take_fonts(p, &h);
}

// ==================== 内容 ====================

pub fn view(a: &App) -> Vec<Card> {
    let m = a.st.borrow().mode;
    match m {
        2 => canvas(a),
        0 => sheet_page(&a.st.borrow(), true),
        3 => sheet_page(&a.st.borrow(), false),
        1 => word(&a.st.borrow()),
        4..=9 => image(&a.st.borrow()),
        _ => vector(&a.st.borrow()),
    }
}

/// 元素的字体和权重，没设过就用默认的。
fn elem_fonts(st: &St, s: &Sel) -> (Vec<String>, Vec<i64>) {
    let pi = s.raw.get("pageInfo").cloned().unwrap_or_default();
    let f = st.eff_fonts(&pi.strs("fontPath"));
    let c = st.eff_chances(&f, &pi.nums("fontChance"));
    (f, c)
}

fn f1(x: f64) -> String {
    format!("{x:.1}")
}

fn canvas(a: &App) -> Vec<Card> {
    let picked = a.sel();
    let st = a.st.borrow();
    let snap = st.snap.clone().unwrap_or_default();
    let (w, h) = if st.snap.is_some() { (snap.width_cm, snap.height_cm) } else { (21.0, 29.7) };
    let preset = PRESETS.iter().position(|p| (p.0 - w).abs() < 0.15 && (p.1 - h).abs() < 0.15).unwrap_or(5);
    let tiles = [
        ("add-text", "文字框", "addText"),
        ("add-sheet", "表格制作", "addSheet"),
        ("add-formula", "数学公式", "addFormula"),
        ("add-vec", "图形画板", "addVector"),
        ("add-svg", "导入 SVG", "addSvg"),
        ("add-flow", "流程图", "addFlow"),
        ("add-lineart", "图片转线稿", "addLineart"),
    ];
    let mut add = grid(3, tiles.iter().map(|t| tile(t.0, t.1, t.2)).collect());
    add.iter_mut().for_each(|r| r.gap = 6.0);
    let tpl = [
        ("menu-new-tpl", "新建空白画布", "filePlus", "清空当前画布重新开始（Ctrl+N）"),
        ("menu-open-tpl", "打开模板", "folderOpen", "打开排版模板 (.json)"),
        ("menu-save-tpl", "保存模板", "save", "保存排版模板（Ctrl+S）"),
        ("menu-save-tpl-as", "模板另存为", "saveAs", "把模板另存为 .json（Ctrl+Shift+S）"),
    ];
    let tpl = grid(2, tpl.iter().map(|t| btn(t.0, t.1).sm().ico(t.2, 13.0).tip(t.3).grow(1.0)).collect());
    let ai = [
        ("rewrite", "识图转手写", "addRewrite"),
        ("notes", "笔记换字", "addNotes"),
        ("relayout", "一键排版", "addRelayout"),
        ("scan-sheet", "扫描建表", "scanTable"),
        ("scan-formula", "公式识图", "scanFormula"),
        ("scan-flow", "流程图识图", "scanFlow"),
    ];
    let mut ai = grid(3, ai.iter().map(|t| tile(t.0, t.1, t.2)).collect());
    ai.iter_mut().for_each(|r| r.gap = 6.0);
    let craft = [("craft", "手写录字", "craftWrite"), ("craft-photo", "拍照造字", "craftPhoto"), ("craft-fill", "补全字库", "craftFill")];
    let mut craft = grid(3, craft.iter().map(|t| tile(t.0, t.1, t.2)).collect());
    craft.iter_mut().for_each(|r| r.gap = 6.0);
    let mut out = vec![
        card("排版模板", vec![], tpl),
        card("添加排版元素", vec![], add),
        card("识图（拍照 / 截图 / 图片）", vec![], ai),
        card("造字（用自己的字写）", vec![], craft),
    ];

    let names = ["A4 (210×297)", "A5 (148×210)", "B5 (176×250)", "16开 (184×260)", "32开 (130×184)", "自定义尺寸"];
    let cm = |x: f32| show((x as f64 * 100.0).round() / 100.0);
    let mut rows = grid(
        2,
        vec![
            sel("preset", "纸张预设", &names, preset),
            seg("ori", "纸张方向", &["竖向", "横向"], snap.landscape as usize),
            nums("wcm", "宽 (cm)", cm(w)).step(0.1),
            nums("hcm", "高 (cm)", cm(h)).step(0.1),
        ],
    );
    rows.push(row(vec![
        btn("bg-load", "导入底图 / PDF").sm().ico("image", 13.0).tip("导入页面底图，支持图片和 PDF").grow(1.0),
        btn("bg-clear", "清除底图").sm().ico("trash", 13.0).off(!snap.has_bg).tip("清除当前页面底图").grow(1.0),
    ]));
    rows.push(row(vec![
        lbl("底图浓淡"),
        range("bg-alpha", "", a.stage.borrow().bg_alpha as f64, 0.0, 1.0).step(0.05).grow(1.0),
    ]));
    out.push(card("纸张规格与底图", vec![], rows));

    let many = a.stage.borrow().multi.len();
    match &picked {
        None if many > 1 => out.push(many_card(a, many)),
        None => out.push(card(
            "属性检查器",
            vec![],
            vec![row(vec![para("单击画布元素查看或精准修改毫米坐标与尺寸，双击元素直接打开编辑器。", 0)])],
        )),
        Some(s) => out.push(inspector(a, &st, s)),
    }

    let stage = a.stage.borrow();
    if !stage.elements.is_empty() {
        let labels = crate::stage::kind_labels();
        let rows = stage
            .elements
            .iter()
            .rev()
            .map(|e| {
                let v = &e.view;
                let dim = if v.locked { "已锁".into() } else { format!("{}×{}", v.w_mm.round(), v.h_mm.round()) };
                let c = C {
                    kind: 14,
                    id: format!("layer.{}", v.id),
                    label: labels.get(v.kind.as_str()).map_or(v.kind.clone(), |x| x.to_string()),
                    text: match e.group {
                        Some(g) => format!("[组{g}] {}", v.name),
                        None => v.name.clone(),
                    },
                    tip: dim,
                    on: picked.as_ref().is_some_and(|s| s.id == v.id) || stage.multi.contains(&v.id),
                    s: 1.0,
                    ..Default::default()
                };
                Row { cells: vec![c], gap: 0.0, pad: 0.0 }
            })
            .collect();
        out.push(Card { kind: 2, title: format!("页面图层 ({})", stage.elements.len()), icon: "layers", rows, ..Default::default() });
    }
    out
}

/// 选中多个元素时的面板：成组、对齐、等距。
fn many_card(a: &App, n: usize) -> Card {
    let (b, ids) = {
        let s = a.stage.borrow();
        (s.bounds(&s.multi), s.multi.clone())
    };
    let grouped = {
        let s = a.stage.borrow();
        let g = s.elements[ids[0]].group;
        g.is_some() && ids.iter().all(|&i| s.elements[i].group == g)
    };
    let al = [
        ("left", "左对齐"),
        ("center", "水平居中"),
        ("right", "右对齐"),
        ("top", "顶对齐"),
        ("middle", "垂直居中"),
        ("bottom", "底对齐"),
    ];
    let mut rows = vec![row(vec![para(format!("外框 {:.1} × {:.1} mm，左上角 X {:.1}，Y {:.1}", b[2] - b[0], b[3] - b[1], b[0], b[1]), 0)])];
    rows.extend(grid(3, al.iter().map(|t| btn(&format!("el-align-{}", t.0), t.1).sm().grow(1.0)).collect()));
    rows.extend(grid(
        2,
        vec![
            btn("el-align-hgap", "横向等距").sm().off(n < 3).tip("至少选三个元素").grow(1.0),
            btn("el-align-vgap", "纵向等距").sm().off(n < 3).tip("至少选三个元素").grow(1.0),
        ],
    ));
    let g = if grouped { btn("el-ungroup", "取消分组").xs() } else { btn("el-group", "成组").xs().st(1) };
    card(&format!("已选 {n} 个元素"), vec![g], rows)
}

fn inspector(a: &App, st: &St, s: &Sel) -> Card {
    let l = s.locked;
    let mut rows = vec![];
    let err = a.ins_err();
    if !err.is_empty() {
        rows.push(row(vec![para(err, 1)]));
    }
    rows.extend(grid(
        2,
        vec![
            nums("ins-x", "坐标 X (mm)", f1(s.x)).step(0.5).off(l),
            nums("ins-y", "坐标 Y (mm)", f1(s.y)).step(0.5).off(l),
            nums("ins-w", "宽度 (mm)", f1(s.w)).step(0.5).off(l),
            nums("ins-h", "高度 (mm)", f1(s.h)).step(0.5).off(l),
            nums("ins-rot", "旋转 (°)", f1(s.rot)).off(l),
            txt("ins-name", "图层名称", &s.name).off(l),
        ],
    ));
    let pi = s.raw.get("pageInfo").cloned().unwrap_or_default();
    if s.kind == "text" {
        rows.extend(grid(
            3,
            vec![
                numf("ins-tsize", "字号 (mm)", pi.n("lineGap", 8.0)).step(0.5).off(l),
                numf("ins-tspace", "字距 (mm)", pi.n("space", 1.0)).step(0.2).off(l),
                numf("ins-tlgo", "行距微调", pi.n("lineGapOffset", 1.0)).step(0.5).off(l),
            ],
        ));
    }
    let pln = s.raw.i("pageLineNum", 0);
    let total = s.raw.get("allData").and_then(Value::as_array).map_or(0, Vec::len) as i64;
    if s.kind == "sheet" && pln > 0 && total > pln {
        let n = (total + pln - 1) / pln;
        let cur = s.raw.i("pageIndex", 0).clamp(0, n - 1);
        rows.push(row(vec![lbl(format!("表格分页预览（总 {total} 行，每页 {pln} 行）"))]));
        rows.push(row(vec![
            btn("ins-prev", "上一页").xs().off(cur <= 0),
            para(format!("第 {} / {n} 页", cur + 1), 2),
            btn("ins-next", "下一页").xs().off(cur + 1 >= n),
        ]));
    }
    if s.kind == "text" || s.kind == "sheet" {
        let (f, c) = elem_fonts(st, s);
        rows.push(row(vec![fonts("ins-fonts", "手写字体（点击直接切换此元素字体）", st.font_tags(&f, &c), "换字体").off(l)]));
    }
    let edit = btn("ins-edit", "编辑内容").xs().st(1).off(l).tip(if l { "已锁定元素需先解锁" } else { "" });
    for c in rows.iter_mut().flat_map(|r| &mut r.cells).filter(|c| matches!(c.kind, 3 | 4)) {
        // 乘 2：数字框的 1 另有用处（标题占两格）
        c.index = DONE.with(|d| d.get()) * 2;
    }
    card(&format!("属性：{}", s.name), vec![edit], rows)
}

fn nf(p: &Value, k: &str, label: &str, step: f64) -> C {
    let c = numf(&format!("p.{k}"), label, p.n(k, 0.0)).step(step);
    // 上下箭头和手打回车都按这个范围裁；边距之和这种要看别的格的，提交时在 `fix_param` 里再查
    match k {
        "cols" | "rows" | "lineNum" => c.lim(1.0, MAX_LINES, 1.0),
        "pageWidthMm" | "pageHeightMm" => c.lim(MIN_PAPER, MAX_MM, step),
        "leftGapMm" | "rightGapMm" | "topGapMm" | "bottomGapMm" | "rowGapMm" | "colGapMm" => c.lim(0.0, MAX_MM, step),
        "widthMm" | "heightMm" => c.lim(1.0, MAX_MM, step),
        "fontSizePct" => c.lim(1.0, 500.0, step),
        _ => c,
    }
}

/// 每行格数、每页行数的上限（和新建纸张窗口一样）：再多就排不过来、一页几万个格子卡半天。
const MAX_LINES: f64 = 500.0;
/// 纸宽纸高的下限（和新建纸张窗口一样）。
const MIN_PAPER: f64 = 20.0;
/// 尺寸、边距的上限：两米，比哪台写字机都大。
const MAX_MM: f64 = 2000.0;

/// 侧栏手填的纸张、格子参数裁成排得出来的值。手打的数以前原样交上去，填个 0 或 10000 格、
/// 边距比纸还宽，要么排不出来、要么卡半天。返回裁好的值和要提示的话；不是数字返回 `None`（不改）。
pub(crate) fn fix_param(p: &Value, k: &str, raw: &str) -> Option<(f64, Option<String>)> {
    let x = crate::js::parse_f(raw).filter(|x| x.is_finite())?;
    let clamp = |x: f64, lo: f64, hi: f64, what: &str| {
        let y = x.clamp(lo, hi.max(lo));
        let unit = if k.ends_with("Mm") { " mm" } else { "" };
        (y, (y != x).then(|| format!("{what}要在 {} ～ {}{unit} 之间，已改成 {}", show(lo), show(hi.max(lo)), show(y))))
    };
    // 同一方向上另外两项：纸宽 ↔ 左右边距，纸高 ↔ 上下边距
    let (size, a, b) = match k {
        "pageWidthMm" | "leftGapMm" | "rightGapMm" => ("pageWidthMm", "leftGapMm", "rightGapMm"),
        _ => ("pageHeightMm", "topGapMm", "bottomGapMm"),
    };
    let g = |key: &str| p.n(key, 0.0).max(0.0);
    Some(match k {
        "cols" => clamp(x.round(), 1.0, MAX_LINES, "每行格数"),
        "rows" | "lineNum" => clamp(x.round(), 1.0, MAX_LINES, "每页行数"),
        "gpNum" => clamp(x.round(), 1.0, 5.0, "段首缩进"),
        "pageWidthMm" | "pageHeightMm" => {
            // 至少留出 1 mm 能写字的地方
            let what = if k == "pageWidthMm" { "纸宽（要比左右边距加起来大）" } else { "纸高（要比上下边距加起来大）" };
            clamp(x, MIN_PAPER.max(g(a) + g(b) + 1.0), MAX_MM, what)
        }
        "leftGapMm" | "rightGapMm" | "topGapMm" | "bottomGapMm" => {
            let other = if k == a { g(b) } else { g(a) };
            let what = if size == "pageWidthMm" { "左右边距（加起来要比纸宽小）" } else { "上下边距（加起来要比纸高小）" };
            match p.get(size).and_then(Value::as_f64) {
                Some(s) => clamp(x, 0.0, (s - other - 1.0).max(0.0), what),
                None => clamp(x, 0.0, MAX_MM, what),
            }
        }
        "widthMm" | "heightMm" => clamp(x, 1.0, MAX_MM, if k == "widthMm" { "格区宽" } else { "格区高" }),
        "rowGapMm" | "colGapMm" => clamp(x, 0.0, MAX_MM, if k == "rowGapMm" { "行距" } else { "列距" }),
        "fontSizePct" => clamp(x, 1.0, 500.0, "字号占比"),
        _ => (x, None),
    })
}

/// 笔记页（`note` 为真）和方格页共用的两张卡片。
fn sheet_page(st: &St, note_tab: bool) -> Vec<Card> {
    let p = if note_tab { &st.note } else { &st.gridp };
    let tpls = templates(st, note_tab);
    let want = if note_tab { &st.note_tpl } else { &st.grid_tpl };
    let cur = tpls.iter().position(|t| tpl_name(t, note_tab) == *want).unwrap_or(0);
    let names: Vec<String> = tpls
        .iter()
        .map(|t| {
            let n = tpl_name(t, note_tab);
            if note_tab {
                format!("{n} ({}×{}mm, {}行)", show(t.n("pageWidth", 0.0)), show(t.n("pageHeight", 0.0)), t.i("lineNum", 0))
            } else {
                let tag = if t.b("i") { " [内置]" } else { "" };
                format!("{n} ({}×{}格, {}×{}mm){tag}", t.i("f", 0), t.i("g", 0), show(t.n("b", 0.0)), show(t.n("c", 0.0)))
            }
        })
        .collect();
    let mut del = btn("tpl-del", "删除").xs();
    del = if note_tab { del.off(tpls.len() <= 1) } else { del.off(tpls[cur].b("i")).tip("内置默认稿纸模板不能删除") };
    let mut rows = vec![row(vec![sel("tpl-sel", if note_tab { "选择信纸模板" } else { "选择稿纸方格模板" }, &names, cur)])];
    // 没开自动段落、首行也不制表：几格都用不上
    let no_gp = p.get("autoGp") == Some(&Value::Bool(false)) && p.s("firstLineAlign") != ALIGNS[3];
    rows.extend(grid(
        2,
        if note_tab {
            vec![
                nf(p, "pageWidthMm", "纸宽 (mm)", 0.5),
                nf(p, "pageHeightMm", "纸高 (mm)", 0.5),
                nf(p, "leftGapMm", "左边距 (mm)", 0.5),
                nf(p, "rightGapMm", "右边距 (mm)", 0.5),
                nf(p, "topGapMm", "上边距 (mm)", 0.5),
                nf(p, "bottomGapMm", "下边距 (mm)", 0.5),
                nf(p, "lineNum", "每页行数", 1.0),
                nf(p, "fontSizePct", "字高占比 (%)", 1.0),
                nf(p, "spaceMm", "字间距 (mm)", 0.2),
                nf(p, "gpNum", "段首缩进格", 1.0).lim(1.0, 5.0, 1.0).dim(no_gp),
            ]
        } else {
            vec![
                nf(p, "cols", "每行格数", 1.0),
                nf(p, "rows", "每页行数", 1.0),
                nf(p, "widthMm", "格区宽 (mm)", 0.5),
                nf(p, "heightMm", "格区高 (mm)", 0.5),
                nf(p, "rowGapMm", "行距 (mm)", 0.1),
                nf(p, "colGapMm", "列距 (mm)", 0.1),
                nf(p, "fontSizePct", "字号占比 (%)", 1.0),
                nf(p, "gpNum", "段首空格", 1.0).lim(1.0, 5.0, 1.0).dim(no_gp),
            ]
        },
    ));
    let al = if note_tab { "首行对齐与自动段落" } else { "首行对齐与自动段落（画布右键可逐行设）" };
    rows.push(row(vec![seg("align", al, &["左对齐", "居中", "右对齐", "制表"], idx(&ALIGNS, &p.s("firstLineAlign")))]));
    rows.push(rowg(
        10.0,
        vec![
            chk("autogp", "自动段落", p.get("autoGp") != Some(&Value::Bool(false))),
            gap(),
            chk("guides", if note_tab { "显示横线格" } else { "显示方格线" }, p.b("showGuides")),
        ],
    ));
    let (f, c) = st.pair(p);
    rows.push(row(vec![fonts("fonts", "手写字体（支持多字体权重混排）", st.font_tags(&f, &c), "选择真迹")]));
    vec![
        card(if note_tab { "信纸模板与行距规格" } else { "稿纸模板与方格规格" }, vec![btn("tpl-save", "保存模板").xs(), del], rows),
        card(
            if note_tab { "笔记正文" } else { "方格稿正文" },
            vec![btn("clear", "清除").xs(), btn("paste", "粘贴").xs(), btn("edit", "编辑内容").xs().st(2)],
            vec![
                rowg(4.0, vec![
                    sel("enc", "", &["自动", "UTF-8", "GBK"], st.enc).xs().w(74.0),
                    gap().w(0.0),
                    btn("import", "导入 TXT/Word").xs(),
                    gap(),
                    btn("miss", "检查缺字").xs(),
                ]),
                row(vec![area("text", "", p.s("text"), 8.0, "")]),
                undo_row(),
            ],
        ),
    ]
}

fn tpl_name(t: &Value, note_tab: bool) -> String {
    let n = t.s(if note_tab { "name" } else { "a" });
    if n.is_empty() {
        "默认".into()
    } else {
        n
    }
}

fn templates(st: &St, note_tab: bool) -> Vec<Value> {
    let l = st.profile.list(if note_tab { "noteTemplates" } else { "gridTemplates" });
    if !l.is_empty() {
        return l;
    }
    vec![if note_tab {
        page_info(json!({"leftGap":31.8,"rightGap":31.8,"topGap":25.4,"bottomGap":25.4,"lineNum":30,"fontSize":95}))
    } else {
        json!({"a":"默认","b":157,"c":215,"d":2.9,"e":0,"f":20,"g":20,"i":true})
    }]
}

/// 当前缩进：没点「应用」的改动优先，其次是光标处的格式。
fn indent_now(st: &St) -> Value {
    if let Some(v) = &st.indent {
        return v.clone();
    }
    let p = &st.wordp;
    let i = st.word.style.get("indent").cloned().unwrap_or_default();
    json!({
        "speType": i.i("speType", p.i("speType", 0)), "speValue": num(i.n("speValue", p.n("speValueMm", 0.0))),
        "leftValue": num(i.n("leftValue", p.n("leftIndentMm", 0.0))), "rightValue": num(i.n("rightValue", p.n("rightIndentMm", 0.0))),
    })
}

fn word(st: &St) -> Vec<Card> {
    let p = &st.wordp;
    let cur = st.word_papers.iter().position(|x| x.s("name") == st.word_paper).unwrap_or(0);
    let names: Vec<String> =
        st.word_papers.iter().map(|x| format!("{}{}", x.s("name"), if x.b("isDefault") { "" } else { " (自定义)" })).collect();
    let fixed = st.word_papers.get(cur).is_none_or(|x| x.b("isDefault"));
    let (f, c) = st.pair(p);
    let mut paper = vec![row(vec![
        sel("wp-paper", "", &names, cur),
        btn("wp-new", "新建纸张").xs(),
        btn("wp-del", "删除").xs().off(fixed).tip("内置预设纸张不可删除"),
    ])];
    paper.extend(grid(
        3,
        vec![
            nf(p, "pageWidthMm", "纸宽 (mm)", 0.5),
            nf(p, "pageHeightMm", "纸高 (mm)", 0.5),
            nf(p, "lineNum", "每页行数", 1.0),
            nf(p, "leftGapMm", "左边距 (mm)", 0.5),
            nf(p, "rightGapMm", "右边距 (mm)", 0.5),
            nf(p, "topGapMm", "上边距 (mm)", 0.5),
        ],
    ));
    paper.push(Row {
        cells: vec![
            nf(p, "bottomGapMm", "下边距 (mm)", 0.5).w(78.0),
            fonts("wp-fonts", "默认字体池（重排混排）", st.font_tags(&f, &c), "选择"),
        ],
        gap: 8.0,
        pad: 0.0,
    });
    let s = &st.word.style;
    let fname = if s.s("fontName").is_empty() { f.first().cloned().unwrap_or_default() } else { s.s("fontName") };
    let disp: Vec<String> = st.fonts.iter().map(|x| st.font_name(x)).collect();
    let align = if s.s("align").is_empty() { p.s("align") } else { s.s("align") };
    let ind = indent_now(st);
    vec![
        card("纸张与 .word", vec![btn("wd-open", "打开").xs(), btn("wd-save", "保存").xs(), btn("wd-save-as", "另存").xs()], paper),
        card(
            "选区 / 光标字符与行格式",
            vec![btn("wp-reroll", "重摇笔迹").xs().st(2).tip("整篇重新按权重随机选字与自然抖动")],
            vec![
                rowg(
                    8.0,
                    vec![
                        sel("sel-font", "选区单字字体", &disp, st.fonts.iter().position(|x| *x == fname).unwrap_or(0)).grow(1.5),
                        numf("sel-size", "大小 (%)", s.n("textSizePct", p.n("textSizePct", 100.0)).round())
                            .lim(5.0, 500.0, 1.0)
                            .tip("可填任意值；预设：100/90/80/70/60/50/10"),
                        numf("sel-space", "字距 (mm)", (s.n("charSpaceMm", p.n("charSpaceMm", 1.0)) * 100.0).round() / 100.0).step(0.2),
                    ],
                ),
                row(vec![seg("wp-align", "所选行对齐方式", &["左对齐", "居中", "右对齐", "分散"], idx(&WALIGNS, &align))]),
            ],
        ),
        card(
            "自然段缩进（光标 / 选区）",
            vec![btn("wp-indent", "应用缩进").xs().st(1)],
            grid(
                2,
                vec![
                    numf("i.leftValue", "文本之前 (mm)", ind.n("leftValue", 0.0)).step(0.5),
                    numf("i.rightValue", "文本之后 (mm)", ind.n("rightValue", 0.0)).step(0.5),
                    sel("i.speType", "特殊格式", &["无缩进", "首行缩进", "悬挂缩进"], ind.i("speType", 0).clamp(0, 2) as usize),
                    numf("i.speValue", "缩进值 (mm)", ind.n("speValue", 0.0)).step(0.5).off(ind.i("speType", 0) == 0),
                ],
            ),
        ),
        card(
            "画布直接编辑与插入元素",
            vec![btn("wp-miss", "检查缺字").xs()],
            vec![
                rowg(
                    5.0,
                    vec![
                        btn("ins-text", "插入文字").mid().st(1).grow(1.3),
                        btn("ins-nl", "换行符").mid().grow(1.0),
                        btn("ins-pb", "分页符").mid().grow(1.0),
                        btn("ins-tab", "制表符").mid().grow(1.0),
                        btn("ins-sp", "空格").mid().grow(1.0),
                    ],
                ),
                undo_row(),
                row(vec![para("提示：在中央纸面上单击定位光标、拖拽框选局部文字，可直接用键盘/输入法打字、退格或右键复制粘贴。", 5)]),
            ],
        ),
    ]
}

fn image(st: &St) -> Vec<Card> {
    let o = &st.opts[st.mode as usize - 4];
    let r = |k: &str, label: &str, lo: f64, hi: f64| row(vec![range(&format!("o.{k}"), label, o.n(k, 0.0), lo, hi)]);
    let rows = match st.mode {
        4 => vec![
            r("linesPerMm", "每毫米行数", 1.0, 10.0),
            r("sliderYmult", "弯曲振幅强度", 0.0, 100.0),
            r("sliderXstep", "水平采样精度", 0.0, 100.0),
            r("sliderSmooth", "平滑滤波", 0.0, 100.0),
            r("sliderMinBrightness", "暗部起画下限", 0.0, 100.0),
            r("sliderMaxBrightness", "高光截断上限", 0.0, 100.0),
        ],
        5 => vec![
            r("sliderThreshold", "二值灰度阈值", 0.0, 100.0),
            r("sliderSmooth", "平滑迭代次数", 0.0, 20.0),
            r("sliderOptimize", "折线简化强度", 0.0, 1000.0),
        ],
        6 => vec![
            row(vec![chk("thin", "先骨架细化再提取轮廓", o.b("thinFirst")), gap()]),
            r("sliderThreshold", "轮廓阈值", 0.0, 100.0),
            r("sliderNoise", "噪点过滤面积", 0.0, 10.0),
            r("simplifySlider", "多边形简化", 0.0, 100.0),
        ],
        7 => vec![
            r("sliderToolsize", "每毫米扫描线数", 1.0, 10.0),
            r("scaleThreshold", "实心灰度阈值", 0.0, 100.0),
            row(vec![seg("dir", "蛇形扫描方向", &["横向扫描", "竖向扫描"], o.b("vertical") as usize)]),
        ],
        8 => vec![
            row(vec![sel("method", "抖动算法", &["8×8 拜耳有序抖动", "双向蛇形误差扩散", "高斯随机散点"], idx(&DOTS, &o.s("method")))]),
            r("linesPerMm", "每毫米点行数", 1.0, 10.0),
            r("filterSlider", "高光过滤", 0.0, 100.0),
            row(vec![numf("dwell", "每点驻留时间 (秒)", o.n("dwellSec", 0.2)).lim(0.0, 1e9, 0.02)]),
        ],
        _ => vec![
            r("linesPerMm", "每毫米排线密度", 1.0, 6.0),
            r("layers", "交叉排线层数", 1.0, 4.0),
            r("maxGray", "起画灰度上限", 40.0, 245.0),
        ],
    };
    let sum = match &st.media {
        Some(i) if i.is_pdf => format!(
            "已载入 {}×{}px (PDF 第 {}/{} 页 @ {} DPI)",
            i.width_px,
            i.height_px,
            i.pdf_page_index + 1,
            i.pdf_page_count,
            i.pdf_dpi.round()
        ),
        Some(i) => format!("已载入 {}×{}px", i.width_px, i.height_px),
        None => "支持 PNG / JPG / BMP / GIF / WebP / PDF".into(),
    };
    let mut head = vec![];
    if (5..=7).contains(&st.mode) {
        head.push(btn("auto", "自动阈值").xs().st(2).tip("按大津法 Otsu 自动测算最佳二值化阈值"));
    }
    head.push(btn("reset", "重置为默认值").xs());
    vec![
        card(
            "输入图像或 PDF",
            vec![],
            vec![
                row(vec![btn("img-open", "选择图片或 PDF 文件").st(1).ico("image", 15.0).grow(1.0)]),
                row(vec![note(sum)]),
                row(vec![numf("img-scale", "输出尺寸倍率", st.img_scale).step(0.1)]),
            ],
        ),
        card("刀路生成参数", head, rows),
    ]
}

fn vector(st: &St) -> Vec<Card> {
    let dxf = st.mode == 11;
    let o = &st.opts[st.mode as usize - 4];
    let path = if dxf { &st.dxf_path } else { &st.svg_path };
    let desc = match (path.is_empty(), dxf) {
        (false, _) => path.as_str(),
        (_, true) => "自动按 $INSUNITS 识别单位并展开块 / 样条与凸度圆弧",
        _ => "自动将文字转为系统字体轮廓并按固定步长展平曲线",
    };
    vec![
        card(
            if dxf { "CAD 图纸 (.dxf)" } else { "SVG 矢量文件 (.svg)" },
            vec![],
            vec![
                row(vec![btn("vf-open", if dxf { "打开 DXF 文件" } else { "打开 SVG 文件" }).st(1).ico("folderOpen", 15.0).grow(1.0)]),
                row(vec![note(desc)]),
            ],
        ),
        card(
            "矢量转换参数",
            vec![],
            vec![
                row(vec![range("o.simplifySlider", "曲线简化强度", o.n("simplifySlider", 0.0), 0.0, 100.0)]),
                row(vec![numf("vf-scale", "缩放倍率", o.n("scale", 1.0)).step(0.1)]),
                row(vec![sel("vf-enc", "文本编码", &["自动探测 (UTF-8 / GBK)", "UTF-8", "GBK"], idx(&VENCS, &o.s("encoding")))]),
            ],
        ),
    ]
}

// ==================== 动作 ====================

pub fn act(id: &str, v: &str) {
    let m = app().st.borrow().mode;
    match m {
        2 => act_canvas(id, v),
        0 | 3 => act_sheet(id, v, m == 0),
        1 => act_word(id, v),
        _ => act_media(id, v, m),
    }
}

/// 打开选中元素的编辑窗口。
pub fn open_editor(s: Sel) {
    if s.locked {
        return app().toast("该元素已锁定，请先右键解锁后再编辑");
    }
    match s.kind.as_str() {
        "text" => dg::text_box(Some(s)),
        "formula" => crate::formula::open(Some(s)),
        "sheet" => crate::sheet::open(Some(s)),
        "vector" => crate::vector::open(Some(s)),
        "flow" => crate::flow::open(Some(s)),
        _ => {}
    }
}

thread_local! {
    /// 属性栏改的是哪个元素：输入框失焦提交时就定下来。提交是排到本轮事件之后才执行的，
    /// 这期间点画布可能已经换选了别的元素，不能拿那时的选中。
    static PIN: std::cell::RefCell<Option<Sel>> = const { std::cell::RefCell::new(None) };
    /// 已经记下、还没执行的提交：编号 → 当时选中的元素。
    static PINNED: std::cell::RefCell<std::collections::HashMap<u64, Sel>> = Default::default();
    static PIN_NO: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// 属性栏交过几次数：交完让框里显示元素现在真实的数。
    static DONE: std::cell::Cell<i32> = const { std::cell::Cell::new(0) };
    static LEFT: std::cell::RefCell<Option<Sel>> = const { std::cell::RefCell::new(None) };
}

/// 输入框要失去焦点了：记下这时选中的元素。同一下点击可能马上换选，框里的数是随后才交上来的。
pub fn pin_blur() {
    LEFT.with(|l| *l.borrow_mut() = app().sel());
    slint::Timer::single_shot(std::time::Duration::from_millis(60), || LEFT.with(|l| *l.borrow_mut() = None));
}

/// 记下现在选中的元素，返回编号（只能在界面线程调）。
pub fn pin_now() -> u64 {
    let n = PIN_NO.with(|c| {
        c.set(c.get() + 1);
        c.get()
    });
    if let Some(s) = LEFT.with(|l| l.borrow().clone()).or_else(|| app().sel()) {
        PINNED.with(|m| m.borrow_mut().insert(n, s));
    }
    n
}

/// 带着 [`pin_now`] 记下的元素去执行 `f`；`n` 为 0 就用当时的选中。
pub fn with_pin(n: u64, f: impl FnOnce()) {
    let pin = PINNED.with(|m| m.borrow_mut().remove(&n));
    PIN.with(|p| *p.borrow_mut() = pin);
    f();
    PIN.with(|p| p.borrow_mut().take());
}

/// 属性栏要改的元素：提交时记下的那个，没有就是现在选中的。
fn target() -> Option<Sel> {
    PIN.with(|p| p.borrow().clone()).or_else(|| app().sel())
}

/// 属性栏的一次改动落定了。
fn settled() {
    DONE.with(|d| d.set(d.get().wrapping_add(1)));
    app().touch();
}

/// 对选中元素做一次变换。
fn on_sel(op: Value) {
    if let Some(s) = target() {
        spawn(async move {
            if let Some(op) = ok(from(op)) {
                crate::app::excel_at(s.id, move |x| bh_desk::excel_transform_box(x, s.id, op)).await;
                settled();
            }
        });
    }
}

fn act_canvas(id: &str, v: &str) {
    let a = app();
    if let Some(n) = id.strip_prefix("layer.") {
        let n = int_or(n, 0) as usize;
        a.on_stage(|s| s.select(Some(n)));
        if v == "edit" {
            if let Some(s) = a.sel() {
                open_editor(s);
            }
        }
        return;
    }
    match id {
        "add-text" => dg::text_box(None),
        "add-sheet" => crate::sheet_cell::open_new(),
        "add-formula" => crate::formula::open(None),
        "add-vec" => crate::vector::open(None),
        "add-flow" => crate::flow::open(None),
        "add-lineart" => crate::grab::open_for_lineart(),
        "rewrite" | "notes" | "relayout" | "scan-sheet" | "scan-formula" | "scan-flow" | "craft" | "craft-photo" | "craft-fill" => crate::menu::act(id, ""),
        "add-svg" => spawn(async {
            if let Some(p) = pick_open("导入 SVG 到排版页", &["svg"], Some("excel_svg")).await {
                excel(move |s| bh_desk::excel_import_svg_element(s, p, None, None, None)).await;
            }
        }),
        "preset" | "ori" | "wcm" | "hcm" => {
            let Some(s) = a.st.borrow().snap.clone() else { return };
            let (mut w, mut h, mut land) = (s.width_cm, s.height_cm, s.landscape);
            match id {
                "preset" => match PRESETS.get(int_or(v, 5) as usize) {
                    Some(p) => (w, h) = *p,
                    None => return app().toast("直接改下面的宽和高"),
                },
                "ori" => land = v == "1",
                "wcm" => w = num_or(v, 21.0).max(3.0) as f32,
                _ => h = num_or(v, 29.7).max(3.0) as f32,
            }
            spawn(async move {
                excel(move |x| bh_desk::excel_set_paper(x, w, h, land, s.angle)).await;
            });
        }
        _ if id.starts_with("el-") => crate::app::element_cmd(id),
        "menu-new-tpl" | "menu-open-tpl" | "menu-save-tpl" | "menu-save-tpl-as" => crate::menu::act(id, ""),
        "bg-load" => crate::menu::act("menu-load-bg", ""),
        "bg-clear" => crate::menu::act("menu-clear-bg", ""),
        "in.bg-alpha" | "bg-alpha" => {
            let x = num_or(v, 0.45).clamp(0.0, 1.0) as f32;
            a.on_stage(|s| {
                s.bg_alpha = x;
                s.dirty = true;
            });
            if id == "bg-alpha" {
                spawn(async move {
                    if let Ok(rev) = call(move |s| bh_desk::excel_set_bg_alpha(s, x)).await {
                        app().alpha_changed(rev, x);
                    }
                });
            }
        }
        "ins-edit" => {
            if let Some(s) = a.sel() {
                open_editor(s);
            }
        }
        "ins-name" => {
            if let Some(s) = target() {
                on_sel(json!({"op":"rename","name": if v.trim().is_empty() { s.name.as_str() } else { v.trim() }}));
            }
        }
        "ins-x" | "ins-y" | "ins-w" | "ins-h" | "ins-rot" => {
            let Some(s) = target() else { return };
            let (label, min) = match id {
                "ins-x" => ("坐标 X", f64::NEG_INFINITY),
                "ins-y" => ("坐标 Y", f64::NEG_INFINITY),
                "ins-w" => ("宽度", 3.0),
                "ins-h" => ("高度", 3.0),
                _ => ("旋转角度", f64::NEG_INFINITY),
            };
            let Some(x) = read_num(v, label, min) else { return };
            on_sel(match id {
                "ins-x" => json!({"op":"move","xMm":x,"yMm":s.y}),
                "ins-y" => json!({"op":"move","xMm":s.x,"yMm":x}),
                "ins-w" => json!({"op":"resize","newWMm":x,"newHMm":s.h,"autoHeight":true}),
                "ins-h" => json!({"op":"resize","newWMm":s.w,"newHMm":x,"autoHeight":false}),
                _ => {
                    let (nx, ny) = spin_origin(&s, x);
                    json!({"op":"rotate","rotationDeg":x,"xMm":nx,"yMm":ny})
                }
            });
        }
        "ins-tsize" | "ins-tspace" | "ins-tlgo" => text_metrics(id, v),
        "ins-prev" | "ins-next" => {
            let Some(s) = a.sel() else { return };
            let i = s.raw.i("pageIndex", 0).max(0) + if id == "ins-prev" { -1 } else { 1 };
            on_sel(json!({"op":"setSheetPage","pageIndex":i.max(0)}));
        }
        "ins-fonts" => {
            let Some(s) = a.sel() else { return };
            let (f, c) = elem_fonts(&a.st.borrow(), &s);
            let n = s.id;
            crate::fontcat::open(f, c, false, move |f, c| {
                let c: Vec<i32> = c.iter().map(|x| *x as i32).collect();
                spawn(async move {
                    excel(move |x| ext::excel_set_element_fonts(x, n, f, c)).await;
                });
            });
        }
        _ => {}
    }
}

/// 绕中心转到 `deg` 度：中心不动，反推左上角（取到 0.1 mm）。
fn spin_origin(s: &Sel, deg: f64) -> (f64, f64) {
    let (o, n) = (s.rot.to_radians(), deg.to_radians());
    let (lx, ly) = (s.w * 0.5, s.h * 0.5);
    let cx = s.x + lx * o.cos() - ly * o.sin();
    let cy = s.y + lx * o.sin() + ly * o.cos();
    let r1 = |z: f64| (z * 10.0).round() / 10.0;
    (r1(cx - (lx * n.cos() - ly * n.sin())), r1(cy - (lx * n.sin() + ly * n.cos())))
}

/// 属性栏的数字：写错了给红字提示，返回 `None`。
fn read_num(v: &str, label: &str, min: f64) -> Option<f64> {
    let a = app();
    match v.trim().parse::<f64>().ok().filter(|x| x.is_finite() && *x >= min) {
        Some(x) => {
            a.set_ins_err("");
            Some(x)
        }
        None => {
            let hint = if min.is_finite() { format!("（最小 {}）", show(min)) } else { String::new() };
            a.set_ins_err(&format!("{label}输入格式无效{hint}"));
            None
        }
    }
}

/// 直接改文字框的字号、字距、行距微调。
fn text_metrics(id: &str, v: &str) {
    let a = app();
    let Some(s) = target().filter(|s| s.kind == "text") else { return };
    let (label, min) = match id {
        "ins-tsize" => ("字号", 0.1),
        "ins-tspace" => ("字距", f64::NEG_INFINITY),
        _ => ("行距微调", f64::NEG_INFINITY),
    };
    let Some(x) = read_num(v, label, min) else { return };
    let pi = s.raw.get("pageInfo").cloned().unwrap_or_default();
    let pick = |k: &str, f: &str, d: f64| if id == k { x } else { pi.n(f, d) };
    let mut fmt = json!({"charset":"GBK","autoGp":true,"gpNum":1,"firstLineAlign":"LEFT"});
    fmt.merge(serde_json::from_str(&s.raw.s("contentFormat")).unwrap_or_default());
    let (f, c) = elem_fonts(&a.st.borrow(), &s);
    let or = |k: &str, d: &str| if fmt.s(k).is_empty() { d.to_string() } else { fmt.s(k) };
    let req = json!({
        "id": s.id, "name": s.name, "text": s.raw.s("text"), "xMm": s.x, "yMm": s.y, "widthMm": s.raw.n("maxWidthMm", s.w).max(5.0),
        "sizeMm": pick("ins-tsize", "lineGap", 8.0), "spaceMm": pick("ins-tspace", "space", 1.0),
        "lineGapOffsetMm": pick("ins-tlgo", "lineGapOffset", 1.0), "rotationDeg": s.rot, "fonts": f, "chances": c,
        "autoGp": fmt.b("autoGp"), "gpNum": fmt.i("gpNum", 1), "firstLineAlign": or("firstLineAlign", "LEFT"), "charset": or("charset", "GBK"),
    });
    spawn(async move {
        if let Some(q) = ok(from(req)) {
            crate::app::excel_at(s.id, move |x| bh_desk::excel_upsert_text(x, q)).await;
            settled();
        }
    });
}

/// 段落格式和页签参数存档（笔记 / 方格页）。
fn persist_sheet(note_tab: bool) {
    let a = app();
    let (fmt, mut p) = {
        let st = a.st.borrow();
        let p = if note_tab { &st.note } else { &st.gridp };
        let cs = st.profile.get("wordFormat").map(|w| w.s("charset")).filter(|s| !s.is_empty()).unwrap_or("GBK".into());
        let al = p.s("firstLineAlign");
        let fmt = json!({"charset":cs,"autoGp":p.b("autoGp"),"gpNum":p.i("gpNum", 1).clamp(1, 5),
            "firstLineAlign": if al.is_empty() { "LEFT".into() } else { al }});
        (fmt, p.clone())
    };
    save_fmt(fmt);
    if let Value::Object(m) = &mut p {
        for k in crate::app::TEXT_KEYS {
            m.remove(k);
        }
    }
    a.save_tab(if note_tab { "note" } else { "grid" }, p);
}

/// 保存「编辑内容」格式，成功后记进当前配置。
pub fn save_fmt(fmt: Value) {
    spawn(async move {
        if let Ok(f) = from(fmt.clone()) {
            if call(move |s| ext::save_word_content_format(s, f)).await.is_ok() {
                let a = app();
                let mut st = a.st.borrow_mut();
                if st.profile.is_object() {
                    st.profile.put("wordFormat", fmt);
                }
            }
        }
    });
}

/// 改笔记 / 方格页参数；`reset_lines` 为真时方格页顺带清掉逐行微调。
pub fn edit_sheet(note_tab: bool, reset_lines: bool, f: impl FnOnce(&mut Value)) {
    let a = app();
    a.st.borrow_mut().change_sheet(note_tab, |p| {
        f(p);
        if !note_tab && reset_lines {
            p.merge(json!({"customLineOffsets":{},"customStartOffsets":{}}));
        }
    });
}

/// 撤销、重做笔记 / 方格页的正文。`typing`：是在正文框里按的，光标放到改动的地方。
fn text_step(note_tab: bool, undo: bool, typing: bool) {
    let a = app();
    let cur = a.st.borrow_mut().text_step(note_tab, undo);
    let Some(cur) = cur else {
        return a.toast(if undo { "没有可撤销的操作" } else { "没有可重做的操作" });
    };
    a.touch();
    spawn(refresh(false));
    if typing {
        crate::editor::caret_to("s.text", cur);
    }
}

/// 正文卡片最下面一行：撤销、重做。
fn undo_row() -> Row {
    rowg(5.0, vec![
        btn("t-undo", "撤销").mid().ico("undo", 12.0).grow(1.0).tip("撤销对正文的改动（Ctrl+Z）"),
        btn("t-redo", "重做").mid().ico("redo", 12.0).grow(1.0).tip("重做（Ctrl+Y）"),
    ])
}

fn set_tpl(st: &mut St, note_tab: bool, name: String) {
    if note_tab {
        st.note_tpl = name;
    } else {
        st.grid_tpl = name;
    }
}

fn cur_fonts_text(note_tab: bool) -> (Vec<String>, String) {
    let a = app();
    let st = a.st.borrow();
    let p = if note_tab { &st.note } else { &st.gridp };
    (st.pair(p).0, p.s("text"))
}

fn act_sheet(id: &str, v: &str, note_tab: bool) {
    let a = app();
    let go = || spawn(refresh(false));
    if let Some(k) = id.strip_prefix("p.") {
        let fixed = {
            let st = a.st.borrow();
            fix_param(if note_tab { &st.note } else { &st.gridp }, k, v)
        };
        let Some((x, msg)) = fixed else { return a.toast("请输入数字") };
        if let Some(m) = msg {
            a.toast(&m);
        }
        edit_sheet(note_tab, true, |p| p.put(k, num(x)));
        persist_sheet(note_tab);
        return go();
    }
    match id {
        "t-undo" | "t-redo" => text_step(note_tab, id == "t-undo", v == "1"),
        "text" => {
            edit_sheet(note_tab, true, |p| p.put("text", v));
            a.text_changed();
        }
        "align" => {
            edit_sheet(note_tab, true, |p| p.put("firstLineAlign", ALIGNS[int_or(v, 0).clamp(0, 3) as usize]));
            persist_sheet(note_tab);
            go();
        }
        "autogp" | "guides" => {
            let k = if id == "autogp" { "autoGp" } else { "showGuides" };
            edit_sheet(note_tab, id == "autogp", |p| p.put(k, v == "1"));
            persist_sheet(note_tab);
            go();
        }
        "fonts" => {
            let (f, c) = {
                let st = a.st.borrow();
                st.pair(if note_tab { &st.note } else { &st.gridp })
            };
            crate::fontcat::open(f, c, false, move |f, c| {
                edit_sheet(note_tab, false, |p| p.merge(json!({"fonts":f,"chances":c})));
                persist_sheet(note_tab);
                app().touch();
                spawn(refresh(false));
            });
        }
        "tpl-sel" => {
            let t = {
                let mut st = a.st.borrow_mut();
                let Some(t) = templates(&st, note_tab).get(int_or(v, 0) as usize).cloned() else { return };
                let n = tpl_name(&t, note_tab);
                set_tpl(&mut st, note_tab, n);
                t
            };
            edit_sheet(note_tab, false, |p| if note_tab { apply_note_tpl(p, &t) } else { apply_grid_tpl(p, &t) });
            persist_sheet(note_tab);
            go();
        }
        "tpl-save" => spawn(save_tpl(note_tab)),
        "tpl-del" => spawn(del_tpl(note_tab)),
        "clear" => {
            spawn(async move {
                if replace_ok(if note_tab { 0 } else { 3 }, "清除").await {
                    edit_sheet(note_tab, true, |p| p.put("text", ""));
                    app().touch();
                    refresh(false).await;
                }
            });
        }
        "paste" => match clip_get() {
            Some(t) => {
                spawn(async move {
                    if replace_ok(if note_tab { 0 } else { 3 }, "换掉").await {
                        edit_sheet(note_tab, true, |p| p.put("text", t.replace("\r\n", "\n")));
                        app().touch();
                        refresh(false).await;
                    }
                });
            }
            None => a.toast(if note_tab { "无法读取剪贴板，请在文本框内按 Ctrl+V" } else { "无法读取剪贴板，请按 Ctrl+V" }),
        },
        "edit" => {
            let p = {
                let st = a.st.borrow();
                if note_tab { st.note.clone() } else { st.gridp.clone() }
            };
            let t = if note_tab { "编辑笔记正文" } else { "编辑方格稿正文" };
            dg::content(t, &p, cur_fonts_text(note_tab).0, move |text, fmt| {
                edit_sheet(note_tab, true, |p| {
                    p.put("text", text);
                    for k in ["autoGp", "gpNum", "firstLineAlign"] {
                        p.put(k, fmt[k].clone());
                    }
                });
                app().touch();
                spawn(refresh(false));
            });
        }
        "enc" => {
            let (last, same) = {
                let mut st = a.st.borrow_mut();
                st.enc = int_or(v, 0) as usize;
                let (path, text) = st.last_import[usize::from(!note_tab)].clone();
                let now = if note_tab { st.note.s("text") } else { st.gridp.s("text") };
                (path, now == text)
            };
            // 导入以后没动过：直接按新编码重读。动过的先问；已经清空的不重读，新编码留给下次导入
            if last.to_lowercase().ends_with(".txt") && (same || a.own_text(if note_tab { 0 } else { 3 })) {
                spawn(async move {
                    let msg = format!("要按新编码重新导入「{}」吗？\n现在的文字是导入以后又改过的，会全部换掉。换错了可以按 Ctrl+Z 撤销。", base_name(&last));
                    if same || dlg::confirm_with("重新导入", &msg, "换掉并重新导入", "不换", true).await {
                        import_doc(last, note_tab).await;
                    }
                });
            }
        }
        "import" => spawn(async move {
            if !replace_ok(if note_tab { 0 } else { 3 }, "换掉").await {
                return;
            }
            let t = "导入 TXT 或 Word 文档正文 (.txt / .docx / .doc)";
            if let Some(p) = pick_open(t, &["txt", "docx", "doc"], Some("doc_text")).await {
                import_doc(p, note_tab).await;
            }
        }),
        "miss" => {
            let (f, t) = cur_fonts_text(note_tab);
            spawn(async move {
                if !dlg::warn_missing(f, t).await {
                    app().toast("当前所选字体包含正文全部字形，无缺字！");
                }
            });
        }
        _ => {}
    }
}

/// 这一页有用户自己写的字时，整篇换掉、清掉之前先问一句。`what` 是确定按钮上的字。
async fn replace_ok(tab: usize, what: &str) -> bool {
    if !app().own_text(tab) {
        return true;
    }
    // 打开另一份 .word 是换了一份文档，连纸张、字体一起换，退不回来
    let back = if tab == 1 { "不能撤销" } else { "弄错了可以按 Ctrl+Z 撤销" };
    dlg::confirm_with(what, &format!("这一页已经有文字了，会全部{what}，{back}。要继续吗？"), what, "取消", true).await
}

/// 笔记、方格页的「打开」：导入 TXT / Word 正文。
pub fn import_text(note_tab: bool) {
    act_sheet("import", "", note_tab);
}

async fn import_doc(path: String, note_tab: bool) {
    let a = app();
    let enc = ENCS[a.st.borrow().enc.min(2)].to_string();
    let p = path.clone();
    let r = call(move |_| bh_desk::import_document_text(p, (!enc.is_empty()).then_some(enc))).await;
    let Some(text) = ok(r) else { return };
    if text.trim().is_empty() {
        return a.toast("所选文档内未提取到正文文字");
    }
    edit_sheet(note_tab, true, |p| p.put("text", text.as_str()));
    {
        let mut st = a.st.borrow_mut();
        st.page = 0;
        st.last_import[usize::from(!note_tab)] = (path.clone(), text.clone());
    }
    a.set_title(&base_name(&path));
    a.touch();
    a.toast(&format!("已导入文档正文（{} 字）", text.chars().count()));
    refresh(false).await;
    dlg::warn_missing(cur_fonts_text(note_tab).0, text).await;
}

async fn save_tpl(note_tab: bool) {
    let a = app();
    let (def, p, f, c) = {
        let st = a.st.borrow();
        let p = if note_tab { st.note.clone() } else { st.gridp.clone() };
        let (f, c) = st.pair(&p);
        let def = if note_tab {
            st.note_tpl.clone()
        } else if templates(&st, false).iter().find(|t| tpl_name(t, false) == st.grid_tpl).is_none_or(|t| t.b("i")) {
            "20x20自定义稿纸".into()
        } else {
            st.grid_tpl.clone()
        };
        (def, p, f, c)
    };
    let msg = if note_tab { "输入信纸模板名称：" } else { "输入稿纸方格模板名称：" };
    let Some(nm) = dlg::prompt(msg, &def).await.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else { return };
    let g = |k: &str| p.get(k).cloned().unwrap_or_default();
    let t = if note_tab {
        page_info(json!({
            "name":nm,"pageWidth":g("pageWidthMm"),"pageHeight":g("pageHeightMm"),"leftGap":g("leftGapMm"),"rightGap":g("rightGapMm"),
            "topGap":g("topGapMm"),"bottomGap":g("bottomGapMm"),"lineNum":p.i("lineNum", 30),"fontSize":g("fontSizePct"),"space":g("spaceMm"),
            "fontPath":f,"fontChance":c
        }))
    } else {
        let h = page_info(json!({"fontSize":g("fontSizePct"),"fontPath":f,"fontChance":c}));
        json!({"a":nm,"b":g("widthMm"),"c":g("heightMm"),"d":g("rowGapMm"),"e":g("colGapMm"),"f":p.i("cols", 20),"g":p.i("rows", 20),"h":h,"i":false})
    };
    if ok(manage_tpl(note_tab, json!({"op":"upsert","template":t})).await).is_some() {
        set_tpl(&mut a.st.borrow_mut(), note_tab, nm.clone());
        a.touch();
        a.toast(&format!("已保存{}模板：{nm}", if note_tab { "信纸" } else { "稿纸" }));
    }
}

async fn manage_tpl(note_tab: bool, op: Value) -> Result<Vec<Value>, String> {
    let l = if note_tab {
        let op = from(op)?;
        js(&call(move |s| ext::note_manage_template(s, op)).await?)
    } else {
        let op = from(op)?;
        js(&call(move |s| ext::grid_manage_template(s, op)).await?)
    };
    let a = app();
    let mut st = a.st.borrow_mut();
    if st.profile.is_object() {
        st.profile.put(if note_tab { "noteTemplates" } else { "gridTemplates" }, l.clone());
    }
    Ok(l.as_array().cloned().unwrap_or_default())
}

async fn del_tpl(note_tab: bool) {
    let a = app();
    let nm = {
        let st = a.st.borrow();
        if note_tab { st.note_tpl.clone() } else { st.grid_tpl.clone() }
    };
    let what = if note_tab { "信纸" } else { "稿纸" };
    if !dlg::confirm_with("删除模板", &format!("确定删除{what}模板「{nm}」吗？删除后无法恢复。"), "删除", "取消", true).await {
        return;
    }
    let Some(l) = ok(manage_tpl(note_tab, json!({"op":"delete","name":nm})).await) else { return };
    let first = l.first().cloned();
    let n = first.as_ref().map_or("默认".into(), |t| tpl_name(t, note_tab));
    set_tpl(&mut a.st.borrow_mut(), note_tab, n);
    if let Some(t) = first {
        edit_sheet(note_tab, true, |p| if note_tab { apply_note_tpl(p, &t) } else { apply_grid_tpl(p, &t) });
    }
    persist_sheet(note_tab);
    a.touch();
    a.toast(if note_tab { "已删除模板并切换至首项预设" } else { "已删除稿纸模板并切换至首项预设" });
    refresh(false).await;
}

// ==================== 文字页 ====================

fn persist_word() {
    let a = app();
    let mut p = a.st.borrow().wordp.clone();
    if let Value::Object(m) = &mut p {
        m.remove("text");
    }
    a.save_tab("word", p);
}

/// 纸张或默认字体改了，连同光标位置一起送去重排。
async fn sync_paper(refresh_fonts: bool) {
    persist_word();
    let a = app();
    let op = {
        let st = a.st.borrow();
        let (p, w) = (&st.wordp, &st.word);
        let (f, c) = st.pair(p);
        let g = |k: &str, d: f64, lo: f64| num(p.n(k, d).max(lo));
        let pi = page_info(json!({
            "name": if st.word_paper.is_empty() { "自定义纸张" } else { st.word_paper.as_str() },
            "pageWidth":g("pageWidthMm",209.0,30.0),"pageHeight":g("pageHeightMm",296.0,30.0),"leftGap":g("leftGapMm",31.8,0.0),
            "rightGap":g("rightGapMm",31.8,0.0),"topGap":g("topGapMm",25.4,0.0),"bottomGap":g("bottomGapMm",25.4,0.0),
            "lineNum":p.i("lineNum",26).max(1),"fontPath":f,"fontChance":c
        }));
        json!({"op":"syncPaper","pageInfo":pi,"refreshFonts":refresh_fonts,"activePage":st.page,"cursor":w.cursor,"selStart":w.start,"selEnd":w.end})
    };
    ok(word_apply(op).await);
}

fn word_fonts_text() -> (Vec<String>, String) {
    let a = app();
    let st = a.st.borrow();
    let t = if st.word.text.is_empty() { st.wordp.s("text") } else { st.word.text.clone() };
    (st.pair(&st.wordp).0, t)
}

pub async fn warn_word() {
    let (f, t) = word_fonts_text();
    dlg::warn_missing(f, t).await;
}

/// 打开 .word 文档（菜单「打开」也走这里）。
pub async fn open_word() {
    if !replace_ok(1, "换掉").await {
        return;
    }
    let Some(path) = pick_open("打开 .word 文档", &["word", "json"], Some("word")).await else { return };
    let a = app();
    let p = path.clone();
    let Some(w) = ok(call(move |s| bh_desk::load_word_file(s, p)).await) else { return };
    take_word(&w).await;
    a.set_title(&base_name(&path));
    a.touch();
    refresh(false).await;
    let rev = a.st.borrow().word_rev;
    a.word_kept(&path, rev);
    warn_word().await;
}

/// 后端刚载入一份文字文档：把正文、纸张、字体这些抄进界面。
pub async fn take_word(w: &bh_desk::LoadedWordResp) {
    // 内容先放进界面再提示：提示开着的时候自动备份、退出，这一页不能还是空的
    let miss = put_word(w);
    warn_word_fonts(&miss).await;
}

pub async fn warn_word_fonts(miss: &[String]) {
    if !miss.is_empty() {
        dlg::alert(&format!("缺少字体：{}\n已用其他字体贴换", miss.join("\n"))).await;
    }
}

/// 只抄进界面，返回缺的字体。
pub fn put_word(w: &bh_desk::LoadedWordResp) -> Vec<String> {
    let a = app();
    let w = js(w);
    {
        let mut st = a.st.borrow_mut();
        let mut f = w.strs("fonts");
        if f.is_empty() {
            f = if w.s("fontName").is_empty() { st.wordp.strs("fonts") } else { vec![w.s("fontName")] };
        }
        let mut c = w.nums("chances");
        if c.len() != f.len() {
            c = vec![20.0; f.len()];
        }
        let p = &mut st.wordp;
        for k in [
            "text", "pageWidthMm", "pageHeightMm", "leftGapMm", "rightGapMm", "topGapMm", "bottomGapMm", "lineNum", "textSizePct", "speType",
            "speValueMm", "leftIndentMm", "rightIndentMm", "align",
        ] {
            p.put(k, w.get(k).cloned().unwrap_or_default());
        }
        p.put("charSpaceMm", num((w.n("charSpaceMm", 0.0) * 100.0).round() / 100.0));
        p.put("fonts", f);
        p.put("chances", c.iter().map(|x| *x as i64).collect::<Vec<_>>());
        st.word = crate::app::WordUi { init: true, ..Default::default() };
        st.word_path.clear();
        st.word_rev += 1;
        st.page = 0;
    }
    w.strs("missingFonts")
}

/// 保存 .word 文档：打开或存过的直接写回原文件，没存过的、`save_as` 为真的先问存到哪。
pub async fn save_word(save_as: bool) {
    flush_pending().await;
    let a = app();
    let cur = a.st.borrow().word_path.clone();
    let path = if save_as || cur.is_empty() {
        let name = if cur.is_empty() { "文档.word".into() } else { base_name(&cur) };
        match pick_save(if save_as { "另存 .word 文档" } else { "保存 .word 文档" }, &name, "word", Some("word")).await {
            Some(p) => p,
            None => return,
        }
    } else {
        cur.clone()
    };
    crate::app::word_settled().await;
    let rev = a.st.borrow().word_rev;
    let req = {
        let st = a.st.borrow();
        if st.word.init {
            None
        } else {
            let (f, c) = st.pair(&st.wordp);
            let mut r = st.wordp.clone();
            r.merge(json!({"fonts":f,"chances":c,"activePage":st.page}));
            from(r).ok()
        }
    };
    let p = path.clone();
    if ok(call(move |s| bh_desk::save_word_file(s, p, req)).await).is_some() {
        a.set_title(&base_name(&path));
        a.word_kept(&path, rev);
        let n = base_name(&path);
        a.toast(&if path == cur { format!("已覆盖保存至 {n}") } else { format!("已保存 .word 文档：{n}（含全部逐字与段落格式）") });
    }
}

fn act_word(id: &str, v: &str) {
    let a = app();
    let (cur, s, e, page) = {
        let st = a.st.borrow();
        (st.word.cursor, st.word.start, st.word.end, st.page)
    };
    if let Some(k) = id.strip_prefix("p.") {
        let fixed = fix_param(&a.st.borrow().wordp, k, v);
        let Some((x, msg)) = fixed else { return a.toast("请输入数字") };
        if let Some(m) = msg {
            a.toast(&m);
        }
        a.st.borrow_mut().wordp.put(k, num(x));
        return spawn(sync_paper(false));
    }
    if let Some(k) = id.strip_prefix("i.") {
        let mut st = a.st.borrow_mut();
        let mut x = indent_now(&st);
        x.put(k, if k == "speType" { json!(int_or(v, 0)) } else { num(num_or(v, 0.0)) });
        st.indent = Some(x);
        return;
    }
    match id {
        "t-undo" => crate::app::word_cmd("undo"),
        "t-redo" => crate::app::word_cmd("redo"),
        "wd-open" => spawn(open_word()),
        "wd-save" => spawn(save_word(false)),
        "wd-save-as" => spawn(save_word(true)),
        "wp-paper" => {
            let h = {
                let mut st = a.st.borrow_mut();
                let Some(h) = st.word_papers.get(int_or(v, 0) as usize).cloned() else { return };
                st.word_paper = h.s("name");
                apply_word_paper(&mut st.wordp, &h, false);
                h
            };
            spawn(async move {
                sync_paper(!h.list("fontPath").is_empty()).await;
                warn_word().await;
            });
        }
        "wp-new" => {
            let cur = {
                let st = a.st.borrow();
                st.word_papers.iter().find(|x| x.s("name") == st.word_paper).or(st.word_papers.first()).cloned()
            };
            dg::word_paper(cur, |list, paper| {
                let a = app();
                let name = paper.s("name");
                {
                    let mut st = a.st.borrow_mut();
                    st.word_papers = list;
                    st.word_paper = name.clone();
                    apply_word_paper(&mut st.wordp, &paper, true);
                }
                a.touch();
                spawn(async move {
                    sync_paper(true).await;
                    warn_word().await;
                    app().toast(&format!("已保存纸张预设：{name}"));
                });
            });
        }
        "wp-del" => spawn(async {
            let a = app();
            let name = a.st.borrow().word_paper.clone();
            if !dlg::confirm_with("删除纸张", &format!("确定删除自定义纸张「{name}」吗？"), "删除", "取消", true).await {
                return;
            }
            let Some(op) = ok(from(json!({"op":"delete","name":name}))) else { return };
            let Some(l) = ok(call(move |s| ext::word_manage_paper(s, op)).await) else { return };
            {
                let mut st = a.st.borrow_mut();
                st.word_papers = js(&l).as_array().cloned().unwrap_or_default();
                let first = st.word_papers.first().cloned();
                st.word_paper = first.as_ref().map(|x| x.s("name")).unwrap_or_default();
                if let Some(f) = first {
                    apply_word_paper(&mut st.wordp, &f, false);
                }
            }
            a.touch();
            sync_paper(true).await;
            a.toast("已删除纸张预设并切换至首项纸张");
        }),
        "wp-fonts" => {
            let (f, c) = {
                let st = a.st.borrow();
                st.pair(&st.wordp)
            };
            crate::fontcat::open(f, c, false, |f, c| {
                let a = app();
                a.st.borrow_mut().wordp.merge(json!({"fonts":f,"chances":c}));
                a.touch();
                spawn(sync_paper(true));
            });
        }
        "wp-reroll" => word_do(json!({"op":"rerollRandom","activePage":page,"cursor":cur,"selStart":s,"selEnd":e})),
        "sel-font" => {
            // 没有选区时只换下拉框，不改整篇字体池
            let f = a.st.borrow().fonts.get(int_or(v, 0) as usize).cloned();
            if let (true, Some(f)) = (s < e, f) {
                word_do(json!({"op":"setRangeFont","start":s,"end":e,"cursor":cur,"font":f}));
            } else if s >= e {
                a.toast("先在纸上拖选要换字体的字；换整篇请用上面的默认字体");
            }
        }
        "sel-size" => {
            let z = num_or(v, 100.0).clamp(5.0, 500.0);
            {
                let mut st = a.st.borrow_mut();
                st.wordp.put("textSizePct", num(z));
                st.word.style.put("textSizePct", num(z));
            }
            if s < e {
                word_do(json!({"op":"setRangeSize","start":s,"end":e,"cursor":cur,"textSizePct":z}));
            }
        }
        "sel-space" => {
            let z = num_or(v, 1.0);
            {
                let mut st = a.st.borrow_mut();
                st.wordp.put("charSpaceMm", num(z));
                st.word.style.put("charSpaceMm", num(z));
            }
            if s < e {
                word_do(json!({"op":"setRangeCharSpace","start":s,"end":e,"cursor":cur,"charSpaceMm":z}));
            } else {
                persist_word();
            }
        }
        "wp-align" => {
            let al = WALIGNS[int_or(v, 0).clamp(0, 3) as usize];
            a.st.borrow_mut().wordp.put("align", al);
            word_do(json!({"op":"setLineAlign","start":s,"end":e,"cursor":cur,"align":al}));
        }
        "wp-indent" => {
            let x = {
                let mut st = a.st.borrow_mut();
                let x = indent_now(&st);
                for (k, f) in [("speType", "speType"), ("speValueMm", "speValue"), ("leftIndentMm", "leftValue"), ("rightIndentMm", "rightValue")] {
                    st.wordp.put(k, x[f].clone());
                }
                x
            };
            word_do(json!({"op":"setParagraphIndent","start":s,"end":e,"cursor":cur,"indent":x}));
        }
        "wp-miss" => spawn(async {
            let (f, t) = word_fonts_text();
            if !dlg::warn_missing(f, t).await {
                app().toast("当前文字页全部字符字形齐全，无缺字！");
            }
        }),
        "ins-nl" => word_insert("\n"),
        "ins-pb" => word_insert("\x0c"),
        "ins-tab" => word_insert("\t"),
        "ins-sp" => word_insert(" "),
        "ins-text" => dg::word_insert(word_fonts_text().0),
        _ => {}
    }
}

// ==================== 图像与矢量页 ====================

/// 打开图片或 PDF；PDF 先选页，点取消不会动当前图像。
pub async fn open_image() {
    let Some(path) = pick_open("选择图像或 PDF 文件", &IMG_EXT, Some("image")).await else { return };
    if path.to_lowercase().ends_with(".pdf") {
        return dg::pdf(path, 0, 200.0, true).await;
    }
    let p = path.clone();
    if let Some(i) = ok(call(move |s| bh_desk::load_media_for_image_tab(s, p, Some(0), Some(200.0))).await) {
        let a = app();
        a.st.borrow_mut().media = Some(i);
        a.set_title(&base_name(&path));
        a.touch();
        refresh(false).await;
    }
}

pub async fn open_vector() {
    let dxf = app().st.borrow().mode == 11;
    let (t, e) = if dxf { ("打开 CAD DXF 图纸", "dxf") } else { ("打开 SVG 矢量图", "svg") };
    let Some(path) = pick_open(t, &[e], Some(e)).await else { return };
    // 坏的文件打不开：原来那张、标题都不动
    if !vector_ok(dxf, &path).await {
        return;
    }
    let a = app();
    {
        let mut st = a.st.borrow_mut();
        if dxf {
            st.dxf_path = path.clone();
        } else {
            st.svg_path = path.clone();
        }
    }
    a.reset_vector_rotation(if dxf { 11 } else { 10 }).await;
    a.set_title(&base_name(&path));
    a.touch();
    refresh(false).await;
    if dxf {
        warn_dxf(path);
    }
}

/// 换文件之前先读一遍，读不了就提示，返回能不能开。
pub async fn vector_ok(dxf: bool, path: &str) -> bool {
    let enc = app().st.borrow().opts[if dxf { 7 } else { 6 }].s("encoding");
    let p = path.to_string();
    ok(call(move |s| bh_desk::check_vector(s, dxf, &p, &enc)).await).is_some()
}

/// 图纸里有画不出来的东西就说一声，不然少了什么都不知道。
pub fn warn_dxf(path: String) {
    let enc = app().st.borrow().opts[7].s("encoding");
    spawn(async move {
        if let Ok(v) = crate::rt::free(move |s| bh_desk::dxf_skipped(s, &path, &enc)).await {
            if !v.is_empty() {
                app().toast(&v.join("；"));
            }
        }
    });
}

fn act_media(id: &str, v: &str, m: i32) {
    let a = app();
    let i = m as usize - 4;
    let set = |k: &str, x: Value| {
        let a = app();
        a.st.borrow_mut().opts[i].put(k, x);
        a.save_opts(m);
        spawn(refresh(false));
    };
    if let Some(k) = id.strip_prefix("o.") {
        return set(k, json!(int_or(v, 0)));
    }
    match id {
        "img-open" => spawn(open_image()),
        "vf-open" => spawn(open_vector()),
        "img-scale" => {
            a.st.borrow_mut().img_scale = num_or(v, 1.0).max(0.05);
            a.save_opts(m);
            spawn(refresh(false));
        }
        "reset" => {
            // 只重置本页签参数，不动「输出尺寸倍率」
            a.st.borrow_mut().opts[i] = default_opts(i);
            a.save_opts(m);
            a.toast("已恢复当前图像页签默认参数");
            spawn(refresh(false));
        }
        "auto" => spawn(async move {
            if let Some(t) = ok(call(ext::image_auto_threshold).await) {
                let a = app();
                a.st.borrow_mut().opts[i].put(if m == 7 { "scaleThreshold" } else { "sliderThreshold" }, t);
                a.save_opts(m);
                a.touch();
                a.toast(&format!("自动测算最佳阈值：{t}"));
                refresh(false).await;
            }
        }),
        "thin" => set("thinFirst", json!(v == "1")),
        "dir" => set("vertical", json!(v == "1")),
        "method" => set("method", json!(DOTS[int_or(v, 0).clamp(0, 2) as usize])),
        "dwell" => set("dwellSec", num(num_or(v, 0.2).max(0.0))),
        "vf-scale" => set("scale", num(num_or(v, 1.0).max(0.05))),
        "vf-enc" => set("encoding", json!(VENCS[int_or(v, 0).clamp(0, 2) as usize])),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note() -> Value {
        json!({"pageWidthMm":210,"pageHeightMm":297,"leftGapMm":31.8,"rightGapMm":31.8,"topGapMm":25.4,"bottomGapMm":25.4,"lineNum":30})
    }

    #[test]
    fn fix_param_clamps_counts_and_sizes() {
        let p = note();
        assert_eq!(fix_param(&p, "lineNum", "30").map(|r| r.0), Some(30.0));
        assert!(fix_param(&p, "lineNum", "30").unwrap().1.is_none(), "合理的值不提示");
        assert_eq!(fix_param(&p, "lineNum", "10000").map(|r| r.0), Some(500.0));
        assert_eq!(fix_param(&p, "cols", "0").map(|r| r.0), Some(1.0));
        assert_eq!(fix_param(&p, "rows", "12.6").map(|r| r.0), Some(13.0));
        assert_eq!(fix_param(&p, "widthMm", "-5").map(|r| r.0), Some(1.0));
        assert!(fix_param(&p, "lineNum", "abc").is_none(), "不是数字不改");
        // 不管的键原样交
        assert_eq!(fix_param(&p, "spaceMm", "-0.5"), Some((-0.5, None)));
    }

    #[test]
    fn fix_param_keeps_margins_inside_paper() {
        let p = note();
        // 左边距 31.8 + 右边距 200 超过纸宽 210：右边距最多 210 - 31.8 - 1
        let (x, msg) = fix_param(&p, "rightGapMm", "200").unwrap();
        assert!((x - 177.2).abs() < 1e-9 && msg.is_some());
        assert_eq!(fix_param(&p, "topGapMm", "-3").map(|r| r.0), Some(0.0));
        assert_eq!(fix_param(&p, "leftGapMm", "20"), Some((20.0, None)));
        // 纸宽改得比两边边距加起来还窄：拉回到边距之和 + 1
        let (w, msg) = fix_param(&p, "pageWidthMm", "50").unwrap();
        assert!((w - 64.6).abs() < 1e-9 && msg.is_some());
        assert_eq!(fix_param(&p, "pageHeightMm", "5").map(|r| r.0), Some(51.8));
        assert_eq!(fix_param(&p, "pageHeightMm", "300"), Some((300.0, None)));
    }
}
