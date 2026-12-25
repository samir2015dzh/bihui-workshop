//! 识图识文转手写（17）、手写笔记换成自己的字（18）、一键排版（22）窗口。
//!
//! 左边原图（框的颜色表示把握），右边是插到纸上的手写效果。点一个字可以改字、选「换成手写 / 保留原形 / 不写」；
//! 能加框、删框、并行、调字距字号；排法可选原位重写（原位置、原大小）或自动排版（接着已有内容往下排）。
//! 插入后自成一组，右键可以取消成组。

use crate::app::{app, excel};
use crate::board;
use crate::dlg::{self, CvEv, Dialog, View};
use crate::form::*;
use crate::grab::{self, Grabbed};
use crate::js::{int_or, num_or, show};
use crate::ocr::{cloud_ok, no_key, open_settings};
use crate::painter::{polys_to_cmds, rgba, Painter};
use crate::rt::{call, clip_set, free, spawn};
use bh_desk::grab::Frame;
use bh_desk::ocr::{self as oc, Engine, OcrDoc, LOCAL_MISSING, NO_KEY};
use bh_desk::rewrite::{self as rw, Hand, Layout, Opts, RLine, Way};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// 印刷的讲义、试卷：识图识文转手写。
    Print,
    /// 手写笔记换成自己的字。
    Notes,
    /// 一键排版。
    Layout,
}

impl Kind {
    fn title(self) -> &'static str {
        match self {
            Kind::Print => "识图识文转手写",
            Kind::Notes => "手写笔记换成自己的字",
            Kind::Layout => "一键排版",
        }
    }
}

/// 看什么：左右对照、单独放大看原图、单独放大看写出来的样子。
const SHOWS: [&str; 3] = ["对照", "检查原图", "书写效果"];
const WAYS: [&str; 3] = ["换成手写", "保留原形", "不写"];
/// 「符号…」里能换的符号。
const SYMBOLS: [&str; 24] = ["①", "②", "③", "④", "⑤", "√", "×", "÷", "±", "≤", "≥", "≠", "≈", "°", "℃", "Ω", "α", "β", "π", "△", "→", "←", "↑", "↓"];

fn way_ix(w: Way) -> usize {
    match w {
        Way::Hand => 0,
        Way::Keep => 1,
        Way::Skip => 2,
    }
}

fn ix_way(i: i64) -> Way {
    match i {
        1 => Way::Keep,
        2 => Way::Skip,
        _ => Way::Hand,
    }
}

struct Rw {
    kind: Kind,
    frame: Arc<Frame>,
    width_mm: Cell<Option<f32>>,
    name: String,
    img: slint::Image,
    eng: Cell<usize>,
    layout: Cell<Layout>,
    opts: Cell<Opts>,
    body: Cell<f32>,
    lines: RefCell<Vec<RLine>>,
    busy: Cell<bool>,
    status: RefCell<String>,
    warn: RefCell<String>,
    /// 选中的行、字。
    pick: Cell<Option<(usize, usize)>>,
    adding: Cell<bool>,
    /// 正在拖的框（原图像素）：新增框，或者框选。
    drag: Cell<Option<[f32; 4]>>,
    /// 框选中的字。空着就只看 `pick`。
    many: RefCell<Vec<(usize, usize)>>,
    /// 看什么（[`SHOWS`]）、放大倍数、挪动、中键拖到哪了。
    show: Cell<usize>,
    zoom: Cell<f32>,
    pan: Cell<(f32, f32)>,
    grip: Cell<Option<(f32, f32)>>,
    /// 点了「停止」或关了窗口。每次识别换一个新的。
    stop: RefCell<Arc<AtomicBool>>,
    /// 字体里没有、照原图描的字。
    kept: RefCell<String>,
    auto_rec: Cell<bool>,
    /// 改过几次（见 [`Rw::set_doc`]）。
    edits: Cell<u64>,
    /// 右边预览：纸上的折线（毫米）。
    shown: RefCell<slint::SharedString>,
    page: Cell<[f32; 2]>,
    seq: Cell<u64>,
    /// 正在后台算预览；算的时候又改了。
    working: Cell<bool>,
    again: Cell<bool>,
    view: Cell<(f32, f32)>,
    hand: RefCell<Hand>,
    ctext: RefCell<String>,
    ltext: RefCell<String>,
    /// 正在打字的数字框和打的原文：框里照原文显示，裁进范围的只拿去用（不然想打 50，刚打 5 就成了 30）。
    typed: RefCell<(String, String)>,
    /// 识别过（有字可写）。
    ready: Cell<bool>,
    /// 改字、并行、删框之前的样子，「撤销」一步步退回去。
    past: RefCell<Vec<Vec<RLine>>>,
    /// 刚识别出来的样子，「还原这行」用。
    orig: RefCell<Vec<RLine>>,
}

/// 公式行改成保留原形 / 不写：当成一整块。
fn as_block(l: &mut RLine, w: Way) {
    l.formula = None;
    l.chars = vec![rw::RChar { bbox: l.bbox, conf: 1.0, way: w, ..Default::default() }];
}

impl Rw {
    /// `iw × ih` 的一块放在画面的哪儿、放大多少。对照时各占一半，单独看时占满，还能放大、挪动。
    fn place(&self, iw: f32, ih: f32, right: bool) -> ([f32; 4], f32) {
        let (w, h) = self.view.get();
        let both = self.show.get() == 0;
        let (x0, cw) = if both { (if right { w / 2.0 } else { 0.0 }, w / 2.0) } else { (0.0, w) };
        let (z, (px, py)) = if both { (1.0, (0.0, 0.0)) } else { (self.zoom.get(), self.pan.get()) };
        let s = ((cw - 24.0) / iw).min((h - 34.0) / ih).max(0.01) * z;
        ([x0 + (cw - iw * s) / 2.0 + px, 24.0 + (h - 24.0 - ih * s) / 2.0 + py, iw * s, ih * s], s)
    }

    /// 原图的位置和缩放。
    fn left(&self) -> ([f32; 4], f32) {
        self.place(self.frame.w as f32, self.frame.h as f32, false)
    }

    /// 纸面的位置和每毫米像素。
    fn right(&self) -> ([f32; 4], f32) {
        let [pw, ph] = self.page.get();
        self.place(pw, ph, true)
    }

    fn set_show(&self, v: usize) {
        self.show.set(v);
        self.zoom.set(1.0);
        self.pan.set((0.0, 0.0));
        self.grip.set(None);
    }

    /// 选中的字：框选的，或者点中的那一个。
    fn chosen(&self) -> Vec<(usize, usize)> {
        let m = self.many.borrow();
        if m.is_empty() {
            self.pick.get().into_iter().collect()
        } else {
            m.clone()
        }
    }

    fn paint(&self) {
        let (w, h) = self.view.get();
        let c = board::colors();
        let mut p = Painter::new(w, h);
        let show = self.show.get();
        if show != 2 {
            self.paint_left(&mut p);
        }
        if show != 1 {
            self.paint_right(&mut p, &c);
        }
        // 分隔线和标题
        if show == 0 {
            p.stroke_color(c.line);
            p.width(1.0);
            p.begin();
            p.move_to(w / 2.0, 6.0);
            p.line_to(w / 2.0, h - 6.0);
            p.stroke();
        }
        // 放大后图会伸到说明字底下：垫一条底色
        if show != 0 {
            p.fill_color(c.paper);
            p.fill_rect(0.0, 0.0, w, 26.0);
        }
        p.fill_color(c.muted);
        p.font(11.0, 600);
        let tail = if show == 0 { "".to_string() } else { format!("　{:.0}%　滚轮缩放，中键拖动，双击回到对照", self.zoom.get() * 100.0) };
        if show != 2 {
            p.text(&format!("原图{tail}"), 10.0, 16.0);
        }
        if show != 1 {
            let t = if self.layout.get() == Layout::Auto { "手写效果（自动排版）" } else { "手写效果（原位重写）" };
            p.text(&format!("{t}{tail}"), if show == 0 { w / 2.0 + 10.0 } else { 10.0 }, 16.0);
        }
        board::show(p, w, h);
    }

    fn paint_left(&self, p: &mut Painter) {
        let (r, s) = self.left();
        p.image(&self.img, r[0], r[1], r[2], r[3], 1.0);
        let at = |b: [f32; 4]| (r[0] + b[0] * s, r[1] + b[1] * s, (b[2] - b[0]) * s, (b[3] - b[1]) * s);
        let lines = self.lines.borrow();
        let pick = self.pick.get();
        let chosen = self.chosen();
        // 斜行的框画成斜的
        let quad = |p: &mut Painter, q: [[f32; 2]; 4]| {
            p.begin();
            for (k, q) in q.iter().enumerate() {
                let (x, y) = (r[0] + q[0] * s, r[1] + q[1] * s);
                if k == 0 {
                    p.move_to(x, y);
                } else {
                    p.line_to(x, y);
                }
            }
            p.close();
        };
        for (i, l) in lines.iter().enumerate() {
            for (j, ch) in l.chars.iter().enumerate() {
                let (x, y, bw, bh) = at(ch.bbox);
                if let Some(sl) = &l.slant {
                    let q = sl.part(sl.flatten(ch.bbox)).corners();
                    let mut fill = |c| {
                        p.fill_color(c);
                        quad(p, q);
                        p.fill();
                    };
                    match ch.way {
                        Way::Keep => fill(rgba(0x10, 0xb9, 0x81, 0.22)),
                        Way::Skip => fill(rgba(0x80, 0x80, 0x80, 0.45)),
                        Way::Hand => {}
                    }
                    if chosen.contains(&(i, j)) {
                        fill(rgba(0x2f, 0x6f, 0xed, 0.28));
                    }
                    if ch.way == Way::Hand && ch.conf < 0.6 && !ch.text.trim().is_empty() {
                        p.stroke_color(rgba(0xe5, 0x48, 0x4d, 0.95));
                        p.width(2.0);
                        p.begin();
                        p.move_to(r[0] + q[3][0] * s, r[1] + q[3][1] * s);
                        p.line_to(r[0] + q[2][0] * s, r[1] + q[2][1] * s);
                        p.stroke();
                    }
                    continue;
                }
                match ch.way {
                    Way::Keep => {
                        p.fill_color(rgba(0x10, 0xb9, 0x81, 0.22));
                        p.fill_rect(x, y, bw, bh);
                    }
                    Way::Skip => {
                        p.fill_color(rgba(0x80, 0x80, 0x80, 0.45));
                        p.fill_rect(x, y, bw, bh);
                    }
                    Way::Hand => {}
                }
                // 没把握的字下面画红线（手写笔记最常见）
                if ch.way == Way::Hand && ch.conf < 0.6 && !ch.text.trim().is_empty() {
                    p.stroke_color(rgba(0xe5, 0x48, 0x4d, 0.95));
                    p.width(2.0);
                    p.begin();
                    p.move_to(x + 1.0, y + bh + 1.5);
                    p.line_to(x + bw - 1.0, y + bh + 1.5);
                    p.stroke();
                }
                if chosen.contains(&(i, j)) {
                    p.fill_color(rgba(0x2f, 0x6f, 0xed, 0.28));
                    p.fill_rect(x, y, bw, bh);
                }
            }
            let (x, y, bw, bh) = at(l.bbox);
            let col = if l.formula.is_some() {
                rgba(0x8b, 0x5c, 0xf6, 1.0)
            } else if l.conf() >= 0.8 {
                rgba(0x1f, 0xa8, 0x5a, 1.0)
            } else if l.conf() >= 0.5 {
                rgba(0xf0, 0x8a, 0x24, 1.0)
            } else {
                rgba(0xe5, 0x48, 0x4d, 1.0)
            };
            p.stroke_color(if pick.is_some_and(|q| q.0 == i) { rgba(0x2f, 0x6f, 0xed, 1.0) } else { col });
            p.width(if pick.is_some_and(|q| q.0 == i) { 2.0 } else { 1.1 });
            if let Some(sl) = &l.slant {
                quad(p, sl.corners());
                p.stroke();
                continue;
            }
            // 没对上位置的行：下面没有它的字，把认出来的写上去给人看
            if l.adrift {
                p.dash(4.0, 3.0);
                p.fill_color(rgba(0xe5, 0x48, 0x4d, 1.0));
                p.font((bh * 0.7).clamp(9.0, 30.0), 400);
                p.text(&l.text(), x + 2.0, y + bh * 0.78);
            }
            p.stroke_rect(x, y, bw, bh);
            p.dash(0.0, 0.0);
        }
        if let Some(b) = self.drag.get() {
            let (x, y, bw, bh) = at(b);
            p.stroke_color(rgba(0x2f, 0x6f, 0xed, 1.0));
            p.dash(4.0, 3.0);
            p.width(1.5);
            p.stroke_rect(x, y, bw, bh);
            p.dash(0.0, 0.0);
        }
    }

    /// 纸和手写效果。
    fn paint_right(&self, p: &mut Painter, c: &board::Colors) {
        let (q, k) = self.right();
        p.paper(q[0], q[1], q[2], q[3], c.paper, c.line);
        p.save();
        p.round_caps();
        p.stroke_color(c.ink);
        p.width(1.0);
        p.stroke_world(&self.shown.borrow(), q[0], q[1], k);
        p.restore();
    }

    /// 重新排一遍、出预览（后台算，过时的结果丢掉）。
    fn update(self: &Rc<Self>) {
        self.paint();
        if !self.ready.get() {
            return;
        }
        // 上一次还没算完：先记着，算完再照最新的算一次（连着点、连着打字时不会同时开很多份）
        if self.working.get() {
            self.again.set(true);
            return;
        }
        self.working.set(true);
        let seq = self.seq.get() + 1;
        self.seq.set(seq);
        let lines = self.lines.borrow().clone();
        let f = self.frame.clone();
        let (wmm, lay, o, body) = (self.width_mm.get(), self.layout.get(), self.opts.get(), self.body.get());
        let hand = self.hand.borrow().clone();
        let me = self.clone();
        spawn(async move {
            let r = free(move |s| {
                let c = rw::compose(s, &lines, &hand, &f.rgba, f.w, f.h, wmm, lay, &o, body);
                let pv = rw::preview(s, &c.pieces, &hand, c.flow)?;
                let pages = if c.flow { rw::page_count(s, &c.pieces, &hand, true) } else { 1 };
                Ok((pv, c.room, rw::page(s), c.pieces.len(), pages, c.kept, c.bad))
            })
            .await;
            me.working.set(false);
            if me.again.take() {
                if dlg::is_open(&*me) {
                    me.update();
                }
                return;
            }
            if me.seq.get() != seq {
                return;
            }
            match r {
                Ok((pv, room, page, n, pages, kept, bad)) => {
                    *me.shown.borrow_mut() = polys_to_cmds(&pv);
                    me.page.set(page);
                    *me.warn.borrow_mut() = if lay == Layout::Auto && room < 25.0 {
                        format!("已有内容下面只剩 {:.0} 毫米，放不下的会从下一页（新的空白画布）开始排", room.max(0.0))
                    } else if pages > 1 {
                        format!("一页放不下，一共排成 {pages} 页：右边是第 1 页，插入后写完这页点右下角「放下一页」")
                    } else if n == 0 {
                        "没有要写的内容：字都设成了「不写」？".into()
                    } else if !kept.is_empty() {
                        let mut seen: Vec<char> = Vec::new();
                        kept.chars().for_each(|c| if !seen.contains(&c) { seen.push(c) });
                        format!("选的字体里没有「{}」，这几处照原图的样子描", seen.iter().collect::<String>())
                    } else {
                        String::new()
                    };
                    if !bad.is_empty() {
                        let mut w = me.warn.borrow_mut();
                        if !w.is_empty() {
                            w.push('。');
                        }
                        *w += &format!("有 {} 条公式排不出来，先照原图描：{}", bad.len(), bad.join("　"));
                    }
                    *me.kept.borrow_mut() = kept;
                }
                Err(e) => *me.warn.borrow_mut() = e,
            }
            if !dlg::is_open(&*me) {
                return;
            }
            if crate::dlg::paint_ok(&*me) {
                me.paint();
            }
            app().touch();
        });
    }

    /// `edits`：开始识别时改过几次。识别的那几秒里又改过的话，改的那份留在撤销里，不直接扔掉。
    fn set_doc(self: &Rc<Self>, d: &OcrDoc, edits: u64) {
        let mine = self.lines.replace(rw::from_doc(d));
        *self.orig.borrow_mut() = self.lines.borrow().clone();
        let kept = self.edits.get() != edits;
        *self.past.borrow_mut() = if kept { vec![mine] } else { Vec::new() };
        self.pick.set(None);
        self.many.borrow_mut().clear();
        self.ready.set(true);
        let low = self.lines.borrow().iter().flat_map(|l| &l.chars).filter(|c| c.way == Way::Hand && c.conf < 0.6).count();
        let mut st = format!("认出 {} 行，{:.1} 秒", d.lines.len(), d.millis as f64 / 1000.0);
        if let Some(u) = d.usage {
            st += &format!("，约 ¥{:.4}", u.yuan);
        }
        let c = crate::ocr::cautions(d);
        if !c.is_empty() {
            st += &format!("。{c}");
        }
        if d.engine == "cloud" {
            st += &format!("。云端不给每个字的把握{}，写之前请自己对一遍", if low > 0 { format!("，红线只标出位置没对准的 {low} 个字") } else { String::new() });
        } else if low > 0 {
            st += &format!("。下面画红线的 {low} 个字没把握，点一下核对");
        }
        if kept {
            st += "。识别的时候你改过内容，要回到那一份点「撤销」";
        }
        *self.status.borrow_mut() = st;
        self.update();
    }

    async fn recognize(self: Rc<Self>) {
        // 从点下去就占住：问话、等同意的时候再点一次也不会认两遍、花两次钱
        let Some(_once) = dlg::submitting(&*self) else { return };
        if !self.past.borrow().is_empty()
            && !dlg::confirm_with("重新识别", "你改过的字、框和处理方式会全部作废，换成新认出来的。要重新识别吗？", "重新识别", "取消", true).await
        {
            return;
        }
        if self.eng.get() == 1 && self.kind == Kind::Notes {
            // 点 × 或按 Esc 是「先不认」，不能当成「改用云端」把图发出去
            match dlg::choose(
                "本地识别认手写字不太准",
                "本地模型对连笔、斜写的手写字认得不太准，错字会多一些。云端模型认手写笔记准得多。\n\n还用本地识别吗？",
                "还用本地",
                "改用云端",
                false,
            )
            .await
            {
                Some(true) => {}
                Some(false) => self.eng.set(0),
                None => return,
            }
        }
        self.run().await;
    }

    /// 按现在选的方式认一遍。
    async fn run(self: &Rc<Self>) {
        let cloud = self.eng.get() == 0;
        if cloud && cloud_ok().await.is_none() {
            return;
        }
        if !dlg::is_open(&**self) {
            return;
        }
        self.busy.set(true);
        let edits = self.edits.get();
        let stop: Arc<AtomicBool> = Arc::default();
        *self.stop.borrow_mut() = stop.clone();
        *self.status.borrow_mut() = "正在识别…".into();
        app().touch();
        let f = self.frame.clone();
        let e = if cloud { Engine::Cloud } else { Engine::Local };
        let r = free(move |s| oc::recognize(s, &f.rgba, f.w, f.h, Some(e), &|| stop.load(Ordering::Relaxed))).await;
        self.busy.set(false);
        // 认的时候窗口关了：别再填结果、别再弹框问
        if !dlg::is_open(&**self) {
            return;
        }
        match r {
            Ok(d) => self.set_doc(&d, edits),
            Err(e) if e == oc::HALTED => *self.status.borrow_mut() = e,
            Err(e) if e == NO_KEY => {
                self.status.borrow_mut().clear();
                no_key().await;
            }
            Err(e) if e == LOCAL_MISSING => {
                *self.status.borrow_mut() = e;
                if dlg::confirm_with("本地模型还没下载", LOCAL_MISSING, "改用云端", "取消", false).await {
                    self.eng.set(0);
                    return Box::pin(self.run()).await;
                }
            }
            Err(e) => *self.status.borrow_mut() = format!("识别没成功：{e}"),
        }
        app().touch();
    }

    /// 把原图上这一块剪下来认字。认不出、没认成返回空。
    async fn read_box(self: &Rc<Self>, b: [f32; 4]) -> Option<String> {
        // 选了本地就在本机认这一块，选了云端才发图
        let eng = if self.eng.get() == 0 { Engine::Cloud } else { Engine::Local };
        if eng == Engine::Cloud {
            cloud_ok().await?;
        }
        let f = self.frame.clone();
        let r = [b[0].max(0.0) as u32, b[1].max(0.0) as u32, (b[2] as u32).min(f.w), (b[3] as u32).min(f.h)];
        let stop: Arc<AtomicBool> = Arc::default();
        *self.stop.borrow_mut() = stop.clone();
        *self.status.borrow_mut() = "正在认这块里的字…".into();
        self.busy.set(true);
        app().touch();
        let t = free(move |s| {
            let c = bh_desk::grab::crop(&f, r);
            oc::recognize(s, &c.rgba, c.w, c.h, Some(eng), &|| stop.load(Ordering::Relaxed)).map(|d| d.text().replace('\n', ""))
        })
        .await;
        self.busy.set(false);
        if !dlg::is_open(&**self) {
            return None;
        }
        self.status.borrow_mut().clear();
        app().touch();
        match t {
            Ok(t) if !t.trim().is_empty() => return Some(t.trim().to_string()),
            Ok(_) => app().toast("这块里没认出字，保留原形"),
            Err(e) if e == oc::HALTED => {}
            Err(e) if e == NO_KEY => no_key().await,
            Err(e) => app().toast(&format!("这块没认出来，先整块保留原形：{e}")),
        }
        None
    }

    /// 点「识别这块」：认选中那一行的框。
    async fn rec_picked(self: Rc<Self>) {
        let Some(b) = self.pick.get().and_then(|(i, _)| self.lines.borrow().get(i).map(|l| l.bbox)) else { return };
        let Some(t) = self.read_box(b).await else { return };
        // 认的时候可能在别的行打了字：先用上，再按框找回那一行。打在这一行里的由认出来的字换掉
        let here = |me: &Self| me.pick.get().and_then(|(i, _)| me.lines.borrow().get(i).map(|l| l.bbox)) == Some(b);
        if !here(&self) {
            self.commit();
        }
        let Some(i) = self.lines.borrow().iter().position(|l| l.bbox == b) else { return };
        self.pick.set(Some((i, 0)));
        self.with_line(|ls, i| rw::retext(&mut ls[i], &t));
    }

    /// 新加的框：在本机认就马上认一遍；用云端的先整块保留原形，点「识别这块」才上传。
    async fn add_box(self: Rc<Self>, b: [f32; 4]) {
        let mut line = RLine { chars: vec![rw::RChar { bbox: b, conf: 1.0, way: Way::Keep, ..Default::default() }], bbox: b, ..Default::default() };
        if self.auto_rec.get() && self.eng.get() != 0 {
            if let Some(t) = self.read_box(b).await {
                rw::retext(&mut line, &t);
            }
            if !dlg::is_open(&*self) {
                return;
            }
        }
        self.commit();
        self.remember();
        let mut lines = self.lines.borrow_mut();
        let at = lines.iter().position(|l| l.bbox[1] > b[1]).unwrap_or(lines.len());
        lines.insert(at, line);
        drop(lines);
        self.ready.set(true);
        self.pick.set(Some((at, 0)));
        self.many.borrow_mut().clear();
        self.sync_fields();
        self.update();
    }

    /// 数字框里显示什么：正在打的照原文，别的显示现在用的值。
    fn shown_num(&self, id: &str, v: f64) -> String {
        let t = self.typed.borrow();
        if t.0 == id { t.1.clone() } else { show(v) }
    }

    /// 「改字」「改这行」框里打了、还没点按钮的：换字、插入之前先用上，不然就悄悄丢了。
    /// 两个框同时只会有一个没用上（打其中一个之前，另一个已经用上了）。
    fn commit(self: &Rc<Self>) {
        let Some((i, j)) = self.pick.get() else { return };
        let now = self.lines.borrow().get(i).map(|l| (l.chars.get(j).map(|c| c.text.clone()), l.text()));
        let Some((c, l)) = now else { return };
        if c.is_some_and(|c| c.trim() != self.ctext.borrow().trim()) {
            self.apply_char();
        } else if l.trim() != self.ltext.borrow().trim() {
            self.apply_line();
        }
    }

    fn apply_char(self: &Rc<Self>) {
        let Some((_, j)) = self.pick.get() else { return };
        let t = self.ctext.borrow().trim().to_string();
        self.with_line(|ls, i| {
            let mut cs: Vec<String> = ls[i].chars.iter().map(|c| c.text.clone()).collect();
            if j < cs.len() {
                cs[j] = t.clone();
                let s: String = cs.concat();
                if t.chars().count() == 1 {
                    ls[i].chars[j].edited |= ls[i].chars[j].text != t;
                    ls[i].chars[j].text = t;
                    ls[i].chars[j].conf = 1.0;
                    if ls[i].chars[j].way == Way::Keep {
                        ls[i].chars[j].way = Way::Hand;
                    }
                } else {
                    rw::retext(&mut ls[i], &s);
                }
            }
        });
    }

    fn apply_line(self: &Rc<Self>) {
        let t = self.ltext.borrow().trim().to_string();
        self.with_line(|ls, i| rw::retext(&mut ls[i], &t));
    }

    fn sync_fields(&self) {
        let lines = self.lines.borrow();
        let (c, l) = match self.pick.get() {
            Some((i, j)) => (
                lines.get(i).and_then(|l| l.chars.get(j)).map(|c| c.text.clone()).unwrap_or_default(),
                lines.get(i).map(|l| l.text()).unwrap_or_default(),
            ),
            None => (String::new(), String::new()),
        };
        *self.ctext.borrow_mut() = c;
        *self.ltext.borrow_mut() = l;
    }

    fn remember(&self) {
        self.edits.set(self.edits.get() + 1);
        let mut p = self.past.borrow_mut();
        p.push(self.lines.borrow().clone());
        if p.len() > 50 {
            p.remove(0);
        }
    }

    fn with_line(self: &Rc<Self>, f: impl FnOnce(&mut Vec<RLine>, usize)) {
        let Some((i, _)) = self.pick.get() else { return };
        self.remember();
        {
            let mut lines = self.lines.borrow_mut();
            if i >= lines.len() {
                return;
            }
            f(&mut lines, i);
            if let Some((i, j)) = self.pick.get() {
                let ok = lines.get(i).is_some_and(|l| j < l.chars.len().max(1));
                if !ok {
                    self.pick.set(None);
                }
            }
        }
        self.many.borrow_mut().clear();
        self.sync_fields();
        self.update();
    }

    /// 选中的字（可能框选了好几行）都改成这种处理方式。
    fn set_way(self: &Rc<Self>, w: Way) {
        // 框里打了还没用上的先用上（打的是不是新字，按现在的行判断）
        self.commit();
        let on = self.chosen();
        if on.is_empty() {
            return;
        }
        self.remember();
        {
            let mut lines = self.lines.borrow_mut();
            for (i, j) in on {
                let Some(l) = lines.get_mut(i) else { continue };
                if l.formula.is_some() {
                    if w != Way::Hand {
                        as_block(l, w);
                    }
                } else if let Some(c) = l.chars.get_mut(j) {
                    // 没有字的框写不了，空格不用写
                    if w != Way::Hand || !c.text.trim().is_empty() {
                        c.way = w;
                    }
                }
            }
        }
        // 公式行改成描线条、不写以后没有字了：框里还留着旧公式的话，会被当成新打的又写回去
        self.sync_fields();
        self.update();
    }

    fn set_opts(self: &Rc<Self>, f: impl FnOnce(&mut Opts)) {
        let mut o = self.opts.get();
        f(&mut o);
        self.opts.set(o);
        self.update();
    }

    async fn insert(self: Rc<Self>) {
        if !self.ready.get() {
            return app().toast("先识别出文字再插入");
        }
        let Some(_once) = dlg::submitting(&*self) else { return };
        self.commit();
        let lines = self.lines.borrow().clone();
        let f = self.frame.clone();
        let (wmm, lay, o, body) = (self.width_mm.get(), self.layout.get(), self.opts.get(), self.body.get());
        if lay == Layout::Auto {
            let room = call(|s| Ok(rw::page(s)[1] - rw::PAGE_BOTTOM - (rw::content_bottom(s) + 6.0))).await.unwrap_or(100.0);
            if room < 25.0
                && !dlg::confirm_with("这页快写满了", &format!("已有内容下面只剩 {:.0} 毫米，放不下的部分会排到下一页：插入后写完这页，点右下角「放下一页」换新的空白画布接着放。", room.max(0.0)), "接着排", "取消", false).await
            {
                return;
            }
        }
        let hand = self.hand.borrow().clone();
        let fonts = hand.fonts.clone();
        // 照原图描的字不算缺字
        let kept = self.kept.borrow().clone();
        let text = if lay == Layout::Auto { self.all_text() } else { self.all_text().replace(|c| kept.contains(c), "") };
        let name = self.kind.title().to_string();
        let ok = excel(move |s| {
            let c = rw::compose(s, &lines, &hand, &f.rgba, f.w, f.h, wmm, lay, &o, body);
            rw::insert(s, &c.pieces, &hand, &name, c.flow)
        })
        .await;
        if ok {
            dlg::close(&self);
            let more = sync_more().await;
            if more > 0 {
                app().toast(&format!("已插入第 1 页，还有 {more} 页：写完这页点右下角「放下一页」"));
            } else {
                app().toast("已插入并成组，右键「取消成组」可以分开改");
            }
            dlg::warn_missing(fonts, text).await;
        }
    }

    fn all_text(&self) -> String {
        self.lines.borrow().iter().map(|l| l.text()).collect::<Vec<_>>().join("\n")
    }
}

/// 整行、整张一起改写法时每个框实际用哪种：没有字的框换不了手写，只能描；空格不写。
fn way_for(text: &str, w: Way) -> Way {
    match (text.is_empty(), text.trim().is_empty()) {
        (true, _) if w == Way::Hand => Way::Keep,
        (false, true) => Way::Skip,
        _ => w,
    }
}

/// 右下角「放下一页」按钮跟着剩下的页数走。返回还剩几页。
async fn sync_more() -> usize {
    let n = call(|s| Ok(rw::more_pages(s))).await.unwrap_or(0);
    slint::ComponentHandle::global::<crate::D>(&app().ui).set_next_page(if n > 0 { slint::format!("放下一页（还剩 {n} 页）") } else { Default::default() });
    n
}

/// 放下一页：换一张空白画布放上排版剩下的下一页。
pub fn next_page() {
    spawn(async {
        let ok = excel(rw::next_page).await;
        let left = sync_more().await;
        if ok {
            app().on_stage(|s| s.fit_to_view(true));
            app().toast(&if left > 0 { format!("已换新的一页，还剩 {left} 页（Ctrl+Z 回到上一页）") } else { "已放上最后一页（Ctrl+Z 回到上一页）".to_string() });
        }
    });
}

/// 不要排版剩下的页了。
pub fn drop_more() {
    spawn(async {
        let _ = call(|s| {
            rw::drop_more(s);
            Ok(())
        })
        .await;
        sync_more().await;
        app().toast("剩下的页不排了");
    });
}

impl Dialog for Rw {
    fn dirty(&self) -> bool {
        let typing = self.pick.get().is_some_and(|(i, j)| {
            let ls = self.lines.borrow();
            ls.get(i).is_some_and(|l| l.text().trim() != self.ltext.borrow().trim() || l.chars.get(j).is_some_and(|c| c.text.trim() != self.ctext.borrow().trim()))
        });
        typing || !self.past.borrow().is_empty()
    }
    fn repaint(self: Rc<Self>) {
        self.paint();
    }
    fn view(&self) -> View {
        let busy = self.busy.get();
        let lay = self.layout.get();
        let o = self.opts.get();
        let mut top = vec![
            seg("eng", "", &["云端识别", "本地识别"], self.eng.get()).w(190.0).off(busy),
            if busy { btn("stop", "停止").tip("正在识别，点一下就停") } else { btn("run", if self.ready.get() { "重新识别" } else { "识别" }).st(1) },
            C { s: 0.0, ..gap() },
            seg("layout", "", &["原位重写", "自动排版"], (lay == Layout::Auto) as usize).w(190.0).tip("原位重写：在原来的位置、按原来的大小写；自动排版：标题、正文、题目、图从已有内容下面接着排"),
            chk("graphics", "图形也描出来", o.graphics).tip("不是字的墨迹（插图、电路图、表格线）描成线稿一起写"),
            C { s: 1.0, ..gap() },
            btn("set", "识别设置").xs(),
        ];
        if self.kind == Kind::Layout {
            top.retain(|c| c.id != "graphics");
            top.insert(5, chk("graphics", "带上图", o.graphics));
        }
        let mut rows = vec![row(top)];
        rows.push(row(vec![board(396.0, false)]).pad(-1.0));
        let st = self.status.borrow().clone();
        rows.push(row(vec![
            C {
                s: 1.0,
                ..para(if st.is_empty() { format!("{}：{} × {} 像素。点「识别」开始；左边点字可以改，拖一片可以一起选。", self.name, self.frame.w, self.frame.h) } else { st }, 0)
            },
            seg("show", "", &SHOWS, self.show.get()).w(230.0).tip("单独看时滚轮缩放、中键拖动；在对照里双击或滚轮也能放大那一边"),
        ]));
        let warn = self.warn.borrow().clone();
        if !warn.is_empty() {
            rows.push(row(vec![C { style: 3, ..note(warn) }]));
        }
        // 选中字的工具
        let pick = self.pick.get();
        let lines = self.lines.borrow();
        let cur = pick.and_then(|(i, j)| lines.get(i).and_then(|l| l.chars.get(j).map(|c| (l, c))));
        let many = self.many.borrow().len();
        let none = cur.is_none() || many > 1;
        let formula = pick.and_then(|(i, _)| lines.get(i)).is_some_and(|l| l.formula.is_some());
        rows.push(rowg(
            6.0,
            vec![
                para(
                    match cur {
                        _ if many > 1 => format!("选中 {many} 个字"),
                        Some((_, c)) if !c.text.is_empty() => format!("选中「{}」（把握 {:.0}%）", c.text, c.conf * 100.0),
                        Some(_) => "选中一个框".into(),
                        None if formula => "选中公式行".into(),
                        None => "点左边的字".into(),
                    },
                    0,
                )
                .w(150.0),
                seg("way", "", &WAYS, if many > 1 { 3 } else { cur.map_or(0, |(_, c)| way_ix(c.way)) }).w(240.0).off(none && many < 2),
                txt("ctext", "", self.ctext.borrow().clone()).live().w(70.0).off(none).tip("改成这个字（可以打几个字）"),
                btn("capply", "改字").sm().off(none),
                drop_btn("sym", "符号…", &SYMBOLS).off(none).tip("把选中的字换成符号"),
                C { s: 0.0, ..gap() },
                txt("ltext", "", self.ltext.borrow().clone()).live().grow(1.0).off(pick.is_none()).tip("整行文字（公式用 $…$ 包起来）"),
                btn("lapply", "改这行").sm().off(pick.is_none()),
            ],
        ));
        rows.push(rowg(
            6.0,
            vec![
                btn("add", if self.adding.get() { "在左边拖出新框…" } else { "新增框" }).sm().off(busy).st(self.adding.get() as i32).tip("在原图上拖一个框：漏认的字、要保留的图"),
                if self.eng.get() == 0 {
                    btn("boxrec", "识别这块").sm().off(busy || pick.is_none()).tip("把选中这一行的框剪下来，用云端认字（只在点这里时上传这一小块）")
                } else {
                    chk("autorec", "新框自动识别", self.auto_rec.get()).tip("新框剪下来在本机认字；不勾就整块保留原形")
                },
                btn("del", "删除框").sm().off(pick.is_none()).tip("删掉选中的这一行（不写，也不描）"),
                btn("merge", "合并下一行").sm().off(pick.is_none()),
                btn("restore", "还原这行").sm().off(pick.is_none()).tip("这一行回到刚识别出来的样子：改过的字、处理方式、合并都还原"),
                seg("lway", "整行", &WAYS, 3).w(260.0).off(pick.is_none()),
                C { s: 1.0, ..gap() },
                btn("undo", "撤销").sm().ico("undo", 13.0).off(self.past.borrow().is_empty()),
            ],
        ));
        let mut tune = vec![
            nums("space", "字距 ± (mm)", show(o.space_adj as f64)).step(0.2).live().w(100.0).tip("0 是自动：按原图上字的疏密算；正数拉开，负数收紧"),
            nums("size", "字号 (%)", self.shown_num("size", (o.size_k * 100.0).round() as f64)).step(5.0).lim(30.0, 300.0, 5.0).live().w(90.0),
        ];
        if lay == Layout::Auto {
            tune.push(nums("body", "正文字号 (mm)", self.shown_num("body", self.body.get() as f64)).step(0.5).lim(2.0, 20.0, 0.5).live().w(110.0));
        } else {
            // 原位重写的成品宽：拉正过的纸是真实宽度，别的图默认铺满纸面
            let auto = rw::fit(self.frame.w, self.frame.h, None, self.page.get()).k * self.frame.w as f32;
            let w = self.width_mm.get().unwrap_or(auto);
            tune.push(nums("wmm", "成品宽 (mm)", self.shown_num("wmm", (w * 10.0).round() as f64 / 10.0)).step(1.0).lim(10.0, 2000.0, 1.0).live().w(110.0).tip("整张图写出来多宽；高度按比例"));
        }
        let fonts = self.hand.borrow().fonts.clone();
        let label = if fonts.len() > 1 { format!("字体（{}）…", fonts.len()) } else { "字体…".into() };
        tune.push(btn("fonts", label.as_str()).sm().tip(if fonts.is_empty() { "写字用哪些手写字体".to_string() } else { fonts.join("、") }));
        tune.push(C { s: 1.0, ..gap() });
        tune.extend([
            btn("nextlow", "下一个没把握的").sm().off(!self.ready.get()).tip("挨个跳到画红线的字核对"),
            btn("allhand", "全部换手写").sm().off(!self.ready.get()),
            btn("allkeep", "全部描成线条").sm().off(!self.ready.get()).tip("所有字都按原样描下来（不换字）"),
        ]);
        rows.push(rowg(10.0, tune));
        drop(lines);
        View {
            title: self.kind.title().into(),
            wide: true,
            protect: true,
            cards: vec![plain(rows)],
            foot: vec![
                btn("again", "换一张图"),
                btn("copy", "复制文字").off(!self.ready.get()),
                btn("cancel", "取消"),
                btn("ok", "插入画布").st(1).off(!self.ready.get() || busy).tip("插入后自成一组，右键可以取消成组"),
            ],
            ..Default::default()
        }
    }

    fn act(self: Rc<Self>, id: &str, v: &str) {
        let raw = id.strip_prefix("in.").unwrap_or(id);
        *self.typed.borrow_mut() = if ["size", "body", "wmm"].contains(&raw) { (raw.into(), v.into()) } else { Default::default() };
        // 这些会换掉选中的字，或者要用到现在的文字
        if ["nextlow", "lway", "sym", "merge", "allhand", "allkeep", "copy"].contains(&id) {
            self.commit();
        }
        match id {
            "eng" => self.eng.set(int_or(v, 0).clamp(0, 1) as usize),
            "run" => spawn(self.clone().recognize()),
            "stop" => {
                self.stop.borrow().store(true, Ordering::Relaxed);
                *self.status.borrow_mut() = "正在停…".into();
            }
            "show" => {
                self.set_show(int_or(v, 0).clamp(0, 2) as usize);
                self.paint();
            }
            "set" => open_settings(),
            "layout" => {
                self.layout.set(if v == "1" { Layout::Auto } else { Layout::InPlace });
                self.update();
            }
            "graphics" => self.set_opts(|o| o.graphics = v == "1"),
            "space" | "in.space" => self.set_opts(|o| o.space_adj = num_or(v, 0.0).clamp(-20.0, 20.0) as f32),
            "size" | "in.size" => self.set_opts(|o| o.size_k = (num_or(v, 100.0) / 100.0).clamp(0.3, 3.0) as f32),
            "wmm" | "in.wmm" => {
                // 清空了就用默认宽
                self.width_mm.set(crate::js::parse_f(v).map(|v| v.clamp(10.0, 2000.0) as f32));
                self.update();
            }
            "fonts" => {
                let h = self.hand.borrow().clone();
                let c = h.chances.iter().map(|&c| c as i64).collect();
                crate::fontcat::open(h.fonts, c, false, move |f, c| {
                    *self.hand.borrow_mut() = Hand { fonts: f, chances: c.into_iter().map(|c| c as i32).collect() };
                    self.update();
                    app().touch();
                });
            }
            "body" | "in.body" => {
                self.body.set(num_or(v, 6.0).clamp(2.0, 20.0) as f32);
                self.update();
            }
            "way" => {
                self.set_way(ix_way(int_or(v, 0)));
            }
            "lway" => {
                let w = ix_way(int_or(v, 0));
                self.with_line(|ls, i| {
                    if ls[i].formula.is_some() && w != Way::Hand {
                        as_block(&mut ls[i], w);
                    }
                    ls[i].chars.iter_mut().for_each(|c| c.way = way_for(&c.text, w));
                });
            }
            // 打完字按回车就是改
            "enter" => match v {
                "ctext" => self.act("capply", ""),
                "ltext" => self.act("lapply", ""),
                _ => {}
            },
            "ctext" | "ltext" => {
                // 另一个框里打了没用上的先用上，它们改的是同一行
                let (a, b) = if id == "ctext" { (&self.ctext, &self.ltext) } else { (&self.ltext, &self.ctext) };
                let other = b.borrow().clone();
                self.sync_fields();
                if other.trim() != b.borrow().trim() {
                    *b.borrow_mut() = other;
                    self.commit();
                }
                *a.borrow_mut() = v.to_string();
            }
            "capply" => {
                self.apply_char();
            }
            "sym" => {
                let Some((_, j)) = self.pick.get() else { return };
                let Some(s) = SYMBOLS.get(int_or(v, -1).max(0) as usize) else { return };
                self.with_line(|ls, i| {
                    if let Some(c) = ls[i].chars.get_mut(j) {
                        c.edited |= c.text != *s;
                        c.text = s.to_string();
                        c.conf = 1.0;
                        c.way = Way::Hand;
                    }
                });
            }
            "restore" => {
                let orig = self.orig.borrow().clone();
                self.with_line(|ls, i| {
                    rw::restore(ls, i, &orig);
                });
            }
            "lapply" => self.apply_line(),
            "add" => {
                self.adding.set(!self.adding.get());
                app().touch();
            }
            "autorec" => self.auto_rec.set(v == "1"),
            "boxrec" => spawn(self.clone().rec_picked()),
            "del" => {
                self.with_line(|ls, i| {
                    ls.remove(i);
                });
                self.pick.set(None);
                self.sync_fields();
            }
            "merge" => self.with_line(|ls, i| {
                rw::merge_next(ls, i);
            }),
            "nextlow" => {
                let lines = self.lines.borrow();
                let all: Vec<(usize, usize)> = lines.iter().enumerate().flat_map(|(i, l)| l.chars.iter().enumerate().filter(|(_, c)| c.way == Way::Hand && c.conf < 0.6 && !c.text.trim().is_empty()).map(move |(j, _)| (i, j))).collect();
                drop(lines);
                if all.is_empty() {
                    return app().toast("没有没把握的字了");
                }
                let next = self.pick.get().and_then(|p| all.iter().position(|q| *q > p)).unwrap_or(0);
                self.pick.set(Some(all[next]));
                self.many.borrow_mut().clear();
                self.look_at(all[next]);
                self.sync_fields();
                self.paint();
            }
            "undo" => {
                let Some(l) = self.past.borrow_mut().pop() else { return };
                *self.lines.borrow_mut() = l;
                self.pick.set(None);
                self.many.borrow_mut().clear();
                self.sync_fields();
                self.update();
            }
            "allhand" | "allkeep" => {
                self.remember();
                let w = if id == "allhand" { Way::Hand } else { Way::Keep };
                for l in self.lines.borrow_mut().iter_mut() {
                    if w == Way::Keep && l.formula.is_some() {
                        as_block(l, w);
                    }
                    for c in &mut l.chars {
                        c.way = way_for(&c.text, w);
                    }
                }
                self.sync_fields();
                self.update();
            }
            "copy" => {
                if clip_set(&self.all_text()) {
                    app().toast("文字已复制");
                }
            }
            "again" => {
                let kind = self.kind;
                spawn(async move {
                    if dlg::quit(self).await {
                        open_new(kind);
                    }
                });
            }
            "cancel" => spawn(async move {
                dlg::quit(self).await;
            }),
            "ok" => spawn(self.clone().insert()),
            _ => {}
        }
    }

    fn blur(self: Rc<Self>) {
        self.grip.set(None);
        if self.drag.take().is_some() {
            self.paint();
        }
    }

    fn canvas(self: Rc<Self>, e: CvEv) {
        let (r, s) = self.left();
        let img = |x: f32, y: f32| [((x - r[0]) / s).clamp(0.0, self.frame.w as f32), ((y - r[1]) / s).clamp(0.0, self.frame.h as f32)];
        let inside = |x: f32, y: f32| x >= r[0] && x <= r[0] + r[2] && y >= r[1] && y <= r[1] + r[3];
        let show = self.show.get();
        let half = self.view.get().0 / 2.0;
        // 对照时鼠标在哪一边
        let on_right = show == 2 || show == 0 && x_of(&e).is_some_and(|x| x > half);
        match e {
            CvEv::Size(w, h) => {
                self.view.set((w, h));
                board::eat_wheel(true);
                self.paint();
            }
            CvEv::Double(..) if self.adding.get() => {}
            CvEv::Double(..) => {
                self.set_show(match show {
                    0 if on_right => 2,
                    0 => 1,
                    _ => 0,
                });
                self.paint();
                app().touch();
            }
            CvEv::Wheel { x, y, dy } => {
                if show == 0 {
                    // 对照里往上滚：放大鼠标在的那一边，鼠标下的那一点还在原地
                    if dy >= 0.0 {
                        return;
                    }
                    let (r0, s0) = if on_right { self.right() } else { self.left() };
                    let q = ((x - r0[0]) / s0, (y - r0[1]) / s0);
                    self.set_show(if on_right { 2 } else { 1 });
                    let (r1, s1) = if on_right { self.right() } else { self.left() };
                    self.pan.set((x - (r1[0] + q.0 * s1), y - (r1[1] + q.1 * s1)));
                    self.paint();
                    app().touch();
                    return;
                }
                let (r0, s0) = if on_right { self.right() } else { self.left() };
                let q = ((x - r0[0]) / s0, (y - r0[1]) / s0);
                self.zoom.set((self.zoom.get() * (-dy * 0.0018).exp()).clamp(0.5, 12.0));
                let (r1, s1) = if on_right { self.right() } else { self.left() };
                let (px, py) = self.pan.get();
                self.pan.set((px + x - (r1[0] + q.0 * s1), py + y - (r1[1] + q.1 * s1)));
                self.paint();
            }
            CvEv::Middle(x, y) if show != 0 => self.grip.set(Some((x, y))),
            CvEv::Move(x, y) if self.grip.get().is_some() => {
                if let Some((gx, gy)) = self.grip.replace(Some((x, y))) {
                    let (px, py) = self.pan.get();
                    self.pan.set((px + x - gx, py + y - gy));
                    self.paint();
                }
            }
            CvEv::Release if self.grip.get().is_some() => self.grip.set(None),
            CvEv::Press { .. } if on_right => {}
            CvEv::Press { x, y, .. } if inside(x, y) => {
                let p = img(x, y);
                self.drag.set(Some([p[0], p[1], p[0], p[1]]));
            }
            CvEv::Move(x, y) => {
                if let Some(b) = self.drag.get() {
                    let p = img(x, y);
                    self.drag.set(Some([b[0], b[1], p[0], p[1]]));
                    self.paint();
                }
            }
            CvEv::Release => {
                if let Some(b) = self.drag.take() {
                    let at = [b[0], b[1]];
                    let b = [b[0].min(b[2]), b[1].min(b[3]), b[0].max(b[2]), b[1].max(b[3])];
                    if !self.adding.get() {
                        // 没拖开是点一个字，拖开了是框选一片
                        if (b[2] - b[0]).max(b[3] - b[1]) * s < 5.0 {
                            self.pick_at(at);
                        } else {
                            self.pick_box(b);
                        }
                        return;
                    }
                    self.adding.set(false);
                    if b[2] - b[0] > 4.0 && b[3] - b[1] > 4.0 {
                        spawn(self.clone().add_box(b));
                    } else {
                        self.paint();
                    }
                    app().touch();
                }
            }
            CvEv::Press { .. } => {
                self.commit();
                self.pick.set(None);
                self.many.borrow_mut().clear();
                self.sync_fields();
                self.paint();
                app().touch();
            }
            _ => {}
        }
    }

    fn closed(self: Rc<Self>) {
        self.stop.borrow().store(true, Ordering::Relaxed);
        board::clear();
    }
}

/// 鼠标在画面上的横坐标。
fn x_of(e: &CvEv) -> Option<f32> {
    match e {
        CvEv::Press { x, .. } | CvEv::Double(x, _) | CvEv::Wheel { x, .. } => Some(*x),
        _ => None,
    }
}

impl Rw {
    /// 单独放大看原图时，把这个字挪到画面中间。
    fn look_at(&self, (i, j): (usize, usize)) {
        if self.show.get() != 1 {
            return;
        }
        let lines = self.lines.borrow();
        let Some(b) = lines.get(i).and_then(|l| l.chars.get(j)).map(|c| c.bbox) else { return };
        let (w, h) = self.view.get();
        let (r, s) = self.left();
        let (x, y) = (r[0] + (b[0] + b[2]) / 2.0 * s, r[1] + (b[1] + b[3]) / 2.0 * s);
        let (px, py) = self.pan.get();
        if x < 30.0 || y < 40.0 || x > w - 30.0 || y > h - 30.0 {
            self.pan.set((px + w / 2.0 - x, py + h / 2.0 - y));
        }
    }

    /// 框选：中心落在框里的字都选上。
    fn pick_box(self: &Rc<Self>, b: [f32; 4]) {
        self.commit();
        let inb = |c: [f32; 4]| {
            let (x, y) = ((c[0] + c[2]) / 2.0, (c[1] + c[3]) / 2.0);
            x >= b[0] && x <= b[2] && y >= b[1] && y <= b[3]
        };
        let on: Vec<(usize, usize)> = self
            .lines
            .borrow()
            .iter()
            .enumerate()
            .flat_map(|(i, l)| {
                let v: Vec<(usize, usize)> = if l.formula.is_some() {
                    inb(l.bbox).then_some((i, 0)).into_iter().collect()
                } else {
                    l.chars.iter().enumerate().filter(|(_, c)| inb(c.bbox) && (c.text.is_empty() || !c.text.trim().is_empty())).map(|(j, _)| (i, j)).collect()
                };
                v
            })
            .collect();
        self.pick.set(on.first().copied());
        *self.many.borrow_mut() = if on.len() > 1 { on } else { Vec::new() };
        self.sync_fields();
        self.paint();
        app().touch();
    }

    /// 点中一个字。
    fn pick_at(self: &Rc<Self>, p: [f32; 2]) {
                self.commit();
                self.many.borrow_mut().clear();
                let lines = self.lines.borrow();
                let hit = lines.iter().enumerate().find_map(|(i, l)| {
                    let inb = |b: [f32; 4]| p[0] >= b[0] && p[0] <= b[2] && p[1] >= b[1] && p[1] <= b[3];
                    if !inb(l.bbox) || l.slant.is_some_and(|s| !s.has(p)) {
                        return None;
                    }
                    let j = l.chars.iter().position(|c| l.slant.is_none() && inb(c.bbox)).or_else(|| {
                        // 字缝里就选最近的字
                        l.chars.iter().enumerate().min_by(|a, b| {
                            let d = |c: &rw::RChar| ((c.bbox[0] + c.bbox[2]) / 2.0 - p[0]).abs() + if l.slant.is_some() { ((c.bbox[1] + c.bbox[3]) / 2.0 - p[1]).abs() } else { 0.0 };
                            d(a.1).total_cmp(&d(b.1))
                        }).map(|(j, _)| j)
                    });
                    Some((i, j.unwrap_or(0)))
                });
                drop(lines);
                self.pick.set(hit);
                self.sync_fields();
                self.paint();
                app().touch();
    }
}

/// 显示用的图留到这么大：放大检查时才看得清。
const SHOWN_SIDE: u32 = 2600;

async fn build(kind: Kind, frame: Arc<Frame>, width_mm: Option<f32>, name: String) -> Option<Rc<Rw>> {
    let f = frame.clone();
    let p = crate::app::ok(free(move |_| Ok(bh_desk::grab::preview(&f, SHOWN_SIDE))).await)?;
    let img = slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(&p.rgba, p.w, p.h));
    let hand = {
        let a = app();
        let st = a.st.borrow();
        let fonts = st.eff_fonts(&[]);
        let chances = st.eff_chances(&fonts, &[]).into_iter().map(|c| c as i32).collect();
        Hand { fonts, chances }
    };
    board::clear();
    Some(Rc::new(Rw {
        kind,
        frame,
        width_mm: Cell::new(width_mm),
        name,
        img,
        eng: Cell::new(0),
        layout: Cell::new(if kind == Kind::Layout { Layout::Auto } else { Layout::InPlace }),
        opts: Cell::new(Opts::default()),
        body: Cell::new(6.0),
        lines: RefCell::default(),
        busy: Cell::new(false),
        status: RefCell::default(),
        warn: RefCell::default(),
        pick: Cell::new(None),
        adding: Cell::new(false),
        drag: Cell::new(None),
        many: RefCell::default(),
        show: Cell::new(0),
        zoom: Cell::new(1.0),
        pan: Cell::new((0.0, 0.0)),
        grip: Cell::new(None),
        stop: RefCell::default(),
        kept: RefCell::default(),
        auto_rec: Cell::new(true),
        edits: Cell::new(0),
        shown: RefCell::default(),
        page: Cell::new([210.0, 297.0]),
        seq: Cell::new(0),
        working: Cell::new(false),
        again: Cell::new(false),
        view: Cell::new((924.0, 410.0)),
        hand: RefCell::new(hand),
        ctext: RefCell::default(),
        ltext: RefCell::default(),
        typed: RefCell::default(),
        ready: Cell::new(false),
        past: RefCell::default(),
        orig: RefCell::default(),
    }))
}

/// 拿到图以后打开，直接开始识别。
pub fn open(gb: Grabbed, kind: Kind) {
    spawn(async move {
        let Some(d) = build(kind, Arc::new(gb.frame), gb.width_mm, gb.name).await else { return };
        let s = call(|s| Ok((oc::settings(s).engine, rw::page(s)))).await.ok();
        if let Some((e, page)) = s {
            d.eng.set((e == Engine::Local) as usize);
            d.page.set(page);
        }
        dlg::open(d.clone());
        if !crate::dlg::is_open(&*d) {
            return;
        }
        if crate::dlg::paint_ok(&*d) {
            d.paint();
        }
        d.recognize().await;
    });
}

/// 文字识别窗口里已经认好的结果直接拿来转手写。
pub fn open_doc(frame: Arc<Frame>, width_mm: Option<f32>, name: String, doc: OcrDoc) {
    spawn(async move {
        let Some(d) = build(Kind::Print, frame, width_mm, name).await else { return };
        if let Ok(page) = call(|s| Ok(rw::page(s))).await {
            d.page.set(page);
        }
        // 照这份结果是哪边认的来定：本地认的就一直用本地，新加的框、重新识别都不往云端发图
        d.eng.set((doc.engine != "cloud") as usize);
        dlg::open(d.clone());
        d.set_doc(&doc, 0);
    });
}

/// 先取图，再识别。
pub fn open_new(kind: Kind) {
    grab::open(&format!("取图：{}", kind.title()), "下一步：识别", move |gb| open(gb, kind));
}
