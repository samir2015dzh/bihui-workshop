//! SD 卡文件窗口和读写机器固件参数窗口（网页版 `openSdModal` / `openFwParamsModal`）。

use crate::app::{app, ok};
use crate::board;
use crate::dialogs::Vals;
use crate::dlg::{self, Dialog, View};
use crate::form::*;
use crate::js::{js, J};
use crate::rt::{call, free, pick_open, pick_save, sleep, spawn};
use crate::GCell;
use bh_desk::serial_mgr::{FwParamsSnapshot, SdSnapshot};
use bh_desk::{FwActionCmd, SdActionCmd};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

/// 状态轮询间隔（毫秒）。
const POLL: u64 = 400;

// ==================== SD 卡文件 ====================

struct Sd {
    name: Vals,
    dir: RefCell<String>,
    selected: RefCell<Option<String>>,
    snap: RefCell<Option<SdSnapshot>>,
    err: RefCell<String>,
    dead: Cell<bool>,
    pages: usize,
    page: usize,
}

fn size_text(n: u64) -> String {
    let f = n as f64;
    match n {
        1_048_576.. => format!("{:.1} MB", f / 1_048_576.0),
        1024.. => format!("{:.1} KB", f / 1024.0),
        _ => format!("{n} B"),
    }
}

impl Sd {
    fn set(&self, s: SdSnapshot) {
        match &s.entries {
            // 所在目录没了（换卡、被删）就回到根目录
            None if s.connected => {
                self.dir.borrow_mut().clear();
                *self.selected.borrow_mut() = None;
            }
            Some(l) => {
                let mut sel = self.selected.borrow_mut();
                if sel.as_ref().is_some_and(|p| !l.iter().any(|e| !e.is_dir && e.path == *p)) {
                    *sel = None;
                }
            }
            None => {}
        }
        self.err.borrow_mut().clear();
        *self.snap.borrow_mut() = Some(s);
        if !self.dead.get() {
            app().touch();
        }
    }

    async fn poll(self: Rc<Self>) {
        let dir = self.dir.borrow().clone();
        let asked = dir.clone();
        match free(move |s| bh_desk::sd_state(s, dir)).await {
            // 等结果时换了目录，这份就不要了
            Ok(s) if *self.dir.borrow() == asked => self.set(s),
            Ok(_) => {}
            Err(e) => {
                *self.err.borrow_mut() = e;
                app().touch();
            }
        }
    }

    async fn run(self: Rc<Self>, cmd: SdActionCmd) {
        let dir = self.dir.borrow().clone();
        if let Some(s) = ok(call(move |s| bh_desk::sd_action(s, cmd, dir)).await) {
            self.set(s);
        }
    }

    async fn upload(self: Rc<Self>, all: bool) {
        let (name, page) = (self.name.s("name"), self.page);
        if let Some(s) = ok(call(move |s| bh_desk::sd_upload(s, name, all, page)).await) {
            self.dir.borrow_mut().clear();
            self.set(s);
        }
    }

    fn rows(&self) -> Vec<Row> {
        let tip = |t: &str| vec![Row { pad: 20.0, ..row(vec![para(t, 12)]) }];
        let snap = self.snap.borrow();
        let Some(s) = &*snap else { return vec![] };
        if !s.connected {
            return tip("尚未连接写字机。请先在右侧连接 Marlin 写字机（或选择 MOCK 模拟演练端口），再点「读取SD卡」。");
        }
        let up = !self.dir.borrow().is_empty();
        let list = s.entries.as_deref().unwrap_or(&[]);
        if list.is_empty() && !up {
            return tip("没有文件。点「读取SD卡」从写字机读取文件列表。");
        }
        let sel = self.selected.borrow();
        let mut v = Vec::new();
        if up {
            v.push(file("up", "上一级", "chevronLeft", String::new(), false));
        }
        v.extend(list.iter().enumerate().map(|(i, e)| {
            let (ico, size) = if e.is_dir { ("folderOpen", String::new()) } else { ("layers", size_text(e.size)) };
            file(&format!("f{i}"), &e.name, ico, size, !e.is_dir && sel.as_deref() == Some(&e.path))
        }));
        v.into_iter().map(|c| Row { pad: 0.0, ..row(vec![c]) }).collect()
    }
}

impl Dialog for Sd {
    fn view(&self) -> View {
        let snap = self.snap.borrow();
        let s = snap.as_ref();
        let (up, on) = (s.is_some_and(|s| s.uploading), s.is_some_and(|s| s.connected));
        let off = up || !on;
        let dir = self.dir.borrow();
        let path = format!("SD 卡 /{dir}{}　共 {} 个文件", if dir.is_empty() { "" } else { "/" }, s.map_or(0, |s| s.file_count));
        let msg = match s {
            _ if !self.err.borrow().is_empty() => self.err.borrow().clone(),
            Some(s) if !s.upload_text.is_empty() => s.upload_text.clone(),
            _ => "无信息".into(),
        };
        View {
            title: "SD卡文件".into(),
            wide: true,
            cards: vec![
                plain(vec![rowg(
                    6.0,
                    vec![
                        btn("init", "初始化SD卡").sm().off(off),
                        btn("refresh", "读取SD卡").sm().st(2).ico("refresh", 13.0).off(off),
                        btn("print", "打印选中文件").sm().ico("play", 13.0).off(off),
                        btn("delete", "删除文件").sm().ico("trash", 13.0).off(off),
                        gap(),
                    ],
                )]),
                plain(vec![row(vec![para(path, 10)])]),
                Card { kind: 4, rows: self.rows(), ..Default::default() },
                card(
                    "保存到SD卡",
                    vec![lbl("关闭窗口不会中断后台保存")],
                    vec![
                        rowg(
                            8.0,
                            vec![
                                lbl("文件名（英文数字，老固件最多 8 位）"),
                                txt("name", "", self.name.s("name")).live().w(140.0),
                                lbl(".gco"),
                                btn("save", format!("保存当前页（第 {} 页）", self.page + 1)).sm().st(1).off(off),
                                btn("all", format!("保存全部页面（{} 页）", self.pages)).sm().st(2).off(off),
                                gap(),
                                btn("stop", "取消保存").sm().off(!up),
                            ],
                        ),
                        row(vec![bar(if up { s.map_or(0.0, |s| s.upload_pct as f64) } else { 0.0 })]),
                        row(vec![para(msg, 10)]),
                    ],
                ),
            ],
            foot: vec![btn("cancel", "关闭")],
            ..Default::default()
        }
    }

    fn act(self: Rc<Self>, id: &str, v: &str) {
        if let Some(i) = id.strip_prefix('f').and_then(|x| x.parse::<usize>().ok()) {
            let e = self.snap.borrow().as_ref().and_then(|s| s.entries.as_ref()?.get(i).map(|e| (e.is_dir, e.name.clone(), e.path.clone())));
            match e {
                Some((true, name, _)) if v == "open" => {
                    let d = self.dir.borrow().clone();
                    *self.dir.borrow_mut() = if d.is_empty() { name } else { format!("{d}/{name}") };
                    *self.selected.borrow_mut() = None;
                    spawn(self.poll());
                }
                Some((false, _, path)) => *self.selected.borrow_mut() = Some(path),
                _ => {}
            }
            return;
        }
        let picked = || {
            let p = self.selected.borrow().clone();
            if p.is_none() {
                app().toast("请先选择文件");
            }
            p
        };
        match id {
            "up" if v == "open" => {
                let d = self.dir.borrow().clone();
                *self.dir.borrow_mut() = d.rsplit_once('/').map_or(String::new(), |x| x.0.into());
                *self.selected.borrow_mut() = None;
                spawn(self.poll());
            }
            "refresh" => {
                self.dir.borrow_mut().clear();
                *self.selected.borrow_mut() = None;
                spawn(self.run(SdActionCmd::Refresh));
            }
            "init" => spawn(self.run(SdActionCmd::Init)),
            "print" => {
                if let Some(path) = picked() {
                    // 机器会马上动起来：先问一声；连点只发一次
                    let Some(g) = dlg::submitting(&*self) else { return };
                    spawn(async move {
                        let _g = g;
                        if dlg::confirm_with("打印", &format!("让写字机开始打印 SD 卡上的 {path}？"), "开始打印", "取消", false).await {
                            app().toast("开始打印！请留意写字机液晶屏上的显示。");
                            self.run(SdActionCmd::Print { path }).await;
                        }
                    });
                }
            }
            "delete" => {
                if let Some(path) = picked() {
                    spawn(async move {
                        if dlg::confirm_with("删除文件", &format!("从 SD 卡删除 {path}？删除后无法恢复。"), "删除", "取消", true).await {
                            self.run(SdActionCmd::Delete { path }).await;
                        }
                    });
                }
            }
            "stop" => spawn(self.run(SdActionCmd::CancelUpload)),
            "save" => spawn(self.upload(false)),
            "all" => spawn(self.upload(true)),
            "cancel" => dlg::close(&self),
            "name" => self.name.set("name", v),
            _ => {}
        }
    }

    fn closed(self: Rc<Self>) {
        self.dead.set(true);
    }
}

pub fn open_sd() {
    let (page, pages) = {
        let a = app();
        let st = a.st.borrow();
        (st.page, st.pages.max(1))
    };
    let d = Rc::new(Sd {
        name: Vals::new(json!({"name": "page"})),
        dir: RefCell::default(),
        selected: RefCell::default(),
        snap: RefCell::default(),
        err: RefCell::default(),
        dead: Cell::new(false),
        pages,
        page,
    });
    dlg::open(d.clone());
    spawn(async move {
        // 原实现打开对话框就读一次 SD 卡（M20）；未连接时只显示提示
        d.clone().poll().await;
        if d.snap.borrow().as_ref().is_some_and(|s| s.connected && !s.uploading) {
            d.clone().run(SdActionCmd::Refresh).await;
        }
        while !d.dead.get() {
            sleep(POLL).await;
            d.clone().poll().await;
        }
    });
}

// ==================== 机器固件参数 ====================

const GROUPS: [(&str, &str, &str); 3] = [("电机步数每毫米", "步/mm", "M92"), ("最大速度", "mm/s", "M203"), ("加速度", "mm/s²", "M201")];
const AXES: [&str; 4] = ["X", "Y", "Z", "E"];
/// 参数表的列宽（说明列占剩余），表头高、行高。
const COLS: [f32; 4] = [56.0, 110.0, 180.0, 90.0];
const HEAD: f32 = 26.0;
const LINE: f32 = 28.0;

struct Param {
    id: i32,
    value: f64,
    name: String,
    unit: String,
    desc: String,
}

struct Fw {
    grbl: bool,
    snap: RefCell<Option<FwParamsSnapshot>>,
    sig: RefCell<String>,
    params: RefCell<Vec<Param>>,
    /// Marlin 从机器（或档案）得到的值。
    marlin: Cell<[[f64; 4]; 3]>,
    /// 输入框里的文字，键是参数号；Marlin 为 `组*4+轴`。
    text: RefCell<BTreeMap<i32, String>>,
    filter: RefCell<String>,
    err: RefCell<String>,
    wrote: Cell<bool>,
    /// 刚写进去的那几格，等回读到机器存下来的值。
    sent: RefCell<BTreeMap<i32, String>>,
    /// 已经发了回读。
    back: Cell<bool>,
    dead: Cell<bool>,
}

/// 机器存的是单精度：按单精度最短的写法显示，原样写回去还是同一个数（`$100=78.74016` 不会被改成 78.7402）。
fn fmt(v: f64) -> String {
    format!("{}", v as f32)
}

fn parse(t: &str) -> Option<f64> {
    t.trim().parse::<f64>().ok().filter(|x| x.is_finite())
}

/// 0 没改 1 改过 2 不是数字。
fn mark(t: &str, machine: f64) -> i32 {
    match parse(t) {
        None => 2,
        Some(v) if v as f32 != machine as f32 => 1,
        _ => 0,
    }
}

/// 机器给了新值：没改过的格子换成新值，正在改的留着。原来没有这一项（断线时表是空的）却有字的，也是改过的。
fn merge(text: &BTreeMap<i32, String>, old: impl Fn(i32) -> Option<f64>, new: impl Iterator<Item = (i32, f64)>) -> BTreeMap<i32, String> {
    let mut out: BTreeMap<i32, String> = new.map(|(k, v)| (k, fmt(v))).collect();
    let edited = text.iter().filter(|(k, t)| old(**k).is_none_or(|v| mark(t, v) != 0));
    out.extend(edited.map(|(k, t)| (*k, t.clone())));
    out
}

/// 写进去的数机器只存三位小数（有的参数只存整数）：回读到的和写的只差这一点，就是写成了，格子照机器的来。
/// 差得多的是没收下，或者写了以后又改过，留着。
fn settled(text: &mut BTreeMap<i32, String>, sent: &BTreeMap<i32, String>, new: impl Iterator<Item = (i32, f64)>) {
    for (k, v) in new {
        let Some(t) = text.get_mut(&k).filter(|t| sent.get(&k).is_some_and(|s| s == *t)) else { continue };
        let near = |x: f64| (x - v).abs() < 0.01 || v.fract() == 0.0 && (x - v).abs() < 1.0;
        if parse(t).is_some_and(near) {
            *t = fmt(v);
        }
    }
}

impl Fw {
    fn connected(&self) -> bool {
        self.snap.borrow().as_ref().is_some_and(|s| s.connected)
    }

    /// 机器那边的值变了：输入框换成机器的值，改过还没写进去的留着。
    fn load(&self, s: &FwParamsSnapshot) {
        let text;
        if self.grbl {
            let list: Vec<Param> = js(&s.grbl)
                .as_array()
                .into_iter()
                .flatten()
                .map(|p: &Value| Param {
                    id: p.i("id", 0) as i32,
                    value: p.n("value", 0.0),
                    name: p.s("name"),
                    unit: p.s("unit"),
                    desc: p.s("description"),
                })
                .collect();
            let old = self.params.borrow();
            text = merge(&self.text.borrow(), |k| old.iter().find(|p| p.id == k).map(|p| p.value), list.iter().map(|p| (p.id, p.value)));
            drop(old);
            *self.params.borrow_mut() = list;
        } else {
            let m = js(&s.marlin);
            let mut v = [[0.0; 4]; 3];
            for (g, l) in v.iter_mut().enumerate() {
                for (i, x) in l.iter_mut().enumerate() {
                    *x = m.get(g).and_then(|r| r.get(i)).and_then(Value::as_f64).unwrap_or(0.0);
                }
            }
            let old = self.marlin.get();
            let new = v.iter().flatten().enumerate().map(|(k, x)| (k as i32, *x));
            text = merge(&self.text.borrow(), |k| old.as_flattened().get(k as usize).copied(), new);
            self.marlin.set(v);
        }
        *self.text.borrow_mut() = text;
    }

    fn set(&self, s: FwParamsSnapshot) {
        let sig = if self.grbl { json!([js(&s.grbl)]) } else { json!([js(&s.marlin), s.marlin_rev]) }.to_string();
        let fresh = sig != *self.sig.borrow() && !s.reading;
        if fresh {
            *self.sig.borrow_mut() = sig;
            self.load(&s);
        }
        let back = self.back.get() && !s.reading && !s.writing;
        if back {
            self.back.set(false);
            let sent = self.sent.take();
            let mut text = self.text.borrow_mut();
            if self.grbl {
                settled(&mut text, &sent, self.params.borrow().iter().map(|p| (p.id, p.value)));
            } else {
                let m = self.marlin.get();
                settled(&mut text, &sent, m.as_flattened().iter().enumerate().map(|(k, x)| (k as i32, *x)));
            }
        }
        self.err.borrow_mut().clear();
        // 连上、断开：值不动，表里「没有连接」的提示要跟着变
        let turned = self.connected() != s.connected;
        *self.snap.borrow_mut() = Some(s);
        if self.dead.get() {
            return;
        }
        if fresh || turned || back {
            self.paint();
        }
        app().touch();
    }

    fn paint(&self) {
        if !self.grbl {
            return;
        }
        let list = self.params.borrow();
        let none = list.is_empty().then(|| {
            if self.connected() {
                "还没有读到参数，点「读取」从写字机读取 $$。"
            } else {
                "没有连接机器，无法获取参数！请先连接 Grbl 写字机（或选择 MOCK 模拟演练端口）。"
            }
        });
        let q = self.filter.borrow().trim().to_lowercase();
        let hit: Vec<&Param> =
            list.iter().filter(|p| q.is_empty() || format!("${} {} {}", p.id, p.name, p.unit).to_lowercase().contains(&q)).collect();
        let (vw, vh) = board::grid_view();
        let (_, sy) = board::grid_scroll();
        let mut cols: Vec<(f32, f32)> = Vec::new();
        let mut x = 0.0;
        for w in COLS.into_iter().chain([(vw - COLS.iter().sum::<f32>()).max(200.0)]) {
            cols.push((x, w));
            x += w;
        }
        let cell = |i: usize, y: f32, h: f32| GCell { x: cols[i].0, w: cols[i].1, y, h, ..Default::default() };
        let mut out: Vec<GCell> = ["参数", "值", "名称", "单位", "说明"]
            .iter()
            .enumerate()
            .map(|(i, t)| GCell { text: (*t).into(), kind: 2, ..cell(i, 0.0, HEAD) })
            .collect();
        if let Some(t) = none {
            out.push(GCell { text: t.into(), kind: 1, style: 2, y: HEAD, w: x, h: 22.0, ..Default::default() });
            return board::show_grid(out, x, HEAD + 22.0, "");
        }
        let text = self.text.borrow();
        for (i, p) in hit.iter().enumerate() {
            let y = HEAD + LINE * i as f32;
            if y + LINE < sy || y > sy + vh {
                continue;
            }
            let t = text.get(&p.id).cloned().unwrap_or_default();
            // 表格输入框的 3 / 4 是「改过 / 填错」
            let style = [0, 3, 4][mark(&t, p.value) as usize];
            out.push(GCell { text: slint::format!("${}", p.id), kind: 1, style: 5, ..cell(0, y, LINE) });
            out.push(GCell { id: slint::format!("d.p{}", p.id), text: t.into(), style, ..cell(1, y, LINE) });
            out.push(GCell { text: p.name.as_str().into(), kind: 1, ..cell(2, y, LINE) });
            out.push(GCell { text: p.unit.as_str().into(), kind: 1, style: 6, ..cell(3, y, LINE) });
            out.push(GCell { text: p.desc.as_str().into(), kind: 1, style: 1, ..cell(4, y, LINE) });
        }
        board::show_grid(out, x, HEAD + LINE * hit.len() as f32, "");
    }

    async fn poll(self: Rc<Self>) {
        match free(bh_desk::fw_state).await {
            Ok(s) => {
                // 写完自动回读，显示机器确认后的值
                let done = self.wrote.get() && !s.writing && s.connected && !self.dead.get();
                self.set(s);
                if done {
                    self.wrote.set(false);
                    // 发了回读以后才看：先看会拿到写之前的旧值
                    let r = free(|s| bh_desk::fw_action(s, FwActionCmd::Read)).await;
                    self.back.set(r.is_ok());
                    app().toast("参数已写入，已重新读取");
                }
            }
            Err(e) => {
                *self.err.borrow_mut() = e;
                app().touch();
            }
        }
    }

    async fn run(self: Rc<Self>, cmd: FwActionCmd) {
        let write = matches!(cmd, FwActionCmd::WriteGrbl { .. } | FwActionCmd::WriteMarlin { .. });
        let Some(r) = ok(call(move |s| bh_desk::fw_action(s, cmd)).await) else { return };
        if write && r.written == 0 {
            app().toast("没有改动，无需写入");
        } else if write {
            self.wrote.set(true);
            self.back.set(false);
            *self.sent.borrow_mut() = self.text.borrow().clone();
            app().toast(&format!("正在写入 {} 行参数…", r.written));
        }
        *self.snap.borrow_mut() = Some(r.state);
        app().touch();
    }

    /// 收集输入框的值，有一格不是数字或超出范围就报错、一项也不写。
    /// 改过的格子才查范围：步数、速度、加速度写成 0 或负数存进 EEPROM，机器就走不动或反着走，重启也回不来。
    fn collect(&self) -> Result<FwActionCmd, String> {
        let text = self.text.borrow();
        let at = |k: i32| text.get(&k).and_then(|t| parse(t)).map(|v| v as f32);
        // 每轴步数 / 最大速度 / 加速度
        let positive = |id: i32| matches!(id, 100..=102 | 110..=112 | 120..=122);
        if self.grbl {
            let mut vals = Vec::new();
            for p in self.params.borrow().iter() {
                let v = at(p.id).ok_or(format!("${} 的值不是数字", p.id))?;
                if v != p.value as f32 {
                    if positive(p.id) && !(v > 0.0 && v <= 1e6) {
                        return Err(format!("${} 要大于 0（不超过 1000000），写成 {v} 机器会走不动", p.id));
                    }
                    if v < 0.0 || v > 1e7 {
                        return Err(format!("${} 不能是 {v}", p.id));
                    }
                }
                vals.push((p.id, v));
            }
            return Ok(FwActionCmd::WriteGrbl { values: vals });
        }
        let old = self.marlin.get();
        let mut params = [[0.0f32; 4]; 3];
        for (g, l) in params.iter_mut().enumerate() {
            for (i, x) in l.iter_mut().enumerate() {
                *x = at((g * 4 + i) as i32).ok_or(format!("{} {} 轴的值不是数字", GROUPS[g].0, AXES[i]))?;
                if *x != old[g][i] as f32 && !(*x > 0.0 && *x <= 1e6) {
                    return Err(format!("{} {} 轴要大于 0（不超过 1000000），写成 {x} 机器会走不动", GROUPS[g].0, AXES[i]));
                }
            }
        }
        Ok(FwActionCmd::WriteMarlin { params })
    }

    async fn import(self: Rc<Self>) {
        let Some(p) = pick_open("导入参数", &["properties"], None).await else { return };
        let Some(v) = ok(call(move |_| bh_desk::fw_import_grbl(p)).await) else { return };
        let total = v.len();
        let mut hit = 0;
        for (id, x) in js(&v).as_array().into_iter().flatten().filter_map(|p| Some((p.get(0)?.as_i64()? as i32, p.get(1)?.as_f64()?))) {
            if let Some(t) = self.text.borrow_mut().get_mut(&id) {
                *t = fmt(x);
                hit += 1;
            }
        }
        if !crate::dlg::is_open(&*self) {
            return;
        }
        if crate::dlg::paint_ok(&*self) {
            self.paint();
        }
        app().toast(&format!("导入完成：填入 {hit} 项（共 {total} 项），点「应用」写入机器"));
    }

    async fn export(self: Rc<Self>) {
        let Some(p) = pick_save("导出参数", "export_grbl_settings.properties", "properties", None).await else { return };
        let v = self.snap.borrow().as_ref().map(|s| s.grbl.iter().map(|g| (g.id, g.value)).collect()).unwrap_or_default();
        if let Some(p) = ok(call(move |_| bh_desk::fw_export_grbl(p, v)).await) {
            app().toast(&format!("导出完成：{p}"));
        }
    }
}

impl Dialog for Fw {
    fn repaint(self: Rc<Self>) {
        self.paint();
    }
    fn view(&self) -> View {
        let snap = self.snap.borrow();
        let s = snap.as_ref();
        let on = self.connected();
        let busy = s.is_some_and(|s| s.reading || s.writing);
        let status = match s {
            _ if !self.err.borrow().is_empty() => self.err.borrow().clone(),
            None => "正在获取状态…".into(),
            Some(s) if !s.connected => "未连接写字机".into(),
            Some(s) if s.writing => "正在写入参数…".into(),
            Some(s) if s.reading => "正在读取参数…".into(),
            Some(s) => format!("已连接（{}）", s.dialect),
        };
        let mut cards = vec![plain(vec![row(vec![para(status, if on && !busy { 9 } else { 10 })])])];
        let off = !on || busy;
        let foot = if self.grbl {
            let mut f = txt("filter", "", self.filter.borrow().as_str()).live().w(200.0);
            f.tip = "筛选：参数号或名称".into();
            let hint = para("改过的值高亮显示，点「应用」只写入改动的项", 10);
            cards.push(plain(vec![rowg(8.0, vec![f, hint]).pad(5.0)]));
            cards.push(plain(vec![row(vec![table(340.0)]).pad(9.0)]));
            vec![
                btn("import", "导入参数"),
                btn("export", "导出参数").off(s.is_none_or(|s| s.grbl.is_empty())),
                btn("read", "读取").ico("refresh", 13.0).off(off),
                btn("ok", "应用").st(1).off(off),
                btn("cancel", "关闭"),
            ]
        } else {
            let hint = match s {
                Some(s) if s.marlin_rev > 0 => "以下为从写字机 EEPROM 读回的值；改动后点「保存到机器」写入（M92/M203/M201 + M500）。",
                Some(s) if s.connected => "正在从写字机读取（M501）…以下暂为机器档案里的值。",
                _ => "没有连接机器，无法获取参数！以下为机器档案里的值，仅供参考。",
            };
            cards.push(plain(vec![row(vec![para(hint, 10)])]));
            let (text, vals) = (self.text.borrow(), self.marlin.get());
            for (g, (title, unit, code)) in GROUPS.iter().enumerate() {
                let cells = AXES.iter().enumerate().map(|(i, a)| {
                    let k = (g * 4 + i) as i32;
                    let t = text.get(&k).cloned().unwrap_or_default();
                    let m = mark(&t, vals[g][i]);
                    nums(&format!("p{k}"), &format!("{a} 轴"), t).live().st(m)
                });
                cards.push(card(&format!("{title}（{unit}）"), vec![lbl(*code)], grid(4, cells.collect())));
            }
            vec![
                btn("read", "读取设置").ico("refresh", 13.0).off(off),
                btn("factory", "恢复出厂设置").off(off),
                // 还没从机器读回来（显示的是机器档案里的值）时不能存：M201 / M203 一写就是一整行四个轴，会把没改的轴也盖成档案值
                btn("ok", "保存到机器").st(1).off(off || s.is_none_or(|s| s.marlin_rev == 0)),
                btn("cancel", "关闭"),
            ]
        };
        View {
            title: if self.grbl { "Grbl固件参数（$$）" } else { "Marlin机器参数（EEPROM）" }.into(),
            wide: true,
            protect: self.grbl || !self.text.borrow().is_empty(),
            cards,
            foot,
            ..Default::default()
        }
    }

    fn act(self: Rc<Self>, id: &str, v: &str) {
        if let Some(k) = id.strip_prefix('p').and_then(|x| x.parse::<i32>().ok()) {
            self.text.borrow_mut().insert(k, v.into());
            return self.paint();
        }
        match id {
            "filter" => {
                *self.filter.borrow_mut() = v.into();
                board::grid_home();
                self.paint();
            }
            "cancel" => dlg::close(&self),
            "import" => spawn(self.import()),
            "export" => spawn(self.export()),
            "read" => spawn(self.run(FwActionCmd::Read)),
            "factory" => spawn(async move {
                let t = "把写字机固件参数恢复为出厂值并存入 EEPROM（M502 + M500）？当前机器里的步数、速度、加速度会被覆盖，不能撤销。";
                if dlg::confirm_with("恢复出厂设置", t, "恢复出厂", "取消", true).await {
                    // 要的是出厂值：正在改的先还原，免得留着盖在新值上
                    let v = self.marlin.get();
                    *self.text.borrow_mut() = v.as_flattened().iter().enumerate().map(|(k, x)| (k as i32, fmt(*x))).collect();
                    self.run(FwActionCmd::FactoryReset).await;
                }
            }),
            "ok" => match self.collect() {
                Ok(c) => spawn(self.run(c)),
                Err(e) => app().toast(&e),
            },
            _ => {}
        }
    }

    fn grid(self: Rc<Self>) {
        if !crate::dlg::is_open(&*self) {
            return;
        }
        if crate::dlg::paint_ok(&*self) {
            self.paint();
        }
    }

    fn closed(self: Rc<Self>) {
        self.dead.set(true);
    }
}

/// 读写固件参数，`grbl` 为假时是 Marlin。
pub fn open_fw(grbl: bool) {
    board::grid_home();
    board::show_grid(vec![], 0.0, 0.0, " ");
    let d = Rc::new(Fw {
        grbl,
        snap: RefCell::default(),
        sig: RefCell::default(),
        params: RefCell::default(),
        marlin: Cell::default(),
        text: RefCell::default(),
        filter: RefCell::default(),
        err: RefCell::default(),
        wrote: Cell::new(false),
        sent: RefCell::default(),
        back: Cell::new(false),
        dead: Cell::new(false),
    });
    dlg::open(d.clone());
    spawn(async move {
        d.clone().poll().await;
        // 打开就读一次；没连接时只显示提示
        if d.snap.borrow().as_ref().is_some_and(|s| s.connected && !s.reading && !s.writing) {
            d.clone().run(FwActionCmd::Read).await;
        }
        while !d.dead.get() {
            sleep(POLL).await;
            d.clone().poll().await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_changed_and_bad_values() {
        assert_eq!((mark("250", 250.0), mark("251", 250.0), mark("", 250.0), mark("1a", 1.0)), (0, 1, 2, 2));
        assert_eq!((fmt(250.12345), fmt(80.0), fmt(78.74016_f32 as f64)), ("250.12344".into(), "80".into(), "78.74016".into()));
        assert_eq!(mark(&fmt(78.74016_f32 as f64), 78.74016_f32 as f64), 0);
    }

    /// 断线（表空了）再连上：正在改的值还在，没改的跟着机器走。
    #[test]
    fn edits_survive_a_reconnect() {
        let text = BTreeMap::from([(100, "80".to_string()), (110, "999".to_string())]);
        let old = |k: i32| Some(if k == 100 { 80.0 } else { 500.0 });
        let gone = merge(&text, old, std::iter::empty());
        assert_eq!(gone, BTreeMap::from([(110, "999".to_string())]));
        let back = merge(&gone, |_| None, [(100, 81.0), (110, 500.0)].into_iter());
        assert_eq!(back, BTreeMap::from([(100, "81".to_string()), (110, "999".to_string())]));
        // 写进去、回读到一样的值：就是没改过，之后照机器的来
        let done = merge(&back, |k| Some(if k == 100 { 81.0 } else { 999.0 }), [(100, 81.0), (110, 700.0)].into_iter());
        assert_eq!(done[&110], "700");
    }

    /// 填的位数比机器存的多：写完就是没改过；没收下的、写了以后又改的留着。
    #[test]
    fn rounded_values_are_not_marked_as_edited() {
        let map = |v: &[(i32, &str)]| v.iter().map(|(k, t)| (*k, t.to_string())).collect::<BTreeMap<_, _>>();
        let sent = map(&[(100, "250.12345"), (30, "999.6"), (110, "5000"), (120, "80.5")]);
        let mut text = sent.clone();
        text.insert(120, "81".into());
        settled(&mut text, &sent, [(100, 250.123), (30, 999.0), (110, 4000.0), (120, 80.5)].into_iter());
        assert_eq!(text, map(&[(100, "250.123"), (30, "999"), (110, "5000"), (120, "81")]));
    }

    #[test]
    fn size_is_readable() {
        assert_eq!((size_text(12), size_text(2048), size_text(3_145_728)), ("12 B".into(), "2.0 KB".into(), "3.0 MB".into()));
    }
}
