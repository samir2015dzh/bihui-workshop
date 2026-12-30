//! 表格窗口、单格编辑和多表批量导出（网页版 `openSheetModal` / `openSheetCellModal` / `runBatchExportForSheet`）。

use crate::app::{app, excel, ok, Sel};
use crate::board;
use crate::dialogs::Vals;
use crate::dlg::{self, Dialog, View};
use crate::form::*;
use crate::grab;
use std::sync::Arc;
use crate::js::{from, int_or, js, num, num_or, show, J};
use crate::rt::{call, clip_get, free, pick_dir, pick_open, pick_save, spawn};
use crate::side::idx;
use crate::GCell;
use bh_desk::commands_ext as ext;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const ALIGN: [&str; 3] = ["Center", "Left", "Right"];
const ALIGN_T: [&str; 3] = ["居中", "左对齐", "右对齐"];

/// 表头高、行高、行号列宽、最窄列宽。
const HEAD: f32 = 30.0;
const LINE: f32 = 26.0;
const FIRST: f32 = 76.0;
const COL: f32 = 88.0;

/// 单行输入框里代表换行的记号：改完写回去还是换行，不会把多行并成一行。
const BREAK: char = '↵';

fn one_line(t: &str) -> String {
    t.replace("\r\n", "\n").replace(['\r', '\n'], &BREAK.to_string())
}

type Cells = Vec<Vec<Option<String>>>;

#[derive(Default)]
struct Data {
    rows: Cells,
    cw: Vec<f64>,
    rh: Vec<f64>,
    merges: Vec<Value>,
}

impl Data {
    fn cols(&self) -> usize {
        self.rows.iter().map(Vec::len).chain([1, self.cw.len()]).max().unwrap_or(1)
    }

    /// 行高列宽补齐到和内容一样多；太小的抬到 8（网页版保存前同样处理）。
    fn dense(&mut self) -> usize {
        let cols = self.cols();
        self.cw.resize(cols, 90.0);
        self.rh.resize(self.rows.len().max(1), 36.0);
        self.cw.iter_mut().chain(&mut self.rh).for_each(|v| *v = v.max(8.0));
        cols
    }

    /// 删行删列后，把出界或只剩一格的合并区去掉。
    fn prune(&mut self) {
        let (mr, mc) = (self.rows.len().max(1) as i64 - 1, self.cols() as i64 - 1);
        self.merges = std::mem::take(&mut self.merges)
            .iter()
            .filter_map(|m| {
                let (r0, r1) = (m.i("firstRow", 0).max(0), m.i("lastRow", 0).min(mr));
                let (c0, c1) = (m.i("firstCol", 0).max(0), m.i("lastCol", 0).min(mc));
                (r0 <= r1 && c0 <= c1 && (r1 > r0 || c1 > c0))
                    .then(|| json!({"firstRow":r0,"lastRow":r1,"firstCol":c0,"lastCol":c1}))
            })
            .collect();
    }
}

struct Sheet {
    /// 格子里有手打的、认出来的字：整表换掉之前要问一句。
    edited: Cell<bool>,
    id: Option<usize>,
    name: String,
    rot: f64,
    v: Vals,
    d: RefCell<Data>,
    fonts: RefCell<(Vec<String>, Vec<i64>)>,
    /// 导入文件里的工作表名和当前选的第几张。
    names: RefCell<Vec<String>>,
    at: Cell<usize>,
    path: RefCell<String>,
    book: bh_desk::Book,
    /// 拍过一页了：可以拍下一页沿用这张表。
    scanned: Cell<bool>,
    /// 格子里还是新建时的示例字。
    sample: Cell<bool>,
    /// 刚打开时的样子。
    start: RefCell<String>,
}

/// 分页结果：每页行数（0 为不分页）、总页数、当前页（0 起）、本页行号范围。
struct Page {
    size: usize,
    total: usize,
    cur: usize,
    rows: std::ops::Range<usize>,
}

impl Sheet {
    /// 内容和设置连成一串，看改过没有。翻到第几页、导入用的几项不算。
    fn mark(&self) -> String {
        const SKIP: [&str; 5] = ["pidx=", "rows=", "cols=", "red=", "scantext="];
        let d = self.d.borrow();
        let v: Vec<String> = self.v.mark().lines().filter(|l| !SKIP.iter().any(|k| l.starts_with(k))).map(String::from).collect();
        format!("{}\n{:?}\n{}", v.join("\n"), self.fonts.borrow(), json!([d.rows, d.cw, d.rh, d.merges]))
    }

    /// 算当前页，顺带把页码收进有效范围。
    fn page(&self) -> Page {
        let size = self.v.i("pln", 0).max(0) as usize;
        let n = self.d.borrow().rows.len();
        let total = if size > 0 { n.max(1).div_ceil(size) } else { 1 };
        let cur = self.v.i("pidx", 1).clamp(1, total as i64) as usize - 1;
        self.v.set("pidx", (cur + 1).to_string());
        let rows = if size > 0 { cur * size..n.min((cur + 1) * size) } else { 0..n };
        Page { size, total, cur, rows }
    }

    /// 只把看得见的格子送到界面；`typed` 是正在输入的行高列宽框，保持用户打的原文。
    fn paint(&self, typed: Option<(&str, &str)>) {
        let rows = self.page().rows;
        let d = self.d.borrow();
        let cols = d.cols();
        let (vw, vh) = board::grid_view();
        let (sx, sy) = board::grid_scroll();
        let cw = ((vw - FIRST) / cols as f32).max(COL);
        let (w, h) = (FIRST + cw * cols as f32, HEAD + LINE * rows.len() as f32);
        let span = |from: f32, to: f32, size: f32, n: usize| {
            ((from / size).floor().max(0.0) as usize).min(n)..((to / size).ceil().max(0.0) as usize).min(n)
        };
        let vis_c = span(sx - FIRST, sx + vw - FIRST, cw, cols);
        let vis_r = span(sy - HEAD, sy + vh - HEAD, LINE, rows.len());
        let size_cell = |key: String, v: f64, label: slint::SharedString| {
            let text = match typed {
                Some((k, t)) if k == key => t.into(),
                _ => show(v.round()).into(),
            };
            GCell { id: slint::format!("d.{key}"), text, label, kind: 3, ..Default::default() }
        };
        let mut out = vec![GCell { text: "行 / 高px".into(), kind: 2, w: FIRST, h: HEAD, ..Default::default() }];
        for c in vis_c.clone() {
            let v = d.cw.get(c).copied().unwrap_or(90.0);
            let cell = size_cell(format!("w{c}"), v, slint::format!("C{}", c + 1));
            out.push(GCell { x: FIRST + cw * c as f32, w: cw, h: HEAD, ..cell });
        }
        for i in vis_r {
            let (r, y) = (rows.start + i, HEAD + LINE * i as f32);
            let v = d.rh.get(r).copied().unwrap_or(34.0);
            let cell = size_cell(format!("h{r}"), v, slint::format!("{}", r + 1));
            out.push(GCell { style: 2, y, w: FIRST, h: LINE, ..cell });
            for c in vis_c.clone() {
                let t = one_line(d.rows[r].get(c).and_then(Option::as_deref).unwrap_or_default());
                out.push(GCell {
                    id: slint::format!("d.g{r}_{c}"),
                    text: t.into(),
                    x: FIRST + cw * c as f32,
                    y,
                    w: cw,
                    h: LINE,
                    ..Default::default()
                });
            }
        }
        board::show_grid(out, w, h, "");
    }

    fn set_data(&self, d: Data) {
        // 导入、识别、扫描都是异步的：结果回来时窗口已经关了，就别去改共用的表格画板
        if !dlg::is_open(self) {
            return;
        }
        self.v.set("rows", d.rows.len().to_string());
        self.v.set("cols", d.cw.len().max(1).to_string());
        self.sample.set(false);
        *self.d.borrow_mut() = d;
        self.paint(None);
        app().touch();
    }

    /// 读文件里的第 `i` 张表；没读成（或者不要了）返回假，窗口里还是原来的内容。
    async fn load(self: Rc<Self>, i: usize) -> bool {
        let (p, mut red) = (self.path.borrow().clone(), self.v.b("red"));
        // 自动段落在「放入 / 更新」时统一处理（含手动输入的格子），导入时不预先缩进
        let r = loop {
            let p = p.clone();
            let book = self.book.clone();
            match call(move |_| bh_desk::excel_parse_table_file(&book, p, i, red, false, 0)).await {
                Ok(r) => break js(&r),
                Err(e) if red && e == bh_desk::NO_TABLE_TEXT => {
                    if !dlg::confirm_with("没有红字", "这份表里没有红字。要把全部文字都导进来吗？", "导入全部文字", "取消", false).await {
                        return false;
                    }
                    red = false;
                    self.v.set("red", false);
                }
                Err(e) => {
                    app().toast(&e);
                    return false;
                }
            }
        };
        self.edited.set(false);
        if red {
            app().toast("只导入了红字。要全部文字，请取消勾选「仅提取红字」");
        }
        *self.names.borrow_mut() = r.strs("sheetNames");
        self.at.set(r.i("selectedIndex", 0).max(0) as usize);
        self.set_data(Data {
            rows: cells(&r["data"]),
            cw: r.nums("colWidthsPx"),
            rh: r.nums("rowHeightsPx"),
            merges: r.list("merges"),
        });
        true
    }

    /// 要整表换掉了：里面有手打的字先问一句。
    async fn drop_ok(&self) -> bool {
        !self.edited.get() || dlg::confirm_with("换掉表格内容", "表格里已经填好的内容会清掉。要继续吗？", "继续", "取消", true).await
    }


    async fn recognize(self: Rc<Self>) {
        let Some(r) = ok(call(ext::excel_recognize_sheet_from_bg).await) else { return };
        let r = js(&r);
        let (nr, nc) = (r.i("rows", 0) as usize, r.i("cols", 0) as usize);
        let rows = {
            let d = self.d.borrow();
            // 示例的「姓名、张三」不是用户的字，别留在认出来的格子里
            let keep = !self.sample.get() || self.edited.get();
            let at = |y: usize, x: usize| d.rows.get(y).filter(|_| keep).and_then(|l| l.get(x)).cloned().flatten();
            (0..nr).map(|y| (0..nc).map(|x| at(y, x)).collect()).collect()
        };
        let r1 = |k: &str| show((r.n(k, 0.0) * 10.0).round() / 10.0);
        self.v.set("x", r1("xMm"));
        self.v.set("y", r1("yMm"));
        let merges = r.list("merges");
        let m = merges.len();
        self.set_data(Data { rows, cw: r.nums("colWidthsPx"), rh: r.nums("rowHeightsPx"), merges });
        app().toast(&format!("已识别底图表格：{nr} 行 × {nc} 列（含 {m} 处合并格）"));
    }

    /// 扫描建表：照片设成底图，认出表格线；下一页认不出就沿用上一页的表格。
    async fn scan(self: Rc<Self>, gb: grab::Grabbed, next: bool) {
        self.paint(None);
        let f = Arc::new(gb.frame);
        let g = f.clone();
        let r = crate::ocr::waiting("正在找表格线…", move |s, stop| bh_desk::table::scan_table(s, &g.rgba, g.w, g.h, next, stop)).await;
        crate::app::refresh(false).await;
        if !dlg::is_open(&*self) {
            return;
        }
        let r = match r {
            Ok(r) => r,
            Err(e) if e == bh_desk::ocr::HALTED => return app().toast(&e),
            Err(e) if next => {
                self.d.borrow_mut().rows.iter_mut().flatten().for_each(|c| *c = None);
                self.paint(None);
                app().touch();
                return app().toast(&format!("这张没认出表格线（{e}），沿用上一张的表格；位置不准可以改坐标 X / Y"));
            }
            Err(e) => return app().toast(&format!("没认出表格：{e}。要拍正、表格线要清楚")),
        };
        let (nr, nc) = (r.rows, r.cols);
        let mut rows: Cells = vec![vec![None; nc]; nr];
        // 认字没认全的地方
        let mut why = String::new();
        // 认字按设置走：选了本地就在本机认、一张图也不上传；选了云端才先问同意
        let engine = if !self.v.b("scantext") {
            None
        } else if call(|s| Ok(bh_desk::ocr::settings(s).engine)).await.ok() == Some(bh_desk::ocr::Engine::Local) {
            Some(bh_desk::ocr::Engine::Local)
        } else {
            crate::ocr::cloud_ok().await.map(|_| bh_desk::ocr::Engine::Cloud)
        };
        if let Some(engine) = engine {
            let g = f.clone();
            let rr = r.clone();
            let t = crate::ocr::waiting("正在认格子里的字…（停止后仍会按找到的线建表，只是格子空着）", move |s, stop| {
                let d = bh_desk::ocr::recognize(s, &g.rgba, g.w, g.h, Some(engine), stop)?;
                let mut why = String::new();
                if d.bad > 0 {
                    why += &format!("；云端回来的有 {} 行格式不对，没读出来", d.bad);
                }
                if d.cut {
                    why += "；云端的回答太长、被截断了，后面的格子没认全";
                }
                if d.adrift() > 0 {
                    why += &format!("；有 {} 行字没对上位置，没放进格子", d.adrift());
                }
                Ok((bh_desk::table::cell_texts(s, &rr, &d, &g.rgba), why))
            })
            .await;
            if !dlg::is_open(&*self) {
                return;
            }
            match t {
                Ok((t, w)) => (rows, why) = (t, w),
                Err(e) if e == bh_desk::ocr::HALTED => {}
                Err(e) if e == bh_desk::ocr::NO_KEY => crate::ocr::no_key().await,
                Err(e) => app().toast(&format!("认字没成功：{e}")),
            }
        }
        let same = next && {
            let d = self.d.borrow();
            d.rows.len() == nr && d.cols() == nc
        };
        let r = js(&r);
        let r1 = |k: &str| show((r.n(k, 0.0) * 10.0).round() / 10.0);
        self.v.set("x", r1("xMm"));
        self.v.set("y", r1("yMm"));
        let head: Vec<String> = rows.first().map(|l| l.iter().flatten().cloned().collect()).unwrap_or_default();
        let read = rows.iter().flatten().flatten().any(|t| !t.trim().is_empty());
        self.set_data(Data { rows, cw: r.nums("colWidthsPx"), rh: r.nums("rowHeightsPx"), merges: r.list("merges") });
        self.scanned.set(true);
        if read {
            self.edited.set(true);
        }
        let mut msg = if !next {
            format!("已按照片建表：{nr} 行 × {nc} 列，照片设成了页面底图")
        } else if same {
            format!("下一张：同样 {nr} 行 × {nc} 列，按这张微调了位置")
        } else {
            format!("这张的表格不一样（{nr} 行 × {nc} 列），已按这张重新建")
        };
        if !head.is_empty() {
            msg += &format!("；表头：{}", head.join("｜"));
        }
        app().toast(&(msg + &why));
    }

    fn body(&self) -> Value {
        let mut d = self.d.borrow_mut();
        d.dense();
        d.prune();
        json!({"allData": d.rows, "merges": d.merges, "colWidthsPx": d.cw, "rowHeightsPx": d.rh})
    }

    async fn export(self: Rc<Self>) {
        let Some(p) = pick_save("导出Excel", "export.xlsx", "xlsx", None).await else { return };
        let mut req = self.body();
        req.put("path", p);
        let Some(q) = ok(from(req)) else { return };
        if let Some(p) = ok(call(move |_| bh_desk::excel_export_xlsx(q)).await) {
            app().toast(&format!("导出成功！{p}"));
        }
    }

    async fn save(self: Rc<Self>, format_all: bool) {
        let Some(_g) = dlg::submitting(&*self) else { return };
        let v = &self.v;
        let (f, c) = self.fonts.borrow().clone();
        let mut req = self.body();
        let p = self.page();
        req.merge(json!({
            "id": self.id, "name": self.name, "xMm": v.n("x", 18.0), "yMm": v.n("y", 22.0), "rotationDeg": self.rot,
            "outputBorder": v.b("border"), "autoGp": v.b("autogp"), "gpNum": v.i("gpnum", 1).clamp(1, 5),
            "pageLineNum": p.size, "pageIndex": p.cur, "fontSizeMm": v.n("size", 5.5).max(0.1), "redOnly": v.b("red"),
            "formatAll": format_all, "fonts": f, "chances": c, "cellRotationDeg": v.n("rot", 0.0),
        }));
        req.merge(fmt_req(v));
        let Some(q) = ok(from(req)) else { return };
        if excel(move |s| bh_desk::excel_upsert_sheet(s, q)).await {
            let t: Vec<String> = self.d.borrow().rows.iter().flatten().flatten().filter(|s| !s.is_empty()).cloned().collect();
            dlg::close(&self);
            dlg::warn_missing(f, t.join("\n")).await;
        }
    }

    /// 加减行列。
    fn resize(&self, id: &str) {
        let mut d = self.d.borrow_mut();
        let (cols, rows) = (d.cols(), d.rows.len());
        match id {
            "addr" => {
                d.rh.resize(rows, 36.0);
                d.rows.push(vec![None; cols]);
                d.rh.push(36.0);
            }
            "delr" if rows > 1 => {
                d.rows.pop();
                d.rh.truncate(rows - 1);
                d.prune();
            }
            "addc" => {
                d.rows.iter_mut().for_each(|r| r.resize(cols + 1, None));
                d.cw.resize(cols + 1, 90.0);
            }
            "delc" if cols > 1 => {
                d.rows.iter_mut().for_each(|r| r.truncate(cols - 1));
                d.cw.truncate(cols - 1);
                d.prune();
            }
            _ => {}
        }
    }

    /// 表格里的输入框：`g行_列` 内容，`w列` 列宽，`h行` 行高。返回是否认得。
    fn cell_input(&self, id: &str, v: &str) -> bool {
        let at = |p: char| id.strip_prefix(p).and_then(|x| x.parse::<usize>().ok());
        if let Some((r, c)) = id.strip_prefix('g').and_then(|x| x.split_once('_')) {
            let (Ok(r), Ok(c)) = (r.parse::<usize>(), c.parse::<usize>()) else { return false };
            self.edited.set(true);
            if let Some(l) = self.d.borrow_mut().rows.get_mut(r) {
                l.resize(l.len().max(c + 1), None);
                l[c] = (!v.is_empty()).then(|| v.replace(BREAK, "\n"));
            }
            self.paint(None);
            return true;
        }
        if let Some(c) = at('w') {
            let mut d = self.d.borrow_mut();
            let n = d.cols();
            d.cw.resize(n, 90.0);
            if let Some(x) = d.cw.get_mut(c) {
                *x = num_or(v, 80.0).max(8.0);
            }
        } else if let Some(r) = at('h') {
            let n = num_or(v, 0.0);
            let mut d = self.d.borrow_mut();
            let len = d.rows.len();
            d.rh.resize(len, 36.0);
            if let Some(x) = d.rh.get_mut(r) {
                *x = if n <= 0.0 { 0.0 } else { n.max(8.0) };
            }
        } else {
            return false;
        }
        self.paint(Some((id, v)));
        true
    }
}

/// 表格和单格窗口共有的格式项。
fn fmt_req(v: &Vals) -> Value {
    json!({
        "spaceMm": v.n("space", 1.0), "lineGapOffsetMm": v.n("lgo", 1.0), "contentAlign": v.s("align"),
        "alignOffsetX": v.n("ox0", 0.0), "alignOffsetXMax": v.n("ox1", 0.0),
        "alignOffsetY": v.n("oy0", 0.0), "alignOffsetYMax": v.n("oy1", 0.0),
    })
}

/// 格式项的初值，`pi` 里没有的依次取 `base` 和默认值。
fn fmt_vals(pi: &Value, base: &Value) -> Value {
    let g = |k: &str, d: f64| num(pi.n(k, base.n(k, d)));
    let own = |k: &str| num(pi.n(k, 0.0));
    let align = pi.s("contentAlign");
    json!({
        "size": g("lineGap", 5.5), "space": g("space", 1.0), "lgo": g("lineGapOffset", 1.0), "rot": own("rotation"),
        "align": if ALIGN.contains(&align.as_str()) { &align } else { ALIGN[0] },
        "ox0": own("alignOffsetX"), "ox1": own("alignOffsetXMax"), "oy0": own("alignOffsetY"), "oy1": own("alignOffsetYMax"),
    })
}

fn cells(v: &Value) -> Cells {
    let row = |r: &Value| r.as_array().into_iter().flatten().map(|c| c.as_str().map(String::from)).collect();
    v.as_array().into_iter().flatten().map(row).collect()
}

/// 工具行里的说明字。
fn word(t: &str) -> C {
    para(t, 7).grow(0.0)
}

/// 「偏移范围」的下限、上限两框，标题只在前一个上。
fn range2(v: &Vals, k: &str, label: &str, g: f32) -> [C; 2] {
    let f = |i: i32, l: &str| {
        let id = format!("{k}{i}");
        nums(&id, l, v.s(&id)).step(0.5).live().grow(g)
    };
    [f(0, label).spill(), f(1, " ")]
}

impl Dialog for Sheet {
    fn dirty(&self) -> bool {
        self.mark() != *self.start.borrow()
    }
    fn view(&self) -> View {
        let v = &self.v;
        let edit = self.id.is_some();
        let nf = |id: &str, label: &str, step: f64| nums(id, label, v.s(id)).step(step).live();
        let small = |id: &str, w: f32, lo: f64, hi: f64| nums(id, "", v.s(id)).lim(lo, hi, 1.0).live().w(w);
        let sp = || gap().w(0.0);
        let (f, c) = self.fonts.borrow().clone();
        let tags = app().st.borrow().font_tags(&f, &c);
        let p = self.page();
        let mut head = vec![
            btn("import", "选择 Excel / Word").sm().st(1).ico("folderOpen", 13.0),
            btn("recognize", "识别底图表格").sm().st(2).tip("自动识别当前页面背景图中的表格线与合并格"),
            btn("scan", "拍照建表").sm().st(2).ico("camera", 13.0).tip("拍下印好的空白表格，拉正后设成页面底图，认出表格线生成能填的表格，格子正好对上纸上的格子"),
            btn("scan2", "下一页").sm().st(2).off(!self.scanned.get()).tip("拍同样表格的下一张纸：认得出就按这张微调位置，认不出就沿用上一张的表格"),
            chk("scantext", "顺带认字", v.b("scantext")).tip("格子里印好的字（表头等）也认出来填进去，方便对照；按「文字识别设置」走本地或云端。不想写出来的删掉就行"),
            btn("xlsx", "导出Excel").sm().st(2).ico("download", 13.0).tip("把下面表格的内容（红字、蓝框）导出成 .xlsx"),
        ];
        if edit {
            head.push(btn("batch", "多表批量导出 G-code").sm().st(2));
        }
        let gp = "添加 / 更新表格时，每个格子的每段开头缩进几个制表符（含手动输入的内容）";
        let [ox0, ox1] = range2(v, "ox", "水平偏移范围 (mm)", 0.6);
        let [oy0, oy1] = range2(v, "oy", "垂直偏移范围 (mm)", 0.6);
        let mut foot = vec![btn("cancel", "取消")];
        if edit {
            foot.push(btn("fmt", "格式化更新").tip("所有格子统一成上面的整表格式（单独设置过格式的格子也会被覆盖）"));
            foot.push(btn("ok", "更新表格").st(1).tip("更新内容与整表格式；单独设置过格式的格子保留原格式"));
        } else {
            foot.push(btn("ok", "放入画布").st(1));
        }
        View {
            title: if edit { "编辑表格与批量导出" } else { "新建空白表格 / 导入文档 / 识别底图" }.into(),
            wide: true,
            protect: true,
            cards: vec![
                card(
                    "新建空表 / 导入文档 / 识别页面底图",
                    head,
                    vec![rowg(
                        4.0,
                        vec![
                            word("空白表行数"),
                            small("rows", 58.0, 1.0, 512.0),
                            word("× 列数"),
                            small("cols", 56.0, 1.0, 256.0),
                            btn("blank", "生成空表").xs(),
                            sp(),
                            chk("red", "仅提取红字", v.b("red")).lg(),
                            sp(),
                            chk("autogp", "自动段落", v.b("autogp")).lg().tip(gp),
                            word("缩进").dim(!v.b("autogp")),
                            small("gpnum", 46.0, 1.0, 5.0).tip(gp).dim(!v.b("autogp")),
                            gap(),
                            word("工作表"),
                            sel("tab", "", &self.names.borrow(), self.at.get()).w(136.0),
                        ],
                    )],
                ),
                plain(grid(
                    6,
                    vec![
                        nf("x", "坐标 X (mm)", 0.5),
                        nf("y", "坐标 Y (mm)", 0.5),
                        nf("size", "字号 (mm)", 0.5),
                        nf("space", "字距 (mm)", 0.2),
                        nf("lgo", "行距微调", 0.5),
                        nf("rot", "格内旋转 (°)", 1.0),
                    ],
                )),
                plain(vec![rowg(
                    8.0,
                    vec![
                        sel("align", "格内对齐", &ALIGN_T, idx(&ALIGN, &v.s("align"))).w(167.0),
                        ox0,
                        ox1,
                        oy0,
                        oy1,
                        fonts("fonts", "书写字体组合（支持多字体权重）", tags, "选字体").grow(2.0),
                    ],
                )]),
                plain(vec![rowg(
                    5.0,
                    vec![
                        chk("border", "同时输出表格边框刀路", v.b("border")).lg(),
                        gap(),
                        word("每页行数(0=不分页)"),
                        nums("pln", "", v.s("pln")).lim(0.0, 1e9, 1.0).w(58.0),
                        btn("prev", "‹").xs().tip("上一页").off(p.size == 0 || p.cur == 0),
                        nums("pidx", "", v.s("pidx")).lim(1.0, p.total as f64, 1.0).w(48.0).tip("当前页码（1 起）").dim(p.size == 0),
                        lbl(format!("/ {} 页", p.total)).dim(p.size == 0),
                        btn("next", "›").xs().tip("下一页").off(p.size == 0 || p.cur + 1 >= p.total),
                        gap(),
                        btn("addr", "+ 行").xs(),
                        btn("delr", "− 行").xs(),
                        btn("addc", "+ 列").xs(),
                        btn("delc", "− 列").xs(),
                    ],
                )]),
                plain(vec![row(vec![table(220.0)])]),
            ],
            foot,
            ..Default::default()
        }
    }

    fn act(self: Rc<Self>, id: &str, v: &str) {
        if self.cell_input(id, v) {
            return;
        }
        match id {
            "align" => self.v.set("align", ALIGN[int_or(v, 0).clamp(0, 2) as usize]),
            "autogp" | "border" => self.v.set(id, v == "1"),
            "red" | "tab" => {
                let (red, v) = (id == "red", v.to_string());
                spawn(async move {
                    if self.path.borrow().is_empty() || self.drop_ok().await {
                        let old = (self.v.b("red"), self.at.get());
                        if red {
                            self.v.set("red", v == "1");
                        } else {
                            self.at.set(int_or(&v, 0).max(0) as usize);
                        }
                        let i = self.at.get();
                        // 没读成：勾选和选中的表都放回去，和格子里的内容对得上
                        if !self.path.borrow().is_empty() && !self.clone().load(i).await {
                            self.v.set("red", old.0);
                            self.at.set(old.1);
                        }
                    }
                    app().touch();
                });
            }
            "import" => spawn(async move {
                if !self.drop_ok().await {
                    return;
                }
                if let Some(p) = pick_open("选择 Excel 或 Word 表格文件", &["xlsx", "xls", "docx"], None).await {
                    let old = (self.path.replace(p), self.v.b("red"));
                    // 没读成：画面还是原来那份，切工作表也还读原来的文件
                    if !self.clone().load(0).await {
                        *self.path.borrow_mut() = old.0;
                        self.v.set("red", old.1);
                        app().touch();
                    }
                }
            }),
            "recognize" => spawn(async move {
                let ask = "行列会换成底图上认出来的；填好的字留在原来的第几行第几列，超出的会去掉。要继续吗？";
                if !self.edited.get() || dlg::confirm_with("识别底图表格", ask, "继续", "取消", true).await {
                    self.recognize().await;
                }
            }),
            "scantext" => self.v.set("scantext", v == "1"),
            "scan" | "scan2" => {
                let (me, next) = (self.clone(), id == "scan2");
                spawn(async move {
                    // 「下一页」就是同一张表接着用，不问
                    if !next && !me.drop_ok().await {
                        return;
                    }
                    grab::open("取图：扫描建表", "下一步：识别表格", move |gb| {
                        spawn(me.clone().scan(gb, next));
                    });
                });
            }
            "xlsx" => spawn(self.export()),
            "batch" => {
                if let Some(id) = self.id {
                    spawn(batch(id, self.v.b("red")));
                }
            }
            "blank" => {
                let (nr, nc) = (self.v.i("rows", 3).clamp(1, 512) as usize, self.v.i("cols", 3).clamp(1, 256) as usize);
                spawn(async move {
                    if !self.drop_ok().await {
                        return;
                    }
                    self.edited.set(false);
                    board::grid_home();
                    self.set_data(Data { rows: vec![vec![None; nc]; nr], cw: vec![90.0; nc], rh: vec![36.0; nr], merges: vec![] });
                    app().toast(&format!("已生成 {nr} 行 × {nc} 列空白表格"));
                });
            }
            "pln" | "pidx" | "prev" | "next" => {
                match id {
                    "prev" => self.v.set("pidx", (self.v.i("pidx", 1) - 1).to_string()),
                    "next" => self.v.set("pidx", (self.v.i("pidx", 1) + 1).to_string()),
                    _ => self.v.set(id, v),
                }
                board::grid_home();
                self.paint(None);
            }
            "addr" | "delr" | "addc" | "delc" => {
                let lost = {
                    let d = self.d.borrow();
                    let has = |c: Option<&Option<String>>| c.and_then(|c| c.as_ref()).is_some_and(|t| !t.trim().is_empty());
                    let last = d.cols() - 1;
                    match id {
                        "delr" if d.rows.len() > 1 => d.rows.last().is_some_and(|r| r.iter().any(|c| has(Some(c)))),
                        "delc" if last > 0 => d.rows.iter().any(|r| has(r.get(last))),
                        _ => false,
                    }
                };
                let id = id.to_string();
                if !lost {
                    self.resize(&id);
                    return self.paint(None);
                }
                spawn(async move {
                    let what = if id == "delr" { "最后一行" } else { "最后一列" };
                    if dlg::confirm_with("删除", &format!("{what}里有字，确定删掉吗？"), "删掉", "取消", true).await {
                        self.resize(&id);
                        self.paint(None);
                        app().touch();
                    }
                });
            }
            "fonts" => {
                let (f, c) = self.fonts.borrow().clone();
                crate::fontcat::open(f, c, false, move |f, c| {
                    *self.fonts.borrow_mut() = (f, c);
                    app().touch();
                });
            }
            "fmt" => spawn(async move {
                if dlg::confirm("把所有格子统一成当前的整表格式？单独设置过格式的格子也会被覆盖。").await {
                    self.save(true).await;
                }
            }),
            "cancel" => spawn(async move {
                dlg::quit(self).await;
            }),
            "ok" => spawn(self.save(false)),
            "enter" => {}
            _ => self.v.set(id, v),
        }
    }

    fn grid(self: Rc<Self>) {
        self.paint(None);
    }
}

/// 新建（`None`）或修改表格。
pub fn open(el: Option<Sel>) {
    let a = app();
    let st = a.st.borrow();
    let raw = el.as_ref().map(|e| (*e.raw).clone()).unwrap_or_default();
    let pi = raw.get("pageInfo").cloned().unwrap_or_default();
    let has = |k: &str| raw.get(k).is_some_and(Value::is_array);
    let first = |x: &str, y: &str| raw.get(if has(x) { x } else { y }).cloned().unwrap_or_default();
    let rows = if el.is_some() {
        cells(&first("allData", "data"))
    } else {
        cells(&json!([["姓名", "科目", "成绩"], ["张三", "数学", "98"], ["李四", "物理", "95"]]))
    };
    let n = rows.len();
    let cw = if has("cellWidth") { raw.nums("cellWidth") } else { vec![95.0; rows.first().map_or(1, Vec::len)] };
    let rh = ["allRowHeights", "cellHeight"].iter().map(|k| raw.nums(k)).find(|h| h.len() == n && n > 0).unwrap_or(vec![38.0; n]);
    let merges = first("allCellRange", "cellRange").as_array().cloned().unwrap_or_default();
    let f = st.eff_fonts(&pi.strs("fontPath"));
    let c = st.eff_chances(&f, &pi.nums("fontChance"));
    let r1 = |x: f64| num((x * 10.0).round() / 10.0);
    let mut v = fmt_vals(&pi, &Value::Null);
    v.merge(json!({
        "x": r1(el.as_ref().map_or(18.0, |e| e.x)), "y": r1(el.as_ref().map_or(22.0, |e| e.y)),
        "rows": n.to_string(), "cols": cw.len().max(1).to_string(), "red": raw.get("redOnly") != Some(&Value::Bool(false)),
        "autogp": false, "gpnum": "1", "border": raw.get("outputBorder") == Some(&Value::Bool(true)),
        "pln": raw.i("pageLineNum", 0).to_string(), "pidx": (raw.i("pageIndex", 0) + 1).to_string(),
    }));
    drop(st);
    board::grid_home();
    let d = Rc::new(Sheet {
        edited: Cell::new(el.is_some()),
        id: el.as_ref().map(|e| e.id),
        name: el.as_ref().map(|e| e.name.clone()).filter(|s| !s.is_empty()).unwrap_or("表格".into()),
        rot: el.as_ref().map_or(0.0, |e| e.rot),
        v: Vals::new(v),
        d: RefCell::new(Data { rows, cw, rh, merges }),
        fonts: RefCell::new((f, c)),
        names: RefCell::new(vec!["默认表".into()]),
        at: Cell::new(0),
        path: RefCell::default(),
        book: Default::default(),
        scanned: Cell::new(false),
        sample: Cell::new(el.is_none()),
        start: RefCell::default(),
    });
    d.paint(None);
    let start = d.mark();
    *d.start.borrow_mut() = start;
    dlg::open(d);
}

/// 扫描建表：开完整表格窗口，直接去取图。
pub fn open_scan() {
    open(None);
    dlg::act("scan", "");
}

// ==================== 单格编辑 ====================

struct OneCell {
    id: usize,
    row: usize,
    col: usize,
    title: String,
    v: Vals,
    fonts: RefCell<(Vec<String>, Vec<i64>)>,
    /// 刚打开时的样子。
    start: String,
}

impl OneCell {
    fn mark(v: &Vals, fonts: &(Vec<String>, Vec<i64>)) -> String {
        format!("{}{fonts:?}", v.mark())
    }

    async fn save(self: Rc<Self>) {
        let Some(_g) = dlg::submitting(&*self) else { return };
        let v = &self.v;
        let (f, c) = self.fonts.borrow().clone();
        let text = v.s("text");
        let mut req = fmt_req(v);
        req.merge(json!({
            "id": self.id, "col": self.col, "row": self.row, "text": text, "fontSizeMm": v.n("size", 5.5).max(1.5),
            "rotationDeg": v.n("rot", 0.0), "fonts": f, "chances": c, "applyToCol": v.b("col"), "applyToRow": v.b("row"),
        }));
        let Some(q) = ok(from(req)) else { return };
        if excel(move |s| ext::excel_update_sheet_cell(s, q)).await {
            dlg::close(&self);
            dlg::warn_missing(f, text).await;
        }
    }
}

impl Dialog for OneCell {
    fn dirty(&self) -> bool {
        Self::mark(&self.v, &self.fonts.borrow()) != self.start
    }
    fn view(&self) -> View {
        let v = &self.v;
        let nf = |id: &str, label: &str, step: f64| nums(id, label, v.s(id)).step(step).live();
        let (f, c) = self.fonts.borrow().clone();
        let tags = app().st.borrow().font_tags(&f, &c);
        let [ox0, ox1] = range2(v, "ox", "水平偏移范围 (mm)", 1.0);
        let [oy0, oy1] = range2(v, "oy", "垂直偏移范围 (mm)", 1.0);
        View {
            title: self.title.clone(),
            protect: true,
            cards: vec![
                plain(vec![
                    rowg(6.0, vec![lbl("单元格文字内容（支持多行换行）"), gap(), btn("clear", "清除").xs(), btn("paste", "粘贴").xs()]),
                    row(vec![area("text", "", v.s("text"), 4.0, "")]),
                ]),
                plain(grid(
                    5,
                    vec![
                        nf("size", "字号 (mm)", 0.5),
                        nf("space", "字距 (mm)", 0.2),
                        nf("lgo", "行距微调", 0.5),
                        nf("rot", "格内旋转 (°)", 1.0),
                        sel("align", "格内对齐", &ALIGN_T, idx(&ALIGN, &v.s("align"))),
                    ],
                )),
                plain(vec![row(vec![ox0, ox1, oy0, oy1])]),
                plain(vec![row(vec![fonts("fonts", "此单元格手写字体组合", tags, "更换")])]),
                plain(vec![rowg(
                    18.0,
                    vec![
                        chk("col", "将格式应用到当前列（不覆盖其他格文字）", v.b("col")),
                        chk("row", "将格式应用到当前行（不覆盖其他格文字）", v.b("row")),
                        gap(),
                    ],
                )]),
            ],
            foot: vec![btn("cancel", "取消"), btn("ok", "保存单元格").st(1)],
            ..Default::default()
        }
    }

    fn act(self: Rc<Self>, id: &str, v: &str) {
        match id {
            "align" => self.v.set("align", ALIGN[int_or(v, 0).clamp(0, 2) as usize]),
            "col" | "row" => self.v.set(id, v == "1"),
            "clear" => self.v.set("text", ""),
            "paste" => match clip_get() {
                Some(t) => self.v.set("text", self.v.s("text") + &t.replace("\r\n", "\n")),
                None => app().toast("无法读取剪贴板，请使用 Ctrl+V"),
            },
            "fonts" => {
                let (f, c) = self.fonts.borrow().clone();
                crate::fontcat::open(f, c, false, move |f, c| {
                    *self.fonts.borrow_mut() = (f, c);
                    app().touch();
                });
            }
            "cancel" => dlg::close_top(),
            "ok" => spawn(self.save()),
            "enter" => {}
            _ => self.v.set(id, v),
        }
    }
}

/// 编辑表格里的某一格。
pub fn open_cell(s: Sel, row: usize, col: usize) {
    let raw = &s.raw;
    let base = raw.get("pageInfo").cloned().unwrap_or_default();
    // 原实现的 infos 下标是 [列][行]，data 是 [行][列]
    let pi = raw.get("infos").and_then(|x| x.get(col)?.get(row)).filter(|x| x.is_object()).unwrap_or(&base).clone();
    let text = raw.get("data").and_then(|x| x.get(row)?.get(col)?.as_str()).unwrap_or_default();
    let mut f = pi.strs("fontPath");
    if f.is_empty() {
        f = base.strs("fontPath");
    }
    if f.is_empty() {
        f.extend(app().st.borrow().fonts.first().cloned());
    }
    let ch = pi.nums("fontChance");
    let c = if ch.len() == f.len() { ch.iter().map(|x| (*x as i64).max(0)).collect() } else { vec![20; f.len()] };
    let (pln, pidx) = (raw.i("pageLineNum", 0).max(0), raw.i("pageIndex", 0).max(0));
    let n = row as i64 + 1;
    let t = if pln > 0 && pidx > 0 { format!("当前页第 {n} 行 / 总第 {} 行", pidx * pln + n) } else { format!("第 {n} 行") };
    let mut v = fmt_vals(&pi, &base);
    v.merge(json!({"text": text, "col": false, "row": false}));
    let (v, fonts) = (Vals::new(v), (f, c));
    dlg::open(Rc::new(OneCell {
        start: OneCell::mark(&v, &fonts),
        id: s.id,
        row,
        col,
        title: format!("编辑当前单元格 ({t}，第 {} 列)", col + 1),
        v,
        fonts: RefCell::new(fonts),
    }));
}

// ==================== 多表批量导出 ====================

pub async fn batch(id: usize, red: bool) {
    let a = app();
    let Some(wb) = pick_open("选择含多工作表的 Excel 工作簿", &["xlsx", "xls"], Some("excel_batch")).await else { return };
    let (p, book) = (wb.clone(), bh_desk::Book::default());
    let b = book.clone();
    let Some(info) = ok(free(move |s| bh_desk::excel_inspect_batch_workbook(s, &b, p, id, red)).await) else { return };
    let info = js(&info);
    let (n, hit) = (info.i("sheetCount", 0), info.i("matchingCount", 0));
    if hit == 0 {
        let r = if red { "且含红字内容" } else { "" };
        return a.toast(&format!("工作簿共 {n} 个工作表，未找到与当前表格行列数一致{r}的工作表"));
    }
    let def = Some(info.s("defaultPrefix")).filter(|s| !s.is_empty()).unwrap_or("batch".into());
    let msg = format!("工作簿共 {n} 个工作表，其中 {hit} 个行列匹配可导出。\n请输入输出文件名前缀（将保存为 <前缀>_<序号>.gcode）：");
    let Some(t) = dlg::prompt(&msg, &def).await else { return };
    let prefix = Some(t.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or(def);
    let Some(dir) = pick_dir("选择批量导出 G-code 输出目录", Some("excel_batch_out")).await else { return };
    let msg = format!("正在导出 {hit} 个工作表…");
    let r = match crate::ocr::waiting(&msg, move |s, stop| bh_desk::excel_batch_export_sheets(s, &book, wb, dir, id, red, Some(prefix), stop)).await {
        Ok(r) => js(&r),
        Err(e) if e == bh_desk::ocr::HALTED => return a.toast("已停止批量导出（已经写好的文件留着）"),
        Err(e) => return a.toast(&e),
    };
    let skip = r.list("skippedSheets").len();
    let t = if skip > 0 { format!("（跳过 {skip} 个不匹配/空工作表）") } else { String::new() };
    a.toast(&format!("批量导出完成：共生成 {} 个 G-code{t}", r.list("writtenFiles").len()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_breaks_survive_the_one_line_box() {
        assert_eq!(one_line("甲\r\n乙\n丙\r丁"), "甲↵乙↵丙↵丁");
        assert_eq!(one_line("甲\n乙").replace(BREAK, "\n"), "甲\n乙");
    }

    #[test]
    fn prune_drops_merges_outside_or_single() {
        let m = |a, b, c, e| json!({"firstRow":a,"lastRow":b,"firstCol":c,"lastCol":e});
        let merges = vec![m(0, 1, 0, 0), m(0, 5, 1, 1), m(1, 4, 0, 0), m(3, 4, 0, 1)];
        let mut d = Data { rows: vec![vec![None; 2]; 2], cw: vec![90.0; 2], rh: vec![36.0; 2], merges };
        d.prune();
        assert_eq!(d.merges, vec![m(0, 1, 0, 0), m(0, 1, 1, 1)]);
    }

    #[test]
    fn dense_fills_missing_sizes() {
        let mut d = Data { rows: vec![vec![None], vec![None; 3]], cw: vec![4.0], rh: vec![], merges: vec![] };
        assert_eq!(d.dense(), 3);
        assert_eq!((d.cw, d.rh), (vec![8.0, 90.0, 90.0], vec![36.0, 36.0]));
    }
}
