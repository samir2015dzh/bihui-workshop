//! 各固件方言的串口指令拼装规则。
//!
//! 原实现里拼指令用的是 `a(Object...)`：Grbl/Marlin 版本是直接 `StringBuffer.append` 串起来，
//! EBB 版本是用 `,` 连接。数字是 `float` 的地方一律经过 [`g_float`]（`5.0` 而不是 `5`），
//! 是 `int` 的地方直接十进制。

use crate::javafmt::{g_float, java_parse_float, java_parse_int, java_round, java_split};
use crate::settings::{AppSettings, EbbSettings, GrblPenType, GrblSettings, MarlinPenType, MarlinSettings};

/// Grbl。
pub mod grbl {
    use super::*;

    /// 软复位（实时字节 Ctrl-X），`j()`；连接时也先发它。
    pub const RESET_BYTE: u8 = 0x18;
    /// 状态查询（实时字节 `?`），状态轮询线程 每 500ms 发一次。
    pub const STATUS_BYTE: u8 = b'?';
    /// 读全部设置，`q()`。
    pub const READ_SETTINGS: &str = "$$";
    /// 休眠，`e()`。
    pub const SLEEP: &str = "$SLP";
    /// 回机械原点（归零循环），`h()`。
    pub const HOMING_CYCLE: &str = "$H";
    /// 解除报警锁定，`i()`。
    pub const UNLOCK: &str = "$X";
    /// 字符计数流控的窗口大小，`d()`。
    pub const WINDOW: i32 = 100;

    /// 抬/落笔，`b(boolean)`：
    /// - 舵机 / 激光：抬 `M5`，落 `M3S{laserS}`；
    /// - 步进：`G1G90 Z{zOff|zOn}F{zSpeed}`（Z 是 float）；
    /// - 舵机2：`M3S{penUpPos|penDownPos}`。
    pub fn pen(s: &GrblSettings, up: bool) -> String {
        match s.pen_type {
            GrblPenType::Servo | GrblPenType::Laser => {
                if up {
                    "M5".to_string()
                } else {
                    format!("M3S{}", s.laser_s)
                }
            }
            GrblPenType::Stepper => {
                let z = if up { s.z_off } else { s.z_on };
                format!("G1G90 Z{}F{}", g_float(z), s.z_speed)
            }
            GrblPenType::ServoBachin => {
                format!("M3S{}", if up { s.pen_up_pos } else { s.pen_down_pos })
            }
        }
    }

    /// 回原点，`b()`。
    pub fn home() -> String {
        "G90G0 X0Y0".to_string()
    }

    /// 设当前位置为工件原点，`c()`：`G10 P0 L20 X{offsetX}Y{offsetY}Z0`。
    pub fn set_zero(app: &AppSettings) -> String {
        format!(
            "G10 P0 L20 X{}Y{}Z0",
            g_float(app.offset_x),
            g_float(app.offset_y)
        )
    }

    /// `Float.parseFloat(version) >= 1.1`（float 提升成 double 再比，1.1f 比 1.1 略大，所以 "1.1" 算）。
    /// 版本串解析不了时返回 `None`。
    pub fn version_at_least_1_1(version: &str) -> Option<bool> {
        java_parse_float(version).map(|v| v as f64 >= 1.1)
    }

    /// 点动，`a(float,float,float,float)`：
    /// - 版本 ≥ 1.1：`$J=G21G91X{x}Y{y}Z{z}F{f}`；
    /// - 否则：`G21G91X{x}Y{y}Z{z}F{f}`。
    pub fn jog(jog_mode: bool, x: f32, y: f32, z: f32, f: f32) -> String {
        format!(
            "{}G21G91X{}Y{}Z{}F{}",
            if jog_mode { "$J=" } else { "" },
            g_float(x),
            g_float(y),
            g_float(z),
            g_float(f)
        )
    }

    /// `error:N` 的提示文字：查 zh_CN 资源表，查不到是 `<errorN>`。
    pub fn error_message(code: i32) -> String {
        crate::grbl_errors::GRBL_ERRORS
            .iter()
            .find(|(n, _)| *n == code)
            .map(|(_, s)| s.to_string())
            .unwrap_or_else(|| format!("<error{code}>"))
    }

    /// 状态名翻成界面上的中文（`b(String)` 里那串 if），不认识的原样返回。
    pub fn status_display(state: &str) -> String {
        match state {
            "Alarm" => "警报",
            "Idle" => "空闲",
            "Sleep" => "休眠",
            "Run" => "运行中",
            "Home" => "返回机械原点中",
            "Jog" => "点动运行中",
            other => other,
        }
        .to_string()
    }
}

/// Marlin。
pub mod marlin {
    use super::*;

    /// 连接后发的握手指令（固件回 `FIRMWARE_NAME:Marlin ...`）。
    pub const HELLO: &str = "M115";
    /// 绝对坐标。
    pub const ABSOLUTE: &str = "G90";
    /// 相对坐标（点动前发）。
    pub const RELATIVE: &str = "G91";
    /// 关电机，`e()`。
    pub const SLEEP: &str = "M18";
    /// 回原点（只回 Z），`h()`。
    pub const HOMING: &str = "G28 Z";
    /// 从 EEPROM 载入并回显参数（「Marlin设置」打开时、「读取设置」）。
    pub const LOAD_EEPROM: &str = "M501";
    /// 存进 EEPROM。
    pub const SAVE_EEPROM: &str = "M500";
    /// 恢复固件出厂值（还没存）。
    pub const FACTORY_RESET: &str = "M502";
    /// 窗口大小，`d()`。
    pub const WINDOW: i32 = 96;

    /// 抬/落笔，`b(boolean)`：
    /// - 舵机：`M280P0S{penUpPos|penDownPos}`；
    /// - 步进：`G1G90 Z{penUpMM|penDownMM}F{zSpeed}`；
    /// - E 轴步进：`G1G90 E{...}F{zSpeed}`；
    /// - 风扇：抬 `M107`，落 `M106 S{fanSpeed}`。
    pub fn pen(s: &MarlinSettings, up: bool) -> String {
        let mm = if up { s.pen_up_mm } else { s.pen_down_mm };
        match s.pen_type {
            MarlinPenType::Servo => {
                format!("M280P0S{}", if up { s.pen_up_pos } else { s.pen_down_pos })
            }
            MarlinPenType::Stepper => format!("G1G90 Z{}F{}", g_float(mm), s.z_speed),
            MarlinPenType::EStepper => format!("G1G90 E{}F{}", g_float(mm), s.z_speed),
            MarlinPenType::Fan => {
                if up {
                    "M107".to_string()
                } else {
                    format!("M106 S{}", s.fan_speed)
                }
            }
        }
    }

    /// 回原点，`b()`：`G0 X0Y0F{jogSpeed}`（jogSpeed 是 int）。
    pub fn home(app: &AppSettings) -> String {
        format!("G0 X0Y0F{}", app.jog_speed)
    }

    /// 点动第二行，`a(float...)`：`G0 X{x}Y{y}F{f}`（Z 被忽略；前面先发一行 `G91` 不刷新）。
    pub fn jog(x: f32, y: f32, f: f32) -> String {
        format!("G0 X{}Y{}F{}", g_float(x), g_float(y), g_float(f))
    }

    /// 设原点，`c()`：`G92X{offsetX}Y{offsetY}Z0`。
    pub fn set_zero(app: &AppSettings) -> String {
        format!("G92X{}Y{}Z0", g_float(app.offset_x), g_float(app.offset_y))
    }

    /// 带行号和校验和的行，`b(String, int)`：`N{n} {cmd}*{各字符异或}`。
    pub fn with_checksum(cmd: &str, n: i32) -> String {
        let s = format!("N{n} {cmd}");
        // 固件按收到的字节算（UTF-8），不按原实现的 UTF-16 字符：ASCII 两种一样，带中文的行以前永远校验不过、一直重发
        let cs = s.bytes().fold(0u32, |acc, c| acc ^ u32::from(c));
        format!("{s}*{cs}")
    }
}

/// K_AT 自动换纸写字机：（继承 Marlin）。
pub mod kat {
    /// 抬/落笔，`b(boolean)`：抬 `G1G90 E0.2F4000`，落 `G1G90 E6F4000`（字面量字符串）。
    pub fn pen(up: bool) -> String {
        format!("G1G90 E{}F4000", if up { "0.2" } else { "6" })
    }

    /// `q()`：出纸 Y。
    pub fn eject_y() -> String {
        "G0 Y420 F8000".to_string()
    }

    /// `r()`：出纸 X。
    pub fn eject_x() -> String {
        "G0 X290 F3000".to_string()
    }

    /// 开始一张纸前发的指令（固件准备好纸后回 `paper ready`）。
    pub const FEED_PAPER: &str = "M998";

    /// 固件报错时 标准 弹的对话框文字（）。
    pub const ERROR_ALERT: &str = "写字机出现了异常！请检查是否有缺纸，或传感器不正常。检查无误后，重新连接软件。";
}

/// EBB（EiBotBoard / Steamduino DrawCore）。
pub mod ebb {
    use super::*;

    /// 关电机，`e()` 发两行：`EM,0,0`、`S2,0,4`。
    pub fn sleep_lines() -> [String; 2] {
        ["EM,0,0".to_string(), "S2,0,4".to_string()]
    }

    /// 复位，`j()`。
    pub const RESET: &str = "R";
    /// 查版本。
    pub const VERSION: &str = "V";

    /// 抬/落笔，`b(boolean)`：`SP,{1|0},{(int)(toolOnDelay*1000)}`（抬落都用 toolOnDelay）。
    pub fn pen(app: &AppSettings, up: bool) -> String {
        // 固件的延时参数是 0～65535 毫秒，超出或负数整行被拒、笔不动
        let ms = (app.tool_on_delay * 1000.0).clamp(0.0, 65_535.0) as i32;
        format!("SP,{},{ms}", if up { 1 } else { 0 })
    }

    /// 走直线，静态 `a(float,float,float,int,float[],int[])`：`XM,{毫秒},{dx步},{dy步}`。
    ///
    /// - `speed` 是 毫米/分钟，换成 步/秒 后封顶 25000；
    /// - `mode == 0` 时 `dx`/`dy` 是毫米，乘 `mmToSteps`；否则已经是步数；
    /// - `err` 给了就把取整丢掉的零头累计下来，满 1 步补回去；
    /// - `out` 给了就写回实际走的步数；
    /// - 毫秒 = `Math.round(max(|dx|,|dy|) / 速度 * 1000)`，至少 1。
    pub fn xm(
        mm_to_steps: i32,
        dx: f32,
        dy: f32,
        speed: f32,
        mode: i32,
        mut err: Option<&mut [f32; 2]>,
        out: Option<&mut [i32; 2]>,
    ) -> String {
        let steps = mm_to_steps.max(1) as f32;
        let raw_v = speed / 60.0 * steps;
        let v = if raw_v.is_finite() && raw_v > 0.0 {
            raw_v.min(EbbSettings::MAX_SPEED)
        } else {
            EbbSettings::MIN_SPEED
        };
        let dx_clean = if dx.is_finite() { dx } else { 0.0 };
        let dy_clean = if dy.is_finite() { dy } else { 0.0 };
        let (mut fx, mut fy) = (dx_clean, dy_clean);
        if mode == 0 {
            fx = dx_clean * steps;
            fy = dy_clean * steps;
        }
        fx = fx.clamp(-1.0e9, 1.0e9);
        fy = fy.clamp(-1.0e9, 1.0e9);
        let mut ix = fx as i32;
        let mut iy = fy as i32;
        if let Some(e) = err.as_deref_mut() {
            if !e[0].is_finite() {
                e[0] = 0.0;
            }
            if !e[1].is_finite() {
                e[1] = 0.0;
            }
            e[0] += fx - ix as f32;
            e[1] += fy - iy as f32;
            if e[0].abs() >= 1.0 {
                let k = e[0].clamp(-1.0e6, 1.0e6) as i32;
                ix = ix.saturating_add(k);
                e[0] -= k as f32;
            }
            if e[1].abs() >= 1.0 {
                let k = e[1].clamp(-1.0e6, 1.0e6) as i32;
                iy = iy.saturating_add(k);
                e[1] -= k as f32;
            }
        }
        // 固件一段最多 ±16777215 步，超出整行被拒（后面每一段都错位）；
        // 超出的部分记回零头，下一段补上
        const MAX_STEPS: i32 = 16_777_215;
        let (cx, cy) = (ix.clamp(-MAX_STEPS, MAX_STEPS), iy.clamp(-MAX_STEPS, MAX_STEPS));
        if let Some(e) = err {
            e[0] += (ix - cx) as f32;
            e[1] += (iy - cy) as f32;
        }
        let (ix, iy) = (cx, cy);
        if let Some(o) = out {
            o[0] = ix;
            o[1] = iy;
        }
        let longest = ix.unsigned_abs().max(iy.unsigned_abs());
        let ms = java_round(longest as f32 / v * 1000.0) as f32;
        // XM 是混合轴：两个电机分别走 A+B、A−B 步，斜着走时单个电机最多 |A|+|B| 步。
        // 只按较长的一边算时长，斜线会超过固件每秒 25000 步的上限，这一段被固件拒掉、后面整页错位。至少给够这么多毫秒
        let motor = ix.unsigned_abs() as u64 + iy.unsigned_abs() as u64;
        let least = motor.div_ceil(25) as f32;
        let ms = (1.0f32.max(ms).max(least) as i32).min(16_777_215);
        format!("XM,{ms},{ix},{iy}")
    }

    /// 发出一行后的记账，`a(String)` 覆写：`XM,t,dx,dy` 累加位置，`SP,v,...` 记笔的状态。
    /// 返回 `Err(())` 表示 标准 那里 `parseInt` 会抛异常（之后的刷新就不做了）。
    pub(crate) fn track_sent(line: &str, pos: &mut (i32, i32), pen_up: &mut bool) -> Result<(), ()> {
        let parts = java_split(line, ",");
        if parts.len() == 4 && parts[0] == "XM" {
            pos.0 = pos.0.wrapping_add(java_parse_int(parts[2]).ok_or(())?);
            pos.1 = pos.1.wrapping_add(java_parse_int(parts[3]).ok_or(())?);
        }
        if !parts.is_empty() && parts[0] == "SP" {
            let v = parts.get(1).and_then(|s| java_parse_int(s)).ok_or(())?;
            *pen_up = v == 1;
        }
        Ok(())
    }

    /// 这一行要执行多久（毫秒），`c(String)`：`SP,v,ms` 取 ms，`XM,ms,...` 取 ms，其余 0。
    /// 标准 解析失败会抛异常，这里算 0。
    pub fn estimate_ms(line: &str) -> i64 {
        let parts = java_split(line, ",");
        match parts.first().copied() {
            Some("SP") => {
                if parts.len() == 3 {
                    java_parse_int(parts[2]).map_or(0, i64::from)
                } else {
                    0
                }
            }
            Some("XM") => parts.get(1).and_then(|s| java_parse_int(s)).map_or(0, i64::from),
            _ => 0,
        }
    }
}

/// 一行要占用多少窗口字节：串口上实际发的 UTF-8 字节数 + 1（加的是 `\n`）。
/// （原实现用 `String.length()` 数 UTF-16，中文少算一半多，固件接收缓冲会溢出；ASCII 两种一样。）
pub fn window_cost(line: &str) -> i32 {
    i32::try_from(line.len()).unwrap_or(i32::MAX - 1) + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grbl_pen_bytes() {
        let mut s = GrblSettings::default(); // 默认 Stepper，zOn=5，zOff=0，zSpeed=10000
        assert_eq!(grbl::pen(&s, true), "G1G90 Z0.0F10000");
        assert_eq!(grbl::pen(&s, false), "G1G90 Z5.0F10000");
        s.z_on = 2.5;
        s.z_speed = 3000;
        assert_eq!(grbl::pen(&s, false), "G1G90 Z2.5F3000");
        s.pen_type = GrblPenType::Servo;
        assert_eq!(grbl::pen(&s, true), "M5");
        assert_eq!(grbl::pen(&s, false), "M3S1000");
        s.pen_type = GrblPenType::Laser;
        s.laser_s = 255;
        assert_eq!(grbl::pen(&s, false), "M3S255");
        s.pen_type = GrblPenType::ServoBachin;
        s.pen_up_pos = 50;
        s.pen_down_pos = 0;
        assert_eq!(grbl::pen(&s, true), "M3S50");
        assert_eq!(grbl::pen(&s, false), "M3S0");
    }

    #[test]
    fn grbl_misc_bytes() {
        assert_eq!(grbl::home(), "G90G0 X0Y0");
        let mut app = AppSettings::default();
        assert_eq!(grbl::set_zero(&app), "G10 P0 L20 X0.0Y0.0Z0");
        app.offset_x = 12.5;
        app.offset_y = -3.0;
        assert_eq!(grbl::set_zero(&app), "G10 P0 L20 X12.5Y-3.0Z0");
        assert_eq!(grbl::jog(true, 1.0, 0.0, 0.0, 10000.0), "$J=G21G91X1.0Y0.0Z0.0F10000.0");
        assert_eq!(grbl::jog(false, -0.1, 10.0, 0.0, 2500.0), "G21G91X-0.1Y10.0Z0.0F2500.0");
        assert_eq!(grbl::version_at_least_1_1("1.1"), Some(true));
        assert_eq!(grbl::version_at_least_1_1("0.9"), Some(false));
        assert_eq!(grbl::version_at_least_1_1("1.2"), Some(true));
        assert_eq!(grbl::version_at_least_1_1("."), None);
        assert_eq!(grbl::error_message(9), "G-code lock,G-code commands are locked out during alarm or jog state.");
        assert_eq!(grbl::error_message(8), "机器不在空闲状态,Grbl '$' 命令不能被执行除非机器在空闲状态. 确保机器顺利的工作。");
        assert_eq!(grbl::error_message(17), "<error17>");
        assert_eq!(grbl::status_display("Idle"), "空闲");
        assert_eq!(grbl::status_display("Hold:0"), "Hold:0");
    }

    #[test]
    fn marlin_bytes() {
        let mut s = MarlinSettings::default(); // Stepper，down 2，up 0，zSpeed 20000
        assert_eq!(marlin::pen(&s, true), "G1G90 Z0.0F20000");
        assert_eq!(marlin::pen(&s, false), "G1G90 Z2.0F20000");
        s.pen_type = MarlinPenType::EStepper;
        assert_eq!(marlin::pen(&s, false), "G1G90 E2.0F20000");
        s.pen_type = MarlinPenType::Servo;
        assert_eq!(marlin::pen(&s, true), "M280P0S50");
        assert_eq!(marlin::pen(&s, false), "M280P0S0");
        s.pen_type = MarlinPenType::Fan;
        assert_eq!(marlin::pen(&s, true), "M107");
        assert_eq!(marlin::pen(&s, false), "M106 S255");
        let app = AppSettings::default();
        assert_eq!(marlin::home(&app), "G0 X0Y0F10000");
        assert_eq!(marlin::set_zero(&app), "G92X0.0Y0.0Z0");
        assert_eq!(marlin::jog(5.0, -5.0, 10000.0), "G0 X5.0Y-5.0F10000.0");
    }

    #[test]
    fn marlin_checksum_bytes() {
        // "N1 G28" 各字符异或：N^1^ ^G^2^8
        let x = b"N1 G28".iter().fold(0u8, |a, c| a ^ c);
        assert_eq!(marlin::with_checksum("G28", 1), format!("N1 G28*{x}"));
        assert_eq!(marlin::with_checksum("M110 N0", 0), "N0 M110 N0*125");
        assert_eq!(marlin::with_checksum("G1 X10", 2), "N2 G1 X10*83");
    }

    #[test]
    fn kat_bytes() {
        assert_eq!(kat::pen(true), "G1G90 E0.2F4000");
        assert_eq!(kat::pen(false), "G1G90 E6F4000");
        assert_eq!(kat::eject_y(), "G0 Y420 F8000");
        assert_eq!(kat::eject_x(), "G0 X290 F3000");
    }

    #[test]
    fn ebb_bytes() {
        let mut app = AppSettings::default();
        assert_eq!(ebb::pen(&app, true), "SP,1,0");
        app.tool_on_delay = 0.2;
        assert_eq!(ebb::pen(&app, false), "SP,0,200");
        // 10mm × 100 步/mm = 1000 步；速度 10000mm/min → 16666.666 步/s；1000/16666.666*1000 = 60ms
        assert_eq!(ebb::xm(100, 10.0, 0.0, 10000.0, 0, None, None), "XM,60,1000,0");
        // 速度封顶 25000 步/s：60000mm/min → 100000 步/s → 25000；较长一边 1000 步 → 40ms，
        // 但混合轴斜着走一个电机要走 1000+500 步，至少 60ms 才不超过每秒 25000 步
        assert_eq!(ebb::xm(100, 10.0, -5.0, 60000.0, 0, None, None), "XM,60,1000,-500");
        assert_eq!(ebb::xm(100, 10.0, 0.0, 60000.0, 0, None, None), "XM,40,1000,0");
        // mode 1：已经是步数
        // （按较长一边是 18ms；一个电机走 300+200 步，至少 20ms）
        assert_eq!(ebb::xm(100, -300.0, 200.0, 10000.0, 1, None, None), "XM,20,-300,200");
        // 0 步：0/v=0 → round 0 → 至少 1
        assert_eq!(ebb::xm(100, 0.0, 0.0, 10000.0, 1, None, None), "XM,1,0,0");
        // 零头累计：0.005mm ×100 = 0.5 步，两次凑满 1 步
        let mut err = [0f32; 2];
        let mut out = [0i32; 2];
        assert_eq!(ebb::xm(100, 0.005, 0.0, 600.0, 0, Some(&mut err), Some(&mut out)), "XM,1,0,0");
        assert_eq!(out, [0, 0]);
        assert_eq!(ebb::xm(100, 0.005, 0.0, 600.0, 0, Some(&mut err), Some(&mut out)), "XM,1,1,0");
        assert_eq!(out, [1, 0]);
        assert_eq!(ebb::sleep_lines(), ["EM,0,0".to_string(), "S2,0,4".to_string()]);
    }

    #[test]
    fn ebb_estimate_and_track() {
        assert_eq!(ebb::estimate_ms("SP,1,200"), 200);
        assert_eq!(ebb::estimate_ms("SP,1"), 0);
        assert_eq!(ebb::estimate_ms("XM,60,1000,0"), 60);
        assert_eq!(ebb::estimate_ms("XM,abc,1,1"), 0);
        assert_eq!(ebb::estimate_ms("V"), 0);
        assert_eq!(ebb::estimate_ms(""), 0);
        let mut pos = (0, 0);
        let mut up = false;
        ebb::track_sent("XM,60,1000,-20", &mut pos, &mut up).unwrap();
        ebb::track_sent("XM,60,5,5", &mut pos, &mut up).unwrap();
        assert_eq!(pos, (1005, -15));
        ebb::track_sent("SP,1,0", &mut pos, &mut up).unwrap();
        assert!(up);
        ebb::track_sent("SP,0", &mut pos, &mut up).unwrap();
        assert!(!up);
        assert!(ebb::track_sent("SP", &mut pos, &mut up).is_err());
        assert!(ebb::track_sent("XM,1,x,2", &mut pos, &mut up).is_err());
    }

    #[test]
    fn window_cost_counts_newline() {
        assert_eq!(window_cost("G1 X1"), 6);
        assert_eq!(window_cost(""), 1);
    }
}
