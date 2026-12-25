//! 图片转线稿：底色校正、浅线增强、去噪、单线化、写字机优化、深色块排线、细节框和预设。
//!
//! 输入灰度图，输出左上角为原点、单位毫米的折线。整条流程：
//! 1. 图像清理：估出纸张底色并除掉（阴影、光照不均），浅线加深，按阈值分出笔迹，去掉小斑点和小孔。
//! 2. 粗细分开：比「深色块宽度」粗的地方用排线填满，其余细线取中心线。照片先勾轮廓，暗部再排线。
//! 3. 写字机优化：去毛刺、在交叉点顺着最直的方向接着走、短缝直接连上、按就近顺序排，抬笔更少。
//!    每一笔再顺成曲线：熨平线上的小抖动，尖角留着，画出来像人一笔拉下来的，不是一节节的折线。
//! 4. 细节框：框里的部分用原图分辨率单独再做一遍，换掉粗处理的结果。

use crate::thinning::zhang_suen_skeleton;
use crate::RasterCanvas;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

pub type Poly = Vec<[f32; 2]>;

/// 按这么粗的笔描粗线（毫米）。
const PEN_MM: f32 = 0.45;

/// 线条从哪来。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum Source {
    /// 线条图、手写稿：按深浅分出笔迹。
    #[default]
    Lines,
    /// 照片：找明暗交界勾轮廓，暗部排线。
    Photo,
    /// 铅笔画、素描：只提画出来的线，涂的阴影不当成墨。
    Pencil,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LineArtOpts {
    pub source: Source,
    /// 边缘阈值 0..=100：越大越浅的线也算笔迹。
    pub edge: i32,
    /// 底色自动校正 0..=100。
    pub bg_fix: i32,
    /// 浅线增强 0..=100。
    pub boost: i32,
    /// 噪点过滤 0..=100：越大去掉的斑点越大。
    pub denoise: i32,
    /// 写字机优化：去毛刺、交叉点续走、短缝连接、就近排序。
    pub writer: bool,
    /// 强制单线：粗笔画和暗部也只取中心线，不排线。
    pub force_single: bool,
    /// 单线精度：0 精细、1 均衡、2 平滑。
    pub precision: u8,
    /// 小字细节增强：用更高的分辨率处理，简化得更轻。
    pub small_detail: bool,
    /// 按原像素描画：不平滑、不拟合。
    pub raw_pixels: bool,
    /// 短缝连接距离（毫米）。
    pub gap_mm: f32,
    /// 去毛刺长度（毫米）。
    pub spur_mm: f32,
    /// 比这个宽的笔画按深色块排线（毫米）。
    pub thick_mm: f32,
    /// 排线间距（毫米）。
    pub hatch_mm: f32,
    /// 排线角度（度）。
    pub hatch_deg: f32,
    /// 照片暗部排线 0..=100：越大越多地方排线。
    pub dark: i32,
    /// 成品宽度（毫米）。
    pub width_mm: f32,
}

impl Default for LineArtOpts {
    fn default() -> Self {
        preset(0)
    }
}

/// 内置预设：名称和一句说明。
pub const PRESETS: [(&str, &str); 5] = [
    ("拍照手写稿", "手机拍的手写稿：纸发灰、有阴影、笔迹偏浅"),
    ("印刷线稿", "白底黑线的简笔画、线条图、印刷图形"),
    ("照片", "真实照片、彩色插画、动漫图：勾出轮廓和五官，头发、衣褶画单线"),
    ("课本插图", "课本、绘本里带色块的插图"),
    ("铅笔画", "铅笔画、素描：只提线条，涂的阴影不填"),
];

pub fn preset(i: usize) -> LineArtOpts {
    let base = LineArtOpts {
        source: Source::Lines,
        edge: 44,
        bg_fix: 90,
        boost: 18,
        denoise: 45,
        writer: true,
        force_single: false,
        precision: 1,
        small_detail: true,
        raw_pixels: false,
        gap_mm: 0.6,
        spur_mm: 0.8,
        thick_mm: 1.6,
        hatch_mm: 0.5,
        hatch_deg: 45.0,
        dark: 35,
        width_mm: 150.0,
    };
    match i {
        1 => LineArtOpts {
            edge: 50,
            bg_fix: 25,
            boost: 0,
            denoise: 20,
            precision: 0,
            gap_mm: 0.3,
            spur_mm: 0.4,
            ..base
        },
        2 => LineArtOpts {
            source: Source::Photo,
            edge: 55,
            bg_fix: 40,
            boost: 0,
            denoise: 55,
            precision: 1,
            thick_mm: 1.2,
            hatch_mm: 1.0,
            dark: 0,
            ..base
        },
        3 => LineArtOpts {
            edge: 48,
            bg_fix: 55,
            boost: 8,
            denoise: 35,
            thick_mm: 1.4,
            ..base
        },
        4 => LineArtOpts {
            source: Source::Pencil,
            edge: 50,
            bg_fix: 40,
            boost: 0,
            denoise: 45,
            gap_mm: 1.0,
            spur_mm: 1.2,
            dark: 0,
            ..base
        },
        _ => base,
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    /// 路径数（等于抬笔次数）。
    pub paths: usize,
    /// 锚点数。
    pub anchors: usize,
    /// 中心线条数。
    pub center: usize,
    /// 短缝连接次数。
    pub joins: usize,
    /// 排线条数。
    pub hatch: usize,
    /// 去掉的毛刺。
    pub spurs: usize,
    /// 纸张底色确实不均、做了校正。
    pub bg_fixed: bool,
    /// 细节框个数。
    pub details: usize,
}

#[derive(Debug, Clone, Default)]
pub struct LineArt {
    /// 毫米，左上角为原点。
    pub polys: Vec<Poly>,
    pub size_mm: [f32; 2],
    pub stats: Stats,
}

/// 处理用的分辨率上限（长边像素）。
pub fn work_limit(o: &LineArtOpts) -> usize {
    if o.small_detail {
        1400
    } else {
        1000
    }
}

/// 整张图转线稿。`details` 是细节框，取值 0..1，按图的宽高归一。
pub fn convert(img: &RasterCanvas, o: &LineArtOpts, details: &[[f32; 4]]) -> LineArt {
    convert_with(img, o, details, &|_| None)
}

/// 线稿模型画好的稿子：白底黑线的灰度图，盖住要的那一块，大小随意。
#[derive(Debug, Clone, Default)]
pub struct Sketch {
    pub gray: Vec<u8>,
    pub w: usize,
    pub h: usize,
}

impl Sketch {
    fn ok(&self) -> bool {
        self.w > 0 && self.h > 0 && self.gray.len() == self.w * self.h
    }

    /// 缩放到 `w`×`h`，再取 `r`（左上右下）那一块。
    fn at(&self, w: usize, h: usize, r: [usize; 4]) -> Vec<u8> {
        let Some(img) = image::ImageBuffer::<image::Luma<u8>, &[u8]>::from_raw(self.w as u32, self.h as u32, &self.gray[..]) else {
            return vec![255; (r[2] - r[0]) * (r[3] - r[1])];
        };
        let big = image::imageops::resize(&img, w as u32, h as u32, image::imageops::FilterType::CatmullRom).into_raw();
        crop(&big, w, r)
    }
}

/// `g`（宽 `w`）里 `r`（左上右下）那一块。
fn crop(g: &[u8], w: usize, r: [usize; 4]) -> Vec<u8> {
    if r[0] == 0 && r[2] == w && r[1] == 0 && r[3] * w == g.len() {
        return g.to_vec();
    }
    (r[1]..r[3]).flat_map(|y| &g[y * w + r[0]..y * w + r[2]]).copied().collect()
}

/// 同一张图反复出线稿时记着的中间结果。换了图要用新的一份。
#[derive(Default)]
pub struct Memo {
    layers: std::sync::Mutex<Layers>,
    maps: crate::pencil::Cache,
}

/// 照着稿子（没有就不给）描一层；叫停了返回 `None`。
type Trace<'a> = dyn Fn(Option<&Sketch>, &mut Stats) -> Option<Vec<Poly>> + 'a;

/// 一层（整图，或者一个细节框）描出来的线：整张图的像素坐标，还没连短缝、没排序。
struct Layer {
    polys: Vec<Poly>,
    stats: Stats,
}

/// 哪一层：整图是 `None`，细节框是原图上的范围；用没用上模型的稿子。
type LayerKey = (Option<[usize; 4]>, bool);

/// 上次那组参数下描好的各层：加、清细节框时别的层照用。
#[derive(Default)]
struct Layers {
    opts: Option<LineArtOpts>,
    got: Vec<(LayerKey, Arc<Layer>)>,
}

impl Memo {
    fn layer(&self, o: &LineArtOpts, key: &LayerKey) -> Option<Arc<Layer>> {
        let g = self.layers.lock().unwrap_or_else(|e| e.into_inner());
        g.got.iter().find(|x| x.0 == *key && g.opts.as_ref() == Some(o)).map(|x| x.1.clone())
    }

    fn keep(&self, o: &LineArtOpts, key: LayerKey, l: &Arc<Layer>) {
        let mut g = self.layers.lock().unwrap_or_else(|e| e.into_inner());
        if g.opts.as_ref() != Some(o) || g.got.len() > 60 {
            *g = Layers { opts: Some(o.clone()), got: Vec::new() };
        }
        g.got.push((key, l.clone()));
    }
}

/// 出一次线稿用到的外面的东西。
pub struct Job<'a> {
    /// 要这一块（归一到 0..1 的左上右下）的模型稿子；没有（模型没装）就按明暗自己提线。
    pub draw: &'a dyn Fn([f32; 4]) -> Option<Arc<Sketch>>,
    /// 各步之间问一声，返回真就不做了。
    pub stop: &'a dyn Fn() -> bool,
    pub memo: &'a Memo,
}

/// 同 [`convert`]。照片、铅笔画先问 `draw` 要模型稿子，沿着它的线走。
pub fn convert_with(
    img: &RasterCanvas,
    o: &LineArtOpts,
    details: &[[f32; 4]],
    draw: &dyn Fn([f32; 4]) -> Option<Sketch>,
) -> LineArt {
    let job = Job { draw: &|b| draw(b).map(Arc::new), stop: &|| false, memo: &Memo::default() };
    convert_job(img, o, details, &job).unwrap_or_default()
}

/// 模型稿子四周至少多要这么多像素，再对齐到粗网格：余量不跟毫米参数走，改成品宽度时稿子还能用。
const SKETCH_MARGIN: usize = 128;
const SKETCH_GRID: usize = 32;

/// 同 [`convert_with`]，记着中间结果，中途可以叫停（叫停了返回 `None`）。
pub fn convert_job(img: &RasterCanvas, o: &LineArtOpts, details: &[[f32; 4]], job: &Job) -> Option<LineArt> {
    let (w, h) = (img.width, img.height);
    if w < 4 || h < 4 || img.gray.len() < w * h {
        return Some(LineArt::default());
    }
    let sketch = |b: [f32; 4]| if o.source == Source::Lines { None } else { (job.draw)(b).filter(|s| s.ok()) };
    let limit = work_limit(o);
    // 照片、插画里脸往往只占一小块，要放得更大才分得清五官
    let (when, to) = if o.source == Source::Lines { (0.6, 0.7) } else { (0.95, 1.0) };
    // 小图先放大，细线和小字取中心线时不会只剩一两个像素
    let up = (o.small_detail && (w.max(h) as f32) < limit as f32 * when).then(|| (limit as f32 * to / w.max(h) as f32).min(3.0));
    let (ww, wh) = match up {
        Some(k) => scaled(w, h, k),
        None if w.max(h) <= limit => (w, h),
        None => scaled(w, h, limit as f32 / w.max(h) as f32),
    };
    // 各层都有现成的时候用不着
    let work = std::cell::OnceCell::new();
    let work = || -> &Vec<u8> {
        work.get_or_init(|| match up {
            Some(k) => enlarge(&img.gray, w, h, k).0,
            None => shrink(&img.gray, w, h, limit).0,
        })
    };
    let f = w as f32 / ww as f32;
    let px_mm = o.width_mm.max(1.0) / ww as f32;
    // 斑点按占整张图的比例算：噪点跟着照片走，不跟成品尺寸走
    let d = o.denoise.clamp(0, 100) as f32 / 100.0;
    let speck_mm2 = d * d * 0.0001 * (ww * wh) as f32 * px_mm * px_mm;
    // 短缝是最后才连的，改它不用重描
    let same = LineArtOpts { gap_mm: 0.0, ..o.clone() };
    let layer = |b: Option<[usize; 4]>, s: Option<Arc<Sketch>>, make: &Trace| {
        let key = (b, s.is_some());
        if let Some(l) = job.memo.layer(&same, &key) {
            return Some(l);
        }
        if (job.stop)() {
            return None;
        }
        let mut stats = Stats::default();
        let l = Arc::new(Layer { polys: make(s.as_deref(), &mut stats)?, stats });
        job.memo.keep(&same, key, &l);
        Some(l)
    };
    if (job.stop)() {
        return None;
    }
    let whole = layer(None, sketch([0.0, 0.0, 1.0, 1.0]), &|s, st| {
        let all = [0, 0, ww, wh];
        let at = At { w: ww, h: wh, px_mm, speck_mm2, origin: [0.0, 0.0], line: ww.max(wh) as f32 / 1000.0, area: [ww, wh, 0, 0, ww, wh] };
        trace_level(work(), s.map(|s| move || s.at(ww, wh, all)), o, &at, job, st)
    })?;
    let mut st = whole.stats.clone();
    let mut polys = whole.polys.clone();
    for b in details {
        let (x0, x1) = (
            b[0].min(b[2]).clamp(0.0, 1.0),
            b[0].max(b[2]).clamp(0.0, 1.0),
        );
        let (y0, y1) = (
            b[1].min(b[3]).clamp(0.0, 1.0),
            b[1].max(b[3]).clamp(0.0, 1.0),
        );
        let (cx0, cy0) = (
            (x0 * w as f32).floor() as usize,
            (y0 * h as f32).floor() as usize,
        );
        let (cx1, cy1) = (
            ((x1 * w as f32).ceil() as usize).min(w),
            ((y1 * h as f32).ceil() as usize).min(h),
        );
        if cx1 < cx0 + 6 || cy1 < cy0 + 6 {
            continue;
        }
        if (job.stop)() {
            return None;
        }
        let bx = [
            cx0 as f32 / f,
            cy0 as f32 / f,
            cx1 as f32 / f,
            cy1 as f32 / f,
        ];
        polys = clip_out(polys, bx);
        // 原图比处理用的图清楚就从原图取，否则（小图放大过）从放大后的图取
        let (sw, sh, sf) = if f >= 1.0 { (w, h, f) } else { (ww, wh, 1.0) };
        // 框在 src 上的位置
        let sb = bx.map(|v| v * sf);
        let px_d = px_mm / sf;
        // 四周多留一圈再处理，处理完只留框里的。以前正好按框裁：深色块跨过框边时，框边成了图边，
        // 深色块的外框沿框边多出一条假直线；框边附近的粗细判断、取中心线也因为看不到框外而走样
        let margin = (((3.0 * o.hatch_mm.max(0.0) + o.thick_mm.max(0.0)) / px_d).ceil() as usize).max(8);
        // 按格子取整：成品宽度、排线间距小改一点，处理的范围不变，算好的中间结果还能用
        let margin = margin.next_multiple_of(SKETCH_GRID);
        let grown = |m: usize, grid: usize| {
            [
                (sb[0].floor() as usize).saturating_sub(m) / grid * grid,
                (sb[1].floor() as usize).saturating_sub(m) / grid * grid,
                ((sb[2].ceil() as usize) + m).next_multiple_of(grid).min(sw),
                ((sb[3].ceil() as usize) + m).next_multiple_of(grid).min(sh),
            ]
        };
        let e = grown(margin, 1);
        // 排线特别稀、余量特别大时才跟着放大
        let mut wide = SKETCH_MARGIN;
        while wide < margin {
            wide *= 2;
        }
        let r = grown(wide, SKETCH_GRID);
        let n = |v: usize, of: usize| v as f32 / of as f32;
        let drawn = sketch([n(r[0], sw), n(r[1], sh), n(r[2], sw), n(r[3], sh)]);
        let sub = layer(Some([cx0, cy0, cx1, cy1]), drawn, &|s, st| {
            let (cw, ch) = (e[2] - e[0], e[3] - e[1]);
            // 细节框要的是更细的线：同一条线按一半的粗细去找
            let line = ww.max(wh) as f32 / 2000.0 * sf;
            // 排线行按整张图的坐标排，框里框外的排线接得上
            let origin = [e[0] as f32, e[1] as f32];
            let at = At { w: cw, h: ch, px_mm: px_d, speck_mm2, origin, line, area: [sw, sh, e[0], e[1], e[2], e[3]] };
            let src = if f >= 1.0 { &img.gray } else { work() };
            let part = [e[0] - r[0], e[1] - r[1], e[2] - r[0], e[3] - r[1]];
            let s = s.map(|s| move || s.at(r[2] - r[0], r[3] - r[1], part));
            let lines = trace_level(&crop(src, sw, e), s, o, &at, job, st)?;
            let lines = clip_in(lines, [sb[0] - origin[0], sb[1] - origin[1], sb[2] - origin[0], sb[3] - origin[1]]);
            Some(lines.into_iter().map(|l| l.into_iter().map(|p| [(p[0] + origin[0]) / sf, (p[1] + origin[1]) / sf]).collect()).collect())
        })?;
        st.center += sub.stats.center;
        st.hatch += sub.stats.hatch;
        st.spurs += sub.stats.spurs;
        st.details += 1;
        polys.extend(sub.polys.iter().cloned());
    }
    if (job.stop)() {
        return None;
    }
    // 细化后线头会往回缩小半个笔画宽，缝看起来比原图宽，所以多放 3 个像素。
    // 填 0 就是不要连：以前固定多放的 3 个像素照样会把 3 像素内的缝连上
    let gap = if o.gap_mm > 0.0 { o.gap_mm / px_mm + 3.0 } else { -1.0 };
    let polys = if o.writer {
        order(polys, gap, &mut st)
    } else {
        polys
    };
    let polys: Vec<Poly> = polys
        .into_iter()
        .filter(|p| p.len() >= 2)
        .map(|p| {
            p.into_iter()
                .map(|q| [q[0] * px_mm, q[1] * px_mm])
                .collect()
        })
        .collect();
    st.paths = polys.len();
    st.anchors = polys.iter().map(Vec::len).sum();
    Some(LineArt {
        polys,
        size_mm: [ww as f32 * px_mm, wh as f32 * px_mm],
        stats: st,
    })
}

/// 处理的是哪一块、多大、一个像素多少毫米。
struct At {
    w: usize,
    h: usize,
    px_mm: f32,
    speck_mm2: f32,
    /// 这张图左上角在整张图（同一分辨率）里的位置，排线行按整张图对齐用。
    origin: [f32; 2],
    /// 铅笔画里一条线的半宽（像素）。
    line: f32,
    /// 从多大的图（宽、高）上取的哪一块（左上右下），认缓存用。
    area: [usize; 6],
}

/// 在一种分辨率上做完清理、分线、取中心线和排线，结果是这张图的像素坐标（像素角为整数）。
fn trace_level(
    gray: &[u8],
    sketch: Option<impl Fn() -> Vec<u8>>,
    o: &LineArtOpts,
    at: &At,
    job: &Job,
    st: &mut Stats,
) -> Option<Vec<Poly>> {
    let &At { w, h, px_mm, speck_mm2, origin, line, area } = at;
    let go = || (!(job.stop)()).then_some(());
    let v = clean(gray, w, h, o, st);
    go()?;
    let px = |mm: f32| mm / px_mm;
    let amin = (speck_mm2 / (px_mm * px_mm)).round() as usize;
    let edge = o.edge.clamp(0, 100) as f32;
    let mut spur = px(o.spur_mm);
    let (mut mask, fill) = match o.source {
        Source::Lines => {
            // 墨越淡，算笔迹的界线跟着放宽，不然淡铅笔字整行都没了
            let depth = (0.65 - edge / 100.0 * 0.55) * (ink_depth(&v) / 0.7).clamp(0.4, 1.0);
            let thr = (255.0 * (1.0 - depth)) as u8;
            // 粗笔画挨得近时，中间的窄缝只比笔画浅一点：和旁边最深的墨比，差得多的算缝
            let deep = extreme(&v, w, h, (w.max(h) / 230).max(2), false);
            let mut m: Vec<u8> = (v.iter().zip(&deep))
                .map(|(&p, &d)| u8::from(p < thr && (255 - p) as f32 > (255 - d) as f32 * 0.47))
                .collect();
            crate::edge::despeckle_mask(w, h, &mut m, amin);
            let half = stroke_half(&m, w, h);
            // 细化出来的毛刺顶多和笔画一样粗那么长；比这长的是真笔画（小字的点、短横），别剪
            spur = spur.min((half * 2.2).max(3.0));
            let fill = if o.force_single {
                vec![0; w * h]
            } else {
                let r = px(o.thick_mm) / 2.0;
                // 笔画本来就粗的字，交叉、转弯处会更粗一点，那不是色块
                let knot = if half > r * 0.35 { r * r * 3.0 } else { 0.0 };
                thick_region(&m, w, h, (half * 1.8).clamp(r, r * 1.5), knot as usize)
            };
            (m, fill)
        }
        Source::Photo | Source::Pencil => {
            let line = line * [0.75, 1.0, 1.4][o.precision.min(2) as usize];
            let deep = dark_region(&v, w, h, o, amin);
            go()?;
            let key = |kind: u8, line: f32, clean: [i32; 2]| crate::pencil::Key { kind, area, size: [w, h], line: line.to_bits(), clean };
            let maps = &job.memo.maps;
            let m = match &sketch {
                // 模型的稿子线很细
                Some(s) => {
                    let thin = line * 0.8;
                    let d = maps.get(key(0, thin, [0; 2]), || crate::pencil::sketch_maps(&s(), w, h, thin));
                    let mut m = crate::pencil::sketch_mask(&d, w, h, edge, amin * 3 / 2);
                    go()?;
                    let d = maps.get(key(1, line, [0; 2]), || crate::pencil::missed_maps(gray, w, h, line));
                    crate::pencil::add_missed(&mut m, &d, w, h, line, edge, (amin / 4).max(4));
                    m
                }
                None => {
                    // 铅笔线本来就淡，界线放宽一档
                    let sense = if o.source == Source::Pencil { edge + 18.0 } else { edge };
                    let d = maps.get(key(2, line, [o.bg_fix, o.boost]), || crate::pencil::line_maps(&v, w, h, line));
                    crate::pencil::line_mask(&d, w, h, sense, amin * 3 / 2)
                }
            };
            (m, deep)
        }
    };
    go()?;
    let solid = o.source == Source::Lines;
    if solid {
        for (m, f) in mask.iter_mut().zip(&fill) {
            if *f != 0 {
                *m = 0;
            }
        }
    }
    if solid {
        crate::edge::despeckle_mask(w, h, &mut mask, amin.max(3));
    }

    let (smooth, mut eps) = match (o.raw_pixels, o.precision) {
        (true, _) => (0, 0.0),
        (_, 0) => (1, 0.5),
        (_, 1) => (1, 1.0),
        _ => (3, 1.6),
    };
    if o.small_detail {
        eps *= 0.7;
    }
    // 熨平小起伏的力度。线稿模型画的线一路小幅左右晃，要用力熨；手写稿、印刷线稿的笔画短，力度自然用不满，
    // 给得小一档，免得长横长竖上本来就有的顿挫也没了
    let wave = if o.raw_pixels {
        0.0
    } else {
        line * match (solid, o.precision) {
            (true, 0) => 4.0,
            (true, 1) => 9.0,
            (true, _) => 16.0,
            (false, 0) => 6.0,
            (false, 1) => 14.0,
            (false, _) => 22.0,
        }
    };
    let edges = skeleton_edges(&mask, w, h);
    let lines = if o.writer {
        chain(prune(edges, spur, st))
    } else {
        edges.into_iter().map(|e| e.pts).collect()
    };
    st.center += lines.len();
    let mut out: Vec<Poly> = lines
        .into_iter()
        .map(|l| simplify(l, smooth, eps, wave))
        .filter(|l| l.len() >= 2)
        .collect();
    go()?;

    // 照片、铅笔画里粗的线（眉毛、睫毛、嘴唇、重笔）照原来的粗细画：除了中线，再从边上往里一圈圈描满。
    // 只画中线的话粗细全没了，脸就不像了
    if !solid && !o.force_single {
        let d = distance(&ink_spots(&v, &fill, w, h, px(PEN_MM * 0.6).max(1.5)), w, h, true);
        let mut inset = px(PEN_MM * 0.5).max(1.0);
        for _ in 0..12 {
            let core: Vec<u8> = d.iter().map(|&v| u8::from(v > inset)).collect();
            // 芯子只有一两个像素宽的地方中线已经画到了
            if !d.iter().any(|&v| v > inset + 1.0) {
                break;
            }
            for c in crate::edge::trace_mask_contours(w, h, &core, 0.5) {
                out.extend(svg_polys(&c).into_iter().filter(|l| length(l) > px(PEN_MM * 3.0)).map(|l| simplify(l, 1, eps * 0.6, wave.min(line * 3.0))));
            }
            inset += px(PEN_MM).max(1.0);
        }
        go()?;
    }

    // 只有瞳孔这样的小暗块（3）、没有大片暗区时也要排
    if fill.iter().any(|&f| f != 0) {
        let hs = hatch(&fill, w, h, px(o.hatch_mm).max(1.0), o.hatch_deg, o.writer, origin);
        st.hatch += hs.iter().map(|h| h.1).sum::<usize>();
        out.extend(hs.into_iter().map(|h| h.0));
        if solid {
            // 外框沿着像素边走，是一级级台阶：和中线一样顺成曲线。熨得轻些，排线的两头还得落在框上
            let (edge, tame) = if o.raw_pixels { (eps.max(0.5), 0.0) } else { (0.0, wave.min(line * 6.0)) };
            for c in crate::edge::trace_mask_contours(w, h, &fill, edge) {
                out.extend(svg_polys(&c).into_iter().map(|l| if o.raw_pixels { l } else { simplify(l, 2, eps.max(0.5), tame) }));
            }
        } else {
            // 明暗是慢慢过渡的，不勾边；最暗的地方再横着排一层，分出深浅
            // 瞳孔这样的小块另排一层密的
            for (k, gap, turn) in [(2, 1.0, 90.0), (3, 0.5, 0.0)] {
                if !fill.contains(&k) {
                    continue;
                }
                let part: Vec<u8> = fill.iter().map(|&f| u8::from(f == k)).collect();
                let hs = hatch(&part, w, h, px(o.hatch_mm * gap).max(1.0), o.hatch_deg + turn, o.writer, origin);
                st.hatch += hs.iter().map(|h| h.1).sum::<usize>();
                out.extend(hs.into_iter().map(|h| h.0));
            }
        }
    }
    Some(out)
}

/// 要照原粗细描满的浓墨小块：眉毛、睫毛、眼线、瞳孔、嘴缝，四周都亮、只有中间一小块黑。
/// 头发、衣褶、背景里的深色又长又连成片，一律只画单线，不然满纸粗线很乱。
fn ink_spots(v: &[u8], fill: &[u8], w: usize, h: usize, r: f32) -> Vec<u8> {
    let long = w.max(h);
    let s = blur(v, w, h, 1);
    // 先扩白再扩黑：窄的深色块被两边的亮色填掉，差多少就是它比两边深多少。一边亮一边暗的边不会算进来
    let k = (long / 90).max(3);
    let lit = extreme(&extreme(&s, w, h, k, true), w, h, k, false);
    let m: Vec<u8> = (0..w * h)
        .map(|i| u8::from(fill[i] == 0 && lit[i] > 120 && (s[i] as f32) < (lit[i] as f32 * 0.55).min(110.0)))
        .collect();
    let m = thick_region(&m, w, h, r, 0);
    let mut out = vec![0u8; w * h];
    let mut seen = vec![false; w * h];
    for i in 0..w * h {
        if m[i] == 0 || seen[i] {
            continue;
        }
        seen[i] = true;
        let mut part = vec![i];
        let (mut next, mut b) = (0, [w, h, 0, 0]);
        while let Some(&i) = part.get(next) {
            next += 1;
            let (x, y) = (i % w, i / w);
            b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
            for (xx, yy) in neighbors(w, h, &m, x, y) {
                if !seen[yy * w + xx] {
                    seen[yy * w + xx] = true;
                    part.push(yy * w + xx);
                }
            }
        }
        if (b[2] - b[0]).max(b[3] - b[1]) < long / 9 {
            for i in part {
                out[i] = 1;
            }
        }
    }
    out
}

/// 照片里要排线的暗部：0 不排，1 排一层，2 最暗、排两层，3 比周围暗得多的小块（瞳孔），排密一点。
fn dark_region(v: &[u8], w: usize, h: usize, o: &LineArtOpts, amin: usize) -> Vec<u8> {
    if o.force_single || o.dark <= 0 {
        return vec![0; w * h];
    }
    let dark = o.dark.min(100) as f32;
    let s = blur(v, w, h, (w.max(h) / 300).max(1));
    // 整张都暗的照片（夜景）只排其中最暗的那部分，不然满纸都是线
    let mut hist = [0usize; 256];
    for &p in &s {
        hist[p as usize] += 1;
    }
    let most = (s.len() as f32 * dark / 60.0) as usize;
    let mut sum = 0;
    let cap = (0..255).find(|&i| {
        sum += hist[i];
        sum > most
    });
    let thr = (dark * 2.6).min(cap.unwrap_or(255) as f32);
    let level = |t: f32| {
        // 从够暗的地方往旁边差不多暗的地方铺开：一件黑衣服整件排，不会东一块西一块
        let mut m: Vec<u8> = s.iter().map(|&p| u8::from((p as f32) < t)).collect();
        let mut todo: Vec<usize> = (0..m.len()).filter(|&i| m[i] != 0).collect();
        while let Some(i) = todo.pop() {
            let (x, y) = (i % w, i / w);
            for j in [
                (x > 0).then(|| i - 1),
                (x + 1 < w).then(|| i + 1),
                (y > 0).then(|| i - w),
                (y + 1 < h).then(|| i + w),
            ]
            .into_iter()
            .flatten()
            {
                if m[j] == 0 && (s[j] as f32) < t * 1.6 {
                    m[j] = 1;
                    todo.push(j);
                }
            }
        }
        crate::edge::despeckle_mask(w, h, &mut m, amin * 8);
        // 中间漏的小洞（布纹、褶子的反光）补上，不然排线碎成一块一块；真的亮块（扣子、徽章）留着
        let mut hole: Vec<u8> = m.iter().zip(&s).map(|(m, &p)| u8::from(*m == 0 && (p as f32) < t * 2.6)).collect();
        let all = hole.clone();
        crate::edge::despeckle_mask(w, h, &mut hole, (w.max(h) / 22) * (w.max(h) / 22));
        for (m, (a, b)) in m.iter_mut().zip(all.iter().zip(&hole)) {
            *m |= a & (1 - b);
        }
        m
    };
    let mut fill = level(thr);
    for (f, d) in fill.iter_mut().zip(level(thr * 0.45)) {
        *f += *f & d;
    }
    let long = w.max(h);
    let around = blur(v, w, h, long / 60);
    let near = blur(v, w, h, (long / 500).max(1));
    let mut spot: Vec<u8> = (0..w * h).map(|i| u8::from(near[i] < 150 && (near[i] as f32) < around[i] as f32 * 0.72)).collect();
    // 只要成团的小块：细线、长条的影子不算，大片的上面已经排了
    let r = long as f32 / 260.0;
    let d = distance(&spot, w, h, true);
    let core: Vec<u8> = d.iter().map(|&d| u8::from(d >= r)).collect();
    let to_core = distance(&core.iter().map(|c| 1 - c).collect::<Vec<u8>>(), w, h, false);
    for (s, t) in spot.iter_mut().zip(&to_core) {
        *s &= u8::from(*t <= r);
    }
    let mut big = spot.clone();
    crate::edge::despeckle_mask(w, h, &mut big, (long / 18) * (long / 18));
    for ((f, s), b) in fill.iter_mut().zip(&spot).zip(&big) {
        if *f == 0 && *s != 0 && *b == 0 {
            *f = 3;
        }
    }
    fill
}

/// 墨有多深：1 是全黑，没有墨也按 1 算。取最深的那一成，横格线、纸纹这些淡的不影响。
fn ink_depth(v: &[u8]) -> f32 {
    let mut hist = [0usize; 256];
    for &p in v {
        hist[p as usize] += 1;
    }
    let ink: usize = hist[..215].iter().sum();
    if ink < v.len() / 5000 {
        return 1.0;
    }
    let mut sum = 0;
    for (i, n) in hist.iter().enumerate() {
        sum += n;
        if sum * 10 >= ink {
            return 1.0 - i as f32 / 255.0;
        }
    }
    1.0
}

/// 笔画的半宽（像素）：各处中线到边的距离的中位数。
fn stroke_half(m: &[u8], w: usize, h: usize) -> f32 {
    let d = distance(m, w, h, true);
    let mut c = Vec::new();
    for y in 1..h.saturating_sub(1) {
        for x in 1..w.saturating_sub(1) {
            let i = y * w + x;
            // 左右、上下至少一个方向上是最厚的地方
            if d[i] >= 1.0 && ((d[i] > d[i - 1] && d[i] >= d[i + 1]) || (d[i] > d[i - w] && d[i] >= d[i + w])) {
                c.push(d[i]);
            }
        }
    }
    if c.is_empty() {
        return 0.0;
    }
    let k = c.len() / 2;
    *c.select_nth_unstable_by(k, f32::total_cmp).1
}

// ==================== 图像清理 ====================

fn clean(g: &[u8], w: usize, h: usize, o: &LineArtOpts, st: &mut Stats) -> Vec<u8> {
    let mut v = g.to_vec();
    if o.bg_fix > 0 {
        let (mut bg, spread) = background(g, w, h);
        if o.source == Source::Lines {
            follow_shadow(g, w, h, o.bg_fix, &mut bg);
        }
        if spread > 18 {
            st.bg_fixed = true;
        }
        let k = o.bg_fix.clamp(0, 100) as f32 / 100.0;
        for (p, b) in v.iter_mut().zip(&bg) {
            let x = *p as f32;
            let norm = (x * 255.0 / (*b).max(1) as f32).min(255.0);
            *p = (x + (norm - x) * k).round().clamp(0.0, 255.0) as u8;
        }
    }
    if o.boost > 0 {
        let gamma = 1.0 + o.boost.clamp(0, 100) as f32 / 25.0;
        let lut: Vec<u8> = (0..256)
            .map(|i| (255.0 * (i as f32 / 255.0).powf(gamma)).round() as u8)
            .collect();
        for p in &mut v {
            *p = lut[*p as usize];
        }
    }
    v
}

/// 边缘清楚的影子（手、手机挡的光）：分块估的底色跟不上，影子会整片当成墨。
/// 这里再估一份紧跟明暗的底色（把笔画抹掉后的亮度）：比周围纸只暗一些的算影子，用这份；
/// 暗得多的是真的色块，还用原来的。校正越强，越深的也当成影子。
fn follow_shadow(g: &[u8], w: usize, h: usize, fix: i32, bg: &mut [u8]) {
    let r = (w.max(h) / 55).max(4);
    let near = extreme(&extreme(&blur(g, w, h, 1), w, h, r, true), w, h, r, false);
    // 取最亮的会被纸纹、噪点带高：再把不是笔画的点平均一遍
    let paper: Vec<bool> = g.iter().zip(&near).map(|(&p, &n)| p as f32 > n as f32 * 0.86).collect();
    let part = |f: &dyn Fn(usize) -> u8| blur(&(0..w * h).map(f).collect::<Vec<u8>>(), w, h, (r / 3).max(2));
    let sum = part(&|i| if paper[i] { g[i] } else { 0 });
    let cover = part(&|i| if paper[i] { 255 } else { 0 });
    let near = (0..w * h).map(|i| match cover[i] {
        0..=24 => near[i] as f32,
        c => (sum[i] as f32 * 255.0 / c as f32).min(near[i] as f32),
    });
    let lim = 1.0 - 0.75 * fix.clamp(0, 100) as f32 / 100.0;
    for (b, n) in bg.iter_mut().zip(near) {
        let k = ((n / (*b).max(1) as f32 - lim) / 0.06).clamp(0.0, 1.0);
        *b = (*b as f32 + (n - *b as f32) * k).round().max(1.0) as u8;
    }
}

/// 每个点周围 `r` 格里最亮（`max`）或最暗的值。
fn extreme(v: &[u8], w: usize, h: usize, r: usize, max: bool) -> Vec<u8> {
    // 一行一行用单调队列
    let run = |get: &dyn Fn(usize) -> u8, n: usize, put: &mut dyn FnMut(usize, u8)| {
        let mut q: VecDeque<(usize, u8)> = VecDeque::new();
        for i in 0..n + r {
            if i < n {
                let x = get(i);
                while q.back().is_some_and(|b| if max { b.1 <= x } else { b.1 >= x }) {
                    q.pop_back();
                }
                q.push_back((i, x));
            }
            if i >= r {
                let c = i - r;
                while q.front().is_some_and(|f| f.0 + r < c) {
                    q.pop_front();
                }
                put(c, q.front().map_or(0, |f| f.1));
            }
        }
    };
    let mut a = vec![0u8; w * h];
    for y in 0..h {
        run(&|x| v[y * w + x], w, &mut |x, p| a[y * w + x] = p);
    }
    let mut out = vec![0u8; w * h];
    for x in 0..w {
        run(&|y| a[y * w + x], h, &mut |y, p| out[y * w + x] = p);
    }
    out
}

/// 纸张底色：分块取亮处（第 90 百分位）。比附近的块暗一大截的块是整块墨（头发、色块），
/// 不是阴影——阴影是慢慢变暗的——这些块用周围的纸色补上。最后平滑一下，双线性插回每个像素。
/// 返回底色和各块底色的落差。
fn background(g: &[u8], w: usize, h: usize) -> (Vec<u8>, i32) {
    let b = (w.max(h) / 20).clamp(8, 80);
    let (gw, gh) = (w.div_ceil(b), h.div_ceil(b));
    let pct = |hist: &[u32; 256], n: u32| {
        let target = (n as f32 * 0.9) as u32;
        let mut acc = 0;
        for (i, &c) in hist.iter().enumerate() {
            acc += c;
            if acc > target {
                return i as f32;
            }
        }
        255.0
    };
    let mut all = [0u32; 256];
    for &p in g {
        all[p as usize] += 1;
    }
    let floor = pct(&all, g.len() as u32) * 0.3;
    let mut grid = vec![0f32; gw * gh];
    for gy in 0..gh {
        for gx in 0..gw {
            let mut hist = [0u32; 256];
            let mut n = 0;
            for y in gy * b..((gy + 1) * b).min(h) {
                for x in gx * b..((gx + 1) * b).min(w) {
                    hist[g[y * w + x] as usize] += 1;
                    n += 1;
                }
            }
            grid[gy * gw + gx] = pct(&hist, n);
        }
    }
    let around = |grid: &[f32], f: fn(f32, f32) -> f32, avg: bool| -> Vec<f32> {
        let mut out = vec![0f32; grid.len()];
        for gy in 0..gh {
            for gx in 0..gw {
                let (mut acc, mut n) = (if avg { 0.0 } else { f32::MIN }, 0.0);
                for yy in gy.saturating_sub(1)..(gy + 2).min(gh) {
                    for xx in gx.saturating_sub(1)..(gx + 2).min(gw) {
                        acc = f(acc, grid[yy * gw + xx]);
                        n += 1.0;
                    }
                }
                out[gy * gw + gx] = if avg { acc / n } else { acc };
            }
        }
        out
    };
    for _ in 0..12 {
        // 两格以内最亮的块
        let mut ink = vec![false; grid.len()];
        for gy in 0..gh {
            for gx in 0..gw {
                let mut m = 0f32;
                for yy in gy.saturating_sub(2)..(gy + 3).min(gh) {
                    for xx in gx.saturating_sub(2)..(gx + 3).min(gw) {
                        m = m.max(grid[yy * gw + xx]);
                    }
                }
                ink[gy * gw + gx] = grid[gy * gw + gx] < m * 0.75;
            }
        }
        if !ink.contains(&true) || ink.iter().all(|&b| b) {
            break;
        }
        // 墨块从外往里用旁边的纸色补
        let mut todo = ink;
        while todo.contains(&true) {
            let mut next = todo.clone();
            let mut moved = false;
            for gy in 0..gh {
                for gx in 0..gw {
                    let i = gy * gw + gx;
                    if !todo[i] {
                        continue;
                    }
                    let (mut s, mut n) = (0.0, 0.0);
                    for yy in gy.saturating_sub(1)..(gy + 2).min(gh) {
                        for xx in gx.saturating_sub(1)..(gx + 2).min(gw) {
                            if !todo[yy * gw + xx] {
                                s += grid[yy * gw + xx];
                                n += 1.0;
                            }
                        }
                    }
                    if n > 0.0 {
                        grid[i] = s / n;
                        next[i] = false;
                        moved = true;
                    }
                }
            }
            todo = next;
            if !moved {
                break;
            }
        }
    }
    let grid: Vec<f32> = around(&grid, |a, b| a + b, true)
        .into_iter()
        .map(|v| v.max(floor))
        .collect();
    let (lo, hi) = grid
        .iter()
        .fold((f32::MAX, f32::MIN), |(a, b), &v| (a.min(v), b.max(v)));
    let mut bg = vec![0u8; w * h];
    for y in 0..h {
        let fy = ((y as f32 + 0.5) / b as f32 - 0.5).clamp(0.0, (gh - 1) as f32);
        let (y0, ty) = (fy.floor() as usize, fy.fract());
        let y1 = (y0 + 1).min(gh - 1);
        for x in 0..w {
            let fx = ((x as f32 + 0.5) / b as f32 - 0.5).clamp(0.0, (gw - 1) as f32);
            let (x0, tx) = (fx.floor() as usize, fx.fract());
            let x1 = (x0 + 1).min(gw - 1);
            let top = grid[y0 * gw + x0] * (1.0 - tx) + grid[y0 * gw + x1] * tx;
            let bot = grid[y1 * gw + x0] * (1.0 - tx) + grid[y1 * gw + x1] * tx;
            bg[y * w + x] = (top * (1.0 - ty) + bot * ty).round().clamp(1.0, 255.0) as u8;
        }
    }
    (bg, (hi - lo) as i32)
}

/// 两遍方框模糊，近似高斯。每个点把窗口里的值从小到大依次加起来：这里换成整行整行地加（能用上向量指令、
/// 不跨行跳着读）、分几个线程做，每个点相加的先后不变，结果和一个点一个点加逐位相同。
fn blur(v: &[u8], w: usize, h: usize, r: usize) -> Vec<u8> {
    let mut a: Vec<f32> = v.iter().map(|&p| p as f32).collect();
    if w == 0 || h == 0 {
        return Vec::new();
    }
    // 窗口完整的那一段：左右都够 r 个
    let (l, n) = (r.min(w), w.saturating_sub(2 * r));
    for _ in 0..2 {
        let tmp = crate::pencil::rows(w, h, |y, row: &mut [f32]| {
            let s = &a[y * w..(y + 1) * w];
            if n > 0 {
                let mid = &mut row[l..l + n];
                for k in 0..=2 * r {
                    for (o, p) in mid.iter_mut().zip(&s[k..k + n]) {
                        *o += p;
                    }
                }
                let len = (2 * r + 1) as f32;
                mid.iter_mut().for_each(|o| *o /= len);
            }
            for x in (0..w).filter(|x| n == 0 || !(l..l + n).contains(x)) {
                let (lo, hi) = (x.saturating_sub(r), (x + r + 1).min(w));
                row[x] = s[lo..hi].iter().sum::<f32>() / (hi - lo) as f32;
            }
        });
        a = crate::pencil::rows(w, h, |y, row: &mut [f32]| {
            let (lo, hi) = (y.saturating_sub(r), (y + r + 1).min(h));
            for yy in lo..hi {
                for (o, p) in row.iter_mut().zip(&tmp[yy * w..(yy + 1) * w]) {
                    *o += p;
                }
            }
            let len = (hi - lo) as f32;
            row.iter_mut().for_each(|o| *o /= len);
        });
    }
    a.into_iter()
        .map(|p| p.round().clamp(0.0, 255.0) as u8)
        .collect()
}

/// 原来的写法，对照用。
#[cfg(test)]
fn blur_plain(v: &[u8], w: usize, h: usize, r: usize) -> Vec<u8> {
    let mut a: Vec<f32> = v.iter().map(|&p| p as f32).collect();
    let mut tmp = vec![0f32; w * h];
    for _ in 0..2 {
        for y in 0..h {
            for x in 0..w {
                let (lo, hi) = (x.saturating_sub(r), (x + r + 1).min(w));
                tmp[y * w + x] = a[y * w + lo..y * w + hi].iter().sum::<f32>() / (hi - lo) as f32;
            }
        }
        for y in 0..h {
            let (lo, hi) = (y.saturating_sub(r), (y + r + 1).min(h));
            for x in 0..w {
                a[y * w + x] = (lo..hi).map(|yy| tmp[yy * w + x]).sum::<f32>() / (hi - lo) as f32;
            }
        }
    }
    a.into_iter()
        .map(|p| p.round().clamp(0.0, 255.0) as u8)
        .collect()
}

/// 缩放 `k` 倍后的大小。
fn scaled(w: usize, h: usize, k: f32) -> (usize, usize) {
    (((w as f32 * k).round() as usize).max(1), ((h as f32 * k).round() as usize).max(1))
}

/// 按面积平均缩小到长边不超过 `limit`。
pub fn shrink(g: &[u8], w: usize, h: usize, limit: usize) -> (Vec<u8>, usize, usize) {
    if w.max(h) <= limit {
        return (g.to_vec(), w, h);
    }
    let (nw, nh) = scaled(w, h, limit as f32 / w.max(h) as f32);
    let mut out = vec![0u8; nw * nh];
    for y in 0..nh {
        let (sy0, sy1) = (y * h / nh, ((y + 1) * h / nh).max(y * h / nh + 1));
        for x in 0..nw {
            let (sx0, sx1) = (x * w / nw, ((x + 1) * w / nw).max(x * w / nw + 1));
            let mut s = 0u32;
            for yy in sy0..sy1 {
                for xx in sx0..sx1 {
                    s += g[yy * w + xx] as u32;
                }
            }
            out[y * nw + x] = (s / ((sy1 - sy0) * (sx1 - sx0)) as u32) as u8;
        }
    }
    (out, nw, nh)
}

/// 双线性放大 `k` 倍。
fn enlarge(g: &[u8], w: usize, h: usize, k: f32) -> (Vec<u8>, usize, usize) {
    let (nw, nh) = scaled(w, h, k);
    let mut out = vec![0u8; nw * nh];
    for y in 0..nh {
        let fy = ((y as f32 + 0.5) / k - 0.5).clamp(0.0, (h - 1) as f32);
        let (y0, ty) = (fy.floor() as usize, fy.fract());
        let y1 = (y0 + 1).min(h - 1);
        for x in 0..nw {
            let fx = ((x as f32 + 0.5) / k - 0.5).clamp(0.0, (w - 1) as f32);
            let (x0, tx) = (fx.floor() as usize, fx.fract());
            let x1 = (x0 + 1).min(w - 1);
            let px = |xx: usize, yy: usize| g[yy * w + xx] as f32;
            let top = px(x0, y0) * (1.0 - tx) + px(x1, y0) * tx;
            let bot = px(x0, y1) * (1.0 - tx) + px(x1, y1) * tx;
            out[y * nw + x] = (top * (1.0 - ty) + bot * ty).round() as u8;
        }
    }
    (out, nw, nh)
}

/// 到最近背景点（`m` 里为 0 的点）的距离（像素，3-4 倒角近似）。
///
/// `outside_is_bg`：图外面算不算背景。算笔画多粗时贴边的笔迹当作外面是空白（贴边那一圈距离 1）；
/// 算「离粗块多远」时图外不能当作粗块，不然贴着图边的细线全会被当成粗块的一部分。
fn distance(m: &[u8], w: usize, h: usize, outside_is_bg: bool) -> Vec<f32> {
    const BIG: u32 = u32::MAX / 4;
    let mut d: Vec<u32> = m.iter().map(|&p| if p != 0 { BIG } else { 0 }).collect();
    let edge = |x: usize, y: usize| x == 0 || y == 0 || x + 1 == w || y + 1 == h;
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            if d[i] == 0 {
                continue;
            }
            if outside_is_bg && edge(x, y) {
                d[i] = 3;
                continue;
            }
            // 图外的邻点不算
            let mut v = d[i];
            if x > 0 {
                v = v.min(d[i - 1] + 3);
            }
            if y > 0 {
                v = v.min(d[i - w] + 3);
                if x > 0 {
                    v = v.min(d[i - w - 1] + 4);
                }
                if x + 1 < w {
                    v = v.min(d[i - w + 1] + 4);
                }
            }
            d[i] = v;
        }
    }
    for y in (0..h).rev() {
        for x in (0..w).rev() {
            let i = y * w + x;
            if d[i] == 0 || (outside_is_bg && edge(x, y)) {
                continue;
            }
            let mut v = d[i];
            if x + 1 < w {
                v = v.min(d[i + 1] + 3);
            }
            if y + 1 < h {
                v = v.min(d[i + w] + 3);
                if x + 1 < w {
                    v = v.min(d[i + w + 1] + 4);
                }
                if x > 0 {
                    v = v.min(d[i + w - 1] + 4);
                }
            }
            d[i] = v;
        }
    }
    d.into_iter().map(|v| v as f32 / 3.0).collect()
}

/// 笔迹里比 `2r` 宽的部分。`knot`：超出 `2r` 的地方不到这么多像素，算笔画交叉的疙瘩，不要。
fn thick_region(m: &[u8], w: usize, h: usize, r: f32, knot: usize) -> Vec<u8> {
    if r < 1.5 {
        return vec![0; w * h];
    }
    let d = distance(m, w, h, true);
    let mut core: Vec<u8> = d.iter().map(|&v| u8::from(v >= r)).collect();
    crate::edge::despeckle_mask(w, h, &mut core, knot);
    if !core.contains(&1) {
        return core;
    }
    let not_core: Vec<u8> = core.iter().map(|&c| 1 - c).collect();
    // 到粗块芯的距离：图外不是芯
    let to_core = distance(&not_core, w, h, false);
    let mut out: Vec<u8> = (0..w * h)
        .map(|i| u8::from(m[i] != 0 && to_core[i] <= r + 0.5))
        .collect();
    crate::edge::despeckle_mask(w, h, &mut out, (r * r) as usize);
    out
}

// ==================== 中心线 ====================

struct Edge {
    pts: Poly,
    /// 两头所在的像素；闭合小环两头相同。
    a: usize,
    b: usize,
    free_a: bool,
    free_b: bool,
}

const DIRS8: [(isize, isize); 8] = [
    (0, -1),
    (1, 0),
    (0, 1),
    (-1, 0),
    (1, -1),
    (1, 1),
    (-1, 1),
    (-1, -1),
];

fn neighbors(w: usize, h: usize, s: &[u8], x: usize, y: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::with_capacity(8);
    for &(dx, dy) in &DIRS8 {
        let (nx, ny) = (x as isize + dx, y as isize + dy);
        if nx < 0 || ny < 0 || nx as usize >= w || ny as usize >= h {
            continue;
        }
        let (ux, uy) = (nx as usize, ny as usize);
        if s[uy * w + ux] == 0 {
            continue;
        }
        // 两个正交邻点在骨架上时不走斜向捷径
        if dx != 0 && dy != 0 && (s[y * w + ux] != 0 || s[uy * w + x] != 0) {
            continue;
        }
        out.push((ux, uy));
    }
    out
}

/// 细化后拆成一段段：端点或交叉点之间一段，单独的环一段。坐标是原图像素。
fn skeleton_edges(mask: &[u8], w: usize, h: usize) -> Vec<Edge> {
    let (pw, ph) = (w + 2, h + 2);
    let mut s = vec![0u8; pw * ph];
    for y in 0..h {
        for x in 0..w {
            s[(y + 1) * pw + x + 1] = u8::from(mask[y * w + x] != 0);
        }
    }
    zhang_suen_skeleton(pw, ph, &mut s);
    let mut deg = vec![0u8; pw * ph];
    for y in 0..ph {
        for x in 0..pw {
            if s[y * pw + x] != 0 {
                deg[y * pw + x] = neighbors(pw, ph, &s, x, y).len() as u8;
            }
        }
    }
    let key = |a: usize, b: usize| if a < b { (a, b) } else { (b, a) };
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    // 像素中心：坐标约定和深色块外框（`trace_mask_contours`，像素角为整数）、排线一致。
    // 以前用像素序号，中心线比外框和排线偏左上半个像素
    let pt = |i: usize| [(i % pw) as f32 - 0.5, (i / pw) as f32 - 0.5];
    for pass in 0..2 {
        for start in 0..pw * ph {
            let d = deg[start];
            if d == 0 && s[start] != 0 && pass == 0 {
                // 孤立的一个点
                out.push(Edge {
                    pts: vec![pt(start), pt(start)],
                    a: start,
                    b: start,
                    free_a: true,
                    free_b: true,
                });
                continue;
            }
            if d == 0 || (pass == 0 && d == 2) {
                continue;
            }
            let (x, y) = (start % pw, start / pw);
            for (nx, ny) in neighbors(pw, ph, &s, x, y) {
                let next = ny * pw + nx;
                if !seen.insert(key(start, next)) {
                    continue;
                }
                let mut pts = vec![pt(start), pt(next)];
                let (mut prev, mut cur) = (start, next);
                while cur != start && deg[cur] == 2 {
                    let nb = neighbors(pw, ph, &s, cur % pw, cur / pw);
                    let Some(&(qx, qy)) = nb.iter().find(|&&(qx, qy)| qy * pw + qx != prev) else {
                        break;
                    };
                    let q = qy * pw + qx;
                    if !seen.insert(key(cur, q)) {
                        break;
                    }
                    pts.push(pt(q));
                    prev = cur;
                    cur = q;
                }
                out.push(Edge {
                    pts,
                    a: start,
                    b: cur,
                    free_a: deg[start] == 1,
                    free_b: deg[cur] == 1,
                });
            }
        }
    }
    out
}

/// 去毛刺：一头悬空、另一头连在交叉点上、又很短的一段去掉。单独的短段是点，留着。
fn prune(mut edges: Vec<Edge>, spur: f32, st: &mut Stats) -> Vec<Edge> {
    if spur <= 0.0 {
        return edges;
    }
    for _ in 0..2 {
        let mut cnt: HashMap<usize, usize> = HashMap::new();
        for e in &edges {
            *cnt.entry(e.a).or_default() += 1;
            *cnt.entry(e.b).or_default() += 1;
        }
        let before = edges.len();
        edges.retain(|e| {
            let len = length(&e.pts);
            let spur_end = (e.free_a && !e.free_b && cnt[&e.b] >= 3)
                || (e.free_b && !e.free_a && cnt[&e.a] >= 3);
            !(spur_end && len < spur)
        });
        st.spurs += before - edges.len();
        // 交叉点去掉一支后只剩两支的，两头不再算悬空，留给续走去接
        if before == edges.len() {
            break;
        }
    }
    edges
}

/// 在交叉点顺着最直的方向接着走，把一段段连成尽量长的笔画。
fn chain(edges: Vec<Edge>) -> Vec<Poly> {
    let mut at: HashMap<usize, Vec<(usize, bool)>> = HashMap::new();
    for (i, e) in edges.iter().enumerate() {
        at.entry(e.a).or_default().push((i, true));
        at.entry(e.b).or_default().push((i, false));
    }
    let mut used = vec![false; edges.len()];
    let mut out = Vec::new();
    // 先从悬空的一头开始，最后才轮到环
    let mut starts: Vec<(usize, bool)> = Vec::new();
    for (i, e) in edges.iter().enumerate() {
        if e.free_a {
            starts.push((i, true));
        } else if e.free_b {
            starts.push((i, false));
        }
    }
    starts.extend((0..edges.len()).map(|i| (i, true)));
    for (i, from_a) in starts {
        if used[i] {
            continue;
        }
        used[i] = true;
        let e = &edges[i];
        let mut line = e.pts.clone();
        if !from_a {
            line.reverse();
        }
        let mut node = if from_a { e.b } else { e.a };
        loop {
            let dir = tail_dir(&line);
            let mut best: Option<(usize, bool, f32)> = None;
            for &(j, is_a) in at.get(&node).map_or(&[][..], Vec::as_slice) {
                if used[j] {
                    continue;
                }
                let p = &edges[j].pts;
                let d = if is_a {
                    head_dir(p)
                } else {
                    head_dir(&p.iter().rev().copied().collect::<Vec<_>>())
                };
                let dot = dir[0] * d[0] + dir[1] * d[1];
                if best.is_none_or(|b| dot > b.2) {
                    best = Some((j, is_a, dot));
                }
            }
            let Some((j, is_a, _)) = best else { break };
            used[j] = true;
            let p = &edges[j].pts;
            if is_a {
                line.extend_from_slice(&p[1..]);
                node = edges[j].b;
            } else {
                line.extend(p.iter().rev().skip(1));
                node = edges[j].a;
            }
        }
        out.push(line);
    }
    out
}

fn unit(dx: f32, dy: f32) -> [f32; 2] {
    let l = dx.hypot(dy);
    if l < 1e-6 {
        [0.0, 0.0]
    } else {
        [dx / l, dy / l]
    }
}

fn tail_dir(p: &[[f32; 2]]) -> [f32; 2] {
    let n = p.len();
    let k = n.saturating_sub(5);
    unit(p[n - 1][0] - p[k][0], p[n - 1][1] - p[k][1])
}

fn head_dir(p: &[[f32; 2]]) -> [f32; 2] {
    let k = (p.len() - 1).min(4);
    unit(p[k][0] - p[0][0], p[k][1] - p[0][1])
}

fn length(p: &[[f32; 2]]) -> f32 {
    p.windows(2)
        .map(|w| (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]))
        .sum()
}

/// 把细化出来的一串像素整理成一笔：先匀掉像素台阶，再顺成曲线。`eps` 是允许偏开原线多少（像素），0 是原样不动；
/// `wave` 是熨平小起伏的最大力度（像素，见 [`calm`]）。
fn simplify(mut p: Poly, smooth: usize, eps: f32, wave: f32) -> Poly {
    if p.len() >= 3 {
        let closed = p.first() == p.last();
        for _ in 0..smooth {
            let src = p.clone();
            for i in 1..p.len() - 1 {
                p[i] = [
                    0.25 * src[i - 1][0] + 0.5 * src[i][0] + 0.25 * src[i + 1][0],
                    0.25 * src[i - 1][1] + 0.5 * src[i][1] + 0.25 * src[i + 1][1],
                ];
            }
            if closed {
                // 闭合的线接头处一样匀，不然那儿留一个小尖
                let (a, b) = (src[src.len() - 2], src[1]);
                p[0] = [0.25 * a[0] + 0.5 * src[0][0] + 0.25 * b[0], 0.25 * a[1] + 0.5 * src[0][1] + 0.25 * b[1]];
                let last = p.len() - 1;
                p[last] = p[0];
            }
        }
    }
    if eps <= 0.0 {
        return rdp(&p, 0.01);
    }
    flow(&p, eps * FIT, wave)
}

// ==================== 顺线 ====================

/// 顺线时允许偏开原线的距离，是折线简化容差的几倍。细化出来的中线会在笔画宽度里左右晃一个像素上下，
/// 要盖过它；再大，小圆圈、小字就开始走样。
const FIT: f32 = 1.6;
/// 曲线拆回小直线段时，直线段离曲线最远多少（像素）：0.02 毫米上下，比笔尖细一个数量级，看不出折角；
/// 再密，锚点成倍地多，机器收指令跟不上反而一顿一顿。
const FLAT: f32 = 0.2;
/// 熨平时一档力度最多能把线挪开多远，按这一档力度的比例算。要比线稿模型的抖动幅度（两三个像素）大，
/// 不然熨不动；再大，真的小弯也被拉直。
const CALM_SHIFT: f32 = 0.15;
/// 拐过这么多度（看前后各一小段的走向）才算尖角，尖角两边各自顺，不抹圆。写字时两笔接在一起（「千」的
/// 撇和竖）夹角常常只有四五十度，定高了会被抹成一道弯，竖也跟着歪。
const CORNER_DEG: f32 = 45.0;

type V2 = [f32; 2];

fn sub(a: V2, b: V2) -> V2 {
    [a[0] - b[0], a[1] - b[1]]
}

fn dot(a: V2, b: V2) -> f32 {
    a[0] * b[0] + a[1] * b[1]
}

fn along(a: V2, d: V2, k: f32) -> V2 {
    [a[0] + d[0] * k, a[1] + d[1] * k]
}

fn bez(c: &[V2; 4], t: f32) -> V2 {
    let s = 1.0 - t;
    let k = [s * s * s, 3.0 * s * s * t, 3.0 * s * t * t, t * t * t];
    [0, 1].map(|i| k[0] * c[0][i] + k[1] * c[1][i] + k[2] * c[2][i] + k[3] * c[3][i])
}

/// 顺成手画那样的线。以前是轻轻匀一遍再抽成折线：线稿模型画的线本身一路小幅左右晃，中线在笔画宽度里也晃，
/// 这些抖动原样留着，抽出来又是几毫米一段的直线、段和段之间带硬拐，机器画出来一节一节的，不像人一笔拉出来的。
/// 现在分三步：真的尖角认出来，线在那儿断开、两边各顺各的；每一段把小起伏熨平（[`calm`]）；再配上离它不超过
/// `tol` 像素、又尽量少拐的光滑曲线（一段段三次贝塞尔，接头处方向连续），拆成够密的小段。两头的位置不动。
fn flow(src: &[V2], tol: f32, wave: f32) -> Poly {
    // 点补密到差不多一个像素一个：外框那样已经抽稀过的线，点太少时曲线会在点和点之间乱跑
    let mut p: Poly = Vec::with_capacity(src.len());
    for &q in src {
        if let Some(&l) = p.last() {
            let d = (q[0] - l[0]).hypot(q[1] - l[1]);
            if d < 1e-4 {
                continue;
            }
            let n = (d / 1.5).ceil() as usize;
            p.extend((1..n).map(|k| along(l, sub(q, l), k as f32 / n as f32)));
        }
        p.push(q);
    }
    let closed = src.first() == src.last() && p.len() >= 2;
    if closed && p.first() != p.last() {
        p.push(p[0]);
    }
    if p.len() < 5 || length(&p) < tol * 4.0 {
        return rdp(src, tol * 0.5);
    }
    let n = p.len();
    // 不重复的点数
    let m = if closed { n - 1 } else { n };
    let get = |i: isize| -> Option<V2> {
        if closed {
            Some(p[i.rem_euclid(m as isize) as usize])
        } else {
            (i >= 0 && (i as usize) < n).then(|| p[i as usize])
        }
    };
    // 尖角：前后各看 arm 这么长，走向差得多、又是附近拐得最狠的一点
    let arm = (tol * 3.0).max(5.0);
    let reach = |i: usize, dir: isize| -> Option<V2> {
        let (mut acc, mut prev, mut k) = (0.0, p[i], i as isize);
        for _ in 0..m {
            k += dir;
            let q = get(k)?;
            acc += (q[0] - prev[0]).hypot(q[1] - prev[1]);
            prev = q;
            if acc >= arm {
                return Some(q);
            }
        }
        None
    };
    let turn: Vec<f32> = (0..m)
        .map(|i| {
            let (Some(a), Some(b)) = (reach(i, -1), reach(i, 1)) else { return 0.0 };
            let (u, v) = (sub(p[i], a), sub(b, p[i]));
            (u[0] * v[1] - u[1] * v[0]).atan2(dot(u, v)).abs().to_degrees()
        })
        .collect();
    let win = (arm * 1.5).ceil() as isize;
    let corners: Vec<usize> = (0..m)
        .filter(|&i| {
            turn[i] > CORNER_DEG
                && (1..=win).all(|k| {
                    let at = |j: isize| {
                        if closed {
                            turn[j.rem_euclid(m as isize) as usize]
                        } else if j >= 0 && (j as usize) < m {
                            turn[j as usize]
                        } else {
                            0.0
                        }
                    };
                    turn[i] > at(i as isize - k) && turn[i] >= at(i as isize + k)
                })
        })
        .collect();
    // 闭合的线从一个尖角起头；没有尖角的（圆圈）接头处两边共用一个方向
    let mut cuts = vec![0];
    if closed {
        if let Some(&c0) = corners.first() {
            p.pop();
            p.rotate_left(c0);
            p.push(p[0]);
            cuts.extend(corners[1..].iter().map(|c| c - c0));
        }
    } else {
        cuts.extend(corners.iter().copied().filter(|&c| c > 0 && c < n - 1));
    }
    cuts.push(n - 1);
    let round = closed && corners.is_empty();
    if wave >= 1.0 {
        let (mut q, mut ends): (Poly, Vec<usize>) = (Vec::new(), vec![0]);
        for w in cuts.windows(2) {
            let part = even(&p[w[0]..=w[1]]);
            let part = if round {
                let mut c = calm(&part[..part.len() - 1], wave, true);
                c.push(c[0]);
                c
            } else {
                calm(&part, wave, false)
            };
            q.pop();
            q.extend(part);
            ends.push(q.len() - 1);
        }
        (p, cuts) = (q, ends);
    }
    let n = p.len();
    let mut s = vec![0.0f32; n];
    for i in 1..n {
        s[i] = s[i - 1] + (p[i][0] - p[i - 1][0]).hypot(p[i][1] - p[i - 1][1]);
    }
    let mut f = Fit { p: &p, s: &s, err: tol * tol, look: (tol * 2.0).max(3.0), out: Vec::new() };
    for w in cuts.windows(2) {
        let (a, b) = (w[0], w[1]);
        let (t1, t2) = if round {
            let t = unit2(sub(p[f.step(0, n - 1)], p[f.step(n - 1, 0)]));
            (t, [-t[0], -t[1]])
        } else {
            (unit2(sub(p[f.step(a, b)], p[a])), unit2(sub(p[f.step(b, a)], p[b])))
        };
        f.cubic(a, b, t1, t2);
    }
    // 先拆得很密，再把多余的点抽掉：直的地方几毫米一个点，弯的地方自然密
    let mut out = vec![p[0]];
    for c in &f.out {
        let bend = |i: usize| {
            let d = [0, 1].map(|k| c[i][k] - 2.0 * c[i + 1][k] + c[i + 2][k]);
            d[0].hypot(d[1])
        };
        let k = (0.75 * bend(0).max(bend(1)) / (FLAT * 0.25)).sqrt().ceil().clamp(1.0, 96.0) as usize;
        out.extend((1..=k).map(|i| if i == k { c[3] } else { bez(c, i as f32 / k as f32) }));
    }
    rdp(&out, FLAT * 0.75)
}

/// 沿线每隔 1 像素取一个点，头尾原样留着。
fn even(p: &[V2]) -> Poly {
    let total = length(p);
    let n = (total.round() as usize).max(1);
    let step = total / n as f32;
    let mut out = Vec::with_capacity(n + 1);
    out.push(p[0]);
    let (mut i, mut done) = (0, 0.0f32);
    for k in 1..n {
        let want = k as f32 * step;
        loop {
            let d = (p[i + 1][0] - p[i][0]).hypot(p[i + 1][1] - p[i][1]);
            if done + d >= want || i + 2 >= p.len() {
                out.push(along(p[i], sub(p[i + 1], p[i]), ((want - done) / d.max(1e-6)).clamp(0.0, 1.0)));
                break;
            }
            done += d;
            i += 1;
        }
    }
    out.push(p[p.len() - 1]);
    out
}

/// 把线上的小起伏熨平，大的形状不动。`p` 是 1 像素一个点的一段线，两头钉住不动；`ring` 时首尾相接成圈。
///
/// 沿线做几档力度的平滑（σ 从 `wave` 起一档档减半）。哪一档把这个点挪得不远（不超过 σ 的
/// [`CALM_SHIFT`]），说明线在这儿只是绕着自己的走势小幅晃，用这一档；一挪就挪远了，说明这儿是真的弯
/// （小圆圈、急转、手指那样的鼓包），退到更弱的一档，直到不动。力度沿线慢慢变，不然两档交界处会错开一截。
fn calm(p: &[V2], wave: f32, ring: bool) -> Poly {
    let n = p.len();
    // 线太短、圈太小，撑不起的力度不用
    let cap = if ring { n as f32 / 16.0 } else { (n as f32 - 1.0) / 5.0 };
    let mut sigmas = Vec::new();
    let mut s = wave;
    while s >= 1.0 {
        if s <= cap {
            sigmas.push(s);
        }
        s *= 0.5;
    }
    if sigmas.is_empty() {
        return p.to_vec();
    }
    sigmas.reverse();
    let at = |j: isize| -> V2 {
        let last = n as isize - 1;
        if ring {
            p[j.rem_euclid(n as isize) as usize]
        } else if j < 0 {
            // 过了头的部分按端点对称着接出去：端点自己不动，端点处的走向也不被带偏
            let q = p[(-j).min(last) as usize];
            [2.0 * p[0][0] - q[0], 2.0 * p[0][1] - q[1]]
        } else if j > last {
            let q = p[(2 * last - j).max(0) as usize];
            [2.0 * p[n - 1][0] - q[0], 2.0 * p[n - 1][1] - q[1]]
        } else {
            p[j as usize]
        }
    };
    let smooth: Vec<Poly> = sigmas
        .iter()
        .map(|&s| {
            // 单用高斯，弧线会往圆心缩（缩 σ²/2r）：线上到处是弧，缩得多了形就走了。窄的一份多取一点、
            // 减去宽的一份，两份的方差正好抵消，弧线几乎不动，小起伏照样熨掉
            let r = (s * 3.6).ceil() as isize;
            let bell = |s: f32| -> (Vec<f32>, f32) {
                let k: Vec<f32> = (-r..=r).map(|t| (-((t * t) as f32) / (2.0 * s * s)).exp()).collect();
                let sum: f32 = k.iter().sum();
                let k: Vec<f32> = k.into_iter().map(|v| v / sum).collect();
                let var = (-r..=r).zip(&k).map(|(t, k)| (t * t) as f32 * k).sum();
                (k, var)
            };
            let ((narrow, v1), (wide, v2)) = (bell(s), bell(s * std::f32::consts::SQRT_2));
            // 核是截断过的，方差不是正好一比二，按实际的算
            let less = v1 / (v2 - v1).max(1e-6);
            let k: Vec<f32> = narrow.iter().zip(&wide).map(|(a, b)| (1.0 + less) * a - less * b).collect();
            (0..n as isize)
                .map(|i| {
                    let mut v = [0.0f32; 2];
                    for (t, k) in (-r..=r).zip(&k) {
                        let q = at(i + t);
                        v = [v[0] + q[0] * k, v[1] + q[1] * k];
                    }
                    v
                })
                .collect()
        })
        .collect();
    // 每个点能用多大力度
    let mut level: Vec<f32> = (0..n)
        .map(|i| {
            (sigmas.iter().zip(&smooth).rev())
                .find(|(s, g)| {
                    let d = sub(g[i], p[i]);
                    d[0].hypot(d[1]) <= (**s * CALM_SHIFT).max(0.5)
                })
                .map_or(0.0, |(s, _)| *s)
        })
        .collect();
    // 离真弯越远才越敢用力：每走 1 像素最多加半档像素
    for _ in 0..if ring { 2 } else { 1 } {
        for i in 1..n {
            level[i] = level[i].min(level[i - 1] + 0.5);
        }
        if ring {
            level[0] = level[0].min(level[n - 1] + 0.5);
        }
        for i in (0..n - 1).rev() {
            level[i] = level[i].min(level[i + 1] + 0.5);
        }
        if ring {
            level[n - 1] = level[n - 1].min(level[0] + 0.5);
        }
    }
    (0..n)
        .map(|i| {
            if !ring && (i == 0 || i == n - 1) {
                return p[i];
            }
            // 夹在两档之间的按比例掺
            let (mut lo, mut lo_p) = (0.0, p[i]);
            for (s, g) in sigmas.iter().zip(&smooth) {
                if level[i] <= *s {
                    return along(lo_p, sub(g[i], lo_p), (level[i] - lo) / (s - lo));
                }
                (lo, lo_p) = (*s, g[i]);
            }
            lo_p
        })
        .collect()
}

fn unit2(v: V2) -> V2 {
    unit(v[0], v[1])
}

/// 给一串点配贝塞尔曲线（Schneider 的做法）：先整段配一条，差得多就在差得最多的那点切开，两半各配各的。
struct Fit<'a> {
    p: &'a [V2],
    /// 从头量到每个点的线长。
    s: &'a [f32],
    /// 允许偏差的平方。
    err: f32,
    /// 估走向时往前后看多远。只看相邻两点的话，像素台阶会把走向带歪。
    look: f32,
    out: Vec<[V2; 4]>,
}

impl Fit<'_> {
    /// 从 `i` 朝 `to` 那头走出 `look` 远的点，不越过 `to`。
    fn step(&self, i: usize, to: usize) -> usize {
        let mut j = i;
        while j != to && (self.s[j] - self.s[i]).abs() < self.look {
            j = if to > i { j + 1 } else { j - 1 };
        }
        j
    }

    /// `a..=b` 这一段，`t1`、`t2` 是两头朝里的走向。
    fn cubic(&mut self, a: usize, b: usize, t1: V2, t2: V2) {
        let (pa, pb) = (self.p[a], self.p[b]);
        if b - a == 1 {
            let d = (pb[0] - pa[0]).hypot(pb[1] - pa[1]) / 3.0;
            self.out.push([pa, along(pa, t1, d), along(pb, t2, d), pb]);
            return;
        }
        let total = (self.s[b] - self.s[a]).max(1e-6);
        let mut u: Vec<f32> = (a..=b).map(|i| (self.s[i] - self.s[a]) / total).collect();
        let (mut split, mut ordered, mut worst) = ((a + b) / 2, true, self.err * 4.0);
        for _ in 0..5 {
            let c = self.shape(a, b, &u, t1, t2);
            let (mut e, mut at) = (0.0f32, (a + b) / 2);
            for i in a + 1..b {
                let d = sub(bez(&c, u[i - a]), self.p[i]);
                if dot(d, d) >= e {
                    (e, at) = (dot(d, d), i);
                }
            }
            if e < self.err && ordered {
                self.out.push(c);
                return;
            }
            split = at;
            if e >= worst {
                break;
            }
            // 每个点在曲线上对着哪儿重新找一遍再配，往往就够贴了
            ordered = self.retime(a, &mut u, &c);
            worst = e;
        }
        let mut tc = unit2(sub(self.p[self.step(split, a)], self.p[self.step(split, b)]));
        if tc == [0.0, 0.0] {
            tc = unit2(sub(pa, pb));
        }
        self.cubic(a, split, t1, tc);
        self.cubic(split, b, [-tc[0], -tc[1]], t2);
    }

    /// 两头的位置和走向定了，只剩两个控制点各伸出去多长：取让曲线离各点最近的。
    fn shape(&self, a: usize, b: usize, u: &[f32], t1: V2, t2: V2) -> [V2; 4] {
        let (pa, pb) = (self.p[a], self.p[b]);
        let (mut c00, mut c01, mut c11, mut x0, mut x1) = (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32);
        for (i, &t) in u.iter().enumerate() {
            let r = 1.0 - t;
            let (b0, b1, b2, b3) = (r * r * r, 3.0 * r * r * t, 3.0 * r * t * t, t * t * t);
            let (a1, a2) = ([t1[0] * b1, t1[1] * b1], [t2[0] * b2, t2[1] * b2]);
            let q = self.p[a + i];
            let d = [0, 1].map(|k| q[k] - pa[k] * (b0 + b1) - pb[k] * (b2 + b3));
            c00 += dot(a1, a1);
            c01 += dot(a1, a2);
            c11 += dot(a2, a2);
            x0 += dot(a1, d);
            x1 += dot(a2, d);
        }
        let chord = sub(pb, pa);
        let len = chord[0].hypot(chord[1]);
        let det = c00 * c11 - c01 * c01;
        let (mut l, mut r) = if det.abs() > 1e-9 {
            ((x0 * c11 - x1 * c01) / det, (c00 * x1 - c01 * x0) / det)
        } else {
            (0.0, 0.0)
        };
        // 算出来伸反了、或者两个控制点互相越过去（曲线会打个小圈）：退回最老实的三分之一
        let tiny = len * 1e-4;
        if l < tiny || r < tiny || !l.is_finite() || !r.is_finite() || l * dot(t1, chord) - r * dot(t2, chord) > len * len {
            l = len / 3.0;
            r = len / 3.0;
        }
        [pa, along(pa, t1, l), along(pb, t2, r), pb]
    }

    /// 每个点挪到曲线上离它最近的地方（牛顿法走一步）。挪乱了顺序就不能用。
    fn retime(&self, a: usize, u: &mut [f32], c: &[V2; 4]) -> bool {
        let d1: [V2; 3] = [0, 1, 2].map(|i| [0, 1].map(|k| 3.0 * (c[i + 1][k] - c[i][k])));
        let d2: [V2; 2] = [0, 1].map(|i| [0, 1].map(|k| 2.0 * (d1[i + 1][k] - d1[i][k])));
        for (i, t) in u.iter_mut().enumerate() {
            let r = 1.0 - *t;
            let q = sub(bez(c, *t), self.p[a + i]);
            let v = [0, 1].map(|k| r * r * d1[0][k] + 2.0 * r * *t * d1[1][k] + *t * *t * d1[2][k]);
            let w = [0, 1].map(|k| r * d2[0][k] + *t * d2[1][k]);
            let den = dot(v, v) + dot(q, w);
            if den.abs() > 1e-6 {
                *t -= dot(q, v) / den;
            }
        }
        u.windows(2).all(|w| w[1] > w[0]) && u[0] >= -1e-3 && u[u.len() - 1] <= 1.0 + 1e-3
    }
}

/// Ramer–Douglas–Peucker；闭合的线先从离起点最远处切成两半。
fn rdp(p: &[[f32; 2]], eps: f32) -> Poly {
    if p.len() < 3 {
        return p.to_vec();
    }
    if p.first() == p.last() {
        let far = (1..p.len() - 1)
            .max_by(|&a, &b| {
                let d = |i: usize| (p[i][0] - p[0][0]).hypot(p[i][1] - p[0][1]);
                d(a).total_cmp(&d(b))
            })
            .unwrap_or(p.len() / 2);
        let mut a = rdp(&p[..=far], eps);
        a.extend_from_slice(&rdp(&p[far..], eps)[1..]);
        return a;
    }
    let mut keep = vec![false; p.len()];
    keep[0] = true;
    keep[p.len() - 1] = true;
    let mut stack = vec![(0, p.len() - 1)];
    while let Some((a, b)) = stack.pop() {
        let (ax, ay, bx, by) = (p[a][0], p[a][1], p[b][0], p[b][1]);
        let (dx, dy) = (bx - ax, by - ay);
        let l = dx.hypot(dy);
        let mut best = (0.0f32, 0usize);
        for (i, q) in p.iter().enumerate().take(b).skip(a + 1) {
            let d = if l < 1e-6 {
                (q[0] - ax).hypot(q[1] - ay)
            } else {
                ((q[0] - ax) * dy - (q[1] - ay) * dx).abs() / l
            };
            if d > best.0 {
                best = (d, i);
            }
        }
        if best.0 > eps {
            keep[best.1] = true;
            stack.push((a, best.1));
            stack.push((best.1, b));
        }
    }
    p.iter()
        .zip(keep)
        .filter(|(_, k)| *k)
        .map(|(q, _)| *q)
        .collect()
}

// ==================== 排线 ====================

/// 深色块排线：按角度一行行扫，落在块里的部分画一笔。`zig` 时相邻两行能连就连成之字形。
/// 返回每笔和这笔里有几条排线。
///
/// 行的位置按整张图的坐标排（`origin` 是这张图左上角在整张图里的位置）：行在整图法向上落在
/// `(k + 0.5) × gap`。以前从这张图自己的边起排，细节框里的排线和框外的错开半行。
fn hatch(m: &[u8], w: usize, h: usize, gap: f32, deg: f32, zig: bool, origin: [f32; 2]) -> Vec<(Poly, usize)> {
    let (s, c) = deg.to_radians().sin_cos();
    let (u, n) = ([c, s], [-s, c]);
    let corners = [
        [0.0, 0.0],
        [w as f32, 0.0],
        [0.0, h as f32],
        [w as f32, h as f32],
    ];
    let proj = |a: [f32; 2], p: [f32; 2]| a[0] * p[0] + a[1] * p[1];
    let (dmin, dmax) = corners.iter().fold((f32::MAX, f32::MIN), |(a, b), &p| {
        (a.min(proj(n, p)), b.max(proj(n, p)))
    });
    let (tmin, tmax) = corners.iter().fold((f32::MAX, f32::MIN), |(a, b), &p| {
        (a.min(proj(u, p)), b.max(proj(u, p)))
    });
    let at = |d: f32, t: f32| [n[0] * d + u[0] * t, n[1] * d + u[1] * t];
    let inside = |p: [f32; 2]| {
        p[0] >= 0.0
            && p[1] >= 0.0
            && (p[0] as usize) < w
            && (p[1] as usize) < h
            && m[p[1] as usize * w + p[0] as usize] != 0
    };
    let mut rows: Vec<(f32, Vec<(f32, f32)>)> = Vec::new();
    let shift = proj(n, origin);
    let mut d = (((dmin + shift) / gap - 0.5).ceil() + 0.5) * gap - shift;
    while d < dmax {
        let mut runs = Vec::new();
        let mut open: Option<f32> = None;
        let mut t = tmin;
        while t <= tmax {
            match (inside(at(d, t)), open) {
                (true, None) => open = Some(t),
                (false, Some(t0)) => {
                    if t - t0 >= 1.5 {
                        runs.push((t0, t - 0.7));
                    }
                    open = None;
                }
                _ => {}
            }
            t += 0.7;
        }
        if let Some(t0) = open {
            if tmax - t0 >= 1.5 {
                runs.push((t0, tmax));
            }
        }
        rows.push((d, runs));
        d += gap;
    }
    let mut used: Vec<Vec<bool>> = rows.iter().map(|r| vec![false; r.1.len()]).collect();
    let mut out = Vec::new();
    for r in 0..rows.len() {
        for k in 0..rows[r].1.len() {
            if used[r][k] {
                continue;
            }
            used[r][k] = true;
            let (t0, t1) = rows[r].1[k];
            let d = rows[r].0;
            let mut line = vec![at(d, t0), at(d, t1)];
            let mut count = 1;
            let (mut row, mut end, mut fwd) = (r, t1, true);
            while zig && row + 1 < rows.len() {
                let nd = rows[row + 1].0;
                // 下一行里离这一笔末端最近、连线又不出块的一段
                let pick = rows[row + 1]
                    .1
                    .iter()
                    .enumerate()
                    .filter(|(j, _)| !used[row + 1][*j])
                    .find(|(_, &(a, b))| {
                        let near = if fwd { b } else { a };
                        (near - end).abs() <= gap * 3.0 && {
                            let (p, q) = (at(rows[row].0, end), at(nd, near));
                            (1..4).all(|i| {
                                let f = i as f32 / 4.0;
                                inside([p[0] + (q[0] - p[0]) * f, p[1] + (q[1] - p[1]) * f])
                            })
                        }
                    });
                let Some((j, &(a, b))) = pick else { break };
                used[row + 1][j] = true;
                let (near, far) = if fwd { (b, a) } else { (a, b) };
                line.push(at(nd, near));
                line.push(at(nd, far));
                count += 1;
                row += 1;
                end = far;
                fwd = !fwd;
            }
            out.push((line, count));
        }
    }
    out
}

// ==================== 收尾 ====================

fn svg_polys(p: &bh_svg::Path) -> Vec<Poly> {
    let mut out: Vec<Poly> = Vec::new();
    for (i, &k) in p.kinds.iter().enumerate() {
        let q = [p.xy[2 * i], p.xy[2 * i + 1]];
        if k == bh_svg::MOVE || out.is_empty() {
            out.push(vec![q]);
        } else if let Some(l) = out.last_mut() {
            l.push(q);
        }
    }
    for l in &mut out {
        if l.len() >= 3 && l.first() != l.last() {
            l.push(l[0]);
        }
    }
    out.retain(|l| l.len() >= 2);
    out
}

/// 线段 `a→b` 落在框里（不含框边）的那一段参数区间 `(t0, t1)`，没有就是 `None`。Liang-Barsky 裁剪。
fn inside_span(a: [f32; 2], b: [f32; 2], bx: [f32; 4]) -> Option<(f32, f32)> {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let (mut t0, mut t1) = (0.0f32, 1.0f32);
    for (p, q) in [
        (-dx, a[0] - bx[0]),
        (dx, bx[2] - a[0]),
        (-dy, a[1] - bx[1]),
        (dy, bx[3] - a[1]),
    ] {
        if p == 0.0 {
            // 和这条框边平行：在框外（或正好压在框边上）就整段不在框里
            if q <= 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                t0 = t0.max(r);
            } else {
                t1 = t1.min(r);
            }
        }
    }
    // 只擦过框边、或者只碰到一个角，不算进框
    if t1 - t0 <= 1e-6 {
        return None;
    }
    let m = (t0 + t1) / 2.0;
    let c = [a[0] + dx * m, a[1] + dy * m];
    let inn = c[0] > bx[0] && c[0] < bx[2] && c[1] > bx[1] && c[1] < bx[3];
    inn.then_some((t0, t1))
}

/// 把框里的部分剪掉：线段按框边切开，框外的留下，框里的交给细节框重新描。
/// 以前只看顶点在不在框里，两个顶点都在框外、中间穿过框的长线整条留着（框里画两遍），
/// 一头在框里的那段整段丢掉（框边上留个缺口）。
fn clip_out(polys: Vec<Poly>, b: [f32; 4]) -> Vec<Poly> {
    let push = |cur: &mut Poly, p: [f32; 2]| {
        if cur.last() != Some(&p) {
            cur.push(p);
        }
    };
    let mut out = Vec::new();
    for p in polys {
        let closed = p.len() >= 3 && p.first() == p.last();
        let first_out = out.len();
        let mut cut = false;
        let mut cur: Poly = Vec::new();
        if p.len() == 1 {
            out.push(p);
            continue;
        }
        for s in p.windows(2) {
            let (a, c) = (s[0], s[1]);
            match inside_span(a, c, b) {
                None => {
                    push(&mut cur, a);
                    push(&mut cur, c);
                }
                Some((t0, t1)) => {
                    cut = true;
                    let at = |t: f32| [a[0] + (c[0] - a[0]) * t, a[1] + (c[1] - a[1]) * t];
                    if t0 > 0.0 {
                        push(&mut cur, a);
                        push(&mut cur, at(t0));
                    }
                    if cur.len() >= 2 {
                        out.push(std::mem::take(&mut cur));
                    }
                    cur.clear();
                    if t1 < 1.0 {
                        cur.push(at(t1));
                        push(&mut cur, c);
                    }
                }
            }
        }
        if cur.len() >= 2 {
            out.push(cur);
        }
        // 闭合的线被切开后，最后一段和第一段在起点处本来是连着的，接回成一笔
        if closed && cut && out.len() >= first_out + 2 {
            let (head, tail) = (out[first_out][0], *out[out.len() - 1].last().unwrap_or(&[f32::NAN; 2]));
            if head == tail {
                let last = out.pop().unwrap_or_default();
                let first = std::mem::replace(&mut out[first_out], last);
                out[first_out].extend(first.into_iter().skip(1));
            }
        }
    }
    out
}

/// 只留框里的部分（[`clip_out`] 的另一半）：细节框多留了一圈余量处理，处理完把余量剪掉。
/// 压在框边上的线段不算框里（[`inside_span`]），那部分由框外的粗处理留着，不会画两遍。
fn clip_in(polys: Vec<Poly>, b: [f32; 4]) -> Vec<Poly> {
    let inside = |p: [f32; 2]| p[0] > b[0] && p[0] < b[2] && p[1] > b[1] && p[1] < b[3];
    let mut out = Vec::new();
    for p in polys {
        if p.len() == 1 {
            if inside(p[0]) {
                out.push(p);
            }
            continue;
        }
        let closed = p.len() >= 3 && p.first() == p.last();
        let first_out = out.len();
        let mut cut = false;
        let mut cur: Poly = Vec::new();
        for s in p.windows(2) {
            let (a, c) = (s[0], s[1]);
            let Some((t0, t1)) = inside_span(a, c, b) else {
                cut = true;
                if cur.len() >= 2 {
                    out.push(std::mem::take(&mut cur));
                }
                cur.clear();
                continue;
            };
            let at = |t: f32| [a[0] + (c[0] - a[0]) * t, a[1] + (c[1] - a[1]) * t];
            if t0 > 0.0 || cur.is_empty() {
                // 从框外进来：另起一段
                cut |= t0 > 0.0;
                if cur.len() >= 2 {
                    out.push(std::mem::take(&mut cur));
                }
                cur.clear();
                cur.push(at(t0));
            }
            let q = at(t1);
            if cur.last() != Some(&q) || cur.len() == 1 {
                cur.push(q);
            }
            if t1 < 1.0 {
                // 出框了
                cut = true;
                if cur.len() >= 2 {
                    out.push(std::mem::take(&mut cur));
                }
                cur.clear();
            }
        }
        if cur.len() >= 2 {
            out.push(cur);
        }
        // 闭合的线被切开后，最后一段和第一段在起点处本来是连着的，接回成一笔
        if closed && cut && out.len() >= first_out + 2 {
            let (head, tail) = (out[first_out][0], *out[out.len() - 1].last().unwrap_or(&[f32::NAN; 2]));
            if head == tail {
                let last = out.pop().unwrap_or_default();
                let first = std::mem::replace(&mut out[first_out], last);
                out[first_out].extend(first.into_iter().skip(1));
            }
        }
    }
    out
}

/// 就近排序：每笔写完找最近的下一笔（可以倒着写），离得比 `gap` 还近就不抬笔直接连上。
fn order(polys: Vec<Poly>, gap: f32, st: &mut Stats) -> Vec<Poly> {
    let polys: Vec<Poly> = polys.into_iter().filter(|p| p.len() >= 2).collect();
    if polys.is_empty() {
        return polys;
    }
    // 按格子分桶找最近的端点
    let cell = 24.0f32;
    let key = |p: [f32; 2]| ((p[0] / cell).floor() as i32, (p[1] / cell).floor() as i32);
    let mut grid: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
    for (i, p) in polys.iter().enumerate() {
        grid.entry(key(p[0])).or_default().push(i);
        let e = key(p[p.len() - 1]);
        if e != key(p[0]) {
            grid.entry(e).or_default().push(i);
        }
    }
    let mut used = vec![false; polys.len()];
    let mut left = polys.len();
    let mut out: Vec<Poly> = Vec::new();
    let mut cur = [0.0f32, 0.0];
    let mut scan = VecDeque::new();
    while left > 0 {
        // 从近到远一圈圈找
        let (cx, cy) = key(cur);
        let mut best: Option<(usize, bool, f32)> = None;
        let mut ring: i32 = 0;
        loop {
            scan.clear();
            for dy in -ring..=ring {
                for dx in -ring..=ring {
                    if dx.abs() == ring || dy.abs() == ring {
                        scan.push_back((cx + dx, cy + dy));
                    }
                }
            }
            for k in &scan {
                for &i in grid.get(k).map_or(&[][..], Vec::as_slice) {
                    if used[i] {
                        continue;
                    }
                    let p = &polys[i];
                    for (rev, q) in [(false, p[0]), (true, p[p.len() - 1])] {
                        let d = (q[0] - cur[0]).hypot(q[1] - cur[1]);
                        if best.is_none_or(|b| d < b.2) {
                            best = Some((i, rev, d));
                        }
                    }
                }
            }
            // 找到的点比下一圈的最近距离还近才算定了
            if best.is_some_and(|b| b.2 <= ring as f32 * cell) || ring > 4000 {
                break;
            }
            ring += 1;
        }
        let Some((i, rev, d)) = best else { break };
        used[i] = true;
        left -= 1;
        let mut p = polys[i].clone();
        if rev {
            p.reverse();
        }
        cur = p[p.len() - 1];
        // 顺着笔画方向的缝才连，免得把并排的两笔横着连上
        let along = |last: &Poly| {
            let t = tail_dir(last);
            let j = unit(
                p[0][0] - last[last.len() - 1][0],
                p[0][1] - last[last.len() - 1][1],
            );
            d < 1.5 || t[0] * j[0] + t[1] * j[1] > 0.5
        };
        match out.last_mut() {
            Some(last) if d <= gap && along(last) => {
                st.joins += 1;
                last.extend(p);
            }
            _ => out.push(p),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canvas(w: usize, h: usize, f: impl Fn(usize, usize) -> u8) -> RasterCanvas {
        let gray: Vec<u8> = (0..w * h).map(|i| f(i % w, i / w)).collect();
        RasterCanvas {
            width: w,
            height: h,
            dot_gray: gray.clone(),
            gray,
            downsample_scale: 1.0,
        }
    }

    /// 手机照的手写稿：左亮右暗的灰纸，几条浅灰的线，一块深色方块，撒了一些噪点。
    fn photo() -> RasterCanvas {
        canvas(400, 300, |x, y| {
            let paper = 215.0 - x as f32 * 0.25;
            let mut v = paper;
            // 横线、竖线、斜线
            if (60..=62).contains(&y) && (40..360).contains(&x) {
                v = paper - 70.0;
            }
            if (200..=202).contains(&x) && (80..260).contains(&y) {
                v = paper - 70.0;
            }
            if x.abs_diff(y + 20) <= 1 && (100..240).contains(&y) {
                v = paper - 70.0;
            }
            // 深色块
            if (280..340).contains(&x) && (180..250).contains(&y) {
                v = 30.0;
            }
            // 噪点
            if (x * 7 + y * 13) % 997 == 0 {
                v = 40.0;
            }
            v as u8
        })
    }

    #[test]
    fn shadowed_photo_gives_clean_lines_and_hatched_block() {
        let img = photo();
        let r = convert(&img, &preset(0), &[]);
        assert!(r.stats.bg_fixed, "底色不均要被认出来");
        assert!(r.stats.hatch >= 10, "深色块要排线：{:?}", r.stats);
        // 三条线加一块：抬笔不多
        assert!(r.stats.paths <= 12, "{:?}", r.stats);
        // 右边暗下去的纸不能变成一片线
        let in_paper = r
            .polys
            .iter()
            .flatten()
            .filter(|p| p[0] > 130.0 && p[1] < 20.0)
            .count();
        assert_eq!(in_paper, 0);
        assert!(
            (r.size_mm[0] - 150.0).abs() < 0.01 && (r.size_mm[1] - 112.5).abs() < 0.01,
            "{:?}",
            r.size_mm
        );
    }

    #[test]
    fn writer_mode_lifts_less_than_plain_thinning() {
        // 一个「田」字格加一些短断口
        let img = canvas(300, 300, |x, y| {
            let on = |a: usize| a.abs_diff(50) <= 1 || a.abs_diff(150) <= 1 || a.abs_diff(250) <= 1;
            let gap = |a: usize| (20..22).contains(&(a % 50));
            if on(x) && (50..=250).contains(&y) && !gap(y)
                || on(y) && (50..=250).contains(&x) && !gap(x)
            {
                0
            } else {
                255
            }
        });
        let o = LineArtOpts {
            force_single: true,
            small_detail: false,
            bg_fix: 0,
            boost: 0,
            width_mm: 300.0,
            gap_mm: 4.0,
            ..preset(1)
        };
        let plain = crate::thinning::thinning_paths(&img, &Default::default()).len();
        let ours = convert(&img, &o, &[]);
        let raw = convert(
            &img,
            &LineArtOpts {
                writer: false,
                ..o.clone()
            },
            &[],
        );
        assert!(
            ours.stats.paths * 2 <= plain,
            "写字机优化 {:?}，单线模式 {plain} 笔",
            ours.stats
        );
        assert!(ours.stats.paths < raw.stats.paths);
        assert!(ours.stats.joins > 0);
    }

    #[test]
    fn force_single_skips_hatching_and_photo_mode_hatches_dark() {
        let img = photo();
        let r = convert(
            &img,
            &LineArtOpts {
                force_single: true,
                ..preset(0)
            },
            &[],
        );
        assert_eq!(r.stats.hatch, 0);
        let face = canvas(240, 240, |x, y| {
            let d = ((x as f32 - 120.0).hypot(y as f32 - 120.0) - 80.0).abs();
            if x < 120 && y > 150 {
                25
            } else if d < 2.0 {
                60
            } else {
                200
            }
        });
        assert_eq!(convert(&face, &preset(2), &[]).stats.hatch, 0, "默认只画线");
        let p = convert(&face, &LineArtOpts { dark: 30, ..preset(2) }, &[]);
        assert!(p.stats.hatch > 0 && p.stats.center > 0, "{:?}", p.stats);
    }

    /// 铅笔画：灰纸上一片涂的阴影，里头一条深线，外头一条很淡的线。线都要，阴影不填、不勾边。
    #[test]
    fn pencil_drawing_keeps_lines_and_ignores_shading() {
        let img = canvas(600, 600, |x, y| {
            let (fx, fy) = (x as f32, y as f32);
            // 阴影四周是慢慢淡下去的
            let d = ((fx - 300.0) / 200.0).hypot((fy - 200.0) / 130.0);
            let mut v = 225.0 - 90.0 * (1.6 - d).clamp(0.0, 0.8) / 0.8;
            v += ((x * 7 + y * 13) % 5) as f32 - 2.0;
            if (fy - 200.0 - 20.0 * (fx / 60.0).sin()).abs() < 1.6 && (150..450).contains(&x) {
                v -= 45.0;
            }
            if (fy - 480.0).abs() < 1.2 && (100..500).contains(&x) {
                v -= 22.0;
            }
            v as u8
        });
        let near = |r: &LineArt, y: f32, tol: f32| {
            let k = 600.0 / r.size_mm[0];
            r.polys.iter().flat_map(|p| p.windows(2)).filter(|s| s.iter().all(|q| (q[1] * k - y).abs() < tol))
                .map(|s| (s[1][0] - s[0][0]).hypot(s[1][1] - s[0][1]) * k).sum::<f32>()
        };
        let r = convert(&img, &preset(4), &[]);
        assert_eq!(r.stats.hatch, 0);
        let (dark, faint) = (near(&r, 200.0, 26.0), near(&r, 480.0, 4.0));
        let all = near(&r, 300.0, 999.0);
        assert!(dark > 290.0 && faint > 370.0 && all < (dark + faint) * 1.05, "{dark} {faint} {all}");
        assert!(r.stats.paths <= 4, "{}", r.stats.paths);
        // 要阴影就把暗部排线调上去
        assert!(convert(&img, &LineArtOpts { dark: 75, ..preset(4) }, &[]).stats.hatch > 0);
    }

    /// 手写稿：手机挡出来的影子边缘清楚、又深，影子里外的字都要，影子本身不能当成墨；
    /// 铅笔写的淡字也要；笔画粗的字交叉处不当色块。
    #[test]
    fn handwriting_survives_hard_shadow_faint_pencil_and_thick_pen() {
        for (ink, half) in [(0.7f32, 2.0f32), (0.28, 2.0), (0.7, 4.5)] {
            let img = canvas(900, 700, |x, y| {
                let (fx, fy) = (x as f32, y as f32);
                let mut v = 225.0 * (1.0 - 0.3 * fx / 900.0);
                // 影子占右下一块，边上糊几个像素
                let s = ((fx - 420.0).min(fy - 260.0) / 8.0).clamp(0.0, 1.0);
                v *= 1.0 - 0.45 * s;
                // 一排排「十」字，长 60
                let (cx, cy) = (fx % 100.0 - 50.0, fy % 100.0 - 50.0);
                let d = if cx.abs() < 30.0 { cy.abs() } else { 99.0 }.min(if cy.abs() < 30.0 { cx.abs() } else { 99.0 });
                v *= 1.0 - ink * (half + 0.5 - d).clamp(0.0, 1.0);
                (v + ((x * 7 + y * 13) % 5) as f32 - 2.0) as u8
            });
            let r = convert(&img, &LineArtOpts { gap_mm: 0.0, ..preset(0) }, &[]);
            let k = 900.0 / r.size_mm[0];
            let len: f32 = r.polys.iter().map(|p| length(p)).sum::<f32>() * k;
            // 63 个「十」，每个 120 长，每个线头缩半个笔宽左右
            assert_eq!(r.stats.hatch, 0, "{ink} {half}");
            assert!((63.0 * (120.0 - 5.5 * half).min(100.0)..63.0 * 126.0).contains(&len), "{ink} {half}: {len}");
        }
    }

    /// `BH_LINE_JOBS` 是「原图 预设号 输出PNG [模型稿子PNG] [x0,y0,x1,y1]」，用分号隔开。
    /// 最后一项是只看哪一块（0..1），放大了看线顺不顺；锚点画成小方块。
    #[test]
    #[ignore = "看效果用"]
    fn show_presets() {
        for job in std::env::var("BH_LINE_JOBS").unwrap().split(';') {
            let j: Vec<&str> = job.split(' ').collect();
            let img = crate::decode_raster_bytes(&std::fs::read(j[0]).unwrap(), 3000).unwrap();
            let t = std::time::Instant::now();
            let sketch = j.get(3).filter(|p| **p != "-").map(|p| {
                let g = image::open(p).unwrap().to_luma8();
                Sketch { w: g.width() as usize, h: g.height() as usize, gray: g.into_raw() }
            });
            let r = convert_with(&img, &preset(j[1].parse().unwrap()), &[], &|_| sketch.clone());
            println!("{job} {:?} {:?}", t.elapsed(), r.stats);
            // 拐了多少：每毫米线平均转过的角度，和超过 20° 的硬拐有几个
            let (mut len, mut turn, mut kinks) = (0.0f32, 0.0f32, 0usize);
            for p in &r.polys {
                len += length(p);
                for w in p.windows(3) {
                    let (a, b) = (unit(w[1][0] - w[0][0], w[1][1] - w[0][1]), unit(w[2][0] - w[1][0], w[2][1] - w[1][1]));
                    let t = (a[0] * b[1] - a[1] * b[0]).atan2(a[0] * b[0] + a[1] * b[1]).abs().to_degrees();
                    turn += t;
                    kinks += usize::from(t > 20.0);
                }
            }
            println!("线长 {len:.0} mm，{} 笔 {} 个锚点，每毫米转 {:.1}°，硬拐 {kinks} 个", r.stats.paths, r.stats.anchors, turn / len.max(1.0));
            let b: Vec<f32> = j.get(4).map_or(vec![0.0, 0.0, 1.0, 1.0], |s| s.split(',').map(|v| v.parse().unwrap()).collect());
            let (x0, y0) = (b[0] * r.size_mm[0], b[1] * r.size_mm[1]);
            let (bw, bh) = ((b[2] - b[0]) * r.size_mm[0], (b[3] - b[1]) * r.size_mm[1]);
            let w = 1800u32;
            let k = w as f32 / bw;
            let h = (bh * k) as u32;
            let mut out = image::GrayImage::from_pixel(w, h, image::Luma([255]));
            // 按 0.4 毫米的笔粗画
            let pen = ((0.4 * k) as i32).clamp(2, 12);
            let mut dot = |x: f32, y: f32, r: i32, c: u8| {
                let (cx, cy) = (((x - x0) * k) as i32, ((y - y0) * k) as i32);
                for dy in -r..=r {
                    for dx in -r..=r {
                        let (px, py) = (cx + dx, cy + dy);
                        if dx * dx + dy * dy <= r * r && px >= 0 && py >= 0 && (px as u32) < w && (py as u32) < h {
                            out.put_pixel(px as u32, py as u32, image::Luma([c]));
                        }
                    }
                }
            };
            for s in r.polys.iter().flat_map(|p| p.windows(2)) {
                let l = ((s[1][0] - s[0][0]).hypot(s[1][1] - s[0][1]) * k * 2.0).ceil().max(1.0);
                for t in 0..=l as usize {
                    let q = [0, 1].map(|c| s[0][c] + (s[1][c] - s[0][c]) * t as f32 / l);
                    dot(q[0], q[1], pen / 2, 30);
                }
            }
            if j.get(4).is_some() {
                for q in r.polys.iter().flatten() {
                    dot(q[0], q[1], (pen / 4).max(1), 200);
                }
            }
            out.save(j[2]).unwrap();
        }
    }

    #[test]
    fn row_blur_is_bit_for_bit_the_plain_one() {
        let mut seed = 7u32;
        for (w, h) in [(1, 1), (3, 40), (40, 3), (61, 47), (200, 9)] {
            let v: Vec<u8> = (0..w * h)
                .map(|_| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    (seed >> 24) as u8
                })
                .collect();
            for r in [0, 1, 2, 5, 8, 23, 60] {
                assert_eq!(blur(&v, w, h, r), blur_plain(&v, w, h, r), "{w}×{h} 半径 {r}");
            }
        }
    }

    /// 一张脸：亮底上两个瞳孔，别的地方都亮。
    fn eyes() -> RasterCanvas {
        canvas(1000, 800, |x, y| {
            let near = |cx: usize, cy: usize, r: usize| x.abs_diff(cx).pow(2) + y.abs_diff(cy).pow(2) <= r * r;
            if near(350, 400, 16) || near(650, 400, 16) { 80 } else { 215 }
        })
    }

    #[test]
    fn small_dark_spots_are_hatched_without_any_large_dark_area() {
        let o = LineArtOpts { dark: 10, ..preset(2) };
        let img = eyes();
        let v = clean(&img.gray, 1000, 800, &o, &mut Stats::default());
        let fill = dark_region(&v, 1000, 800, &o, 10);
        let n = [1, 2, 3].map(|k| fill.iter().filter(|&&f| f == k).count());
        assert!(n[2] > 0 && n[0] + n[1] == 0, "只有小暗块、没有大片暗区：{n:?}");
        let r = convert(&img, &o, &[]);
        assert!(r.stats.hatch >= 6, "{:?}", r.stats);
        let k = 150.0 / 1000.0;
        for x in [350.0, 650.0] {
            let hit = r.polys.iter().filter(|p| p.iter().all(|q| (q[0] - x * k).hypot(q[1] - 400.0 * k) < 20.0 * k)).count();
            assert!(hit >= 1, "瞳孔里要有排线");
        }
        assert_eq!(convert(&img, &LineArtOpts { dark: 0, ..o }, &[]).stats.hatch, 0);
    }

    /// 小一号的图，不放大：下面几个测试要反复出图。
    fn little() -> (RasterCanvas, LineArtOpts) {
        let img = photo();
        let gray: Vec<u8> = (0..150).flat_map(|y| (0..200).map(move |x| (x * 2, y * 2))).map(|(x, y)| img.gray[y * 400 + x]).collect();
        (canvas(200, 150, |x, y| gray[y * 200 + x]), LineArtOpts { small_detail: false, ..preset(2) })
    }

    fn fake_sketch(img: &RasterCanvas, b: [f32; 4]) -> Sketch {
        let e = [b[0] * img.width as f32, b[1] * img.height as f32, b[2] * img.width as f32, b[3] * img.height as f32].map(|v| v.round() as usize);
        Sketch { gray: crop(&img.gray, img.width, e), w: e[2] - e[0], h: e[3] - e[1] }
    }

    /// 改成品宽度、排线间距，要的还是同样几块稿子，不用再跑模型。
    #[test]
    fn sketch_areas_do_not_follow_the_width() {
        let img = canvas(900, 300, |_, _| 230);
        let asked = std::cell::RefCell::new(Vec::new());
        let draw = |b: [f32; 4]| {
            asked.borrow_mut().push(b.map(|v| (v * 10000.0).round() as u32));
            None
        };
        for (width_mm, hatch_mm) in [(150.0, 1.0), (160.0, 1.0), (200.0, 1.0), (150.0, 2.0)] {
            let o = LineArtOpts { small_detail: false, width_mm, hatch_mm, ..preset(2) };
            let job = Job { draw: &draw, stop: &|| false, memo: &Memo::default() };
            convert_job(&img, &o, &[[0.4, 0.3, 0.45, 0.6]], &job).unwrap();
        }
        let mut asked = asked.into_inner();
        asked.sort_unstable();
        asked.dedup();
        assert_eq!(asked.len(), 2, "整图一份、框一份：{asked:?}");
    }

    /// 记着中间结果反复出图，和每次从头算一模一样。
    #[test]
    fn remembered_layers_give_the_same_picture() {
        let (img, photo) = little();
        let (a, b) = ([0.1, 0.1, 0.4, 0.5], [0.6, 0.5, 0.9, 0.9]);
        for source in [Source::Lines, Source::Photo] {
            for with_model in [false, true] {
                let memo = Memo::default();
                let draw = |b: [f32; 4]| with_model.then(|| Arc::new(fake_sketch(&img, b)));
                let job = Job { draw: &draw, stop: &|| false, memo: &memo };
                let o = LineArtOpts { source, dark: 40, ..photo.clone() };
                let mut wide = o.clone();
                wide.width_mm = 160.0;
                let steps: Vec<(LineArtOpts, Vec<[f32; 4]>)> = vec![
                    (o.clone(), vec![]),
                    (o.clone(), vec![a]),
                    (o.clone(), vec![a, b]),
                    (LineArtOpts { gap_mm: 2.0, ..o.clone() }, vec![a, b]),
                    (LineArtOpts { edge: 70, ..o.clone() }, vec![a, b]),
                    (LineArtOpts { bg_fix: 10, ..o.clone() }, vec![b]),
                    (wide, vec![a, b]),
                    (o.clone(), vec![]),
                ];
                for (o, d) in steps {
                    let r = convert_job(&img, &o, &d, &job).unwrap();
                    let fresh = convert_with(&img, &o, &d, &|b| with_model.then(|| fake_sketch(&img, b)));
                    assert_eq!(r.stats, fresh.stats);
                    assert!(r.polys == fresh.polys, "{source:?} {with_model} {d:?}");
                }
            }
        }
    }

    #[test]
    fn a_second_detail_box_only_computes_itself() {
        let (img, o) = little();
        let memo = Memo::default();
        let n = std::cell::Cell::new(0);
        let stop = || {
            n.set(n.get() + 1);
            false
        };
        let job = Job { draw: &|_| None, stop: &stop, memo: &memo };
        let steps = |d: &[[f32; 4]]| {
            n.set(0);
            convert_job(&img, &o, d, &job).unwrap();
            n.get()
        };
        let one = steps(&[[0.1, 0.1, 0.4, 0.5]]);
        let two = steps(&[[0.1, 0.1, 0.4, 0.5], [0.6, 0.5, 0.9, 0.9]]);
        let none = steps(&[]);
        assert!(two < one && none <= 2, "{one} {two} {none}");
    }

    #[test]
    fn stops_wherever_it_is_asked_to() {
        let (img, o) = little();
        for i in 0..40 {
            let n = std::cell::Cell::new(0);
            let stop = || {
                n.set(n.get() + 1);
                n.get() > i
            };
            let memo = Memo::default();
            let d = [[0.1, 0.1, 0.4, 0.5]];
            let r = convert_job(&img, &o, &d, &Job { draw: &|_| None, stop: &stop, memo: &memo });
            // 半路停下的不留下坏结果
            let again = convert_job(&img, &o, &d, &Job { draw: &|_| None, stop: &|| false, memo: &memo }).unwrap();
            assert!(again.polys == convert(&img, &o, &d).polys);
            if r.is_some() {
                assert!(i > 5, "查得太少：{i}");
                return;
            }
            assert_eq!(n.get(), i + 1, "说停就停");
        }
        panic!("一直没跑完");
    }

    /// 量用时、和旧版对结果：`BH_BENCH="原图|稿子PNG"`，每个预设跑三次取最快。
    #[test]
    #[ignore]
    fn bench() {
        let job = std::env::var("BH_BENCH").unwrap();
        let (src, sk) = job.split_once('|').unwrap();
        let img = crate::decode_raster_bytes(&std::fs::read(src).unwrap(), 3000).unwrap();
        let g = image::open(sk).unwrap().to_luma8();
        let sketch = Arc::new(Sketch { w: g.width() as usize, h: g.height() as usize, gray: g.into_raw() });
        let dark = LineArtOpts { dark: 40, ..preset(2) };
        let list = [("手写稿", preset(0)), ("印刷线稿", preset(1)), ("照片", preset(2)), ("铅笔画", preset(4)), ("照片+暗部40", dark)];
        for (name, o) in list {
            let (mut best, mut warm) = (f64::MAX, f64::MAX);
            let mut hash = 0u64;
            for _ in 0..3 {
                let memo = Memo::default();
                let job = Job { draw: &|_| Some(sketch.clone()), stop: &|| false, memo: &memo };
                let t = std::time::Instant::now();
                let r = convert_job(&img, &o, &[], &job).unwrap();
                best = best.min(t.elapsed().as_secs_f64() * 1000.0);
                hash = r.polys.iter().flatten().flatten().fold(17, |h: u64, v| h.wrapping_mul(1_000_003) ^ u64::from(v.to_bits()));
                let t = std::time::Instant::now();
                convert_job(&img, &LineArtOpts { edge: o.edge + 5, ..o.clone() }, &[], &job).unwrap();
                warm = warm.min(t.elapsed().as_secs_f64() * 1000.0);
            }
            println!("{name}: 第一次 {best:.0} 毫秒，再拖边缘灵敏度 {warm:.0} 毫秒，结果 {hash:016x}");
        }
        let memo = Memo::default();
        let job = Job { draw: &|_| Some(sketch.clone()), stop: &|| false, memo: &memo };
        let (a, b) = ([0.2, 0.2, 0.5, 0.4], [0.5, 0.5, 0.8, 0.7]);
        for d in [vec![], vec![a], vec![a, b], vec![b], vec![]] {
            let t = std::time::Instant::now();
            convert_job(&img, &preset(2), &d, &job).unwrap();
            println!("照片 {} 个细节框: {:.0} 毫秒", d.len(), t.elapsed().as_secs_f64() * 1000.0);
        }
    }

    #[test]
    fn detail_box_uses_full_resolution() {
        // 3000 宽，处理分辨率只有 1000：框里的细线要靠原图分辨率才分得开
        let img = canvas(3000, 600, |x, y| {
            let fine = (100..500).contains(&x) && (100..500).contains(&y) && x % 8 == 0;
            let big = (1500..2900).contains(&x) && y.abs_diff(300) <= 3;
            if fine || big {
                0
            } else {
                255
            }
        });
        let o = LineArtOpts {
            small_detail: false,
            bg_fix: 0,
            boost: 0,
            ..preset(1)
        };
        let a = convert(&img, &o, &[]);
        let b = convert(&img, &o, &[[0.02, 0.1, 0.18, 0.9]]);
        assert_eq!(b.stats.details, 1);
        let inside = |r: &LineArt| {
            r.polys
                .iter()
                .filter(|p| p.iter().all(|q| q[0] < 25.0))
                .count()
        };
        assert!(
            inside(&b) > inside(&a) * 2,
            "细节框里 {} 笔，不框 {} 笔",
            inside(&b),
            inside(&a)
        );
        assert!(
            b.polys.iter().any(|p| p.iter().all(|q| q[0] > 70.0)),
            "框外的粗线还在"
        );
    }

    #[test]
    fn thin_line_on_image_edge_is_not_a_thick_block() {
        let (w, h) = (80, 60);
        let mut m = vec![0u8; w * h];
        // 贴着上边的细线（2 像素宽）
        for y in 0..2 {
            for x in 0..w {
                m[y * w + x] = 1;
            }
        }
        // 贴着左边的细竖线
        for y in 0..h {
            m[y * w] = 1;
        }
        // 中间一块真的粗块
        for y in 25..50 {
            for x in 30..60 {
                m[y * w + x] = 1;
            }
        }
        let t = thick_region(&m, w, h, 3.0, 0);
        assert!(t[40 * w + 45] == 1, "中间的粗块要认出来");
        assert!(
            (0..w).all(|x| t[x] == 0 && t[w + x] == 0),
            "贴上边的细线不能被当成粗块"
        );
        assert!((0..h).all(|y| t[y * w] == 0), "贴左边的细线不能被当成粗块");
        // 贴边的粗块照样算粗块
        let mut m2 = vec![0u8; w * h];
        for y in 0..20 {
            for x in 0..30 {
                m2[y * w + x] = 1;
            }
        }
        let t2 = thick_region(&m2, w, h, 3.0, 0);
        assert_eq!(t2[0], 1, "贴边的粗块边上也要排线");
        assert_eq!(t2[10 * w + 10], 1);
    }

    #[test]
    fn detail_box_cuts_lines_at_the_box_edge() {
        let bx = [40.0, 40.0, 60.0, 60.0];
        let same = |a: &[Poly], b: &[Poly]| {
            a.len() == b.len()
                && a.iter().zip(b).all(|(p, q)| {
                    p.len() == q.len()
                        && p.iter().zip(q).all(|(u, v)| (u[0] - v[0]).abs() < 1e-3 && (u[1] - v[1]).abs() < 1e-3)
                })
        };
        let want = vec![vec![[0.0, 50.0], [40.0, 50.0]], vec![[60.0, 50.0], [100.0, 50.0]]];
        // 两个顶点都在框外、中间穿过框：要切成两段，切口正好在框边上
        let r = clip_out(vec![vec![[0.0, 50.0], [100.0, 50.0]]], bx);
        assert!(same(&r, &want), "{r:?}");
        // 有一个顶点在框里：框外的部分要留到框边，不留缺口
        let r = clip_out(vec![vec![[0.0, 50.0], [50.0, 50.0], [100.0, 50.0]]], bx);
        assert!(same(&r, &want), "{r:?}");
        // 斜着穿过
        let r = clip_out(vec![vec![[30.0, 30.0], [70.0, 70.0]]], bx);
        assert_eq!(r.len(), 2);
        assert!((r[0][1][0] - 40.0).abs() < 1e-4 && (r[1][0][0] - 60.0).abs() < 1e-4, "{r:?}");
        // 不碰框、压在框边上走、只擦过一个角：原样留着
        for l in [
            vec![[0.0, 10.0], [100.0, 10.0]],
            vec![[0.0, 40.0], [100.0, 40.0]],
            vec![[30.0, 50.0], [50.0, 30.0]],
        ] {
            assert_eq!(clip_out(vec![l.clone()], bx), vec![l]);
        }
        // 整条在框里：没了
        assert!(clip_out(vec![vec![[45.0, 45.0], [55.0, 55.0]]], bx).is_empty());
        // 闭合的大框被切开一边：剩下的接成一笔
        let ring = vec![[0.0, 0.0], [100.0, 0.0], [100.0, 50.0], [0.0, 50.0], [0.0, 0.0]];
        let r = clip_out(vec![ring], [-10.0, 40.0, 50.0, 60.0]);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(same(&r, &[vec![[0.0, 40.0], [0.0, 0.0], [100.0, 0.0], [100.0, 50.0], [50.0, 50.0]]]), "{r:?}");
    }

    /// 一块深色方块，右半边被细节框的右边框穿过（框边 x = 75mm）。
    fn block() -> RasterCanvas {
        canvas(300, 200, |x, y| if (100..200).contains(&x) && (50..150).contains(&y) { 0 } else { 255 })
    }

    #[test]
    fn detail_box_edge_through_dark_block_has_no_fake_line() {
        let img = block();
        let o = LineArtOpts { bg_fix: 0, boost: 0, ..preset(1) };
        let r = convert(&img, &o, &[[0.1, 0.1, 0.5, 0.9]]);
        assert_eq!(r.stats.details, 1);
        assert!((r.size_mm[0] - 150.0).abs() < 0.01);
        let edge = 75.0;
        // 以前细节框单独裁出来处理，框边成了图边，深色块的外框沿框边多出一条几十毫米长的竖线
        for p in &r.polys {
            for s in p.windows(2) {
                let on_edge = (s[0][0] - edge).abs() < 0.2 && (s[1][0] - edge).abs() < 0.2;
                assert!(
                    !(on_edge && (s[1][1] - s[0][1]).abs() > 3.0),
                    "框边上不该有沿边的直线：{s:?}"
                );
            }
        }
        // 框里框外都还在排线
        let hatch_at = |x0: f32, x1: f32| {
            r.polys
                .iter()
                .flat_map(|p| p.windows(2))
                .map(|s| [(s[0][0] + s[1][0]) / 2.0, (s[0][1] + s[1][1]) / 2.0])
                .filter(|q| q[0] > x0 && q[0] < x1 && q[1] > 30.0 && q[1] < 70.0)
                .count()
        };
        assert!(hatch_at(52.0, 74.0) > 10 && hatch_at(76.0, 98.0) > 10);
    }

    #[test]
    fn detail_box_hatch_rows_line_up_with_outside() {
        // 横排线（0°）、不连之字：每条排线的 y 都应落在整张图同一组行上
        let img = block();
        let o = LineArtOpts {
            bg_fix: 0,
            boost: 0,
            writer: false,
            hatch_deg: 0.0,
            hatch_mm: 0.6,
            ..preset(1)
        };
        let r = convert(&img, &o, &[[0.1, 0.1, 0.5, 0.9]]);
        let (mut inside, mut outside) = (0, 0);
        for p in &r.polys {
            for s in p.windows(2) {
                let y = s[0][1];
                // 块的上下边也是横线，不算
                if (s[1][1] - y).abs() > 1e-4 || (s[1][0] - s[0][0]).abs() < 1.0 || y < 25.5 || y > 74.5 {
                    continue;
                }
                let k = y / o.hatch_mm - 0.5;
                assert!((k - k.round()).abs() < 0.02, "排线 y={y} 不在整图的行上（行距 {}）", o.hatch_mm);
                if s[0][0].max(s[1][0]) <= 75.0 + 1e-3 {
                    inside += 1;
                } else {
                    outside += 1;
                }
            }
        }
        assert!(inside > 10 && outside > 10, "框里 {inside} 条、框外 {outside} 条");
    }

    #[test]
    fn zero_gap_means_no_joining() {
        let img = canvas(300, 300, |x, y| {
            let on = |a: usize| a.abs_diff(50) <= 1 || a.abs_diff(150) <= 1 || a.abs_diff(250) <= 1;
            let gap = |a: usize| (20..22).contains(&(a % 50));
            if on(x) && (50..=250).contains(&y) && !gap(y) || on(y) && (50..=250).contains(&x) && !gap(x) {
                0
            } else {
                255
            }
        });
        let o = LineArtOpts {
            force_single: true,
            small_detail: false,
            bg_fix: 0,
            boost: 0,
            width_mm: 300.0,
            ..preset(1)
        };
        assert!(convert(&img, &LineArtOpts { gap_mm: 4.0, ..o.clone() }, &[]).stats.joins > 0);
        assert_eq!(convert(&img, &LineArtOpts { gap_mm: 0.0, ..o }, &[]).stats.joins, 0, "短缝连接填 0 就不连");
    }

    /// 一个像素一个点的线，像细化出来的那样。
    fn pixels(n: usize, f: impl Fn(f32) -> [f32; 2]) -> Poly {
        (0..=n).map(|i| f(i as f32)).map(|p| [p[0].round(), p[1].round()]).collect()
    }

    /// 离折线最近多远。
    fn off(l: &[[f32; 2]], q: [f32; 2]) -> f32 {
        l.windows(2)
            .map(|s| {
                let (d, v) = (sub(s[1], s[0]), sub(q, s[0]));
                let t = (dot(d, v) / dot(d, d).max(1e-9)).clamp(0.0, 1.0);
                let e = sub(v, [d[0] * t, d[1] * t]);
                e[0].hypot(e[1])
            })
            .fold(f32::MAX, f32::min)
    }

    #[test]
    fn wobbly_long_line_comes_out_as_one_smooth_stroke() {
        // 线稿模型画的长线：顺着一条缓弧走，一路左右晃 2 个像素
        let arc = |x: f32| 0.0004 * (x - 200.0) * (x - 200.0);
        let l = pixels(400, |x| [50.0 + x, 100.0 + arc(x) + 2.0 * (x / 8.0).sin()]);
        let out = simplify(l.clone(), 1, 0.7, 20.0);
        assert_eq!((out[0], out[out.len() - 1]), (l[0], l[400]), "两头不能动");
        // 中间一段回到了缓弧上，晃动没了
        for q in out.iter().filter(|q| q[0] > 90.0 && q[0] < 410.0) {
            let want = 100.0 + arc(q[0] - 50.0);
            assert!((q[1] - want).abs() < 0.7, "{q:?} 应在 {want}");
        }
        // 一路没有硬拐
        for w in out.windows(3) {
            let (a, b) = (unit2(sub(w[1], w[0])), unit2(sub(w[2], w[1])));
            assert!(dot(a, b) > 12f32.to_radians().cos(), "{w:?}");
        }
        // 力度给 0 就是只配曲线、不熨：晃动原样留着
        let kept = simplify(l, 1, 0.7, 0.0);
        let wave = kept.iter().filter(|q| q[0] > 90.0 && q[0] < 410.0).map(|q| (q[1] - 100.0 - arc(q[0] - 50.0)).abs());
        assert!(wave.fold(0.0, f32::max) > 1.2);
    }

    #[test]
    fn smoothing_keeps_corners_small_circles_and_real_bumps() {
        // 直角：尖还在原地，两条边是直的
        let mut l = pixels(120, |x| [20.0 + x, 30.0]);
        l.extend(pixels(120, |y| [140.0, 30.0 + y]).into_iter().skip(1));
        let out = simplify(l, 1, 0.7, 20.0);
        assert!(off(&out, [140.0, 30.0]) < 0.6, "尖角被抹圆了");
        assert!(out.iter().all(|q| (q[1] - 30.0).abs() < 0.3 || (q[0] - 140.0).abs() < 0.3), "{out:?}");
        // 小圆圈（眼睛的高光那么大）：还是那么大的圈，首尾相接
        let ring = |r: f32, n: usize| -> Poly {
            let mut l: Poly = pixels(n, |i| {
                let t = i / n as f32 * std::f32::consts::TAU;
                [60.0 + r * t.cos(), 60.0 + r * t.sin()]
            });
            l.dedup();
            let last = l.len() - 1;
            l[last] = l[0];
            l
        };
        for r in [5.0f32, 12.0, 40.0] {
            let out = simplify(ring(r, (r * 7.0) as usize), 1, 0.7, 20.0);
            assert_eq!(out.first(), out.last());
            for q in &out {
                let d = (q[0] - 60.0).hypot(q[1] - 60.0);
                assert!((d - r).abs() < 0.9, "半径 {r} 的圈上 {q:?} 离圆心 {d}");
            }
            assert!(out.len() >= 8, "半径 {r} 的圈只剩 {} 个点", out.len());
        }
        // 长线上一个 8 像素高的鼓包（手指、衣褶）：不能当成抖动熨掉
        let l = pixels(300, |x| [20.0 + x, 80.0 - 8.0 * (-(x - 150.0) * (x - 150.0) / 200.0).exp()]);
        let out = simplify(l, 1, 0.7, 20.0);
        assert!(off(&out, [170.0, 72.0]) < 1.6, "鼓包被熨平了");
    }

    #[test]
    fn rdp_keeps_closed_loops_closed() {
        let mut ring: Poly = (0..64)
            .map(|i| {
                let a = i as f32 / 64.0 * std::f32::consts::TAU;
                [a.cos() * 30.0, a.sin() * 30.0]
            })
            .collect();
        ring.push(ring[0]);
        let s = rdp(&ring, 0.5);
        assert!(s.len() >= 8 && s.first() == s.last());
    }
}
