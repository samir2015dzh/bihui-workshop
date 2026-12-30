//! 弹窗栈：每个弹窗给出内容描述并处理自己的动作；后开的盖在先开的上面，关掉后回到下面那个。

use crate::app::{app, App};
use crate::form::{area, btn, para, plain, row, txt, Card, FormSync, Row, C};
use crate::rt::{oneshot, Tx};
use slint::{ComponentHandle, ModelRc};
use std::cell::{Cell as StdCell, RefCell};
use std::rc::Rc;

/// 弹窗当前要显示的内容。
#[derive(Default)]
pub struct View {
    pub title: String,
    pub wide: bool,
    /// 一两句话的小窗。
    pub small: bool,
    /// 含编辑区的弹窗：Esc 和点遮罩都不关，免得误关丢稿。
    pub protect: bool,
    /// 主体下方附加的专用内容，0 为没有（编号见 `app.slint`）。
    pub kind: i32,
    pub cards: Vec<Card>,
    pub foot: Vec<C>,
}

pub trait Dialog {
    fn view(&self) -> View;
    fn act(self: Rc<Self>, id: &str, v: &str);
    /// 关掉之后调一次（点 ×、Esc、按钮都算）。
    fn closed(self: Rc<Self>) {}
    /// 画布上的鼠标和滚轮，见 [`Cv`](crate::Cv)。
    fn canvas(self: Rc<Self>, _e: CvEv) {}
    /// 按着鼠标时窗口失去焦点（Alt+Tab、弹出别的程序）：松手收不到了，把拖到一半的收住。
    /// 不能当成松手：有的画板松手算点了一下，会让机器动、会去识别。
    fn blur(self: Rc<Self>) {}
    /// 表格滚动或换了宽度，要重新给出可见的格子。
    fn grid(self: Rc<Self>) {}
    /// 焦点不在输入框时的按键；返回 true 表示用掉了。
    fn key(self: Rc<Self>, _k: &str, _ctrl: bool, _shift: bool) -> bool {
        false
    }
    /// 要不要拦住 ×；返回 true 表示自己处理，不关。
    fn on_x(&self) -> bool {
        false
    }
    /// 里面有没存的改动：点 ×、「取消」先问一句再关（见 [`quit`]）。
    fn dirty(&self) -> bool {
        false
    }
    /// 要退出程序了（不会再调 [`closed`](Self::closed)）：平时关窗会顺手存的，这时存上。
    fn leaving(self: Rc<Self>) {}
    /// 被子窗口盖着时后台算完、没画上（见 [`paint_ok`]），重新回到最上层时调一次补画。
    fn repaint(self: Rc<Self>) {}
}

/// 弹窗画布的事件，坐标是画面像素。
#[derive(Clone, Copy, Debug)]
pub enum CvEv {
    Size(f32, f32),
    Move(f32, f32),
    Press { x: f32, y: f32, alt: bool },
    Release,
    /// 按下中键：拖动画面。
    Middle(f32, f32),
    Double(f32, f32),
    /// 正数往下滚，已折算成浏览器的像素。
    Wheel { x: f32, y: f32, dy: f32 },
}

/// 最上层弹窗。
pub fn top() -> Option<Rc<dyn Dialog>> {
    app().dlgs.borrow().last().map(|l| l.d.clone())
}

pub struct Layer {
    pub d: Rc<dyn Dialog>,
    body: FormSync,
    foot: FormSync,
    key: u64,
    /// 开这一层时下面那层画板的样子；这层关了放回去（子窗口的 `board::clear` 不会把父窗口的滚轮、光标、画面弄没）。
    under: Option<crate::board::Saved>,
    /// 被盖着时有结果没画上，回到最上层要补画。
    stale: bool,
}

thread_local! {
    static KEY: StdCell<u64> = const { StdCell::new(0) };
    static SHOWN: StdCell<u64> = const { StdCell::new(0) };
    /// 最后一个弹窗关掉的时刻。
    static CLOSED: StdCell<Option<std::time::Instant>> = const { StdCell::new(None) };
}

pub fn open(d: Rc<dyn Dialog>) {
    let key = KEY.with(|k| {
        k.set(k.get() + 1);
        k.get()
    });
    let a = app();
    a.ui.invoke_focus_root();
    let under = (!a.dlgs.borrow().is_empty()).then(crate::board::save);
    a.dlgs.borrow_mut().push(Layer { d, body: FormSync::new("d."), foot: FormSync::new("d."), key, under, stale: false });
    render(&a);
}

fn close_at(i: usize) {
    let a = app();
    let mut l = a.dlgs.borrow_mut().remove(i);
    a.ui.invoke_focus_root();
    l.d.closed();
    // 关的是最上层、下面还有窗口：画板还给下面那层
    if i == a.dlgs.borrow().len() && !a.dlgs.borrow().is_empty() {
        if let Some(s) = l.under.take() {
            crate::board::restore(s);
        }
        // 盖着的时候它有结果没画上：放回的是开子窗口那时的旧画面，补画一次
        let redo = a.dlgs.borrow_mut().last_mut().and_then(|t| std::mem::take(&mut t.stale).then(|| t.d.clone()));
        if let Some(d) = redo {
            d.repaint();
        }
    }
    render(&a);
}

thread_local! {
    static SUBMITTING: std::cell::RefCell<std::collections::HashSet<usize>> = Default::default();
}

/// 正在提交的标记：拿到了才往下做，做完（这个值丢掉）自动放开。
pub struct Submitting(usize);

impl Drop for Submitting {
    fn drop(&mut self) {
        SUBMITTING.with(|s| s.borrow_mut().remove(&self.0));
    }
}

/// 防双击：同一个弹窗的「插入 / 放入画布」还在跑时再点，返回 `None`，别再放一份。
pub fn submitting<T: ?Sized>(d: &T) -> Option<Submitting> {
    let k = d as *const T as *const () as usize;
    SUBMITTING.with(|s| s.borrow_mut().insert(k)).then_some(Submitting(k))
}

/// 这个弹窗是不是正在提交 / 识别（拿着 [`submitting`] 还没放）。
pub fn is_submitting<T: ?Sized>(d: &T) -> bool {
    let k = d as *const T as *const () as usize;
    SUBMITTING.with(|s| s.borrow().contains(&k))
}

/// RGBA 像素变成界面能放的图。
pub fn rgba(px: &[u8], w: u32, h: u32) -> slint::Image {
    slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(px, w, h))
}

/// 这个弹窗还开着没有（在哪一层都算）。后台算完再画之前先看一眼：关了就别画，免得盖掉别的窗口的画板。
pub fn is_open<T: ?Sized>(d: &T) -> bool {
    let p = d as *const T as *const ();
    app().dlgs.borrow().iter().any(|l| Rc::as_ptr(&l.d) as *const () == p)
}

/// 后台算完要往画板上画之前问一声：是最上层才画。弹窗共用一块画板，被子窗口盖着时画上去
/// 就盖掉了子窗口的画面，子窗口关掉时又被放回的旧画面盖掉。盖着的先记下，回到最上层时调 `repaint` 补画。
pub fn paint_ok<T: ?Sized>(d: &T) -> bool {
    let p = d as *const T as *const ();
    let a = app();
    let mut l = a.dlgs.borrow_mut();
    let n = l.len();
    match l.iter().position(|x| Rc::as_ptr(&x.d) as *const () == p) {
        Some(i) if i + 1 == n => true,
        Some(i) => {
            l[i].stale = true;
            false
        }
        None => false,
    }
}

/// 关掉指定弹窗；已经关了就什么都不做。
pub fn close<T: Dialog + ?Sized>(d: &Rc<T>) {
    let i = app().dlgs.borrow().iter().position(|l| std::ptr::addr_eq(Rc::as_ptr(&l.d), Rc::as_ptr(d)));
    if let Some(i) = i {
        close_at(i);
    }
}

/// 不要了：改过的先问一句再关。返回关了没有。
pub async fn quit(d: Rc<dyn Dialog>) -> bool {
    let yes = !d.dirty() || confirm_with("还没保存", "这个窗口里的改动还没保存，关掉就找不回来了。", "关掉", "接着改", true).await;
    if yes {
        close(&d);
    }
    yes
}

/// 点 × 或按 Esc。
pub fn close_top() {
    if let Some(d) = top() {
        if !d.on_x() {
            crate::rt::spawn(async move {
                quit(d).await;
            });
        }
    }
}

pub fn act(id: &str, v: &str) {
    if let Some(d) = top() {
        d.act(id, v);
        app().touch();
    }
}

/// 虚化前先缩小这么多倍，省时间：糊完再放大，缩 6 倍和缩 3 倍看不出差别，耗时只要三分之一。
const SHRINK: f32 = 6.0;

/// 弹窗背后的虚化画面：把当前窗口拍下来缩小再模糊，等于网页版的 `blur(6px)`。
/// 上一个弹窗还没淡出时拍到的是弹窗本身，这时沿用上次那张。
fn backdrop(a: &App) {
    use image::{imageops, ImageBuffer, Rgba};
    let now = std::time::Instant::now();
    if CLOSED.with(|c| c.get()).is_some_and(|t| now - t < std::time::Duration::from_millis(300)) {
        return;
    }
    let Ok(shot) = a.ui.window().take_snapshot() else { return };
    let (w, h) = (shot.width(), shot.height());
    let Some(img) = ImageBuffer::<Rgba<u8>, &[u8]>::from_raw(w, h, shot.as_bytes()) else { return };
    let k = a.ui.window().scale_factor() / SHRINK;
    let small = imageops::thumbnail(&img, (w as f32 / SHRINK) as u32 + 1, (h as f32 / SHRINK) as u32 + 1);
    let soft = imageops::fast_blur(&small, 6.0 * k);
    a.ui.set_dlg_back(slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(soft.as_raw(), soft.width(), soft.height())));
}

/// 把最上层弹窗的内容同步到界面。
pub fn render(a: &App) {
    let mut st = a.dlgs.borrow_mut();
    let Some(l) = st.last_mut() else {
        if a.ui.get_dlg_open() {
            CLOSED.with(|c| c.set(Some(std::time::Instant::now())));
        }
        a.ui.set_dlg_open(false);
        SHOWN.with(|s| s.set(0));
        return;
    };
    let v = l.d.view();
    l.body.update(v.cards);
    l.foot.update(vec![plain(vec![row(v.foot)])]);
    if !a.ui.get_dlg_open() {
        backdrop(a);
    }
    let ui = &a.ui;
    ui.set_dlg_title((&v.title).into());
    ui.set_dlg_wide(v.wide);
    ui.set_dlg_small(v.small);
    ui.set_dlg_protected(v.protect);
    ui.set_dlg_kind(v.kind);
    ui.set_dlg_foot(l.foot.first_row());
    if SHOWN.with(|s| s.replace(l.key)) != l.key {
        ui.set_dlg_pos(0.0);
        ui.set_dlg_cards(ModelRc::from(l.body.model.clone()));
    }
    ui.set_dlg_open(true);
}

// ==================== 一句话的确认 / 提示 / 输入 ====================

struct Ask {
    title: String,
    msg: String,
    ok: String,
    cancel: String,
    danger: bool,
    tx: Tx<Option<bool>>,
}

impl Dialog for Ask {
    fn view(&self) -> View {
        let mut foot = Vec::new();
        if !self.cancel.is_empty() {
            foot.push(btn("no", &self.cancel));
        }
        foot.push(btn("yes", &self.ok).st(if self.danger { 3 } else { 1 }));
        View { title: self.title.clone(), cards: vec![plain(vec![row(vec![para(&self.msg, 6)])])], foot, small: true, ..Default::default() }
    }
    fn act(self: Rc<Self>, id: &str, _v: &str) {
        self.tx.send(Some(id == "yes"));
        close(&self);
    }
    /// 回车等于点确定；危险操作不给，免得顺手按掉。
    fn key(self: Rc<Self>, k: &str, _ctrl: bool, _shift: bool) -> bool {
        let enter = k == "\n" && !self.danger;
        if enter {
            self.act("yes", "");
        }
        enter
    }
    fn closed(self: Rc<Self>) {
        self.tx.send(None);
    }
}

/// 换掉 `window.confirm`。
pub async fn confirm(msg: &str) -> bool {
    confirm_with("请确认", msg, "确定", "取消", false).await
}

pub async fn confirm_with(title: &str, msg: &str, ok: &str, cancel: &str, danger: bool) -> bool {
    choose(title, msg, ok, cancel, danger).await == Some(true)
}

/// 两个按钮各是一种做法；点 × 或按 Esc 返回 `None`，表示都不要。
pub async fn choose(title: &str, msg: &str, ok: &str, cancel: &str, danger: bool) -> Option<bool> {
    let (tx, fut) = oneshot();
    open(Rc::new(Ask { title: title.into(), msg: msg.into(), ok: ok.into(), cancel: cancel.into(), danger, tx }));
    fut.await
}

/// 换掉 `window.alert`。
pub async fn alert(msg: &str) {
    confirm_with("提示", msg, "知道了", "", false).await;
}

struct Prompt {
    msg: String,
    v: RefCell<String>,
    tx: Tx<Option<String>>,
}

impl Dialog for Prompt {
    fn view(&self) -> View {
        View {
            title: "请输入".into(),
            cards: vec![plain(vec![row(vec![para(&self.msg, 7)]), row(vec![txt("v", "", self.v.borrow().clone()).live().st(9)])])],
            foot: vec![btn("no", "取消"), btn("yes", "确定").st(1)],
            small: true,
            ..Default::default()
        }
    }
    fn act(self: Rc<Self>, id: &str, v: &str) {
        match id {
            "v" => *self.v.borrow_mut() = v.into(),
            "yes" | "enter" => {
                self.tx.send(Some(self.v.borrow().clone()));
                close(&self);
            }
            _ => close(&self),
        }
    }
    fn closed(self: Rc<Self>) {
        self.tx.send(None);
    }
}

/// 换掉 `window.prompt`；取消返回 `None`。
pub async fn prompt(msg: &str, def: &str) -> Option<String> {
    let (tx, fut) = oneshot();
    open(Rc::new(Prompt { msg: msg.into(), v: RefCell::new(def.into()), tx }));
    fut.await
}

// ==================== 缺字提示 ====================

struct Missing {
    r: bh_desk::commands_ext::MissingCharsResp,
    tx: Tx<()>,
}

impl Dialog for Missing {
    fn view(&self) -> View {
        let mut rows: Vec<Row> = Vec::new();
        if !self.r.broken_fonts.is_empty() {
            let t = format!("警告：以下字体文件无法加载或已损坏：{}", self.r.broken_fonts.join("、"));
            rows.push(row(vec![crate::form::note(t).st(3)]));
        }
        rows.push(row(vec![area(
            "ro",
            "缺少如下字体（所选全部字体均无字形，写出时将跳过）：",
            format!("缺少如下字体：\n{}", self.r.common_missing),
            4.0,
            "",
        )
        .off(true)]));
        let mut cards = vec![plain(rows)];
        if !self.r.per_font.is_empty() {
            let rows = self
                .r
                .per_font
                .iter()
                .map(|(f, m)| row(vec![para(format!("{f}：{}", if m.is_empty() { "无缺字" } else { m }), 0)]))
                .collect();
            cards.push(Card { kind: 3, title: "各字体缺字明细".into(), rows, ..Default::default() });
        }
        View {
            title: "字体缺字提示".into(),
            protect: true,
            cards,
            foot: vec![btn("copy", "复制详细信息").st(2).ico("copy", 13.0), btn("ok", "知道了").st(1)],
            ..Default::default()
        }
    }
    fn act(self: Rc<Self>, id: &str, _v: &str) {
        match id {
            "copy" => {
                let t = if self.r.clipboard_text.is_empty() {
                    format!("缺少如下字体：\n{}", self.r.common_missing)
                } else {
                    self.r.clipboard_text.clone()
                };
                app().toast(if crate::rt::clip_set(&t) { "已按「字体名：缺字」格式复制到剪贴板" } else { "复制失败，剪贴板被占用" });
            }
            "ok" => close(&self),
            _ => {}
        }
    }
    fn closed(self: Rc<Self>) {
        self.tx.send(());
    }
}

/// 所选字体缺字时弹明细，等用户看完；返回有没有缺。
pub async fn warn_missing(fonts: Vec<String>, text: String) -> bool {
    if text.trim().is_empty() {
        return false;
    }
    match crate::rt::call(move |s| bh_desk::commands_ext::inspect_missing_text_chars(s, fonts, text)).await {
        Ok(r) if !r.common_missing.is_empty() || !r.broken_fonts.is_empty() => {
            let (tx, fut) = oneshot();
            open(Rc::new(Missing { r, tx }));
            fut.await;
            true
        }
        _ => false,
    }
}
