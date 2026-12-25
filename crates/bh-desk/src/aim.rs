//! 点哪写哪：摄像头画面和机器坐标对上以后，在画面上点一下，笔尖抬着移到纸上同一处。
//!
//! - 标定：机器抬笔依次走到几个点，你在画面上点出笔尖，算出画面像素 ↔ 机器坐标（毫米）的透视对应。
//! - 标定存在 `profile.settings.extra["aim"]`，带一张标定时的小边缘图，用来发现摄像头动了。
//! - 机器坐标就是写字时发给机器的坐标（相对零点），所以在本窗口里「从这里开始写」改了零点，标定会跟着平移；
//!   在别处改过零点、重新连接过，就要「对一下原点」或重新标定。

use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::serial_mgr::TelemetrySnapshot;
use crate::SharedState;

pub type Pt = [f32; 2];
/// 3×3 透视矩阵，行优先。
pub type Mat = [f64; 9];

/// 边缘小图的大小。
pub const TW: usize = 128;
pub const TH: usize = 96;

/// 存下来的标定。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Aim {
    /// 标定时用的摄像头名字。
    pub cam: String,
    /// 标定时的画面大小。
    pub size: [u32; 2],
    /// 每个点：画面 x、y（像素），机器 x、y（毫米）。
    pub pts: Vec<[f32; 4]>,
    /// 标定时的边缘小图（[`TW`]×[`TH`]，base64）。
    pub thumb: String,
}

/// 算好的对应关系。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Map {
    /// 画面像素 → 机器毫米。
    pub to_m: Mat,
    /// 机器毫米 → 画面像素。
    pub to_c: Mat,
    /// 各点算回去的偏差（毫米，均方根）；只有 4 个点时算不出，是 `None`。
    pub err: Option<f32>,
    /// 机器能去的范围：标定点外扩 5 毫米。
    pub area: [f32; 4],
}

pub fn apply(h: &Mat, p: Pt) -> Pt {
    let (x, y) = (p[0] as f64, p[1] as f64);
    let w = h[6] * x + h[7] * y + h[8];
    let w = if w.abs() < 1e-12 { 1e-12 } else { w };
    [((h[0] * x + h[1] * y + h[2]) / w) as f32, ((h[3] * x + h[4] * y + h[5]) / w) as f32]
}

fn mul(a: &Mat, b: &Mat) -> Mat {
    let mut r = [0.0; 9];
    for i in 0..3 {
        for j in 0..3 {
            r[i * 3 + j] = (0..3).map(|k| a[i * 3 + k] * b[k * 3 + j]).sum();
        }
    }
    r
}

pub fn invert(m: &Mat) -> Option<Mat> {
    let c = [
        m[4] * m[8] - m[5] * m[7],
        m[2] * m[7] - m[1] * m[8],
        m[1] * m[5] - m[2] * m[4],
        m[5] * m[6] - m[3] * m[8],
        m[0] * m[8] - m[2] * m[6],
        m[2] * m[3] - m[0] * m[5],
        m[3] * m[7] - m[4] * m[6],
        m[1] * m[6] - m[0] * m[7],
        m[0] * m[4] - m[1] * m[3],
    ];
    let det = m[0] * c[0] + m[1] * c[3] + m[2] * c[6];
    if det.abs() < 1e-15 || !det.is_finite() {
        return None;
    }
    Some(c.map(|v| v / det))
}

/// 把一组点挪到原点、缩到平均距离 √2，数值更稳。
fn norm(p: &[Pt]) -> Mat {
    let n = p.len() as f64;
    let (cx, cy) = p.iter().fold((0.0, 0.0), |a, q| (a.0 + q[0] as f64 / n, a.1 + q[1] as f64 / n));
    let d = p.iter().map(|q| (q[0] as f64 - cx).hypot(q[1] as f64 - cy)).sum::<f64>() / n;
    let s = if d > 1e-9 { std::f64::consts::SQRT_2 / d } else { 1.0 };
    [s, 0.0, -s * cx, 0.0, s, -s * cy, 0.0, 0.0, 1.0]
}

/// 解 n 元线性方程（部分主元消去）。
fn solve(mut a: Vec<Vec<f64>>, mut b: Vec<f64>) -> Option<Vec<f64>> {
    let n = b.len();
    for c in 0..n {
        let p = (c..n).max_by(|&i, &j| a[i][c].abs().total_cmp(&a[j][c].abs()))?;
        if a[p][c].abs() < 1e-12 {
            return None;
        }
        a.swap(c, p);
        b.swap(c, p);
        for r in c + 1..n {
            let f = a[r][c] / a[c][c];
            for k in c..n {
                a[r][k] -= f * a[c][k];
            }
            b[r] -= f * b[c];
        }
    }
    let mut x = vec![0.0; n];
    for r in (0..n).rev() {
        x[r] = (b[r] - (r + 1..n).map(|k| a[r][k] * x[k]).sum::<f64>()) / a[r][r];
    }
    Some(x)
}

/// 从对应点算透视矩阵（4 个点正好，多了按最小二乘）。
pub fn homography(src: &[Pt], dst: &[Pt]) -> Option<Mat> {
    if src.len() < 4 || src.len() != dst.len() {
        return None;
    }
    let (ts, td) = (norm(src), norm(dst));
    let mut ata = vec![vec![0.0; 8]; 8];
    let mut atb = vec![0.0; 8];
    for (s, d) in src.iter().zip(dst) {
        let [x, y] = apply(&ts, *s).map(f64::from);
        let [u, v] = apply(&td, *d).map(f64::from);
        for (row, rhs) in [([x, y, 1.0, 0.0, 0.0, 0.0, -x * u, -y * u], u), ([0.0, 0.0, 0.0, x, y, 1.0, -x * v, -y * v], v)] {
            for i in 0..8 {
                for j in 0..8 {
                    ata[i][j] += row[i] * row[j];
                }
                atb[i] += row[i] * rhs;
            }
        }
    }
    let h = solve(ata, atb)?;
    let hn = [h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7], 1.0];
    let m = mul(&invert(&td)?, &mul(&hn, &ts));
    m.iter().all(|v| v.is_finite()).then_some(m)
}

impl Aim {
    /// 算对应关系；点不够或者点得歪七扭八（三点一线）就是 `None`。
    pub fn map(&self) -> Option<Map> {
        let cam: Vec<Pt> = self.pts.iter().map(|p| [p[0], p[1]]).collect();
        let mm: Vec<Pt> = self.pts.iter().map(|p| [p[2], p[3]]).collect();
        let to_m = homography(&cam, &mm)?;
        let to_c = invert(&to_m)?;
        let res: Vec<f32> = cam.iter().zip(&mm).map(|(c, m)| {
            let q = apply(&to_m, *c);
            (q[0] - m[0]).hypot(q[1] - m[1])
        }).collect();
        let n = res.len();
        // 多出来的点才说明得了准不准；按自由度换算
        let err = (n > 4).then(|| (res.iter().map(|r| r * r).sum::<f32>() / (n - 4) as f32).sqrt());
        let area = mm.iter().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |a, p| [a[0].min(p[0]), a[1].min(p[1]), a[2].max(p[0]), a[3].max(p[1])]);
        Some(Map { to_m, to_c, err, area: [area[0] - 5.0, area[1] - 5.0, area[2] + 5.0, area[3] + 5.0] })
    }

    /// 零点挪到了旧坐标的 `z`：所有机器坐标跟着减掉。
    pub fn shift(&mut self, z: Pt) {
        for p in &mut self.pts {
            p[2] -= z[0];
            p[3] -= z[1];
        }
    }

    pub fn thumb_px(&self) -> Option<Vec<u8>> {
        base64::engine::general_purpose::STANDARD.decode(&self.thumb).ok().filter(|v| v.len() == TW * TH)
    }
}

impl Map {
    pub fn inside(&self, m: Pt) -> bool {
        m[0] >= self.area[0] && m[0] <= self.area[2] && m[1] >= self.area[1] && m[1] <= self.area[3]
    }
}

/// 画面缩成 [`TW`]×[`TH`] 的边缘图（亮度变化大的地方亮）。
pub fn thumb(rgba: &[u8], w: u32, h: u32) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let mut g = vec![0f32; TW * TH];
    if w == 0 || h == 0 || rgba.len() < w * h * 4 {
        return vec![0; TW * TH];
    }
    for (ty, row) in g.chunks_mut(TW).enumerate() {
        let (y0, y1) = (ty * h / TH, ((ty + 1) * h / TH).max(ty * h / TH + 1).min(h));
        for (tx, v) in row.iter_mut().enumerate() {
            let (x0, x1) = (tx * w / TW, ((tx + 1) * w / TW).max(tx * w / TW + 1).min(w));
            let mut s = 0u32;
            for y in y0..y1 {
                for x in x0..x1 {
                    let i = (y * w + x) * 4;
                    s += (rgba[i] as u32 * 299 + rgba[i + 1] as u32 * 587 + rgba[i + 2] as u32 * 114) / 1000;
                }
            }
            *v = s as f32 / ((y1 - y0) * (x1 - x0)) as f32;
        }
    }
    let mut out = vec![0u8; TW * TH];
    for y in 1..TH - 1 {
        for x in 1..TW - 1 {
            let gx = g[y * TW + x + 1] - g[y * TW + x - 1];
            let gy = g[(y + 1) * TW + x] - g[(y - 1) * TW + x];
            out[y * TW + x] = (gx.abs() + gy.abs()).min(255.0) as u8;
        }
    }
    out
}

/// 摄像头还在不在原来的位置。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Still {
    Yes,
    /// 画面整体挪了这么多（小图像素，乘 `画面宽 / TW` 是原画面像素）。
    Shifted(i32, i32),
    /// 对不上了（转了、换了地方、挡住了）。
    Lost,
}

/// 拿现在的边缘图和标定时的比：整体平移一两个像素以上就算动了。
/// 写上去的字、走动的笔架只占一小块，用中位数比，不会误报。
pub fn still(base: &[u8], now: &[u8]) -> Still {
    if base.len() != TW * TH || now.len() != TW * TH {
        return Still::Lost;
    }
    const R: i32 = 6;
    let score = |dx: i32, dy: i32| -> f32 {
        let mut d: Vec<u16> = Vec::with_capacity(TW * TH);
        for y in R..TH as i32 - R {
            for x in R..TW as i32 - R {
                let a = base[(y * TW as i32 + x) as usize];
                let b = now[((y + dy) * TW as i32 + x + dx) as usize];
                // 只比有边的地方
                if a > 24 || b > 24 {
                    d.push((a as i16 - b as i16).unsigned_abs());
                }
            }
        }
        if d.len() < 40 {
            return 0.0;
        }
        let k = d.len() / 2;
        *d.select_nth_unstable(k).1 as f32
    };
    let zero = score(0, 0);
    let mut best = (0, 0, zero);
    for dy in -R..=R {
        for dx in -R..=R {
            let s = score(dx, dy);
            if s < best.2 - 0.5 {
                best = (dx, dy, s);
            }
        }
    }
    let edges = base.iter().filter(|&&v| v > 24).count();
    if edges < 40 {
        // 标定时就几乎没有东西可比
        return Still::Yes;
    }
    let mean = base.iter().map(|&v| v as f32).sum::<f32>() / edges as f32;
    if best.2 > mean * 0.8 {
        return Still::Lost;
    }
    if (best.0, best.1) != (0, 0) && best.2 < zero * 0.75 {
        return Still::Shifted(best.0, best.1);
    }
    Still::Yes
}

pub fn load(state: &SharedState) -> Aim {
    state
        .inner
        .lock()
        .ok()
        .and_then(|i| i.profile.settings.extra.get("aim").cloned())
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

pub fn save(state: &SharedState, a: &Aim) -> Result<(), String> {
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    if a.pts.is_empty() {
        inner.profile.settings.extra.remove("aim");
    } else {
        inner.profile.settings.extra.insert("aim".into(), serde_json::to_value(a).map_err(|e| e.to_string())?);
    }
    Ok(())
}

/// 新标定：存下点和这时的画面边缘图。
pub fn make(cam: &str, size: [u32; 2], pts: Vec<[f32; 4]>, frame: &[u8]) -> Aim {
    Aim {
        cam: cam.into(),
        size,
        pts,
        thumb: base64::engine::general_purpose::STANDARD.encode(thumb(frame, size[0], size[1])),
    }
}

/// 页面上的点（毫米）→ 机器坐标：写字时的变换是仿射的，取三点量出来再反过来。
type ToMachine = Box<dyn Fn(Pt) -> Pt>;

fn page_to_machine(state: &SharedState) -> Result<(ToMachine, Pt), String> {
    crate::ensure_latest_machine_paths(state);
    let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let tc = crate::current_stream_trace_ctx(&inner);
    let f = |x: f32, y: f32| crate::porting_ext::machine_pt_to_screen_mm_with_ctx(x, y, &inner.profile, &tc);
    let o = f(0.0, 0.0);
    let ex = f(1.0, 0.0);
    let ey = f(0.0, 1.0);
    // 机器 → 页面：p = o + A·m
    let a = [(ex.0 - o.0) as f64, (ey.0 - o.0) as f64, (ex.1 - o.1) as f64, (ey.1 - o.1) as f64];
    let det = a[0] * a[3] - a[1] * a[2];
    if det.abs() < 1e-9 {
        return Err("算不出页面和机器坐标的对应".into());
    }
    let inv = [a[3] / det, -a[1] / det, -a[2] / det, a[0] / det];
    let (ox, oy) = (o.0 as f64, o.1 as f64);
    let page = [tc.page_w_mm, tc.page_h_mm];
    let page = if page[0] > 10.0 && page[1] > 10.0 { page } else { [210.0, 297.0] };
    Ok((
        Box::new(move |p: Pt| {
            let (dx, dy) = (p[0] as f64 - ox, p[1] as f64 - oy);
            [(inv[0] * dx + inv[1] * dy) as f32, (inv[2] * dx + inv[3] * dy) as f32]
        }),
        page,
    ))
}

/// 标定时机器要去的点（机器坐标）：纸面往里收 `inset` 毫米的 3×3 九个点，蛇形走，少跑路。
/// 5 个点时点偏 1.5 像素误差会到 2 毫米；9 个点能压到 1.5 毫米以内（见测试）。
pub fn targets(state: &SharedState, inset: f32) -> Result<Vec<Pt>, String> {
    let (to_m, page) = page_to_machine(state)?;
    // 纸很小（不到 20 毫米）时上限会比下限小，clamp 会 panic
    let i = inset.clamp(5.0, (page[0].min(page[1]) / 2.0 - 5.0).max(5.0));
    let (w, h) = (page[0], page[1]);
    let xs = [i, w / 2.0, w - i];
    let ys = [i, h / 2.0, h - i];
    Ok((0..9)
        .map(|k| {
            let (r, c) = (k / 3, k % 3);
            let c = if r == 1 { 2 - c } else { c };
            to_m([xs[c], ys[r]])
        })
        .collect())
}

/// 这一页要写的内容（机器坐标的折线），叠到画面上看写在哪。
pub fn content(state: &SharedState, page: usize) -> Vec<Vec<Pt>> {
    crate::ensure_latest_machine_paths(state);
    let Ok(inner) = state.inner.lock() else { return Vec::new() };
    if inner.last_pages_machine.is_empty() {
        return Vec::new();
    }
    let idx = page.min(inner.last_pages_machine.len() - 1);
    crate::paths_to_polylines(&inner.paths_to_write(idx))
}

/// 抬笔移到机器坐标 `m`；`zero` 为真时到了以后把这里设成零点（标定跟着平移）。
pub fn goto(state: &SharedState, m: Pt, zero: bool) -> Result<TelemetrySnapshot, String> {
    let mut a = load(state);
    let map = a.map().ok_or("还没有标定，先点「标定」")?;
    // 挪零点时从原来的零点走过去：零点到标定范围这一片都去得了（标定点往纸里收了一截，零点自己在范围外）
    let near = |v: f32, lo: f32, hi: f32| v >= lo.min(-5.0) && v <= hi.max(5.0);
    let ok = map.inside(m) || zero && near(m[0], map.area[0], map.area[2]) && near(m[1], map.area[1], map.area[3]);
    if !ok {
        return Err("点的地方超出了标定范围，机器不去。要到更远的地方，请把标定点放大一些重新标定".into());
    }
    crate::serial_mgr::wait_jog(&state.serial)?;
    let (snap, off) = {
        let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
        ser.aim_goto(m[0] as f64, m[1] as f64, zero)?;
        (ser.snapshot(), ser.zero_offset())
    };
    if zero {
        // 设置里有偏移时，设完零点那里的坐标是（偏移 X，偏移 Y），不是 (0, 0)
        a.shift([m[0] - off[0], m[1] - off[1]]);
        save(state, &a)?;
    }
    Ok(snap)
}

/// 标定时让机器走到某个点（不检查范围，范围就是这些点定的）。
pub fn visit(state: &SharedState, m: Pt) -> Result<TelemetrySnapshot, String> {
    crate::serial_mgr::wait_jog(&state.serial)?;
    let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
    ser.aim_goto(m[0] as f64, m[1] as f64, false)?;
    Ok(ser.snapshot())
}

/// 机器回到零点；回去以后在画面上点笔尖，用 [`reanchor`] 把标定对回来。
pub fn home(state: &SharedState) -> Result<TelemetrySnapshot, String> {
    crate::serial_mgr::wait_jog(&state.serial)?;
    let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
    ser.aim_goto(0.0, 0.0, false)?;
    Ok(ser.snapshot())
}

/// 笔在零点，画面上看到它在 `px`：标定整体平移对回来（摄像头没动、只是零点变了的时候用）。
pub fn reanchor(state: &SharedState, px: Pt) -> Result<Pt, String> {
    let mut a = load(state);
    let map = a.map().ok_or("还没有标定")?;
    let z = apply(&map.to_m, px);
    a.shift(z);
    save(state, &a)?;
    Ok(z)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{kit, RecPort};
    use bh_config::model::MachineType;

    fn cam_of() -> Mat {
        // 摄像头斜着看纸：毫米 → 像素
        [2.1, 0.35, 120.0, -0.12, 1.85, 60.0, 0.0004, 0.0009, 1.0]
    }

    #[test]
    fn homography_round_trips_and_reports_error() {
        let c = cam_of();
        let mm: Vec<Pt> = vec![[10.0, -10.0], [190.0, -12.0], [185.0, -280.0], [12.0, -275.0], [100.0, -150.0]];
        let px: Vec<Pt> = mm.iter().map(|m| apply(&c, *m)).collect();
        let a = Aim { pts: px.iter().zip(&mm).map(|(p, m)| [p[0], p[1], m[0], m[1]]).collect(), ..Default::default() };
        let map = a.map().unwrap();
        assert!(map.err.unwrap() < 0.05, "{:?}", map.err);
        for m in [[50.0f32, -60.0f32], [150.0, -220.0]] {
            let back = apply(&map.to_m, apply(&c, m));
            assert!((back[0] - m[0]).abs() < 0.05 && (back[1] - m[1]).abs() < 0.05, "{back:?}");
            let p = apply(&map.to_c, m);
            let q = apply(&c, m);
            assert!((p[0] - q[0]).abs() < 0.05 && (p[1] - q[1]).abs() < 0.05);
        }
        assert!(map.inside([100.0, -150.0]) && !map.inside([300.0, -150.0]) && map.inside([5.0, -5.0]) && !map.inside([0.0, 0.0]));
        // 点错一个：偏差变大
        let mut bad = a.clone();
        bad.pts[2][0] += 25.0;
        let m = bad.map().unwrap();
        assert!(m.err.unwrap() > 2.0, "{m:?}");
        // 4 个点算不出偏差；三点一线算不出来
        let four = Aim { pts: a.pts[..4].to_vec(), ..Default::default() };
        assert!(four.map().unwrap().err.is_none());
        let line = Aim { pts: (0..5).map(|i| [i as f32, i as f32, i as f32, 0.0]).collect(), ..Default::default() };
        assert!(line.map().is_none());
    }

    /// 验收的模拟：640×480 画面看 A4，标定时每次点偏最多 1.5 像素，A4 内随机 20 处误差都不超过 1.5 毫米。
    #[test]
    fn twenty_random_points_within_tolerance_with_sloppy_clicks() {
        let c: Mat = [1.45, 0.22, 180.0, -0.08, 1.28, 40.0, 0.00025, 0.0006, 1.0];
        let mut seed = 7u32;
        let mut rnd = move || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as f32 / (1u32 << 24) as f32
        };
        let t: Vec<Pt> = (0..9).map(|i| [20.0 + 85.0 * (i % 3) as f32, 20.0 + 128.5 * (i / 3) as f32]).collect();
        let pts = t.iter().map(|m| {
            let p = apply(&c, *m);
            [p[0] + (rnd() - 0.5) * 3.0, p[1] + (rnd() - 0.5) * 3.0, m[0], m[1]]
        }).collect();
        let map = Aim { pts, ..Default::default() }.map().unwrap();
        let mut worst = 0f32;
        for _ in 0..20 {
            let m = [10.0 + rnd() * 190.0, 10.0 + rnd() * 277.0];
            let got = apply(&map.to_m, apply(&c, m));
            worst = worst.max((got[0] - m[0]).hypot(got[1] - m[1]));
        }
        assert!(worst <= 1.5, "最大误差 {worst} 毫米");
    }

    /// 合成一张有内容的画面，`dx, dy` 是整体平移（像素）。
    fn scene(dx: i32, dy: i32, extra: bool) -> Vec<u8> {
        let (w, h) = (640usize, 480usize);
        let mut v = vec![200u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let (sx, sy) = (x as i32 - dx, y as i32 - dy);
                let ink = (sx % 97 < 6 && sy > 60 && sy < 420) || (sy % 71 < 5 && sx > 50 && sx < 600) || ((sx - 300).pow(2) + (sy - 240).pow(2) < 2500);
                let pen = extra && x > 400 && x < 460 && y > 100 && y < 180;
                let g = if ink || pen { 30 } else { 200 };
                v[(y * w + x) * 4..(y * w + x) * 4 + 3].fill(g);
            }
        }
        v
    }

    #[test]
    fn camera_moves_are_noticed_but_pen_and_ink_are_not() {
        let base = thumb(&scene(0, 0, false), 640, 480);
        assert_eq!(still(&base, &thumb(&scene(0, 0, false), 640, 480)), Still::Yes);
        assert_eq!(still(&base, &thumb(&scene(0, 0, true), 640, 480)), Still::Yes, "笔架挡住一块不算动");
        match still(&base, &thumb(&scene(15, -10, false), 640, 480)) {
            Still::Shifted(x, y) => assert!((x, y) != (0, 0)),
            s => panic!("{s:?}"),
        }
        let blank = vec![120u8; 640 * 480 * 4];
        assert_eq!(still(&base, &thumb(&blank, 640, 480)), Still::Lost);
    }

    #[test]
    fn goto_lifts_pen_checks_range_and_shifts_calibration_with_zero() {
        let k = kit("aim_goto", MachineType::Grbl);
        let c = cam_of();
        let t = targets(&k.state, 20.0).unwrap();
        assert_eq!(t.len(), 9);
        // A4 左上原点（测试机 y 往下是负的）：四角间距 170 × 257，第二排倒着走
        assert!(((t[2][0] - t[0][0]).abs() - 170.0).abs() < 0.01 && ((t[6][1] - t[0][1]).abs() - 257.0).abs() < 0.01, "{t:?}");
        assert!((t[3][0] - t[2][0]).abs() < 0.01 && (t[5][0] - t[0][0]).abs() < 0.01);
        let pts = t.iter().map(|m| {
            let p = apply(&c, *m);
            [p[0], p[1], m[0], m[1]]
        }).collect();
        save(&k.state, &make("假摄像头", [640, 480], pts, &scene(0, 0, false))).unwrap();
        assert!(goto(&k.state, t[4], false).is_err(), "没连机器不动");
        let port = RecPort::new(MachineType::Grbl);
        port.plug(&k.state);
        let m = apply(&load(&k.state).map().unwrap().to_m, apply(&c, [60.0, -80.0]));
        goto(&k.state, m, false).unwrap();
        {
            let lines = port.0.lock().unwrap().lines.clone();
            let up = lines.iter().position(|l| l.starts_with("M3") || l.starts_with("M5") || l.contains('Z') || l.starts_with("G1 G90")).expect("先抬笔");
            let go = lines.iter().position(|l| l.starts_with("G0 X60.0") && l.contains("Y-80.0")).unwrap_or_else(|| panic!("{lines:?}"));
            assert!(up < go, "{lines:?}");
        }
        assert!(goto(&k.state, [500.0, -80.0], false).unwrap_err().contains("超出"));
        // 标定点往纸里收了一截：零点自己、拖开几毫米都在标定范围外，可是「就按这样写」去得了；点画面还是不去
        assert!(goto(&k.state, [0.0, 0.0], false).is_err());
        goto(&k.state, [0.0, 0.0], true).unwrap();
        goto(&k.state, [3.0, -2.0], true).unwrap();
        goto(&k.state, [-3.0, 2.0], true).unwrap();
        assert!(goto(&k.state, [-60.0, -80.0], true).is_err() && goto(&k.state, [500.0, -80.0], true).is_err());
        // 在这里设零点：标定跟着挪，同一处画面现在是 (0, 0)
        goto(&k.state, m, true).unwrap();
        let back = apply(&load(&k.state).map().unwrap().to_m, apply(&c, [60.0, -80.0]));
        assert!(back[0].abs() < 0.05 && back[1].abs() < 0.05, "{back:?}");
        // 对一下原点：笔在零点，画面上看到它在原来 (100, -100) 的位置
        let px = apply(&c, [100.0, -100.0]);
        let z = reanchor(&k.state, px).unwrap();
        assert!((z[0] - 40.0).abs() < 0.05 && (z[1] + 20.0).abs() < 0.05, "{z:?}");
        assert!(!content(&k.state, 0).is_empty() || k.gcode(0).is_err());
    }
}
