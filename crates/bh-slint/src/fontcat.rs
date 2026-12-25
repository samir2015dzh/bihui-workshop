//! 手写字体画廊：挑字体、配权重、试写，以及导入 / 删除 `.gfont`。

use crate::app::{app, ok};
use crate::dlg::{self, Dialog, View};
use crate::form::{btn, chk, para, plain, rowg, segmini, tag, txt};
use crate::js::{int_or, J};
use crate::painter::polys_to_cmds;
use crate::rt::{call, pick_open_many, sleep, spawn};
use crate::FontCard;
use bh_desk::commands_ext as ext;
use bh_desk::FontCatalogItem;
use slint::{Model, ModelRc, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

const CATS: [&str; 5] = ["ALL", "6900字", "3500字", "2500字", "英文"];
const LIVE_TEXT: &str = "笔绘工坊 春风十里 2026";

type Done = Box<dyn FnOnce(Vec<String>, Vec<i64>)>;
/// 一张笔迹小样：路径、视框宽、视框高。
type Sample = (SharedString, f32, f32);

struct Cat {
    single: bool,
    manage: bool,
    /// 已选字体和权重，按选中先后排。
    sel: RefCell<Vec<(String, i64)>>,
    official: Cell<bool>,
    cat: Cell<usize>,
    query: RefCell<String>,
    live: RefCell<String>,
    seq: Cell<u64>,
    samples: RefCell<HashMap<String, Sample>>,
    model: Rc<VecModel<FontCard>>,
    done: RefCell<Option<Done>>,
}

/// 把笔迹平移到居中的视框里；很小的字不放满（照 `drawPolysOnCanvas`）。
pub fn fit_sample(polys: &[Vec<[f32; 2]>], w: f32, h: f32) -> Sample {
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for [x, y] in polys.iter().flatten() {
        (x0, y0, x1, y1) = (x0.min(*x), y0.min(*y), x1.max(*x), y1.max(*y));
    }
    if x0 > x1 {
        return (SharedString::default(), 1.0, 1.0);
    }
    let some = |v: f32| if v == 0.0 { 1.0 } else { v };
    let sw = (x1 - x0).max(1.0).max(some(w) * 0.35);
    let sh = (y1 - y0).max(1.0).max(some(h) * 0.5);
    let (ox, oy) = ((sw - x1 + x0) * 0.5 - x0, (sh - y1 + y0) * 0.5 - y0);
    let moved: Vec<Vec<[f32; 2]>> = polys.iter().map(|p| p.iter().map(|[x, y]| [x + ox, y + oy]).collect()).collect();
    (polys_to_cmds(&moved), sw, sh)
}

fn is_official(x: &FontCatalogItem) -> bool {
    x.maker.eq_ignore_ascii_case("bihui")
}

impl Cat {
    fn card(&self, x: &FontCatalogItem, weight: Option<i64>) -> FontCard {
        let mut samples = self.samples.borrow_mut();
        let s = samples
            .entry(x.file_name.clone())
            .or_insert_with(|| fit_sample(&x.sample_polylines, x.sample_width, x.sample_height))
            .clone();
        let mut badge = x.kind_label.clone();
        if x.glyph_count > 0 {
            badge += &format!(" {}", x.glyph_count);
        }
        if !x.version.is_empty() {
            badge += &format!(" {}", x.version);
        }
        let stem = x.file_name.strip_suffix(".gfont").unwrap_or(&x.file_name);
        FontCard {
            file: (&x.file_name).into(),
            name: (&x.display_name).into(),
            badge: badge.into(),
            desc: (&x.description).into(),
            foot: if x.author.is_empty() { stem.into() } else { format!("作者: {}", x.author).into() },
            sel: weight.is_some(),
            weight: weight.unwrap_or(20).to_string().into(),
            cmds: s.0,
            sw: s.1,
            sh: s.2,
        }
    }

    /// 按筛选条件重排卡片；名单没变时只改有变化的那几张，正在填的权重框不会丢焦点。
    fn render(&self) {
        let a = app();
        let st = a.st.borrow();
        let sel = self.sel.borrow();
        let q = self.query.borrow().trim().to_lowercase();
        let want = CATS[self.cat.get().min(4)];
        let cards: Vec<FontCard> = st
            .catalog
            .iter()
            .filter_map(|x| {
                let w = sel.iter().find(|s| s.0 == x.file_name).map(|s| s.1);
                if (self.official.get() && !is_official(x) && w.is_none()) || (want != "ALL" && x.kind_label != want) {
                    return None;
                }
                let hit = |s: &str| s.to_lowercase().contains(&q);
                (q.is_empty() || hit(&x.display_name) || hit(&x.file_name) || hit(&x.author)).then(|| self.card(x, w))
            })
            .collect();
        let same = cards.len() == self.model.row_count() && self.model.iter().zip(&cards).all(|(a, b)| a.file == b.file);
        if same {
            for (i, c) in cards.into_iter().enumerate() {
                if self.model.row_data(i).as_ref() != Some(&c) {
                    self.model.set_row_data(i, c);
                }
            }
        } else {
            self.model.set_vec(cards);
        }
        a.ui.set_font_empty(if st.catalog.is_empty() {
            "未检测到手写字库 (.gfont)".into()
        } else {
            "未找到匹配的字体（可取消「仅官方字库」查看全部）".into()
        });
    }

    /// 停手 90 毫秒后重画试写那一行。
    fn rewrite(self: &Rc<Self>) {
        let me = self.clone();
        let seq = self.seq.get() + 1;
        self.seq.set(seq);
        spawn(async move {
            sleep(90).await;
            if me.seq.get() != seq {
                return;
            }
            let (f, c): (Vec<String>, Vec<i32>) = me.sel.borrow().iter().map(|(f, c)| (f.clone(), *c as i32)).unzip();
            let text = me.live.borrow().clone();
            if let Ok(r) = call(move |s| bh_desk::preview_font_text(s, f, c, text)).await {
                if me.seq.get() == seq {
                    let (cmds, w, h) = fit_sample(&r.polylines_mm, r.width_mm, r.height_mm);
                    let ui = &app().ui;
                    ui.set_live_w(w);
                    ui.set_live_h(h);
                    ui.set_live_cmds(cmds);
                }
            }
        });
    }

    async fn mutated(self: &Rc<Self>, fonts: Vec<String>) {
        let a = app();
        a.clone().load_catalog().await;
        {
            let st = a.st.borrow();
            let mut sel = self.sel.borrow_mut();
            sel.retain(|s| st.catalog.iter().any(|x| x.file_name == s.0));
            if sel.is_empty() {
                sel.extend(st.catalog.first().map(|x| (x.file_name.clone(), 20)));
            }
        }
        self.samples.borrow_mut().clear();
        a.fonts_reloaded(fonts);
        self.render();
        self.rewrite();
    }

    async fn import(self: Rc<Self>) {
        let files = pick_open_many("选择要导入的 .gfont 字体文件（可多选）", &["gfont"], None).await;
        if files.is_empty() {
            return;
        }
        let f = files.clone();
        let Some(mut r) = ok(call(move |s| ext::import_gfont_files(s, f, false)).await) else { return };
        if !r.skipped_conflicts.is_empty() {
            let msg = format!("以下字体已存在：\n{}\n是否覆盖同名文件？（原来的会留一份 .bak 备份在字体目录里）", r.skipped_conflicts.join("、"));
            if dlg::confirm_with("覆盖同名字体", &msg, "覆盖", "取消", true).await {
                match ok(call(move |s| ext::import_gfont_files(s, files, true)).await) {
                    Some(x) => r = x,
                    None => return,
                }
            } else if r.imported == 0 {
                return app().toast("没有导入：同名字体保留原来的");
            }
        }
        self.official.set(false);
        let n = r.imported;
        self.mutated(r.fonts).await;
        app().toast(&format!("成功导入 {n} 款手写字体"));
    }

    async fn delete(self: Rc<Self>, file: String) {
        let a = app();
        let name = a.st.borrow().font_name(&file);
        if !dlg::confirm_with("删除字体", &format!("确定从字库目录永久删除「{name} ({file})」吗？删除后无法恢复。"), "删除", "取消", true).await {
            return;
        }
        if let Some(r) = ok(call(move |s| ext::delete_gfont_file(s, file)).await) {
            self.mutated(r.fonts).await;
            a.toast(&format!("已删除字体：{name}"));
        }
    }

    fn pick(self: &Rc<Self>, file: &str) {
        {
            let mut sel = self.sel.borrow_mut();
            if self.single {
                *sel = vec![(file.into(), 20)];
            } else if let Some(i) = sel.iter().position(|s| s.0 == file) {
                if sel.len() > 1 {
                    sel.remove(i);
                }
            } else if sel.len() >= 5 {
                return app().toast("最多选择5个字体");
            } else {
                sel.push((file.into(), 20));
            }
        }
        self.render();
        self.rewrite();
    }

    async fn apply(self: Rc<Self>) {
        let (f, c): (Vec<String>, Vec<i64>) = self.sel.borrow().iter().cloned().unzip();
        if f.is_empty() {
            return app().toast("请至少选择 1 款字体");
        }
        if !self.single {
            let (ff, cc) = (f.clone(), c.iter().map(|x| *x as i32).collect());
            match call(move |s| ext::save_fonts_dialog_data(s, ff, cc)).await {
                Ok(_) => {
                    if let Some(d) = app().st.borrow_mut().profile.get_mut("fontsDialog").filter(|d| d.is_object()) {
                        d.put("fontsName", f.clone());
                        d.put("chance", c.clone());
                    }
                }
                // 没存上就别关、别说存好了；只是给某个元素选字体的，选的照样用上
                Err(e) => {
                    app().toast(&format!("默认字体没存上：{e}"));
                    if self.manage {
                        return;
                    }
                }
            }
        }
        let done = self.done.borrow_mut().take();
        dlg::close(&self);
        if let Some(done) = done {
            done(f, c);
        }
    }
}

impl Dialog for Cat {
    fn view(&self) -> View {
        let total = app().st.borrow().catalog.len();
        let cats = [format!("全部 ({total})"), CATS[1].into(), CATS[2].into(), CATS[3].into(), CATS[4].into()];
        let max = if self.single { 1 } else { 5 };
        View {
            title: if self.manage {
                "字体管理（导入 / 删除 / 默认字体组合）".into()
            } else if self.single {
                "选择书写字体".into()
            } else {
                "手写字体真迹库与多字体混排（最多 5 款）".into()
            },
            wide: true,
            kind: 1,
            cards: vec![
                plain(vec![rowg(
                    8.0,
                    vec![
                        txt("search", "", &*self.query.borrow()).live().tip("搜索字体名 / 文件名 / 作者...").ico("search", 14.0),
                        segmini("cat", &cats, self.cat.get()),
                        chk("official", "仅本软件字库", self.official.get())
                            .xs()
                            .tip("只列出本软件制作或转换的字库（出品方标识为 bihui）"),
                        btn("import", "导入 .gfont").xs().st(2).ico("folderOpen", 12.0),
                        tag(format!("已选 {} / {max} 款", self.sel.borrow().len())),
                    ],
                )]),
                plain(vec![rowg(0.0, vec![para("提示：权重设为 0 时平时不参与随机抽取，仅在其他已选字体缺字时作为替补字库兜底。", 5)])]),
            ],
            foot: vec![
                btn("cancel", if self.manage { "关闭" } else { "取消" }),
                btn("apply", if self.manage { "保存为默认混排字体" } else { "应用所选字体" }).st(1),
            ],
            ..Default::default()
        }
    }

    fn act(self: Rc<Self>, id: &str, v: &str) {
        if let Some(f) = id.strip_prefix("fc-w.") {
            if let Some(s) = self.sel.borrow_mut().iter_mut().find(|s| s.0 == f) {
                s.1 = int_or(v, 0).max(0);
            }
            return self.rewrite();
        }
        match id {
            "search" => {
                *self.query.borrow_mut() = v.into();
                self.render();
            }
            "cat" => {
                self.cat.set(int_or(v, 0).clamp(0, 4) as usize);
                self.render();
            }
            "official" => {
                self.official.set(v == "1");
                self.render();
            }
            "import" => spawn(self.import()),
            "fc-card" => self.pick(v),
            "fc-del" => {
                if app().st.borrow().catalog.len() > 1 {
                    spawn(self.delete(v.into()));
                } else {
                    app().toast("至少要留一款字体");
                }
            }
            "fc-live" => {
                *self.live.borrow_mut() = v.into();
                self.rewrite();
            }
            "cancel" => dlg::close(&self),
            "apply" => spawn(self.apply()),
            _ => {}
        }
    }

    fn closed(self: Rc<Self>) {
        self.seq.set(self.seq.get() + 1);
    }
}

fn show(f: Vec<String>, c: Vec<i64>, single: bool, manage: bool, done: Done) {
    let a = app();
    let (f, c) = if f.is_empty() {
        let st = a.st.borrow();
        let f = st.eff_fonts(&[]);
        let c = st.eff_chances(&f, &[]);
        (f, c)
    } else {
        (f, c)
    };
    let max = if single { 1 } else { 5 };
    let sel = f.into_iter().enumerate().take(max).map(|(i, f)| (f, c.get(i).copied().unwrap_or(20).max(0))).collect();
    let d = Rc::new(Cat {
        single,
        manage,
        sel: RefCell::new(sel),
        official: Cell::new(false),
        cat: Cell::new(0),
        query: RefCell::default(),
        live: RefCell::new(LIVE_TEXT.into()),
        seq: Cell::new(0),
        samples: RefCell::default(),
        model: Rc::new(VecModel::default()),
        done: RefCell::new(Some(done)),
    });
    d.render();
    a.ui.set_fonts(ModelRc::from(d.model.clone()));
    a.ui.set_font_single(single);
    a.ui.set_live_cmds(SharedString::default());
    d.rewrite();
    dlg::open(d);
}

pub fn open(f: Vec<String>, c: Vec<i64>, single: bool, done: impl FnOnce(Vec<String>, Vec<i64>) + 'static) {
    show(f, c, single, false, Box::new(done));
}

/// 菜单「字体管理」。
pub fn manage() {
    show(vec![], vec![], false, true, Box::new(|_, _| app().toast("已保存默认混排字体")));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_is_centred() {
        let (cmds, w, h) = fit_sample(&[vec![[10.0, 10.0], [12.0, 10.0]]], 0.0, 0.0);
        assert_eq!((w, h), (2.0, 1.0));
        assert!(cmds.starts_with("M0"), "{cmds}");
        assert!(fit_sample(&[], 5.0, 5.0).0.is_empty());
    }
}
