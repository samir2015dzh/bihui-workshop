//! 公式窗口里的模板库：分学科分组，直接显示公式样子，可以搜索、收藏、存自己的。

use crate::app::{app, ok};
use crate::board;
use crate::form::*;
use crate::painter::{polys_f64, rgba, Painter};
use crate::rt::{call, spawn};
use bh_desk::formula_library::{all, SUBJECTS};
use bh_desk::mine::{self, Mine};
use slint::SharedString;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

const TILE: (f32, f32) = (252.0, 92.0);
const GAP: f32 = 8.0;

/// 画好的一条：路径、左上角、宽高（毫米）。
type Shape = Option<(SharedString, [f32; 4])>;

pub struct Item {
    pub name: String,
    pub latex: String,
    own: bool,
}

pub struct Lib {
    /// 正在看模板库。
    pub on: Cell<bool>,
    /// 0 全部，1～3 学科，4 收藏，5 我的。
    tab: Cell<usize>,
    group: Cell<usize>,
    pub find: RefCell<String>,
    mine: RefCell<Mine>,
    /// `mine` 真的是从文件读来的；没读出来时不能拿空的去存。
    known: Cell<bool>,
    shapes: RefCell<HashMap<String, Shape>>,
    busy: Cell<bool>,
    hover: Cell<Option<usize>>,
    size: Cell<(f32, f32)>,
}

pub enum Hit {
    Use(String),
    Nothing,
}

impl Lib {
    pub fn new() -> Rc<Lib> {
        Rc::new(Lib {
            on: Cell::new(false),
            tab: Cell::new(0),
            group: Cell::new(0),
            find: RefCell::default(),
            mine: RefCell::default(),
            known: Cell::new(false),
            shapes: RefCell::default(),
            busy: Cell::new(false),
            hover: Cell::new(None),
            size: Cell::new((780.0, 428.0)),
        })
    }

    fn groups(&self) -> Vec<&'static str> {
        let mut v = vec!["全部分组"];
        if let Some(s) = self.tab.get().checked_sub(1).and_then(|i| SUBJECTS.get(i)) {
            for e in all().iter().filter(|e| e.subject == *s) {
                if v.last() != Some(&e.group) {
                    v.push(e.group);
                }
            }
        }
        v
    }

    pub fn items(&self) -> Vec<Item> {
        let mine = self.mine.borrow();
        let own = || mine.own.iter().map(|(n, t)| Item { name: n.clone(), latex: t.clone(), own: true });
        let groups = self.groups();
        let group = groups.get(self.group.get()).filter(|_| self.group.get() > 0);
        let subject = self.tab.get().checked_sub(1).and_then(|i| SUBJECTS.get(i));
        let lib = all().iter().filter(|e| subject.is_none_or(|s| *s == e.subject) && group.is_none_or(|g| *g == e.group)).map(|e| Item { name: e.name.into(), latex: e.latex.into(), own: false });
        let v: Vec<Item> = match self.tab.get() {
            4 => own().chain(lib).filter(|i| mine.fav.contains(&i.latex)).collect(),
            5 => own().collect(),
            0 => own().chain(lib).collect(),
            _ => lib.collect(),
        };
        let q = self.find.borrow().trim().to_lowercase();
        v.into_iter().filter(|i| q.is_empty() || i.name.to_lowercase().contains(&q) || i.latex.to_lowercase().contains(&q) || all().iter().any(|e| e.latex == i.latex && e.group.contains(&q))).collect()
    }

    pub fn cards(&self) -> Vec<Card> {
        let tabs = ["全部", SUBJECTS[0], SUBJECTS[1], SUBJECTS[2], "收藏", "我的"];
        let n = self.items().len();
        let sub = (1..=3).contains(&self.tab.get());
        vec![
            plain(vec![
                row(vec![seg("lib.tab", "", &tabs, self.tab.get())]),
                row(vec![
                    txt("lib.find", "搜索名称或源码", self.find.borrow().clone()).live().grow(2.0),
                    sel("lib.group", "分组", &self.groups(), if sub { self.group.get() } else { 0 }).off(!sub).grow(1.0),
                ]),
            ]),
            card(
                &format!("点一条放进输入框（{n} 条）"),
                vec![C { s: 0.0, ..para(if self.tab.get() == 5 { "右上角 × 删除" } else { "右上角 ☆ 收藏" }, 0) }],
                vec![row(vec![board(430.0, false)])],
            ),
        ]
    }

    pub fn open(self: &Rc<Self>) {
        self.on.set(true);
        board::scroll_to(0.0, 0.0, (1.0, 1.0), (1.0, 1.0));
        let me = self.clone();
        spawn(async move {
            if let Some(m) = ok(call(mine::load).await) {
                *me.mine.borrow_mut() = m;
                me.known.set(true);
            }
            app().touch();
            me.load();
        });
    }

    /// 存成自己的模板；名字和别的公式重了就加序号。
    pub fn keep(self: &Rc<Self>, name: String, latex: String) {
        let me = self.clone();
        spawn(async move {
            let t = latex.clone();
            let r = call(move |s| {
                let mut m = mine::load(s)?;
                let name = m.add(&name, t);
                mine::save(s, &m).map(|_| (m, name))
            });
            if let Some((m, name)) = ok(r.await) {
                *me.mine.borrow_mut() = m;
                me.known.set(true);
                app().toast(&format!("已存进公式模板库的「我的」，名字是「{name}」"));
            }
        });
    }

    fn store(&self) {
        if !self.known.get() {
            return app().toast("公式模板没读出来，这次的改动没存。关掉公式窗口重新打开再试");
        }
        let m = self.mine.borrow().clone();
        spawn(async move {
            ok(call(move |s| mine::save(s, &m)).await);
        });
    }

    pub fn act(self: &Rc<Self>, id: &str, v: &str) {
        match id {
            "lib.tab" => {
                self.tab.set(v.parse().unwrap_or(0));
                self.group.set(0);
            }
            "lib.group" => self.group.set(v.parse().unwrap_or(0)),
            "lib.find" => *self.find.borrow_mut() = v.into(),
            _ => return,
        }
        self.hover.set(None);
        board::scroll_to(0.0, 0.0, (1.0, 1.0), (1.0, 1.0));
        self.load();
        self.paint();
    }

    /// 还没画过的在后台排好，一次二十条，边排边显示。
    fn load(self: &Rc<Self>) {
        if self.busy.get() || !self.on.get() {
            return self.paint();
        }
        let todo: Vec<String> = {
            let s = self.shapes.borrow();
            self.items().into_iter().map(|i| i.latex).filter(|t| !s.contains_key(t)).take(20).collect()
        };
        if todo.is_empty() {
            return self.paint();
        }
        self.busy.set(true);
        let me = self.clone();
        spawn(async move {
            let r = call(move |_| Ok::<_, String>(todo.into_iter().map(|t| (bh_desk::excel_preview_formula(t.clone(), 8.0).ok(), t)).collect::<Vec<_>>())).await;
            for (f, t) in r.unwrap_or_default() {
                let s = f.and_then(|f| {
                    let v = polys_f64(&f.paths);
                    let b = v.iter().flatten().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, p| [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])]);
                    (b[0] < b[2]).then(|| (crate::painter::polys_to_cmds(&v), b))
                });
                me.shapes.borrow_mut().insert(t, s);
            }
            me.busy.set(false);
            // 排好一批先画出来；窗口关了、回到编辑页了就不画也不接着排
            me.paint();
            me.load();
        });
    }

    fn cols(&self) -> usize {
        (((self.size.get().0 - GAP) / (TILE.0 + GAP)) as usize).max(1)
    }

    fn tile(&self, i: usize) -> (f32, f32, f32) {
        let n = self.cols();
        let w = (self.size.get().0 - GAP * (n as f32 + 1.0)) / n as f32;
        (GAP + (i % n) as f32 * (w + GAP), GAP + (i / n) as f32 * (TILE.1 + GAP), w)
    }

    pub fn resize(self: &Rc<Self>, w: f32, h: f32) {
        self.size.set((w, h));
        self.paint();
    }

    pub fn paint(&self) {
        if !self.on.get() {
            return;
        }
        let (w, h) = self.size.get();
        let c = board::colors();
        let items = self.items();
        let rows = items.len().div_ceil(self.cols());
        let total = (GAP + rows as f32 * (TILE.1 + GAP)).max(h);
        let mut p = Painter::new(w, total);
        p.round_caps();
        p.text_middle(true);
        if items.is_empty() {
            p.fill_color(c.muted);
            p.font(13.0, 400);
            p.text_center(true);
            p.text(if self.tab.get() == 5 { "还没有自己的模板：回到编辑页，点「存为模板」" } else { "没有找到" }, w / 2.0, h / 2.0);
        }
        let (mine, shapes) = (self.mine.borrow(), self.shapes.borrow());
        for (i, it) in items.iter().enumerate() {
            let (x, y, tw) = self.tile(i);
            let hot = self.hover.get() == Some(i);
            p.begin();
            p.round_rect(x, y, tw, TILE.1, 8.0);
            p.fill_color(c.panel_subtle);
            p.stroke_color(if hot { c.accent } else { c.line });
            p.width(1.0);
            p.fill_stroke();
            p.fill_color(c.muted);
            p.font(11.0, 400);
            p.text_align(0);
            p.text(&it.name, x + 9.0, y + 13.0);
            p.text_align(1);
            let fav = mine.fav.contains(&it.latex);
            p.font(14.0, 400);
            if fav && !(self.tab.get() == 5) {
                p.fill_color(rgba(0xf0, 0xa0, 0x20, 1.0));
            }
            p.text(if self.tab.get() == 5 && it.own { "×" } else if fav { "★" } else { "☆" }, x + tw - 13.0, y + 13.0);
            match shapes.get(&it.latex) {
                Some(Some((cmds, b))) => {
                    let (bw, bh) = ((b[2] - b[0]).max(0.1), (b[3] - b[1]).max(0.1));
                    let k = ((tw - 22.0) / bw).min((TILE.1 - 36.0) / bh).min(2.6);
                    p.stroke_color(c.ink);
                    p.width(1.0);
                    p.stroke_world(cmds, x + (tw - bw * k) / 2.0 - b[0] * k, y + 24.0 + (TILE.1 - 30.0 - bh * k) / 2.0 - b[1] * k, k);
                }
                Some(None) => {
                    p.fill_color(c.muted);
                    p.font(11.0, 400);
                    p.text("这条写法有误", x + tw / 2.0, y + 54.0);
                }
                None => {}
            }
        }
        board::show(p, w, total);
    }

    fn at(&self, x: f32, y: f32) -> Option<(usize, bool)> {
        (0..self.items().len()).find_map(|i| {
            let (tx, ty, tw) = self.tile(i);
            (x >= tx && x < tx + tw && y >= ty && y < ty + TILE.1).then_some((i, x > tx + tw - 28.0 && y < ty + 26.0))
        })
    }

    pub fn hover(&self, x: f32, y: f32) {
        let h = self.at(x, y).map(|a| a.0);
        if h != self.hover.get() {
            self.hover.set(h);
            self.paint();
        }
    }

    pub fn press(self: &Rc<Self>, x: f32, y: f32) -> Hit {
        let Some((i, star)) = self.at(x, y) else { return Hit::Nothing };
        let it = self.items().swap_remove(i);
        if !star {
            return Hit::Use(it.latex);
        }
        {
            if self.tab.get() == 5 {
                let me = self.clone();
                spawn(async move {
                    if crate::dlg::confirm_with("删除模板", &format!("删掉你存的公式模板「{}」吗？删了找不回来。", it.name), "删除", "取消", true).await {
                        me.mine.borrow_mut().own.retain(|o| *o != (it.name.clone(), it.latex.clone()));
                        me.store();
                        app().touch();
                        me.paint();
                    }
                });
                return Hit::Nothing;
            }
            let mut m = self.mine.borrow_mut();
            if let Some(k) = m.fav.iter().position(|f| *f == it.latex) {
                m.fav.remove(k);
            } else {
                m.fav.push(it.latex);
            }
        }
        self.store();
        app().touch();
        self.paint();
        Hit::Nothing
    }
}
