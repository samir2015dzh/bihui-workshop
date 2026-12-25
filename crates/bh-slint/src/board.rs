//! 弹窗里的画布和表格：内容由当前弹窗给出，这里负责送到界面。

use crate::app::{app, put_ops};
use crate::painter::Painter;
use crate::{Cv, CvEdit, GCell, Gd, Op, T};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

thread_local! {
    static OPS: Rc<VecModel<Op>> = Rc::new(VecModel::default());
    static CELLS: Rc<VecModel<GCell>> = Rc::new(VecModel::default());
    /// 表格可见区大小。
    static GV: Cell<(f32, f32)> = const { Cell::new((924.0, 218.0)) };
    static GKEYS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub fn set_grid_view(w: f32, h: f32) {
    GV.with(|g| g.set((w, h)));
}

pub fn grid_view() -> (f32, f32) {
    GV.with(Cell::get)
}

/// 换成新画面；画面大小取自 `w × h`，超出可见区就能滚动。
pub fn show(p: Painter, w: f32, h: f32) {
    let a = app();
    let cv = a.ui.global::<Cv>();
    cv.set_pw(w);
    cv.set_ph(h);
    OPS.with(|m| {
        put_ops(m, p.ops);
        cv.set_ops(m.clone().into());
    });
}

/// 画板当时的样子（画的内容、大小、滚动位置、光标、滚轮归谁、就地改字框）。
pub struct Saved {
    ops: Vec<Op>,
    edits: ModelRc<CvEdit>,
    pw: f32,
    ph: f32,
    sx: f32,
    sy: f32,
    cursor: i32,
    eat_wheel: bool,
}

/// 记下画板现在的样子：弹窗上再开一个子窗口时用，子窗口关了原样放回去。
pub fn save() -> Saved {
    let a = app();
    let cv = a.ui.global::<Cv>();
    Saved {
        ops: OPS.with(|m| m.iter().collect()),
        edits: cv.get_edits(),
        pw: cv.get_pw(),
        ph: cv.get_ph(),
        sx: cv.get_sx(),
        sy: cv.get_sy(),
        cursor: cv.get_cursor(),
        eat_wheel: cv.get_eat_wheel(),
    }
}

pub fn restore(s: Saved) {
    let a = app();
    let cv = a.ui.global::<Cv>();
    cv.set_pw(s.pw);
    cv.set_ph(s.ph);
    OPS.with(|m| {
        m.set_vec(s.ops);
        cv.set_ops(m.clone().into());
    });
    cv.set_edits(s.edits);
    cv.set_cursor(s.cursor);
    cv.set_eat_wheel(s.eat_wheel);
    cv.set_sx(s.sx);
    cv.set_sy(s.sy);
}

pub fn clear() {
    let a = app();
    let cv = a.ui.global::<Cv>();
    OPS.with(|m| m.set_vec(vec![]));
    cv.set_edits(ModelRc::default());
    cv.set_eat_wheel(false);
    cv.set_cursor(0);
    cv.set_sx(0.0);
    cv.set_sy(0.0);
    cv.set_pw(0.0);
    cv.set_ph(0.0);
}

pub fn cursor(c: i32) {
    app().ui.global::<Cv>().set_cursor(c);
}

pub fn eat_wheel(on: bool) {
    app().ui.global::<Cv>().set_eat_wheel(on);
}

/// 当前滚动位置（正数，单位像素）。
pub fn scroll() -> (f32, f32) {
    let a = app();
    let cv = a.ui.global::<Cv>();
    (-cv.get_sx(), -cv.get_sy())
}

/// 滚到指定位置，`view` 是可见区大小，`page` 是画面大小。
pub fn scroll_to(x: f32, y: f32, view: (f32, f32), page: (f32, f32)) {
    let a = app();
    let cv = a.ui.global::<Cv>();
    cv.set_sx(-x.clamp(0.0, (page.0 - view.0).max(0.0)));
    cv.set_sy(-y.clamp(0.0, (page.1 - view.1).max(0.0)));
}

pub fn edits(v: Vec<CvEdit>) {
    let m = if v.is_empty() { ModelRc::default() } else { ModelRc::new(VecModel::from(v)) };
    app().ui.global::<Cv>().set_edits(m);
}

/// 画布用的主题颜色。
pub struct Colors {
    pub ink: slint::Color,
    pub accent: slint::Color,
    pub line: slint::Color,
    pub muted: slint::Color,
    pub paper: slint::Color,
    pub panel_subtle: slint::Color,
}

pub fn colors() -> Colors {
    let a = app();
    let t = a.ui.global::<T>();
    Colors {
        ink: t.get_ink(),
        accent: t.get_accent(),
        line: t.get_line(),
        muted: t.get_muted(),
        paper: t.get_paper(),
        panel_subtle: t.get_panel_subtle(),
    }
}

// ==================== 表格 ====================

/// 表格滚动位置（正数）。
pub fn grid_scroll() -> (f32, f32) {
    let a = app();
    let g = a.ui.global::<Gd>();
    (-g.get_sx(), -g.get_sy())
}

pub fn grid_home() {
    let a = app();
    let g = a.ui.global::<Gd>();
    g.set_sx(0.0);
    g.set_sy(0.0);
}

/// 换成新内容：`w × h` 是整张表的大小，`cells` 只需给出可见的；同一批格子只更新变了的，光标不丢。
pub fn show_grid(cells: Vec<GCell>, w: f32, h: f32, empty: &str) {
    let a = app();
    let g = a.ui.global::<Gd>();
    g.set_cw(w);
    g.set_ch(h);
    g.set_empty(empty.into());
    let keys: Vec<String> = cells.iter().map(|c| format!("{}{}", c.kind, c.id)).collect();
    CELLS.with(|m| {
        let same = GKEYS.with(|k| *k.borrow() == keys);
        if same {
            for (i, c) in cells.into_iter().enumerate() {
                if m.row_data(i).as_ref() != Some(&c) {
                    m.set_row_data(i, c);
                }
            }
        } else {
            m.set_vec(cells);
            GKEYS.with(|k| *k.borrow_mut() = keys);
        }
        g.set_cells(m.clone().into());
    });
}
