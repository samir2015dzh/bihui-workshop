//! 串口与写字机运行期管理器：默认绝不自动连接任何物理串口（严格保护 COM3 等在用硬件），
//! 同时内置零硬件风险的 `MOCK` 模拟写字机传输通道，供界面完整演练连接、点动、抬落笔与 G-code 流式发送进度。

use std::collections::VecDeque;
use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

use bh_config::model::{GrblType, MachineType, MarlinType};
use bh_config::MachineProfileConfig;
use bh_serial::grbl_setting_info::grbl_setting_info;
use bh_serial::sd::{self, SdTree};
use bh_serial::{
    AppSettings, Dialect as SerialDialect, EbbSettings, Event, FirmwareSettings, GrblPenType,
    GrblSettings, Machine, MarlinPenType, MarlinSettings, SerialTransport, StreamEvent, Transport,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::porting_ext::StreamTraceContext;

pub const MOCK_PORT_LABEL: &str = "MOCK (无串口模拟演练)";

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// 内存模拟固件：收到复位 `0x18` 或 `M115` 回版本号，收到常规指令按固定节拍回 `ok`，收到 `?` 回 `<Idle|MPos:0.000,0.000,0.000>`。
struct SimTransport {
    open: bool,
    dialect: SerialDialect,
    rx_buf: VecDeque<u8>,
    pending_oks: VecDeque<i64>,
    line_acc: Vec<u8>,
    /// Marlin 模拟 SD 卡：文件路径与字节数。
    sd_files: Vec<(String, u64)>,
    /// `M28` 打开的写入文件（名字、已写字节数）。
    sd_writing: Option<(String, u64)>,
    /// Grbl 模拟 EEPROM：`$N` → 值的原文。
    grbl_kv: Vec<(i32, String)>,
    /// Marlin 模拟 EEPROM：每毫米步数、最大速度、加速度（XYZE）。
    marlin_params: [[f32; 4]; 3],
}

const SIM_GRBL_DEFAULTS: &[(i32, &str)] = &[
    (0, "10"), (1, "25"), (2, "0"), (3, "0"), (4, "0"), (5, "0"), (6, "0"), (10, "1"), (11, "0.010"),
    (12, "0.002"), (13, "0"), (20, "0"), (21, "0"), (22, "0"), (23, "0"), (24, "25.000"), (25, "500.000"),
    (26, "250"), (27, "1.000"), (30, "1000"), (31, "0"), (32, "0"), (100, "80.000"), (101, "80.000"),
    (102, "250.000"), (110, "5000.000"), (111, "5000.000"), (112, "500.000"), (120, "500.000"),
    (121, "500.000"), (122, "10.000"), (130, "300.000"), (131, "300.000"), (132, "50.000"),
];
const SIM_MARLIN_DEFAULTS: [[f32; 4]; 3] = [[80.0, 80.0, 400.0, 93.0], [500.0, 500.0, 5.0, 25.0], [3000.0, 3000.0, 100.0, 10000.0]];

impl SimTransport {
    fn new(dialect: SerialDialect) -> Self {
        let mut rx_buf = VecDeque::new();
        if dialect == SerialDialect::Ebb {
            rx_buf.extend(b"EBBv13_and_above EB Firmware Version 2.7.0\r\n");
        }
        SimTransport {
            open: true,
            dialect,
            rx_buf,
            pending_oks: VecDeque::new(),
            line_acc: Vec::new(),
            sd_files: vec![("DEMO.GCO".into(), 1024), ("JOBS/LETTER.GCO".into(), 2048)],
            sd_writing: None,
            grbl_kv: SIM_GRBL_DEFAULTS.iter().map(|&(n, v)| (n, v.to_string())).collect(),
            marlin_params: SIM_MARLIN_DEFAULTS,
        }
    }

    /// 模拟固件参数读写（Grbl `$$` / `$N=V`；Marlin `M501` / `M500` / `M502` / `M92` / `M203` / `M201`）。
    fn sim_params(&mut self, line: &str) -> bool {
        match self.dialect {
            SerialDialect::Grbl => {
                if line == "$$" {
                    let mut r = String::new();
                    for (n, v) in &self.grbl_kv {
                        r.push_str(&format!("${n}={v}\r\n"));
                    }
                    r.push_str("ok\r\n");
                    self.push_reply(&r);
                    return true;
                }
                let Some((k, v)) = line.strip_prefix('$').and_then(|x| x.split_once('=')) else { return false };
                let (Ok(n), Ok(_)) = (k.parse::<i32>(), v.parse::<f32>()) else {
                    self.push_reply("error:3\r\n");
                    return true;
                };
                match self.grbl_kv.iter_mut().find(|(id, _)| *id == n) {
                    Some(slot) => {
                        slot.1 = v.to_string();
                        self.push_reply("ok\r\n");
                    }
                    None => self.push_reply("error:3\r\n"),
                }
                true
            }
            SerialDialect::Marlin => {
                let (cmd, rest) = line.split_once(' ').map_or((line, ""), |(c, r)| (c, r));
                let idx = match cmd {
                    "M501" => {
                        let p = self.marlin_params;
                        let f = |v: [f32; 4]| format!("X{:.2} Y{:.2} Z{:.2} E{:.2}", v[0], v[1], v[2], v[3]);
                        self.push_reply(&format!(
                            "echo:  M92 {}\necho:  M203 {}\necho:  M201 {}\nok\n",
                            f(p[0]),
                            f(p[1]),
                            f(p[2])
                        ));
                        return true;
                    }
                    "M500" => {
                        self.push_reply("echo:Settings Stored\nok\n");
                        return true;
                    }
                    "M502" => {
                        self.marlin_params = SIM_MARLIN_DEFAULTS;
                        self.push_reply("echo:Hardcoded Default Settings Loaded\nok\n");
                        return true;
                    }
                    "M92" => 0,
                    "M203" => 1,
                    "M201" => 2,
                    _ => return false,
                };
                for word in rest.split_whitespace() {
                    let axis = match word.as_bytes().first() {
                        Some(b'X') => 0,
                        Some(b'Y') => 1,
                        Some(b'Z') => 2,
                        Some(b'E') => 3,
                        _ => continue,
                    };
                    if let Ok(v) = word[1..].parse::<f32>() {
                        self.marlin_params[idx][axis] = v;
                    }
                }
                self.push_reply("ok\n");
                true
            }
            _ => false,
        }
    }

    /// Marlin 模拟 SD 卡指令；处理了就返回 true（应答已写进接收缓冲）。
    fn sim_sd(&mut self, line: &str) -> bool {
        if self.dialect != SerialDialect::Marlin {
            return false;
        }
        if let Some((name, bytes)) = &mut self.sd_writing {
            if line == "M29" {
                let done = (name.clone(), *bytes);
                self.sd_writing = None;
                self.sd_files.retain(|(n, _)| !n.eq_ignore_ascii_case(&done.0));
                self.sd_files.push(done);
                self.push_reply("Done saving file.\nok\n");
            } else {
                *bytes += line.len() as u64 + 1;
                self.push_reply("ok\n");
            }
            return true;
        }
        let (cmd, arg) = line.split_once(' ').map_or((line, ""), |(c, a)| (c, a.trim()));
        match cmd {
            "M20" => {
                let mut r = String::from("Begin file list\n");
                for (n, b) in &self.sd_files {
                    r.push_str(&format!("{n} {b}\n"));
                }
                r.push_str("End file list\nok\n");
                self.push_reply(&r);
            }
            "M21" => self.push_reply("echo:SD card ok\nok\n"),
            "M23" => {
                let size = self.sd_files.iter().find(|(n, _)| n == arg).map(|(_, b)| *b);
                match size {
                    Some(b) => self.push_reply(&format!("File opened: {arg} Size: {b}\nFile selected\nok\n")),
                    None => self.push_reply(&format!("echo:open failed, File: {arg}.\nok\n")),
                }
            }
            "M24" => self.push_reply("ok\n"),
            "M28" => {
                self.sd_writing = Some((arg.to_ascii_uppercase(), 0));
                self.push_reply(&format!("Writing to file: {arg}\nok\n"));
            }
            "M30" => {
                let before = self.sd_files.len();
                self.sd_files.retain(|(n, _)| n != arg);
                if self.sd_files.len() < before {
                    self.push_reply(&format!("File deleted:{arg}\nok\n"));
                } else {
                    self.push_reply(&format!("Deletion failed, File: {arg}.\nok\n"));
                }
            }
            _ => return false,
        }
        true
    }

    fn push_reply(&mut self, s: &str) {
        self.rx_buf.extend(s.as_bytes());
    }
}

impl Transport for SimTransport {
    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        if !self.open {
            return Err(io::Error::new(io::ErrorKind::NotConnected, "模拟端口已关闭"));
        }
        let t = now_ms();
        for &b in data {
            if b == 0x18 {
                if self.dialect == SerialDialect::Grbl {
                    self.push_reply("\r\nGrbl 1.1h ['$' for help]\r\n");
                }
                continue;
            }
            if b == b'?' && self.dialect == SerialDialect::Grbl {
                self.push_reply("<Idle|MPos:0.000,0.000,0.000|FS:0,0>\r\n");
                continue;
            }
            if b == b'\n' {
                let line = String::from_utf8_lossy(&self.line_acc).trim().to_string();
                self.line_acc.clear();
                if line.is_empty() {
                    continue;
                }
                if self.sim_sd(&line) || self.sim_params(&line) {
                    continue;
                }
                if line.starts_with("M115") {
                    if self.dialect == SerialDialect::KAt {
                        self.push_reply("FIRMWARE_NAME:Marlin K_AT 1.0\nok\n");
                    } else {
                        self.push_reply("FIRMWARE_NAME:Marlin 2.1.2\nok\n");
                    }
                } else if line.starts_with("M998") && self.dialect == SerialDialect::KAt {
                    self.push_reply("ok\npaper ready\n");
                } else if line == "V" && self.dialect == SerialDialect::Ebb {
                    self.push_reply("EBBv13_and_above EB Firmware Version 2.7.0\r\n");
                } else {
                    // 模拟真实运动耗时 12ms/行，让界面进度条与动态预计时间平滑跳动
                    let due = self.pending_oks.back().copied().unwrap_or(t).max(t) + 12;
                    self.pending_oks.push_back(due);
                }
            } else if b != b'\r' {
                self.line_acc.push(b);
            }
        }
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let t = now_ms();
        while let Some(&due) = self.pending_oks.front() {
            if t >= due {
                self.pending_oks.pop_front();
                match self.dialect {
                    SerialDialect::Grbl => self.push_reply("ok\r\n"),
                    SerialDialect::Ebb => self.push_reply("OK\r\n"),
                    SerialDialect::Marlin | SerialDialect::KAt => self.push_reply("ok\n"),
                }
            } else {
                break;
            }
        }
        let n = buf.len().min(self.rx_buf.len());
        for slot in &mut buf[..n] {
            *slot = self.rx_buf.pop_front().unwrap();
        }
        Ok(n)
    }

    fn is_open(&self) -> bool {
        self.open
    }

    fn close(&mut self) {
        self.open = false;
        self.rx_buf.clear();
        self.pending_oks.clear();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QueueStatus {
    Wait,
    Drawing,
    Finished,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueItem {
    pub id: u64,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub gcode: String,
    pub num: u32,
    pub total_num: u32,
    pub status: QueueStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_ctx: Option<StreamTraceContext>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueItemView {
    pub id: u64,
    pub label: String,
    pub file: Option<String>,
    pub num: u32,
    pub total_num: u32,
    pub status: QueueStatus,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TelemetrySnapshot {
    pub connected: bool,
    pub port_open: bool,
    pub port_name: String,
    pub baud: u32,
    pub status_text: String,
    pub is_streaming: bool,
    pub is_paused: bool,
    pub progress_pct: f32,
    pub total_lines: usize,
    pub queued_lines: usize,
    pub elapsed_sec: i64,
    pub eta_total_sec: i64,
    pub logs: Vec<String>,
    pub last_alert: Option<String>,
    pub stream_run_id: u64,
    pub acked_line: usize,
    pub just_completed: bool,
    pub grbl_locked_bachin: bool,
    /// 连上后识别到的固件版本。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub firmware_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grbl_pen_up_pos: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grbl_pen_down_pos: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grbl_eco_servo: Option<bool>,
    pub queue: Vec<QueueItemView>,
    pub queue_running: bool,
    pub waiting_paper_change: bool,
}

pub struct SerialManager {
    pub machine: Machine,
    pub port_name: String,
    pub baud: u32,
    pub status_text: String,
    pub logs: VecDeque<String>,
    pub last_alert: Option<String>,
    pub stream_started_ms: Option<i64>,
    pub auto_set_zero: bool,
    pub auto_sleep: bool,
    pending_kat_gcode: Option<String>,
    pause_after_paper_ready: bool,
    last_status_poll_ms: i64,
    last_timer_ms: i64,
    /// SD 卡文件树（`M20` 读回来的）。
    pub sd_tree: SdTree,
    /// 「保存到SD卡」还没开始的页（文件名、G-code）。
    sd_upload_queue: VecDeque<(String, String)>,
    sd_upload_total: usize,
    sd_upload_index: usize,
    /// 上传状态文字。
    pub sd_upload_text: String,
    /// Marlin `echo:M92/M203/M201` 读回次数（界面据此判断参数是否来自机器）。
    marlin_params_rev: u64,
    /// 当前流式发送批次编号与已确认行号（供画布实时上色与路径查看器对齐）。
    pub stream_run_id: u64,
    pub acked_line: usize,
    pub active_stream_gcode: String,
    pub active_trace_ctx: StreamTraceContext,
    pub completed_notice: bool,
    /// 多页/多文件书写队列（兼容 K_AT 自动换纸连写与普通机型页间换纸暂停）。
    pub queue: Vec<QueueItem>,
    next_queue_id: u64,
    pub queue_running: bool,
    pub waiting_paper_change: bool,
    queue_cache_path: Option<PathBuf>,
}

/// 「固件参数」窗口要显示的状态。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FwParamsSnapshot {
    /// `Grbl` / `Marlin` / `K_AT` / `Ebb`。
    pub dialect: String,
    pub connected: bool,
    /// Grbl 正在读 `$$`。
    pub reading: bool,
    /// 写参数的临时队列还在发。
    pub writing: bool,
    /// Grbl：读回的 `$N`，按 N 升序。
    pub grbl: Vec<GrblParamView>,
    /// Grbl 固件回读到 `$83` 时自动锁定为 `Servo_bachin`。
    pub grbl_locked_bachin: bool,
    /// Marlin：每毫米步数、最大速度、加速度（XYZE）。
    pub marlin: Option<[[f32; 4]; 3]>,
    /// Marlin 参数读回次数（0 表示还没从机器读到过）。
    pub marlin_rev: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GrblParamView {
    pub id: i32,
    pub value: f32,
    pub name: String,
    pub unit: String,
    pub description: String,
}

/// SD 卡对话框要显示的状态。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SdSnapshot {
    pub is_marlin: bool,
    pub connected: bool,
    /// 所查目录的内容；目录已不存在时为 `None`。
    pub entries: Option<Vec<SdEntryView>>,
    pub file_count: usize,
    pub uploading: bool,
    /// 当前文件的上传进度（0~100）。
    pub upload_pct: f32,
    pub upload_text: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SdEntryView {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub path: String,
}

fn build_serial_parts(profile: &MachineProfileConfig) -> (SerialDialect, AppSettings, FirmwareSettings) {
    let dialect = match profile.machine.kind.unwrap_or(MachineType::Grbl) {
        MachineType::Grbl => SerialDialect::Grbl,
        MachineType::Marlin => SerialDialect::Marlin,
        MachineType::KAt => SerialDialect::KAt,
        MachineType::Ebb => SerialDialect::Ebb,
    };
    let app = AppSettings {
        feed_rate: profile.settings.feed_rate,
        jog_speed: profile.settings.jog_speed,
        tool_on_delay: profile.settings.tool_on_delay,
        tool_off_delay: profile.settings.tool_off_delay,
        offset_x: profile.settings.offset_x,
        offset_y: profile.settings.offset_y,
        single_step: profile.settings.single_step,
        update_status: profile.settings.update_status,
    };
    let map_marlin = |m: &bh_config::model::MarlinSettings| MarlinSettings {
        pen_type: match m.kind.unwrap_or(MarlinType::Servo) {
            MarlinType::Servo => MarlinPenType::Servo,
            MarlinType::Stepper => MarlinPenType::Stepper,
            MarlinType::EStepper => MarlinPenType::EStepper,
            MarlinType::Fan => MarlinPenType::Fan,
        },
        pen_up_pos: m.pen_up_pos,
        pen_down_pos: m.pen_down_pos,
        pen_up_mm: m.pen_up_mm,
        pen_down_mm: m.pen_down_mm,
        z_speed: m.z_speed,
        fan_speed: m.fan_speed,
        steps_per_unit: [m.steps_pre_unit_x, m.steps_pre_unit_y, m.steps_pre_unit_z, m.steps_pre_unit_e],
        velocity: [m.velocity_x, m.velocity_y, m.velocity_z, m.velocity_e],
        acc: [m.acc_x, m.acc_y, m.acc_z, m.acc_e],
    };
    let fw = match dialect {
        SerialDialect::Grbl => FirmwareSettings::Grbl(GrblSettings {
            pen_type: match profile.grbl.kind.unwrap_or(GrblType::Servo) {
                GrblType::Servo => GrblPenType::Servo,
                GrblType::Stepper => GrblPenType::Stepper,
                GrblType::Laser => GrblPenType::Laser,
                GrblType::ServoBachin => GrblPenType::ServoBachin,
            },
            eco_servo: profile.grbl.eco_servo,
            z_on: profile.grbl.z_on,
            z_off: profile.grbl.z_off,
            laser_s: profile.grbl.laser_s,
            z_speed: profile.grbl.z_speed,
            pen_up_pos: profile.grbl.pen_up_pos,
            pen_down_pos: profile.grbl.pen_down_pos,
            kv: Default::default(),
        }),
        SerialDialect::Marlin => FirmwareSettings::Marlin(map_marlin(&profile.marlin)),
        SerialDialect::KAt => FirmwareSettings::Marlin(map_marlin(&profile.kat)),
        SerialDialect::Ebb => FirmwareSettings::Ebb(EbbSettings {
            mm_to_steps: profile.ebb.mm_to_steps,
            pen_up_speed: profile.ebb.pen_up_speed,
            pen_down_speed: profile.ebb.pen_down_speed,
            pen_up_pos: profile.ebb.pen_up_pos,
            pen_down_pos: profile.ebb.pen_down_pos,
        }),
    };
    (dialect, app, fw)
}

pub fn build_serial_machine(profile: &MachineProfileConfig) -> Machine {
    let (dialect, app, fw) = build_serial_parts(profile);
    Machine::new(dialect, app, fw)
}

pub type QueueAddEntry = (String, Option<String>, String, u32, Option<StreamTraceContext>);

impl SerialManager {
    pub fn new(profile: &MachineProfileConfig) -> Self {
        SerialManager {
            machine: build_serial_machine(profile),
            port_name: String::new(),
            baud: profile.controller.baud.as_deref().and_then(|s| s.parse().ok()).unwrap_or(115200),
            status_text: "未连接".into(),
            logs: VecDeque::with_capacity(320),
            last_alert: None,
            stream_started_ms: None,
            auto_set_zero: profile.settings.auto_set_zero,
            auto_sleep: profile.controller.auto_sleep,
            pending_kat_gcode: None,
            pause_after_paper_ready: false,
            last_status_poll_ms: 0,
            last_timer_ms: 0,
            sd_tree: SdTree::new(),
            sd_upload_queue: VecDeque::new(),
            sd_upload_total: 0,
            sd_upload_index: 0,
            sd_upload_text: "无信息".into(),
            marlin_params_rev: 0,
            stream_run_id: 0,
            acked_line: 0,
            active_stream_gcode: String::new(),
            active_trace_ctx: StreamTraceContext::default(),
            completed_notice: false,
            queue: Vec::new(),
            next_queue_id: 1,
            queue_running: false,
            waiting_paper_change: false,
            queue_cache_path: None,
        }
    }

    pub fn pending_kat_streaming(&self) -> bool {
        self.pending_kat_gcode.is_some()
    }

    fn abort_queue_state(&mut self) {
        self.pending_kat_gcode = None;
        self.pause_after_paper_ready = false;
        self.queue_running = false;
        self.waiting_paper_change = false;
        let mut changed = false;
        for it in &mut self.queue {
            if it.status == QueueStatus::Drawing {
                it.status = QueueStatus::Wait;
                changed = true;
            }
        }
        if changed {
            self.persist_queue_cache();
        }
    }

    /// 绑定 `~/.bihui-workshop/KAT_files_chache.json` 队列断点缓存路径并恢复未完成的队列（支持对象与字符串条目格式）。
    pub fn bind_queue_cache(&mut self, path: PathBuf) {
        if path.is_file() {
            if let Ok(text) = std::fs::read_to_string(&path) {
                if let Ok(arr) = serde_json::from_str::<Vec<serde_json::Value>>(&text) {
                    let mut restored = Vec::new();
                    for v in arr {
                        let file_str = v
                            .get("file")
                            .and_then(|x| {
                                x.as_str()
                                    .or_else(|| x.get("path").and_then(|p| p.as_str()))
                            })
                            .map(str::to_string);
                        let gcode = v
                            .get("gcode")
                            .and_then(|x| x.as_str())
                            .map(str::to_string)
                            .or_else(|| file_str.as_ref().and_then(|fp| std::fs::read_to_string(fp).ok()))
                            .unwrap_or_default();
                        if gcode.trim().is_empty() {
                            continue;
                        }
                        let total_num = v.get("totalNum").and_then(|x| x.as_u64()).unwrap_or(1).max(1) as u32;
                        let num = v.get("num").and_then(|x| x.as_u64()).unwrap_or(total_num as u64) as u32;
                        let status = match v.get("status").and_then(|x| x.as_str()).unwrap_or("wait") {
                            "finished" if num == 0 => QueueStatus::Finished,
                            _ => QueueStatus::Wait,
                        };
                        let label = v
                            .get("label")
                            .and_then(|x| x.as_str())
                            .map(str::to_string)
                            .or_else(|| {
                                file_str.as_ref().and_then(|f| {
                                    std::path::Path::new(f)
                                        .file_name()
                                        .map(|s| s.to_string_lossy().into_owned())
                                })
                            })
                            .unwrap_or_else(|| "缓存任务".into());
                        let trace_ctx: Option<StreamTraceContext> = v
                            .get("traceCtx")
                            .and_then(|tc| serde_json::from_value(tc.clone()).ok())
                            .or_else(|| {
                                file_str.is_some().then(|| StreamTraceContext {
                                    is_external: true,
                                    ..StreamTraceContext::default()
                                })
                            });
                        let id = self.next_queue_id;
                        self.next_queue_id += 1;
                        restored.push(QueueItem {
                            id,
                            label,
                            file: file_str,
                            gcode,
                            num,
                            total_num,
                            status,
                            trace_ctx,
                        });
                    }
                    if !restored.is_empty() {
                        self.queue = restored;
                    }
                }
            }
        }
        self.queue_cache_path = Some(path);
    }

    fn persist_queue_cache(&self) {
        let Some(path) = &self.queue_cache_path else { return };
        let pages_dir = path.parent().map(|p| p.join("缓存的页面"));
        if self.queue.is_empty() || self.queue.iter().all(|it| it.num == 0 || it.status == QueueStatus::Finished) {
            let _ = std::fs::remove_file(path);
            if let Some(ref pd) = pages_dir {
                let _ = std::fs::remove_dir_all(pd);
            }
            return;
        }
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        // + `DrawFileItem`：G-code 落盘到 `缓存的页面/` 并存 `file: { path }` 对象，避免几十 MB G-code 内联进 JSON 并与 标准 反向兼容
        let mut records = Vec::with_capacity(self.queue.len());
        for it in &self.queue {
            let mut file_path = it.file.clone();
            let mut inline_gcode: Option<&str> = None;
            let has_existing_file = file_path
                .as_deref()
                .map(|fp| std::path::Path::new(fp).is_file())
                .unwrap_or(false);
            if !has_existing_file {
                if let Some(ref pd) = pages_dir {
                    if std::fs::create_dir_all(pd).is_ok() {
                        let cached = pd.join(format!("queue_{}.gcode", it.id));
                        if std::fs::write(&cached, &it.gcode).is_ok() {
                            file_path = Some(cached.to_string_lossy().into_owned());
                        } else {
                            inline_gcode = Some(&it.gcode);
                        }
                    } else {
                        inline_gcode = Some(&it.gcode);
                    }
                } else {
                    inline_gcode = Some(&it.gcode);
                }
            }
            let mut obj = serde_json::Map::new();
            obj.insert("id".into(), serde_json::json!(it.id));
            obj.insert("label".into(), serde_json::json!(it.label));
            if let Some(fp) = file_path {
                obj.insert("file".into(), serde_json::json!({ "path": fp }));
            }
            if let Some(gc) = inline_gcode {
                obj.insert("gcode".into(), serde_json::json!(gc));
            }
            obj.insert("num".into(), serde_json::json!(it.num));
            obj.insert("totalNum".into(), serde_json::json!(it.total_num));
            obj.insert("status".into(), serde_json::json!(it.status));
            if let Some(ref tc) = it.trace_ctx {
                if let Ok(v) = serde_json::to_value(tc) {
                    obj.insert("traceCtx".into(), v);
                }
            }
            records.push(serde_json::Value::Object(obj));
        }
        if let Ok(json_text) = serde_json::to_string_pretty(&records) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, json_text).is_ok() {
                let _ = std::fs::rename(&tmp, path);
            }
        }
    }

    /// 清空串口指令监控台日志（7.8 命令窗口「清空」按钮）。
    pub fn clear_console(&mut self) {
        self.logs.clear();
    }

    pub fn reconfigure(&mut self, profile: &MachineProfileConfig) {
        self.auto_set_zero = profile.settings.auto_set_zero;
        self.auto_sleep = profile.controller.auto_sleep;
        let next_baud = profile
            .controller
            .baud
            .as_deref()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(115200);
        let (dialect, app, fw) = build_serial_parts(profile);
        if !self.machine.port.is_open() {
            self.pending_kat_gcode = None;
            self.reset_sd_upload("无信息");
            self.sd_tree.clear();
            self.marlin_params_rev = 0;
            self.baud = next_baud;
            self.machine = Machine::new(dialect, app, fw);
        } else if self.machine.controller.dialect == dialect {
            // 已连接状态下热更新进给速度、点动速度、笔控行程与单步开关：
            // 标准 Grbl 舵机 (`Servo`) 靠下发 `$30/$31/$6` 生效，EBB 靠下发 `SC` 生效；
            // 激光模式不下发防篡改 `$30`，`ServoBachin` 走 `$84/$83` + 行内 `M3S` 亦不写 `$30/$31/$6`。
            let should_apply_fw = matches!(
                &fw,
                FirmwareSettings::Grbl(s) if s.pen_type == GrblPenType::Servo
            ) || matches!(&fw, FirmwareSettings::Ebb(_));
            let mut fw = fw;
            // 读回的机器参数（Grbl `$$`、Marlin `M501`）不属于机器档案，热更新时保留
            match (&mut fw, &self.machine.controller.firmware) {
                (FirmwareSettings::Grbl(new), FirmwareSettings::Grbl(old)) => new.kv = old.kv.clone(),
                (FirmwareSettings::Marlin(new), FirmwareSettings::Marlin(old)) if self.marlin_params_rev > 0 => {
                    new.steps_per_unit = old.steps_per_unit;
                    new.velocity = old.velocity;
                    new.acc = old.acc;
                }
                _ => {}
            }
            let want_status_poll = app.update_status;
            self.machine.controller.app = app;
            self.machine.controller.firmware = fw;
            if dialect == SerialDialect::Grbl && self.machine.controller.is_connected() {
                if want_status_poll {
                    self.machine.controller.start_status_polling();
                } else {
                    self.machine.controller.stop_status_polling();
                }
            }
            if !self.machine.streamer.is_running() && should_apply_fw {
                self.machine.apply_firmware_settings(now_ms());
                let evs = self.machine.take_events();
                self.absorb_events(evs);
            }
        } else {
            self.disconnect();
            self.baud = next_baud;
            self.machine = Machine::new(dialect, app, fw);
        }
    }

    fn push_log(&mut self, line: String) {
        if self.logs.len() >= 300 {
            self.logs.pop_front();
        }
        self.logs.push_back(line);
    }

    fn absorb_events(&mut self, events: Vec<Event>) {
        let mut trigger_sleep = false;
        let mut error_slots: usize = 0;
        let mut alarm_abort: Option<String> = None;
        let mut kat_error = false;
        let mut grbl_error: Option<String> = None;
        let mut paper_ready = false;
        for ev in events {
            match ev {
                Event::Log(s) => {
                    if let Some(rest) = s.strip_prefix("<<< ") {
                        // Marlin 的 `Error:` 多半是校验和 / 行号错，后面紧跟 `Resend: N` 由发送队列重发（标准
                        // 只处理 Resend，不中止）；K_AT 的 `Error:` 标准 只弹提示。
                        // 所以只有 Grbl 的 `ALARM:` 才整单中止。
                        if rest.starts_with("ALARM:") {
                            alarm_abort = Some(rest.to_string());
                        } else if self.machine.controller.dialect == SerialDialect::KAt && rest.starts_with("Error:") {
                            kat_error = true;
                        }
                    }
                    self.push_log(s);
                }
                Event::Connected { port, baud } => {
                    self.status_text = format!("已连接 {port} @ {baud}");
                    self.push_log(format!("[系统] 握手完成：{port} ({baud})"));
                }
                Event::Disconnected => {
                    self.status_text = "未连接".into();
                    self.stream_started_ms = None;
                    self.abort_queue_state();
                }
                Event::Status(st) => {
                    self.status_text = st;
                }
                Event::PaperReady => {
                    paper_ready = true;
                }
                Event::Error(e) => {
                    self.status_text = format!("报警/错误：{e}");
                    self.push_log(format!("[错误] {e}"));
                    if self.machine.streamer.is_running() && self.machine.controller.dialect == SerialDialect::Grbl {
                        error_slots += 1;
                    }
                    grbl_error = Some(e);
                }
                Event::Alert(a) => {
                    self.last_alert = Some(a.clone());
                    self.push_log(format!("[提示] {a}"));
                }
                Event::FileListEntry(line) => {
                    self.sd_tree.on_file_list_line(&line);
                }
                Event::FileDeleted(line) => {
                    self.sd_tree.on_file_deleted(&line);
                }
                Event::MarlinSettingsUpdated => {
                    self.marlin_params_rev += 1;
                }
                Event::Stream { aux: false, event: StreamEvent::CommandComplete(n) } => {
                    if n > 0 {
                        self.acked_line = n as usize;
                    }
                }
                Event::Stream { aux: false, event: StreamEvent::Complete } => {
                    error_slots = 0;
                    let pay_cnt = self.machine.streamer.payload_line_count();
                    self.acked_line = if pay_cnt > 0 { pay_cnt } else { self.machine.streamer.lines().len() };
                    self.stream_started_ms = None;
                    self.pending_kat_gcode = None;
                    self.pause_after_paper_ready = false;
                    if self.queue_running {
                        if let Some(cur) = self.queue.iter_mut().find(|it| it.status == QueueStatus::Drawing) {
                            cur.num = cur.num.saturating_sub(1);
                            if cur.num == 0 {
                                cur.status = QueueStatus::Finished;
                            } else {
                                cur.status = QueueStatus::Wait;
                            }
                        }
                        self.persist_queue_cache();
                        if self.queue.iter().any(|it| it.num > 0) {
                            if self.machine.controller.dialect == SerialDialect::KAt {
                                self.push_log("[队列] 当前页完成，K_AT 自动换纸继续下一份...".into());
                                let _ = self.launch_next_queue_item();
                            } else {
                                self.waiting_paper_change = true;
                                self.status_text = "请换纸后点击继续".into();
                                self.push_log("[队列] 当前页完成，等待更换纸张确认...".into());
                            }
                        } else {
                            self.queue_running = false;
                            self.waiting_paper_change = false;
                            self.completed_notice = true;
                            self.status_text = "书写完成".into();
                            self.push_log("[队列] 全部队列任务与份数书写完毕".into());
                            if self.auto_sleep && self.machine.controller.dialect == SerialDialect::Grbl {
                                trigger_sleep = true;
                            }
                        }
                    } else {
                        self.completed_notice = true;
                        self.status_text = "书写完成".into();
                        self.push_log("[任务] 全部 G-code 发送并执行完毕".into());
                        if self.auto_sleep && self.machine.controller.dialect == SerialDialect::Grbl {
                            trigger_sleep = true;
                        }
                    }
                }
                _ => {}
            }
        }
        let now = now_ms();
        if let Some(alarm_line) = alarm_abort {
            self.abort_queue_state();
            if self.machine.port.is_open() {
                self.machine
                    .streamer
                    .emergency_abort(&mut self.machine.controller, &mut self.machine.port, now);
                for ev in self.machine.take_events() {
                    if let Event::Log(s) = ev {
                        self.push_log(s);
                    }
                }
            }
            self.stream_started_ms = None;
            self.status_text = format!("硬件警报 ({alarm_line})");
            self.last_alert = Some(format!("写字机触发硬件警报 ({alarm_line})，已紧急中止任务并抬笔/关光"));
            return;
        }
        if paper_ready && self.machine.port.is_open() {
            if let Some(kat_gcode) = self.pending_kat_gcode.take() {
                let raw_lines: Vec<&str> = kat_gcode.lines().collect();
                self.machine.streamer.load_numbered(&self.machine.controller, &raw_lines);
                self.machine
                    .streamer
                    .start(&mut self.machine.controller, &mut self.machine.port, now);
                self.stream_started_ms = Some(now);
                if self.pause_after_paper_ready {
                    self.pause_after_paper_ready = false;
                    self.machine.toggle_pause(now);
                    self.status_text = "已暂停".into();
                } else {
                    self.status_text = "正在书写...".into();
                }
                let follow = self.machine.take_events();
                if !follow.is_empty() {
                    self.absorb_events(follow);
                }
            }
        }
        if error_slots > 0 && self.machine.port.is_open() {
            for _ in 0..error_slots {
                if !self.machine.streamer.is_running() || !self.machine.port.is_open() {
                    break;
                }
                self.machine
                    .streamer
                    .ack_error(&mut self.machine.controller, &mut self.machine.port, now);
            }
            let follow = self.machine.take_events();
            if !follow.is_empty() {
                self.absorb_events(follow);
            }
        }
        // 标准 收到固件错误时在收行线程里同步弹模态框，
        // 用户关掉之前不再处理应答，等于书写停住。这里弹提示，正在书写就暂停（抬笔），由用户决定继续或停止。
        if grbl_error.is_some() || kat_error {
            let detail = if kat_error {
                "写字机出现了异常！请检查是否有缺纸，或传感器不正常。检查无误后，重新连接软件。".to_string()
            } else {
                format!("固件报错：{}", grbl_error.unwrap_or_default())
            };
            let streaming = self.machine.streamer.is_running() && !self.machine.streamer.is_paused();
            if streaming {
                self.toggle_pause();
                self.last_alert = Some(format!("{detail}\n书写已暂停，检查后点「继续」或「停止」。"));
            } else {
                self.last_alert = Some(detail);
            }
        }
        if self.machine.take_sd_upload_finished() {
            self.advance_sd_upload();
        }
        if trigger_sleep && self.machine.port.is_open() {
            self.machine.sleep();
            for ev in self.machine.take_events() {
                if let Event::Log(s) = ev {
                    self.push_log(s);
                }
            }
        }
    }

    /// 仅由用户在界面点击「连接」时显式调用。
    pub fn connect(&mut self, port_name: &str, baud: u32) -> Result<(), String> {
        if self.machine.port.is_open() {
            self.disconnect();
        }
        let now = now_ms();
        let transport: Box<dyn Transport> = if port_name == MOCK_PORT_LABEL || port_name.starts_with("MOCK") {
            Box::new(SimTransport::new(self.machine.controller.dialect))
        } else {
            let st = SerialTransport::open(port_name, baud).map_err(|e| friendly_serial_open_error(port_name, &e))?;
            Box::new(st)
        };
        self.port_name = port_name.to_string();
        self.baud = baud;
        self.status_text = format!("正在握手 {port_name}...");
        self.machine.connect(transport, port_name, baud as i32, now);
        let evs = self.machine.take_events();
        self.absorb_events(evs);
        Ok(())
    }

    pub fn disconnect(&mut self) {
        self.abort_queue_state();
        if self.sd_uploading() {
            self.reset_sd_upload("连接已断开，SD 卡保存未完成");
        }
        self.machine.disconnect();
        let evs = self.machine.take_events();
        self.absorb_events(evs);
        self.port_name.clear();
        self.status_text = "未连接".into();
        self.stream_started_ms = None;
    }
}

/// 将底层串口打开报错翻成用户易懂的中文指引。
fn friendly_serial_open_error(port_name: &str, err: &dyn std::fmt::Display) -> String {
    let raw = err.to_string();
    let lower = raw.to_ascii_lowercase();
    if lower.contains("not found") || lower.contains("cannot find the file") || lower.contains("no such file") || raw.contains("找不到") {
        format!("找不到串口 {port_name}：请确保机器数据线已插到电脑上并安装了串口驱动（详情：{raw}）")
    } else if lower.contains("access is denied") || lower.contains("permission denied") || lower.contains("busy") || raw.contains("拒绝访问") {
        format!("串口 {port_name} 已被占用或无权限访问：请先关闭占用此端口的其他软件后重试（详情：{raw}）")
    } else {
        format!("打开串口 {port_name} 失败：{raw}")
    }
}

impl SerialManager {

    pub fn tick(&mut self) {
        if !self.machine.port.is_open() {
            return;
        }
        let now = now_ms();
        let evs = self.machine.poll(now);
        self.absorb_events(evs);
        if let Some(io_err) = self.machine.port.take_last_error() {
            if !matches!(io_err.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) {
                let msg = format!("串口硬件读写中断（{io_err}），已自动断开保护");
                self.disconnect();
                self.status_text = "连接异常中断".into();
                self.last_alert = Some(msg.clone());
                self.push_log(format!("[错误] {msg}"));
                return;
            }
        }
        if now - self.last_status_poll_ms >= 500 {
            self.last_status_poll_ms = now;
            self.machine.status_tick();
            let evs = self.machine.take_events();
            self.absorb_events(evs);
        }
        if now - self.last_timer_ms >= 1000 {
            self.last_timer_ms = now;
            self.machine.timer_tick(now);
            let evs = self.machine.take_events();
            self.absorb_events(evs);
        }
    }

    fn build_framed_stream_gcode(&self, gcode: &str, append_ebb_sleep: bool) -> Result<String, String> {
        if gcode.trim().is_empty() {
            return Err("没有可书写的 G-code 内容".into());
        }
        let mut full_gcode = String::with_capacity(gcode.len() + 96);
        if self.auto_set_zero || self.machine.controller.dialect == SerialDialect::KAt {
            // 用控制器现成的设零指令，字节保持格式兼容（Grbl `G10 P0 L20 X..Y..Z0`、Marlin/K_AT `G92X..Y..Z0`，
            // 数字按标准Float.toString 写成 `0.0`）；EBB 没有设零指令
            if let Some(cmd) = self.machine.controller.set_zero_command() {
                full_gcode.push_str(&cmd);
                full_gcode.push('\n');
            }
        }
        for raw_ln in gcode.lines() {
            let cleaned = bh_serial::gcode_line::GcodeLine::new(raw_ln.trim(), -1);
            if !cleaned.text.trim().is_empty() {
                full_gcode.push_str(cleaned.text.trim());
                full_gcode.push('\n');
            }
        }
        if append_ebb_sleep && self.auto_sleep && self.machine.controller.dialect == SerialDialect::Ebb {
            full_gcode.push_str("SP,1,500\nSP,1,500\nEM,0,0\nS2,0,4\n");
        }
        if full_gcode.trim().is_empty() {
            return Err("过滤注释后没有可执行的有效 G-code 指令".into());
        }
        Ok(full_gcode)
    }

    fn dispatch_framed_stream(&mut self, full_gcode: String, trace_ctx: StreamTraceContext) {
        let now = now_ms();
        self.stream_run_id = self.stream_run_id.wrapping_add(1);
        self.acked_line = 0;
        self.active_stream_gcode = full_gcode.clone();
        self.active_trace_ctx = trace_ctx;
        self.pause_after_paper_ready = false;
        self.stream_started_ms = Some(now);
        if self.machine.controller.dialect == SerialDialect::KAt {
            self.pending_kat_gcode = Some(full_gcode);
            self.status_text = "正在进纸...".into();
            self.machine.send(bh_serial::commands::kat::FEED_PAPER, true);
        } else {
            self.pending_kat_gcode = None;
            self.status_text = "正在书写...".into();
            self.machine.stream_text(&full_gcode, now);
        }
    }

    #[cfg(test)]
    pub fn start_stream(&mut self, gcode: &str) -> Result<(), String> {
        self.start_stream_with_ctx(gcode, StreamTraceContext::default())
    }

    pub fn start_stream_with_ctx(&mut self, gcode: &str, trace_ctx: StreamTraceContext) -> Result<(), String> {
        if !self.machine.port.is_open() {
            return Err("请先连接写字机（或选择 MOCK 模拟演练端口点击连接）".into());
        }
        if self.sd_uploading() {
            return Err("正在保存文件到 SD 卡，请等保存完成或先取消".into());
        }
        if self.machine.params_writing() {
            return Err("正在写入固件参数，请稍候".into());
        }
        if self.machine.controller.is_reading_settings() {
            let pre = self.machine.poll(now_ms());
            self.absorb_events(pre);
        }
        if self.machine.streamer.is_running() || self.pending_kat_gcode.is_some() || self.waiting_paper_change {
            return Err("当前已有正在执行的书写或队列任务，请先终止后再开始新书写".into());
        }
        self.check_idle_before_start()?;
        self.queue_running = false;
        self.waiting_paper_change = false;
        let full_gcode = self.build_framed_stream_gcode(gcode, true)?;
        self.dispatch_framed_stream(full_gcode, trace_ctx);
        let evs = self.machine.take_events();
        self.absorb_events(evs);
        Ok(())
    }

    /// Grbl 开着「实时查询状态」时，状态不是 `Idle` 就不开始书写
    /// （报警锁定、正在点动或回原点时直接发 G-code 会被拒或撞机）。还没收到状态报告时不拦。
    fn check_idle_before_start(&self) -> Result<(), String> {
        let c = &self.machine.controller;
        if c.dialect == SerialDialect::Grbl && c.app.update_status {
            if let Some(st) = c.status() {
                if st != "Idle" {
                    return Err("当前机器不在空闲状态！".into());
                }
            }
        }
        Ok(())
    }

    // ---------------- 多页 / 多文件写字队列（7.5，兼容 K_AT 自动换纸与普通机型换纸确认） ----------------

    #[cfg(test)]
    pub fn queue_add_items(&mut self, items: Vec<(String, Option<String>, String, u32)>) {
        let mapped = items
            .into_iter()
            .map(|(l, f, g, c)| {
                let tc = f.as_ref().map(|_| StreamTraceContext {
                    is_external: true,
                    ..StreamTraceContext::default()
                });
                (l, f, g, c, tc)
            })
            .collect();
        self.queue_add_items_with_ctx(mapped);
    }

    pub fn queue_add_items_with_ctx(&mut self, items: Vec<QueueAddEntry>) {
        for (label, file, gcode, copies, trace_ctx) in items {
            if gcode.trim().is_empty() {
                continue;
            }
            let c = copies.clamp(1, 999);
            let id = self.next_queue_id;
            self.next_queue_id += 1;
            self.queue.push(QueueItem {
                id,
                label,
                file,
                gcode,
                num: c,
                total_num: c,
                status: QueueStatus::Wait,
                trace_ctx,
            });
        }
        self.persist_queue_cache();
    }

    pub fn queue_set_copies(&mut self, ids: &[u64], copies: u32) {
        let c = copies.clamp(1, 999);
        let apply_all = ids.is_empty();
        for it in &mut self.queue {
            if (apply_all || ids.contains(&it.id)) && it.status != QueueStatus::Drawing {
                it.total_num = c;
                it.num = c;
                it.status = QueueStatus::Wait;
            }
        }
        self.persist_queue_cache();
    }

    pub fn queue_remove_items(&mut self, ids: &[u64]) -> Result<(), String> {
        if self.queue_running && self.queue.iter().any(|it| ids.contains(&it.id) && it.status == QueueStatus::Drawing) {
            return Err("正在书写的队列项不能直接移除，请先终止任务".into());
        }
        self.queue.retain(|it| !ids.contains(&it.id));
        self.persist_queue_cache();
        Ok(())
    }

    pub fn queue_clear(&mut self) -> Result<(), String> {
        if self.queue_running {
            return Err("队列正在运行中，请先终止书写".into());
        }
        self.queue.clear();
        self.persist_queue_cache();
        Ok(())
    }

    fn launch_next_queue_item(&mut self) -> Result<(), String> {
        let Some(pos) = self.queue.iter().position(|it| it.num > 0) else {
            self.queue_running = false;
            self.waiting_paper_change = false;
            return Ok(());
        };
        let remaining_copies_total: u32 = self.queue.iter().map(|it| it.num).sum();
        let is_last_copy = remaining_copies_total <= 1;
        let gcode_raw = self.queue[pos].gcode.clone();
        let item_tc = self.queue[pos].trace_ctx.unwrap_or_else(|| {
            if self.queue[pos].file.is_some() {
                StreamTraceContext {
                    is_external: true,
                    ..StreamTraceContext::default()
                }
            } else {
                StreamTraceContext::default()
            }
        });
        let label = self.queue[pos].label.clone();
        let done_in_item = self.queue[pos].total_num.saturating_sub(self.queue[pos].num) + 1;
        let tot_in_item = self.queue[pos].total_num;
        let full_gcode = self.build_framed_stream_gcode(&gcode_raw, is_last_copy)?;
        self.queue[pos].status = QueueStatus::Drawing;
        self.waiting_paper_change = false;
        self.persist_queue_cache();
        self.push_log(format!("[队列] 开始书写：{label} (第 {done_in_item}/{tot_in_item} 份)"));
        self.dispatch_framed_stream(full_gcode, item_tc);
        Ok(())
    }

    pub fn queue_start(&mut self) -> Result<(), String> {
        if !self.machine.port.is_open() {
            return Err("请先连接写字机（或选择 MOCK 模拟演练端口点击连接）".into());
        }
        if self.sd_uploading() || self.machine.params_writing() {
            return Err("写字机正在执行 SD 卡保存或固件参数写入，请稍候".into());
        }
        if self.machine.controller.is_reading_settings() {
            let pre = self.machine.poll(now_ms());
            self.absorb_events(pre);
        }
        if self.machine.streamer.is_running() || self.pending_kat_gcode.is_some() || self.waiting_paper_change {
            return Err("当前已有正在执行的书写任务".into());
        }
        if self.queue.is_empty() {
            return Err("书写队列为空，请先将页面或文件夹加入队列".into());
        }
        // 与单页书写同一道空闲检查：Grbl 报警锁定 / 点动 / 回原点时不开始（否则每行都回 error 却显示写完）
        self.check_idle_before_start()?;
        if self.queue.iter().all(|it| it.num == 0) {
            for it in &mut self.queue {
                it.num = it.total_num.max(1);
                it.status = QueueStatus::Wait;
            }
        }
        self.queue_running = true;
        self.waiting_paper_change = false;
        self.launch_next_queue_item()?;
        let evs = self.machine.take_events();
        self.absorb_events(evs);
        Ok(())
    }

    pub fn queue_continue_after_paper_change(&mut self) -> Result<(), String> {
        if !self.queue_running || !self.waiting_paper_change {
            return Err("当前没有等待换纸的队列任务".into());
        }
        if !self.machine.port.is_open() {
            return Err("写字机连接已断开".into());
        }
        self.check_idle_before_start()?;
        self.launch_next_queue_item()?;
        let evs = self.machine.take_events();
        self.absorb_events(evs);
        Ok(())
    }

    pub fn toggle_pause(&mut self) {
        if self.pending_kat_gcode.is_some() {
            self.pause_after_paper_ready = !self.pause_after_paper_ready;
            self.status_text = if self.pause_after_paper_ready {
                "进纸后将暂停".into()
            } else {
                "正在进纸...".into()
            };
            return;
        }
        if !self.machine.streamer.is_running() {
            return;
        }
        let now = now_ms();
        self.machine.toggle_pause(now);
        self.status_text = if self.machine.streamer.is_paused() { "已暂停".into() } else { "正在书写...".into() };
        let evs = self.machine.take_events();
        self.absorb_events(evs);
    }

    pub fn stop_stream(&mut self) {
        if self.sd_uploading() {
            self.sd_cancel_upload();
            return;
        }
        let now = now_ms();
        self.abort_queue_state();
        self.persist_queue_cache();
        // 正常终止走流控安全的 `stop()`（等待在途 ok 腾出窗口再发抬笔+回原点/退纸，避免冲爆下位机 128B RX 缓冲）；
        // 急停 / `ALARM:` 仍保留 `emergency_abort()`
        self.machine
            .streamer
            .stop(&mut self.machine.controller, &mut self.machine.port, now);
        self.stream_started_ms = None;
        self.status_text = "已终止".into();
        let evs = self.machine.take_events();
        self.absorb_events(evs);
    }

    // ---------------- 读写机器固件参数 ----------------

    fn params_ready(&self) -> Result<(), String> {
        if !self.machine.port.is_open() {
            return Err("没有连接机器，无法获取参数！请先连接写字机（或选择 MOCK 模拟演练端口）".into());
        }
        if !matches!(self.machine.controller.dialect, SerialDialect::Grbl | SerialDialect::Marlin) {
            return Err("只有 Grbl 和 Marlin 固件支持读写机器参数".into());
        }
        if !self.machine.controller.is_connected() {
            return Err("写字机还没完成握手，请稍候再试".into());
        }
        if self.machine.streamer.is_running() || self.pending_kat_gcode.is_some() {
            return Err("正在书写中，请等任务结束或先终止".into());
        }
        if self.sd_uploading() {
            return Err("正在保存文件到 SD 卡，请等保存完成或先取消".into());
        }
        if self.machine.params_writing() {
            return Err("上一批参数还在写入，请稍候".into());
        }
        Ok(())
    }

    /// 读回机器参数（Grbl `$$`，Marlin `M501`）。
    pub fn fw_read(&mut self) -> Result<(), String> {
        self.params_ready()?;
        self.machine.read_firmware_params();
        self.drain_after_action();
        Ok(())
    }

    /// Grbl「应用」：只写变化的 `$N`。返回下发的行数。
    pub fn fw_write_grbl(&mut self, values: &[(i32, f32)]) -> Result<usize, String> {
        self.params_ready()?;
        let lines = self.machine.write_grbl_params(values, now_ms()).map_err(str::to_string)?;
        for l in &lines {
            self.push_log(format!("[固件参数] 写入 {l}"));
        }
        self.drain_after_action();
        Ok(lines.len())
    }

    /// Marlin「保存」：有变化的组写入并 `M500` 存 EEPROM。返回下发的行数。
    pub fn fw_write_marlin(&mut self, params: [[f32; 4]; 3]) -> Result<usize, String> {
        self.params_ready()?;
        let lines = self
            .machine
            .write_marlin_params(params[0], params[1], params[2], now_ms())
            .map_err(str::to_string)?;
        for l in &lines {
            self.push_log(format!("[固件参数] 写入 {l}"));
        }
        self.drain_after_action();
        Ok(lines.len())
    }

    /// Marlin「恢复出厂设置」：`M502`、`M500`、`M501`。
    pub fn fw_factory_reset(&mut self) -> Result<(), String> {
        self.params_ready()?;
        if !self.machine.marlin_factory_reset() {
            return Err("只有 Marlin 固件支持恢复出厂设置".into());
        }
        self.push_log("[固件参数] 恢复出厂设置并存入 EEPROM".into());
        self.drain_after_action();
        Ok(())
    }

    pub fn fw_snapshot(&self) -> FwParamsSnapshot {
        let c = &self.machine.controller;
        let mut grbl = Vec::new();
        let mut marlin = None;
        match &c.firmware {
            FirmwareSettings::Grbl(gs) => {
                let mut ids: Vec<i32> = gs.kv.keys().copied().collect();
                ids.sort_unstable();
                grbl = ids
                    .into_iter()
                    .map(|id| {
                        let info = grbl_setting_info(id);
                        GrblParamView {
                            id,
                            value: gs.kv[&id],
                            name: info.map_or_else(|| format!("<${id}>"), |i| i.name.to_string()),
                            unit: info.map_or_else(String::new, |i| i.unit.to_string()),
                            description: info.map_or_else(String::new, |i| i.description.to_string()),
                        }
                    })
                    .collect();
            }
            FirmwareSettings::Marlin(ms) if c.dialect == SerialDialect::Marlin => {
                marlin = Some([ms.steps_per_unit, ms.velocity, ms.acc]);
            }
            _ => {}
        }
        FwParamsSnapshot {
            dialect: c.dialect.java_name().to_string(),
            connected: self.machine.port.is_open() && c.is_connected(),
            reading: c.is_reading_settings(),
            writing: self.machine.params_writing(),
            grbl,
            grbl_locked_bachin: self.machine.grbl_locked_bachin(),
            marlin,
            marlin_rev: self.marlin_params_rev,
        }
    }

    // ---------------- SD 卡 ----------------

    pub fn sd_uploading(&self) -> bool {
        self.machine.sd_upload_progress().is_some() || !self.sd_upload_queue.is_empty()
    }

    /// SD 卡操作的前提：Marlin、已连接、没在书写或上传。
    fn sd_ready(&self) -> Result<(), String> {
        if self.machine.controller.dialect != SerialDialect::Marlin {
            return Err("SD 卡文件只支持 Marlin 固件的写字机".into());
        }
        if !self.machine.port.is_open() {
            return Err("请先连接写字机（或选择 MOCK 模拟演练端口点击连接）".into());
        }
        if self.machine.streamer.is_running() || self.pending_kat_gcode.is_some() {
            return Err("正在书写中，请等任务结束或先终止".into());
        }
        if self.sd_uploading() {
            return Err("正在保存文件到 SD 卡，请等保存完成或先取消".into());
        }
        Ok(())
    }

    /// 「读取SD卡」：清空文件树，发 `M20`。
    pub fn sd_refresh(&mut self) -> Result<(), String> {
        self.sd_ready()?;
        self.sd_tree.clear();
        self.machine.send(sd::LIST, true);
        self.drain_after_action();
        Ok(())
    }

    /// 「初始化SD卡」：`M21`。
    pub fn sd_init(&mut self) -> Result<(), String> {
        self.sd_ready()?;
        self.machine.send(sd::INIT, true);
        self.drain_after_action();
        Ok(())
    }

    /// 「打印选中文件」：`M23 <路径>` + `M24`，之后由写字机自己从 SD 卡读着写。
    pub fn sd_print(&mut self, path: &str) -> Result<(), String> {
        self.sd_ready()?;
        let path = path.trim();
        if path.is_empty() {
            return Err("请先选择文件".into());
        }
        self.machine.send(&sd::select_file(path), false);
        self.machine.send(sd::START_PRINT, true);
        self.drain_after_action();
        self.status_text = format!("SD 卡打印：{path}");
        Ok(())
    }

    /// 「删除文件」：`M30 <路径>`；固件回 `File deleted` 时从文件树摘掉。
    pub fn sd_delete(&mut self, path: &str) -> Result<(), String> {
        self.sd_ready()?;
        let path = path.trim();
        if path.is_empty() {
            return Err("请先选择文件".into());
        }
        self.machine.send(&sd::delete_file(path), true);
        self.drain_after_action();
        Ok(())
    }

    /// 「保存到SD卡」/「保存全部页面」：按顺序一页一个文件，逐行等应答写进 SD 卡。
    pub fn sd_upload(&mut self, jobs: Vec<(String, String)>) -> Result<(), String> {
        self.sd_ready()?;
        if jobs.is_empty() {
            return Err("没有路径，请先生成路径。".into());
        }
        self.sd_upload_total = jobs.len();
        self.sd_upload_index = 0;
        self.sd_upload_queue = jobs.into();
        self.start_next_sd_upload();
        Ok(())
    }

    /// 取消上传：剩下的页不再传，正在写的文件补 `M29` 关闭（内容不完整）。
    pub fn sd_cancel_upload(&mut self) {
        if self.sd_uploading() {
            self.reset_sd_upload("已取消，正在写的文件内容不完整");
            self.push_log("[SD卡] 已取消保存".into());
        }
    }

    fn reset_sd_upload(&mut self, text: &str) {
        self.sd_upload_queue.clear();
        self.sd_upload_total = 0;
        self.sd_upload_index = 0;
        if self.machine.cancel_sd_upload() {
            for ev in self.machine.take_events() {
                if let Event::Log(s) = ev {
                    self.push_log(s);
                }
            }
        }
        self.sd_upload_text = text.into();
    }

    fn start_next_sd_upload(&mut self) {
        let Some((name, gcode)) = self.sd_upload_queue.pop_front() else { return };
        self.sd_upload_index += 1;
        self.sd_upload_text = format!("正在保存{} / {}（{name}.gco）", self.sd_upload_index, self.sd_upload_total);
        if !self.machine.start_sd_upload(&name, &gcode, now_ms()) {
            self.reset_sd_upload("写字机当前状态不能保存到 SD 卡");
            return;
        }
        let evs = self.machine.take_events();
        self.absorb_events(evs);
    }

    /// 一个文件传完：还有页就接着传，否则提示完成并重新读取文件列表。
    fn advance_sd_upload(&mut self) {
        if !self.sd_upload_queue.is_empty() {
            self.start_next_sd_upload();
            return;
        }
        let total = self.sd_upload_total;
        self.sd_upload_total = 0;
        self.sd_upload_index = 0;
        self.sd_upload_text = if total > 1 { format!("保存完成！共 {total} 个文件") } else { "保存完成！".into() };
        self.push_log(format!("[SD卡] {}", self.sd_upload_text));
        if self.sd_ready().is_ok() {
            self.sd_tree.clear();
            self.machine.send(sd::LIST, true);
        }
    }

    pub fn sd_snapshot(&self, dir: &str) -> SdSnapshot {
        SdSnapshot {
            is_marlin: self.machine.controller.dialect == SerialDialect::Marlin,
            connected: self.machine.port.is_open(),
            entries: self.sd_tree.list(dir).map(|v| {
                v.into_iter()
                    .map(|e| SdEntryView { name: e.name, is_dir: e.is_dir, size: e.size, path: e.path })
                    .collect()
            }),
            file_count: self.sd_tree.file_count(),
            uploading: self.sd_uploading(),
            upload_pct: self.machine.sd_upload_progress().map_or(0.0, |p| (p * 100.0).clamp(0.0, 100.0)),
            upload_text: self.sd_upload_text.clone(),
        }
    }

    pub fn drain_after_action(&mut self) {
        let evs = self.machine.take_events();
        self.absorb_events(evs);
    }

    /// 是否正在书写（含 K_AT 等待换纸），与 [`Self::snapshot`] 的 `is_streaming` 口径一致。
    pub fn snapshot_is_streaming(&self) -> bool {
        self.machine.streamer.is_running() || self.pending_kat_gcode.is_some()
    }

    /// 正在书写、队列运行 / 等换纸、SD 卡保存或写固件参数时返回原因，这时不能换机器或导入设置。
    pub fn busy_reason(&self) -> Option<&'static str> {
        if self.snapshot_is_streaming() || self.queue_running || self.waiting_paper_change {
            Some("正在书写")
        } else if self.sd_uploading() {
            Some("正在保存文件到 SD 卡")
        } else if self.machine.params_writing() {
            Some("正在写入固件参数")
        } else {
            None
        }
    }

    pub fn snapshot(&mut self) -> TelemetrySnapshot {
        let now = now_ms();
        let running = self.machine.streamer.is_running() || self.pending_kat_gcode.is_some();
        let paused = self.machine.streamer.is_paused()
            || (self.pending_kat_gcode.is_some() && self.pause_after_paper_ready);
        let pay_total = self.machine.streamer.payload_line_count();
        let total = if let Some(ref kat_gc) = self.pending_kat_gcode {
            kat_gc.lines().filter(|l| !l.trim().is_empty()).count()
        } else if pay_total > 0 {
            pay_total
        } else {
            self.machine.streamer.lines().len()
        };
        let queued = self.machine.streamer.queued();
        let pct = if self.machine.streamer.is_running() && total > 0 {
            (self.machine.streamer.progress() * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        let elapsed_sec = if self.machine.streamer.is_running() {
            self.machine.streamer.elapsed_ms(now) / 1000
        } else if running {
            self.stream_started_ms.map_or(0, |st| ((now - st).max(0)) / 1000)
        } else {
            0
        };
        let eta_total_sec = if self.machine.streamer.is_running() { (self.machine.streamer.eta_ms(now).max(0)) / 1000 } else { 0 };
        let queue_views: Vec<QueueItemView> = self
            .queue
            .iter()
            .map(|it| QueueItemView {
                id: it.id,
                label: it.label.clone(),
                file: it.file.clone(),
                num: it.num,
                total_num: it.total_num,
                status: it.status,
            })
            .collect();
        let acked = if running {
            self.acked_line.max(self.machine.stream_done_line())
        } else {
            self.acked_line
        };
        let (grbl_pen_up_pos, grbl_pen_down_pos, grbl_eco_servo) = match &self.machine.controller.firmware {
            FirmwareSettings::Grbl(gs) if !gs.kv.is_empty() => (
                Some(gs.pen_up_pos),
                Some(gs.pen_down_pos),
                Some(gs.eco_servo),
            ),
            _ => (None, None, None),
        };
        TelemetrySnapshot {
            connected: self.machine.controller.is_connected() || (self.machine.port.is_open() && self.machine.controller.dialect == SerialDialect::Ebb),
            port_open: self.machine.port.is_open(),
            port_name: self.port_name.clone(),
            baud: self.baud,
            status_text: self.status_text.clone(),
            is_streaming: running,
            is_paused: paused,
            progress_pct: pct,
            total_lines: total,
            queued_lines: queued,
            elapsed_sec,
            eta_total_sec,
            logs: self.logs.iter().cloned().collect(),
            last_alert: self.last_alert.take(),
            stream_run_id: self.stream_run_id,
            acked_line: acked,
            just_completed: std::mem::take(&mut self.completed_notice),
            grbl_locked_bachin: self.machine.grbl_locked_bachin(),
            firmware_version: if self.machine.controller.is_connected() {
                self.machine.controller.version().map(str::to_string)
            } else {
                None
            },
            grbl_pen_up_pos,
            grbl_pen_down_pos,
            grbl_eco_servo,
            queue: queue_views,
            queue_running: self.queue_running,
            waiting_paper_change: self.waiting_paper_change,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bh_config::model::{MachineData, MachineType};
    use bh_config::DefaultConfig;

    fn test_profile(kind: MachineType) -> MachineProfileConfig {
        let d = DefaultConfig::default();
        let m = MachineData {
            name: Some(format!("测试_{kind:?}")),
            kind: Some(kind),
            is_default: true,
            extra: Default::default(),
        };
        MachineProfileConfig::defaults(&d, m)
    }

    #[test]
    fn never_opens_port_until_explicit_mock_connect() {
        let profile = test_profile(MachineType::Grbl);
        let mut mgr = SerialManager::new(&profile);
        let snap0 = mgr.snapshot();
        assert!(!snap0.port_open);
        assert!(!snap0.connected);
        assert_eq!(snap0.status_text, "未连接");
        assert!(mgr.start_stream("G1 X10 Y10 F1000\n").is_err());
    }

    /// Grbl 开着状态轮询时，状态报告不是 Idle 就拒绝开始书写；Idle 时放行；连上后遥测带固件版本。
    #[test]
    fn grbl_start_requires_idle_when_status_polling_and_reports_version() {
        let mut profile = test_profile(MachineType::Grbl);
        profile.settings.update_status = true;
        let mut mgr = SerialManager::new(&profile);
        mgr.connect(MOCK_PORT_LABEL, 115200).expect("MOCK connect");
        for _ in 0..5 {
            mgr.tick();
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        let snap = mgr.snapshot();
        assert!(snap.connected);
        assert!(snap.firmware_version.as_deref().is_some_and(|v| !v.is_empty()), "应带固件版本：{:?}", snap.firmware_version);

        let c = &mut mgr.machine.controller;
        c.handle_line(&mut mgr.machine.port, "<Alarm|MPos:0.000,0.000,0.000|FS:0,0>");
        let err = mgr.start_stream("G1 X10 Y10 F1000\n").unwrap_err();
        assert_eq!(err, "当前机器不在空闲状态！");
        assert!(!mgr.snapshot().is_streaming);
        // 书写队列同样要过空闲检查
        mgr.queue_add_items(vec![("第1页".into(), None, "G1 X10 Y10 F1000\n".into(), 1)]);
        assert_eq!(mgr.queue_start().unwrap_err(), "当前机器不在空闲状态！");
        assert!(!mgr.snapshot().is_streaming);
        mgr.queue.clear();

        let c = &mut mgr.machine.controller;
        c.handle_line(&mut mgr.machine.port, "<Idle|MPos:0.000,0.000,0.000|FS:0,0>");
        mgr.start_stream("G1 X10 Y10 F1000\n").expect("Idle 时应能开始");
        assert!(mgr.snapshot().is_streaming);
    }

    #[test]
    fn mock_grbl_marlin_ebb_handshake_jog_and_stream_complete() {
        for kind in [MachineType::Grbl, MachineType::Marlin, MachineType::KAt, MachineType::Ebb] {
            let profile = test_profile(kind);
            let mut mgr = SerialManager::new(&profile);
            mgr.connect(MOCK_PORT_LABEL, 115200).expect("MOCK connect");
            for _ in 0..5 {
                mgr.tick();
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            let snap_conn = mgr.snapshot();
            assert!(snap_conn.port_open, "{kind:?} port should be open");
            assert!(snap_conn.connected, "{kind:?} should complete mock handshake");

            // 点动与抬落笔演练（全程仅在内存 SimTransport 内）
            let _ = mgr.machine.jog(2.0, -1.5, 0.0, 2000.0);
            mgr.machine.pen(true);
            mgr.machine.pen(false);
            mgr.drain_after_action();

            // G-code 流式发送、暂停恢复与完成（K_AT 自动经过 M998 -> paper ready -> N 行号流式）
            let sample = "M3S0\nG0 X0 Y0\nM3S1000\nG1 X10 Y5 F1500\nG1 X20 Y10 F1500\nM5\n";
            mgr.start_stream(sample).expect("start_stream");
            assert!(mgr.snapshot().is_streaming);
            if kind == MachineType::KAt {
                mgr.tick();
            }

            mgr.toggle_pause();
            assert!(mgr.snapshot().is_paused);
            mgr.toggle_pause();
            assert!(!mgr.snapshot().is_paused);

            for _ in 0..35 {
                std::thread::sleep(std::time::Duration::from_millis(15));
                mgr.tick();
                if !mgr.snapshot().is_streaming {
                    break;
                }
            }
            let snap_done = mgr.snapshot();
            assert!(!snap_done.is_streaming, "{kind:?} stream should finish");
            assert_eq!(snap_done.status_text, "书写完成");

            mgr.disconnect();
            assert!(!mgr.snapshot().port_open);
        }
    }

    fn tick_until(mgr: &mut SerialManager, mut done: impl FnMut(&mut SerialManager) -> bool) -> bool {
        for _ in 0..200 {
            mgr.tick();
            if done(mgr) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn mock_marlin_sd_list_upload_delete_and_guards() {
        let mut mgr = SerialManager::new(&test_profile(MachineType::Marlin));
        assert!(mgr.sd_refresh().is_err(), "未连接时不能读 SD 卡");
        mgr.connect(MOCK_PORT_LABEL, 115200).expect("MOCK connect");
        assert!(tick_until(&mut mgr, |m| m.snapshot().connected));

        // 读取SD卡
        mgr.sd_refresh().expect("refresh");
        assert!(tick_until(&mut mgr, |m| m.sd_snapshot("").file_count == 2));
        let root = mgr.sd_snapshot("").entries.unwrap();
        assert_eq!(root.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["JOBS", "DEMO.GCO"]);

        // 保存全部页面：两个文件依次写入，写完自动重新读列表
        let jobs = vec![
            ("page_1".to_string(), "G0 X0 Y0\nG1 X10 Y10 F1000\n".to_string()),
            ("page_2".to_string(), "G0 X5 Y5\n".to_string()),
        ];
        mgr.sd_upload(jobs).expect("upload");
        assert!(mgr.sd_snapshot("").uploading);
        assert!(mgr.start_stream("G0 X1\n").is_err(), "上传中不能开始书写");
        assert!(mgr.sd_refresh().is_err(), "上传中不能读列表");
        assert!(tick_until(&mut mgr, |m| !m.sd_snapshot("").uploading));
        assert_eq!(mgr.sd_snapshot("").upload_text, "保存完成！共 2 个文件");
        assert!(tick_until(&mut mgr, |m| m.sd_snapshot("").file_count == 4));
        let names: Vec<String> = mgr.sd_snapshot("").entries.unwrap().into_iter().map(|e| e.name).collect();
        assert!(names.contains(&"PAGE_1.GCO".to_string()) && names.contains(&"PAGE_2.GCO".to_string()), "{names:?}");

        // 删除文件
        mgr.sd_delete("DEMO.GCO").expect("delete");
        assert!(tick_until(&mut mgr, |m| m.sd_snapshot("").file_count == 3));

        // 打印选中文件：M23 + M24
        mgr.sd_print("JOBS/LETTER.GCO").expect("print");
        assert!(mgr.logs.iter().any(|l| l.contains("M23 JOBS/LETTER.GCO")));
        assert!(mgr.logs.iter().any(|l| l.contains("M24")));

        // 中途取消：补 M29，状态复位
        mgr.sd_upload(vec![("big".into(), "G1 X1\n".repeat(200))]).expect("upload big");
        mgr.tick();
        mgr.sd_cancel_upload();
        let snap = mgr.sd_snapshot("");
        assert!(!snap.uploading);
        assert!(snap.upload_text.starts_with("已取消"));
        assert!(mgr.logs.iter().any(|l| l.contains("M29")));
        mgr.disconnect();
    }

    #[test]
    fn sd_rejected_on_non_marlin() {
        let mut mgr = SerialManager::new(&test_profile(MachineType::Grbl));
        mgr.connect(MOCK_PORT_LABEL, 115200).expect("MOCK connect");
        assert!(mgr.sd_refresh().unwrap_err().contains("Marlin"));
        assert!(mgr.sd_upload(vec![("a".into(), "G0 X1\n".into())]).is_err());
        assert!(!mgr.sd_snapshot("").is_marlin);
        mgr.disconnect();
    }

    #[test]
    fn mock_grbl_and_marlin_firmware_params_roundtrip() {
        // Grbl：连上会自动读一次 $$；应用只写变化项；再读回来是新值
        let mut g = SerialManager::new(&test_profile(MachineType::Grbl));
        assert!(g.fw_read().is_err(), "未连接");
        g.connect(MOCK_PORT_LABEL, 115200).expect("MOCK connect");
        assert!(tick_until(&mut g, |m| m.fw_snapshot().grbl.len() == 34));
        let snap = g.fw_snapshot();
        assert_eq!(snap.dialect, "Grbl");
        let p110 = snap.grbl.iter().find(|p| p.id == 110).unwrap();
        assert_eq!((p110.value, p110.name.as_str(), p110.unit.as_str()), (5000.0, "X轴最大速度", "毫米/分钟"));
        let n = g.fw_write_grbl(&[(110, 4200.0), (111, 5000.0), (31, 3.0)]).unwrap();
        assert_eq!(n, 2, "$111 没变不写");
        assert!(g.start_stream("G0 X1\n").is_err(), "写参数时不能开始书写");
        assert!(tick_until(&mut g, |m| !m.fw_snapshot().writing));
        g.fw_read().unwrap();
        assert!(tick_until(&mut g, |m| !m.fw_snapshot().reading && m.fw_snapshot().grbl.len() == 34));
        let snap = g.fw_snapshot();
        assert_eq!(snap.grbl.iter().find(|p| p.id == 110).unwrap().value, 4200.0);
        assert_eq!(snap.grbl.iter().find(|p| p.id == 31).unwrap().value, 3.0);
        assert!(g.fw_factory_reset().is_err(), "Grbl 没有恢复出厂");
        g.disconnect();

        // Marlin：M501 读回三组，保存只发变化组 + M500，恢复出厂后读回默认
        let mut m = SerialManager::new(&test_profile(MachineType::Marlin));
        m.connect(MOCK_PORT_LABEL, 115200).expect("MOCK connect");
        assert!(tick_until(&mut m, |x| x.snapshot().connected));
        assert_eq!(m.fw_snapshot().marlin_rev, 0);
        m.fw_read().unwrap();
        assert!(tick_until(&mut m, |x| x.fw_snapshot().marlin_rev >= 3));
        let params = m.fw_snapshot().marlin.unwrap();
        assert_eq!(params[0], [80.0, 80.0, 400.0, 93.0]);
        let mut changed = params;
        changed[2][0] = 2500.0;
        assert_eq!(m.fw_write_marlin(changed).unwrap(), 2, "M201 + M500");
        assert!(tick_until(&mut m, |x| !x.fw_snapshot().writing));
        assert!(m.logs.iter().any(|l| l.contains("M201 X2500.0 Y3000.0 Z100.0 E10000.0")));
        m.fw_read().unwrap();
        assert!(tick_until(&mut m, |x| x.fw_snapshot().marlin.unwrap()[2][0] == 2500.0));
        m.fw_factory_reset().unwrap();
        assert!(tick_until(&mut m, |x| x.fw_snapshot().marlin.unwrap()[2][0] == 3000.0));
        m.disconnect();
    }

    #[test]
    fn queue_kat_auto_advances_multi_copy_and_persists_cache() {
        let tmp = std::env::temp_dir().join(format!("bh_kat_queue_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let cache_file = tmp.join("KAT_files_chache.json");

        let mut mgr = SerialManager::new(&test_profile(MachineType::KAt));
        mgr.bind_queue_cache(cache_file.clone());
        mgr.connect(MOCK_PORT_LABEL, 115200).expect("MOCK K_AT connect");
        assert!(tick_until(&mut mgr, |m| m.snapshot().connected));

        mgr.queue_add_items(vec![
            ("任务甲".into(), None, "G0 X0 Y0\nG1 X5 Y5 F1200\n".into(), 2),
            ("任务乙".into(), None, "G0 X2 Y2\nG1 X8 Y8 F1200\n".into(), 1),
        ]);
        assert!(cache_file.is_file(), "加入未完成任务后应写入 KAT_files_chache.json");

        // 验证重启恢复能力
        let mut restored = SerialManager::new(&test_profile(MachineType::KAt));
        restored.bind_queue_cache(cache_file.clone());
        assert_eq!(restored.snapshot().queue.len(), 2);
        assert_eq!(restored.snapshot().queue[0].total_num, 2);

        mgr.queue_start().expect("queue_start");
        assert!(tick_until(&mut mgr, |m| !m.queue_running && !m.machine.streamer.is_running() && m.pending_kat_gcode.is_none()));
        let snap = mgr.snapshot();
        assert!(snap.just_completed);
        assert_eq!(snap.status_text, "书写完成");
        assert!(snap.queue.iter().all(|it| it.num == 0 && it.status == QueueStatus::Finished));
        assert!(!cache_file.exists(), "全部队列份数完成后应清理断点缓存文件");

        mgr.disconnect();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn queue_grbl_waits_for_paper_change_and_clear_console_works() {
        let mut mgr = SerialManager::new(&test_profile(MachineType::Grbl));
        mgr.connect(MOCK_PORT_LABEL, 115200).expect("MOCK Grbl connect");
        assert!(tick_until(&mut mgr, |m| m.snapshot().connected));

        mgr.queue_add_items(vec![
            ("第1页".into(), None, "M3S0\nG0 X0 Y0\nM3S1000\nG1 X4 Y4 F1500\nM5\n".into(), 1),
            ("第2页".into(), None, "M3S0\nG0 X1 Y1\nM3S1000\nG1 X6 Y6 F1500\nM5\n".into(), 1),
        ]);
        mgr.queue_start().expect("queue_start");
        assert!(tick_until(&mut mgr, |m| m.waiting_paper_change));

        let mid = mgr.snapshot();
        assert!(mid.queue_running);
        assert!(mid.waiting_paper_change);
        assert_eq!(mid.status_text, "请换纸后点击继续");
        assert_eq!(mid.queue[0].status, QueueStatus::Finished);
        assert_eq!(mid.queue[1].status, QueueStatus::Wait);

        mgr.queue_continue_after_paper_change().expect("continue after paper change");
        assert!(tick_until(&mut mgr, |m| !m.queue_running && !m.machine.streamer.is_running()));
        let end = mgr.snapshot();
        assert!(end.just_completed);
        assert!(!end.logs.is_empty());

        mgr.clear_console();
        assert!(mgr.snapshot().logs.is_empty(), "clear_console 应清空串口监控日志");
        mgr.disconnect();
    }

    #[test]
    fn gson_queue_cache_kat_payload_lines_and_paper_change_guards_work() {
        let tmp = std::env::temp_dir().join(format!("bh_gson_kat_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let gc_file = tmp.join("job1.gcode");
        std::fs::write(&gc_file, "G0 X0 Y0\nG1 X10 Y10 F1200\n").unwrap();
        let cache_file = tmp.join("KAT_files_chache.json");
        let gson_json = serde_json::json!([
            {
                "file": { "path": gc_file.display().to_string() },
                "num": 2,
                "totalNum": 3,
                "status": "Drawing"
            }
        ]);
        std::fs::write(&cache_file, serde_json::to_string(&gson_json).unwrap()).unwrap();

        let mut kat = SerialManager::new(&test_profile(MachineType::KAt));
        kat.bind_queue_cache(cache_file.clone());
        assert_eq!(kat.snapshot().queue.len(), 1);
        assert_eq!(kat.snapshot().queue[0].status, QueueStatus::Wait, "重启恢复应将 Drawing 归一化为 Wait");
        assert_eq!(kat.snapshot().queue[0].num, 2);

        kat.connect(MOCK_PORT_LABEL, 115200).expect("MOCK K_AT connect");
        assert!(tick_until(&mut kat, |m| m.snapshot().connected));

        // 发起单次 K_AT 书写（自动前置 G92 共 3 行有效载荷）并在进纸阶段立即点击暂停，进纸完成后应停在已暂停状态且总行数不含 M110 N0（非 4）
        kat.start_stream("G0 X1 Y1\nG1 X5 Y5 F1200\n").expect("start kat stream");
        assert_eq!(kat.snapshot().total_lines, 3);
        kat.toggle_pause();
        assert!(kat.snapshot().is_paused);
        assert!(tick_until(&mut kat, |m| m.pending_kat_gcode.is_none() && m.machine.streamer.is_paused()));
        assert_eq!(kat.machine.streamer.lines().len(), 4, "底层含 M110 N0 共 4 行");
        assert_eq!(kat.snapshot().total_lines, 3, "对外有效载荷行数保持为 3 行");
        kat.toggle_pause();
        assert!(tick_until(&mut kat, |m| !m.machine.streamer.is_running() && m.pending_kat_gcode.is_none()));
        assert_eq!(kat.acked_line, 3, "完成后 acked_line 应精确等于有效载荷行数 3 而非 4");
        kat.disconnect();

        // Grbl 换纸等待期间禁止穿插手工 start_stream，断连后自动复位队列状态
        let mut grbl = SerialManager::new(&test_profile(MachineType::Grbl));
        grbl.bind_queue_cache(cache_file.clone());
        grbl.connect(MOCK_PORT_LABEL, 115200).expect("MOCK Grbl connect");
        assert!(tick_until(&mut grbl, |m| m.snapshot().connected));
        grbl.queue_start().expect("queue_start");
        assert!(tick_until(&mut grbl, |m| m.waiting_paper_change));
        assert!(grbl.start_stream("G0 X0 Y0\n").is_err(), "换纸等待中不能直接覆盖启动新流");
        grbl.disconnect();
        assert!(!grbl.queue_running && !grbl.waiting_paper_change);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn round5_queue_set_copies_all_cache_external_files_and_flow_stop() {
        let tmp = std::env::temp_dir().join(format!("bh_r5_ser_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let cache_file = tmp.join("KAT_files_chache.json");

        let mut mgr = SerialManager::new(&test_profile(MachineType::KAt));
        mgr.bind_queue_cache(cache_file.clone());
        mgr.queue_add_items(vec![
            ("页1".into(), None, "G0 X1Y1\nG1 X5Y5 F1200\n".into(), 1),
            ("页2".into(), None, "G0 X2Y2\nG1 X6Y6 F1200\n".into(), 1),
        ]);

        // ids 为空时应将所有非书写中条目设为指定份数
        mgr.queue_set_copies(&[], 4);
        let snap = mgr.snapshot();
        assert_eq!(snap.queue.len(), 2);
        assert!(snap.queue.iter().all(|it| it.num == 4 && it.total_num == 4));

        // 队列缓存 JSON 应写外部 `缓存的页面/queue_*.gcode` 路径而非内联大段 G-code
        let cache_txt = std::fs::read_to_string(&cache_file).unwrap();
        assert!(cache_txt.contains("缓存的页面"), "缓存应指向外部 缓存的页面 目录: {cache_txt}");
        assert!(!cache_txt.contains("G1 X5Y5"), "JSON 中不应内联原始 G-code 字符串");

        // stop_stream 走流控 stop() 并正常终止任务
        mgr.connect(MOCK_PORT_LABEL, 115200).expect("MOCK connect");
        assert!(tick_until(&mut mgr, |m| m.snapshot().connected));
        let long_job: String = (0..30).map(|i| format!("G1 X{i}Y{i} F1500\n")).collect();
        mgr.start_stream(&long_job).expect("start_stream");
        mgr.stop_stream();
        assert!(!mgr.snapshot().is_streaming);
        mgr.disconnect();

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
