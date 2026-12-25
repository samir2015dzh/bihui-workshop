//! 笔锋设置：按机器保存在 `Settings.json` 的 `tip` 里，算法在 [`bh_gcode::tip`]。

use bh_config::model::{GrblType, MachineType, MarlinType};
use bh_config::MachineProfileConfig;
pub use bh_gcode::tip::{shape, At, Seg, Tip};
use serde::{Deserialize, Serialize};

use crate::SharedState;

/// 一段：轻重（比落笔位置深多少毫米，负数更轻）、快慢（%）、长度（%）。
pub type Part = [f32; 3];

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TipSet {
    pub on: bool,
    pub start: Part,
    /// 行笔的长度不用，占剩下的。
    pub mid: Part,
    pub end: Part,
    /// 最多深多少毫米。
    pub deepest: f32,
    /// 「实际位置」按抬笔 Z 算（否则按落笔 Z）。
    pub from_up: bool,
}

/// 五种现成的笔锋。
pub const PRESETS: [(&str, [Part; 3]); 5] = [
    ("均匀书写", [[0.0, 100.0, 15.0], [0.0, 100.0, 0.0], [0.0, 100.0, 15.0]]),
    ("轻入轻收", [[-0.5, 70.0, 18.0], [0.0, 100.0, 0.0], [-0.5, 85.0, 20.0]]),
    ("顿笔收锋", [[0.3, 55.0, 12.0], [0.0, 100.0, 0.0], [-0.7, 95.0, 28.0]]),
    ("先轻后重", [[-0.6, 105.0, 42.0], [-0.1, 95.0, 0.0], [0.3, 65.0, 32.0]]),
    ("先重后轻", [[0.3, 65.0, 32.0], [-0.1, 95.0, 0.0], [-0.6, 110.0, 42.0]]),
];

impl Default for TipSet {
    fn default() -> Self {
        let [start, mid, end] = PRESETS[1].1;
        TipSet { on: false, start, mid, end, deepest: 0.5, from_up: false }
    }
}

impl TipSet {
    pub fn read(p: &MachineProfileConfig) -> Self {
        p.settings.extra.get("tip").and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default()
    }

    pub fn tip(&self) -> Tip {
        let s = |p: Part| Seg { dz: p[0], speed: p[1], len: p[2] };
        Tip { start: s(self.start), mid: s(self.mid), end: s(self.end), deepest: self.deepest.clamp(0.0, 3.0) }
    }
}

/// 落笔、抬笔位置；笔不靠步进升降的返回为什么不能用。
pub fn lift(p: &MachineProfileConfig) -> Result<(f32, f32), &'static str> {
    const SERVO: &str = "舵机只会抬和落，写的时候不能连续调深浅，所以不能做笔锋。";
    let v = match p.machine.kind.unwrap_or(MachineType::Grbl) {
        MachineType::Grbl => match p.grbl.kind.unwrap_or(GrblType::Servo) {
            GrblType::Stepper => (p.grbl.z_on, p.grbl.z_off),
            GrblType::Laser => return Err("激光没有笔尖，不能做笔锋。"),
            _ => return Err(SERVO),
        },
        MachineType::Marlin => match p.marlin.kind.unwrap_or(MarlinType::Servo) {
            MarlinType::Stepper | MarlinType::EStepper => (p.marlin.pen_down_mm, p.marlin.pen_up_mm),
            MarlinType::Fan => return Err("靠风扇口控制的笔只有开和关，不能做笔锋。"),
            MarlinType::Servo => return Err(SERVO),
        },
        MachineType::KAt => return Err("自动换纸机的抬落笔由固件自己管，不能做笔锋。"),
        MachineType::Ebb => return Err("EBB 主板的抬落笔只有两个位置，不能做笔锋。"),
    };
    if v.0 == v.1 {
        return Err("机器设置里的落笔位置和抬笔位置一样，先改成不同的值。");
    }
    Ok(v)
}

/// 出指令时用的笔锋；没开或机器不支持就是 `None`。
pub fn of(p: &MachineProfileConfig) -> Option<Tip> {
    let t = TipSet::read(p);
    (t.on && lift(p).is_ok()).then(|| t.tip())
}

/// 设置窗口里的示范字：每一笔的线，字高约 10 毫米。
pub fn sample(state: &SharedState, fonts: Vec<String>, ch: char) -> Result<Vec<Vec<(f32, f32)>>, String> {
    let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
    let Some(eng) = doc.engine.as_mut() else { return Ok(Vec::new()) };
    let mut names = eng.fonts.resolve_missing(&fonts);
    names.extend(eng.fonts.file_names());
    for n in names {
        let Some(id) = eng.fonts.load(&n) else { continue };
        let f = eng.fonts.font(id);
        let k = 10.0 / f.size.max(1) as f32;
        if let Some(p) = f.glyph_path(ch as u16) {
            let v: Vec<Vec<(f32, f32)>> = crate::paths_to_polylines(&[p]).into_iter().map(|l| l.into_iter().map(|[x, y]| (x * k, y * k)).collect()).collect();
            if !v.is_empty() {
                return Ok(v);
            }
        }
    }
    Ok(Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::kit;

    fn zs(g: &str) -> Vec<f32> {
        g.lines().filter_map(|l| l.split('Z').nth(1)?.split('F').next()?.parse().ok()).collect()
    }

    #[test]
    fn off_is_unchanged_and_on_stays_in_range() {
        let k = kit("tip", MachineType::Grbl);
        k.text(None, "一二三。四五", 20.0, 20.0);
        k.line(vec![[0.0, 0.0], [30.0, 0.0], [30.0, 20.0]], 60.0, 150.0);
        let set = |t: TipSet| {
            let mut i = k.state.inner.lock().unwrap();
            i.profile.grbl.kind = Some(GrblType::Stepper);
            (i.profile.grbl.z_on, i.profile.grbl.z_off) = (5.0, 0.0);
            i.profile.settings.extra.insert("tip".into(), serde_json::to_value(t).unwrap());
        };
        set(TipSet::default());
        let base = k.gcode(0).unwrap();
        for (name, [start, mid, end]) in PRESETS {
            set(TipSet { on: true, start, mid, end, ..Default::default() });
            let g = k.gcode(0).unwrap();
            assert!(zs(&g).iter().all(|z| *z == 0.0 || (4.2..=5.5).contains(z)), "{name} {:?}", zs(&g));
            // 图形和标点原样
            let keep: Vec<&str> = base.lines().filter(|l| l.starts_with("G1 X")).collect();
            let same = g.lines().filter(|l| l.starts_with("G1 X") && !l.contains('Z')).collect::<Vec<_>>();
            assert!(same.len() >= 4 && same.iter().all(|l| keep.contains(l)), "{name}");
            assert_eq!(g.matches("G0 X").count(), base.matches("G0 X").count());
            // 路线没跑偏：原来的点都在新线旁边
            let at = |g: &str| g.lines().filter(|l| l.starts_with("G1 X")).map(|l| l[4..].split(['Y', 'Z', 'F']).take(2).map(|v| v.parse::<f32>().unwrap()).collect::<Vec<_>>()).collect::<Vec<_>>();
            let all = at(&g);
            assert!(at(&base).iter().all(|p| all.iter().any(|q| (p[0] - q[0]).hypot(p[1] - q[1]) < 0.35)), "{name}");
            // 画面上的进度跟随、断点续写都认得这些行
            let tc = crate::porting_ext::StreamTraceContext::default();
            let p = k.state.inner.lock().unwrap().profile.clone();
            let ink = |g: &str| crate::porting_ext::build_stream_trace_segs_with_ctx(g, &p, &tc).iter().filter(|s| !s.is_travel).map(|s| (s.x1 - s.x0).hypot(s.y1 - s.y0)).sum::<f32>();
            assert!((ink(&g) - ink(&base)).abs() < 0.2, "{name} {} {}", ink(&g), ink(&base));
            let n = |g: &str| crate::resume::strokes(g, MachineType::Grbl).unwrap().len();
            assert_eq!(n(&g), n(&base));
        }
        set(TipSet::default());
        assert_eq!(k.gcode(0).unwrap(), base, "关掉以后逐字节不变");
        assert!(lift(&kit("tip_ebb", MachineType::Ebb).state.inner.lock().unwrap().profile).is_err());
    }
}
