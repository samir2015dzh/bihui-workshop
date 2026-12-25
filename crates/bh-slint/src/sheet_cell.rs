//! 画布上直接用表格：就地改字、右键的分割合并等距、往格里放图、三个新建入口。

use crate::app::{app, base_name, ok, App};
use crate::dialogs::Vals;
use crate::dlg::{self, Dialog, View};
use crate::form::*;
use crate::js::{from, int_or, num, J};
use crate::rt::{call, pick_open, spawn};
use crate::CvEdit;
use bh_desk::table::{self, Plain, SheetOp, PRESETS};
use serde_json::json;
use slint::{ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

type Rect = [usize; 4];

/// 正在改字的那一格。
pub struct Editing {
    id: usize,
    cell: Rect,
    text: String,
    old: String,
}

fn boxes(v: Vec<CvEdit>) {
    app().ui.set_cell_edits(if v.is_empty() { ModelRc::default() } else { ModelRc::new(VecModel::from(v)) });
}

/// 在表格 `id` 的 `(r, c)` 格上盖一个文字框。
pub fn edit(id: usize, r: usize, c: usize) {
    let a = app();
    let Some((cell, b)) = ({
        let s = a.stage.borrow();
        s.elements.get(id).and_then(|e| e.sheet.as_ref()).map(|sh| sh.block(r, c)).and_then(|b| Some((b, s.cells_box(id, b)?)))
    }) else {
        return;
    };
    a.on_stage(|s| s.set_cells(id, cell));
    let Some(s) = a.sel().filter(|s| s.id == id) else { return };
    let old = s.raw.get("data").and_then(|d| d.get(cell[0])?.get(cell[2])?.as_str().map(String::from)).unwrap_or_default();
    let (w, h) = (b[2].max(96.0), b[3].max(34.0));
    boxes(vec![CvEdit { id: "cell-put".into(), x: b[0], y: b[1], w, h, text: old.as_str().into() }]);
    a.st.borrow_mut().cell_edit = Some(Editing { id, cell, text: old.clone(), old });
}

/// 收起文字框；`keep` 为真就把改过的字存进去。返回刚改的是哪一格。
async fn finish(keep: bool) -> Option<(usize, Rect)> {
    let a = app();
    let e = a.st.borrow_mut().cell_edit.take()?;
    boxes(vec![]);
    a.ui.invoke_focus_root();
    if keep && e.text != e.old && !run(e.id, e.cell, SheetOp::Text { text: e.text }).await {
        return None;
    }
    Some((e.id, e.cell))
}

/// 点到别处、缩放画布时收起并保存。
pub fn commit() {
    if app().st.borrow().cell_edit.is_some() {
        spawn(async {
            finish(true).await;
        });
    }
}

async fn run(id: usize, sel: Rect, op: SheetOp) -> bool {
    let mark = app().tab_mark();
    let Some(mut r) = ok(call(move |s| table::excel_sheet_op(s, id, sel, op)).await) else { return false };
    let a = app();
    // 点到别的元素（或空白处）时才存的这一格：别把选中拉回这张表
    let here = a.sel().is_some_and(|s| s.id == id);
    if !here {
        r.snap.focus_id = None;
        r.snap.focus_ids.clear();
    }
    // 等结果时切到别的页签了：画布不在了，选中的格子也别往别的页签上画
    if a.apply_snap_if(r.snap, mark) && here {
        a.on_stage(|s| s.set_cells(id, r.sel));
    }
    true
}

/// 文字框里的按键。
pub fn act(id: &str, v: &str) -> bool {
    match id {
        "cell-put" => {
            if let Some(e) = &mut app().st.borrow_mut().cell_edit {
                e.text = v.into();
            }
        }
        "cell-esc" => spawn(async {
            finish(false).await;
        }),
        "cell-ok" => commit(),
        "cell-next" | "cell-prev" => {
            let back = id == "cell-prev";
            spawn(async move {
                let Some((id, b)) = finish(true).await else { return };
                let next = app().stage.borrow().elements.get(id).and_then(|e| e.sheet.as_ref()).and_then(|sh| step(sh, b, back));
                if let Some((r, c)) = next {
                    edit(id, r, c);
                }
            });
        }
        _ => return false,
    }
    true
}

/// 按行往后（往前）数的下一块。
fn step(sh: &crate::stage::SheetInfo, b: Rect, back: bool) -> Option<(usize, usize)> {
    let n = sh.col;
    let at = b[0] * n + b[2];
    let head = |i: &usize| {
        let x = sh.block(i / n, i % n);
        (x[0], x[2]) == (i / n, i % n)
    };
    let i = if back { (0..at).rev().find(head) } else { (at + 1..sh.row * n).find(head) }?;
    Some((i / n, i % n))
}

/// 右键里的表格操作。认得就返回真。
pub async fn cmd(a: &Rc<App>, id: usize, name: &str) -> bool {
    let op = match name {
        "split-row" => SheetOp::SplitRow,
        "split-col" => SheetOp::SplitCol,
        "merge" => SheetOp::Merge,
        "unmerge" => SheetOp::Unmerge,
        "even-rows" => SheetOp::EvenRows,
        "even-cols" => SheetOp::EvenCols,
        "row-up" => SheetOp::AddRow { after: false },
        "row-down" => SheetOp::AddRow { after: true },
        "col-left" => SheetOp::AddCol { after: false },
        "col-right" => SheetOp::AddCol { after: true },
        "del-rows" => SheetOp::DelRows,
        "del-cols" => SheetOp::DelCols,
        "clear" => SheetOp::Clear,
        "pic" => {
            let Some(c) = a.stage.borrow().cells() else { return true };
            place(id, c).await;
            return true;
        }
        _ => return false,
    };
    let Some(c) = a.stage.borrow().cells() else {
        a.toast("先点一下表格里的格子");
        return true;
    };
    run(id, c, op).await;
    true
}

/// 选一张图放进格子里，按格子大小缩放、居中。
async fn place(id: usize, c: Rect) {
    let t = "选一张图放进这一格";
    let Some(p) = pick_open(t, &["svg", "png", "jpg", "jpeg", "bmp"], Some("cell_pic")).await else { return };
    if crate::app::excel(move |s| table::excel_place_in_cell(s, id, c, p)).await {
        app().toast("图已放进格子，可以再拖动和缩放");
    }
}

// ==================== 新建表格 ====================

struct New {
    /// 缩略图区域大小。
    size: Cell<(f32, f32)>,
    tab: Cell<usize>,
    preset: Cell<usize>,
    v: Vals,
    /// 文档表格：文件、每张表的名字、选的第几张、内容。
    path: RefCell<String>,
    book: bh_desk::Book,
    names: RefCell<Vec<String>>,
    at: Cell<usize>,
    doc: RefCell<Option<Plain>>,
}

const MM: f32 = 96.0 / 25.4;

impl New {
    /// 现在这个入口会放进画布的表。
    fn plain(&self) -> Option<Plain> {
        match self.tab.get() {
            0 => PRESETS.get(self.preset.get()).map(|p| p.build()),
            1 => self.doc.borrow().clone(),
            _ => {
                let n = |k: &str, d: i64, hi: i64| self.v.i(k, d).clamp(1, hi) as usize;
                let (r, c) = (n("rows", 6, 200), n("cols", 4, 50));
                let mm = |k: &str, d: f64| self.v.n(k, d).clamp(3.0, 400.0) as f32 * MM;
                Some(Plain { data: vec![vec![None; c]; r], cw: vec![mm("w", 170.0) / c as f32; c], rh: vec![mm("h", 12.0); r], merges: vec![] })
            }
        }
    }

    async fn load(self: Rc<Self>, i: usize) -> bool {
        let (p, book) = (self.path.borrow().clone(), self.book.clone());
        let Some(r) = ok(call(move |_| bh_desk::excel_parse_table_file(&book, p, i, false, false, 0)).await) else { return false };
        *self.names.borrow_mut() = r.sheet_names;
        self.at.set(r.selected_index);
        *self.doc.borrow_mut() = Some(Plain { data: r.data, cw: r.col_widths_px, rh: r.row_heights_px, merges: r.merges });
        app().touch();
        true
    }

    async fn submit(self: Rc<Self>) {
        let Some(_g) = dlg::submitting(&*self) else { return };
        let a = app();
        let Some(t) = self.plain() else { return a.toast("先选一个 Excel 或 Word 文件") };
        let name = match self.tab.get() {
            0 => PRESETS[self.preset.get()].name.to_string(),
            1 => "文档表格".into(),
            _ => "表格".into(),
        };
        let (f, c, page_w) = {
            let st = a.st.borrow();
            let f = st.profile.get("fontsDialog").map(|f| f.strs("fontsName")).unwrap_or_default();
            let f = st.eff_fonts(&f);
            (f.clone(), st.eff_chances(&f, &[]), st.snap.as_ref().map_or(21.0, |s| s.width_cm) * 10.0)
        };
        let w = t.cw.iter().sum::<f32>() / MM;
        let x = if w < page_w { ((page_w - w) / 2.0).round() } else { 0.0 };
        let req = json!({
            "name": name, "xMm": x, "yMm": 15.0, "rotationDeg": 0.0, "colWidthsPx": t.cw, "rowHeightsPx": t.rh, "allData": t.data,
            "merges": t.merges, "outputBorder": self.v.b("border"), "pageLineNum": 0, "pageIndex": 0, "redOnly": false,
            "fontSizeMm": self.v.n("size", 5.5).max(0.1), "spaceMm": 0.6, "lineGapOffsetMm": 1.0, "contentAlign": "Center", "fonts": f, "chances": c,
        });
        let Some(q) = ok(from(req)) else { return };
        if crate::app::excel(move |s| bh_desk::excel_upsert_sheet(s, q)).await {
            dlg::close(&self);
            a.toast("点格子选中，双击改字，直接拖线改大小，右键分割合并");
        }
    }

    /// 缩略图：格子线和文字占位。
    fn paint(&self) {
        let (w, h) = self.size.get();
        let c = crate::board::colors();
        let mut p = crate::painter::Painter::new(w, h);
        p.text_align(1);
        p.text_middle(true);
        let Some(t) = self.plain().filter(|t| !t.data.is_empty()) else {
            p.fill_color(c.muted);
            p.font(13.0, 400);
            p.text("选一个 Excel 或 Word 文件，里面的表格会显示在这里", w / 2.0, h / 2.0);
            return crate::board::show(p, w, h);
        };
        // 行高写 0 的是按字高自动算，缩略图里先按 36 画
        let rh: Vec<f32> = t.rh.iter().map(|h| if *h > 0.0 { *h } else { 36.0 }).collect();
        let k = ((w - 30.0) / t.cw.iter().sum::<f32>()).min((h - 20.0) / rh.iter().sum::<f32>());
        let sum = |v: &[f32], n: usize| v[..n.min(v.len())].iter().sum::<f32>() * k;
        let (x0, y0) = ((w - sum(&t.cw, t.cw.len())) / 2.0, (h - sum(&rh, rh.len())) / 2.0);
        p.stroke_color(c.ink);
        p.fill_color(c.ink);
        p.width(1.0);
        for (r, row) in t.data.iter().enumerate() {
            for (n, text) in row.iter().enumerate() {
                let g = |m: &serde_json::Value, k: &str| m.i(k, 0).max(0) as usize;
                let m = t.merges.iter().find(|m| r >= g(m, "firstRow") && r <= g(m, "lastRow") && n >= g(m, "firstCol") && n <= g(m, "lastCol"));
                let b = m.map_or([r, r, n, n], |m| [g(m, "firstRow"), g(m, "lastRow"), g(m, "firstCol"), g(m, "lastCol")]);
                if (b[0], b[2]) != (r, n) {
                    continue;
                }
                let (x, y) = (x0 + sum(&t.cw, n), y0 + sum(&rh, r));
                let (cw, ch) = (sum(&t.cw, b[3] + 1) - sum(&t.cw, n), sum(&rh, b[1] + 1) - sum(&rh, r));
                p.stroke_rect(x, y, cw, ch);
                if let Some(s) = text.as_deref().filter(|s| !s.is_empty()) {
                    let len = s.chars().count().max(1) as f32;
                    let z = (cw / (len + 1.0)).min(ch * 0.7).min(12.0);
                    if z >= 5.0 {
                        p.font(z, 400);
                        p.text(&s.replace('\n', " "), x + cw / 2.0, y + ch / 2.0);
                    }
                }
            }
        }
        crate::board::show(p, w, h);
    }
}

impl Dialog for New {
    fn repaint(self: Rc<Self>) {
        self.paint();
    }
    fn view(&self) -> View {
        let v = &self.v;
        let nf = |id: &str, t: &str| nums(id, t, v.s(id)).live();
        let rows = match self.tab.get() {
            0 => {
                let tag = |(i, p): (usize, &table::Preset)| btn(&format!("p.{i}"), p.name).sm().st((i == self.preset.get()) as i32).tip(p.note).grow(1.0);
                vec![rowg(5.0, PRESETS.iter().enumerate().map(tag).collect())]
            }
            1 => vec![rowg(
                6.0,
                vec![
                    btn("file", "选择 Excel / Word 文件").sm().st(1).ico("folderOpen", 13.0),
                    C { s: 1.0, ..para(base_name(&self.path.borrow()), 0) },
                    sel("sheet", "", &self.names.borrow(), self.at.get()).w(170.0).off(self.names.borrow().len() < 2),
                ],
            )],
            _ => vec![row(vec![nf("rows", "行数"), nf("cols", "列数"), nf("w", "整表宽 (mm)"), nf("h", "每行高 (mm)")])],
        };
        View {
            title: "新建表格".into(),
            cards: vec![
                plain(vec![row(vec![seg("tab", "", &["教案模板", "文档表格", "自定义"], self.tab.get())])]),
                plain(rows),
                plain(vec![row(vec![board(300.0, false)])]),
                plain(vec![rowg(14.0, vec![chk("border", "表格线也写出来", v.b("border")).tip("关掉就只写格里的字，适合往印好的表格上填"), nf("size", "字号 (mm)").w(110.0).step(0.5), gap()])]),
            ],
            foot: vec![btn("scan", "拍照建表…").ico("camera", 13.0).tip("拍下印好的空白表格，生成格子对得上的表格"), btn("more", "更多设置…").tip("打开完整的表格窗口：识别底图、分页、批量导出、整表格式"), btn("cancel", "取消"), btn("ok", "放入画布").st(1).off(self.plain().is_none())],
            ..Default::default()
        }
    }

    fn act(self: Rc<Self>, id: &str, v: &str) {
        match id {
            "tab" => self.tab.set(int_or(v, 0).clamp(0, 2) as usize),
            "border" => self.v.set("border", v == "1"),
            // 换工作表：读完再重画缩略图（不然还是上一张表）
            "sheet" => {
                let (me, i) = (self.clone(), int_or(v, 0).max(0) as usize);
                return spawn(async move {
                    me.clone().load(i).await;
                    if crate::dlg::paint_ok(&*me) {
                        me.paint();
                    }
                });
            }
            "file" => {
                let me = self.clone();
                return spawn(async move {
                    if let Some(p) = pick_open("选择 Excel 或 Word 表格文件", &["xlsx", "xls", "docx"], None).await {
                        // 没读成就还是原来那个文件，换工作表时别去读那个坏的
                        let old = me.path.replace(p);
                        if !me.clone().load(0).await {
                            *me.path.borrow_mut() = old;
                        }
                        if !crate::dlg::is_open(&*me) {
                            return;
                        }
                        if crate::dlg::paint_ok(&*me) {
                            me.paint();
                        }
                    }
                });
            }
            "more" => {
                dlg::close(&self);
                return crate::sheet::open(None);
            }
            "scan" => {
                dlg::close(&self);
                return crate::sheet::open_scan();
            }
            "cancel" => return dlg::close(&self),
            "ok" => return spawn(self.submit()),
            "enter" => return,
            _ => match id.strip_prefix("p.") {
                Some(i) => self.preset.set(int_or(i, 0).clamp(0, PRESETS.len() as i64 - 1) as usize),
                None => self.v.set(id, v),
            },
        }
        self.paint();
        app().touch();
    }

    fn canvas(self: Rc<Self>, e: crate::dlg::CvEv) {
        if let crate::dlg::CvEv::Size(w, h) = e {
            self.size.set((w, h));
            self.paint();
        }
    }

    fn closed(self: Rc<Self>) {
        crate::board::clear();
    }
}

pub fn open_new() {
    crate::board::clear();
    let d = Rc::new(New {
        size: Cell::new((620.0, 298.0)),
        tab: Cell::new(0),
        preset: Cell::new(0),
        v: Vals::new(json!({"rows": "6", "cols": "4", "w": num(170.0), "h": num(12.0), "border": true, "size": num(5.0)})),
        path: RefCell::default(),
        book: Default::default(),
        names: RefCell::default(),
        at: Cell::new(0),
        doc: RefCell::default(),
    });
    d.paint();
    dlg::open(d);
}
