//! 文字识别窗口和识别设置。
//!
//! 识别窗口：取图 → 选云端 / 本地 / 只找行框 → 识别，图上画出每行的框（颜色表示把握），下面是可改的文字。
//! 「两边对比」同一张图云端、本地各跑一遍并排看。云端失败时问要不要改用本地，不自己切换。

use crate::app::{app, ok};
use crate::board;
use crate::dlg::{self, CvEv, Dialog, View};
use crate::form::*;
use crate::grab::{self, Grabbed};
use crate::js::{num_or, show};
use crate::painter::{rgba, Painter};
use crate::rt::{call, clip_set, free, spawn};
use bh_desk::grab::Frame;
use bh_desk::ocr::{self as oc, Engine, Ledger, OcrDoc, Settings, NO_KEY, SERVICES};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const ENGINES: [&str; 3] = ["云端识别", "本地识别", "只找行框"];

struct Ocr {
    frame: Arc<Frame>,
    width_mm: Option<f32>,
    name: String,
    img: slint::Image,
    eng: Cell<usize>,
    /// 左右两份结果；不对比时只用左边。
    docs: RefCell<[Option<OcrDoc>; 2]>,
    compare: Cell<bool>,
    busy: Cell<bool>,
    status: RefCell<String>,
    err: RefCell<String>,
    pick: Cell<Option<(usize, usize)>>,
    text: RefCell<String>,
    /// 识别出来（或刚复制走）时的文字：和 `text` 不一样就是有没拿走的改动。
    fresh: RefCell<String>,
    view: Cell<(f32, f32)>,
    /// 点了「停止」或关了窗口：正在认的那次停下。每次识别换一个新的。
    stop: RefCell<Arc<AtomicBool>>,
}

/// 识别时挡在上面的小窗，点「停止」就不等了。
struct Waiting {
    msg: String,
    stop: Arc<AtomicBool>,
    /// 做到第几个、一共几个；一共 0 个就不显示进度。
    done: Arc<AtomicUsize>,
    total: usize,
    timer: slint::Timer,
}

impl Dialog for Waiting {
    fn view(&self) -> View {
        let mut rows = vec![row(vec![para(&self.msg, 6)])];
        if self.total > 0 {
            let n = self.done.load(Ordering::Relaxed).min(self.total);
            rows.push(row(vec![C { s: 1.0, ..bar(n as f64 * 100.0 / self.total as f64) }, para(format!("{n} / {}", self.total), 0)]));
        }
        View { title: "请稍等".into(), cards: vec![plain(rows)], foot: vec![btn("stop", "停止")], small: true, protect: true, ..Default::default() }
    }
    fn act(self: Rc<Self>, _id: &str, _v: &str) {
        dlg::close(&self);
    }
    fn closed(self: Rc<Self>) {
        self.stop.store(true, Ordering::Relaxed);
        self.timer.stop();
    }
}

/// 在后台跑一件要等的事，前面挡一个能点「停止」的小窗。停了返回 [`oc::HALTED`]。
pub async fn waiting<R: Send + 'static>(msg: &str, f: impl FnOnce(&bh_desk::SharedState, &dyn Fn() -> bool) -> Result<R, String> + Send + 'static) -> Result<R, String> {
    let (r, halted) = wait(msg, 0, move |s, stop, _| f(s, stop)).await;
    if halted {
        return Err(oc::HALTED.into());
    }
    r
}

/// 同 [`waiting`]，一共 `total` 个，做到第几个就告诉第三个参数，窗口里显示进度。
/// `f` 自己看停止标志、返回 [`oc::HALTED`]；它做完了就算做完，不管最后一刻有没有点停止。
pub async fn waiting_n<R: Send + 'static>(msg: &str, total: usize, f: impl FnOnce(&bh_desk::SharedState, &dyn Fn() -> bool, &dyn Fn(usize)) -> Result<R, String> + Send + 'static) -> Result<R, String> {
    wait(msg, total, f).await.0
}

async fn wait<R: Send + 'static>(msg: &str, total: usize, f: impl FnOnce(&bh_desk::SharedState, &dyn Fn() -> bool, &dyn Fn(usize)) -> Result<R, String> + Send + 'static) -> (Result<R, String>, bool) {
    let d = Rc::new(Waiting { msg: msg.into(), stop: Arc::default(), done: Arc::default(), total, timer: slint::Timer::default() });
    if total > 0 {
        d.timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(200), || app().touch());
    }
    dlg::open(d.clone());
    let (flag, done) = (d.stop.clone(), d.done.clone());
    let r = free(move |s| f(s, &|| flag.load(Ordering::Relaxed), &|n| done.store(n, Ordering::Relaxed))).await;
    let halted = d.stop.load(Ordering::Relaxed);
    dlg::close(&d);
    (r, halted)
}

/// 识别结果里要提醒的：回答被截断、有的行没对上位置。
pub fn cautions(d: &OcrDoc) -> String {
    let mut s = String::new();
    if d.bad > 0 {
        s += &format!("云端回来的有 {} 行格式不对、没读出来：再认一次，或把那几行单独框出来认。", d.bad);
    }
    if d.cut {
        s += "云端的回答太长、被截断了，后面的字没认全：把图裁成几块分开认。";
    }
    if d.vertical {
        s += "图里像是竖着排的字：现在只会认横排，下面的顺序多半是乱的，位置也对不准。";
    }
    let n = d.adrift();
    if n > 0 {
        s += &format!("有 {n} 行没对上在图上的位置（虚线框，排在最下面）。");
    }
    s
}

fn conf_color(c: f32, a: f32) -> slint::Color {
    if c >= 0.8 {
        rgba(0x1f, 0xa8, 0x5a, a)
    } else if c >= 0.5 {
        rgba(0xf0, 0x8a, 0x24, a)
    } else {
        rgba(0xe5, 0x48, 0x4d, a)
    }
}

fn engine_name(d: &OcrDoc) -> String {
    match d.engine.as_str() {
        "cloud" => format!("云端 {}", d.model.rsplit('/').next().unwrap_or(&d.model)),
        "local" => "本地".into(),
        _ => "本机找框".into(),
    }
}

fn summary(d: &OcrDoc, led: Option<&Ledger>, budget: f64) -> String {
    let mut s = format!(
        "{}：{} 行，{:.1} 秒",
        engine_name(d),
        d.lines.len(),
        d.millis as f64 / 1000.0
    );
    if let Some(u) = d.usage {
        s += "（云端不给每个字的把握，颜色只表示位置对得准不准，字要自己看一遍）";
        s += &format!(
            "，本次 {} token，约 ¥{:.4}",
            u.prompt_tokens + u.completion_tokens,
            u.yuan
        );
    }
    let c = cautions(d);
    if !c.is_empty() {
        s += &format!("。{c}");
    }
    if let Some(l) = led {
        s += &format!(
            " · 本月约 ¥{:.2}{}",
            l.yuan,
            if budget > 0.0 {
                format!(" / 上限 {} 元", show(budget))
            } else {
                String::new()
            }
        );
    }
    s
}

impl Ocr {
    /// 第 `side` 份结果在画面上的位置和缩放。
    fn rect(&self, side: usize) -> ([f32; 4], f32) {
        let (w, h) = self.view.get();
        let two = self.compare.get();
        let cw = if two { w / 2.0 } else { w };
        let (iw, ih) = (self.frame.w as f32, self.frame.h as f32);
        let s = ((cw - 20.0) / iw).min((h - 20.0) / ih).max(0.01);
        let x = side as f32 * cw + (cw - iw * s) / 2.0;
        ([x, (h - ih * s) / 2.0, iw * s, ih * s], s)
    }

    fn paint(&self) {
        let (w, h) = self.view.get();
        let mut p = Painter::new(w, h);
        let docs = self.docs.borrow();
        let sides = if self.compare.get() { 2 } else { 1 };
        for side in 0..sides {
            let (r, s) = self.rect(side);
            p.image(&self.img, r[0], r[1], r[2], r[3], 1.0);
            let Some(d) = &docs[side] else { continue };
            for (i, l) in d.lines.iter().enumerate() {
                let at = |b: [f32; 4]| {
                    (
                        r[0] + b[0] * s,
                        r[1] + b[1] * s,
                        (b[2] - b[0]) * s,
                        (b[3] - b[1]) * s,
                    )
                };
                let picked = self.pick.get() == Some((side, i));
                let col = if d.engine == "boxes" {
                    rgba(0x2f, 0x6f, 0xed, 1.0)
                } else {
                    conf_color(l.conf, 1.0)
                };
                if picked {
                    let (x, y, bw, bh) = at(l.bbox);
                    p.fill_color(rgba(0x2f, 0x6f, 0xed, 0.18));
                    p.fill_rect(x, y, bw, bh);
                    // 选中的行画出每个字
                    p.stroke_color(rgba(0x2f, 0x6f, 0xed, 0.8));
                    p.width(1.0);
                    for c in &l.chars {
                        let (x, y, bw, bh) = at(c.bbox);
                        p.stroke_rect(x, y, bw, bh);
                    }
                }
                let (x, y, bw, bh) = at(l.bbox);
                p.stroke_color(col);
                p.width(if picked { 2.0 } else { 1.2 });
                if let Some(sl) = &l.slant {
                    // 斜行画斜框
                    p.begin();
                    for (k, q) in sl.corners().iter().enumerate() {
                        let q = (r[0] + q[0] * s, r[1] + q[1] * s);
                        if k == 0 { p.move_to(q.0, q.1) } else { p.line_to(q.0, q.1) }
                    }
                    p.close();
                    p.stroke();
                    continue;
                }
                if l.adrift {
                    p.dash(4.0, 3.0);
                }
                p.stroke_rect(x, y, bw, bh);
                p.dash(0.0, 0.0);
            }
        }
        if sides == 2 {
            let c = board::colors();
            p.stroke_color(c.line);
            p.width(1.0);
            p.begin();
            p.move_to(w / 2.0, 6.0);
            p.line_to(w / 2.0, h - 6.0);
            p.stroke();
            p.fill_color(c.muted);
            p.font(11.0, 600);
            for (i, d) in docs.iter().enumerate() {
                if let Some(d) = d {
                    p.text(&engine_name(d), i as f32 * w / 2.0 + 10.0, 16.0);
                }
            }
        }
        board::show(p, w, h);
    }

    fn put_text(&self, t: String) {
        *self.fresh.borrow_mut() = t.clone();
        *self.text.borrow_mut() = t;
    }

    fn set_doc(&self, side: usize, d: OcrDoc) {
        if side == 0 {
            self.put_text(d.text());
        }
        self.docs.borrow_mut()[side] = Some(d);
        self.pick.set(None);
        if crate::dlg::paint_ok(self) {
            self.paint();
        }
    }

    /// 用某种方式识别一次，结果放第 `side` 份。失败返回 `false`。
    async fn run_one(self: &Rc<Self>, eng: usize, side: usize) -> bool {
        let f = self.frame.clone();
        let stop = self.stop.borrow().clone();
        match eng {
            2 => {
                if let Some(d) = ok(free(move |_| Ok(oc::boxes(&f.rgba, f.w, f.h))).await) {
                    *self.status.borrow_mut() = summary(&d, None, 0.0);
                    self.set_doc(side, d);
                    return true;
                }
                false
            }
            1 => {
                match free(move |s| oc::recognize(s, &f.rgba, f.w, f.h, Some(Engine::Local), &|| stop.load(Ordering::Relaxed))).await
                {
                    Ok(d) => {
                        *self.status.borrow_mut() = summary(&d, None, 0.0);
                        self.set_doc(side, d);
                        true
                    }
                    Err(e) if e == oc::HALTED => {
                        *self.status.borrow_mut() = e;
                        false
                    }
                    Err(e) => {
                        *self.err.borrow_mut() = e;
                        false
                    }
                }
            }
            _ => {
                let Some(s) = cloud_ok().await else {
                    return false;
                };
                let r =
                    free(move |s| oc::recognize(s, &f.rgba, f.w, f.h, Some(Engine::Cloud), &|| stop.load(Ordering::Relaxed))).await;
                match r {
                    Ok(d) => {
                        let led = call(|s| Ok(oc::ledger(s))).await.ok();
                        *self.status.borrow_mut() = summary(&d, led.as_ref(), s.budget_yuan);
                        self.set_doc(side, d);
                        true
                    }
                    Err(e) if e == NO_KEY => {
                        no_key().await;
                        false
                    }
                    Err(e) if e == oc::HALTED => {
                        *self.status.borrow_mut() = e;
                        false
                    }
                    Err(e) => {
                        *self.err.borrow_mut() = e.clone();
                        app().touch();
                        // 窗口已经关了别再问；两边对比时右边本来就是本地，改用本地就成了本地对本地
                        if !dlg::is_open(&**self) || self.compare.get() {
                            return false;
                        }
                        if dlg::confirm_with(
                            "云端识别没成功",
                            &format!("{e}\n\n要改用本地识别吗？"),
                            "改用本地",
                            "不用",
                            false,
                        )
                        .await
                        {
                            self.eng.set(1);
                            self.err.borrow_mut().clear();
                            return Box::pin(self.run_one(1, side)).await;
                        }
                        false
                    }
                }
            }
        }
    }

    fn start(self: &Rc<Self>, both: bool) {
        if self.busy.get() {
            return;
        }
        self.busy.set(true);
        *self.stop.borrow_mut() = Arc::default();
        self.err.borrow_mut().clear();
        self.compare.set(both);
        *self.docs.borrow_mut() = [None, None];
        self.put_text(String::new());
        self.status.borrow_mut().clear();
        app().touch();
        self.paint();
        let me = self.clone();
        spawn(async move {
            if both {
                let a = me.run_one(0, 0).await;
                let sa = me.status.borrow().clone();
                // 左边云端的错误先记下，右边怎么样都别把它冲掉
                let left_err = me.err.borrow().clone();
                // 本地没装就先拿本机找框顶上
                let halted = || me.stop.borrow().load(Ordering::Relaxed);
                let b = !halted() && (me.run_one(1, 1).await || halted()) || !halted() && {
                    me.err.borrow_mut().clear();
                    me.run_one(2, 1).await
                };
                if !left_err.is_empty() {
                    *me.err.borrow_mut() = format!("左边（云端）：{left_err}");
                }
                let sb = me.status.borrow().clone();
                let local_missing = me.docs.borrow()[1]
                    .as_ref()
                    .is_some_and(|d| d.engine == "boxes");
                *me.status.borrow_mut() = format!(
                    "左 {sa}　｜　右 {sb}{}",
                    if local_missing {
                        "（本地模型还没下载，右边先显示本机找到的行框）"
                    } else {
                        ""
                    }
                );
                let _ = a && b;
            } else {
                me.run_one(me.eng.get(), 0).await;
            }
            me.busy.set(false);
            app().touch();
            if crate::dlg::paint_ok(&*me) {
                me.paint();
            }
        });
    }
}

/// 改过的文字会没了的操作，先问一句。
async fn sure(d: &Ocr, msg: &str) -> bool {
    !d.dirty() || dlg::confirm_with("文字改过了", msg, "继续", "取消", true).await
}

impl Dialog for Ocr {
    fn dirty(&self) -> bool {
        *self.text.borrow() != *self.fresh.borrow()
    }
    fn repaint(self: Rc<Self>) {
        self.paint();
    }
    fn view(&self) -> View {
        let busy = self.busy.get();
        let mut rows = vec![row(vec![
            seg("eng", "", &ENGINES, self.eng.get()).w(300.0).off(busy),
            if busy { btn("stop", "停止").tip("正在识别，点一下就停") } else { btn("run", "识别").st(1) },
            btn("both", "两边对比")
                .off(busy)
                .tip("同一张图云端、本地各跑一遍，左右并排看"),
            C { s: 1.0, ..gap() },
            btn("set", "识别设置").xs(),
        ])];
        rows.push(row(vec![board(400.0, false)]).pad(-1.0));
        let pick = self.pick.get().and_then(|(s, i)| {
            self.docs.borrow()[s]
                .as_ref()
                .and_then(|d| d.lines.get(i).cloned())
        });
        let line = match pick {
            Some(l) if !l.text.is_empty() => {
                format!("选中这一行（把握 {:.0}%）：{}", l.conf * 100.0, l.text)
            }
            Some(l) => format!(
                "选中的行框：{:.0} × {:.0} 像素",
                l.bbox[2] - l.bbox[0],
                l.bbox[3] - l.bbox[1]
            ),
            None if self.docs.borrow()[0].is_some() => {
                "点图上的框看这一行。框的颜色：绿色把握大，橙色一般，红色要核对。".into()
            }
            None => format!(
                "{}：{} × {} 像素。点「识别」开始。",
                self.name, self.frame.w, self.frame.h
            ),
        };
        let st = self.status.borrow().clone();
        if !st.is_empty() {
            rows.push(row(vec![para(st, 0)]));
        }
        rows.push(row(vec![para(line, 0)]));
        let err = self.err.borrow().clone();
        if !err.is_empty() {
            rows.push(row(vec![C {
                style: 3,
                ..note(err)
            }]));
        }
        rows.push(row(vec![area(
            "text",
            "识别出的文字（可以改，复制时用改过的）",
            self.text.borrow().clone(),
            6.0,
            "识别后文字出现在这里",
        )]));
        View {
            title: "文字识别".into(),
            wide: true,
            protect: true,
            cards: vec![plain(rows)],
            foot: vec![
                btn("again", "换一张图"),
                btn("copy", "复制文字").off(self.text.borrow().is_empty()),
                btn("hand", "转手写…").off(self.docs.borrow()[0].as_ref().is_none_or(|d| d.engine == "boxes")).tip("把认出来的字换成手写，原位写回或自动排版"),
                btn("close", "关闭").st(1),
            ],
            ..Default::default()
        }
    }

    fn act(self: Rc<Self>, id: &str, v: &str) {
        match id {
            "eng" => self.eng.set(num_or(v, 0.0).clamp(0.0, 2.0) as usize),
            "run" | "both" => {
                let both = id == "both";
                spawn(async move {
                    if sure(&self, "重新识别会用新结果换掉下面改过的文字。").await {
                        self.start(both);
                    }
                });
            }
            "stop" => {
                self.stop.borrow().store(true, Ordering::Relaxed);
                *self.status.borrow_mut() = "正在停…".into();
            }
            "set" => open_settings(),
            "text" => *self.text.borrow_mut() = v.to_string(),
            "copy" => {
                if clip_set(&self.text.borrow()) {
                    self.put_text(self.text.borrow().clone());
                    app().toast("文字已复制");
                }
            }
            "again" => spawn(async move {
                if dlg::quit(self).await {
                    open_new();
                }
            }),
            "hand" => {
                let Some(mut d) = self.docs.borrow()[0].clone() else { return };
                // 下面改过的文字按行写回去
                let edited: Vec<String> = self.text.borrow().lines().map(str::to_string).collect();
                if edited.len() == d.lines.len() {
                    for (l, t) in d.lines.iter_mut().zip(edited) {
                        if l.text != t {
                            l.text = t;
                            l.chars.clear();
                        }
                    }
                    self.put_text(d.text());
                }
                spawn(async move {
                    // 删了行、多了行：没法一行对一行写回，先问再走
                    if sure(&self, "改过的文字行数和识别出来的对不上，带不过去，转手写用的还是识别出来的原文。要留着改过的，先点「复制文字」。").await {
                        dlg::close(&self);
                        crate::rewrite::open_doc(self.frame.clone(), self.width_mm, self.name.clone(), d);
                    }
                });
            }
            "close" => dlg::close_top(),
            _ => {}
        }
    }

    fn canvas(self: Rc<Self>, e: CvEv) {
        match e {
            CvEv::Size(w, h) => {
                self.view.set((w, h));
                self.paint();
            }
            CvEv::Press { x, y, .. } => {
                let docs = self.docs.borrow();
                let mut hit = None;
                for side in 0..if self.compare.get() { 2 } else { 1 } {
                    let (r, s) = self.rect(side);
                    let (ix, iy) = ((x - r[0]) / s, (y - r[1]) / s);
                    if let Some(d) = &docs[side] {
                        if let Some(i) = d.lines.iter().position(|l| {
                            ix >= l.bbox[0] && ix <= l.bbox[2] && iy >= l.bbox[1] && iy <= l.bbox[3]
                        }) {
                            hit = Some((side, i));
                        }
                    }
                }
                drop(docs);
                self.pick.set(hit);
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

/// 用云端之前：第一次先说清楚图会发到哪里，同意了才发。返回 `None` 就别发。
pub async fn cloud_ok() -> Option<Settings> {
    let s = call(|s| Ok(oc::settings(s))).await.ok()?;
    if !s.needs_consent() {
        return Some(s);
    }
    let host = s.cloud.base_url.trim().to_string();
    let svc = SERVICES.iter().find(|v| v.base_url == host).map_or("你填的服务", |v| v.name);
    let msg = format!(
        "识别时会把这张图片发到 {svc}（{host}），由模型「{}」认字。\n\n图片只在你点「识别」时发送，程序不会自己上传；发出去以后怎么保存由服务商决定。不想上传可以改用本地识别。{}",
        s.cloud.model,
        plain_note(&host)
    );
    if !dlg::confirm_with("把图片发到云端识别", &msg, "同意并识别", "取消", false).await {
        return None;
    }
    ok(call(oc::consent).await)?;
    Some(s)
}

/// 不加密的地址要说一声。
fn plain_note(url: &str) -> &'static str {
    if oc::is_plain(url) {
        "\n\n注意：这个地址是 http，没有加密，图片和密钥在路上谁都看得见。"
    } else {
        ""
    }
}

/// 还没填密钥：问要不要去填。
pub async fn no_key() {
    if dlg::confirm_with("还没填密钥", NO_KEY, "去填密钥", "取消", false).await {
        open_settings();
    }
}

/// 拿到图以后打开识别窗口。
pub fn open(gb: Grabbed) {
    let f = gb.frame;
    let f = Arc::new(f);
    spawn(async move {
        let f2 = f.clone();
        let Some(p) = ok(free(move |_| Ok(bh_desk::grab::preview(&f2, 1400))).await) else { return };
        let img = crate::dlg::rgba(&p.rgba, p.w, p.h);
        let eng = match call(|s| Ok(oc::settings(s).engine)).await {
            Ok(Engine::Local) => 1,
            _ => 0,
        };
        board::clear();
        dlg::open(Rc::new(Ocr {
            frame: f,
            width_mm: gb.width_mm,
            name: gb.name,
            img,
            eng: Cell::new(eng),
            docs: RefCell::new([None, None]),
            compare: Cell::new(false),
            busy: Cell::new(false),
            status: RefCell::new(String::new()),
            err: RefCell::new(String::new()),
            pick: Cell::new(None),
            text: RefCell::default(),
            fresh: RefCell::default(),
            view: Cell::new((924.0, 400.0)),
            stop: RefCell::default(),
        }));
    });
}

/// 先取图，再识别。
pub fn open_new() {
    grab::open("取图：文字识别", "下一步：识别", open);
}

// ==================== 识别设置 ====================

struct OcrSet {
    s: RefCell<Settings>,
    hint: RefCell<Option<String>>,
    led: Ledger,
    key: RefCell<String>,
    msg: RefCell<(String, i32)>,
    busy: Cell<bool>,
    /// 本地模型：每组下没下、推理库在不在；正在下载哪一组。
    packs: RefCell<(Vec<oc::PackInfo>, bool)>,
    dl: Cell<Option<usize>>,
    dl_msg: RefCell<(String, i32)>,
    /// 下载进度（已下、总共、正在下的文件）、点了停、刷新进度的定时器。
    dl_prog: Arc<Mutex<(u64, u64, String)>>,
    dl_stop: Arc<AtomicBool>,
    dl_tick: RefCell<Option<slint::Timer>>,
}

impl OcrSet {
    fn preset(&self) -> (usize, usize) {
        let s = self.s.borrow();
        let svc = SERVICES
            .iter()
            .position(|v| v.base_url == s.cloud.base_url.trim())
            .unwrap_or(SERVICES.len());
        let m = SERVICES
            .get(svc)
            .and_then(|v| v.models.iter().position(|m| m.id == s.cloud.model.trim()))
            .unwrap_or(usize::MAX);
        (svc, m)
    }

    fn say(&self, t: impl Into<String>, style: i32) {
        *self.msg.borrow_mut() = (t.into(), style);
        app().touch();
    }
}

impl Dialog for OcrSet {
    fn view(&self) -> View {
        let s = self.s.borrow().clone();
        let (svc, mi) = self.preset();
        let mut svcs: Vec<&str> = SERVICES.iter().map(|v| v.name).collect();
        svcs.push("自定义（OpenAI 兼容接口）");
        let models = SERVICES.get(svc).map_or(&[][..], |v| v.models);
        let mut mnames: Vec<&str> = models.iter().map(|m| m.label).collect();
        mnames.push("其他（自己填模型名）");
        let mi = mi.min(models.len());
        let busy = self.busy.get();
        let mut cards = vec![card(
            "默认识别方式",
            vec![],
            vec![
                row(vec![seg("eng", "", &["云端（推荐）", "本地"], (s.engine == Engine::Local) as usize).w(260.0), C { s: 1.0, ..gap() }]),
                row(vec![para("云端认字准、要联网、可能花钱；本地断网能用、不花钱、图片不出本机。识别窗口里还能临时换。", 0)]),
            ],
        )];
        let mut cloud = vec![
            row(vec![
                sel("svc", "服务", &svcs, svc).w(220.0),
                txt("url", "服务地址", s.cloud.base_url.clone())
                    .live()
                    .grow(1.0),
            ]),
            row(vec![
                sel("model", "模型", &mnames, mi).w(260.0),
                txt("mid", "模型名", s.cloud.model.clone()).live().grow(1.0),
            ]),
            row(vec![
                numf("pin", "输入价格（元 / 百万 token）", s.cloud.in_price).step(0.1),
                numf("pout", "输出价格（元 / 百万 token）", s.cloud.out_price).step(0.1),
                numf("tmo", "超时（秒）", s.cloud.timeout_s as f64).lim(5.0, 600.0, 5.0),
            ]),
        ];
        if oc::is_plain(&s.cloud.base_url) {
            cloud.push(row(vec![para("这个地址是 http，没有加密：图片和密钥在路上谁都看得见。能用 https 就换成 https。", 13)]));
        }
        if let Some(m) = models.get(mi) {
            cloud.push(row(vec![para(
                format!("{}。价格以服务商官网为准，这里只用来估算花费。", m.note),
                5,
            )]));
        }
        cloud.push(row(vec![
            secret("key", "密钥（API Key）", self.key.borrow().clone())
                .live()
                .grow(1.0),
            btn("savekey", "保存密钥").off(self.key.borrow().trim().is_empty()),
            btn("clearkey", "清除").off(self.hint.borrow().is_none()),
        ]));
        cloud.push(row(vec![para(
            match self.hint.borrow().as_ref() {
                Some(h) => format!("已保存：{h}。用 Windows 自带的加密存在这台电脑上，只有当前用户能解开，不会进导出的设置。"),
                None => "还没填密钥。到服务商网站申请 API 密钥，粘贴到上面再点「保存密钥」。".into(),
            },
            if self.hint.borrow().is_some() { 9 } else { 13 },
        )]));
        let (m, st) = self.msg.borrow().clone();
        cloud.push(row(vec![
            btn("test", if busy { "连接中…" } else { "测试连接" }).off(busy),
            C {
                s: 1.0,
                ..para(m, st)
            },
        ]));
        cards.push(card("云端服务", vec![], cloud));
        cards.push(card(
            "花费",
            vec![],
            vec![
                row(vec![numf("budget", "每月上限（元，0 为不限）", s.budget_yuan).lim(0.0, 100000.0, 5.0).w(220.0), C { s: 1.0, ..gap() }]),
                row(vec![para(
                    format!(
                        "本月（{}）识别 {} 次，约 ¥{:.2}；输入 {} token，输出 {} token。到上限就停，不会再发图。按上面的价格估算，实际以服务商账单为准。",
                        self.led.month, self.led.calls, self.led.yuan, self.led.prompt_tokens, self.led.completion_tokens
                    ),
                    0,
                )]),
            ],
        ));
        let (packs, dll) = &*self.packs.borrow();
        let dl = self.dl.get();
        let mut lr = vec![
            row(vec![
                seg("tier", "", &["快速", "精确"], (s.local_tier == oc::Tier::Accurate) as usize).w(200.0),
                C { s: 1.0, ..para("快速：一页一两秒。精确：先快速认一遍，没把握的行再用大模型重认，慢不少（每行约 2 秒），要另外下载精确档。", 0) },
            ]),
            row(vec![para(format!("模型放在：{}", s.local_dir.trim()), 5)]),
        ];
        for (i, p) in packs.iter().enumerate() {
            let label = match (dl == Some(i), p.have) {
                (true, _) => "下载中…",
                (false, true) => "重新下载",
                (false, false) => "下载",
            };
            lr.push(row(vec![
                C {
                    s: 1.0,
                    ..para(
                        format!("{}　约 {:.0} MB　{}　{}", p.name, p.mb, if p.have { "✓ 已下载" } else { "未下载" }, p.license),
                        if p.have { 9 } else { 0 },
                    )
                },
                btn(&format!("dl{i}"), label).off(dl.is_some()).xs(),
            ]));
        }
        if !dll {
            lr.push(row(vec![para("缺推理库 onnxruntime.dll：它随程序一起发，应在程序旁边；重新解压一遍程序包试试。", 13)]));
        }
        if dl.is_some() {
            let (a, b, f) = self.dl_prog.lock().map(|g| g.clone()).unwrap_or_default();
            // 和上面「约 N MB」同一个算法
            let mb = |x: u64| x as f64 / 1e6;
            lr.push(row(vec![
                C { s: 1.0, ..bar(if b > 0 { a as f64 * 100.0 / b as f64 } else { 0.0 }) },
                para(format!("{:.1} / {:.0} MB　{f}", mb(a), mb(b)), 5),
                if self.dl_stop.load(Ordering::Relaxed) { btn("stopdl", "正在停…").off(true).xs() } else { btn("stopdl", "停止").xs() },
            ]));
        }
        let (m, st) = self.dl_msg.borrow().clone();
        if !m.is_empty() {
            lr.push(row(vec![para(m, st)]));
        }
        lr.push(row(vec![para("从 huggingface.co 下载，下完核对校验值；只在你点「下载」时联网。用本地识别时图片不出这台电脑。", 5)]));
        cards.push(card("本地识别（可选）", vec![], lr));
        let consent = if s.needs_consent() {
            "还没同意往当前地址发图；第一次识别时会先问你。".to_string()
        } else {
            format!("已同意把图片发到 {}；只在你点「识别」时发送。", s.consented)
        };
        cards.push(card(
            "隐私",
            vec![],
            vec![row(vec![
                para(consent, 0),
                btn("revoke", "撤销同意").off(s.needs_consent()).xs(),
            ])],
        ));
        View {
            title: "文字识别设置".into(),
            protect: true,
            cards,
            foot: vec![btn("cancel", "取消"), btn("ok", "保存").st(1)],
            ..Default::default()
        }
    }

    fn act(self: Rc<Self>, id: &str, v: &str) {
        let n = num_or(v, 0.0);
        let id = id.strip_prefix("in.").unwrap_or(id);
        match id {
            "eng" => {
                self.s.borrow_mut().engine = if n >= 1.0 {
                    Engine::Local
                } else {
                    Engine::Cloud
                }
            }
            "svc" => {
                if let Some(sv) = SERVICES.get(n as usize) {
                    let m = &sv.models[0];
                    let mut s = self.s.borrow_mut();
                    s.cloud.base_url = sv.base_url.into();
                    s.cloud.model = m.id.into();
                    s.cloud.in_price = m.in_price;
                    s.cloud.out_price = m.out_price;
                } else if self.preset().0 < SERVICES.len() {
                    self.s.borrow_mut().cloud.base_url = "https://".into();
                }
            }
            "url" => self.s.borrow_mut().cloud.base_url = v.trim().to_string(),
            "model" => {
                let (svc, _) = self.preset();
                if let Some(m) = SERVICES.get(svc).and_then(|sv| sv.models.get(n as usize)) {
                    let mut s = self.s.borrow_mut();
                    s.cloud.model = m.id.into();
                    s.cloud.in_price = m.in_price;
                    s.cloud.out_price = m.out_price;
                } else {
                    // 选了「其他（自己填模型名）」：清空模型名让你填，不然下拉框又弹回原来那项
                    self.s.borrow_mut().cloud.model.clear();
                }
            }
            "mid" => self.s.borrow_mut().cloud.model = v.trim().to_string(),
            "pin" => self.s.borrow_mut().cloud.in_price = n.max(0.0),
            "pout" => self.s.borrow_mut().cloud.out_price = n.max(0.0),
            "tmo" => self.s.borrow_mut().cloud.timeout_s = n.clamp(5.0, 600.0) as u32,
            "budget" => self.s.borrow_mut().budget_yuan = n.max(0.0),
            "key" => {
                *self.key.borrow_mut() = v.to_string();
                return;
            }
            "savekey" | "clearkey" => {
                let save = id == "savekey";
                let k = if save {
                    self.key.borrow().trim().to_string()
                } else {
                    String::new()
                };
                let url = self.s.borrow().cloud.base_url.clone();
                spawn(async move {
                    if let Some(h) =
                        ok(call(move |s| oc::set_key(s, &k, &url).and_then(|_| oc::key_hint(s))).await)
                    {
                        *self.hint.borrow_mut() = h;
                        self.key.borrow_mut().clear();
                        app().toast(if save {
                            "密钥已加密保存"
                        } else {
                            "密钥已清除"
                        });
                        app().touch();
                    }
                });
                return;
            }
            "test" => {
                self.busy.set(true);
                self.say("正在连接…", 0);
                let s = self.s.borrow().clone();
                let typed = self.key.borrow().trim().to_string();
                spawn(async move {
                    // 用还没保存的设置试；填了新密钥就用新的
                    let r = free(move |st| {
                        oc::test_connection(st, &s.cloud, &typed).map(|v| (v, s.cloud.model))
                    })
                    .await;
                    self.busy.set(false);
                    match r {
                        Ok((ids, model)) if ids.iter().any(|m| m == &model) => self.say(
                            format!("连接正常，服务上有 {} 个模型，当前模型可以用。", ids.len()),
                            9,
                        ),
                        Ok((ids, model)) => {
                            let near: Vec<&str> = ids
                                .iter()
                                .filter(|m| {
                                    ["ocr", "vl"].iter().any(|k| m.to_lowercase().contains(k))
                                })
                                .take(6)
                                .map(String::as_str)
                                .collect();
                            self.say(
                                format!(
                                    "连接正常，但服务上没有「{model}」。能看图的有：{}",
                                    if near.is_empty() {
                                        "（没找到）".into()
                                    } else {
                                        near.join("、")
                                    }
                                ),
                                13,
                            );
                        }
                        Err(e) => self.say(e, 1),
                    }
                });
                return;
            }
            "revoke" => self.s.borrow_mut().consented.clear(),
            "tier" => self.s.borrow_mut().local_tier = if n >= 1.0 { oc::Tier::Accurate } else { oc::Tier::Fast },
            x if x.starts_with("dl") => {
                let Some(i) = x[2..].parse::<usize>().ok() else { return };
                let Some((pid, name, mb)) = self.packs.borrow().0.get(i).map(|p| (p.id, p.name, p.mb)) else { return };
                self.dl.set(Some(i));
                *self.dl_msg.borrow_mut() = (format!("正在下载{name}（约 {mb:.0} MB），网速慢的话要几分钟；断了会自动重试。"), 0);
                self.dl_stop.store(false, Ordering::Relaxed);
                if let Ok(mut g) = self.dl_prog.lock() {
                    *g = (0, 0, String::new());
                }
                let t = slint::Timer::default();
                t.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(300), || app().touch());
                *self.dl_tick.borrow_mut() = Some(t);
                app().touch();
                let (prog, stop) = (self.dl_prog.clone(), self.dl_stop.clone());
                spawn(async move {
                    let r = free(move |st| {
                        oc::download_pack(st, pid, &mut |a, b, f| {
                            if let Ok(mut g) = prog.lock() {
                                *g = (a, b, f.to_string());
                            }
                            !stop.load(Ordering::Relaxed)
                        })
                    })
                    .await;
                    self.dl.set(None);
                    self.dl_tick.borrow_mut().take();
                    *self.dl_msg.borrow_mut() = match &r {
                        Ok(()) => (format!("{name}下载好了，校验无误。"), 9),
                        Err(e) if e == oc::STOPPED => ("已停止下载，下好的文件留着，下回接着下。".into(), 0),
                        Err(e) => (e.clone(), 1),
                    };
                    if let Ok(p) = call(|s| Ok(oc::local_packs(s))).await {
                        *self.packs.borrow_mut() = p;
                    }
                    app().touch();
                });
                return;
            }
            "ok" => {
                let s = self.s.borrow().clone();
                // 填了密钥没点「保存密钥」就点「保存」：一起存，不然下次识别还说没填
                let k = self.key.borrow().trim().to_string();
                spawn(async move {
                    if !k.is_empty() {
                        let url = s.cloud.base_url.clone();
                        if ok(call(move |st| oc::set_key(st, &k, &url)).await).is_none() {
                            return;
                        }
                        self.key.borrow_mut().clear();
                    }
                    if ok(call(move |st| oc::set_settings(st, &s)).await).is_some() {
                        dlg::close(&self);
                        app().toast("文字识别设置已保存");
                    }
                });
                return;
            }
            "stopdl" => self.dl_stop.store(true, Ordering::Relaxed),
            "cancel" => return dlg::close(&self),
            _ => return,
        }
        app().touch();
    }

    fn closed(self: Rc<Self>) {
        // 关了窗口就别在后台接着下
        self.dl_stop.store(true, Ordering::Relaxed);
        self.dl_tick.borrow_mut().take();
    }
}

/// 打开识别设置。
pub fn open_settings() {
    spawn(async {
        let r = call(|s| Ok((oc::settings(s), oc::key_hint(s), oc::ledger(s), oc::local_packs(s)))).await;
        let Some((s, hint, led, packs)) = ok(r) else { return };
        let (hint, msg) = match hint {
            Ok(h) => (h, (String::new(), 0)),
            Err(e) => (None, (e, 1)),
        };
        dlg::open(Rc::new(OcrSet {
            s: RefCell::new(s),
            hint: RefCell::new(hint),
            led,
            key: RefCell::new(String::new()),
            msg: RefCell::new(msg),
            busy: Cell::new(false),
            packs: RefCell::new(packs),
            dl: Cell::new(None),
            dl_msg: RefCell::new((String::new(), 0)),
            dl_prog: Arc::default(),
            dl_stop: Arc::default(),
            dl_tick: RefCell::default(),
        }));
    });
}
