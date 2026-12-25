//! 书写快慢三档：设备栏的切换和数值设置窗。

use crate::app::{app, ok};
use crate::dialogs::Vals;
use crate::dlg::{self, Dialog, View};
use crate::form::{btn, card, gap, grid, nums, para, plain, row, seg};
use crate::js::{int_or, J};
use crate::rt::{call, spawn};
use crate::D;
use bh_desk::tempo::{Ratio, Tempo, TempoView};
use serde_json::json;
use slint::ComponentHandle;
use std::cell::RefCell;
use std::rc::Rc;

pub const NAMES: [&str; 3] = ["静音", "推荐", "狂速"];

fn current() -> i32 {
    let a = app();
    let st = a.st.borrow();
    st.profile.get("settings").and_then(|s| s.get("tempo")).and_then(|t| t.get("cur")).and_then(|v| v.as_i64()).map_or(1, |c| c.clamp(0, 2) as i32)
}

/// 配置换了之后让三档显示对上。
pub fn sync() {
    app().ui.global::<D>().set_tempo(current());
    crate::tip::sync();
}

/// 换好了，界面跟上。
fn show(v: TempoView) {
    let a = app();
    {
        let mut st = a.st.borrow_mut();
        if let Some(s) = st.profile.get_mut("settings") {
            s.put("tempo", v.stored.clone());
        }
        st.est = v.est[v.tempo.cur];
    }
    sync();
    let d = a.ui.global::<D>();
    if d.get_streaming() {
        let n = NAMES[v.tempo.cur];
        // 写着的时候改不了机器的加速度
        let next = v.acc && [v.tempo.quiet, Default::default(), v.tempo.fast][v.tempo.cur].acc != 100.0;
        a.toast(&match (v.live, next) {
            (true, false) => format!("已换到「{n}」，马上生效"),
            (true, true) => format!("已换到「{n}」：速度马上变，加速度从下一页起生效"),
            _ => format!("已换到「{n}」，这台机器从下一页起生效"),
        });
    } else {
        d.set_eta(slint::format!("预计用时 {}", crate::app::fmt_sec(v.est[v.tempo.cur])));
    }
}

pub fn pick(i: i64) {
    let page = app().st.borrow().page;
    spawn(async move {
        if let Some(v) = ok(call(move |s| bh_desk::tempo::pick(s, i.clamp(0, 2) as usize, page)).await) {
            show(v);
        }
    });
}

struct Set {
    v: Vals,
    view: RefCell<TempoView>,
}

const KEYS: [(&str, &str); 5] = [("feed", "书写速度 (%)"), ("jog", "空走速度 (%)"), ("pen", "抬落笔速度 (%)"), ("wait", "抬落笔等待 (%)"), ("acc", "机器加速度 (%)")];

impl Set {
    fn tempo(&self) -> Tempo {
        let r = |p: &str, d: Ratio| {
            let n = |k: &str, d: f32| self.v.n(&format!("{p}{k}"), d as f64) as f32;
            Ratio { feed: n("feed", d.feed), jog: n("jog", d.jog), pen: n("pen", d.pen), wait: n("wait", d.wait), acc: n("acc", d.acc) }
        };
        let d = self.view.borrow().tempo;
        Tempo { cur: self.v.i("cur", 1) as usize, quiet: r("q", d.quiet), fast: r("f", d.fast) }
    }
}

fn values(t: &Tempo) -> serde_json::Value {
    let mut v = json!({"cur":t.cur});
    for (p, r) in [("q", t.quiet), ("f", t.fast)] {
        for (k, x) in [("feed", r.feed), ("jog", r.jog), ("pen", r.pen), ("wait", r.wait), ("acc", r.acc)] {
            v.put(&format!("{p}{k}"), x);
        }
    }
    v
}

impl Dialog for Set {
    fn view(&self) -> View {
        let w = self.view.borrow();
        let side = |i: usize, p: &str, why: &str| {
            let cells = KEYS.iter().filter(|k| (k.0 != "pen" || w.pen) && (k.0 != "acc" || w.acc)).map(|k| {
                let id = format!("{p}{}", k.0);
                nums(&id, k.1, self.v.s(&id)).step(5.0).live()
            });
            let [f, j] = w.speeds[i];
            let mut rows = vec![row(vec![para(format!("{why}书写 {f}、空走 {j} 毫米/分，当前页约 {}。", crate::app::fmt_sec(w.est[i])), 0)])];
            rows.extend(grid(3 + usize::from(w.pen) + usize::from(w.acc), cells.collect()));
            card(NAMES[i], vec![], rows)
        };
        let [f, j] = w.speeds[1];
        let live = if w.live { "书写中换档会马上变速。空走只能调慢，不能超过机器自己的最高速度。" } else { "这种机器书写中换档，从下一页起生效。" };
        let acc = if w.acc { "笔画都很短，机器往往还没加到最高速度就要拐弯，所以想快主要靠加速度：写之前临时改机器的加速度，写完自动改回；写着的时候换档，加速度从下一页起生效。" } else { "" };
        View {
            title: "书写快慢".into(),
            // 改过了：点窗外、按 Esc 别把改的丢了
            protect: self.v.mark() != Vals::new(values(&w.tempo)).mark(),
            cards: vec![
                plain(vec![row(vec![crate::form::C { s: 0.0, ..para("现在用", 0) }, seg("cur", "", &NAMES, self.v.i("cur", 1) as usize).w(240.0), gap()])]),
                side(0, "q", "声音小，适合夜里写。"),
                card(NAMES[1], vec![], vec![row(vec![para(format!("就是机器设置里填的速度：书写 {f}、空走 {j} 毫米/分，当前页约 {}。", crate::app::fmt_sec(w.est[1])), 0)])]),
                side(2, "f", "赶时间用；太快会丢步（字错位）或线条发抖，先拿废纸试，不行就把加速度调低。"),
                plain(vec![row(vec![para(format!("百分比都是和「推荐」比。{live}{acc}"), 0)])]),
            ],
            foot: vec![btn("reset", "恢复默认"), btn("cancel", "取消"), btn("ok", "保存").st(1)],
            ..Default::default()
        }
    }

    fn act(self: Rc<Self>, id: &str, v: &str) {
        match id {
            "reset" => {
                let cur = self.v.i("cur", 1) as usize;
                let d = self.view.borrow().defaults;
                self.v.reset(values(&Tempo { cur, ..d }));
            }
            "ok" => spawn(async move {
                let (t, page) = (self.tempo(), app().st.borrow().page);
                if let Some(v) = ok(call(move |s| bh_desk::tempo::set_tempo(s, t, page)).await) {
                    show(v);
                    dlg::close(&self);
                }
            }),
            "cur" => self.v.set("cur", int_or(v, 1)),
            "cancel" => dlg::close(&self),
            _ => self.v.set(id, v),
        }
    }
}

pub fn open() {
    spawn(async {
        let page = app().st.borrow().page;
        if let Some(v) = ok(call(move |s| bh_desk::tempo::tempo_view(s, page)).await) {
            dlg::open(Rc::new(Set { v: Vals::new(values(&v.tempo)), view: RefCell::new(v) }));
        }
    });
}
