//! 取图窗口：选文件、粘贴、截屏、摄像头拍照，取到后可以转方向、裁剪、拉正纸张，再交给下一步。
//!
//! 图只在内存里，不存盘、不上传；要不要上传由后面的功能自己决定。

use crate::app::{app, ok};
use crate::board;
use crate::cam::{Live, Viewer};
use crate::dlg::{self, CvEv, Dialog, View};
use crate::form::*;
use crate::js::{num_or, show};
use crate::painter::{rgba, Painter};
use crate::rt::{call, free, pick_open, sleep, spawn};
use bh_desk::grab::{self as g, Frame, Paper, SIZES};
use slint::ComponentHandle;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// 取到的图：像素、名字，拉正过的还有纸张宽度（毫米）。
pub struct Grabbed {
    pub frame: Frame,
    pub name: String,
    pub width_mm: Option<f32>,
}

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    Pick,
    Camera,
    Edit,
}

#[derive(Clone, Copy)]
enum Drag {
    /// 拖裁剪框：哪个把手（0..8，8 为整体移动），起点，原来的框。
    Crop(usize, [f32; 2], [f32; 4]),
    /// 新拉一个裁剪框，起点（图像素）。
    New([f32; 2]),
    /// 拖纸的第几个角。
    Corner(usize),
}

struct Grab {
    title: String,
    next: String,
    done: Box<dyn Fn(Grabbed)>,
    stage: Cell<Stage>,
    err: RefCell<String>,
    busy: Cell<bool>,
    frame: RefCell<Option<Frame>>,
    name: RefCell<String>,
    /// 显示用的小图。
    img: RefCell<slint::Image>,
    /// 0 裁剪，1 拉正纸张。
    tool: Cell<usize>,
    crop: Cell<[f32; 4]>,
    paper: Cell<Paper>,
    found: Cell<bool>,
    size: Cell<usize>,
    custom: Cell<(f32, f32)>,
    live: Live,
    view: Cell<(f32, f32)>,
    drag: Cell<Option<Drag>>,
    /// 拖角时的放大镜。
    loupe: RefCell<Option<(slint::Image, [f32; 2])>>,
}

/// 取来的图长边最多留这么多像素：A4 纸上一毫米还有十几个像素，够用；再大只是更慢、更占内存。
const MAX_SIDE: u32 = 4000;

fn to_image(f: &Frame) -> slint::Image {
    slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(
        &f.rgba, f.w, f.h,
    ))
}

impl Grab {
    fn fail(&self, e: impl Into<String>) {
        *self.err.borrow_mut() = e.into();
        app().touch();
    }

    /// 换成这张图，进入编辑。缩小、找纸在后台做（几千万像素的照片要一两秒）；等的时候窗口关了就不管了。
    async fn take(self: Rc<Self>, f: Frame, name: &str) {
        self.live.stop();
        self.busy.set(true);
        app().touch();
        let r = free(move |_| {
            let f = g::limit(f, MAX_SIDE);
            let (p, paper) = (g::preview(&f, 1400), g::paper_of(&f));
            Ok((f, p, paper))
        })
        .await;
        self.busy.set(false);
        if !dlg::is_open(&*self) {
            return;
        }
        let (f, p, (paper, found)) = match r {
            Ok(r) => r,
            Err(e) => return self.fail(e),
        };
        *self.img.borrow_mut() = to_image(&p);
        self.crop.set([0.0, 0.0, f.w as f32, f.h as f32]);
        self.paper.set(paper);
        self.found.set(found);
        *self.frame.borrow_mut() = Some(f);
        *self.name.borrow_mut() = name.into();
        self.err.borrow_mut().clear();
        self.stage.set(Stage::Edit);
        board::clear();
        board::cursor(1);
        app().touch();
        self.paint();
    }

    fn start_cam(self: &Rc<Self>, i: usize) {
        self.busy.set(true);
        self.err.borrow_mut().clear();
        app().touch();
        let me = self.clone();
        spawn(async move {
            let r = Live::start(&me, i).await;
            me.busy.set(false);
            match r {
                Ok(true) => {
                    me.stage.set(Stage::Camera);
                    board::clear();
                }
                Ok(false) => {}
                Err(e) => me.fail(e),
            }
            app().touch();
        });
    }

    fn fit(&self, iw: f32, ih: f32) -> [f32; 4] {
        let (w, h) = self.view.get();
        let s = ((w - 24.0) / iw).min((h - 24.0) / ih).max(0.01);
        [(w - iw * s) / 2.0, (h - ih * s) / 2.0, iw * s, ih * s]
    }

    /// 原图像素 → 画面。
    fn rect(&self) -> Option<([f32; 4], f32)> {
        let f = self.frame.borrow();
        let f = f.as_ref()?;
        let r = self.fit(f.w as f32, f.h as f32);
        Some((r, r[2] / f.w as f32))
    }

    fn handles(c: [f32; 4]) -> [[f32; 2]; 8] {
        let (mx, my) = ((c[0] + c[2]) / 2.0, (c[1] + c[3]) / 2.0);
        [
            [c[0], c[1]],
            [mx, c[1]],
            [c[2], c[1]],
            [c[2], my],
            [c[2], c[3]],
            [mx, c[3]],
            [c[0], c[3]],
            [c[0], my],
        ]
    }

    fn paint(&self) {
        if self.stage.get() != Stage::Edit {
            return;
        }
        let Some((r, s)) = self.rect() else { return };
        let (w, h) = self.view.get();
        let c = board::colors();
        let mut p = Painter::new(w, h);
        p.image(&self.img.borrow(), r[0], r[1], r[2], r[3], 1.0);
        let at = |q: [f32; 2]| [r[0] + q[0] * s, r[1] + q[1] * s];
        let accent = c.accent;
        let dim = rgba(0, 0, 0, 0.45);
        if self.tool.get() == 0 {
            let cr = self.crop.get();
            let (a, b) = (at([cr[0], cr[1]]), at([cr[2], cr[3]]));
            // 框外压暗
            p.fill_color(dim);
            p.fill_rect(r[0], r[1], r[2], a[1] - r[1]);
            p.fill_rect(r[0], b[1], r[2], r[1] + r[3] - b[1]);
            p.fill_rect(r[0], a[1], a[0] - r[0], b[1] - a[1]);
            p.fill_rect(b[0], a[1], r[0] + r[2] - b[0], b[1] - a[1]);
            p.stroke_color(rgba(255, 255, 255, 1.0));
            p.width(1.5);
            p.stroke_rect(a[0], a[1], b[0] - a[0], b[1] - a[1]);
            for q in Self::handles(cr) {
                let q = at(q);
                p.fill_color(rgba(255, 255, 255, 1.0));
                p.stroke_color(accent);
                p.begin();
                p.rect(q[0] - 5.0, q[1] - 5.0, 10.0, 10.0);
                p.fill_stroke();
            }
        } else {
            let pa = self.paper.get();
            p.fill_color(rgba(0x2f, 0x6f, 0xed, 0.12));
            p.stroke_color(accent);
            p.width(2.0);
            p.begin();
            for (i, q) in pa.corners.iter().enumerate() {
                let q = at(*q);
                if i == 0 {
                    p.move_to(q[0], q[1]);
                } else {
                    p.line_to(q[0], q[1]);
                }
            }
            p.close();
            p.fill_stroke();
            for (i, q) in pa.corners.iter().enumerate() {
                let q = at(*q);
                p.fill_color(rgba(255, 255, 255, 1.0));
                p.begin();
                p.circle(q[0], q[1], 8.0);
                p.fill_stroke();
                p.fill_color(accent);
                p.font(10.0, 700);
                p.text_center(true);
                p.text(["1", "2", "3", "4"][i], q[0], q[1] + 3.5);
                p.text_center(false);
            }
            if let Some((img, q)) = self.loupe.borrow().as_ref() {
                // 放大镜放在角的对面一侧，不挡手
                let q = at(*q);
                let (lx, ly) = (if q[0] > w / 2.0 { 16.0 } else { w - 166.0 }, 16.0);
                p.fill_color(c.paper);
                p.fill_rect(lx - 2.0, ly - 2.0, 154.0, 154.0);
                p.image(img, lx, ly, 150.0, 150.0, 1.0);
                p.stroke_color(rgba(0xe5, 0x48, 0x4d, 1.0));
                p.width(1.0);
                p.begin();
                p.move_to(lx + 75.0, ly + 60.0);
                p.line_to(lx + 75.0, ly + 90.0);
                p.move_to(lx + 60.0, ly + 75.0);
                p.line_to(lx + 90.0, ly + 75.0);
                p.stroke();
            }
        }
        board::show(p, w, h);
    }

    /// 角附近 50×50 像素放大三倍。
    fn make_loupe(&self, q: [f32; 2]) {
        let f = self.frame.borrow();
        let Some(f) = f.as_ref() else { return };
        // 角靠近图边时取不满 50×50：贴到 50×50 的灰底上对应位置，十字线才一直指着角（以前被拉伸，十字偏了）
        let (ox, oy) = ((q[0] - 25.0).round() as i64, (q[1] - 25.0).round() as i64);
        let (x0, y0) = ((ox.max(0) as u32).min(f.w.saturating_sub(1)), (oy.max(0) as u32).min(f.h.saturating_sub(1)));
        let c = g::crop(f, [x0, y0, (ox + 50).max(0) as u32, (oy + 50).max(0) as u32]);
        let part = image::RgbaImage::from_raw(c.w, c.h, c.rgba).unwrap_or_default();
        let mut img = image::RgbaImage::from_pixel(50, 50, image::Rgba([128, 128, 128, 255]));
        image::imageops::overlay(&mut img, &part, x0 as i64 - ox, y0 as i64 - oy);
        let big = image::imageops::resize(&img, 150, 150, image::imageops::FilterType::Nearest);
        *self.loupe.borrow_mut() = Some((
            slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(
                big.as_raw(),
                150,
                150,
            )),
            q,
        ));
    }

    fn paper_mm(&self) -> (f32, f32) {
        match SIZES.get(self.size.get()) {
            Some(s) => (s.1, s.2),
            None => {
                let (a, b) = self.custom.get();
                (a.min(b), a.max(b))
            }
        }
    }

    fn finish(self: &Rc<Self>) {
        let Some(f) = self.frame.borrow().clone() else {
            return;
        };
        let name = self.name.borrow().clone();
        let (tool, cr, paper, (s, l)) = (
            self.tool.get(),
            self.crop.get(),
            self.paper.get(),
            self.paper_mm(),
        );
        self.busy.set(true);
        app().touch();
        let me = self.clone();
        spawn(async move {
            let r = free(move |_| {
                Ok(if tool == 1 {
                    let (f, w) = g::straighten(&f, &paper, s, l)?;
                    (f, Some(w))
                } else {
                    let r = [
                        cr[0].round() as u32,
                        cr[1].round() as u32,
                        cr[2].round() as u32,
                        cr[3].round() as u32,
                    ];
                    (g::crop(&f, r), None)
                })
            })
            .await;
            me.busy.set(false);
            // 等的时候点了取消：别再往下识别、上传
            if !dlg::is_open(&*me) {
                return;
            }
            if let Some((frame, width_mm)) = ok(r) {
                dlg::close(&me);
                (me.done)(Grabbed {
                    frame,
                    name,
                    width_mm,
                });
            }
        });
    }

    fn screenshot(self: &Rc<Self>) {
        let me = self.clone();
        spawn(async move {
            let a = app();
            let w = a.ui.window();
            // 先把自己藏起来再截
            w.set_minimized(true);
            sleep(400).await;
            let r = free(|_| g::screen()).await;
            w.set_minimized(false);
            match r {
                Ok(f) => me.take(f, "屏幕截图").await,
                Err(e) => me.fail(e),
            }
        });
    }

    fn paste(self: &Rc<Self>) {
        let me = self.clone();
        spawn(async move {
            match free(|_| g::clipboard_image()).await {
                Ok(f) => me.take(f, "粘贴的图片").await,
                Err(e) => me.fail(e),
            }
        });
    }
}

impl Viewer for Grab {
    fn live(&self) -> &Live {
        &self.live
    }
    fn shown(&self, full: Frame, small: Frame) {
        let (w, h) = self.view.get();
        let r = self.fit(full.w as f32, full.h as f32);
        let mut p = Painter::new(w, h);
        p.image(&to_image(&small), r[0], r[1], r[2], r[3], 1.0);
        board::show(p, w, h);
    }
    fn lost(&self, e: String) {
        self.fail(e);
    }
}

impl Dialog for Grab {
    fn view(&self) -> View {
        let mut cards = Vec::new();
        let busy = self.busy.get();
        let err = self.err.borrow().clone();
        let mut foot = vec![btn("cancel", "取消")];
        match self.stage.get() {
            Stage::Pick => {
                let mut t = grid(
                    4,
                    vec![
                        tile("file", "选择文件", "folderOpen").off(busy),
                        tile("paste", "粘贴图片", "paste").off(busy),
                        tile("screen", "截取屏幕", "screenShot").off(busy),
                        tile("camera", "摄像头拍照", "camera").off(busy),
                    ],
                );
                t.iter_mut().for_each(|r| r.gap = 8.0);
                let mut rows = t;
                rows.push(row(vec![para("「粘贴图片」用剪贴板里的图，也可以直接按 Ctrl+V。「截取屏幕」会先把本窗口藏起来再截整个屏幕，截完再框出要的部分。图片只在本机处理，不会自动保存或上传。", 0)]));
                if busy {
                    rows.push(row(vec![para("正在打开摄像头…", 0)]));
                }
                if !err.is_empty() {
                    rows.push(row(vec![C {
                        style: 3,
                        ..note(err)
                    }]));
                }
                cards.push(card("从哪里取图", vec![], rows));
            }
            Stage::Camera => {
                let names = self.live.names();
                let mut head = vec![C {
                    s: 1.0,
                    ..para("把要拍的纸放平，对准后点「拍照」。拍完还能裁剪、拉正。", 0)
                }];
                if names.len() > 1 {
                    head.push(sel("cam", "", &names, self.live.index()).w(220.0));
                }
                let mut rows = vec![row(head), row(vec![board(400.0, true)]).pad(-1.0)];
                if !err.is_empty() {
                    rows.push(row(vec![C {
                        style: 3,
                        ..note(err)
                    }]));
                }
                cards.push(plain(rows));
                foot = vec![
                    btn("back", "返回"),
                    btn("snap", "拍照").st(1).ico("camera", 13.0),
                ];
            }
            Stage::Edit => {
                let crop = self.tool.get() == 0;
                let mut rows = vec![row(vec![
                    seg("tool", "", &["裁剪", "拉正纸张"], self.tool.get()).w(200.0),
                    btn("left", "向左转").xs().ico("undo", 12.0),
                    btn("right", "向右转").xs().ico("redo", 12.0),
                    btn("reset", if crop { "不裁剪" } else { "重新找纸" }).xs(),
                    C { s: 1.0, ..gap() },
                ])];
                rows.push(row(vec![board(400.0, false)]).pad(-1.0));
                let f = self.frame.borrow();
                let (fw, fh) = f.as_ref().map_or((0, 0), |f| (f.w, f.h));
                if crop {
                    let c = self.crop.get();
                    rows.push(row(vec![para(format!("原图 {fw} × {fh} 像素，裁剪后 {} × {} 像素。拖白框的边角调整，在框外拖可以重新框。", (c[2] - c[0]).round(), (c[3] - c[1]).round()), 0)]));
                } else {
                    let names: Vec<String> = SIZES
                        .iter()
                        .map(|s| format!("{} ({}×{})", s.0, s.1, s.2))
                        .chain(["自定义".to_string()])
                        .collect();
                    let (cw, ch) = self.custom.get();
                    let custom = self.size.get() >= SIZES.len();
                    let pa = self.paper.get();
                    rows.push(row(vec![
                        sel("size", "纸张大小", &names, self.size.get()).w(170.0),
                        nums("cw", "宽 (mm)", show(cw as f64)).off(!custom).w(90.0),
                        nums("ch", "高 (mm)", show(ch as f64)).off(!custom).w(90.0),
                        nums("k1", "镜头畸变", format!("{:.3}", pa.k1))
                            .step(0.005)
                            .w(100.0)
                            .tip("负数是桶形（边往外鼓），正数是枕形；自动估出，一般不用改"),
                        C { s: 1.0, ..gap() },
                    ]));
                    let msg = if self.found.get() {
                        "已自动找到纸的四个角（1 左上，顺时针）。不准就拖圆点，拖的时候左上角会放大。拉正后按纸张大小换成毫米，横竖自动判断。"
                    } else {
                        "没能自动找到纸，请把四个圆点拖到纸的四个角（1 左上，顺时针）。"
                    };
                    rows.push(row(vec![para(msg, if self.found.get() { 0 } else { 13 })]));
                }
                if !err.is_empty() {
                    rows.push(row(vec![C {
                        style: 3,
                        ..note(err)
                    }]));
                }
                cards.push(plain(rows));
                foot = vec![
                    btn("again", "重新取图"),
                    btn("cancel", "取消"),
                    btn("ok", self.next.as_str()).st(1).off(busy),
                ];
            }
        }
        View {
            title: self.title.clone(),
            wide: true,
            protect: true,
            cards,
            foot,
            ..Default::default()
        }
    }

    fn act(self: Rc<Self>, id: &str, v: &str) {
        let n = num_or(v, 0.0);
        // 摄像头正在打开：别的取图方式先不接，免得结果互相盖掉、同一个摄像头开两次
        if self.busy.get() && matches!(id, "file" | "paste" | "screen" | "camera" | "cam") {
            return;
        }
        match id {
            "file" => spawn(async move {
                let Some(p) = pick_open(
                    "选择图片",
                    &["png", "jpg", "jpeg", "bmp", "webp", "gif"],
                    Some("grab"),
                )
                .await
                else {
                    return;
                };
                let name = crate::app::base_name(&p);
                match ok(free(move |_| g::load_file(&p)).await) {
                    Some(f) => self.take(f, &name).await,
                    None => app().touch(),
                }
            }),
            "paste" => self.paste(),
            "screen" => self.screenshot(),
            "camera" => self.start_cam(0),
            "cam" => self.start_cam(n.max(0.0) as usize),
            "back" => {
                self.live.stop();
                self.stage.set(Stage::Pick);
                board::clear();
            }
            "snap" => {
                match self.live.snap() {
                    Some(f) => spawn(async move { self.take(f, "摄像头照片").await }),
                    None => self.fail("没拍到画面，请再点一次"),
                }
            }
            "again" => {
                *self.frame.borrow_mut() = None;
                self.stage.set(Stage::Pick);
                board::clear();
            }
            "tool" => {
                self.tool.set(n as usize);
                self.paint();
            }
            "left" | "right" => {
                if self.busy.get() {
                    return;
                }
                let f = self.frame.borrow().clone();
                if let Some(f) = f {
                    let name = self.name.borrow().clone();
                    let turns = if id == "left" { 3 } else { 1 };
                    spawn(async move {
                        if let Some(f) = ok(free(move |_| Ok(g::rotate(&f, turns))).await) {
                            self.take(f, &name).await;
                        }
                    });
                }
            }
            "reset" => {
                if let Some(f) = self.frame.borrow().as_ref() {
                    if self.tool.get() == 0 {
                        self.crop.set([0.0, 0.0, f.w as f32, f.h as f32]);
                    } else {
                        // 大图要算零点几秒，放后台；算完时图已经换了、转过了就不要这个结果
                        let was = f.rgba.as_ptr() as usize;
                        let f = f.clone();
                        let me = self.clone();
                        spawn(async move {
                            let Ok((p, found)) = free(move |_| Ok(g::paper_of(&f))).await else { return };
                            if me.frame.borrow().as_ref().is_some_and(|x| x.rgba.as_ptr() as usize == was) && me.tool.get() != 0 {
                                me.paper.set(p);
                                me.found.set(found);
                                me.paint();
                            }
                        });
                    }
                }
                self.paint();
            }
            "size" => self.size.set(n.max(0.0) as usize),
            "cw" => self
                .custom
                .set((n.clamp(10.0, 2000.0) as f32, self.custom.get().1)),
            "ch" => self
                .custom
                .set((self.custom.get().0, n.clamp(10.0, 2000.0) as f32)),
            "k1" => {
                let mut p = self.paper.get();
                p.k1 = n.clamp(-0.3, 0.3) as f32;
                self.paper.set(p);
            }
            "ok" => self.finish(),
            "cancel" => dlg::close(&self),
            _ => {}
        }
    }

    fn key(self: Rc<Self>, k: &str, ctrl: bool, _shift: bool) -> bool {
        if ctrl && k.eq_ignore_ascii_case("v") && self.stage.get() != Stage::Camera {
            self.paste();
            return true;
        }
        false
    }

    fn blur(self: Rc<Self>) {
        self.canvas(CvEv::Release);
    }

    fn canvas(self: Rc<Self>, e: CvEv) {
        if let CvEv::Size(w, h) = e {
            self.view.set((w, h));
            self.paint();
            return;
        }
        if self.stage.get() != Stage::Edit {
            return;
        }
        let Some((r, s)) = self.rect() else { return };
        let (fw, fh) = (r[2] / s, r[3] / s);
        let to_img = |x: f32, y: f32| {
            [
                ((x - r[0]) / s).clamp(0.0, fw),
                ((y - r[1]) / s).clamp(0.0, fh),
            ]
        };
        let near =
            |a: [f32; 2], x: f32, y: f32| (r[0] + a[0] * s - x).hypot(r[1] + a[1] * s - y) < 12.0;
        match e {
            CvEv::Press { x, y, .. } => {
                let q = to_img(x, y);
                let d = if self.tool.get() == 0 {
                    let c = self.crop.get();
                    if let Some(i) = Self::handles(c).iter().position(|h| near(*h, x, y)) {
                        Drag::Crop(i, q, c)
                    } else if q[0] > c[0] && q[0] < c[2] && q[1] > c[1] && q[1] < c[3] {
                        Drag::Crop(8, q, c)
                    } else {
                        Drag::New(q)
                    }
                } else {
                    let pa = self.paper.get();
                    // 点哪儿就把最近的角拿过来
                    let i = (0..4).min_by(|&a, &b| {
                        let d = |i: usize| (pa.corners[i][0] - q[0]).hypot(pa.corners[i][1] - q[1]);
                        d(a).total_cmp(&d(b))
                    });
                    match i {
                        Some(i) => Drag::Corner(i),
                        None => return,
                    }
                };
                self.drag.set(Some(d));
                if let Drag::Corner(i) = d {
                    self.make_loupe(self.paper.get().corners[i]);
                }
            }
            CvEv::Move(x, y) => {
                let q = to_img(x, y);
                match self.drag.get() {
                    Some(Drag::Crop(i, start, c)) => {
                        let (dx, dy) = (q[0] - start[0], q[1] - start[1]);
                        let mut n = c;
                        match i {
                            8 => {
                                // 框比图大时上限是负数，clamp 会直接崩：上限至少取 0
                                let (w, h) = ((c[2] - c[0]).min(fw), (c[3] - c[1]).min(fh));
                                n[0] = (c[0] + dx).clamp(0.0, (fw - w).max(0.0));
                                n[1] = (c[1] + dy).clamp(0.0, (fh - h).max(0.0));
                                n[2] = n[0] + w;
                                n[3] = n[1] + h;
                            }
                            _ => {
                                if [0, 6, 7].contains(&i) {
                                    n[0] = (c[0] + dx).min(c[2] - 8.0);
                                }
                                if [2, 3, 4].contains(&i) {
                                    n[2] = (c[2] + dx).max(c[0] + 8.0);
                                }
                                if [0, 1, 2].contains(&i) {
                                    n[1] = (c[1] + dy).min(c[3] - 8.0);
                                }
                                if [4, 5, 6].contains(&i) {
                                    n[3] = (c[3] + dy).max(c[1] + 8.0);
                                }
                                // 拖边角也不许出图
                                n = [n[0].max(0.0), n[1].max(0.0), n[2].min(fw), n[3].min(fh)];
                            }
                        }
                        self.crop.set(n);
                    }
                    Some(Drag::New(a)) => {
                        if (q[0] - a[0]).abs() * s > 4.0 && (q[1] - a[1]).abs() * s > 4.0 {
                            self.crop.set([
                                a[0].min(q[0]),
                                a[1].min(q[1]),
                                a[0].max(q[0]),
                                a[1].max(q[1]),
                            ]);
                        }
                    }
                    Some(Drag::Corner(i)) => {
                        let mut p = self.paper.get();
                        p.corners[i] = q;
                        self.paper.set(p);
                        self.found.set(true);
                        self.make_loupe(q);
                    }
                    None => return,
                }
                self.paint();
            }
            CvEv::Release if self.drag.take().is_some() => {
                self.loupe.borrow_mut().take();
                self.paint();
                app().touch();
            }
            _ => {}
        }
    }

    fn closed(self: Rc<Self>) {
        self.live.stop();
        board::clear();
    }
}

/// 打开取图窗口，取好后调 `done`。`next` 是最后那个按钮的字。
pub fn open(title: &str, next: &str, done: impl Fn(Grabbed) + 'static) {
    board::clear();
    let d = Rc::new(Grab {
        title: title.into(),
        next: next.into(),
        done: Box::new(done),
        stage: Cell::new(Stage::Pick),
        err: RefCell::new(String::new()),
        busy: Cell::new(false),
        frame: RefCell::new(None),
        name: RefCell::new(String::new()),
        img: RefCell::new(slint::Image::default()),
        tool: Cell::new(0),
        crop: Cell::new([0.0; 4]),
        paper: Cell::new(Paper {
            corners: [[0.0; 2]; 4],
            k1: 0.0,
        }),
        found: Cell::new(false),
        size: Cell::new(0),
        custom: Cell::new((210.0, 297.0)),
        live: Live::default(),
        view: Cell::new((924.0, 400.0)),
        drag: Cell::new(None),
        loupe: RefCell::new(None),
    });
    dlg::open(d);
}

/// 取图后转线稿。
pub fn open_for_lineart() {
    open("取图：图片转线稿", "下一步：转线稿", |gb| {
        spawn(async move {
            let Grabbed {
                frame,
                name,
                width_mm,
            } = gb;
            if let Some(pic) = ok(call(move |_| {
                bh_desk::lineart::Picture::from_rgba(frame.rgba, frame.w, frame.h, &name)
            })
            .await)
            {
                crate::lineart::open(pic, width_mm);
            }
        });
    });
}
