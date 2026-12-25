//! 图片转线稿窗口：左边原图、右边线稿，右下是参数和预设，做好了放到画布上。

use crate::app::{app, fmt_sec, ok};
use crate::board;
use crate::dlg::{self, CvEv, Dialog, View};
use crate::form::*;
use crate::js::{int_or, num_or, show};
use crate::painter::{polys_to_cmds, rgba, Painter};
use crate::rt::{call, free, spawn};
use bh_desk::lineart::{self as la, LineArtOpts, LineArtResp, Picture, Source, PRESETS};
use slint::SharedString;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const PRECISION: [&str; 3] = ["精细", "均衡", "平滑"];
const LABEL_H: f32 = 22.0;

#[derive(Clone, Copy)]
enum Drag {
    /// 正在原图上拖细节框，画布坐标。
    Box([f32; 4]),
    Pan {
        x: f32,
        y: f32,
        moved: bool,
    },
}

struct LineArt {
    pic: Arc<Picture>,
    img: slint::Image,
    o: RefCell<LineArtOpts>,
    presets: RefCell<Vec<(String, LineArtOpts)>>,
    preset: Cell<usize>,
    details: RefCell<Vec<[f32; 4]>>,
    boxing: Cell<bool>,
    res: RefCell<Option<LineArtResp>>,
    cmds: RefCell<SharedString>,
    busy: Cell<bool>,
    /// 叫停正在跑的那一次。
    stop: RefCell<Arc<AtomicBool>>,
    /// 点了「换一张图」：模型马上还要用，先别放掉。
    more: Cell<bool>,
    /// 正在下载线稿模型。
    getting: Cell<bool>,
    again: Cell<bool>,
    size: Cell<(f32, f32)>,
    /// 0 并排，1 只看原图，2 只看线稿。
    view: Cell<u8>,
    zoom: Cell<f32>,
    pan: Cell<(f32, f32)>,
    drag: Cell<Option<Drag>>,
}

impl LineArt {
    fn changed(&self) -> bool {
        // 成品宽度不算在预设里
        let o = self.o.borrow();
        self.presets
            .borrow()
            .get(self.preset.get())
            .is_none_or(|p| {
                LineArtOpts {
                    width_mm: o.width_mm,
                    ..p.1.clone()
                } != *o
            })
    }

    fn aspect(&self) -> f32 {
        self.pic.thumb_w as f32 / self.pic.thumb_h.max(1) as f32
    }

    /// 要画的窗格：哪种（1 原图、2 线稿）和窗格范围。
    fn panes(&self) -> Vec<(u8, [f32; 4])> {
        let (w, h) = self.size.get();
        let ph = h - LABEL_H;
        match self.view.get() {
            0 => {
                let pw = (w - 12.0) / 2.0;
                vec![
                    (1, [0.0, LABEL_H, pw, ph]),
                    (2, [pw + 12.0, LABEL_H, pw, ph]),
                ]
            }
            v => vec![(v, [0.0, LABEL_H, w, ph])],
        }
    }

    /// 图在窗格里的位置；单独看时可以缩放平移。
    fn fit(&self, r: [f32; 4]) -> [f32; 4] {
        let a = self.aspect();
        let (mw, mh) = (r[2] - 20.0, r[3] - 20.0);
        let (mut w, mut h) = if mw / mh > a {
            (mh * a, mh)
        } else {
            (mw, mw / a)
        };
        let (mut x, mut y) = (r[0] + (r[2] - w) / 2.0, r[1] + (r[3] - h) / 2.0);
        if self.view.get() != 0 {
            let (z, (px, py)) = (self.zoom.get(), self.pan.get());
            let (cx, cy) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
            x = cx + (x - cx) * z + px;
            y = cy + (y - cy) * z + py;
            w *= z;
            h *= z;
        }
        [x, y, w, h]
    }

    fn orig_rect(&self) -> Option<[f32; 4]> {
        self.panes()
            .into_iter()
            .find(|p| p.0 == 1)
            .map(|p| self.fit(p.1))
    }

    fn paint(&self) {
        let (w, h) = self.size.get();
        let c = board::colors();
        let mut p = Painter::new(w, h);
        let orange = rgba(0xe8, 0x7a, 0x1e, 1.0);
        for (kind, r) in self.panes() {
            p.fill_color(c.panel_subtle);
            p.stroke_color(c.line);
            p.width(1.0);
            p.begin();
            p.round_rect(r[0], r[1], r[2], r[3], 8.0);
            p.fill_stroke();
            let back = if self.view.get() == 0 {
                "（点击放大）"
            } else {
                "（点击返回并排，滚轮缩放，拖动平移）"
            };
            p.fill_color(c.muted);
            p.font(12.0, 400);
            p.text(
                &format!("{}{back}", if kind == 1 { "原图" } else { "线稿预览" }),
                r[0] + 2.0,
                15.0,
            );
            let f = self.fit(r);
            if kind == 1 {
                p.image(&self.img, f[0], f[1], f[2], f[3], 1.0);
            } else {
                p.fill_color(rgba(255, 255, 255, 1.0));
                p.fill_rect(f[0], f[1], f[2], f[3]);
                if let Some(res) = self.res.borrow().as_ref() {
                    p.stroke_color(rgba(0x1d, 0x22, 0x2b, 1.0));
                    // 照笔的实际粗细画（0.5 毫米左右），放大看时描满的粗线不会显得是空心的
                    let k = f[2] / res.size_mm[0].max(0.1);
                    p.width((k * 0.45).max(1.0));
                    p.stroke_world(&self.cmds.borrow(), f[0], f[1], k);
                }
                if self.busy.get() {
                    p.fill_color(c.muted);
                    p.font(13.0, 600);
                    p.text_center(true);
                    p.text("正在生成…", f[0] + f[2] / 2.0, f[1] + f[3] / 2.0);
                    p.text_center(false);
                }
            }
            // 细节框
            p.stroke_color(orange);
            p.width(1.2);
            p.dash(5.0, 3.0);
            for (i, b) in self.details.borrow().iter().enumerate() {
                let (x0, y0, x1, y1) = (
                    f[0] + b[0] * f[2],
                    f[1] + b[1] * f[3],
                    f[0] + b[2] * f[2],
                    f[1] + b[3] * f[3],
                );
                p.stroke_rect(x0, y0, x1 - x0, y1 - y0);
                if kind == 1 {
                    p.fill_color(orange);
                    p.font(11.0, 700);
                    p.text(&format!("{}", i + 1), x0 + 3.0, y0 + 12.0);
                }
            }
            p.dash(0.0, 0.0);
        }
        if let Some(Drag::Box(b)) = self.drag.get() {
            p.stroke_color(orange);
            p.width(1.5);
            p.stroke_rect(
                b[0].min(b[2]),
                b[1].min(b[3]),
                (b[2] - b[0]).abs(),
                (b[3] - b[1]).abs(),
            );
        }
        board::show(p, w, h);
        board::cursor(if self.boxing.get() { 3 } else { 1 });
    }

    fn regen(self: &Rc<Self>) {
        if self.busy.replace(true) {
            // 正在跑的那次已经过期了，停下来换新的
            self.again.set(true);
            self.stop.borrow().store(true, Ordering::Relaxed);
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        *self.stop.borrow_mut() = stop.clone();
        self.paint();
        let (pic, o, d) = (
            self.pic.clone(),
            self.o.borrow().clone(),
            self.details.borrow().clone(),
        );
        let me = self.clone();
        spawn(async move {
            let r = ok(free(move |s| {
                Ok(la::run(s, &pic, &o, &d, &|| stop.load(Ordering::Relaxed))?.map(|r| (polys_to_cmds(&r.polys), r)))
            })
            .await);
            me.busy.set(false);
            if let Some((cmds, r)) = r.flatten() {
                *me.cmds.borrow_mut() = cmds;
                *me.res.borrow_mut() = Some(r);
            }
            if me.again.take() {
                // 攒着的改动只在窗口还开着时接着算
                if dlg::is_open(&*me) {
                    me.regen();
                }
            } else {
                if !crate::dlg::is_open(&*me) {
                    return;
                }
                if crate::dlg::paint_ok(&*me) {
                    me.paint();
                }
                app().touch();
            }
        });
    }

    fn stats_line(&self) -> String {
        let r = self.res.borrow();
        let Some(r) = r.as_ref() else {
            return "正在生成…".into();
        };
        let s = &r.stats;
        format!(
            "成品 {:.1} × {:.1} mm · 路径 {} · 锚点 {} · 中线 {} · 短缝连接 {} · 排线 {} · 去毛刺 {} · 纸张校正 {} · 细节框 {} · 约 {}",
            r.size_mm[0],
            r.size_mm[1],
            s.paths,
            s.anchors,
            s.center,
            s.joins,
            s.hatch,
            s.spurs,
            if s.bg_fixed { "是" } else { "否" },
            s.details,
            fmt_sec(r.est_seconds)
        )
    }

    fn set(self: &Rc<Self>, f: impl FnOnce(&mut LineArtOpts)) {
        f(&mut self.o.borrow_mut());
        self.regen();
    }
}

impl Dialog for LineArt {
    fn repaint(self: Rc<Self>) {
        self.paint();
    }
    fn view(&self) -> View {
        let o = self.o.borrow().clone();
        let names: Vec<String> = self.presets.borrow().iter().map(|p| p.0.clone()).collect();
        let i = self.preset.get();
        let mine = i >= PRESETS.len();
        let hint = if self.boxing.get() {
            "在左边原图上拖出方框；框里按原图分辨率单独描，适合连在大笔画旁边的小字。再点一次「细节框」结束。"
        } else {
            "框住要细描的地方：框里按原图分辨率单独处理。"
        };
        let top = plain(vec![
            row(vec![
                btn("box", "细节框")
                    .xs()
                    .st(i32::from(self.boxing.get()))
                    .ico("select", 12.0),
                btn("unbox", "清除细节框")
                    .xs()
                    .off(self.details.borrow().is_empty()),
                C {
                    s: 1.0,
                    ..para(hint, 0)
                },
            ]),
            row(vec![board(380.0, false)]).pad(-1.0),
            row(vec![para(self.stats_line(), 0)]),
        ]);
        let desc = PRESETS.get(i).map_or("自己存的预设", |p| p.1);
        let mut prows = vec![row(vec![
            C {
                s: 1.0,
                ..sel("preset", "", &names, i)
            },
            btn("save", "保存预设").sm(),
            btn("restore", if mine { "删除预设" } else { "恢复内置" }).sm(),
        ])];
        prows.push(row(vec![para(desc, 0)]));
        if self.changed() {
            prows.push(row(vec![para("参数已改动，还没存成预设", 13)]));
        }
        let many = self.res.borrow().as_ref().is_some_and(|r| r.stats.hatch > 120);
        if o.source == Source::Lines && many && i <= 1 {
            prows.push(row(vec![para("成片的灰色被当成色块排线了。铅笔画、素描换「铅笔画」预设，照片、彩色插画换「照片」预设，线条会干净得多", 13)]));
        }
        let (lack, need) = self.res.borrow().as_ref().map_or((String::new(), false), |r| (r.no_model.clone(), r.need_model));
        if o.source != Source::Lines && !lack.is_empty() && !need {
            // 装了但跑不起来：再下载一遍也没用，只说原因
            prows.push(row(vec![para(format!("{lack}。现在只按明暗描线"), 13)]));
        } else if o.source != Source::Lines && !lack.is_empty() {
            prows.push(row(vec![
                C {
                    s: 1.0,
                    ..para(
                        format!("{lack}，现在只按明暗描线。装上线稿模型后五官、轮廓会清楚得多：约 9 MB，从 huggingface.co 下载，图片不出这台电脑"),
                        13,
                    )
                },
                btn("getmodel", if self.getting.get() { "下载中…" } else { "下载模型" }).off(self.getting.get()).sm(),
            ]));
        }
        // 滑块旁边带个数字框，能直接输准确的值
        let r = |id: &str, label: &str, v: i32| {
            vec![
                range(id, label, v as f64, 0.0, 100.0).step(1.0).grow(1.0),
                nums(id, " ", v.to_string()).lim(0.0, 100.0, 1.0).w(58.0),
            ]
        };
        let pair = |a: Vec<C>, b: Vec<C>| rowg(10.0, a.into_iter().chain(b).collect());
        let photo = o.source != Source::Lines;
        let mut clean = vec![
            row(vec![seg(
                "source",
                "线条从哪来",
                &["线条图 / 手写稿", "照片", "铅笔画"],
                match o.source {
                    Source::Lines => 0,
                    Source::Photo => 1,
                    Source::Pencil => 2,
                },
            )
            .grow(1.0)]),
            pair(
                r(
                    "edge",
                    match o.source {
                        Source::Lines => "浅线保留，越大留得越多",
                        Source::Photo => "轮廓线条，越大画得越多",
                        Source::Pencil => "淡线保留，越大留得越多",
                    },
                    o.edge,
                ),
                r("bg", "底色自动校正", o.bg_fix),
            ),
            pair(
                r("boost", "浅线增强", o.boost),
                r("denoise", "噪点过滤", o.denoise),
            ),
        ];
        if photo {
            clean.push(pair(
                r("dark", "暗部排线", o.dark)
                    .into_iter()
                    .map(|c| c.off(o.force_single))
                    .collect(),
                vec![C { s: 1.0, ..gap() }],
            ));
        }
        let single = vec![
            row(vec![
                chk("writer", "写字机优化（去毛刺、短缝连上、少抬笔）", o.writer).grow(1.0),
                chk("single", "强制单线（不排线）", o.force_single).grow(1.0),
            ]),
            row(vec![
                chk("small", "小字细节增强", o.small_detail).grow(1.0),
                chk("raw", "按原像素描画（不平滑、不拟合）", o.raw_pixels).grow(1.0),
            ]),
            grid(
                3,
                vec![
                    sel("prec", "单线精度", &PRECISION, o.precision.min(2) as usize)
                        .off(o.raw_pixels),
                    nums("gap", "短缝连接 (mm)", show(o.gap_mm as f64))
                        .step(0.1)
                        .off(!o.writer),
                    nums("spur", "去毛刺 (mm)", show(o.spur_mm as f64))
                        .step(0.1)
                        .off(!o.writer),
                ],
            )
            .remove(0),
        ];
        let fill = grid(
            3,
            vec![
                nums("thick", "粗于多少按块排线 (mm)", show(o.thick_mm as f64))
                    .step(0.1)
                    .off(o.force_single || photo),
                nums("hatch", "排线间距 (mm)", show(o.hatch_mm as f64))
                    .step(0.1)
                    .off(o.force_single),
                nums("deg", "排线角度 (°)", show(o.hatch_deg as f64))
                    .step(15.0)
                    .off(o.force_single),
            ],
        );
        let h = o.width_mm / self.aspect();
        let size = vec![row(vec![
            nums("width", "成品宽度 (mm)", show(o.width_mm as f64)).step(5.0),
            C {
                s: 1.0,
                ..para(
                    format!("高度跟着比例走：{h:.1} mm。放到画布时比纸大会自动缩小。"),
                    0,
                )
            },
        ])];
        let note = "长度单位都是毫米，角度是度。改完参数会自动重新生成。";
        View {
            title: "图片转写字机线稿".into(),
            wide: true,
            protect: true,
            cards: vec![
                top,
                card("预设", vec![], prows),
                card("A · 图像清理", vec![], clean),
                card("B · 单线转换", vec![], single),
                card("C · 深色块排线", vec![], fill),
                card("成品尺寸", vec![], size),
                plain(vec![row(vec![para(note, 5)])]),
            ],
            foot: vec![
                btn("other", "换一张图"),
                btn("again", "重新生成"),
                btn("cancel", "取消"),
                btn("place", "放置到画布").st(1).off(
                    self.busy.get()
                        || self
                            .res
                            .borrow()
                            .as_ref()
                            .is_none_or(|r| r.polys.is_empty()),
                ),
            ],
            ..Default::default()
        }
    }

    fn act(self: Rc<Self>, id: &str, v: &str) {
        // 滑块拖动中只改数字，松手再生成
        if let Some(k) = id.strip_prefix("in.") {
            let n = int_or(v, 0) as i32;
            let mut o = self.o.borrow_mut();
            match k {
                "edge" => o.edge = n,
                "bg" => o.bg_fix = n,
                "boost" => o.boost = n,
                "denoise" => o.denoise = n,
                "dark" => o.dark = n,
                _ => {}
            }
            return;
        }
        let n = int_or(v, 0).clamp(0, 100) as i32;
        let f = |d: f64, lo: f64, hi: f64| num_or(v, d).clamp(lo, hi) as f32;
        match id {
            "edge" => self.set(|o| o.edge = n),
            "bg" => self.set(|o| o.bg_fix = n),
            "boost" => self.set(|o| o.boost = n),
            "denoise" => self.set(|o| o.denoise = n),
            "dark" => self.set(|o| o.dark = n),
            "source" => self.set(|o| {
                let new = [Source::Lines, Source::Photo, Source::Pencil][n.min(2) as usize];
                o.source = new;
            }),
            "writer" => self.set(|o| o.writer = v == "1"),
            "single" => self.set(|o| o.force_single = v == "1"),
            "small" => self.set(|o| o.small_detail = v == "1"),
            "raw" => self.set(|o| o.raw_pixels = v == "1"),
            "prec" => self.set(|o| o.precision = n.clamp(0, 2) as u8),
            "gap" => self.set(|o| o.gap_mm = f(0.6, 0.0, 10.0)),
            "spur" => self.set(|o| o.spur_mm = f(0.8, 0.0, 10.0)),
            "thick" => self.set(|o| o.thick_mm = f(1.6, 0.2, 50.0)),
            "hatch" => self.set(|o| o.hatch_mm = f(0.5, 0.2, 10.0)),
            "deg" => self.set(|o| o.hatch_deg = f(45.0, -180.0, 180.0)),
            "width" => self.set(|o| o.width_mm = f(150.0, 5.0, 2000.0)),
            "preset" => {
                let i = (n.max(0) as usize).min(self.presets.borrow().len() - 1);
                self.preset.set(i);
                let p = self.presets.borrow()[i].1.clone();
                // 预设不管成品尺寸，保持现在的
                let w = self.o.borrow().width_mm;
                self.set(|o| *o = LineArtOpts { width_mm: w, ..p });
            }
            "restore" => {
                let i = self.preset.get();
                if i >= PRESETS.len() {
                    let name = self.presets.borrow()[i].0.clone();
                    spawn(async move {
                        if !dlg::confirm_with("删除预设", &format!("删除预设「{name}」？"), "删除", "取消", true).await {
                            return;
                        }
                        if ok(
                            call(move |s| la::delete_preset(s, &name).map(|_| la::presets(s)))
                                .await,
                        )
                        .map(|v| *self.presets.borrow_mut() = v)
                        .is_some()
                        {
                            self.preset.set(0);
                            app().touch();
                        }
                    });
                } else {
                    let w = self.o.borrow().width_mm;
                    self.set(|o| {
                        *o = LineArtOpts {
                            width_mm: w,
                            ..la::preset(i)
                        }
                    });
                }
            }
            "save" => spawn(async move {
                let def = self
                    .presets
                    .borrow()
                    .get(self.preset.get())
                    .filter(|_| self.preset.get() >= PRESETS.len())
                    .map_or(String::new(), |p| p.0.clone());
                let Some(name) = dlg::prompt("预设名称（同名会覆盖）", &def).await
                else {
                    return;
                };
                let o = self.o.borrow().clone();
                let r = ok(call(move |s| {
                    la::save_preset(s, &name, &o).map(|_| (name.trim().to_string(), la::presets(s)))
                })
                .await);
                if let Some((name, v)) = r {
                    self.preset
                        .set(v.iter().position(|p| p.0 == name).unwrap_or(0));
                    *self.presets.borrow_mut() = v;
                    app().toast("预设已保存");
                    app().touch();
                }
            }),
            "box" => {
                self.boxing.set(!self.boxing.get());
                if self.boxing.get() && self.view.get() == 2 {
                    self.view.set(0);
                }
                self.paint();
            }
            "unbox" => {
                self.details.borrow_mut().clear();
                self.regen();
            }
            "again" => self.regen(),
            "getmodel" => {
                if self.getting.replace(true) {
                    return;
                }
                app().touch();
                spawn(async move {
                    let r = ok(free(la::get_model).await);
                    self.getting.set(false);
                    if r.is_some() {
                        app().toast("线稿模型装好了");
                        if dlg::is_open(&*self) {
                            self.regen();
                        }
                    }
                    app().touch();
                });
            }
            "other" => {
                self.more.set(true);
                dlg::close(&self);
                crate::grab::open_for_lineart();
            }
            "cancel" => dlg::close(&self),
            "place" => {
                let Some(r) = self.res.borrow().clone() else {
                    return;
                };
                if self.busy.get() {
                    return app().toast("还在按新的设置描线，等画面更新了再放");
                }
                let name = self.pic.name.clone();
                let Some(once) = dlg::submitting(&*self) else { return };
                spawn(async move {
                    let _once = once;
                    let a = app();
                    if a.st.borrow().mode != 2 {
                        a.clone().goto_mode(2).await;
                    }
                    if crate::app::excel(move |s| la::place(s, &r, &name)).await {
                        dlg::close(&self);
                        app().toast("线稿已放到画布，可以拖动和缩放");
                    }
                });
            }
            _ => {}
        }
    }

    fn blur(self: Rc<Self>) {
        if self.drag.take().is_some() {
            self.paint();
        }
    }

    fn canvas(self: Rc<Self>, e: CvEv) {
        match e {
            CvEv::Size(w, h) => self.size.set((w, h)),
            CvEv::Middle(x, y) => self.drag.set(Some(Drag::Pan { x, y, moved: true })),
            CvEv::Press { x, y, .. } => {
                let inside = self.orig_rect().is_some_and(|r| {
                    x >= r[0] && y >= r[1] && x <= r[0] + r[2] && y <= r[1] + r[3]
                });
                self.drag.set(Some(if self.boxing.get() && inside {
                    Drag::Box([x, y, x, y])
                } else {
                    Drag::Pan { x, y, moved: false }
                }));
                return;
            }
            CvEv::Move(x, y) => match self.drag.get() {
                Some(Drag::Box(b)) => self.drag.set(Some(Drag::Box([b[0], b[1], x, y]))),
                Some(Drag::Pan {
                    x: sx,
                    y: sy,
                    moved,
                }) => {
                    if !moved && (x - sx).hypot(y - sy) < 4.0 {
                        return;
                    }
                    if self.view.get() != 0 {
                        let (px, py) = self.pan.get();
                        self.pan.set((px + x - sx, py + y - sy));
                        board::cursor(2);
                    }
                    self.drag.set(Some(Drag::Pan { x, y, moved: true }));
                }
                None => return,
            },
            CvEv::Release => {
                match self.drag.take() {
                    Some(Drag::Box(b)) => {
                        if let Some(r) = self.orig_rect() {
                            let nx = |x: f32| ((x - r[0]) / r[2]).clamp(0.0, 1.0);
                            let ny = |y: f32| ((y - r[1]) / r[3]).clamp(0.0, 1.0);
                            let n = [
                                nx(b[0].min(b[2])),
                                ny(b[1].min(b[3])),
                                nx(b[0].max(b[2])),
                                ny(b[1].max(b[3])),
                            ];
                            if (n[2] - n[0]) * r[2] > 8.0 && (n[3] - n[1]) * r[3] > 8.0 {
                                self.details.borrow_mut().push(n);
                                self.regen();
                                app().touch();
                            }
                        }
                    }
                    Some(Drag::Pan { x, y, moved: false }) => {
                        // 点一下：并排时放大点中的那边，单独看时回到并排
                        let v = if self.view.get() == 0 {
                            self.panes()
                                .into_iter()
                                .find(|p| x >= p.1[0] && x <= p.1[0] + p.1[2] && y >= p.1[1])
                                .map_or(0, |p| p.0)
                        } else {
                            0
                        };
                        self.view.set(v);
                        self.zoom.set(1.0);
                        self.pan.set((0.0, 0.0));
                    }
                    _ => {}
                }
            }
            CvEv::Wheel { x, y, dy } => {
                if self.view.get() == 0 {
                    return;
                }
                let (w, h) = self.size.get();
                let (cx, cy) = (w / 2.0, LABEL_H + (h - LABEL_H) / 2.0);
                let (z, (px, py)) = (self.zoom.get(), self.pan.get());
                let n = (z * (-dy * 0.0018).exp()).clamp(0.5, 12.0);
                // 鼠标下的那一点不动
                let k = n / z;
                self.pan
                    .set(((x - cx) - (x - cx - px) * k, (y - cy) - (y - cy - py) * k));
                self.zoom.set(n);
            }
            CvEv::Double(..) => return,
        }
        self.paint();
    }

    fn closed(self: Rc<Self>) {
        board::clear();
        // 后台那次也别再算了，占着线程和模型
        self.stop.borrow().store(true, Ordering::Relaxed);
        let o = self.o.borrow().clone();
        let more = self.more.get();
        spawn(async move {
            ok(call(move |s| la::remember(s, &o)).await);
            if !more {
                let _ = free(|s| {
                    la::unload_model(s);
                    Ok(())
                })
                .await;
            }
        });
    }
}

/// 打开窗口处理这张图；拉正过的纸给出宽度（毫米），成品就按纸的真实大小。
pub fn open(pic: Picture, width_mm: Option<f32>) {
    spawn(async move {
        let Some((presets, last)) = ok(call(|s| Ok((la::presets(s), la::last(s)))).await) else {
            return;
        };
        let mut o = last.unwrap_or_default();
        if let Some(w) = width_mm {
            o.width_mm = w;
        }
        let preset = presets
            .iter()
            .position(|p| {
                LineArtOpts {
                    width_mm: o.width_mm,
                    ..p.1.clone()
                } == o
            })
            .unwrap_or(0);
        let img = slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(
            &pic.thumb,
            pic.thumb_w,
            pic.thumb_h,
        ));
        board::clear();
        board::cursor(1);
        board::eat_wheel(true);
        let d = Rc::new(LineArt {
            pic: Arc::new(pic),
            img,
            o: RefCell::new(o),
            presets: RefCell::new(presets),
            preset: Cell::new(preset),
            details: RefCell::new(Vec::new()),
            boxing: Cell::new(false),
            res: RefCell::new(None),
            cmds: RefCell::new(SharedString::new()),
            busy: Cell::new(false),
            stop: RefCell::default(),
            more: Cell::new(false),
            getting: Cell::new(false),
            again: Cell::new(false),
            size: Cell::new((924.0, 380.0)),
            view: Cell::new(0),
            zoom: Cell::new(1.0),
            pan: Cell::new((0.0, 0.0)),
            drag: Cell::new(None),
        });
        dlg::open(d.clone());
        d.regen();
    });
}
