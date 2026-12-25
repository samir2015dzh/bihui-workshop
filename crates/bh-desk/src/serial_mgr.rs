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
use std::path::{Path, PathBuf};

use crate::porting_ext::StreamTraceContext;
use crate::resume::{self, Job, ResumeBrief, Store};
use crate::tempo::{self, Ratio, Tempo};

#[path = "accel.rs"]
mod accel;

pub const MOCK_PORT_LABEL: &str = "MOCK (无串口模拟演练)";

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// 内存模拟固件：收到复位 `0x18` 或 `M115` 回版本号，收到常规指令按固定节拍回 `ok`，收到 `?` 回 `<Idle|MPos:0.000,0.000,0.000>`。
pub struct SimTransport {
    pub open: bool,
    pub dialect: SerialDialect,
    pub rx_buf: VecDeque<u8>,
    pub pending_oks: VecDeque<i64>,
    pub line_acc: Vec<u8>,
    /// Marlin 模拟 SD 卡：文件路径与字节数。
    pub sd_files: Vec<(String, u64)>,
    /// `M28` 打开的写入文件（名字、已写字节数）。
    pub sd_writing: Option<(String, u64)>,
    /// Grbl 模拟 EEPROM：`$N` → 值的原文。
    pub grbl_kv: Vec<(i32, String)>,
    /// Marlin 模拟 EEPROM：每毫米步数、最大速度、加速度（XYZE）。
    pub marlin_params: [[f32; 4]; 3],
    /// Grbl 实时进给倍率（%）。
    pub feed_ov: i64,
    /// 点动走到什么时候（毫秒时刻）。没走完以前和真机一样，别的指令一律回 `error:9`。
    pub jog_until: i64,
    /// 要吞掉几个 `ok`（测试丢应答用）。
    pub swallow: usize,
}

/// 点动 `$J=…X..Y..F..` 要走多久（毫秒）。
fn jog_ms(line: &str) -> i64 {
    let num = |c: char| -> f32 {
        let Some(i) = line.find(c) else { return 0.0 };
        let r = &line[i + 1..];
        r[..r.find(|x: char| !(x.is_ascii_digit() || matches!(x, '.' | '-'))).unwrap_or(r.len())].parse().unwrap_or(0.0)
    };
    (num('X').hypot(num('Y')).max(num('Z').abs()) / num('F').max(1.0) * 60_000.0) as i64
}

pub const SIM_GRBL_DEFAULTS: &[(i32, &str)] = &[
    (0, "10"), (1, "25"), (2, "0"), (3, "0"), (4, "0"), (5, "0"), (6, "0"), (10, "1"), (11, "0.010"),
    (12, "0.002"), (13, "0"), (20, "0"), (21, "0"), (22, "0"), (23, "0"), (24, "25.000"), (25, "500.000"),
    (26, "250"), (27, "1.000"), (30, "1000"), (31, "0"), (32, "0"), (100, "80.000"), (101, "80.000"),
    (102, "250.000"), (110, "5000.000"), (111, "5000.000"), (112, "500.000"), (120, "500.000"),
    (121, "500.000"), (122, "10.000"), (130, "300.000"), (131, "300.000"), (132, "50.000"),
];
pub const SIM_MARLIN_DEFAULTS: [[f32; 4]; 3] = [[80.0, 80.0, 400.0, 93.0], [500.0, 500.0, 5.0, 25.0], [3000.0, 3000.0, 100.0, 10000.0]];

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
            feed_ov: 100,
            jog_until: 0,
            swallow: 0,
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
                    self.jog_until = 0;
                    self.push_reply("\r\nGrbl 1.1h ['$' for help]\r\n");
                }
                continue;
            }
            if self.dialect == SerialDialect::Grbl && b >= 0x80 {
                match b {
                    0x90 => self.feed_ov = 100,
                    0x91 => self.feed_ov += 10,
                    0x92 => self.feed_ov -= 10,
                    0x93 => self.feed_ov += 1,
                    0x94 => self.feed_ov -= 1,
                    _ => {}
                }
                self.feed_ov = self.feed_ov.clamp(10, 200);
                continue;
            }
            if b == b'?' && self.dialect == SerialDialect::Grbl {
                let st = match () {
                    () if t < self.jog_until => "Jog",
                    () if !self.pending_oks.is_empty() => "Run",
                    () => "Idle",
                };
                self.push_reply(&format!("<{st}|MPos:0.000,0.000,0.000|FS:0,0>\r\n"));
                continue;
            }
            if b == b'\n' {
                let line = String::from_utf8_lossy(&self.line_acc).trim().to_string();
                self.line_acc.clear();
                if line.is_empty() {
                    continue;
                }
                if self.dialect == SerialDialect::Grbl && line.starts_with("$J=") {
                    self.jog_until = self.jog_until.max(t) + jog_ms(&line);
                    self.push_reply("ok\r\n");
                    continue;
                }
                if self.dialect == SerialDialect::Grbl && t < self.jog_until && line != "$X" {
                    self.push_reply("error:9\r\n");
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
                    let due = self.pending_oks.back().copied().unwrap_or(t).max(t) + 1200 / self.feed_ov;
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
                if self.swallow > 0 {
                    self.swallow -= 1;
                    continue;
                }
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
    /// 生成时用的快慢档。
    #[serde(default)]
    pub tempo: Ratio,
    /// 程序自己存在「缓存的页面」里的那份，已经写好、内容就是 `gcode`。
    #[serde(skip)]
    pub cached: Option<PathBuf>,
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
    /// Grbl 读回来的最高速度、加速度，算预计用时用。
    #[serde(skip)]
    pub motion: Option<tempo::Motion>,
    pub logs: Vec<String>,
    pub last_alert: Option<String>,
    /// 这条提醒要人马上处理，界面用弹窗显示。
    pub alert_stop: bool,
    /// 写字机正在自己从 SD 卡打印。
    pub sd_printing: bool,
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
    /// 有写到一半的内容可以接着写。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume: Option<ResumeBrief>,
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
    pub pending_kat_gcode: Option<String>,
    pub pause_after_paper_ready: bool,
    pub last_status_poll_ms: i64,
    pub last_timer_ms: i64,
    /// SD 卡文件树（`M20` 读回来的）。
    pub sd_tree: SdTree,
    /// 「保存到SD卡」还没开始的页（文件名、G-code）。
    pub sd_upload_queue: VecDeque<(String, String)>,
    pub sd_upload_total: usize,
    pub sd_upload_index: usize,
    /// 上传状态文字。
    pub sd_upload_text: String,
    /// Marlin `echo:M92/M203/M201` 读回次数（界面据此判断参数是否来自机器）。
    pub marlin_params_rev: u64,
    /// 写字机正在自己从 SD 卡读着写（`M24` 之后，到 `Done printing file` 或停止为止）：这时电脑这边不能再发书写、点动。
    pub sd_printing: bool,
    /// 写完要自动休眠（Grbl `$SLP`）：最后一个 ok 只说明最后一行进了规划区，机器还在走，等它停下（Idle）再发。
    sleep_pending: Option<i64>,
    /// 最近一次 ALARM 的时间：紧跟着的「报警锁定」报错不盖掉警报说明。
    alarm_at: i64,
    /// 写的时候改了机器设置：笔怎么抬落、单步这些等这一页写完再换（写到一半换，暂停插的抬笔按新方式发、单步一换在途行就溢出）。
    deferred_profile: Option<Box<MachineProfileConfig>>,
    /// Grbl 急停发了软复位：等它重新打出横幅，解锁（`$X`）再抬笔。
    reset_recover: bool,
    /// 急停的复位是什么时候发的：一直等不到横幅，机器就是没反应。
    reset_at: i64,
    /// 最近一条提醒要人马上处理（报警、重启、断线、报错暂停）：弹窗，不用几秒就消失的提示条。
    alert_stop: bool,
    /// 当前流式发送批次编号与已确认行号（供画布实时上色与路径查看器对齐）。
    pub stream_run_id: u64,
    pub acked_line: usize,
    pub active_stream_gcode: String,
    pub active_trace_ctx: StreamTraceContext,
    pub completed_notice: bool,
    /// 多页/多文件书写队列（兼容 K_AT 自动换纸连写与普通机型页间换纸暂停）。
    pub queue: Vec<QueueItem>,
    pub next_queue_id: u64,
    pub queue_running: bool,
    pub waiting_paper_change: bool,
    pub queue_cache_path: Option<PathBuf>,
    /// 队列上次没存进硬盘（已经提醒过了）。
    queue_unsaved: bool,
    /// 当前快慢档，和正在写的这一页生成时用的档。
    pub tempo: Ratio,
    pub baked: Ratio,
    /// 正在写或写到一半的任务。
    pub job: Option<Job>,
    pub store: Option<Store>,
    /// 这一页动过 Grbl 实时倍率，写完要还原。
    overridden: bool,
    /// 写完、停下以后机器还在走回原点：等它停稳再还原倍率，不然「静音」的最后一下是全速的。最多等到这个时刻。
    settle: Option<i64>,
    accel: accel::Accel,
    /// Grbl 发过 `$J=` 点动，还没确认停稳。
    jog: Option<Jog>,
    /// 急停过几次：等点动停稳的时候按了急停，后面的动作就不做了。
    stops: u32,
    hush: Hush,
}

/// 点动没走完之前 Grbl 什么都不收（`error:9`），却马上回 ok：得问状态才知道停没停。
#[derive(Debug, Clone, Copy)]
struct Jog {
    sent: i64,
    asked: Option<i64>,
    idle: bool,
}

/// 盯着机器有没有丢了应答。
#[derive(Debug)]
struct Hush {
    /// 多久没动静算没应答（毫秒）。
    patience: i64,
    /// 最近一次知道它还在走。
    alive: i64,
    /// 自己问的状态还没回来：不拿来改状态文字。
    asked: bool,
    /// 已经提醒过的那一次（从什么时候起没动静）。
    said: i64,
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

pub fn build_serial_parts(profile: &MachineProfileConfig) -> (SerialDialect, AppSettings, FirmwareSettings) {
    let profile = &*tempo::effective(profile);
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
            sd_printing: false,
            sleep_pending: None,
            alarm_at: i64::MIN / 2,
            deferred_profile: None,
            reset_recover: false,
            reset_at: 0,
            alert_stop: false,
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
            queue_unsaved: false,
            tempo: Tempo::of(profile).ratio(),
            baked: Ratio::default(),
            job: None,
            store: None,
            overridden: false,
            settle: None,
            accel: accel::Accel::default(),
            jog: None,
            stops: 0,
            hush: Hush { patience: 10_000, alive: 0, asked: false, said: 0 },
        }
    }

    /// 刚发了一次点动。
    pub(crate) fn note_jog(&mut self) {
        if self.can_override() {
            self.jog = Some(Jog { sent: now_ms(), asked: None, idle: false });
        }
    }

    /// 点动停稳了没有；没停稳就问一次状态。机器不回报就说一声。
    pub(crate) fn jog_settled(&mut self) -> Result<bool, String> {
        self.tick();
        let now = now_ms();
        let Some(mut j) = self.jog else { return Ok(true) };
        if !self.machine.port.is_open() || self.snapshot_is_streaming() {
            // 后面的检查会说清楚
            return Ok(true);
        }
        // `?` 比前面的行先处理：点动那行机器可能还没读到，等一等再问，而且要连着两次都说空闲
        if now - j.sent < 150 {
            return Ok(false);
        }
        match j.asked {
            None => {
                self.machine.controller.forget_status();
                self.hush.asked = true;
                self.machine.port.write_byte(b'?');
                j.asked = Some(now);
            }
            Some(t) => match self.machine.controller.status() {
                None if now - t > 2000 => {
                    j.asked = None;
                    self.jog = Some(j);
                    return Err("刚点动过，写字机没有回报它停下来没有。请看看它有没有在动，稍等再试".into());
                }
                None => {}
                Some("Idle") if j.idle => {
                    self.jog = None;
                    return Ok(true);
                }
                Some("Idle") => (j.asked, j.idle) = (None, true),
                Some(s) if moving(s) => {
                    j.idle = false;
                    if now - t >= 100 {
                        j.asked = None;
                    }
                }
                // 报警、休眠这些：点动已经没了，照旧往下走，由固件的回答说明
                Some(_) => {
                    self.jog = None;
                    return Ok(true);
                }
            },
        }
        self.jog = Some(j);
        Ok(false)
    }

    /// 丢了应答（干扰、接触不良）就没有下一行：笔停在纸上洇墨。写着时提醒，停止以后直接抬笔。
    /// Grbl 能问状态，还在走就不算；别的固件按手上最慢的一行估，再多给一些。
    fn watch_silence(&mut self, now: i64) {
        let s = &self.machine.streamer;
        let (running, paused) = (s.is_running(), s.is_paused());
        let Some((since, slow)) = s.waiting().filter(|_| !paused && !self.sd_uploading() && !(running && self.kind() == MachineType::Ebb)) else {
            self.hush.asked = self.jog.is_some();
            return;
        };
        let mut limit = self.hush.patience;
        if self.kind() == MachineType::Grbl {
            if now - since < limit / 2 {
                self.hush.asked = false;
                return;
            }
            if (self.hush.asked || self.machine.controller.app.update_status) && self.machine.controller.status().is_some_and(moving) {
                self.hush.alive = now;
            }
            self.machine.controller.forget_status();
            self.hush.asked = true;
            self.machine.port.write_byte(b'?');
        } else {
            limit += slow * 3;
        }
        if now - since.max(self.hush.alive) < limit {
            return;
        }
        if !running {
            self.force_pen_up();
            self.lose_position();
            self.status_text = "已终止".into();
            self.warn_stop("写字机没有应答，没等它写完就直接发了抬笔，没有回原点。请看看笔有没有抬起；没抬起就点「急停」。检查数据线，续写前要重新对原点。".into());
        } else if self.hush.said != since {
            self.hush.said = since;
            self.warn_stop("写字机很久没有应答，笔可能停在纸上。请看看它还在不在动：不动了就点「急停」（会马上抬笔），检查数据线后用「断点续写」接着写。".into());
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
            let read = || std::fs::read(&path);
            // 刚开机时可能正被杀毒软件占着，多试几次
            let bytes = (0..5).find_map(|i| {
                std::thread::sleep(std::time::Duration::from_millis(80 * i.min(1)));
                read().ok()
            });
            let Some(bytes) = bytes else {
                self.warn_stop(format!("上次没写完的书写队列读不出来，这次先不用它，也不会动那个文件（{}）。关掉占用它的程序，重开一次试试。", path.display()));
                return;
            };
            {
                let arr = serde_json::from_slice::<Vec<serde_json::Value>>(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes));
                if arr.is_err() {
                    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    let bad = (1..100).map(|i| path.with_file_name(if i == 1 { format!("{name}.bad") } else { format!("{name}.bad{i}") })).find(|p| !p.exists());
                    let kept = bad.filter(|b| std::fs::rename(&path, b).is_ok());
                    let pages = path.parent().map(|p| p.join("缓存的页面")).filter(|p| p.is_dir());
                    let more = pages.as_ref().map_or(String::new(), |p| format!("各页的 G-code 还在 {}，可以从那里重新加进队列。", p.display()));
                    // 里面的页面编号不知道用到哪了，别把还在的页盖掉
                    let used = pages.iter().filter_map(|p| std::fs::read_dir(p).ok()).flatten().flatten();
                    let used = used.filter_map(|e| e.file_name().to_str()?.strip_prefix("queue_")?.strip_suffix(".gcode")?.parse::<u64>().ok()).max().unwrap_or(0);
                    self.next_queue_id = self.next_queue_id.max(used + 1);
                    match kept {
                        Some(b) => self.warn_stop(format!("上次没写完的书写队列存坏了，没能放回来。坏文件留在 {}。{more}", b.display())),
                        None => {
                            self.warn_stop(format!("上次没写完的书写队列存坏了（{}），没能放回来，这次的队列也不存。{more}", path.display()));
                            return;
                        }
                    }
                }
                if let Ok(arr) = arr {
                    let mut restored = Vec::new();
                    // 文件没了、读不出来的那几项
                    let mut missing: Vec<String> = Vec::new();
                    // 程序自己存的页是 `缓存的页面/queue_N.gcode`。编号接着往后排：以前每次重开都从 1 排起，
                    // 新加的页会写进别的页还在用的文件，再重开时那一页就成了新页的内容
                    let pages = path.parent().map(|p| p.join("缓存的页面"));
                    let own = |f: &str| -> Option<u64> {
                        let p = Path::new(f);
                        if p.parent() != pages.as_deref() {
                            return None;
                        }
                        p.file_name()?.to_str()?.strip_prefix("queue_")?.strip_suffix(".gcode")?.parse().ok()
                    };
                    let file_of = |v: &serde_json::Value| -> Option<String> {
                        let x = v.get("file")?;
                        x.as_str().or_else(|| x.get("path").and_then(|p| p.as_str())).map(str::to_string)
                    };
                    let used = arr.iter().filter_map(|v| own(&file_of(v)?)).max().unwrap_or(0);
                    self.next_queue_id = self.next_queue_id.max(used + 1);
                    for v in arr {
                        let file_str = file_of(&v);
                        let gcode = v
                            .get("gcode")
                            .and_then(|x| x.as_str())
                            .map(str::to_string)
                            .or_else(|| file_str.as_ref().and_then(|fp| crate::read_text_lossless(fp).ok()))
                            .unwrap_or_default();
                        if gcode.trim().is_empty() {
                            if let Some(f) = &file_str {
                                missing.push(Path::new(f).file_name().unwrap_or_default().to_string_lossy().into_owned());
                            }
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
                            tempo: v.get("tempo").and_then(|x| serde_json::from_value(x.clone()).ok()).unwrap_or_default(),
                            cached: None,
                        });
                    }
                    if !restored.is_empty() {
                        self.queue = restored;
                    }
                    if !missing.is_empty() {
                        let more = if missing.len() > 3 { "等" } else { "" };
                        self.warn(format!("书写队列里有 {} 项的文件找不到或读不出来，没有放回队列：{}{more}", missing.len(), missing[..missing.len().min(3)].join("、")));
                    }
                }
            }
        }
        self.queue_cache_path = Some(path);
    }

    /// 断点记录放在哪个目录；上次没写完的在这里找回来。
    pub fn bind_resume(&mut self, dir: PathBuf) {
        let s = Store::new(dir);
        self.job = s.load();
        self.store = Some(s);
    }

    fn save_job(&mut self, now: bool) {
        if let (Some(s), Some(j)) = (&mut self.store, &self.job) {
            s.step(j, now);
        }
        if let Some(e) = self.store.as_ref().and_then(Store::failed) {
            self.warn(format!("断点记录存不进硬盘（{e}）。书写不受影响，但这一页中途断电、关程序的话不能接着写。"));
        }
    }

    /// 加一条提醒：前面还有没显示的就接在后面，不顶掉。
    fn warn(&mut self, s: String) {
        self.push_log(format!("[提醒] {s}"));
        self.last_alert = Some(match self.last_alert.take() {
            Some(a) => format!("{a}\n{s}"),
            None => s,
        });
    }

    /// 要人马上处理的提醒：弹窗，也写进日志。
    fn warn_stop(&mut self, s: String) {
        self.warn(s);
        self.alert_stop = true;
    }

    /// 命令窗口、宏里自己发的指令：改了坐标原点的（G92、G10、回零……），断点里记的位置就对不上了。
    pub fn note_manual(&mut self, line: &str) {
        let l = line.split([';', '(']).next().unwrap_or("").to_ascii_uppercase().replace(' ', "");
        let code = |c: &str| l.match_indices(c).any(|(i, _)| !l[i + c.len()..].starts_with(|x: char| x.is_ascii_digit()));
        if ["G92", "G10", "G28", "G53", "G54", "G55", "G56", "G57", "G58", "G59", "M999", "M18", "M84"].into_iter().any(code) || ["$H", "$RST", "$SLP"].iter().any(|c| l.starts_with(c)) {
            self.lose_position();
        }
        if l.starts_with("$J=") {
            self.note_jog();
        }
        if l.contains('Z') && !self.machine.controller.is_pen_line(line) {
            // 自己调过高度：下次设零点照现在的高度算
            self.machine.controller.forget_pen();
        }
    }

    /// 这个任务写完了：清掉断点记录，续写的是队列里的页就从队列里扣一份。
    fn finish_job(&mut self) {
        let Some(j) = self.job.take() else { return };
        if let Some(s) = &self.store {
            s.clear();
        }
        if let (false, Some(l)) = (self.queue_running, j.queue) {
            if let Some(it) = self.queue.iter_mut().find(|it| it.label == l && it.num > 0) {
                it.num -= 1;
                it.status = if it.num == 0 { QueueStatus::Finished } else { QueueStatus::Wait };
                self.persist_queue_cache();
            }
        }
    }

    /// 没在写、又留着没写完的一页：现在开始写新的会把它换掉。
    pub fn resume_left(&self) -> Option<ResumeBrief> {
        let busy = self.machine.streamer.is_running() || self.pending_kat_gcode.is_some() || self.waiting_paper_change;
        self.job.as_ref().filter(|j| !busy && j.worth()).map(|j| ResumeBrief { label: j.label.clone(), pct: (j.acked * 100 / j.total()) as i32 })
    }

    pub fn resume_drop(&mut self) {
        self.job = None;
        if let Some(s) = &self.store {
            s.clear();
        }
    }

    pub(crate) fn lose_position(&mut self) {
        if let Some(j) = &mut self.job {
            j.lost = true;
        }
        self.save_job(true);
    }

    /// 断点任务换成当前快慢档以后的指令，和每一笔的位置。
    fn resume_parts(&self) -> Result<(Job, String, Vec<resume::Stroke>), String> {
        let j = self.job.clone().filter(Job::worth).ok_or("没有写到一半的内容")?;
        let g = self.retime(&j.gcode, j.tempo);
        let all = resume::strokes(&g, j.kind)?;
        Ok((j, g, all))
    }

    fn check_ready(&mut self) -> Result<(), String> {
        if self.machine.params_writing() {
            return Err("正在写入固件参数，请稍候".into());
        }
        self.check_start()
    }

    /// 开始写一页的检查：正在自己改加速度的话不拦，那一页会排着等它改完。
    fn check_start(&mut self) -> Result<(), String> {
        if !self.machine.port.is_open() {
            return Err("请先连接写字机（或选择 MOCK 模拟演练端口点击连接）".into());
        }
        if self.sd_uploading() {
            return Err("正在保存文件到 SD 卡，请等保存完成或先取消".into());
        }
        if self.machine.params_writing() && !self.accel_busy() {
            return Err("正在写入固件参数，请稍候".into());
        }
        if self.machine.controller.is_reading_settings() {
            let pre = self.machine.poll(now_ms());
            self.absorb_events(pre);
        }
        if self.machine.streamer.is_running() || self.pending_kat_gcode.is_some() || self.waiting_paper_change {
            return Err("当前已有正在执行的书写或队列任务，请先终止后再开始新书写".into());
        }
        self.not_winding_down()?;
        if !self.machine.controller.is_connected() {
            return Err("写字机还没完成握手，请稍候再试".into());
        }
        self.check_idle_before_start()
    }

    /// EBB 只认相对步数：从现在的位置走到 `to`。
    fn ebb_to(&self, to: (f64, f64)) -> Option<String> {
        let p = self.machine.controller.ebb_position();
        let (dx, dy) = (to.0 as f32 - p.0 as f32, to.1 as f32 - p.1 as f32);
        (dx != 0.0 || dy != 0.0).then(|| bh_serial::commands::ebb::xm(1, dx, dy, self.machine.controller.app.jog_speed as f32 * self.ebb_steps(), 1, None, None))
    }

    /// 现在的位置设成零点以后，它的坐标是多少（设置里的偏移 X、Y）。EBB 只数步数，没有偏移。
    pub fn zero_offset(&self) -> [f32; 2] {
        let c = &self.machine.controller;
        if c.dialect == SerialDialect::Ebb { [0.0, 0.0] } else { [c.app.offset_x, c.app.offset_y] }
    }

    fn ebb_steps(&self) -> f32 {
        match &self.machine.controller.firmware {
            FirmwareSettings::Ebb(e) => e.mm_to_steps.max(1) as f32,
            _ => 1.0,
        }
    }

    pub fn resume_goto(&mut self, k: usize, zero: bool) -> Result<(), String> {
        self.check_ready()?;
        let (j, _, all) = self.resume_parts()?;
        let s = all.get(k).ok_or("没有这一笔")?;
        if j.lost && !zero {
            return Err("机器重新连接过，已经不知道笔在哪。请先把笔抬离纸面、移到纸的原点上方，再勾选「笔已经抬起」那一项".into());
        }
        // 先设零点再抬笔：靠 Z 轴抬笔的机器，没有零点时抬笔会走错
        if zero {
            // 设零点会把现在的高度当成抬笔高度。这次连接里落下去还没抬的（报警以后），先抬起来再设，
            // 不然下一笔从纸面再往下扎；刚连上、固件重启过的不知道笔在哪，由用户先抬好（界面上要勾）
            if self.machine.controller.pen_known_down() {
                self.machine.pen(true);
                self.zero_xy();
            } else {
                self.machine.set_zero();
            }
            if let Some(j) = &mut self.job {
                j.lost = false;
                j.origin = (0, 0);
            }
        }
        self.machine.pen(true);
        if j.kind == MachineType::Ebb {
            let at = if zero { s.at } else { j.steps_at(s.at) };
            if let Some(l) = self.ebb_to(at) {
                self.machine.send(&l, true);
            }
        } else {
            let f = self.machine.controller.app.jog_speed;
            self.machine.send("G21", false);
            self.machine.send("G90", false);
            self.machine.send(&format!("G0 X{:.3}Y{:.3}F{f}", s.at.0, s.at.1), true);
        }
        self.drain_after_action();
        Ok(())
    }

    pub fn resume_run(&mut self, k: usize) -> Result<(), String> {
        self.check_start()?;
        let (mut j, g, all) = self.resume_parts()?;
        if j.lost {
            return Err("请先移到起点上方，确认位置对了再接着写".into());
        }
        let s = *all.get(k).ok_or("没有这一笔")?;
        let mut up = self.machine.controller.pen_command(true);
        if j.kind == MachineType::Ebb {
            if let Some(l) = self.ebb_to(j.steps_at(s.at)) {
                up = format!("{up}\n{l}");
            }
        } else {
            // 「移到起点」以后又点动微调过：机器停在相对坐标
            up = format!("G90\n{up}");
        }
        let extra = up.matches('\n').count();
        let (text, head) = resume::program(&g, j.kind, &all, k, &up);
        j.base = (s.line + usize::from(j.kind == MachineType::Ebb), head + extra);
        j.acked = s.line;
        j.tempo = self.tempo;
        j.set_gcode(g.into());
        self.queue_running = false;
        self.dispatch_framed_stream(text, j.ctx, j);
        self.drain_after_action();
        Ok(())
    }

    /// 点哪写哪：抬笔走到机器坐标 (x, y)（毫米）；`zero` 为真时到了以后设成零点。
    pub fn aim_goto(&mut self, x: f64, y: f64, zero: bool) -> Result<(), String> {
        self.check_ready()?;
        if !(x.is_finite() && y.is_finite()) {
            return Err("位置不对".into());
        }
        self.machine.pen(true);
        if self.kind() == MachineType::Ebb {
            let k = self.ebb_steps() as f64;
            if let Some(l) = self.ebb_to((x * k, y * k)) {
                self.machine.send(&l, true);
            }
        } else {
            let f = self.machine.controller.app.jog_speed;
            self.machine.send("G21", false);
            self.machine.send("G90", false);
            self.machine.send(&format!("G0 X{x:.3}Y{y:.3}F{f}"), true);
        }
        if zero {
            self.zero_xy();
            if let Some(j) = &mut self.job {
                j.lost = true;
            }
        }
        self.drain_after_action();
        Ok(())
    }

    /// 只把现在的 X、Y 设成零点。笔是刚用程序抬起来的，高度没变：连 Z 一起清零的话，抬笔高度不是 0 的机器
    /// 会把抬笔高度当成 0，之后每次抬得更高、落笔够不着纸。
    fn zero_xy(&mut self) {
        match self.machine.controller.set_zero_xy_command() {
            Some(c) => self.machine.send(&c, true),
            None => self.machine.set_zero(),
        }
    }

    /// 「设零点」按钮。笔还落着就先抬起来，只设 X、Y：不然落笔的高度成了 0，抬笔不动、空走全划在纸上。
    pub fn set_zero_by_hand(&mut self) {
        if self.machine.controller.pen_known_down() {
            self.machine.pen(true);
            self.zero_xy();
        } else {
            self.machine.set_zero();
            self.machine.controller.forget_pen();
        }
        // 原点换了：停在半路的那一页，续写前要重新对原点
        self.lose_position();
    }

    pub fn resume_back(&mut self) -> Result<(), String> {
        self.check_ready()?;
        self.machine.pen(true);
        self.machine.go_home();
        self.drain_after_action();
        Ok(())
    }

    fn persist_queue_cache(&mut self) {
        match self.save_queue() {
            Ok(()) => self.queue_unsaved = false,
            // 一直存不进时只说一次，不每加一页弹一回
            Err(e) if !std::mem::replace(&mut self.queue_unsaved, true) => {
                self.warn(format!("书写队列存不进硬盘（{e}）。现在能照常写，但关掉程序以后队列会丢。"));
            }
            Err(_) => {}
        }
    }

    fn save_queue(&mut self) -> Result<(), String> {
        let Some(path) = &self.queue_cache_path else { return Ok(()) };
        let pages_dir = path.parent().map(|p| p.join("缓存的页面"));
        if self.queue.is_empty() || self.queue.iter().all(|it| it.num == 0 || it.status == QueueStatus::Finished) {
            let _ = std::fs::remove_file(path);
            if let Some(ref pd) = pages_dir {
                let _ = std::fs::remove_dir_all(pd);
            }
            return Ok(());
        }
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        // 刚写的文件，等下到后台刷盘
        let mut fresh = Vec::new();
        // G-code 落盘到 `缓存的页面/` 并存 `file: { path }` 对象，避免几十 MB G-code 内联进 JSON 并与原实现反向兼容
        let mut records = Vec::with_capacity(self.queue.len());
        for it in &mut self.queue {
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
                        // 这一页存过了就不再重写：这一步在串口锁里，书写中加一页就把整个队列
                        // 几 MB 的 G-code 重写一遍，收发线程拿不到锁，机器的缓冲被饿空、笔在纸上停住洇墨
                        let same = it.cached.as_ref() == Some(&cached) && cached.is_file();
                        if !same {
                            fresh.push(cached.clone());
                        }
                        if same || std::fs::write(&cached, &it.gcode).is_ok() {
                            file_path = Some(cached.to_string_lossy().into_owned());
                            it.cached = Some(cached);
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
            if it.tempo != Ratio::default() {
                obj.insert("tempo".into(), serde_json::json!(it.tempo));
            }
            if let Some(ref tc) = it.trace_ctx {
                if let Ok(v) = serde_json::to_value(tc) {
                    obj.insert("traceCtx".into(), v);
                }
            }
            records.push(serde_json::Value::Object(obj));
        }
        let text = serde_json::to_string_pretty(&records).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
        // 上一次的正在后台刷盘，偶尔会换不过去
        let mut done = std::fs::rename(&tmp, path);
        for _ in 0..5 {
            if done.is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            done = std::fs::rename(&tmp, path);
        }
        done.map_err(|e| e.to_string())?;
        // 内容写进系统缓存就算存好了（关程序不丢），刷到盘上要几十毫秒，这里拿着串口锁，放到后台做
        fresh.push(path.clone());
        std::thread::spawn(move || {
            for p in fresh {
                if let Ok(f) = std::fs::OpenOptions::new().write(true).open(p) {
                    let _ = f.sync_all();
                }
            }
        });
        Ok(())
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
        self.change_tempo(Tempo::of(profile).ratio());
        if self.machine.port.is_open() && self.machine.controller.dialect == dialect && self.accel_busy() {
            // 正在写加速度，两批参数会抢应答：等它写完
            self.deferred_profile = Some(Box::new(profile.clone()));
            return;
        }
        if self.machine.port.is_open() && self.machine.controller.dialect == dialect && self.machine.streamer.is_busy() {
            // 只有笔怎么抬落、单步变了才等这页写完；只改速度这些照旧马上生效
            let pen_same = |a: &FirmwareSettings, b: &FirmwareSettings| match (a, b) {
                (FirmwareSettings::Grbl(x), FirmwareSettings::Grbl(y)) => {
                    // 升降速度跟着快慢档变，不算
                    let mut x = x.clone();
                    x.kv = y.kv.clone();
                    x.z_speed = y.z_speed;
                    x == *y
                }
                (FirmwareSettings::Marlin(x), FirmwareSettings::Marlin(y)) => {
                    (x.pen_type, x.pen_down_mm, x.pen_up_mm, x.pen_up_pos, x.pen_down_pos)
                        == (y.pen_type, y.pen_down_mm, y.pen_up_mm, y.pen_up_pos, y.pen_down_pos)
                }
                (x, y) => x == y,
            };
            let c = &self.machine.controller;
            // （抬落笔的等待时间跟着快慢档变，也不算）。偏移也要等：这一页开头是照旧偏移设的零点，中途换了，停止时回不到起点
            let same = pen_same(&fw, &c.firmware)
                && app.single_step == c.app.single_step
                && (app.offset_x, app.offset_y) == (c.app.offset_x, c.app.offset_y);
            if !same {
                self.deferred_profile = Some(Box::new(profile.clone()));
                return;
            }
        }
        self.deferred_profile = None;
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
            if !self.machine.streamer.is_busy() && should_apply_fw {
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

    fn can_override(&self) -> bool {
        let c = &self.machine.controller;
        c.dialect == SerialDialect::Grbl && c.version().and_then(bh_serial::commands::grbl::version_at_least_1_1).unwrap_or(false)
    }

    fn send_override(&mut self, feed: f32, jog: f32) {
        if self.can_override() && self.machine.port.is_open() {
            for b in tempo::grbl_override(feed, jog) {
                self.machine.port.write_byte(b);
            }
            self.overridden = feed != 100.0 || jog <= 75.0;
        }
    }

    /// 换快慢档；Grbl 正在写的话，把还没发出去的行改成新速度，已经在机器里的十来段照旧写完。
    /// （实时倍率最多两倍，从「静音」换回来不够用；外部文件的速度可能只在开头写一次，没法逐行改，仍用倍率。）
    /// 加速度写着的时候改不了，下一页再说。
    fn change_tempo(&mut self, to: Ratio) {
        if self.tempo == to {
            return;
        }
        self.tempo = to;
        if self.machine.streamer.is_running() {
            let from = self.baked;
            let ours = self.kind() == MachineType::Grbl
                && !self.active_trace_ctx.is_external
                && self.machine.streamer.rewrite_unsent(now_ms(), |g| tempo::retime(g, MachineType::Grbl, from, to));
            if ours {
                self.baked = to;
            }
            self.send_override(to.feed / self.baked.feed * 100.0, to.jog);
            let t = if ours || self.can_override() { "[快慢] 已经变速" } else { "[快慢] 这台机器从下一页起变速" };
            self.push_log(t.into());
        }
    }

    /// 一页写完、正常停下来：机器停稳了再还原倍率。
    fn settle_override(&mut self) {
        if self.overridden {
            self.settle = Some(now_ms() + 60_000);
            self.machine.controller.forget_status();
        }
    }

    /// 把实时倍率还原。
    fn reset_override(&mut self) {
        self.settle = None;
        if std::mem::take(&mut self.overridden) {
            self.send_override(100.0, 100.0);
        }
    }

    /// 生成好的指令换成当前档位。
    fn retime(&self, gcode: &str, from: Ratio) -> String {
        tempo::retime(gcode, self.kind(), from, self.tempo)
    }

    fn kind(&self) -> MachineType {
        match self.machine.controller.dialect {
            SerialDialect::Grbl => MachineType::Grbl,
            SerialDialect::Marlin => MachineType::Marlin,
            SerialDialect::KAt => MachineType::KAt,
            SerialDialect::Ebb => MachineType::Ebb,
        }
    }

    /// 往串口日志里记一行（给别的模块用）。
    pub fn push_log_line(&mut self, line: String) {
        self.push_log(line);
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
        let mut firmware_reset = false;
        let mut silent = false;
        for ev in events {
            match ev {
                Event::Log(s) => {
                    if let Some(rest) = s.strip_prefix("<<< ") {
                        // Marlin 的 `Error:` 多半是校验和 / 行号错，后面紧跟 `Resend: N` 由发送队列重发（标准
                        // 只处理 Resend，不中止）；K_AT 的 `Error:` 标准 只弹提示。
                        // 所以只有 Grbl 的 `ALARM:` 才整单中止。
                        let low = rest.to_ascii_lowercase();
                        // 急停的软复位在走动中也会报一次警：那是自己按的，等横幅回来再抬笔
                        if rest.starts_with("ALARM:") && !self.reset_recover {
                            alarm_abort = Some(rest.to_string());
                        } else if self.machine.controller.dialect == SerialDialect::KAt
                            && rest.starts_with("Error:")
                            // 校验和、行号错：后面跟 Resend 自动重发，不是缺纸
                            && !(low.contains("checksum") || low.contains("line number") || low.contains("last line"))
                        {
                            kat_error = true;
                        } else if low.starts_with("done printing file") {
                            self.sd_printing = false;
                        } else if self.sd_printing && ["open failed", "no sd card", "no media"].iter().any(|k| low.contains(k)) {
                            // 没打开文件，根本没开始：不清掉的话书写、点动一直被拦着
                            self.sd_printing = false;
                            self.last_alert = Some(format!("SD 卡上的文件没能打开，没有开始打印（固件回：{}）", rest.trim()));
                        }
                    }
                    self.push_log(s);
                }
                Event::ResponseOk => self.accel.locked = false,
                Event::Settings => self.accel_seen(),
                Event::Connected { port, baud } => {
                    self.accel_restart();
                    self.status_text = format!("已连接 {port} @ {baud}");
                    self.push_log(format!("[系统] 握手完成：{port} ({baud})"));
                }
                Event::FirmwareReset if std::mem::take(&mut self.reset_recover) => {
                    self.jog = None;
                    self.accel_restart();
                    self.accel_hold();
                    // 急停的复位回来了：报警锁定先解开，再把笔抬起来（步进抬笔的机器复位后笔还压在纸上）
                    self.machine.send("$X", false);
                    self.machine.pen(true);
                    for ev in self.machine.take_events() {
                        if let Event::Log(s) = ev {
                            self.push_log(s);
                        }
                    }
                }
                Event::FirmwareReset => {
                    self.jog = None;
                    self.accel_restart();
                    self.sd_printing = false;
                    self.sleep_pending = None;
                    // 没在写的时候重启也一样：停下的那一页，坐标不能再用了
                    self.lose_position();
                    if self.machine.streamer.is_busy() || self.pending_kat_gcode.is_some() || self.queue_running {
                        firmware_reset = true;
                    } else {
                        self.machine.controller.forget_pen();
                    }
                }
                Event::Disconnected => {
                    self.sd_printing = false;
                    self.sleep_pending = None;
                    self.status_text = "未连接".into();
                    self.stream_started_ms = None;
                    self.lose_position();
                    self.abort_queue_state();
                    self.accel_offline();
                    self.jog = None;
                }
                // 自己悄悄问的，不改状态文字
                Event::Status(_) if self.hush.asked && !self.machine.controller.app.update_status => {}
                Event::Status(st) => {
                    self.status_text = st;
                }
                Event::PaperReady => {
                    paper_ready = true;
                }
                // 自己改加速度被拒：改完会核对，用不着弹窗
                Event::Error(e) if self.accel_busy() => self.push_log(format!("[快慢] 改加速度时固件回：{e}")),
                Event::Error(e) => {
                    self.status_text = format!("报警/错误：{e}");
                    self.push_log(format!("[错误] {e}"));
                    // 停止以后收尾的抬笔、回原点被拒也不会再有 ok，不算应答过就一直占着，连「解锁」都点不了
                    if self.machine.streamer.is_busy() && self.machine.controller.dialect == SerialDialect::Grbl {
                        error_slots += 1;
                    }
                    grbl_error = Some(e);
                }
                Event::Alert(a) => {
                    if a.starts_with(bh_serial::machine::SD_OPEN_FAILED) {
                        // 这个文件没建成，剩下的也不往下存了
                        self.sd_upload_queue.clear();
                        self.sd_upload_text = "保存失败：SD 卡上没能建文件".into();
                    }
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
                        if let Some(j) = &mut self.job {
                            j.ack(n as usize);
                        }
                        self.save_job(false);
                    }
                }
                Event::Stream { aux: false, event: StreamEvent::Complete } => {
                    error_slots = 0;
                    self.settle_override();
                    self.finish_job();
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
                                if let Err(e) = self.launch_next_queue_item() {
                                    // 这一项没有能写的内容：队列停下来说清楚，不然一直显示「正在运行」，哪个按钮都点不动
                                    self.queue_running = false;
                                    let n = self.queue.iter().find(|it| it.num > 0).map_or(String::new(), |it| format!("「{}」", it.label));
                                    self.warn_stop(format!("队列停在{n}：{e}。请把它从队列里去掉，再点「开始」。"));
                                }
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
                Event::Stream { aux: false, event: StreamEvent::ResponseTimeout } => {
                    // 连着多次没应答，发送队列自己停了（只有 EBB 有这个检查）
                    silent |= !self.machine.streamer.is_running();
                }
                _ => {}
            }
        }
        let now = now_ms();
        if silent {
            self.abort_queue_state();
            self.machine.streamer.emergency_abort();
            self.lose_position();
            self.stream_started_ms = None;
            self.machine.pen(true);
            self.status_text = "写字机没有应答".into();
            self.warn_stop("写字机一直没有应答，已停止这一页，并试着抬笔。请看看笔是不是还压在纸上，检查电源和数据线，重新连接后再接着写。".into());
        }
        if let Some(alarm_line) = alarm_abort {
            self.accel.locked = true;
            self.lose_position();
            self.abort_queue_state();
            // 报警以后固件锁着，什么指令都拒收；位置也不准了，不能回原点（机器一解锁就可能撞上去）
            self.machine.streamer.emergency_abort();
            self.reset_override();
            self.stream_started_ms = None;
            self.alarm_at = now;
            self.status_text = format!("硬件警报 ({alarm_line})");
            // 碰到限位开关（1）、超出软限位（2）时 Grbl 停在原地只认复位，「解锁」「抬笔」都不理
            let n = alarm_line.trim_start_matches("ALARM:").trim();
            let todo = if n == "1" || n == "2" { "碰到限位了，这时只有「急停」有用：点它会复位、解锁并抬笔。" } else { "查明原因后先点「解锁」，再点「抬笔」。" };
            self.warn_stop(format!("写字机触发硬件警报 ({alarm_line})，已中止书写。机器锁着，笔可能还压在纸上：{todo}"));
            return;
        }
        if firmware_reset {
            // 固件中途自己复位了（舵机电流拉低电压、看门狗）：缓冲里的行没了，不会再有 ok，坐标也归零了。
            // 和硬件警报一样整单中止、标记位置丢失，续写时要先重新对位
            self.lose_position();
            self.abort_queue_state();
            if self.machine.port.is_open() {
                // 坐标归零了，不能回原点；只把笔抬离纸面
                self.machine.streamer.emergency_abort();
                self.accel_hold();
                self.machine.controller.lift_after_reset(&mut self.machine.port);
                for ev in self.machine.take_events() {
                    if let Event::Log(s) = ev {
                        self.push_log(s);
                    }
                }
            }
            self.reset_override();
            self.save_job(true);
            self.stream_started_ms = None;
            // 重启以后要是锁着，跟着来的报错别把这条说明盖掉
            self.alarm_at = now;
            self.status_text = "写字机自己重启了".into();
            self.warn_stop("写字机在书写中自己重启了（多半是供电不足，舵机或电机一动电压就掉），已中止这一页。请先看看笔有没有抬起，没抬起就点「抬笔」。检查电源后，用「断点续写」从断开的地方接着写。".into());
            return;
        }
        if paper_ready && self.machine.port.is_open() {
            if let Some(kat_gcode) = self.pending_kat_gcode.take() {
                let raw_lines: Vec<&str> = kat_gcode.lines().collect();
                self.machine.streamer.load_numbered(&self.machine.controller, &raw_lines);
                self.stream_started_ms = Some(now);
                if self.pause_after_paper_ready {
                    // 纸进好了就停：一行都不先发（以前先发一整窗再暂停，会先写一小段）
                    self.pause_after_paper_ready = false;
                    self.machine.streamer.start_paused(&mut self.machine.controller, now);
                    self.status_text = "已暂停".into();
                } else {
                    self.machine
                        .streamer
                        .start(&mut self.machine.controller, &mut self.machine.port, now);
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
                if !self.machine.streamer.is_busy() || !self.machine.port.is_open() {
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
            if now - self.alarm_at < 3000 && !kat_error {
                // 警报后抬笔、回原点在报警锁定下被拒（error:9）：说明的是警报，不拿这个盖掉
            } else if streaming {
                self.toggle_pause();
                self.warn_stop(format!("{detail}\n书写已暂停，检查后点「继续书写」或「紧急终止」。"));
            } else {
                self.last_alert = Some(detail);
            }
        }
        if self.machine.take_sd_upload_finished() {
            self.advance_sd_upload();
        }
        if trigger_sleep && self.machine.port.is_open() {
            // 机器还在走最后几段（回原点）：这时发 `$SLP` 会回 error:8、也不休眠。等状态变成 Idle 再发（最多等 60 秒）
            self.sleep_pending = Some(now + 60_000);
            self.machine.controller.forget_status();
        }
    }

    /// 仅由用户在界面点击「连接」时显式调用。
    pub fn connect(&mut self, port_name: &str, baud: u32) -> Result<(), String> {
        if self.machine.port.is_open() {
            self.disconnect();
        }
        let now = now_ms();
        self.reset_recover = false;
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

    /// 停下以后等不到机器应答（或者没停就要断开）：抬笔还排着没发出去的，直接发。
    /// 流控给固件缓冲留了余量，多这一行放得下。
    pub fn force_pen_up(&mut self) {
        if self.machine.port.is_open() && self.machine.streamer.is_busy() {
            self.machine.streamer.emergency_abort();
            self.machine.pen(true);
            self.drain_after_action();
        }
    }

    pub fn disconnect(&mut self) {
        self.force_pen_up();
        self.abort_queue_state();
        if self.sd_uploading() {
            self.reset_sd_upload("连接已断开，SD 卡保存未完成");
        }
        // 急停的复位没等到就断开了：别留到下次连接，把真的报警、重启当成急停
        self.reset_recover = false;
        self.machine.disconnect();
        let evs = self.machine.take_events();
        self.absorb_events(evs);
        self.port_name.clear();
        self.status_text = "未连接".into();
        self.stream_started_ms = None;
    }
}

/// Grbl 的状态是不是正在动（或者停一下还会接着动）。
fn moving(st: &str) -> bool {
    ["Run", "Jog", "Hold", "Home"].iter().any(|k| st.starts_with(k))
}

/// 刚点动过的话，等机器停稳再往下做：没停稳时 Grbl 把后面的指令全拒掉，设零点、抬笔和开头几行都丢了。
/// 等的时候不占串口锁，急停照样能按。
pub(crate) fn wait_jog(serial: &std::sync::Mutex<SerialManager>) -> Result<(), String> {
    let t0 = std::time::Instant::now();
    let mut stops = None;
    loop {
        {
            let mut m = serial.lock().map_err(|_| "串口锁异常")?;
            if *stops.get_or_insert(m.stops) != m.stops {
                return Err("已急停，后面的动作没有做".into());
            }
            if m.jog_settled()? {
                return Ok(());
            }
        }
        if t0.elapsed().as_secs() >= 60 {
            return Err("写字机还在走，等它停下来再点".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
}

/// 将底层串口打开报错翻成用户易懂的中文指引。
pub fn friendly_serial_open_error(port_name: &str, err: &dyn std::fmt::Display) -> String {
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
                self.warn_stop(msg);
                return;
            }
        }
        if self.reset_recover && now - self.reset_at > 3000 {
            self.reset_recover = false;
            self.warn_stop("写字机没有响应急停。如果它还在动，请直接断电。".into());
        }
        if now - self.last_status_poll_ms >= 500 {
            self.last_status_poll_ms = now;
            self.watch_silence(now);
            self.machine.status_tick();
            let evs = self.machine.take_events();
            self.absorb_events(evs);
            if let Some(until) = self.settle.filter(|_| !self.machine.streamer.is_busy()) {
                if now > until || self.machine.controller.status() == Some("Idle") {
                    self.reset_override();
                } else {
                    self.machine.port.write_byte(b'?');
                }
            }
            if let Some(until) = self.sleep_pending {
                if self.machine.streamer.is_busy() || self.pending_kat_gcode.is_some() || now > until {
                    self.sleep_pending = None;
                } else if self.accel_raised() {
                    // 先把加速度改回来：睡着了就不收参数了
                } else if self.machine.controller.status() == Some("Idle") {
                    self.sleep_pending = None;
                    self.machine.sleep();
                    let evs = self.machine.take_events();
                    self.absorb_events(evs);
                } else {
                    // 没开实时状态也问一次（`?` 是实时字节，不占缓冲）
                    self.machine.port.write_byte(b'?');
                }
            }
        }
        if self.deferred_profile.is_some() && !self.machine.streamer.is_busy() && !self.accel_busy() {
            if let Some(p) = self.deferred_profile.take() {
                self.reconfigure(&p);
            }
        }
        self.accel_tick(now);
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
        let c = &self.machine.controller;
        // 上一份外部文件用的是英寸：没写 G21 的文件会放大 25.4 倍
        if c.is_inch() {
            full_gcode.push_str("G21\n");
        }
        // 点动以后停在相对坐标：没写 G90 的外部文件会把每个坐标都当成增量，越走越远
        if c.is_relative() && c.dialect != SerialDialect::Ebb {
            full_gcode.push_str("G90\n");
        }
        // 笔还落着（试过笔尖没抬）：先抬起来。直接设零点的话落笔高度成了 0，空走全划在纸上，落笔再往下扎一截
        let down = c.pen_known_down();
        if down {
            full_gcode.push_str(&c.pen_command(true));
            full_gcode.push('\n');
        }
        // 笔抬着、抬笔高度又不是 0：只设 X、Y，不然一页比一页高
        let (z0, xy) = (c.set_zero_command(), c.set_zero_xy_command());
        let keep_z = down || c.pen_lifted_off_zero();
        if self.auto_set_zero || self.machine.controller.dialect == SerialDialect::KAt {
            // 用控制器现成的设零指令，字节与原实现一致（Grbl `G10 P0 L20 X..Y..Z0`、Marlin/K_AT `G92X..Y..Z0`，
            // 数字按原实现 Float.toString 写成 `0.0`）；EBB 没有设零指令
            if let Some(cmd) = if keep_z { &xy } else { &z0 } {
                full_gcode.push_str(cmd);
                full_gcode.push('\n');
            }
        }
        // 老式 Mac 换行（只有 `\r`）：`lines()` 不拆，整份文件会当成一行一口气灌进 128 字节的接收缓冲
        let gcode = gcode.replace("\r\n", "\n").replace('\r', "\n");
        for raw_ln in gcode.lines() {
            let cleaned = bh_serial::gcode_line::GcodeLine::new(raw_ln.trim(), -1);
            let line = cleaned.text.trim();
            if !line.is_empty() {
                // Marlin 的页面自己开头也设一次零点
                full_gcode.push_str(match &xy {
                    Some(xy) if keep_z && z0.as_deref() == Some(line) => xy,
                    _ => line,
                });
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

    fn dispatch_framed_stream(&mut self, full_gcode: String, trace_ctx: StreamTraceContext, job: Job) {
        let now = now_ms();
        if let Some(s) = &mut self.store {
            if job.kind != MachineType::KAt {
                s.begin(&job);
            }
        }
        self.job = Some(job);
        self.stream_run_id = self.stream_run_id.wrapping_add(1);
        self.acked_line = 0;
        self.active_stream_gcode = full_gcode.clone();
        self.active_trace_ctx = trace_ctx;
        self.pause_after_paper_ready = false;
        self.baked = self.tempo;
        self.stream_started_ms = Some(now);
        if self.machine.controller.dialect == SerialDialect::KAt {
            self.pending_kat_gcode = Some(full_gcode);
            self.status_text = "正在进纸...".into();
            self.machine.send(bh_serial::commands::kat::FEED_PAPER, true);
        } else if self.accel_first() {
            self.pending_kat_gcode = Some(full_gcode);
            self.status_text = "正在准备...".into();
            self.accel_prepare(now);
        } else {
            self.pending_kat_gcode = None;
            self.send_page(&full_gcode, now);
        }
    }

    fn send_page(&mut self, gcode: &str, now: i64) {
        self.settle = None;
        self.stream_started_ms = Some(now);
        if self.tempo.jog <= 75.0 || self.overridden {
            // Grbl 的空走不看 F，只能靠倍率放慢
            self.send_override(100.0, self.tempo.jog);
        }
        if std::mem::take(&mut self.pause_after_paper_ready) {
            self.machine.streamer.load_text(&self.machine.controller, gcode);
            self.machine.streamer.start_paused(&mut self.machine.controller, now);
            self.status_text = "已暂停".into();
        } else {
            self.machine.stream_text(gcode, now);
            self.status_text = "正在书写...".into();
        }
    }

    #[cfg(test)]
    pub fn start_stream(&mut self, gcode: &str) -> Result<(), String> {
        self.start_stream_with_ctx(gcode, StreamTraceContext::default(), "测试")
    }

    pub fn start_stream_with_ctx(&mut self, gcode: &str, trace_ctx: StreamTraceContext, label: &str) -> Result<(), String> {
        self.check_start()?;
        self.queue_running = false;
        self.waiting_paper_change = false;
        let gcode = if trace_ctx.is_external { self.retime(gcode, Ratio::default()) } else { gcode.to_string() };
        let full_gcode = self.build_framed_stream_gcode(&gcode, true)?;
        let mut job = Job::new(label, self.kind(), &full_gcode, trace_ctx, self.tempo);
        job.origin = self.ebb_page_origin();
        self.dispatch_framed_stream(full_gcode, trace_ctx, job);
        let evs = self.machine.take_events();
        self.absorb_events(evs);
        Ok(())
    }

    /// EBB 只认相对步数，新一页从笔现在的位置写起。开着「自动设零点」就把累计步数清掉（别的固件是发设零指令），
    /// 不然停止后回的是刚连上时的位置，续写也整体差了中间点动的那一截。返回这一页起点的步数。
    fn ebb_page_origin(&mut self) -> (i32, i32) {
        if self.kind() != MachineType::Ebb {
            return (0, 0);
        }
        if self.auto_set_zero {
            self.machine.set_zero();
        }
        self.machine.controller.ebb_position()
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
            // 外部文件当作按「推荐」档写的
            let tempo = if file.is_some() { Ratio::default() } else { self.tempo };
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
                tempo,
                cached: None,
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

    /// 队列里一份写完没回到起点的（外部文件停在别处；排进队列以后改过偏移），补上抬笔、回起点：
    /// 下一份在笔停的地方设零点，不补的话一页比一页偏，最后撞边。
    fn way_home(&self, gcode: &str) -> String {
        let c = &self.machine.controller;
        if !self.auto_set_zero || !matches!(c.dialect, SerialDialect::Grbl | SerialDialect::Marlin) {
            return String::new();
        }
        let home = (c.app.offset_x as f64, c.app.offset_y as f64);
        let (mut at, mut m, mut lost) = (home, bh_serial::controller::Modal::default(), false);
        for l in gcode.lines() {
            m.absorb(l);
            let k = if m.inch == Some(true) { 25.4 } else { 1.0 };
            for (w, v) in resume::words(l) {
                match w {
                    'X' | 'Y' if m.relative == Some(true) => lost = true,
                    'X' => at.0 = v * k,
                    'Y' => at.1 = v * k,
                    _ => {}
                }
            }
        }
        if !lost && (at.0 - home.0).abs() < 0.01 && (at.1 - home.1).abs() < 0.01 {
            return String::new();
        }
        let mm = if m.inch == Some(true) { "G21\n" } else { "" };
        format!("{mm}G90\n{}\n{}\n", c.pen_command(true), c.home_command())
    }

    fn launch_next_queue_item(&mut self) -> Result<(), String> {
        let Some(pos) = self.queue.iter().position(|it| it.num > 0) else {
            self.queue_running = false;
            self.waiting_paper_change = false;
            return Ok(());
        };
        let remaining_copies_total: u32 = self.queue.iter().map(|it| it.num).sum();
        let is_last_copy = remaining_copies_total <= 1;
        let gcode_raw = self.retime(&self.queue[pos].gcode, self.queue[pos].tempo);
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
        let mut full_gcode = self.build_framed_stream_gcode(&gcode_raw, is_last_copy)?;
        full_gcode.push_str(&self.way_home(&full_gcode));
        self.queue[pos].status = QueueStatus::Drawing;
        self.waiting_paper_change = false;
        self.persist_queue_cache();
        self.push_log(format!("[队列] 开始书写：{label} (第 {done_in_item}/{tot_in_item} 份)"));
        let mut job = Job::new(&label, self.kind(), &full_gcode, item_tc, self.tempo);
        job.queue = Some(label);
        job.origin = self.ebb_page_origin();
        self.dispatch_framed_stream(full_gcode, item_tc, job);
        Ok(())
    }

    pub fn queue_start(&mut self) -> Result<(), String> {
        if !self.machine.port.is_open() {
            return Err("请先连接写字机（或选择 MOCK 模拟演练端口点击连接）".into());
        }
        if self.sd_uploading() || self.machine.params_writing() && !self.accel_busy() {
            return Err("写字机正在执行 SD 卡保存或固件参数写入，请稍候".into());
        }
        if self.machine.controller.is_reading_settings() {
            let pre = self.machine.poll(now_ms());
            self.absorb_events(pre);
        }
        if self.machine.streamer.is_running() || self.pending_kat_gcode.is_some() || self.waiting_paper_change {
            return Err("当前已有正在执行的书写任务".into());
        }
        self.not_winding_down()?;
        if !self.machine.controller.is_connected() {
            return Err("写字机还没完成握手，请稍候再试".into());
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
        if let Err(e) = self.launch_next_queue_item() {
            // 这一项没有能写的内容（只有注释）：别把队列卡在「运行中」
            self.queue_running = false;
            if let Some(it) = self.queue.iter_mut().find(|it| it.status == QueueStatus::Drawing) {
                it.status = QueueStatus::Wait;
            }
            return Err(e);
        }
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
        // 一页写完会补发书写中改过的固件参数：没写完就开始，两边抢同一批应答
        if self.sd_uploading() || self.machine.params_writing() && !self.accel_busy() {
            return Err("正在写入固件参数，请稍候再点".into());
        }
        self.not_winding_down()?;
        self.check_idle_before_start()?;
        self.launch_next_queue_item()?;
        let evs = self.machine.take_events();
        self.absorb_events(evs);
        Ok(())
    }

    pub fn toggle_pause(&mut self) {
        if self.pending_kat_gcode.is_some() {
            self.pause_after_paper_ready = !self.pause_after_paper_ready;
            let kat = self.kind() == MachineType::KAt;
            self.status_text = match (self.pause_after_paper_ready, kat) {
                (true, true) => "进纸后将暂停",
                (false, true) => "正在进纸...",
                (true, false) => "准备好后将暂停",
                (false, false) => "正在准备...",
            }
            .into();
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
        if self.sd_printing {
            // 停 SD 卡打印：先暂停（老固件只认这个），再中止（Marlin 2 的 M524），然后抬笔
            self.sd_printing = false;
            self.machine.send("M25", false);
            self.machine.send("M524", true);
            self.machine.pen(true);
            self.status_text = "已终止".into();
            self.drain_after_action();
            return;
        }
        let idle = !self.machine.streamer.is_busy()
            && self.pending_kat_gcode.is_none()
            && !self.queue_running
            && !self.waiting_paper_change;
        if idle {
            // 本来就没在写：不再发抬笔、回原点（K_AT 还会出纸）
            return;
        }
        let now = now_ms();
        if self.kind() == MachineType::Grbl && self.pending_kat_gcode.is_some() {
            // 还在准备（改加速度），这一页一行都没发：不用抬笔、回原点
            self.abort_queue_state();
            self.persist_queue_cache();
            self.stream_started_ms = None;
            self.status_text = "已终止".into();
            return;
        }
        self.abort_queue_state();
        self.persist_queue_cache();
        // 正常终止走流控安全的 `stop()`（等待在途 ok 腾出窗口再发抬笔+回原点/退纸，避免冲爆下位机 128B RX 缓冲）；
        // 报警、固件重启走 `emergency_abort()`
        self.machine
            .streamer
            .stop(&mut self.machine.controller, &mut self.machine.port, now);
        self.settle_override();
        self.save_job(true);
        self.stream_started_ms = None;
        self.status_text = "已终止".into();
        let evs = self.machine.take_events();
        self.absorb_events(evs);
    }

    /// 「复位」= 急停：马上停下，不等缓冲里已经发出去的那十几段走完。
    ///
    /// - Grbl：软复位字节 `0x18`（立刻停、清缓冲），重新打出横幅后 `$X` 解锁、抬笔；
    /// - Marlin / K_AT：`M410`（立刻停、清规划区）再抬笔；
    /// - EBB：`ES`（立刻停、清命令队列）再抬笔。
    ///
    /// 正在动的时候急停，机器不知道自己停在哪了：断点标成位置丢失，续写前要重新对位。
    pub fn emergency_stop(&mut self) {
        if self.sd_uploading() {
            self.sd_cancel_upload();
        }
        self.stops = self.stops.wrapping_add(1);
        self.jog = None;
        let moving = self.machine.streamer.is_busy() || self.sd_printing || self.pending_kat_gcode.is_some();
        if self.sd_printing {
            self.sd_printing = false;
            self.machine.send("M25", false);
            self.machine.send("M524", true);
        }
        self.abort_queue_state();
        self.persist_queue_cache();
        self.machine.streamer.clear();
        self.machine.drop_aux();
        self.accel_restart();
        self.reset_override();
        self.save_job(true);
        // 没在写也可能正在点动、回零点：停在哪都说不准
        self.lose_position();
        self.stream_started_ms = None;
        self.sleep_pending = None;
        match self.machine.controller.dialect {
            SerialDialect::Grbl => {
                self.reset_recover = true;
                self.reset_at = now_ms();
                self.machine.reset();
            }
            SerialDialect::Marlin | SerialDialect::KAt => {
                self.machine.send("M410", true);
                self.machine.pen(true);
            }
            SerialDialect::Ebb => {
                self.machine.send("ES", true);
                self.machine.pen(true);
            }
        }
        self.status_text = "已急停".into();
        if moving {
            self.last_alert = Some("已急停。机器停在半路，位置可能不准了：续写前先回原点或重新对位。".into());
        }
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
        self.not_winding_down()?;
        if self.accel_raised() {
            return Err("正在把「狂速」调过的加速度改回原值，请稍候几秒再点".into());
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
                            value: self.true_kv(id, gs.kv[&id]),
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
        self.not_winding_down()?;
        if self.sd_uploading() {
            return Err("正在保存文件到 SD 卡，请等保存完成或先取消".into());
        }
        Ok(())
    }

    /// 停止以后收尾的抬笔、回原点还没发完、已发的还没应答；或者写字机正在从 SD 卡打印。
    /// 这时开新任务会清掉旧的在途记录：旧行的 ok 记到新行上，固件接收缓冲溢出、乱走。
    fn not_winding_down(&self) -> Result<(), String> {
        if self.sd_printing {
            return Err("写字机正在从 SD 卡打印，请等打印完或先点「停止」".into());
        }
        if self.machine.controller.is_asleep() {
            return Err("写字机在休眠，不会回应。先点「急停」唤醒它，再把笔移回起点".into());
        }
        if !self.machine.streamer.is_running() && self.machine.streamer.is_busy() {
            return Err("正在停止：等抬笔、回原点发完再操作（一两秒）".into());
        }
        Ok(())
    }

    /// 手动控制前的同一道检查（给 `serial_action` 用）。
    pub fn manual_ready(&self) -> Result<(), String> {
        self.not_winding_down()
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
        self.sd_printing = true;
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
        if self.snapshot_is_streaming() || self.queue_running || self.waiting_paper_change || self.machine.streamer.is_busy() {
            Some("正在书写")
        } else if self.sd_printing {
            Some("写字机正在从 SD 卡打印")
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
            // 改过的设置还等着这一页写完再用：这时报机器里的旧值，会把界面上刚改的盖掉
            FirmwareSettings::Grbl(gs) if !gs.kv.is_empty() && self.deferred_profile.is_none() => (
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
            motion: self.motion(),
            logs: self.logs.iter().cloned().collect(),
            last_alert: self.last_alert.take(),
            alert_stop: std::mem::take(&mut self.alert_stop),
            sd_printing: self.sd_printing,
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
            resume: self.job.as_ref().filter(|j| !running && j.worth()).map(|j| ResumeBrief {
                label: j.label.clone(),
                pct: (j.acked * 100 / j.total()) as i32,
            }),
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
    fn emergency_stop_halts_at_once_and_lifts_the_pen() {
        for kind in [MachineType::Grbl, MachineType::Marlin, MachineType::Ebb] {
            let mut mgr = SerialManager::new(&test_profile(kind));
            mgr.connect(MOCK_PORT_LABEL, 115200).expect("MOCK connect");
            assert!(tick_until(&mut mgr, |m| m.machine.controller.is_connected() && !m.machine.params_writing()));
            let body: String = (0..200).map(|i| format!("G1 X{i} Y{i} F1500\n")).collect();
            mgr.start_stream(&body).expect("start");
            mgr.tick();
            mgr.logs.clear();
            mgr.emergency_stop();
            // 不排队等抬笔、回原点：发送队列立刻清空
            assert!(!mgr.machine.streamer.is_busy() && !mgr.snapshot().is_streaming, "{kind:?}");
            let want = match kind {
                MachineType::Grbl => "$X",
                MachineType::Marlin => "M410",
                _ => "ES",
            };
            assert!(tick_until(&mut mgr, |m| m.logs.iter().any(|l| l == &format!(">>> {want}"))), "{kind:?}: {:?}", mgr.logs);
            assert!(!mgr.logs.iter().any(|l| l.contains("G1 X1") && l.starts_with(">>>")), "{kind:?} 急停后不再发书写的行");
            // 机器停在半路：位置标成丢失
            assert!(mgr.job.as_ref().is_none_or(|j| j.lost), "{kind:?}");
        }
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
        // 打印中电脑这边不能再写、不能点动；点「停止」发 M25 + M524 停下打印
        assert!(mgr.sd_printing && mgr.start_stream("G0 X1\n").is_err());
        mgr.stop_stream();
        assert!(!mgr.sd_printing && mgr.logs.iter().any(|l| l.contains("M524")));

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

/// 书写安全：断开、报警、固件重启、续写设零点、换快慢档、待写队列。步进抬笔的 Grbl，串口是内存里的。
#[cfg(test)]
mod safety_tests {
    use super::*;
    use bh_config::model::MachineData;
    use bh_config::DefaultConfig;
    use bh_serial::MockTransport;

    const UP: &str = "G1G90 Z0.0F10000";
    const DOWN: &str = "G1G90 Z5.0F10000";

    fn profile() -> MachineProfileConfig {
        let m = MachineData { name: Some("安全".into()), kind: Some(MachineType::Grbl), is_default: true, extra: Default::default() };
        MachineProfileConfig::defaults(&DefaultConfig::default(), m)
    }

    fn stepper(m: &mut SerialManager) {
        if let FirmwareSettings::Grbl(g) = &mut m.machine.controller.firmware {
            (g.pen_type, g.z_on, g.z_off, g.z_speed) = (GrblPenType::Stepper, 5.0, 0.0, 10000);
        }
    }

    /// 连上，机器收什么都不应答（要应答时自己 `push_rx`）。
    fn online() -> (SerialManager, MockTransport) {
        let mut m = SerialManager::new(&profile());
        let t = MockTransport::new();
        m.machine.connect(Box::new(t.clone()), "MOCK", 115200, now_ms());
        t.push_rx("Grbl 1.1h ['$' for help]\r\n");
        m.tick();
        t.push_rx("ok\r\nok\r\nok\r\nok\r\nok\r\nok\r\nok\r\nok\r\n");
        m.tick();
        stepper(&mut m);
        assert!(m.snapshot().connected && !m.machine.streamer.is_busy());
        t.take_writes();
        (m, t)
    }

    /// 后台打开大文件、整页排版时占着 `inner`：急停不等它。
    #[test]
    fn emergency_stop_does_not_wait_for_the_document() {
        let k = crate::testkit::kit("estop", MachineType::Grbl);
        let (m, t) = online();
        *k.state.serial.lock().unwrap() = m;
        let busy = k.state.inner.lock().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let s = k.state.clone();
        std::thread::spawn(move || tx.send(crate::serial_action(&s, crate::SerialActionCmd::Reset).map(|_| ())));
        rx.recv_timeout(std::time::Duration::from_secs(5)).expect("急停卡住了").unwrap();
        drop(busy);
        assert!(t.take_writes().concat().contains(&0x18), "没有发出复位");
    }

    fn page() -> String {
        let mut g = format!("{UP}\nG0 X10 Y10\n{DOWN}\n");
        for i in 0..200 {
            g += &format!("G1 X{} Y{} F3000\n", 10 + i % 90, 10 + i % 70);
        }
        g + UP + "\n"
    }

    /// 写到半路，笔落在纸上。
    fn writing() -> (SerialManager, MockTransport) {
        let (mut m, t) = online();
        m.start_stream(&page()).unwrap();
        for _ in 0..12 {
            t.push_rx("ok\r\n");
            m.tick();
        }
        assert!(m.machine.streamer.is_running() && !m.machine.controller.pen_is_up());
        t.take_writes();
        (m, t)
    }

    /// 发出去的行（去掉实时字节和状态查询）。
    fn sent(t: &MockTransport) -> Vec<String> {
        let b: Vec<u8> = t.take_writes().concat().into_iter().filter(|b| b.is_ascii() && *b != b'?' && *b != 0x18).collect();
        String::from_utf8(b).unwrap().lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect()
    }

    fn goes_home(v: &[String]) -> bool {
        v.iter().any(|l| l.contains("X0Y0") || l.contains("X0 Y0"))
    }

    /// 点动没走完就开始：等走完才写，第一行不丢；等的时候按急停，后面的不做。
    #[test]
    fn starting_waits_for_the_jog_to_finish() {
        let k = crate::testkit::kit("jogwait", MachineType::Grbl);
        let jog = |dx: f32| {
            let mut m = k.state.serial.lock().unwrap();
            m.machine.jog(dx, 0.0, 0.0, 6000.0).unwrap();
            m.note_jog();
        };
        {
            let mut m = k.state.serial.lock().unwrap();
            *m = SerialManager::new(&profile());
            m.connect(MOCK_PORT_LABEL, 115200).unwrap();
            for _ in 0..100 {
                m.tick();
                std::thread::sleep(std::time::Duration::from_millis(3));
            }
            assert!(m.snapshot().connected);
            // 不等的话，真的会被拒
            m.machine.jog(50.0, 0.0, 0.0, 6000.0).unwrap();
            m.machine.send("G90", true);
            for _ in 0..20 {
                m.tick();
                std::thread::sleep(std::time::Duration::from_millis(3));
            }
            assert!(m.logs.iter().any(|l| l.contains("error:9")), "{:?}", m.logs);
            std::thread::sleep(std::time::Duration::from_millis(500));
            m.tick();
            m.logs.clear();
            m.last_alert.take();
        }
        jog(60.0);
        let t0 = std::time::Instant::now();
        wait_jog(&k.state.serial).unwrap();
        assert!(t0.elapsed().as_millis() >= 550, "点动要走 600 毫秒：{:?}", t0.elapsed());
        {
            let mut m = k.state.serial.lock().unwrap();
            m.start_stream("G0 X1Y1\nG1 X2Y2F3000\n").unwrap();
            for _ in 0..200 {
                m.tick();
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            assert!(!m.logs.iter().any(|l| l.contains("error:")), "{:?}", m.logs);
            assert!(m.snapshot().just_completed);
        }
        jog(500.0);
        let s = k.state.clone();
        let h = std::thread::spawn(move || wait_jog(&s.serial));
        std::thread::sleep(std::time::Duration::from_millis(300));
        k.state.serial.lock().unwrap().emergency_stop();
        assert!(h.join().unwrap().unwrap_err().contains("急停"));
        // 没点动过不耽误
        let t0 = std::time::Instant::now();
        wait_jog(&k.state.serial).unwrap();
        assert!(t0.elapsed().as_millis() < 100);
    }

    /// 丢了几个 ok：写着时提醒一次，停止以后直接抬笔。机器说还在走（一笔很长很慢）就不算。
    #[test]
    fn lost_answers_are_told_and_stopping_still_lifts() {
        let spin = |m: &mut SerialManager, t: &MockTransport, st: &str, ms: u64| {
            let t0 = std::time::Instant::now();
            let mut alerts = Vec::new();
            while t0.elapsed().as_millis() < ms as u128 {
                if t.take_writes().concat().contains(&b'?') && !st.is_empty() {
                    t.push_rx(format!("<{st}|MPos:0.000,0.000,0.000|FS:0,0>\r\n"));
                }
                m.last_status_poll_ms = m.last_status_poll_ms.min(now_ms() - 400);
                m.tick();
                alerts.extend(m.last_alert.take());
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            alerts
        };
        let (mut m, t) = writing();
        m.hush.patience = 500;
        let text = m.status_text.clone();
        assert!(spin(&mut m, &t, "Run", 1300).is_empty(), "还在走，不提醒");
        assert_eq!(m.status_text, text);
        let a = spin(&mut m, &t, "Idle", 1500);
        assert!(a.len() == 1 && a[0].contains("急停"), "{a:?}");
        assert!(m.machine.streamer.is_running(), "只提醒，不自己停");
        m.stop_stream();
        assert!(m.manual_ready().is_err());
        t.take_writes();
        for _ in 0..200 {
            m.tick();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(sent(&t), [UP]);
        assert!(m.manual_ready().is_ok() && m.last_alert.take().unwrap().contains("没有回原点"));
        assert!(m.job.as_ref().unwrap().lost);
    }

    /// 写失败断开以后换个好的口连上：上次留下的错不算在新口头上。
    #[test]
    fn reconnecting_after_unplugging_stays_connected() {
        let (mut m, t) = writing();
        t.set_open(false);
        m.machine.port.write_byte(b'?');
        m.disconnect();
        let t2 = MockTransport::new();
        m.machine.connect(Box::new(t2.clone()), "MOCK", 115200, now_ms());
        t2.push_rx("Grbl 1.1h ['$' for help]\r\n");
        m.tick();
        m.tick();
        assert!(m.machine.port.is_open() && m.snapshot().connected, "{}", m.status_text);
    }

    /// 书写中改了抬落笔角度：等这一页写完再用，等着的时候不报旧值（会被心跳写回设置，换一档就把新值扔了）。
    #[test]
    fn new_pen_angle_waits_for_the_page_and_is_not_reported_back() {
        let (mut m, t) = online();
        let mut p = profile();
        m.reconfigure(&p);
        for _ in 0..12 {
            t.push_rx("ok\r\n");
            m.tick();
        }
        if let FirmwareSettings::Grbl(g) = &mut m.machine.controller.firmware {
            g.kv.insert(30, 1000.0);
        }
        assert!(m.snapshot().grbl_pen_up_pos.is_some());
        m.start_stream(&page()).unwrap();
        p.grbl.pen_up_pos += 7;
        m.reconfigure(&p);
        assert_eq!(m.snapshot().grbl_pen_up_pos, None);
        let mut q = p.clone();
        q.settings.extra.insert("tempo".into(), serde_json::json!({"cur": 0}));
        m.reconfigure(&q);
        for _ in 0..400 {
            t.push_rx("ok\r\n");
            m.tick();
        }
        assert!(!m.machine.streamer.is_busy());
        assert_eq!(m.snapshot().grbl_pen_up_pos, Some(p.grbl.pen_up_pos));
    }

    /// `G10 … Z0` 是设零点，不是落笔。
    #[test]
    fn zeroing_is_not_taken_for_a_pen_move() {
        let (mut m, _t) = online();
        m.machine.send(UP, true);
        m.machine.send("G10 P0 L20 X0.0Y0.0Z0", true);
        assert!(m.machine.controller.pen_is_up());
        m.machine.send("G1 X1Y1Z2F500", true);
        assert!(!m.machine.controller.pen_is_up());
        m.machine.send(UP, true);
        m.machine.send("G01X1Y1Z2F500", true);
        assert!(!m.machine.controller.pen_is_up());
    }

    #[test]
    fn broken_queue_file_is_kept_and_told() {
        let dir = std::env::temp_dir().join(format!("bh_badq_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("缓存的页面")).unwrap();
        std::fs::write(dir.join("缓存的页面/queue_7.gcode"), "G0 X1").unwrap();
        for (i, junk) in ["[{\"label\":\"甲\"", "\0\0\0\0"].iter().enumerate() {
            std::fs::write(dir.join("q.json"), junk).unwrap();
            let mut m = SerialManager::new(&profile());
            m.bind_queue_cache(dir.join("q.json"));
            let s = m.snapshot();
            assert!(s.alert_stop && s.last_alert.unwrap().contains("存坏了"));
            m.queue_add_items(vec![("乙".into(), None, "G0 X2".into(), 1)]);
            let bad = dir.join(if i == 0 { "q.json.bad" } else { "q.json.bad2" });
            assert_eq!(std::fs::read(bad).unwrap(), junk.as_bytes());
            assert_eq!(std::fs::read_to_string(dir.join("缓存的页面/queue_7.gcode")).unwrap(), "G0 X1", "原来的页没被盖掉");
            let mut m = SerialManager::new(&profile());
            m.bind_queue_cache(dir.join("q.json"));
            assert_eq!(m.queue.len(), 1);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disconnecting_before_pen_up_went_out_still_lifts() {
        let (mut m, t) = writing();
        m.stop_stream();
        assert!(!m.snapshot_is_streaming() && m.machine.streamer.is_busy(), "抬笔还排着");
        assert!(!sent(&t).contains(&UP.to_string()));
        m.disconnect();
        assert_eq!(sent(&t), [UP]);
        // 没点停止就断开也一样
        let (mut m, t) = writing();
        m.disconnect();
        assert_eq!(sent(&t), [UP]);
        // 机器照常应答时，抬笔、回原点按顺序发完就不算忙了
        let (mut m, t) = writing();
        m.stop_stream();
        for _ in 0..20 {
            t.push_rx("ok\r\n");
            m.tick();
        }
        assert!(!m.machine.streamer.is_busy());
        let v = sent(&t);
        assert_eq!(v[0], UP);
        assert!(goes_home(&v));
    }

    #[test]
    fn alarm_sends_nothing_and_leaves_unlock_usable() {
        let (mut m, t) = writing();
        t.push_rx("ALARM:1\r\n");
        m.tick();
        let v = sent(&t);
        assert!(v.is_empty(), "{v:?}");
        assert!(!m.machine.streamer.is_busy() && m.manual_ready().is_ok());
        assert!(m.job.as_ref().unwrap().lost);
        // 续写重新对原点：笔还落着，先抬起来再设零点
        m.machine.unlock();
        t.take_writes();
        m.resume_goto(0, true).unwrap();
        let v = sent(&t);
        assert_eq!(v[0], UP, "{v:?}");
        assert!(v[1].starts_with("G10"), "{v:?}");
    }

    fn servo(m: &mut SerialManager, t: GrblPenType) {
        if let FirmwareSettings::Grbl(g) = &mut m.machine.controller.firmware {
            g.pen_type = t;
        }
    }

    /// 写到第 `n` 行应答时暂停，机器应答完，再继续；返回暂停发的、继续发的头几行。
    fn pause_resume(m: &mut SerialManager, t: &MockTransport, g: &str, n: usize) -> (Vec<String>, Vec<String>) {
        m.start_stream(g).unwrap();
        for _ in 0..n {
            t.push_rx("ok\r\n");
            m.tick();
        }
        t.take_writes();
        m.toggle_pause();
        for _ in 0..300 {
            t.push_rx("ok\r\n");
            m.tick();
        }
        assert!(m.machine.streamer.is_paused());
        let a = sent(t);
        m.toggle_pause();
        m.tick();
        let mut b = sent(t);
        b.truncate(6);
        (a, b)
    }

    fn strokes_of(pen: &str) -> String {
        (0..200).map(|i| format!("{pen}G1 X{} Y{} F3000\n", i % 90, i % 70)).collect()
    }

    /// 外部文件的落笔行和本机设置不一样：暂停要抬笔，继续要照它原来的落下去。
    #[test]
    fn pausing_external_files_restores_their_own_pen_line() {
        let (mut m, t) = online();
        servo(&mut m, GrblPenType::Laser);
        let (a, b) = pause_resume(&mut m, &t, &format!("M5\nG0 X1 Y1\nM3 S90\n{}", strokes_of("")), 12);
        assert!(a.iter().any(|l| l.starts_with("M5")), "{a:?}");
        assert!(b.contains(&"M3 S90".to_string()), "{b:?}");
        // 激光点阵：只有开头一句 M3S0，后面单靠 S
        let (mut m, t) = online();
        servo(&mut m, GrblPenType::Laser);
        let (_, b) = pause_resume(&mut m, &t, &format!("M3S0\nG0 X1 Y1\n{}", strokes_of("S500\n")), 12);
        assert!(b.contains(&"M3 S500".to_string()), "{b:?}");
        // 步进抬笔、高度和设置不同
        let (mut m, t) = online();
        let (a, b) = pause_resume(&mut m, &t, &format!("G90\nG0 Z0.5\nG0 X1 Y1\nG1 Z4.2 F800\n{}", strokes_of("")), 12);
        assert!(a.contains(&UP.to_string()), "{a:?}");
        assert!(b.contains(&"G1G90 Z4.2F10000".to_string()), "{b:?}");
    }

    /// 英寸文件：暂停插进去的抬落笔按英寸写；停止前换回毫米；下一份没写单位的不会放大。
    #[test]
    fn inch_files_do_not_drive_the_pen_through_the_paper() {
        let (mut m, t) = online();
        let g = format!("G20\nG90\n{DOWN}\n{}", strokes_of(""));
        let (a, _) = pause_resume(&mut m, &t, &g, 12);
        assert!(m.machine.controller.is_inch());
        assert!(!a.contains(&DOWN.to_string()) && a.iter().any(|l| l.starts_with("G1G90 Z0.0F393.7")), "{a:?}");
        m.stop_stream();
        for _ in 0..20 {
            t.push_rx("ok\r\n");
            m.tick();
        }
        let v = sent(&t);
        let (mm, up) = (v.iter().position(|l| l == "G21").unwrap(), v.iter().position(|l| l == UP).unwrap());
        assert!(mm < up && !m.machine.controller.is_inch(), "{v:?}");
    }

    #[test]
    fn queue_pages_end_where_the_next_one_starts() {
        let (mut m, _t) = online();
        m.auto_set_zero = true;
        assert_eq!(m.way_home("G0 X5 Y5\nG1 X9 Y9\nG0 X0 Y0\n"), "");
        let w = m.way_home("G0 X5 Y5\nG1 X9 Y9\n");
        assert!(w.contains(UP) && w.contains("X0"), "{w}");
        assert!(m.way_home("G20\nG1 X1 Y1\n").starts_with("G21\n"));
        // 相对坐标说不清停在哪，一律回起点
        assert!(!m.way_home("G91\nG1 X1 Y1\nG90\n").is_empty());
        m.auto_set_zero = false;
        assert_eq!(m.way_home("G1 X9 Y9\n"), "");
    }

    #[test]
    fn a_sleeping_machine_says_so_instead_of_hanging() {
        let (mut m, t) = online();
        m.machine.sleep();
        let e = m.start_stream(&page()).unwrap_err();
        assert!(e.contains("急停") && m.manual_ready().is_err(), "{e}");
        t.push_rx("Grbl 1.1h ['$' for help]\r\n");
        m.tick();
        assert!(m.manual_ready().is_ok());
    }

    /// 开头几行：碰到第一段空走为止。
    fn head(t: &MockTransport) -> Vec<String> {
        sent(t).into_iter().take_while(|l| !l.starts_with("G0 X10")).collect()
    }

    #[test]
    fn starting_with_the_pen_down_lifts_before_zeroing() {
        // 点过「落笔」、自己在命令窗口发的落笔都算
        for raw in [false, true] {
            let (mut m, t) = online();
        m.auto_set_zero = true;
            if raw {
                m.machine.send(DOWN, true);
                m.note_manual(DOWN);
            } else {
                m.machine.pen(false);
            }
            t.push_rx("ok\r\n");
            m.tick();
            t.take_writes();
            m.start_stream(&page()).unwrap();
            let v = head(&t);
            assert_eq!(v[0], UP, "{v:?}");
            assert!(v[1].starts_with("G10") && !v[1].contains('Z'), "{v:?}");
        }
        // 笔抬着、抬笔高度是 0：和原来一样连 Z 一起设
        let (mut m, t) = online();
        m.auto_set_zero = true;
        m.machine.pen(true);
        t.push_rx("ok\r\n");
        m.tick();
        t.take_writes();
        m.start_stream(&page()).unwrap();
        assert!(head(&t)[0].ends_with("Z0"));
        // 「设零点」按钮也一样
        let (mut m, t) = online();
        m.auto_set_zero = true;
        m.machine.pen(false);
        t.take_writes();
        m.set_zero_by_hand();
        let v = sent(&t);
        assert!(v[0] == UP && v[1].starts_with("G10") && !v[1].contains('Z'), "{v:?}");
    }

    #[test]
    fn lift_height_other_than_zero_does_not_creep() {
        let (mut m, t) = online();
        m.auto_set_zero = true;
        let set = |m: &mut SerialManager| {
            if let FirmwareSettings::Grbl(g) = &mut m.machine.controller.firmware {
                (g.pen_type, g.z_on, g.z_off, g.z_speed) = (GrblPenType::Stepper, 0.0, 5.0, 10000);
            }
        };
        set(&mut m);
        m.start_stream(&page()).unwrap();
        assert!(head(&t)[0].ends_with("Z0"), "第一次不知道高度，照现在的算");
        m.emergency_stop();
        t.push_rx("Grbl 1.1h ['$' for help]\r\n");
        m.tick();
        t.push_rx("ok\r\nok\r\nok\r\nok\r\n");
        m.tick();
        set(&mut m);
        m.machine.pen(true);
        t.take_writes();
        m.start_stream(&page()).unwrap();
        let v = head(&t);
        assert!(v.iter().any(|l| l.starts_with("G10")) && v.iter().all(|l| !l.starts_with("G10") || !l.contains('Z')), "{v:?}");
    }

    #[test]
    fn stopping_goes_back_to_where_the_page_started() {
        let (mut m, t) = online();
        (m.machine.controller.app.offset_x, m.machine.controller.app.offset_y) = (5.0, -3.0);
        m.start_stream(&page()).unwrap();
        t.take_writes();
        m.stop_stream();
        for _ in 0..20 {
            t.push_rx("ok\r\n");
            m.tick();
        }
        let v = sent(&t);
        assert!(v.iter().any(|l| l.contains("X5.0Y-3.0")) && !goes_home(&v), "{v:?}");
    }

    #[test]
    fn unanswered_emergency_stop_does_not_leak_into_the_next_connection() {
        let (mut m, _t) = writing();
        m.emergency_stop();
        assert!(m.reset_recover);
        m.disconnect();
        assert!(!m.reset_recover);
        // 一直没有横幅：说出来，标记也清掉
        let (mut m, t) = writing();
        m.emergency_stop();
        m.snapshot();
        m.reset_at -= 5000;
        m.tick();
        let s = m.snapshot();
        assert!(!m.reset_recover && s.alert_stop && s.last_alert.unwrap().contains("没有响应急停"));
        t.push_rx("ALARM:1\r\n");
        m.tick();
        let s = m.snapshot();
        assert!(s.alert_stop && s.last_alert.unwrap().contains("「急停」"));
    }

    #[test]
    fn motors_off_marks_the_job_lost() {
        for l in ["M18", "m84", "$SLP"] {
            let (mut m, _t) = writing();
            m.note_manual(l);
            assert!(m.job.as_ref().unwrap().lost, "{l}");
        }
        let (mut m, _t) = writing();
        m.note_manual("M180");
        assert!(!m.job.as_ref().unwrap().lost);
    }

    #[test]
    fn relative_moves_do_not_leak_into_a_file() {
        let (mut m, t) = online();
        m.machine.send("G91", true);
        m.machine.send("G0 X1", true);
        t.push_rx("ok\r\nok\r\n");
        m.tick();
        t.take_writes();
        m.start_stream("G0 X10 Y10\nG1 X20 Y20 F500\n").unwrap();
        assert_eq!(head(&t)[0], "G90");
    }

    #[test]
    fn zero_set_by_aiming_keeps_the_pen_height() {
        let (mut m, t) = online();
        if let FirmwareSettings::Grbl(g) = &mut m.machine.controller.firmware {
            (g.pen_type, g.z_on, g.z_off, g.z_speed) = (GrblPenType::Stepper, 5.0, 2.0, 10000);
        }
        m.aim_goto(10.0, -20.0, true).unwrap();
        let v = sent(&t);
        let z = v.iter().find(|l| l.starts_with("G10")).unwrap_or_else(|| panic!("{v:?}"));
        assert!(z.contains('X') && z.contains('Y') && !z.contains('Z'), "只设 X、Y：{v:?}");
    }

    #[test]
    fn moving_the_origin_by_hand_marks_the_job_lost() {
        for (l, lost) in [("G92 X0 Y0", true), ("g10 l20 p1 x0", true), ("G21G92X0", true), ("$H", true), ("G1 X10 ; G92", false), ("G0 X92", false), ("$$", false), ("M114", false), ("G100", false)] {
            let (mut m, _t) = writing();
            assert!(!m.job.as_ref().unwrap().lost);
            m.note_manual(l);
            assert_eq!(m.job.as_ref().unwrap().lost, lost, "{l}");
        }
    }

    /// 队列、断点存不进硬盘：说一次，不一直弹。
    #[test]
    fn failing_to_save_is_told_once() {
        let tmp = std::env::temp_dir().join(format!("bh_nosave_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        // 该是文件的地方是个文件夹：写不进去
        let q = tmp.join("q.json");
        std::fs::create_dir_all(q.join("x")).unwrap();
        let mut m = SerialManager::new(&profile());
        m.bind_queue_cache(q.clone());
        let page = |n: &str| vec![(n.to_string(), None, "G0 X1Y1\nG1 X5Y5 F1200\n".to_string(), 1)];
        m.queue_add_items(page("页1"));
        assert!(m.snapshot().last_alert.is_some_and(|a| a.contains("队列")));
        m.queue_add_items(page("页2"));
        assert_eq!(m.snapshot().last_alert, None);
        // 能写了以后又坏掉：重新提醒
        std::fs::remove_dir_all(&q).unwrap();
        m.queue_add_items(page("页3"));
        assert!(q.is_file() && m.snapshot().last_alert.is_none());
        // 断点：目录的位置上是个文件
        std::fs::write(tmp.join("job"), "x").unwrap();
        let (mut m, _t) = online();
        m.bind_resume(tmp.join("job"));
        m.start_stream(&self::page()).unwrap();
        m.store.as_ref().unwrap().sync();
        m.save_job(true);
        assert!(m.snapshot().last_alert.is_some_and(|a| a.contains("断点")));
        m.store.as_ref().unwrap().sync();
        m.save_job(true);
        assert_eq!(m.snapshot().last_alert, None);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn refused_wind_down_lines_do_not_hold_the_port() {
        let (mut m, t) = writing();
        m.stop_stream();
        for _ in 0..20 {
            t.push_rx("error:9\r\n");
            m.tick();
        }
        assert!(!m.machine.streamer.is_busy() && m.manual_ready().is_ok());
    }

    #[test]
    fn firmware_restart_lifts_relative_and_never_goes_home() {
        let (mut m, t) = writing();
        t.push_rx("Grbl 1.1h ['$' for help]\r\n");
        m.tick();
        let v = sent(&t);
        assert!(!goes_home(&v) && !v.contains(&UP.to_string()), "{v:?}");
        let i = v.iter().position(|l| l == "G91").expect("按相对距离抬");
        assert_eq!(v[i..i + 3], ["G91", "G1 Z-5.0F10000", "G90"]);
        // 开了归零的，重启以后锁着：先解锁，跟着来的报错不盖掉「自己重启了」
        assert!(v[..i].contains(&"$X".to_string()), "{v:?}");
        t.push_rx("error:9\r\n");
        m.tick();
        let s = m.snapshot();
        let a = s.last_alert.unwrap();
        assert!(s.alert_stop && a.contains("自己重启了") && a.contains("笔有没有抬起") && !a.contains("固件报错"), "{a}");
        assert!(m.job.as_ref().unwrap().lost && !m.machine.streamer.is_busy());
        // 不知道笔在哪了：设零点以前不再自己走 Z
        t.push_rx("ok\r\nok\r\nok\r\nok\r\n");
        m.tick();
        stepper(&mut m);
        t.take_writes();
        assert!(m.resume_goto(0, false).is_err());
        m.resume_goto(0, true).unwrap();
        assert!(sent(&t)[0].starts_with("G10"));
    }

    #[test]
    fn emergency_stop_never_goes_home() {
        let (mut m, t) = writing();
        m.emergency_stop();
        t.push_rx("ALARM:3\r\n");
        m.tick();
        t.push_rx("Grbl 1.1h ['$' for help]\r\n");
        m.tick();
        let v = sent(&t);
        assert!(!goes_home(&v), "{v:?}");
        let i = v.iter().position(|l| l == "$X").unwrap();
        assert!(v[i..].contains(&UP.to_string()), "{v:?}");
        assert!(!m.status_text.contains("硬件警报"));
    }

    #[test]
    fn pen_state_is_right_after_changing_tempo() {
        let (mut m, _t) = online();
        for up in [false, true] {
            if let FirmwareSettings::Grbl(g) = &mut m.machine.controller.firmware {
                g.z_speed = 5000;
            }
            m.machine.send(if up { UP } else { DOWN }, true);
            assert_eq!(m.machine.controller.pen_is_up(), up);
        }
    }

    /// 一台会记参数的假写字机：`$N=` 存下来，`$$` 念出来，别的都回 ok。
    struct Fw {
        kv: Vec<(i32, f32)>,
        /// 参数一概不收。
        deaf: bool,
        all: Vec<String>,
    }

    impl Fw {
        fn new() -> Self {
            let mut kv: Vec<(i32, f32)> = vec![(100, 80.0), (101, 80.0), (102, 250.0), (110, 8000.0), (111, 8000.0), (112, 500.0)];
            kv.extend([(120, 1000.0), (121, 1000.0), (122, 200.0), (130, 300.0), (131, 200.0), (132, 50.0)]);
            Fw { kv, deaf: false, all: Vec::new() }
        }
        fn acc(&self) -> [f32; 3] {
            [120, 121, 122].map(|n| self.kv.iter().find(|x| x.0 == n).unwrap().1)
        }
        fn run(&mut self, m: &mut SerialManager, t: &MockTransport, rounds: usize) {
            for _ in 0..rounds {
                m.tick();
                for l in sent(t) {
                    if l == "$$" {
                        for (n, v) in &self.kv {
                            t.push_rx(format!("${n}={v:.3}\r\n"));
                        }
                    }
                    let set = l.strip_prefix('$').and_then(|x| x.split_once('=')).map(|(n, v)| (n.parse::<i32>().unwrap(), v.parse::<f32>().unwrap()));
                    if let (Some((n, v)), false) = (set, self.deaf) {
                        if let Some(x) = self.kv.iter_mut().find(|x| x.0 == n) {
                            x.1 = v;
                        }
                    }
                    t.push_rx(if set.is_some() && self.deaf { "error:3\r\n" } else { "ok\r\n" });
                    self.all.push(l);
                }
            }
        }
        fn plug(&mut self, dir: &std::path::Path, tempo: usize) -> (SerialManager, MockTransport) {
            let mut p = profile();
            p.settings.extra.insert("tempo".into(), serde_json::json!({"cur": tempo}));
            let mut m = SerialManager::new(&p);
            m.bind_accel(dir.join("a.json"));
            let t = MockTransport::new();
            m.machine.connect(Box::new(t.clone()), "MOCK", 115200, now_ms());
            t.push_rx("Grbl 1.1h ['$' for help]\r\n");
            stepper(&mut m);
            self.run(&mut m, &t, 6);
            self.all.clear();
            (m, t)
        }
    }

    fn accel_dir(n: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bh_accel_{n}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    const NORMAL: [f32; 3] = [1000.0, 1000.0, 200.0];
    const RAISED: [f32; 3] = [1500.0, 1500.0, 300.0];

    #[test]
    fn fast_raises_acceleration_and_puts_it_back() {
        let d = accel_dir("ok");
        let mut fw = Fw::new();
        let (mut m, t) = fw.plug(&d, 2);
        m.auto_sleep = true;
        m.start_stream(&page()).unwrap();
        assert!(m.snapshot().is_streaming, "准备的时候也算在写");
        fw.run(&mut m, &t, 12);
        assert_eq!(fw.acc(), RAISED);
        // 先等停稳、存好原值、核对过，才开始写
        let i = fw.all.iter().position(|l| l == "$120=1500.0").unwrap();
        assert_eq!(fw.all[i - 1], "G4 P0");
        let start = fw.all.iter().position(|l| l.starts_with("G1 X")).unwrap();
        assert!(fw.all[i..start].contains(&"$$".to_string()), "{:?}", &fw.all[..start]);
        assert!(d.join("a.json").is_file());
        // 别处看到的还是原值，写着的时候算用时也按原值
        assert_eq!(m.snapshot().motion.unwrap().a, NORMAL);
        assert_eq!(m.fw_snapshot().grbl.iter().find(|x| x.id == 120).unwrap().value, 1000.0);
        fw.run(&mut m, &t, 400);
        assert!(!m.snapshot().is_streaming);
        assert_eq!(fw.acc(), NORMAL);
        assert!(!d.join("a.json").exists() && m.params_ready().is_ok());
        assert_eq!(m.snapshot().last_alert, None);
        // 全页一行不少
        let got = fw.all.iter().filter(|l| l.starts_with("G1 X")).count();
        assert_eq!(got, 200);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn other_tempos_never_touch_the_machine_settings() {
        let d = accel_dir("no");
        for tempo in [0, 1] {
            let mut fw = Fw::new();
            let (mut m, t) = fw.plug(&d, tempo);
            m.start_stream(&page()).unwrap();
            fw.run(&mut m, &t, 300);
            assert!(!m.snapshot().is_streaming && !fw.all.iter().any(|l| l.starts_with('$')), "{:?}", fw.all);
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn acceleration_comes_back_after_power_cut_stop_and_emergency() {
        let d = accel_dir("cut");
        let mut fw = Fw::new();
        let (mut m, t) = fw.plug(&d, 2);
        m.start_stream(&page()).unwrap();
        fw.run(&mut m, &t, 15);
        m.disconnect();
        assert_eq!(fw.acc(), RAISED);
        assert!(m.snapshot().last_alert.is_some_and(|a| a.contains("下次")));
        // 换了一台碰巧一样快的机器：不动它
        let mut other = Fw::new();
        other.kv[0].1 = 100.0;
        for i in 0..3 {
            other.kv[6 + i].1 = RAISED[i];
        }
        let (mut o, ot) = other.plug(&d, 1);
        other.run(&mut o, &ot, 30);
        assert_eq!(other.acc(), RAISED);
        // 原来那台重新连上（程序也重开过）：自动改回，说一声
        let (mut m, t) = fw.plug(&d, 1);
        fw.run(&mut m, &t, 30);
        assert_eq!(fw.acc(), NORMAL);
        assert!(m.snapshot().last_alert.is_some_and(|a| a.contains("自动改回原值")));
        assert!(!d.join("a.json").exists());

        // 点停止
        let (mut m, t) = fw.plug(&d, 2);
        m.start_stream(&page()).unwrap();
        fw.run(&mut m, &t, 15);
        assert_eq!(fw.acc(), RAISED);
        m.stop_stream();
        fw.run(&mut m, &t, 30);
        assert_eq!(fw.acc(), NORMAL);
        // 还在准备就点停止：一行页面内容都不发
        fw.all.clear();
        m.start_stream(&page()).unwrap();
        m.stop_stream();
        fw.run(&mut m, &t, 30);
        assert!(!m.snapshot().is_streaming && fw.acc() == NORMAL && !fw.all.iter().any(|l| l.starts_with("G1 X")));
        // 急停
        m.start_stream(&page()).unwrap();
        fw.run(&mut m, &t, 15);
        assert_eq!(fw.acc(), RAISED);
        m.emergency_stop();
        t.push_rx("Grbl 1.1h ['$' for help]\r\n");
        fw.run(&mut m, &t, 30);
        // 解锁、抬笔的 ok 可能晚到，先不发参数
        assert_eq!(fw.acc(), RAISED);
        assert!(m.accel_returning());
        m.accel.quiet = 0;
        fw.run(&mut m, &t, 30);
        assert_eq!(fw.acc(), NORMAL);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// 急停以后应答一条一条分开到：改回加速度的每一行都要等到自己的 ok。
    #[test]
    fn late_answers_after_emergency_do_not_confuse_the_way_back() {
        let d = accel_dir("late");
        let mut fw = Fw::new();
        let (mut m, t) = fw.plug(&d, 2);
        m.start_stream(&page()).unwrap();
        fw.run(&mut m, &t, 15);
        assert_eq!(fw.acc(), RAISED);
        sent(&t);
        m.emergency_stop();
        t.push_rx("Grbl 1.1h ['$' for help]\r\n");
        m.tick();
        let first = sent(&t);
        assert!(first.contains(&"$$".to_string()) && first.contains(&"$X".to_string()), "{first:?}");
        for (n, v) in &fw.kv {
            t.push_rx(format!("${n}={v:.3}\r\n"));
        }
        t.push_rx("ok\r\n");
        m.tick();
        // `$$` 答完了，解锁、抬笔的还没答：这时发参数，后面两个 ok 就会算错
        for _ in first.iter().skip(1) {
            m.tick();
            assert_eq!(sent(&t), Vec::<String>::new());
            t.push_rx("ok\r\n");
        }
        m.tick();
        m.accel.quiet = 0;
        for want in ["G4 P0", "$120=1000.0", "$121=1000.0", "$122=200.0", "$$"] {
            for _ in 0..3 {
                m.tick();
            }
            assert_eq!(sent(&t), [want], "一行一行等应答");
            if want != "$$" {
                t.push_rx("ok\r\n");
            }
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// 退出、断开前要等加速度改回来；报警锁着、改不回去的不白等。
    #[test]
    fn leaving_waits_for_acceleration_to_come_back() {
        let d = accel_dir("leave");
        let mut fw = Fw::new();
        let (mut m, t) = fw.plug(&d, 1);
        m.start_stream(&page()).unwrap();
        fw.run(&mut m, &t, 15);
        m.stop_stream();
        assert!(!m.accel_returning(), "没动过加速度的不用等");
        m.disconnect();
        let (mut m, t) = fw.plug(&d, 2);
        m.start_stream(&page()).unwrap();
        fw.run(&mut m, &t, 15);
        assert_eq!(fw.acc(), RAISED);
        m.stop_stream();
        let mut n = 0;
        while m.snapshot().is_streaming || m.machine.streamer.is_busy() || m.accel_returning() {
            fw.run(&mut m, &t, 1);
            n += 1;
            assert!(n < 100);
        }
        assert!(fw.acc() == NORMAL && !d.join("a.json").exists() && !m.accel_on());
        // 报警锁着
        m.start_stream(&page()).unwrap();
        fw.run(&mut m, &t, 15);
        t.push_rx("ALARM:1\r\n");
        m.tick();
        assert!(m.accel_on() && !m.accel_returning());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// 一直改不回去：照提示什么都不改、点一次「应用」就能写回。
    #[test]
    fn apply_puts_acceleration_back_after_giving_up() {
        let d = accel_dir("giveup");
        let mut fw = Fw::new();
        let (mut m, t) = fw.plug(&d, 2);
        m.start_stream(&page()).unwrap();
        fw.run(&mut m, &t, 15);
        assert_eq!(fw.acc(), RAISED);
        fw.deaf = true;
        m.stop_stream();
        for _ in 0..8 {
            fw.run(&mut m, &t, 20);
            m.accel.next = 0;
        }
        assert!(m.snapshot().last_alert.is_some_and(|a| a.contains("直接点一次「应用」")));
        assert!(fw.acc() == RAISED && !m.accel_returning());
        fw.deaf = false;
        let shown: Vec<(i32, f32)> = m.fw_snapshot().grbl.iter().map(|x| (x.id, x.value)).collect();
        assert_eq!(m.fw_write_grbl(&shown).unwrap(), 3);
        fw.run(&mut m, &t, 10);
        // 窗口写完会自己再读一遍
        m.fw_read().unwrap();
        fw.run(&mut m, &t, 10);
        assert!(fw.acc() == NORMAL && !m.accel_on() && !d.join("a.json").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// 写到一半换快慢，剩余时间马上按新档算。
    #[test]
    fn eta_follows_a_tempo_change_at_once() {
        let mut slow = profile();
        slow.settings.extra.insert("tempo".into(), serde_json::json!({"cur": 0}));
        let mut m = SerialManager::new(&slow);
        let t = MockTransport::new();
        m.machine.connect(Box::new(t.clone()), "MOCK", 115200, now_ms());
        t.push_rx("Grbl 1.1h ['$' for help]\r\n");
        stepper(&mut m);
        let mut fw = Fw::new();
        fw.run(&mut m, &t, 6);
        let mut g = String::from("G0 X0 Y0\n");
        for i in 0..400 {
            g += &format!("G1 X{} Y0 F3000\n", if i % 2 == 0 { 200 } else { 0 });
        }
        m.start_stream(&g).unwrap();
        fw.run(&mut m, &t, 10);
        let t0 = now_ms();
        let left = |m: &mut SerialManager, now: i64| {
            let s = &mut m.machine.streamer;
            s.eta_ms(now) - s.elapsed_ms(now)
        };
        let before = left(&mut m, t0 + 20_000);
        let (from, to) = (m.baked, tempo::Ratio { feed: m.baked.feed * 2.0, ..m.baked });
        assert!(m.machine.streamer.rewrite_unsent(t0 + 20_000, |g| tempo::retime(g, MachineType::Grbl, from, to)));
        let after = left(&mut m, t0 + 20_000);
        let r = after as f64 / before as f64;
        assert!((0.45..0.62).contains(&r), "快一倍：{before} → {after}");
        assert!(!m.machine.streamer.rewrite_unsent(t0, |_| "G4 P0".into()), "行数对不上就不改");
    }

    #[test]
    fn machine_that_refuses_settings_still_writes() {
        let d = accel_dir("deaf");
        let mut fw = Fw::new();
        let (mut m, t) = fw.plug(&d, 2);
        fw.deaf = true;
        m.start_stream(&page()).unwrap();
        fw.run(&mut m, &t, 400);
        assert!(!m.snapshot().is_streaming && fw.acc() == NORMAL);
        assert_eq!(fw.all.iter().filter(|l| l.starts_with("G1 X")).count(), 200);
        assert_eq!(m.snapshot().last_alert, None, "不弹固件报错");
        assert!(!d.join("a.json").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// 队列换纸、准备时点暂停、写着时换回推荐。
    #[test]
    fn acceleration_with_queue_pause_and_switching() {
        let d = accel_dir("queue");
        let mut fw = Fw::new();
        let (mut m, t) = fw.plug(&d, 2);
        m.queue_add_items(vec![("页".into(), None, page(), 2)]);
        m.queue_start().unwrap();
        fw.run(&mut m, &t, 400);
        assert!(m.waiting_paper_change && fw.acc() == NORMAL, "等换纸时已经改回");
        m.queue_continue_after_paper_change().unwrap();
        m.toggle_pause();
        fw.run(&mut m, &t, 20);
        assert!(m.machine.streamer.is_paused() && fw.acc() == RAISED);
        // 换回推荐：这一页加速度不动，写完改回
        let mut p = profile();
        p.settings.extra.insert("tempo".into(), serde_json::json!({"cur": 1}));
        m.reconfigure(&p);
        m.toggle_pause();
        fw.run(&mut m, &t, 400);
        assert!(!m.queue_running && !m.snapshot().is_streaming && fw.acc() == NORMAL);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn queue_pages_keep_their_content_over_restarts() {
        let dir = std::env::temp_dir().join(format!("bh_queue_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let open = || {
            let mut m = SerialManager::new(&profile());
            m.bind_queue_cache(dir.join("q.json"));
            m
        };
        let add = |m: &mut SerialManager, n: &str| m.queue_add_items(vec![(n.into(), None, format!("G0 X1 Y1 ;{n}\n"), 1)]);
        let check = |m: &SerialManager, want: &[&str]| {
            let got: Vec<_> = m.queue.iter().map(|q| (q.label.as_str(), q.gcode.clone())).collect();
            let want: Vec<_> = want.iter().map(|n| (*n, format!("G0 X1 Y1 ;{n}\n"))).collect();
            assert_eq!(got, want);
        };
        let mut m = open();
        ["甲", "乙", "丙"].iter().for_each(|n| add(&mut m, n));
        let id = m.queue[0].id;
        m.queue_remove_items(&[id]).unwrap();
        let mut m = open();
        // 字节数一样的、不一样的都试
        add(&mut m, "丁");
        add(&mut m, "戊戊");
        check(&open(), &["乙", "丙", "丁", "戊戊"]);
        let mut m = open();
        let id = m.queue[1].id;
        m.queue_remove_items(&[id]).unwrap();
        add(&mut m, "己");
        check(&open(), &["乙", "丁", "戊戊", "己"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
