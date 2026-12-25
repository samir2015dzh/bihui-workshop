//! 表单描述：侧栏和弹窗都先写成「卡片 → 行 → 控件」，再和上一次比对，只更新变了的控件，输入焦点不会丢。

use crate::{Cell, FCard, FRow};
use slint::{Image, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

include!(concat!(env!("OUT_DIR"), "/icons.rs"));

thread_local! {
    static CACHE: RefCell<HashMap<&'static str, Image>> = RefCell::new(HashMap::new());
}

/// 按名字取图标（`ui/icons/<名字>.svg`），空名给空图。
pub fn icon(name: &'static str) -> Image {
    if name.is_empty() {
        return Image::default();
    }
    CACHE.with(|c| {
        c.borrow_mut()
            .entry(name)
            .or_insert_with(|| {
                let hit = ICONS.iter().find(|(n, _)| *n == name);
                debug_assert!(hit.is_some(), "没有这个图标：{name}");
                hit.and_then(|(_, b)| Image::load_from_svg_data(b).ok()).unwrap_or_default()
            })
            .clone()
    })
}

/// 一个控件。`kind` 和界面文件里的编号一致。
#[derive(Clone, PartialEq, Default, Debug)]
pub struct C {
    pub kind: i32,
    pub id: String,
    pub label: String,
    pub text: String,
    pub tip: String,
    pub icon: &'static str,
    pub ico: f32,
    pub style: i32,
    pub size: i32,
    pub w: f32,
    pub s: f32,
    pub off: bool,
    /// 变灰（现在不起作用），但还能动。
    pub dim: bool,
    pub on: bool,
    pub opts: Vec<String>,
    pub flags: Vec<bool>,
    pub index: i32,
    pub lo: f32,
    pub hi: f32,
    pub step: f32,
    pub num: f32,
}

impl C {
    pub fn st(mut self, v: i32) -> Self {
        self.style = v;
        self
    }
    pub fn sm(mut self) -> Self {
        self.size = 1;
        self
    }
    pub fn xs(mut self) -> Self {
        self.size = 2;
        self
    }
    /// 高 27 的小按钮。
    pub fn mid(mut self) -> Self {
        self.size = 3;
        self
    }
    /// 13px 的复选文字。
    pub fn lg(mut self) -> Self {
        self.size = 5;
        self
    }
    /// 标题比控件宽时盖到右边的空标题上（跨两格的标题）。
    pub fn spill(mut self) -> Self {
        self.index = 1;
        self
    }
    /// 占剩余宽度的份数；0 表示按内容宽。
    pub fn grow(mut self, v: f32) -> Self {
        self.s = v;
        self
    }
    pub fn w(mut self, v: f32) -> Self {
        self.w = v;
        self.s = 0.0;
        self
    }
    pub fn off(mut self, v: bool) -> Self {
        self.off = v;
        self
    }
    pub fn dim(mut self, v: bool) -> Self {
        self.dim = v;
        self
    }
    pub fn tip(mut self, v: impl Into<String>) -> Self {
        self.tip = v.into();
        self
    }
    pub fn ico(mut self, name: &'static str, s: f32) -> Self {
        self.icon = name;
        self.ico = s;
        self
    }
    pub fn label(mut self, v: impl Into<String>) -> Self {
        self.label = v.into();
        self
    }
    /// 数字框的最小值、最大值、步长。
    pub fn lim(mut self, lo: f64, hi: f64, step: f64) -> Self {
        self.lo = lo as f32;
        self.hi = hi as f32;
        self.step = step as f32;
        self
    }
    pub fn step(mut self, v: f64) -> Self {
        self.step = v as f32;
        self
    }
    /// 等宽字体（`txt`、`area`）。
    pub fn mono(mut self) -> Self {
        self.style = 1;
        self
    }
    /// 每次改动都立即送出（`oninput`），不等失焦。
    pub fn live(mut self) -> Self {
        self.on = true;
        self
    }
}

fn c(kind: i32, id: &str) -> C {
    C { kind, id: id.into(), s: 1.0, lo: -1e9, hi: 1e9, step: 1.0, ..Default::default() }
}

pub fn gap() -> C {
    C { s: 1.0, ..Default::default() }
}
pub fn lbl(t: impl Into<String>) -> C {
    C { text: t.into(), s: 0.0, ..c(1, "") }
}
pub fn btn(id: &str, t: impl Into<String>) -> C {
    C { text: t.into(), s: 0.0, ..c(2, id) }
}
pub fn numf(id: &str, label: &str, v: f64) -> C {
    C { label: label.into(), text: crate::js::show(v), ..c(3, id) }
}
pub fn nums(id: &str, label: &str, v: impl Into<String>) -> C {
    C { label: label.into(), text: v.into(), ..c(3, id) }
}
pub fn txt(id: &str, label: &str, v: impl Into<String>) -> C {
    C { label: label.into(), text: v.into(), ..c(4, id) }
}
/// 密码框：输入的字显示成圆点。
pub fn secret(id: &str, label: &str, v: impl Into<String>) -> C {
    C { style: 2, ..txt(id, label, v) }
}
pub fn sel<S: ToString>(id: &str, label: &str, opts: &[S], index: usize) -> C {
    C { label: label.into(), opts: opts.iter().map(S::to_string).collect(), index: index as i32, ..c(5, id) }
}
pub fn seg<S: ToString>(id: &str, label: &str, opts: &[S], index: usize) -> C {
    C { kind: 6, ..sel(id, label, opts, index) }
}
pub fn chk(id: &str, t: &str, on: bool) -> C {
    C { text: t.into(), on, s: 0.0, ..c(7, id) }
}
/// 管着一整片设置的总开关，`note` 是右边的小字。
pub fn switch(id: &str, t: &str, on: bool, note: &str) -> C {
    C { text: t.into(), on, tip: note.into(), s: 1.0, ..c(28, id) }
}
pub fn range(id: &str, label: &str, v: f64, lo: f64, hi: f64) -> C {
    C { label: label.into(), num: v as f32, lo: lo as f32, hi: hi as f32, ..c(8, id) }
}
pub fn fonts(id: &str, label: &str, tags: Vec<String>, t: &str) -> C {
    C { label: label.into(), opts: tags, text: t.into(), ..c(9, id) }
}
pub fn area(id: &str, label: &str, v: impl Into<String>, rows: f32, ph: &str) -> C {
    C { label: label.into(), text: v.into(), num: rows, tip: ph.into(), ..c(10, id) }
}
/// 浅底说明条（`.status-note`）。
pub fn note(t: impl Into<String>) -> C {
    C { text: t.into(), ..c(11, "") }
}
/// 一段文字，样式号见 `form.slint`。
pub fn para(t: impl Into<String>, style: i32) -> C {
    C { text: t.into(), style, ..c(12, "") }
}
pub fn tile(id: &str, t: &str, ico: &'static str) -> C {
    C { text: t.into(), icon: ico, ..c(13, id) }
}
pub fn segmini<S: ToString>(id: &str, opts: &[S], index: usize) -> C {
    C { kind: 15, s: 0.0, ..sel(id, "", opts, index) }
}
pub fn tabs<S: ToString>(id: &str, opts: &[S], index: usize) -> C {
    C { kind: 17, ..sel(id, "", opts, index) }
}
pub fn chips(id: &str, opts: Vec<String>, miss: Vec<bool>) -> C {
    C { opts, flags: miss, ..c(16, id) }
}
/// 标题加说明的小卡片；`mono` 时标题用等宽字。
pub fn info(title: &str, t: impl Into<String>, mono: bool) -> C {
    C { label: title.into(), text: t.into(), style: mono as i32, ..c(18, "") }
}
/// 圆角小标签（`.font-tag`）。
pub fn tag(t: impl Into<String>) -> C {
    C { text: t.into(), s: 0.0, ..c(20, "") }
}
/// 进度条，0–100。
pub fn bar(pct: f64) -> C {
    C { num: pct as f32, ..c(21, "") }
}
/// 大号数值小卡片（`.stat-box`）。
pub fn stat(k: &str, v: impl Into<String>, accent: bool) -> C {
    C { label: k.into(), text: v.into(), style: accent as i32, ..c(22, "") }
}
/// 可交互画布，高 `h` 像素；内容由 [`crate::board`] 送。
pub fn board(h: f32, black: bool) -> C {
    C { num: h, style: black as i32, ..c(23, "") }
}
/// 点开有几项可选的按钮。
pub fn drop_btn(id: &str, t: &str, opts: &[&str]) -> C {
    C { text: t.into(), icon: "chevronDown", s: 0.0, opts: opts.iter().map(|s| s.to_string()).collect(), ..c(24, id) }
}
/// 可滚动表格，最高 `h` 像素；内容由 [`crate::board`] 送。
pub fn table(h: f32) -> C {
    C { num: h, ..c(25, "") }
}
/// 文件列表里的一行。
pub fn file(id: &str, name: &str, ico: &'static str, size: String, sel: bool) -> C {
    C { text: name.into(), tip: size, icon: ico, on: sel, ..c(26, id) }
}
/// 图例：一小段颜色加文字，`i` 为颜色号。
pub fn legend(i: i32, t: &str) -> C {
    C { text: t.into(), index: i, s: 0.0, ..c(27, "") }
}

#[derive(Clone, PartialEq, Default, Debug)]
pub struct Row {
    pub cells: Vec<C>,
    pub gap: f32,
    pub pad: f32,
}

pub fn row(cells: Vec<C>) -> Row {
    Row { cells, gap: 7.0, pad: 1.0 }
}
pub fn rowg(gap: f32, cells: Vec<C>) -> Row {
    Row { cells, gap, pad: 1.0 }
}
impl Row {
    /// 和上一行的距离在 7 之外再加 `v`。
    pub fn pad(mut self, v: f32) -> Self {
        self.pad = v;
        self
    }
}
/// `.field-grid`：按列数折行，列间 8、行间 7。
pub fn grid(cols: usize, cells: Vec<C>) -> Vec<Row> {
    cells
        .chunks(cols)
        .enumerate()
        .map(|(i, ch)| {
            let mut cells = ch.to_vec();
            cells.resize_with(cols, gap);
            Row { cells, gap: 8.0, pad: if i == 0 { 1.0 } else { 0.0 } }
        })
        .collect()
}

#[derive(Clone, PartialEq, Default, Debug)]
pub struct Card {
    /// 0 卡片；1 不带框；2 图层列表（条目多时在卡内滚动）；3 带框且内容多时在卡内滚动；4 固定高的文件列表。
    pub kind: i32,
    pub title: String,
    pub icon: &'static str,
    pub head: Vec<C>,
    pub rows: Vec<Row>,
}

pub fn card(title: &str, head: Vec<C>, rows: Vec<Row>) -> Card {
    Card { title: title.into(), head, rows, ..Default::default() }
}
pub fn plain(rows: Vec<Row>) -> Card {
    Card { kind: 1, rows, ..Default::default() }
}

fn strs(v: &[String]) -> ModelRc<SharedString> {
    if v.is_empty() {
        return ModelRc::default();
    }
    ModelRc::new(VecModel::from(v.iter().map(SharedString::from).collect::<Vec<_>>()))
}

/// 转成界面用的控件，`prefix` 区分侧栏和各层弹窗的动作。
fn cell(x: &C, prefix: &str) -> Cell {
    Cell {
        kind: x.kind,
        id: if x.id.is_empty() { SharedString::new() } else { format!("{prefix}{}", x.id).into() },
        label: (&x.label).into(),
        text: (&x.text).into(),
        tip: (&x.tip).into(),
        icon: icon(x.icon),
        ico: x.ico,
        style: x.style,
        size: x.size,
        w: x.w,
        s: x.s,
        off: x.off,
        dim: x.dim,
        on: x.on,
        opts: strs(&x.opts),
        flags: if x.flags.is_empty() { ModelRc::default() } else { ModelRc::new(VecModel::from(x.flags.clone())) },
        index: x.index,
        lo: x.lo,
        hi: x.hi,
        step: x.step,
        num: x.num,
    }
}

type Cells = Rc<VecModel<Cell>>;

struct Live {
    head: Cells,
    rows: Vec<Cells>,
    rows_model: ModelRc<FRow>,
}

/// 一份表单和界面模型的对应关系。
pub struct FormSync {
    prefix: String,
    pub model: Rc<VecModel<FCard>>,
    cur: Vec<Card>,
    live: Vec<Live>,
}

fn same_cells(a: &[C], b: &[C]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.kind == y.kind && x.id == y.id)
}

fn same_shape(a: &Card, b: &Card) -> bool {
    a.kind == b.kind
        && a.title.is_empty() == b.title.is_empty()
        && same_cells(&a.head, &b.head)
        && a.rows.len() == b.rows.len()
        && a.rows.iter().zip(&b.rows).all(|(x, y)| x.gap == y.gap && x.pad == y.pad && same_cells(&x.cells, &y.cells))
}

impl FormSync {
    pub fn new(prefix: &str) -> Self {
        FormSync { prefix: prefix.into(), model: Rc::new(VecModel::default()), cur: Vec::new(), live: Vec::new() }
    }

    fn cells(&self, v: &[C]) -> Cells {
        Rc::new(VecModel::from(v.iter().map(|x| cell(x, &self.prefix)).collect::<Vec<_>>()))
    }

    fn patch(&self, m: &Cells, old: &[C], new: &[C]) {
        for (i, (a, b)) in old.iter().zip(new).enumerate() {
            if a != b {
                m.set_row_data(i, cell(b, &self.prefix));
            }
        }
    }

    fn fcard(d: &Card, l: &Live) -> FCard {
        FCard {
            kind: d.kind,
            title: (&d.title).into(),
            icon: icon(d.icon),
            has_icon: !d.icon.is_empty(),
            head: l.head.clone().into(),
            rows: l.rows_model.clone(),
        }
    }

    /// 第一张卡片的第一行（弹窗按钮区用）。
    pub fn first_row(&self) -> FRow {
        self.model.row_data(0).and_then(|c| c.rows.row_data(0)).unwrap_or_default()
    }

    /// 换成新内容：外形没变的卡片只更新变了的控件，变了的整张重建。
    pub fn update(&mut self, new: Vec<Card>) {
        for (i, d) in new.iter().enumerate() {
            if let Some(old) = self.cur.get(i) {
                if old == d {
                    continue;
                }
                if same_shape(old, d) {
                    let l = &self.live[i];
                    self.patch(&l.head, &old.head, &d.head);
                    for (m, (a, b)) in l.rows.iter().zip(old.rows.iter().zip(&d.rows)) {
                        self.patch(m, &a.cells, &b.cells);
                    }
                    if old.title != d.title || old.icon != d.icon {
                        self.model.set_row_data(i, Self::fcard(d, l));
                    }
                    continue;
                }
            }
            let rows: Vec<Cells> = d.rows.iter().map(|r| self.cells(&r.cells)).collect();
            let fr: Vec<FRow> = d
                .rows
                .iter()
                .zip(&rows)
                .map(|(r, m)| FRow { cells: m.clone().into(), gap: r.gap, pad: r.pad })
                .collect();
            let l = Live { head: self.cells(&d.head), rows, rows_model: ModelRc::new(VecModel::from(fr)) };
            let fc = Self::fcard(d, &l);
            if i < self.live.len() {
                self.live[i] = l;
                self.model.set_row_data(i, fc);
            } else {
                self.live.push(l);
                self.model.push(fc);
            }
        }
        while self.model.row_count() > new.len() {
            self.model.remove(new.len());
            self.live.pop();
        }
        self.cur = new;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 下拉列表一关就销毁，关掉之后写的语句会悄悄不执行：`close()` 必须是最后一句。
    #[test]
    fn nothing_runs_after_a_popup_closes() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        let mut seen = 0;
        for f in std::fs::read_dir(dir).unwrap() {
            let f = f.unwrap().path();
            if f.extension().is_none_or(|x| x != "slint") {
                continue;
            }
            let text = std::fs::read_to_string(&f).unwrap();
            for (at, _) in text.match_indices("pop.close();") {
                seen += 1;
                let rest = text[at + "pop.close();".len()..].trim_start();
                assert!(rest.starts_with('}'), "{}：pop.close() 后面还有语句：{}", f.display(), rest.lines().next().unwrap_or(""));
            }
        }
        assert!(seen >= 2, "没找到下拉列表，检查写法是不是改了");
    }

    #[test]
    fn unchanged_shape_keeps_models() {
        let mut f = FormSync::new("s.");
        let mk = |v: f64| vec![card("甲", vec![], grid(2, vec![numf("a", "宽", v), numf("b", "高", 2.0), numf("c", "行", 3.0)]))];
        f.update(mk(1.0));
        let before = f.live[0].rows[0].clone();
        assert_eq!(before.row_data(0).unwrap().id, "s.a");
        f.update(mk(9.0));
        assert!(Rc::ptr_eq(&before, &f.live[0].rows[0]), "只改数值不能重建整张卡");
        assert_eq!(before.row_data(0).unwrap().text, "9");
        assert_eq!(f.live[0].rows[1].row_count(), 2, "末行补空格子对齐列宽");
        f.update(vec![card("甲", vec![], vec![row(vec![btn("x", "点")])]), plain(vec![])]);
        assert_eq!(f.model.row_count(), 2);
        f.update(vec![]);
        assert_eq!((f.model.row_count(), f.live.len()), (0, 0));
    }

    #[test]
    fn every_icon_loads() {
        for (n, b) in ICONS {
            assert!(Image::load_from_svg_data(b).is_ok(), "{n}");
        }
    }
}
