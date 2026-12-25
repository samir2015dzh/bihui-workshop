//! 机器协议要用到的设置： 的一小部分，以及三种固件设置
//! （`grbl/GrblSettings`、`marlin/MarlinSettings`（K_AT 的 `KATSettings` 就是它）、`ebb/EbbSettings`）。
//!
//! 默认值取 `app/default.properties` 解析后的结果（`DefaultConfig.getXxx(key, 兜底)`，
//! 文件里有就用文件的，没有才用代码里的兜底值），每个字段的注释里写了 key 和兜底值。
//! 读写 `Grbl.json` / `Marlin.json` / `EBB.json`（`apply()`）属于用户目录，这里不做。

use std::collections::HashMap;

use crate::javafmt::java_float;

/// 里机器协议用到的字段。
#[derive(Debug, Clone, PartialEq)]
pub struct AppSettings {
    /// `feedRate`：`feed_rate`（兜底 1500），properties 里是 10000。
    pub feed_rate: i32,
    /// `jogSpeed`：`jog_speed`（兜底 2500），properties 里是 10000。
    pub jog_speed: i32,
    /// `toolOnDelay`（秒）：`tool_on_delay`（兜底 0.2），properties 里是 0。
    pub tool_on_delay: f32,
    /// `toolOffDelay`（秒）：`tool_off_delay`（兜底 0.2），properties 里是 0。
    pub tool_off_delay: f32,
    /// `offsetX`：`offset_x`（兜底 0）。
    pub offset_x: f32,
    /// `offsetY`：`offset_y`（兜底 0）。
    pub offset_y: f32,
    /// `singleStep`：`single_step_command`（兜底 false）。
    pub single_step: bool,
    /// `updateStatus`：Grbl 连上后是否每 500ms 发 `?` 查状态；字段没有默认配置，标准 初值 false。
    pub update_status: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            feed_rate: 10000,
            jog_speed: 10000,
            tool_on_delay: 0.0,
            tool_off_delay: 0.0,
            offset_x: 0.0,
            offset_y: 0.0,
            single_step: false,
            update_status: false,
        }
    }
}

/// 顺序保持格式兼容。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrblPenType {
    /// 舵机笔控写字机
    Servo,
    /// 步进笔控写字机
    Stepper,
    /// 激光雕刻机
    Laser,
    /// 舵机笔控写字机2（读到 `$83` 时自动切换成这个）
    ServoBachin,
}

impl GrblPenType {
    pub fn from_java_name(s: &str) -> Option<Self> {
        Some(match s {
            "Servo" => Self::Servo,
            "Stepper" => Self::Stepper,
            "Laser" => Self::Laser,
            "Servo_bachin" => Self::ServoBachin,
            _ => return None,
        })
    }

    pub fn java_name(self) -> &'static str {
        match self {
            Self::Servo => "Servo",
            Self::Stepper => "Stepper",
            Self::Laser => "Laser",
            Self::ServoBachin => "Servo_bachin",
        }
    }

    /// （界面上显示的名字）。
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Servo => "舵机笔控写字机",
            Self::Stepper => "步进笔控写字机",
            Self::Laser => "激光雕刻机",
            Self::ServoBachin => "舵机笔控写字机2",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GrblSettings {
    /// `type`：`grbl_type`（兜底 Servo），properties 里是 Stepper。
    pub pen_type: GrblPenType,
    /// `ecoServo`：`$6` 读到 0 时为真。
    pub eco_servo: bool,
    /// `zOn`：`zOn`（兜底 2.0），properties 里是 5。
    pub z_on: f32,
    /// `zOff`：`zOff`（兜底 0.0）。
    pub z_off: f32,
    /// `laserS`：`laser_power`（兜底 1000）。
    pub laser_s: i32,
    /// `zSpeed`：`zSpeed`（兜底 3000），properties 里是 10000。
    pub z_speed: i32,
    /// `penUpPos`：没有 Grbl.json 时 `reset()` 设成 50。
    pub pen_up_pos: i32,
    /// `penDownPos`：`reset()` 设成 0。
    pub pen_down_pos: i32,
    /// `kv`：`$$` 读到的全部设置，`$N` → 值。
    pub kv: HashMap<i32, f32>,
}

impl Default for GrblSettings {
    fn default() -> Self {
        Self {
            pen_type: GrblPenType::Stepper,
            eco_servo: false,
            z_on: 5.0,
            z_off: 0.0,
            laser_s: 1000,
            z_speed: 10000,
            pen_up_pos: 50,
            pen_down_pos: 0,
            kv: HashMap::new(),
        }
    }
}

impl GrblSettings {
    /// `readFromMachine(int, float)`：`$$` 的一行 `$N=V`。
    ///
    /// - `$6`：`ecoServo = (V == 0)`；
    /// - `$30`/`$84`：`penUpPos = (int)V`；`$31`/`$83`：`penDownPos = (int)V`；
    /// - 全部记进 `kv`；读到 `$83` 时笔控类型改成 `Servo_bachin`。
    pub fn read_from_machine(&mut self, id: i32, value: f32) {
        match id {
            6 => self.eco_servo = value == 0.0,
            30 | 84 => self.pen_up_pos = value as i32,
            31 | 83 => self.pen_down_pos = value as i32,
            _ => {}
        }
        self.kv.insert(id, value);
        if id == 83 {
            self.pen_type = GrblPenType::ServoBachin;
        }
    }

    /// 固件回读到 `$83` 时自动锁定为 `ServoBachin`。
    pub fn has_bachin_lock(&self) -> bool {
        self.kv.contains_key(&83)
    }

    /// `applyToMachine()` 要发的三行：`$30=抬笔`、`$31=落笔`、`$6=0/1`（激光模式与 Bachin `$83/$84` 定制固件不下发 `$30/$31/$6`，防止篡改激光最大功率或打错寄存器）。
    /// （是否真的发由 [`crate::Machine::apply_firmware_settings`] 判断：已连接且版本 ≥ 1.1。）
    pub fn apply_lines(&self) -> Vec<String> {
        if matches!(self.pen_type, GrblPenType::Laser | GrblPenType::ServoBachin) {
            return Vec::new();
        }
        vec![
            format!("$30={}", self.pen_up_pos),
            format!("$31={}", self.pen_down_pos),
            format!("$6={}", if self.eco_servo { 0 } else { 1 }),
        ]
    }

    /// `reset()` 的字段部分（`applyToMachine()` 另行调用）。
    pub fn reset(&mut self) {
        self.pen_up_pos = 50;
        self.pen_down_pos = 0;
        self.pen_type = GrblPenType::Stepper;
        self.eco_servo = false;
    }

    /// 将 Grbl `$N` 参数导出为按编号排序的 `(key, value)` 列表。
    pub fn to_properties(&self) -> Vec<(String, String)> {
        let mut keys: Vec<i32> = self.kv.keys().copied().collect();
        keys.sort_unstable();
        keys.into_iter()
            .map(|k| (k.to_string(), java_float(self.kv[&k])))
            .collect()
    }
}

/// 顺序保持格式兼容。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarlinPenType {
    Servo,
    Stepper,
    EStepper,
    Fan,
}

impl MarlinPenType {
    pub fn from_java_name(s: &str) -> Option<Self> {
        Some(match s {
            "Servo" => Self::Servo,
            "Stepper" => Self::Stepper,
            "EStepper" => Self::EStepper,
            "Fan" => Self::Fan,
            _ => return None,
        })
    }
}

/// （K_AT 用的 `KATSettings` 是它的空子类）。
#[derive(Debug, Clone, PartialEq)]
pub struct MarlinSettings {
    pub steps_per_unit: [f32; 4],
    pub velocity: [f32; 4],
    pub acc: [f32; 4],
    /// `penDownMM`：`marlin_pen_down_mm`（兜底 2.0）。
    pub pen_down_mm: f32,
    /// `penUpMM`：`marlin_pen_up_mm`（兜底 0.0）。
    pub pen_up_mm: f32,
    /// `type`：`marlin_type`（兜底 Servo），properties 里是 Stepper。
    pub pen_type: MarlinPenType,
    /// `zSpeed`：`marlin_z_speed`（兜底 3000），properties 里是 20000。
    pub z_speed: i32,
    /// `fanSpeed`：`fan_speed`（兜底 255）。
    pub fan_speed: i32,
    /// `penUpPos`：`marlin_pen_up`（兜底 50）。
    pub pen_up_pos: i32,
    /// `penDownPos`：`marlin_pen_down`（兜底 0）。
    pub pen_down_pos: i32,
}

impl Default for MarlinSettings {
    fn default() -> Self {
        Self {
            steps_per_unit: [0.0; 4],
            velocity: [0.0; 4],
            acc: [0.0; 4],
            pen_down_mm: 2.0,
            pen_up_mm: 0.0,
            pen_type: MarlinPenType::Stepper,
            z_speed: 20000,
            fan_speed: 255,
            pen_up_pos: 50,
            pen_down_pos: 0,
        }
    }
}

fn marlin_settings_re() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(
            r"M([0-9]+) X([0-9]*\.?[0-9]+) Y([0-9]*\.?[0-9]+) Z([0-9]*\.?[0-9]+)(?: E([0-9]*\.?[0-9]+))?",
        )
        .expect("正则")
    })
}

impl MarlinSettings {
    /// `parseSettings(String)`：`echo:` 后面的内容，如 `  M92 X80.00 Y80.00 Z400.00 E93.00`。
    ///
    /// 匹配上（且五个数都在）时按 `M92`（每毫米步数）/`M201`（加速度）/`M203`（最大速度）
    /// 写字段，返回 `true`。
    ///
    /// 和 标准差异：`E` 那组写成了 `(...)*`，没有 `E` 时 标准 `group(5)` 是 null，
    /// `Float.parseFloat(null)` 抛异常把收行线程打死；这里改成不更新、返回 `false`。
    pub fn parse_settings(&mut self, s: &str) -> bool {
        let s = s.trim();
        let Some(c) = marlin_settings_re().captures(s) else {
            return false;
        };
        let Some(m) = crate::javafmt::java_parse_int(&c[1]) else {
            return false;
        };
        let old = match m {
            92 => self.steps_per_unit,
            201 => self.acc,
            203 => self.velocity,
            _ => [0.0; 4],
        };
        let mut v = [0f32; 4];
        for (i, slot) in v.iter_mut().enumerate() {
            match c.get(i + 2).and_then(|g| g.as_str().parse::<f32>().ok()) {
                Some(x) => *slot = x,
                // 没有挤出机的固件不报 E：E 照原样（以前整行作废，三组一直是 0，保存时把没改的轴也按 0 写进 EEPROM）
                None if i == 3 => *slot = old[3],
                None => return false,
            }
        }
        match m {
            92 => self.steps_per_unit = v,
            201 => self.acc = v,
            203 => self.velocity = v,
            _ => {}
        }
        true
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct EbbSettings {
    /// `mmToSteps`：`mm_to_steps`（兜底 100）。
    pub mm_to_steps: i32,
    /// `penUpSpeed`：`servo_speed`（兜底 750）。
    pub pen_up_speed: i32,
    /// `penDownSpeed`：`servo_speed`（兜底 750）。
    pub pen_down_speed: i32,
    /// `penUpPos`：`reset()` 里取 `pen_up_pos`（兜底 12000）。
    pub pen_up_pos: i32,
    /// `penDownPos`：`reset()` 里取 `pen_down_pos`（兜底 18000）。
    pub pen_down_pos: i32,
}

impl EbbSettings {
    /// `MIN_SPEED`
    pub const MIN_SPEED: f32 = 1.31;
    /// `MAX_SPEED`：步/秒上限，`XM` 拼速度时用。
    pub const MAX_SPEED: f32 = 25000.0;
    /// `MAX_PEN_VALUE`：`max_pen_value`（兜底 32767），properties 里是 30000。
    pub const MAX_PEN_VALUE: i32 = 30000;
    /// `MAX_PEN_SPEED`：`max_pen_speed`（兜底 3000），properties 里是 32767。
    pub const MAX_PEN_SPEED: i32 = 32767;

    /// `applyToMachine()` 要发的五行：`SC,4,抬笔`、`SC,5,落笔`、`SC,11,抬笔速度`、`SC,12,落笔速度`、`V`。
    pub fn apply_lines(&self) -> Vec<String> {
        vec![
            format!("SC,4,{}", self.pen_up_pos),
            format!("SC,5,{}", self.pen_down_pos),
            format!("SC,11,{}", self.pen_up_speed),
            format!("SC,12,{}", self.pen_down_speed),
            "V".to_string(),
        ]
    }
}

impl Default for EbbSettings {
    fn default() -> Self {
        Self {
            mm_to_steps: 100,
            pen_up_speed: 750,
            pen_down_speed: 750,
            pen_up_pos: 12000,
            pen_down_pos: 18000,
        }
    }
}

/// 当前机器的固件设置（返回的 `FirmwareSettings`）。
#[derive(Debug, Clone, PartialEq)]
pub enum FirmwareSettings {
    Grbl(GrblSettings),
    /// Marlin 和 K_AT 都用这个。
    Marlin(MarlinSettings),
    Ebb(EbbSettings),
}

impl FirmwareSettings {
    pub fn pen_up_pos(&self) -> i32 {
        match self {
            Self::Grbl(s) => s.pen_up_pos,
            Self::Marlin(s) => s.pen_up_pos,
            Self::Ebb(s) => s.pen_up_pos,
        }
    }

    pub fn pen_down_pos(&self) -> i32 {
        match self {
            Self::Grbl(s) => s.pen_down_pos,
            Self::Marlin(s) => s.pen_down_pos,
            Self::Ebb(s) => s.pen_down_pos,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grbl_read_from_machine() {
        let mut s = GrblSettings::default();
        s.read_from_machine(6, 0.0);
        assert!(s.eco_servo);
        s.read_from_machine(6, 1.0);
        assert!(!s.eco_servo);
        s.read_from_machine(30, 87.9);
        assert_eq!(s.pen_up_pos, 87);
        s.read_from_machine(31, -3.7);
        assert_eq!(s.pen_down_pos, -3);
        assert_eq!(s.pen_type, GrblPenType::Stepper);
        s.read_from_machine(84, 120.0);
        assert_eq!(s.pen_up_pos, 120);
        s.read_from_machine(83, 40.0);
        assert_eq!(s.pen_down_pos, 40);
        assert_eq!(s.pen_type, GrblPenType::ServoBachin);
        s.read_from_machine(110, 8000.0);
        assert_eq!(s.kv.len(), 6);
        let props = s.to_properties();
        let want = [
            ("6", "1.0"),
            ("30", "87.9"),
            ("31", "-3.7"),
            ("83", "40.0"),
            ("84", "120.0"),
            ("110", "8000.0"),
        ];
        assert_eq!(props.len(), want.len());
        for ((k, v), (wk, wv)) in props.iter().zip(want) {
            assert_eq!((k.as_str(), v.as_str()), (wk, wv));
        }
    }

    #[test]
    fn grbl_apply_lines_exact() {
        let mut s = GrblSettings::default();
        assert_eq!(s.apply_lines(), vec!["$30=50", "$31=0", "$6=1"]);
        s.eco_servo = true;
        s.pen_up_pos = 90;
        s.pen_down_pos = 10;
        assert_eq!(s.apply_lines(), vec!["$30=90", "$31=10", "$6=0"]);
    }

    #[test]
    fn marlin_parse_settings() {
        let mut s = MarlinSettings::default();
        assert!(s.parse_settings("  M92 X80.00 Y80.00 Z400.00 E93.00"));
        assert_eq!(s.steps_per_unit, [80.0, 80.0, 400.0, 93.0]);
        assert!(s.parse_settings("M203 X500.00 Y500.00 Z5.00 E25.00"));
        assert_eq!(s.velocity, [500.0, 500.0, 5.0, 25.0]);
        assert!(s.parse_settings("M201 X3000 Y3000 Z100 E10000"));
        assert_eq!(s.acc, [3000.0, 3000.0, 100.0, 10000.0]);
        // 其他 M 号：匹配上但不改字段
        assert!(s.parse_settings("M204 X1 Y2 Z3 E4"));
        // 没有 E（没有挤出机）：X/Y/Z 照读，E 保持原样
        assert!(s.parse_settings("M92 X1 Y2 Z3"));
        assert_eq!(s.steps_per_unit, [1.0, 2.0, 3.0, 93.0]);
        // 负数匹配不上
        assert!(!s.parse_settings("M206 X-1 Y0 Z0 E0"));
    }

    #[test]
    fn ebb_apply_lines_exact() {
        let s = EbbSettings::default();
        assert_eq!(
            s.apply_lines(),
            vec!["SC,4,12000", "SC,5,18000", "SC,11,750", "SC,12,750", "V"]
        );
    }
}
