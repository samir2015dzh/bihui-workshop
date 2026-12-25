//! 选区书写：只写框住的几块。预览、出图、导出、队列都从这里过，位置和整页输出时完全一样。

use std::collections::{BTreeMap, HashMap};

use bh_config::MachineProfileConfig;
use bh_gcode::{Path as GcodePath, Src, SrcKind, LINE, MOVE};
use serde::{Deserialize, Serialize};

use crate::porting_ext::{machine_pt_to_screen_mm_with_ctx, StreamTraceContext};
use crate::{current_stream_trace_ctx, AppInner, SharedState};

/// 一页上选中的内容：纸面毫米的矩形 `[x0, y0, x1, y1]`，加上整个选中的画布元素。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Pick {
    pub rects: Vec<[f32; 4]>,
    pub els: Vec<usize>,
}

impl Pick {
    pub fn is_empty(&self) -> bool {
        self.rects.is_empty() && self.els.is_empty()
    }

    fn holds(&self, p: [f32; 2]) -> bool {
        self.rects.iter().any(|r| p[0] >= r[0].min(r[2]) && p[0] <= r[0].max(r[2]) && p[1] >= r[1].min(r[3]) && p[1] <= r[1].max(r[3]))
    }
}

/// 各页的选区；`mode` 记是在哪个页签选的，换了页签就不再起作用。
#[derive(Debug, Clone, Default)]
pub struct Picks {
    pub mode: usize,
    pub pages: BTreeMap<usize, Pick>,
    /// 画布页：选的时候每个元素的指纹（按下标）。`els` 存的是下标，删了、调了层次以后下标会变，
    /// 靠指纹把选中的元素找回来，找不到的就不写——以前会把别的元素整个写出去。
    pub keys: Vec<u64>,
}

/// 元素指纹：除了位置、角度以外的全部内容。移动、旋转不算换了一个元素。
pub fn element_key(el: &bh_config::template::Element) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut e = el.clone();
    e.x = 0.0;
    e.y = 0.0;
    e.rotation = None;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    serde_json::to_string(&e).unwrap_or_default().hash(&mut h);
    h.finish()
}

impl Picks {
    /// 画布元素变了以后，把各页选中的元素下标换成新下标；对不上的去掉。
    pub fn follow_elements(&mut self, now: &[u64]) {
        if self.keys.is_empty() || self.keys == now {
            self.keys = now.to_vec();
            return;
        }
        for pick in self.pages.values_mut() {
            let mut used: Vec<usize> = Vec::new();
            pick.els = pick
                .els
                .iter()
                .filter_map(|&old| {
                    let k = *self.keys.get(old)?;
                    // 同样内容的元素可能有好几个：挑离原来位置最近、还没被占用的那个
                    let to = now
                        .iter()
                        .enumerate()
                        .filter(|(i, v)| **v == k && !used.contains(i))
                        .min_by_key(|(i, _)| i.abs_diff(old))
                        .map(|(i, _)| i)?;
                    used.push(to);
                    Some(to)
                })
                .collect();
        }
        self.keys = now.to_vec();
    }
}

/// 选中内容的预览：纸面毫米折线。
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PickView {
    pub polylines_mm: Vec<Vec<[f32; 2]>>,
    pub strokes: usize,
    pub est_seconds: i64,
}

/// 机器坐标 → 纸面毫米。整个变换是仿射的，取三个点就够了。
pub(crate) struct ToPaper([f32; 6]);

impl ToPaper {
    pub(crate) fn new(profile: &MachineProfileConfig, tc: &StreamTraceContext) -> Self {
        // `generate` 的整体旋转发生在这些路径之后，这里不能把它算进去
        let mut p = profile.clone();
        p.settings.rotate = 0.0;
        let f = |x, y| machine_pt_to_screen_mm_with_ctx(x, y, &p, tc);
        let (o, u, v) = (f(0.0, 0.0), f(1.0, 0.0), f(0.0, 1.0));
        ToPaper([u.0 - o.0, v.0 - o.0, o.0, u.1 - o.1, v.1 - o.1, o.1])
    }

    pub(crate) fn at(&self, x: f32, y: f32) -> [f32; 2] {
        let m = &self.0;
        [m[0] * x + m[1] * y + m[2], m[3] * x + m[4] * y + m[5]]
    }
}

/// 一笔：一个移动点加后面连着的画线点（机器坐标）。
struct Stroke {
    src: Src,
    pts: Vec<[f32; 2]>,
}

fn strokes(paths: &[GcodePath]) -> Vec<Stroke> {
    let mut out: Vec<Stroke> = Vec::new();
    for p in paths {
        let mut open = false;
        for (t, x, y) in p.iter() {
            if t == MOVE || !open {
                out.push(Stroke { src: p.src, pts: vec![[x, y]] });
                open = true;
            } else if t == LINE {
                if let Some(s) = out.last_mut() {
                    s.pts.push([x, y]);
                }
            }
        }
    }
    out
}

/// (在选区里的长度, 总长度)。没有长度的点算 0.01 毫米，免得丢掉句号、小数点。
fn inside(s: &Stroke, pick: &Pick, m: &ToPaper) -> (f32, f32) {
    let pts: Vec<[f32; 2]> = s.pts.iter().map(|p| m.at(p[0], p[1])).collect();
    let (mut hit, mut all) = (0.0, 0.0);
    for w in pts.windows(2) {
        let len = (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
        let n = (len.ceil() as usize).clamp(1, 400);
        for i in 0..n {
            let k = (i as f32 + 0.5) / n as f32;
            if pick.holds([w[0][0] + (w[1][0] - w[0][0]) * k, w[0][1] + (w[1][1] - w[0][1]) * k]) {
                hit += len / n as f32;
            }
        }
        all += len;
    }
    if all < 0.01 {
        let on = pts.first().is_some_and(|p| pick.holds(*p));
        return (if on { 0.01 } else { 0.0 }, 0.01);
    }
    (hit, all)
}

/// 在选区边上切断，只留里面的部分（图像、SVG 这类没有字的刀路用）。
fn clip(s: &Stroke, pick: &Pick, m: &ToPaper, out: &mut Vec<GcodePath>) {
    let mut cur: Option<GcodePath> = None;
    for w in s.pts.windows(2) {
        let (a, b) = (m.at(w[0][0], w[0][1]), m.at(w[1][0], w[1][1]));
        let mut cuts = vec![0.0_f32, 1.0];
        for r in &pick.rects {
            for (i, lim) in [(0, r[0]), (0, r[2]), (1, r[1]), (1, r[3])] {
                let d = b[i] - a[i];
                if d.abs() > 1e-6 {
                    let t = (lim - a[i]) / d;
                    if t > 1e-5 && t < 1.0 - 1e-5 {
                        cuts.push(t);
                    }
                }
            }
        }
        cuts.sort_by(f32::total_cmp);
        cuts.dedup_by(|x, y| (*x - *y).abs() < 1e-5);
        for c in cuts.windows(2) {
            let k = (c[0] + c[1]) * 0.5;
            let on = pick.holds([a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k]);
            if !on {
                out.extend(cur.take());
                continue;
            }
            let at = |t: f32| (w[0][0] + (w[1][0] - w[0][0]) * t, w[0][1] + (w[1][1] - w[0][1]) * t);
            let p = cur.get_or_insert_with(|| {
                let mut p = GcodePath { src: s.src, ..Default::default() };
                let q = at(c[0]);
                p.move_to(q.0, q.1);
                p
            });
            let q = at(c[1]);
            p.line_to(q.0, q.1);
        }
    }
    out.extend(cur);
}

/// 按选区挑出要写的路径。文字和公式按整字、整条算，过半在框里才写，不会把字切断；顺序不变。
pub(crate) fn pick_paths(paths: &[GcodePath], pick: &Pick, m: &ToPaper) -> Vec<GcodePath> {
    let all = strokes(paths);
    // 同一个字的笔画一起算
    let key = |s: &Src| match s.kind {
        SrcKind::Text | SrcKind::Punct => Some((s.el, s.cell, s.ch)),
        SrcKind::Formula => Some((s.el, s.cell, u32::MAX)),
        _ => None,
    };
    let part: Vec<(f32, f32)> = all.iter().map(|s| inside(s, pick, m)).collect();
    let mut sum: HashMap<(u32, u32, u32), (f32, f32)> = HashMap::new();
    for (s, p) in all.iter().zip(&part) {
        if let Some(k) = key(&s.src) {
            let e = sum.entry(k).or_default();
            e.0 += p.0;
            e.1 += p.1;
        }
    }
    let mut out = Vec::new();
    for (s, p) in all.iter().zip(&part) {
        let whole = pick.els.contains(&(s.src.el as usize));
        if !whole && s.src.kind == SrcKind::Unknown {
            clip(s, pick, m, &mut out);
            continue;
        }
        let (hit, len) = key(&s.src).and_then(|k| sum.get(&k).copied()).unwrap_or(*p);
        if whole || hit * 2.0 >= len {
            let mut q = GcodePath { src: s.src, ..Default::default() };
            q.move_to(s.pts[0][0], s.pts[0][1]);
            s.pts[1..].iter().for_each(|v| q.line_to(v[0], v[1]));
            out.push(q);
        }
    }
    out
}

impl AppInner {
    /// 当前起作用的选区；没有就是整页都写。
    pub fn active_picks(&self) -> Option<&Picks> {
        self.picks.as_ref().filter(|p| {
            p.mode == self.last_active_frontend_mode && self.external_gcode.is_none() && p.pages.values().any(|x| !x.is_empty())
        })
    }

    /// 第 `page` 页要写的路径。开着选区时，没选内容的页什么都不写。
    pub fn paths_to_write(&self, page: usize) -> Vec<GcodePath> {
        let paths = self.last_pages_machine.get(page).map(Vec::as_slice).unwrap_or(&[]);
        match self.active_picks() {
            Some(p) => p.filter(page, paths, &self.profile, &current_stream_trace_ctx(self)),
            None => paths.to_vec(),
        }
    }

    /// 点阵图选区里的点。
    pub fn dots_to_write(&self, pts: &[[f32; 2]]) -> Vec<[f32; 2]> {
        let Some(p) = self.active_picks() else { return pts.to_vec() };
        let m = ToPaper::new(&self.profile, &current_stream_trace_ctx(self));
        let pick = p.pages.get(&0).cloned().unwrap_or_default();
        pts.iter().copied().filter(|q| pick.holds(m.at(q[0], q[1]))).collect()
    }
}

impl Picks {
    /// 挑好的路径在纸面上的样子（毫米折线），导出图片用；和选区预览画的一样。
    pub fn on_paper(paths: &[GcodePath], profile: &MachineProfileConfig, tc: &StreamTraceContext) -> Vec<Vec<[f32; 2]>> {
        let m = ToPaper::new(profile, tc);
        strokes(paths).into_iter().map(|s| s.pts.iter().map(|p| m.at(p[0], p[1])).collect()).collect()
    }

    /// 点阵图的预览里落在选区中的点（每个点是一小段横线）。
    pub fn dots_on_paper(&self, preview: &[Vec<[f32; 2]>]) -> Vec<Vec<[f32; 2]>> {
        let pick = self.pages.get(&0).cloned().unwrap_or_default();
        let mid = |l: &Vec<[f32; 2]>| Some([(l.first()?[0] + l.last()?[0]) / 2.0, (l.first()?[1] + l.last()?[1]) / 2.0]);
        preview.iter().filter(|l| mid(l).is_some_and(|p| pick.holds(p))).cloned().collect()
    }

    pub fn filter(&self, page: usize, paths: &[GcodePath], profile: &MachineProfileConfig, tc: &StreamTraceContext) -> Vec<GcodePath> {
        match self.pages.get(&page) {
            Some(p) if !p.is_empty() => pick_paths(paths, p, &ToPaper::new(profile, tc)),
            _ => Vec::new(),
        }
    }
}

/// 记下某一页的选区，返回选中内容的预览。空选区等于把这页的选区去掉。
pub fn set_pick(state: &SharedState, page: usize, pick: Pick) -> Result<PickView, String> {
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let mode = inner.last_active_frontend_mode;
    let p = inner.picks.get_or_insert_with(Picks::default);
    if p.mode != mode {
        *p = Picks { mode, pages: BTreeMap::new(), keys: Vec::new() };
    }
    if pick.is_empty() {
        p.pages.remove(&page);
        return Ok(PickView::default());
    }
    p.pages.insert(page, pick);
    if mode == 2 {
        if let Ok(doc) = state.doc.lock() {
            let keys: Vec<u64> = doc.template.items.iter().map(element_key).collect();
            if let Some(p) = inner.picks.as_mut() {
                p.keys = keys;
            }
        }
    }
    let m = ToPaper::new(&inner.profile, &current_stream_trace_ctx(&inner));
    if let Some((pts, _)) = &inner.last_dot_points {
        let polylines_mm: Vec<_> = inner
            .dots_to_write(pts)
            .iter()
            .map(|q| {
                let a = m.at(q[0], q[1]);
                vec![[a[0] - 0.12, a[1]], [a[0] + 0.12, a[1]]]
            })
            .collect();
        return Ok(PickView { strokes: polylines_mm.len(), polylines_mm, est_seconds: 0 });
    }
    let paths = inner.paths_to_write(page);
    let est_seconds = crate::tempo::stats(&paths, &inner.profile).est_seconds;
    let polylines_mm = Picks::on_paper(&paths, &inner.profile, &current_stream_trace_ctx(&inner));
    Ok(PickView { strokes: polylines_mm.len(), polylines_mm, est_seconds })
}

/// 退出选区书写，恢复写整页。
pub fn clear_picks(state: &SharedState) -> Result<(), String> {
    state.inner.lock().map_err(|_| "状态锁异常")?.picks = None;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::kit;

    #[test]
    fn picked_elements_follow_after_delete() {
        // 选了第 2 个（下标 1，指纹 20）；删掉第 1 个以后它变成下标 0，原来的下标 1 是别的元素
        let mut p = Picks { mode: 2, pages: BTreeMap::new(), keys: vec![10, 20, 30] };
        p.pages.insert(0, Pick { rects: Vec::new(), els: vec![1] });
        p.follow_elements(&[20, 30]);
        assert_eq!(p.pages[&0].els, vec![0]);
        // 选中的被删了：去掉，不写别的
        p.follow_elements(&[30]);
        assert!(p.pages[&0].els.is_empty());
    }
    use bh_config::model::MachineType;

    /// 所有带 X 的行。
    fn moves(g: &str) -> Vec<&str> {
        g.lines().filter(|l| l.starts_with("G0 X") || l.starts_with("G1 X")).collect()
    }

    #[test]
    fn picked_gcode_keeps_position_and_whole_chars() {
        let k = kit("pick", MachineType::Grbl);
        k.text(None, "一二三四五六\n七八九十一二\n三四五六七八", 20.0, 20.0);
        let snap = k.line(vec![[0.0, 0.0], [30.0, 0.0], [30.0, 20.0]], 100.0, 150.0);
        let full = k.gcode(0).unwrap();
        let t = &snap.elements[0];
        // 框住第二行：上下边故意切在字中间偏外一点
        let lh = t.h_mm / 3.0;
        let pick = Pick { rects: vec![[0.0, t.y_mm + lh * 0.9, 200.0, t.y_mm + lh * 2.1]], els: vec![1] };
        let v = set_pick(&k.state, 0, pick).unwrap();
        assert_eq!(v.strokes, 6 * 2 + 1, "第二行 6 个字各两笔，加一条折线");
        let part = k.gcode(0).unwrap();
        // 选中的每一行坐标都原样出现在整页输出里，先后也一样
        let mut it = moves(&full).into_iter();
        for l in moves(&part).into_iter().filter(|l| !l.contains("X0Y0")) {
            assert!(it.any(|f| f == l), "整页输出里找不到 {l}");
        }
        assert!(part.len() < full.len() / 2);
        // 没选东西的页不写，退出后恢复整页
        assert!(k.gcode(0).is_ok());
        set_pick(&k.state, 0, Pick::default()).unwrap();
        assert_eq!(k.gcode(0).unwrap(), full, "清空选区就是写整页");
        clear_picks(&k.state).unwrap();
        assert_eq!(k.gcode(0).unwrap(), full);
    }

    #[test]
    fn char_is_kept_or_dropped_whole() {
        let k = kit("pick_half", MachineType::Ebb);
        let snap = k.text(None, "一二", 20.0, 20.0);
        let b = &snap.elements[0].polylines_mm;
        // 框只盖住第一个字的左边三成：整个字都不写
        let (x0, x1) = (b[0][0][0], b[0][1][0]);
        let cut = |f: f32| set_pick(&k.state, 0, Pick { rects: vec![[0.0, 0.0, x0 + (x1 - x0) * f, 290.0]], els: vec![] }).unwrap().strokes;
        assert_eq!(cut(0.3), 0);
        assert_eq!(cut(0.9), 2, "过半就整个字写，两笔都在");
    }

    #[test]
    fn image_paths_are_clipped() {
        let k = kit("pick_img", MachineType::Grbl);
        let mut p = GcodePath::default();
        p.move_to(0.0, 0.0);
        p.line_to(100.0, 0.0);
        {
            let mut i = k.state.inner.lock().unwrap();
            i.last_active_frontend_mode = 4;
            i.last_pages_machine = vec![vec![p]];
        }
        let m = {
            let i = k.state.inner.lock().unwrap();
            ToPaper::new(&i.profile, &current_stream_trace_ctx(&i))
        };
        let (a, b) = (m.at(20.0, 0.0), m.at(50.0, 0.0));
        let r = [a[0].min(b[0]), a[1].min(b[1]) - 1.0, a[0].max(b[0]), a[1].max(b[1]) + 1.0];
        let v = set_pick(&k.state, 0, Pick { rects: vec![r], els: vec![] }).unwrap();
        let q = &v.polylines_mm;
        assert_eq!(q.len(), 1);
        let len = (q[0][1][0] - q[0][0][0]).hypot(q[0][1][1] - q[0][0][1]);
        assert!((len - 30.0).abs() < 0.05, "只留框里的 30 毫米：{len}");
    }
}
