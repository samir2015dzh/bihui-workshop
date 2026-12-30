//! 书写快慢三档：静音、推荐、狂速。
//!
//! 「推荐」就是机器设置里填的速度；另外两档存的是相对它的百分比，按机器保存在 `Settings.json` 的 `tempo` 里。
//! 笔画都是很短的线段，机器没加到最高速度就要拐弯，光改速度往往看不出差别：所以「静音」把速度压到真正起作用的
//! 程度，「狂速」在 Grbl 上还会临时调高机器的加速度（见 `accel.rs`，写完改回）。

use bh_config::model::MachineType;
use bh_config::MachineProfileConfig;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Cow;

use crate::{PathStats, SharedState};
use bh_gcode::Path as GcodePath;

/// 一档相对「推荐」的百分比。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Ratio {
    /// 书写速度。
    pub feed: f32,
    /// 空走速度。
    pub jog: f32,
    /// 抬落笔速度（靠 Z 轴或挤出轴步进抬笔的机器才有）。
    pub pen: f32,
    /// 抬落笔后的等待时间。
    pub wait: f32,
    /// 机器加速度（只有 Grbl 能临时改）。
    pub acc: f32,
}

impl Default for Ratio {
    fn default() -> Self {
        Ratio { feed: 100.0, jog: 100.0, pen: 100.0, wait: 100.0, acc: 100.0 }
    }
}

impl Ratio {
    const QUIET: Ratio = Ratio { feed: 12.0, jog: 15.0, pen: 12.0, wait: 150.0, acc: 100.0 };
    const FAST: Ratio = Ratio { feed: 180.0, jog: 160.0, pen: 150.0, wait: 50.0, acc: 150.0 };
    /// 以前的默认值：还没有加速度这一项、数值也没改过的，换成现在的默认。
    const OLD: [Ratio; 2] = [Ratio { feed: 60.0, jog: 50.0, pen: 50.0, wait: 150.0, acc: 100.0 }, Ratio { acc: 100.0, ..Ratio::FAST }];

    /// 「静音」的默认值：不管机器设置里填多快，都压到每分钟一千多毫米；本来就慢的机器至少再慢四成。
    fn quiet_for(p: &MachineProfileConfig) -> Self {
        let k = |want: f32, set: i32, most: f32| (want / set.max(1) as f32 * 100.0).round().clamp(10.0, most);
        let z = if p.machine.kind == Some(MachineType::Marlin) { p.marlin.z_speed } else { p.grbl.z_speed };
        Ratio { feed: k(1200.0, p.settings.feed_rate, 60.0), jog: k(1500.0, p.settings.jog_speed, 50.0), pen: k(1200.0, z, 50.0), ..Ratio::QUIET }
    }

    fn clamped(self) -> Self {
        let c = |v: f32, lo: f32| if v.is_finite() { v.clamp(lo, 400.0) } else { 100.0 };
        Ratio { feed: c(self.feed, 10.0), jog: c(self.jog, 10.0), pen: c(self.pen, 10.0), wait: c(self.wait, 0.0), acc: c(self.acc, 20.0).min(300.0) }
    }
}

/// 当前用哪一档（0 静音、1 推荐、2 狂速），以及两头那两档的数值。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Tempo {
    pub cur: usize,
    pub quiet: Ratio,
    pub fast: Ratio,
}

impl Default for Tempo {
    fn default() -> Self {
        Tempo { cur: 1, quiet: Ratio::QUIET, fast: Ratio::FAST }
    }
}

impl Tempo {
    pub fn of(p: &MachineProfileConfig) -> Self {
        let v = p.settings.extra.get("tempo");
        let part = |k: &str, def: Ratio, old: Ratio| {
            let Some(x) = v.and_then(|v| v.get(k)) else { return def };
            let Ok(r) = serde_json::from_value::<Ratio>(x.clone()) else { return def };
            match x.get("acc") {
                Some(_) => r,
                None if r == old => def,
                None => Ratio { acc: def.acc, ..r },
            }
        };
        let cur = v.and_then(|v| v.get("cur")).and_then(Value::as_u64).map_or(1, |c| c.min(2) as usize);
        let d = Tempo::defaults(p);
        Tempo { cur, quiet: part("quiet", d.quiet, Ratio::OLD[0]), fast: part("fast", d.fast, Ratio::OLD[1]) }
    }

    pub fn defaults(p: &MachineProfileConfig) -> Self {
        Tempo { cur: 1, quiet: Ratio::quiet_for(p), fast: Ratio::FAST }
    }

    /// 存盘用：没改过的那档不写，默认值跟着机器设置走。
    fn stored(&self, p: &MachineProfileConfig) -> Value {
        let d = Tempo::defaults(p);
        let mut m = serde_json::Map::from_iter([("cur".to_string(), Value::from(self.cur))]);
        for (k, r, def) in [("quiet", self.quiet, d.quiet), ("fast", self.fast, d.fast)] {
            if r != def {
                m.insert(k.into(), serde_json::to_value(r).unwrap_or(Value::Null));
            }
        }
        Value::Object(m)
    }

    pub fn ratio(&self) -> Ratio {
        match self.cur {
            0 => self.quiet.clamped(),
            2 => self.fast.clamped(),
            _ => Ratio::default(),
        }
    }
}

fn scale(v: i32, pct: f32) -> i32 {
    ((v as f32 * pct / 100.0).round() as i32).max(1)
}

/// 按当前档位换算好速度的配置；「推荐」档原样返回。
pub fn effective(p: &MachineProfileConfig) -> Cow<'_, MachineProfileConfig> {
    let r = Tempo::of(p).ratio();
    if r == Ratio::default() {
        return Cow::Borrowed(p);
    }
    let mut p = p.clone();
    let s = &mut p.settings;
    (s.feed_rate, s.jog_speed) = (scale(s.feed_rate, r.feed), scale(s.jog_speed, r.jog));
    (s.tool_on_delay, s.tool_off_delay) = (s.tool_on_delay * r.wait / 100.0, s.tool_off_delay * r.wait / 100.0);
    p.grbl.z_speed = scale(p.grbl.z_speed, r.pen);
    p.marlin.z_speed = scale(p.marlin.z_speed, r.pen);
    Cow::Owned(p)
}

/// 机器自己的最高速度（毫米/分）和加速度（毫米/秒²），X、Y、Z。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Motion {
    pub v: [f32; 3],
    pub a: [f32; 3],
}

impl Motion {
    /// 上次连机时读到的；没连过就没有。
    fn of(p: &MachineProfileConfig) -> Option<Self> {
        let m: Motion = serde_json::from_value(p.settings.extra.get("motion")?.clone()).ok()?;
        m.v.iter().chain(&m.a).all(|x| x.is_finite() && *x > 0.0).then_some(m)
    }
}

/// 界面发来的整份配置里没有（或是旧的）机器参数：照后端这份来。
pub fn keep_motion(from: &MachineProfileConfig, to: &mut MachineProfileConfig) {
    match from.settings.extra.get("motion") {
        Some(v) => to.settings.extra.insert("motion".into(), v.clone()),
        None => to.settings.extra.remove("motion"),
    };
}

/// 从机器读到了最高速度、加速度：记下来，没连机器时预计用时也算得准。
pub fn note_motion(inner: &mut crate::AppInner, m: Motion) {
    if inner.profile.machine.kind != Some(MachineType::Grbl) || Motion::of(&inner.profile) == Some(m) {
        return;
    }
    let v = serde_json::to_value(m).unwrap_or(Value::Null);
    inner.profile.settings.extra.insert("motion".into(), v.clone());
    // 存不进也不要紧，下次连上再读
    let _ = save_extra(inner, "motion", v);
}

/// 只改盘上那份设置里的一项：内存里的可能带着「仅本次会话生效」的改动，整份写回去就变成永久的了。
fn save_extra(inner: &crate::AppInner, key: &str, v: Value) -> Result<(), String> {
    let Some(dir) = &inner.config_dir else { return Ok(()) };
    let p = &inner.profile;
    let name = p.machine.name.as_deref().unwrap_or("");
    let path = dir.machine_dir(name).join("settings.json");
    let mut disk = bh_config::load_file(&path, p.settings.clone()).ok().flatten().unwrap_or_else(|| p.settings.clone());
    disk.extra.insert(key.into(), v);
    dir.save_machine_file(name, "settings.json", &disk).map(|_| ()).map_err(|e| e.to_string())
}

/// 路径统计，预计用时按当前档位算，加减速也算进去。
pub fn stats(paths: &[GcodePath], p: &MachineProfileConfig) -> PathStats {
    let e = effective(p);
    let count = || crate::compute_stats(paths, e.settings.feed_rate, e.settings.jog_speed);
    let time = || seconds(paths, &e, Tempo::of(p).ratio()).round() as i64;
    // 笔画多时两样同时算
    let (s, est_seconds) = if paths.len() > 5000 {
        std::thread::scope(|sc| {
            let t = sc.spawn(time);
            (count(), t.join().expect("估时出错"))
        })
    } else {
        (count(), time())
    };
    PathStats { est_seconds, ..s }
}

/// 从静止走 `d` 毫米再停下。
fn hop(d: f64, v: f64, a: f64) -> f64 {
    if d >= v * v / a { d / v + v / a } else { 2.0 * (d / a).sqrt() }
}

/// 一笔里连着走的小段。规划方式同 Grbl 1.1：拐角按偏差 0.01 毫米限速，再前后各推一遍。
#[derive(Default)]
struct Stroke {
    /// 每段的长度、方向、最高速度、加速度。
    seg: Vec<(f64, [f64; 2], f64, f64)>,
    /// 每段开头的速度平方。
    v2: Vec<f64>,
}

impl Stroke {
    fn time(&mut self) -> f64 {
        let (b, n) = (&self.seg, self.seg.len());
        self.v2.clear();
        self.v2.resize(n + 1, 0.0);
        let j = &mut self.v2;
        for i in 1..n {
            let (p, q) = (&b[i - 1], &b[i]);
            let cos = -(p.1[0] * q.1[0] + p.1[1] * q.1[1]);
            let top = (p.2 * p.2).min(q.2 * q.2);
            j[i] = if cos > 0.999_999 {
                0.0
            } else if cos < -0.999_999 {
                top
            } else {
                let half = ((1.0 - cos) / 2.0).sqrt();
                top.min(p.3.min(q.3) * 0.01 * half / (1.0 - half))
            };
        }
        for i in (0..n).rev() {
            j[i] = j[i].min(j[i + 1] + 2.0 * b[i].3 * b[i].0);
        }
        let mut t = 0.0;
        for i in 0..n {
            let (d, _, v, a) = b[i];
            j[i + 1] = j[i + 1].min(j[i] + 2.0 * a * d);
            let peak = (v * v).min((2.0 * a * d + j[i] + j[i + 1]) / 2.0);
            let pv = peak.sqrt();
            t += (2.0 * pv - j[i].sqrt() - j[i + 1].sqrt()) / a + (d - (2.0 * peak - j[i] - j[i + 1]) / (2.0 * a)).max(0.0) / pv;
        }
        self.seg.clear();
        t
    }
}

/// 写完要多少秒；`e` 是已经按档位 `r` 换算过的设置。
fn seconds(paths: &[GcodePath], e: &MachineProfileConfig, r: Ratio) -> f64 {
    use bh_config::model::{GrblType, MarlinType};
    let kind = e.machine.kind.unwrap_or(MachineType::Grbl);
    let grbl = kind == MachineType::Grbl;
    let m = Motion::of(e).filter(|_| grbl);
    let k = if grbl { f64::from(r.acc) / 100.0 } else { 1.0 };
    // 没读到过机器参数：加速度按常见的 1000 算，速度不设上限
    let vmax = m.map_or([f64::INFINITY; 3], |m| m.v.map(|x| f64::from(x) / 60.0));
    // EBB 每段匀速走，没有加减速
    let acc = if kind == MachineType::Ebb { [1e9; 3] } else { m.map_or([1000.0; 3], |m| m.a.map(f64::from)).map(|a| a * k) };
    let feed = f64::from(e.settings.feed_rate.max(60)) / 60.0;
    // Grbl 的空走不看设置，一律用机器的最高速度，只有 100%、50%、25% 三档
    let slow = if !grbl || r.jog > 75.0 { 1.0 } else if r.jog > 37.0 { 0.5 } else { 0.25 };
    let jog = if m.is_some() { f64::INFINITY } else { f64::from(e.settings.jog_speed.max(60)) / 60.0 };
    let limit = |u: [f64; 2], lim: [f64; 3]| (lim[0] / u[0].abs().max(1e-9)).min(lim[1] / u[1].abs().max(1e-9));

    let z = match kind {
        MachineType::Grbl if e.grbl.kind == Some(GrblType::Stepper) => Some((e.grbl.z_on - e.grbl.z_off, e.grbl.z_speed)),
        MachineType::Marlin if matches!(e.marlin.kind, Some(MarlinType::Stepper | MarlinType::EStepper)) => Some((e.marlin.pen_down_mm - e.marlin.pen_up_mm, e.marlin.z_speed)),
        _ => None,
    };
    let pen = match z {
        Some((d, v)) => 2.0 * hop(f64::from(d).abs(), (f64::from(v.max(60)) / 60.0).min(vmax[2]), acc[2]),
        None => 0.08,
    } + if kind == MachineType::KAt { 0.04 } else { f64::from(e.settings.tool_on_delay.max(0.0) + e.settings.tool_off_delay.max(0.0)) };

    let mut t = 0.0;
    let mut run = Stroke::default();
    let mut last: Option<[f64; 2]> = None;
    for p in paths {
        for (c, ty) in p.coords.as_chunks::<2>().0.iter().zip(&p.types) {
            let line = *ty == bh_gcode::LINE;
            if !line {
                t += run.time() + pen;
            }
            let at = [f64::from(c[0]), f64::from(c[1])];
            if !at[0].is_finite() || !at[1].is_finite() {
                continue;
            }
            let Some(from) = last.replace(at) else { continue };
            let d = crate::dist(at[0] - from[0], at[1] - from[1]);
            if d < 1e-6 {
                continue;
            }
            let u = [(at[0] - from[0]) / d, (at[1] - from[1]) / d];
            let a = limit(u, acc);
            if line {
                run.seg.push((d, u, feed.min(limit(u, vmax)), a));
            } else {
                t += hop(d, jog.min(limit(u, vmax) * slow), a);
            }
        }
    }
    t + run.time()
}

/// 把已经生成好的指令从一档换到另一档（队列里早先排好的页、外部文件用）。
pub fn retime(gcode: &str, kind: MachineType, from: Ratio, to: Ratio) -> String {
    if from == (Ratio { acc: from.acc, ..to }) {
        return gcode.to_string();
    }
    let (feed, jog, pen, wait) = (to.feed / from.feed, to.jog / from.jog, to.pen / from.pen, if from.wait > 0.0 { to.wait / from.wait } else { 1.0 });
    let kat = kind == MachineType::KAt;
    let mut down = false;
    let mut out = String::with_capacity(gcode.len() + 16);
    for raw in gcode.lines() {
        let l = raw.trim();
        let new = if kind == MachineType::Ebb {
            ebb_line(l, &mut down, feed, jog, wait)
        } else if kat && (l.starts_with("G1G90 E") || l == bh_serial::commands::kat::eject_x() || l == bh_serial::commands::kat::eject_y()) {
            None
        } else if let Some(p) = l.strip_prefix("G4 P") {
            let ms = kind == MachineType::Marlin;
            p.parse::<f32>().ok().map(|v| if ms { format!("G4 P{}", (v * wait).round()) } else { format!("G4 P{}", bh_serial::javafmt::g_float(v * wait)) })
        } else {
            // 只看注释前面的指令部分：`F1500 ; Fast`、`(F100)` 里注释的 F 不能改；小写、不带空格（G0X10）也认
            let cut = l.find([';', '(']).unwrap_or(l.len());
            let (code, note) = l.split_at(cut);
            let up = code.to_ascii_uppercase();
            let xy = up.contains(['X', 'Y']);
            let g0 = up.match_indices('G').any(|(i, _)| {
                let n: String = up[i + 1..].chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
                n.parse::<f32>() == Ok(0.0)
            });
            let k = if !xy && up.contains(['Z', 'E']) {
                pen
            } else if g0 {
                jog
            } else {
                feed
            };
            scale_word(code, 'F', k).map(|c| format!("{c}{note}"))
        };
        out.push_str(new.as_deref().unwrap_or(l));
        out.push('\n');
    }
    out
}

fn ebb_line(l: &str, down: &mut bool, feed: f32, jog: f32, wait: f32) -> Option<String> {
    let f: Vec<&str> = l.split(',').collect();
    match f.as_slice() {
        ["SP", s, ms] => {
            *down = *s == "0";
            Some(format!("SP,{s},{}", (ms.parse::<f32>().ok()? * wait).round()))
        }
        ["XM", ms, a, b] => {
            let (n, m) = (a.parse::<f64>().ok()?.abs(), b.parse::<f64>().ok()?.abs());
            // 固件每个电机最快 25000 步/秒；混合轴斜着走时一个电机走 |A|+|B| 步
            let least = ((n + m) / 25.0).ceil().max(1.0);
            let t = ms.parse::<f64>().ok()? / f64::from(if *down { feed } else { jog });
            Some(format!("XM,{},{a},{b}", t.round().max(least)))
        }
        _ => None,
    }
}

/// 把一行里 `F1500` 这样的数字乘上倍数。
fn scale_word(l: &str, w: char, k: f32) -> Option<String> {
    let i = l.rfind([w, w.to_ascii_lowercase()])? + 1;
    let n = l[i..].find(|c: char| !c.is_ascii_digit() && c != '.').map_or(l.len(), |x| i + x);
    let v: f32 = l[i..n].parse().ok()?;
    Some(format!("{}{}{}", &l[..i], (v * k).round().max(1.0), &l[n..]))
}

/// 给界面看的三档：换算后的速度和预计用时。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TempoView {
    pub tempo: Tempo,
    /// 「恢复默认」用的数值。
    pub defaults: Tempo,
    /// 存进设置里的样子。
    pub stored: Value,
    /// 三档各自的书写、空走速度（毫米/分）。
    pub speeds: [[i32; 2]; 3],
    /// 当前页三档各要多少秒。
    pub est: [i64; 3],
    /// 抬落笔速度能不能调。
    pub pen: bool,
    /// 书写中能不能马上生效。
    pub live: bool,
    /// 能不能临时改机器的加速度。
    pub acc: bool,
}

pub fn tempo_view(state: &SharedState, page: usize) -> Result<TempoView, String> {
    let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let paths = inner.paths_to_write(page);
    let t = Tempo::of(&inner.profile);
    let each = |cur| {
        let mut p = inner.profile.clone();
        let v = Tempo { cur, ..t }.stored(&p);
        put(&mut p, v);
        let e = effective(&p);
        ([e.settings.feed_rate, e.settings.jog_speed], seconds(&paths, &e, Tempo { cur, ..t }.ratio()).round() as i64)
    };
    let v = [each(0), each(1), each(2)];
    let kind = inner.profile.machine.kind.unwrap_or(MachineType::Grbl);
    use bh_config::model::{GrblType, MarlinType};
    let pen = match kind {
        MachineType::Grbl => inner.profile.grbl.kind == Some(GrblType::Stepper),
        MachineType::Marlin => matches!(inner.profile.marlin.kind, Some(MarlinType::Stepper | MarlinType::EStepper)),
        _ => false,
    };
    let grbl = kind == MachineType::Grbl;
    Ok(TempoView { tempo: t, defaults: Tempo::defaults(&inner.profile), stored: t.stored(&inner.profile), speeds: v.map(|x| x.0), est: v.map(|x| x.1), pen, live: grbl, acc: grbl })
}

fn put(p: &mut MachineProfileConfig, v: Value) {
    p.settings.extra.insert("tempo".into(), v);
}

/// 只换档，两档的数值不动。
pub fn pick(state: &SharedState, cur: usize, page: usize) -> Result<TempoView, String> {
    let t = Tempo::of(&state.inner.lock().map_err(|_| "状态锁异常")?.profile);
    set_tempo(state, Tempo { cur, ..t }, page)
}

/// 换档或改档位数值；正在书写的 Grbl 马上变速，其他机型从下一页起生效。
pub fn set_tempo(state: &SharedState, t: Tempo, page: usize) -> Result<TempoView, String> {
    let t = Tempo { cur: t.cur.min(2), quiet: t.quiet.clamped(), fast: t.fast.clamped() };
    {
        let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
        let v = t.stored(&inner.profile);
        put(&mut inner.profile, v.clone());
        save_extra(&inner, "tempo", v)?;
        state.serial.lock().map_err(|_| "串口锁异常")?.reconfigure(&inner.profile);
    }
    tempo_view(state, page)
}

/// Grbl 1.1 实时倍率：先回到 100%，再按 10%、1% 一步步调到目标（固件限 10%～200%）。
pub fn grbl_override(feed_pct: f32, jog_pct: f32) -> Vec<u8> {
    let f = feed_pct.round().clamp(10.0, 200.0) as i32 - 100;
    let mut v = vec![0x90];
    let step = |v: &mut Vec<u8>, n: i32, up: u8, down: u8| v.extend(std::iter::repeat_n(if n > 0 { up } else { down }, n.unsigned_abs() as usize));
    step(&mut v, f / 10, 0x91, 0x92);
    step(&mut v, f % 10, 0x93, 0x94);
    // 空走只有 100%、50%、25% 三档，只能调慢
    v.push(if jog_pct > 75.0 { 0x95 } else if jog_pct > 37.0 { 0x96 } else { 0x97 });
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::kit;


    fn with(p: &MachineProfileConfig, cur: usize) -> MachineProfileConfig {
        let mut p = p.clone();
        let v = Tempo { cur, ..Tempo::defaults(&p) }.stored(&p);
        put(&mut p, v);
        p
    }

    #[test]
    fn three_tempos_differ_and_normal_is_unchanged() {
        for kind in [MachineType::Grbl, MachineType::Marlin, MachineType::KAt, MachineType::Ebb] {
            let k = kit(&format!("tempo_{kind:?}"), kind);
            k.text(None, &"一二三四五六七八九十".repeat(8), 20.0, 20.0);
            let base = k.gcode(0).unwrap();
            let v = pick(&k.state, 1, 0).unwrap();
            assert_eq!(k.gcode(0).unwrap(), base, "「推荐」档输出不变");
            // 要能感觉得出来：静音至少慢四成，狂速至少快一成（改不了加速度的机器少一些）
            let fast = if v.acc { 0.9 } else { 1.0 };
            assert!(v.est[0] as f64 > v.est[1] as f64 * 1.4 && (v.est[2] as f64) < v.est[1] as f64 * fast, "{kind:?} {:?}", v.est);
            pick(&k.state, 0, 0).unwrap();
            let quiet = k.gcode(0).unwrap();
            assert_ne!(quiet, base);
            assert_eq!(quiet.lines().count(), base.lines().count());
            // 先按推荐档生成、再换到静音，和直接按静音生成的相差不超过取整
            let again = retime(&base, kind, Ratio::default(), v.defaults.quiet);
            for (a, b) in again.lines().zip(quiet.lines()).filter(|(a, b)| a != b) {
                let n = |s: &str| s.split(|c: char| !c.is_ascii_digit() && c != '.' && c != '-').filter_map(|x| x.parse::<f64>().ok()).collect::<Vec<_>>();
                let (x, y) = (n(a), n(b));
                assert_eq!(x.len(), y.len(), "{a} / {b}");
                assert!(x.iter().zip(&y).all(|(p, q)| (p - q).abs() <= 1.01), "{kind:?} {a} / {b}");
            }
        }
    }

    #[test]
    fn comments_lowercase_and_tight_g0_in_external_files() {
        let half = Ratio { feed: 50.0, jog: 25.0, pen: 100.0, wait: 100.0, acc: 100.0 };
        let out = retime("G1 X10 Y10 F1500 ; Fast\nG0X5Y5F4000\ng1 x1 y1 f1000 (F100)", MachineType::Grbl, Ratio::default(), half);
        assert_eq!(out, "G1 X10 Y10 F750 ; Fast\nG0X5Y5F1000\ng1 x1 y1 f500 (F100)\n");
    }

    /// 以前存下来的默认数值换成新默认；自己改过的留着。
    #[test]
    fn old_defaults_are_replaced_and_own_numbers_stay() {
        let k = kit("tempo_old", MachineType::Grbl);
        let mut p = k.state.inner.lock().unwrap().profile.clone();
        (p.settings.feed_rate, p.settings.jog_speed) = (10000, 10000);
        let old = |q: f32| serde_json::json!({"cur": 0, "quiet": {"feed": q, "jog": 50.0, "pen": 50.0, "wait": 150.0}, "fast": {"feed": 180.0, "jog": 160.0, "pen": 150.0, "wait": 50.0}});
        put(&mut p, old(60.0));
        let t = Tempo::of(&p);
        assert_eq!((t.cur, t.quiet.feed, t.quiet.jog, t.fast.acc), (0, 12.0, 15.0, 150.0));
        // 默认的不存：机器速度改了，静音跟着算
        let v = t.stored(&p);
        assert_eq!(v, serde_json::json!({"cur": 0}));
        put(&mut p, v);
        p.settings.feed_rate = 3000;
        assert_eq!(Tempo::of(&p).quiet.feed, 40.0);
        put(&mut p, old(35.0));
        assert_eq!(Tempo::of(&p).quiet, Ratio { feed: 35.0, ..Ratio::OLD[0] });
        // 新版里自己填回 60/50/50/150，也算自己改的
        let own = Tempo { quiet: Ratio::OLD[0], ..Tempo::of(&p) };
        let v = own.stored(&p);
        put(&mut p, v);
        assert_eq!(Tempo::of(&p).quiet, Ratio::OLD[0]);
    }

    /// 一笔里拐弯多，机器加不到最高速度：预计用时要看加速度，不看设置里填的速度。
    #[test]
    fn estimate_counts_acceleration() {
        let line = |pts: &[[f32; 2]]| GcodePath {
            coords: pts.iter().flatten().copied().collect(),
            types: (0..pts.len()).map(|i| if i == 0 { bh_gcode::MOVE } else { bh_gcode::LINE }).collect(),
            ..Default::default()
        };
        let k = kit("tempo_est", MachineType::Grbl);
        let mut p = k.state.inner.lock().unwrap().profile.clone();
        (p.settings.feed_rate, p.settings.jog_speed) = (6000, 6000);
        (p.settings.tool_on_delay, p.settings.tool_off_delay) = (0.0, 0.0);
        let mut time = |paths: &[GcodePath], a: f32, feed: i32| {
            p.settings.extra.insert("motion".into(), serde_json::to_value(Motion { v: [6000.0; 3], a: [a; 3] }).unwrap());
            p.settings.feed_rate = feed;
            seconds(paths, &p, Ratio::default()) - 0.08
        };
        // 直线 100 毫米：100/100 + 100/1000 = 1.1 秒；中间多几个点不影响
        assert!((time(&[line(&[[0.0, 0.0], [100.0, 0.0]])], 1000.0, 6000) - 1.1).abs() < 1e-3);
        assert!((time(&[line(&[[0.0, 0.0], [30.0, 0.0], [31.0, 0.0], [100.0, 0.0]])], 1000.0, 6000) - 1.1).abs() < 1e-3);
        // 掉头要停：两段各自从零起停
        assert!((time(&[line(&[[0.0, 0.0], [100.0, 0.0], [0.0, 0.0]])], 1000.0, 6000) - 2.2).abs() < 1e-3);
        let zig: Vec<[f32; 2]> = (0..200).map(|i| [i as f32 * 0.5, (i % 2) as f32 * 0.5]).collect();
        let zig = [line(&zig)];
        let (slow, fast, soft) = (time(&zig, 1000.0, 6000), time(&zig, 1000.0, 12000), time(&zig, 250.0, 6000));
        assert_eq!(slow, fast, "锯齿线加不到最高速度");
        assert!((soft / slow - 2.0).abs() < 0.05, "{soft} {slow}");
    }

    #[test]
    fn live_override_bytes() {
        assert_eq!(grbl_override(100.0, 100.0), [0x90, 0x95]);
        assert_eq!(grbl_override(123.0, 50.0), [0x90, 0x91, 0x91, 0x93, 0x93, 0x93, 0x96]);
        assert_eq!(grbl_override(5.0, 20.0).len(), 11);
        let p = kit("tempo_p", MachineType::Grbl);
        let p = p.state.inner.lock().unwrap().profile.clone();
        assert_eq!(effective(&with(&p, 1)).settings.feed_rate, p.settings.feed_rate);
        assert_eq!(effective(&with(&p, 2)).settings.feed_rate, p.settings.feed_rate * 9 / 5);
    }

    /// 书写中换档：一行不丢、坐标不变，写完倍率还原；队列里早先排好的页按新档写。
    #[test]
    fn switching_while_writing_keeps_every_line() {
        let k = kit("tempo_live", MachineType::Grbl);
        k.text(None, &"一二三四五六七八九十".repeat(8), 20.0, 20.0);
        let port = crate::testkit::RecPort::new(MachineType::Grbl);
        port.plug(&k.state);
        let full = k.gcode(0).unwrap();
        crate::stream_start(&k.state, 0).unwrap();
        for i in 0.. {
            if i == 2 {
                set_tempo(&k.state, Tempo { cur: 2, ..Default::default() }, 0).unwrap();
            }
            let mut m = k.state.serial.lock().unwrap();
            m.tick();
            if !m.snapshot_is_streaming() {
                break;
            }
            assert!(i < 5000, "没写完");
        }
        let got = port.0.lock().unwrap();
        let want: Vec<&str> = full.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        let got_page = &got.lines[got.lines.len() - want.len()..];
        // 坐标一个不差，后半页速度变了
        let at = |s: &str| s.split('F').next().unwrap().to_string();
        assert!(got_page.iter().zip(&want).all(|(a, b)| at(a) == at(b) || a.starts_with("G4") && b.starts_with("G4")));
        assert_eq!(got_page[2], want[2]);
        let f = |s: &str| s.rsplit_once('F').unwrap().1.parse::<f32>().unwrap();
        let (a, b) = got_page.iter().zip(&want).rfind(|(a, _)| a.starts_with("G1 X")).unwrap();
        assert_eq!(f(a), (f(b) * 1.8).round());
        let feed: Vec<u8> = got.bytes.iter().copied().filter(|b| *b != b'?').collect();
        assert_eq!(feed, [0x90, 0x95], "速度写在指令里，倍率保持 100%");
    }
}
