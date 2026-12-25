//! 笔锋设置窗口：示范字、五种现成笔锋、三段滑杆、深度和速度曲线。

use crate::app::{app, ok};
use crate::board;
use crate::dlg::{self, CvEv, Dialog, View};
use crate::form::*;
use crate::js::{from, js, num_or, show, J};
use crate::painter::{rgba, Painter};
use crate::rt::{call, spawn};
use bh_desk::tip::{self, At, Part, TipSet, PRESETS};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const SEGS: [&str; 3] = ["起笔", "行笔", "收笔"];
/// 左边示范字占的宽度。
const LEFT: f32 = 250.0;

struct Win {
    t: Cell<TipSet>,
    /// 落笔、抬笔位置，或者不能用的原因。
    lift: Result<(f32, f32), &'static str>,
    glyph: RefCell<Vec<Vec<(f32, f32)>>>,
    size: Cell<(f32, f32)>,
}

pub fn current() -> TipSet {
    let a = app();
    let st = a.st.borrow();
    st.profile.get("settings").and_then(|s| s.get("tip")).and_then(|v| from(v.clone()).ok()).unwrap_or_default()
}

fn part(t: &mut TipSet, i: usize) -> &mut Part {
    match i {
        0 => &mut t.start,
        1 => &mut t.mid,
        _ => &mut t.end,
    }
}

impl Win {
    fn travel(&self) -> f32 {
        self.lift.map_or(5.0, |l| (l.0 - l.1).abs())
    }

    /// 能用但没打开：下面的设置都不起作用，整片变灰。机器用不了的时候只能看效果，不变灰。
    fn gray(&self) -> bool {
        self.lift.is_ok() && !self.t.get().on
    }

    /// 线宽：越深越粗。
    fn thick(dz: f32) -> f32 {
        (1.0 + dz * 1.15).clamp(0.22, 2.2)
    }

    fn paint(&self) {
        let (w, h) = self.size.get();
        let t = self.t.get().tip();
        let mut c = board::colors();
        // 没打开：示范字和曲线都变灰
        let gray = self.gray();
        if gray {
            c.ink = c.line;
        }
        let mut p = Painter::new(w, h);
        p.fill_color(c.paper);
        p.fill_rect(0.0, 0.0, w, h);
        p.round_caps();

        // 示范字
        let g = self.glyph.borrow();
        let all = || g.iter().flatten();
        let (x0, x1) = all().fold((f32::MAX, f32::MIN), |a, p| (a.0.min(p.0), a.1.max(p.0)));
        let (y0, y1) = all().fold((f32::MAX, f32::MIN), |a, p| (a.0.min(p.1), a.1.max(p.1)));
        if x1 > x0 {
            let z = ((LEFT - 60.0) / (x1 - x0)).min((h - 50.0) / (y1 - y0).max(0.1));
            let (ox, oy) = ((LEFT - (x1 - x0) * z) / 2.0 - x0 * z, (h - (y1 - y0) * z) / 2.0 - y0 * z);
            p.stroke_color(c.ink);
            for s in g.iter() {
                let mut v = tip::shape(&t, s, self.travel());
                if v.is_empty() {
                    v = s.iter().map(|q| (q.0, q.1, At { s: 0.0, dz: 0.0, speed: 100.0 })).collect();
                }
                for k in v.windows(2) {
                    p.width(5.2 * Self::thick((k[0].2.dz + k[1].2.dz) / 2.0));
                    p.begin();
                    p.move_to(ox + k[0].0 * z, oy + k[0].1 * z);
                    p.line_to(ox + k[1].0 * z, oy + k[1].1 * z);
                    p.stroke();
                }
            }
        }
        p.stroke_color(c.line);
        p.width(1.0);
        p.begin();
        p.move_to(LEFT, 12.0);
        p.line_to(LEFT, h - 12.0);
        p.stroke();

        // 右边三行：示意、深度、速度；长度按一笔 8 毫米算
        let stops = t.stops(8.0, self.travel());
        let (l, r) = (LEFT + 70.0, w - 24.0);
        let x = |s: f32| l + (r - l) * s;
        let (a, b) = (self.t.get().start[2].clamp(0.0, 100.0) / 100.0, self.t.get().end[2].clamp(0.0, 100.0) / 100.0);
        let k = if a + b > 1.0 { 1.0 / (a + b) } else { 1.0 };
        let cut = [0.0, a * k, 1.0 - b * k, 1.0];
        let tint = if gray { [rgba(0x80, 0x88, 0x96, 0.08); 3] } else { [rgba(0x22, 0xa0, 0x6b, 0.10), rgba(0x2f, 0x6f, 0xed, 0.08), rgba(0xf0, 0x8a, 0x24, 0.12)] };
        p.font(11.0, 600);
        p.text_middle(true);
        for i in 0..3 {
            p.fill_color(tint[i]);
            p.fill_rect(x(cut[i]), 24.0, x(cut[i + 1]) - x(cut[i]), h - 34.0);
            if x(cut[i + 1]) - x(cut[i]) > 26.0 {
                p.fill_color(c.muted);
                p.text_center(true);
                p.text(SEGS[i], (x(cut[i]) + x(cut[i + 1])) / 2.0, 13.0);
            }
        }
        p.text_align(0);
        let row = (h - 34.0) / 3.0;
        let mid = |i: usize| 24.0 + row * (i as f32 + 0.5);
        p.fill_color(c.muted);
        for (i, n) in ["粗细", "深度", "速度"].iter().enumerate() {
            p.text(n, LEFT + 14.0, mid(i));
        }
        p.font(10.0, 400);
        for (i, (up, dn)) in [("", ""), ("浅", "深"), ("快", "慢")].iter().enumerate() {
            p.text(up, LEFT + 50.0, mid(i) - row * 0.32);
            p.text(dn, LEFT + 50.0, mid(i) + row * 0.32);
        }
        p.stroke_color(c.ink);
        for q in stops.windows(2) {
            let (n, (s0, s1)) = (6, (q[0].s, q[1].s));
            for j in 0..n {
                let f = |j: usize| s0 + (s1 - s0) * j as f32 / n as f32;
                p.width(11.0 * Self::thick(q[0].dz + (q[1].dz - q[0].dz) * (j as f32 + 0.5) / n as f32));
                p.begin();
                p.move_to(x(f(j)), mid(0));
                p.line_to(x(f(j + 1)), mid(0));
                p.stroke();
            }
        }
        let curve = |p: &mut Painter, i: usize, f: &dyn Fn(&At) -> f32, color| {
            p.stroke_color(c.line);
            p.width(1.0);
            p.dash(3.0, 3.0);
            p.begin();
            p.move_to(l, mid(i));
            p.line_to(r, mid(i));
            p.stroke();
            p.dash(0.0, 0.0);
            p.stroke_color(color);
            p.width(2.0);
            p.begin();
            for (n, q) in stops.iter().enumerate() {
                let y = mid(i) + f(q).clamp(-1.0, 1.0) * row * 0.40;
                if n == 0 { p.move_to(x(q.s), y) } else { p.line_to(x(q.s), y) }
            }
            p.stroke();
        };
        let most = stops.iter().fold(0.5f32, |m, q| m.max(q.dz.abs()));
        curve(&mut p, 1, &|q| q.dz / most, if gray { c.line } else { rgba(0x2f, 0x6f, 0xed, 1.0) });
        curve(&mut p, 2, &|q| (100.0 - q.speed) / 100.0, if gray { c.line } else { rgba(0xf0, 0x8a, 0x24, 1.0) });
        board::show(p, w, h);
    }

    async fn save(self: Rc<Self>) {
        let a = app();
        let t = self.t.get();
        if let Some(s) = a.st.borrow_mut().profile.get_mut("settings") {
            s.put("tip", js(&t));
        }
        a.save_keys("settings", &["tip"]);
        sync();
        dlg::close(&self);
        a.toast(if t.on { "笔锋已打开，开始书写和导出都会带上" } else { "笔锋已关闭" });
    }
}

impl Dialog for Win {
    fn repaint(self: Rc<Self>) {
        self.paint();
    }
    fn view(&self) -> View {
        let t = self.t.get();
        let off = self.lift.is_err();
        let pick = PRESETS.iter().position(|p| p.1 == [t.start, [t.mid[0], t.mid[1], 0.0], t.end]);
        let gray = self.gray();
        let mut top = Vec::new();
        if !off {
            let why = if t.on { "标点、图形、公式和边框不变" } else { "点一下打开，下面的设置才起作用" };
            top.push(row(vec![switch("on", "写字时带笔锋", t.on, why)]));
        }
        if let Err(e) = self.lift {
            top.push(row(vec![note(format!("当前机器用不了：{e}可以先看效果，换到用步进电机抬笔的机器再打开。"))]));
        }
        top.push(row(vec![board(236.0, false)]));
        let ready: Vec<C> = PRESETS
            .iter()
            .enumerate()
            .map(|(i, p)| btn(&format!("p{i}"), p.0).ico(["tip0", "tip1", "tip2", "tip3", "tip4"][i], 22.0).sm().st(if pick == Some(i) { 2 } else { 0 }).off(gray).grow(1.0))
            .collect();
        top.push(rowg(6.0, ready));
        let rows = (0..3)
            .map(|i| {
                let v = *part(&mut t.clone(), i);
                let cell = |k: usize, label: &str, lo: f64, hi: f64, st: f64| {
                    let id = format!("{}{i}", ["z", "v", "l"][k]);
                    [range(&id, label, v[k] as f64, lo, hi).step(st).off(gray).dim(gray).grow(1.0), nums(&id, "", show(v[k] as f64)).step(st).off(gray).dim(gray).w(62.0)]
                };
                let mut c = vec![C { s: 0.0, ..para(SEGS[i], 8) }.dim(gray)];
                c.extend(cell(0, "轻重 毫米", -1.5, t.deepest as f64, 0.05));
                c.extend(cell(1, "快慢 %", 20.0, 150.0, 5.0));
                if i == 1 {
                    let rest = (100.0 - t.start[2] - t.end[2]).max(0.0);
                    c.push(para(format!("长度自动：{rest:.0}%"), 0).dim(gray));
                } else {
                    c.extend(cell(2, "长度 %", 0.0, 80.0, 1.0));
                }
                rowg(9.0, c)
            })
            .collect();
        let real = match self.lift {
            Ok((d, u)) => {
                let dir = if d > u { 1.0 } else { -1.0 };
                let cap = |v: f32| v.clamp(0.3 - (d - u).abs(), t.deepest);
                let z = |v: f32| if t.from_up { show((dir * (d + dir * cap(v) - u)) as f64 * 1.0) } else { show((d + dir * cap(v)) as f64) };
                let how = if t.from_up { "从抬笔位置往下" } else { "Z 坐标" };
                format!("实际{how}：起笔 {}，行笔 {}，收笔 {}（落笔 {}，抬笔 {}）。负数更轻，正数更重；很短的笔画会自动做得浅一些。", z(t.start[0]), z(t.mid[0]), z(t.end[0]), show(d as f64), show(u as f64))
            }
            Err(_) => "负数比落笔位置轻，正数更重；很短的笔画会自动做得浅一些。".into(),
        };
        View {
            title: "笔锋".into(),
            // 改过了：点窗外、按 Esc 别把改的丢了
            protect: t != current(),
            wide: true,
            cards: vec![
                plain(top),
                card("三段轻重快慢", vec![segmini("ref", &["看落笔 Z", "看抬笔 Z"], t.from_up as usize).dim(gray)], rows),
                plain(vec![row(vec![C { s: 1.0, ..para(real, 0) }.dim(gray), nums("deep", "最多比落笔深 (毫米)", show(t.deepest as f64)).step(0.1).off(gray).dim(gray).w(150.0)])]),
            ],
            foot: vec![btn("cancel", "取消"), btn("ok", "保存").st(1)],
            ..Default::default()
        }
    }

    fn act(self: Rc<Self>, id: &str, v: &str) {
        let mut t = self.t.get();
        let id = id.strip_prefix("in.").unwrap_or(id);
        match id {
            "on" => t.on = v == "1",
            "ref" => t.from_up = v == "1",
            "deep" => t.deepest = num_or(v, 0.5).clamp(0.0, 2.0) as f32,
            "ok" => return spawn(self.save()),
            "cancel" => return dlg::close(&self),
            _ => {
                let Some(i) = id.get(1..).and_then(|s| s.parse::<usize>().ok()) else { return };
                if id.starts_with('p') {
                    [t.start, t.mid, t.end] = PRESETS[i.min(4)].1;
                } else {
                    let k = match &id[..1] {
                        "z" => 0,
                        "v" => 1,
                        _ => 2,
                    };
                    let q = part(&mut t, i);
                    q[k] = (num_or(v, q[k] as f64) as f32 * 100.0).round() / 100.0;
                }
            }
        }
        self.t.set(t);
        self.paint();
    }

    fn canvas(self: Rc<Self>, e: CvEv) {
        if let CvEv::Size(w, h) = e {
            self.size.set((w, h));
            self.paint();
        }
    }

    fn closed(self: Rc<Self>) {
        board::clear();
    }
}

/// 设备栏的「笔锋」按钮要显示开没开。
pub fn sync() {
    use slint::ComponentHandle;
    app().ui.global::<crate::D>().set_tip(current().on);
}

pub fn open() {
    spawn(async {
        let a = app();
        let p = a.st.borrow().profile.clone();
        let Some(p) = ok(from::<bh_config::MachineProfileConfig>(p)) else { return };
        let fonts = p.fonts_dialog.fonts_name.clone().unwrap_or_default();
        let g = ok(call(move |s| tip::sample(s, fonts, '永')).await).unwrap_or_default();
        board::clear();
        let d = Rc::new(Win { t: Cell::new(current()), lift: tip::lift(&p), glyph: RefCell::new(g), size: Cell::new((924.0, 234.0)) });
        dlg::open(d.clone());
        if !crate::dlg::is_open(&*d) {
            return;
        }
        if crate::dlg::paint_ok(&*d) {
            d.paint();
        }
    });
}
