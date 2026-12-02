//! 固件控制器：（基类）和四个方言子类
//! 。
//!
//! 标准控制器通过 `dispatchEvent` 广播事件；这里把事件按顺序攒在 [`Controller`] 里，
//! 由 [`crate::Machine`] 取走并转给发送队列。

use std::sync::OnceLock;

use regex::Regex;

use crate::commands::{ebb, grbl, kat, marlin};
use crate::javafmt::{java_parse_float, java_parse_int};
use crate::port::Port;
use crate::settings::{AppSettings, EbbSettings, FirmwareSettings, GrblSettings, MarlinSettings};

/// 机器类型，顺序。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Ebb,
    Grbl,
    Marlin,
    /// 自动换纸写字机（Marlin 的变种）。
    KAt,
}

impl Dialect {
    /// 收行结束符，：Grbl/EBB `\r\n`，Marlin/K_AT `\n`。
    /// （发出去的行一律以 `\n` 结尾，见 。）
    pub fn rx_delimiter(self) -> &'static str {
        match self {
            Self::Grbl | Self::Ebb => "\r\n",
            Self::Marlin | Self::KAt => "\n",
        }
    }

    /// 流控窗口，：Grbl 100、Marlin/K_AT 96、EBB -1（逐行等应答）。
    pub fn window(self) -> i32 {
        match self {
            Self::Grbl => grbl::WINDOW,
            Self::Marlin | Self::KAt => marlin::WINDOW,
            Self::Ebb => -1,
        }
    }

    /// 控制器方言注册名（同时对应 `<name>.json` 配置文件名）。
    pub fn java_name(self) -> &'static str {
        match self {
            Self::Ebb => "EBB",
            Self::Grbl => "Grbl",
            Self::Marlin => "Marlin",
            Self::KAt => "K_AT",
        }
    }

    /// 判断是否属于 Marlin 协议族（含自动换纸变体 `K_AT`）。
    pub fn is_marlin_family(self) -> bool {
        matches!(self, Self::Marlin | Self::KAt)
    }

    /// 无已保存配置时的默认固件参数。
    pub fn default_firmware(self) -> FirmwareSettings {
        match self {
            Self::Grbl => FirmwareSettings::Grbl(GrblSettings::default()),
            Self::Marlin | Self::KAt => FirmwareSettings::Marlin(MarlinSettings::default()),
            Self::Ebb => FirmwareSettings::Ebb(EbbSettings::default()),
        }
    }
}

/// 发送队列发出的事件。
#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    /// `"Progress"`：每次尝试发送前。
    Progress,
    /// `"Complete"`：队列、暂停队列、待应答都空了。
    Complete,
    /// `"Command_complete"`：带行号的一行收到了 ok。
    CommandComplete(i32),
    /// 逐行模式应答超时（仅 EBB 触发），自动推进下一条指令。
    ResponseTimeout,
}

/// 控制器和发送队列广播的事件。
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// `"FirmwareEventCommand Log"`：`>>> 发出的行`、`<<< 收到的行`、`连接成功` 等。
    Log(String),
    /// `"FirmwareEventConnected"`：识别出固件版本后。
    Connected { port: String, baud: i32 },
    /// `"FirmwareEventDisconnected"`。
    Disconnected,
    /// `"FirmwareEventResponse_OK"`。
    ResponseOk,
    /// `"FirmwareEventSettings"`：Grbl `$$` 读完（读设置期间的第一个 ok）。
    Settings,
    /// `"FirmwareEventStatus"`：Grbl 状态（已翻成中文）。
    Status(String),
    /// `"FirmwareEventError"`：Grbl `error:N` 的提示文字。
    Error(String),
    /// `"FirmwareEventResend"`：Marlin `Resend: N`。
    Resend(i32),
    /// Marlin SD 卡文件列表里的一项。
    FileListEntry(String),
    /// Marlin `File deleted...`。
    FileDeleted(String),
    /// Marlin `echo:M92/M201/M203 ...` 解析成功。
    MarlinSettingsUpdated,
    /// K_AT `paper ready`。
    PaperReady,
    /// 标准 弹对话框的文字。
    Alert(String),
    /// 发送队列的事件；`aux` 为真表示是临时队列（写固件设置用的）发出的。
    Stream { aux: bool, event: StreamEvent },
}

/// 协议层错误。
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ProtocolError {
    /// Grbl 点动要看版本号，还没识别出版本（抛异常）。
    #[error("固件版本未知：{0:?}")]
    UnknownVersion(Option<String>),
}

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("正则"))
}

static GRBL_VERSION: OnceLock<Regex> = OnceLock::new();
static GRBL_STATUS: OnceLock<Regex> = OnceLock::new();
static GRBL_SETTING: OnceLock<Regex> = OnceLock::new();
static MARLIN_VERSION: OnceLock<Regex> = OnceLock::new();
static MARLIN_RESEND: OnceLock<Regex> = OnceLock::new();
static EBB_VERSION: OnceLock<Regex> = OnceLock::new();

/// Grbl 状态报告 `<Idle|MPos:0.000,0.000,0.000|FS:0,0>` 拆开后的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrblStatus {
    /// 第一段（`Idle`、`Run`、`Hold:0` ...），标准 存进 。
    pub state: String,
    /// 按 `|` 和 `,` 拆开的全部段（第一段就是 `state`）。标准 只用第一段。
    pub fields: Vec<String>,
}

/// 的正则 `<(.*?)>`，内容按 `[\|\,]` 拆。
pub fn parse_grbl_status(line: &str) -> Option<GrblStatus> {
    let c = re(&GRBL_STATUS, r"<(.*?)>").captures(line)?;
    let inner = &c[1];
    let mut fields: Vec<String> = inner.split(['|', ',']).map(str::to_string).collect();
    if inner.contains(['|', ',']) {
        while fields.last().is_some_and(|s| s.is_empty()) {
            fields.pop();
        }
    }
    let state = fields.first().cloned().unwrap_or_default();
    Some(GrblStatus { state, fields })
}

/// 的正则 `\$(\d+)=([^ ]*)\s?\(?([^\)]*)?\)?`：`$N=V` → `(N, V)`。
/// 数字解析失败时返回 `None`。
pub fn parse_grbl_setting(line: &str) -> Option<(i32, f32)> {
    let c = re(&GRBL_SETTING, r"\$([0-9]+)=([^ ]*)\s?\(?([^)]*)?\)?").captures(line)?;
    Some((java_parse_int(&c[1])?, java_parse_float(&c[2])?))
}

/// 的正则 `[0-9]*\.[0-9]*`：`Grbl 1.1h ['$' for help]` → `1.1`。
pub fn parse_grbl_version(line: &str) -> Option<String> {
    re(&GRBL_VERSION, r"[0-9]*\.[0-9]*")
        .find(line)
        .map(|m| m.as_str().to_string())
}

/// 的正则 `[0-9]*\.[0-9]*\.[0-9]*`。
pub fn parse_marlin_version(line: &str) -> Option<String> {
    re(&MARLIN_VERSION, r"[0-9]*\.[0-9]*\.[0-9]*")
        .find(line)
        .map(|m| m.as_str().to_string())
}

/// 一行 Grbl 应答的分类（纯函数，方便单测；状态相关的处理在 [`Controller::handle_line`]）。
#[derive(Debug, Clone, PartialEq)]
pub enum GrblResponse {
    Ok,
    /// `error:N`：`code` 是 N（不是数字时为 `None`），`message` 是 标准 广播出去的文字。
    Error { code: Option<i32>, message: String },
    /// `ALARM:N`。标准 不解析它，只记日志（状态报告里的 `Alarm` 才会被翻成「警报」）。
    Alarm(String),
    Status(GrblStatus),
    /// 开机/复位横幅，带版本号。
    Banner { version: Option<String> },
    /// `$$` 的一行。
    Setting { id: i32, value: f32 },
    Other,
}

/// 按标准的判断顺序给一行 Grbl 应答分类（`$N=V` 不管是否在读设置都识别出来）。
pub fn classify_grbl(line: &str) -> GrblResponse {
    if line.eq_ignore_ascii_case("ok") {
        return GrblResponse::Ok;
    }
    if line.starts_with("Grbl") {
        return GrblResponse::Banner {
            version: parse_grbl_version(line),
        };
    }
    if let Some((id, value)) = parse_grbl_setting(line) {
        return GrblResponse::Setting { id, value };
    }
    if line.starts_with('<') {
        return match parse_grbl_status(line) {
            Some(s) => GrblResponse::Status(s),
            None => GrblResponse::Other,
        };
    }
    if line.starts_with("error") {
        let (code, message) = grbl_error(line);
        return GrblResponse::Error { code, message };
    }
    if let Some(rest) = line.strip_prefix("ALARM:") {
        return GrblResponse::Alarm(rest.to_string());
    }
    GrblResponse::Other
}

/// `error:N` → (N, 文字)。；行比 6 个字符短时 标准 抛异常，这里当空串。
fn grbl_error(line: &str) -> (Option<i32>, String) {
    let tail = line.get(6..).unwrap_or("");
    match java_parse_int(tail) {
        Some(n) => (Some(n), grbl::error_message(n)),
        None => (None, tail.to_string()),
    }
}

/// 一台机器的控制器状态。
#[derive(Debug, Clone)]
pub struct Controller {
    pub dialect: Dialect,
    pub app: AppSettings,
    pub firmware: FirmwareSettings,
    /// 固件版本。
    version: Option<String>,
    /// 是否已识别出固件（「已连接」）。
    connected: bool,
    /// Grbl 最近一次状态（英文原文）。
    status: Option<String>,
    /// 打开的端口名和波特率。
    port_name: Option<String>,
    baud: i32,
    /// 笔是否抬起（只有 EBB 会在发 `SP` 时更新它）。
    pen_up: bool,
    /// Grbl `k`：正在读 `$$`。
    grbl_reading_settings: bool,
    /// Grbl `l`：状态轮询开着。
    grbl_polling: bool,
    /// Grbl `o`：轮询计数（0 表示可以再发 `?`）。
    grbl_poll_counter: i32,
    /// Marlin `j`：正在收 SD 卡文件列表。
    marlin_listing: bool,
    /// EBB `h`、`i`：发出去的 `XM` 累计步数（回原点用）。
    ebb_pos: (i32, i32),
    events: Vec<Event>,
}

impl Controller {
    pub fn new(dialect: Dialect, app: AppSettings, firmware: FirmwareSettings) -> Self {
        Self {
            dialect,
            app,
            firmware,
            version: None,
            connected: false,
            status: None,
            port_name: None,
            baud: 0,
            pen_up: false,
            grbl_reading_settings: false,
            grbl_polling: false,
            grbl_poll_counter: 0,
            marlin_listing: false,
            ebb_pos: (0, 0),
            events: Vec::new(),
        }
    }

    // ---- 状态读取 ----

    /// `n()`：固件版本。
    pub fn version(&self) -> Option<&str> {
        self.version.as_deref()
    }
    /// `p()`：是否已连接（识别出固件）。
    pub fn is_connected(&self) -> bool {
        self.connected
    }
    /// `m()`：Grbl 状态原文（`Idle` 等）。
    pub fn status(&self) -> Option<&str> {
        self.status.as_deref()
    }
    pub fn port_name(&self) -> Option<&str> {
        self.port_name.as_deref()
    }
    pub fn baud(&self) -> i32 {
        self.baud
    }
    /// 。
    pub fn pen_is_up(&self) -> bool {
        self.pen_up
    }
    /// Grbl 是否正在读 `$$`。
    pub fn is_reading_settings(&self) -> bool {
        self.grbl_reading_settings
    }
    /// Grbl 状态轮询是否开着。
    pub fn is_status_polling(&self) -> bool {
        self.grbl_polling
    }
    /// EBB 累计步数。
    pub fn ebb_position(&self) -> (i32, i32) {
        self.ebb_pos
    }

    /// 取走攒下的事件。
    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    pub(crate) fn emit(&mut self, e: Event) {
        self.events.push(e);
    }

    fn log(&mut self, s: impl Into<String>) {
        self.events.push(Event::Log(s.into()));
    }

    // ---- 方言参数 ----

    /// `d()`。
    pub fn window(&self) -> i32 {
        self.dialect.window()
    }

    /// `c(String)`：这一行预计多少毫秒；只有 EBB 算，其余返回 -1。
    pub fn estimate_ms(&self, line: &str) -> i64 {
        match self.dialect {
            Dialect::Ebb => ebb::estimate_ms(line),
            _ => -1,
        }
    }

    // ---- 指令字符串 ----

    /// `b(boolean)`：抬/落笔指令。
    pub fn pen_command(&self, up: bool) -> String {
        match (self.dialect, &self.firmware) {
            (Dialect::Grbl, FirmwareSettings::Grbl(s)) => grbl::pen(s, up),
            (Dialect::Marlin, FirmwareSettings::Marlin(s)) => marlin::pen(s, up),
            (Dialect::KAt, _) => kat::pen(up),
            (Dialect::Ebb, _) => ebb::pen(&self.app, up),
            _ => String::new(),
        }
    }

    /// `b()`：回原点指令。
    pub fn home_command(&self) -> String {
        match self.dialect {
            Dialect::Grbl => grbl::home(),
            Dialect::Marlin | Dialect::KAt => marlin::home(&self.app),
            Dialect::Ebb => self.ebb_xm(
                self.ebb_pos.0.wrapping_neg() as f32,
                self.ebb_pos.1.wrapping_neg() as f32,
                self.app.jog_speed as f32,
                1,
            ),
        }
    }

    /// `c()`：设原点指令。
    pub fn set_zero_command(&self) -> Option<String> {
        match self.dialect {
            Dialect::Grbl => Some(grbl::set_zero(&self.app)),
            Dialect::Marlin | Dialect::KAt => Some(marlin::set_zero(&self.app)),
            Dialect::Ebb => None,
        }
    }

    fn ebb_mm_to_steps(&self) -> i32 {
        match &self.firmware {
            FirmwareSettings::Ebb(s) => s.mm_to_steps,
            _ => EbbSettings::default().mm_to_steps,
        }
    }

    fn ebb_xm(&self, dx: f32, dy: f32, speed: f32, mode: i32) -> String {
        ebb::xm(self.ebb_mm_to_steps(), dx, dy, speed, mode, None, None)
    }

    // ---- 发送 ----

    /// 发一行（自动补 `\n`），`flush` 为真时立即写出。
    /// 串口没开时只记日志「没有连接机器」。
    pub fn send(&mut self, port: &mut Port, line: &str, flush: bool) {
        if !port.is_open() {
            self.log("没有连接机器");
            return;
        }
        port.queue(&format!("{line}\n"));
        // )：记日志；EBB 的覆写还要记账，解析失败时 标准 抛异常，跳过刷新
        self.log(format!(">>> {line}"));
        if self.dialect == Dialect::Ebb
            && ebb::track_sent(line, &mut self.ebb_pos, &mut self.pen_up).is_err()
        {
            return;
        }
        if flush {
            port.flush();
        }
    }

    /// 串口打开后，`a(String, int)` 的各方言覆写：
    /// - Grbl：记下端口，发软复位字节 `0x18`（等固件回 `Grbl x.y` 横幅）；
    /// - Marlin/K_AT：记下端口，发 `M115`；
    /// - EBB：记下端口，发 `0x18`（写固件设置由 [`crate::Machine`] 接着做）。
    pub fn on_port_opened(&mut self, port: &mut Port, name: &str, baud: i32) {
        self.port_name = Some(name.to_string());
        self.baud = baud;
        match self.dialect {
            Dialect::Grbl | Dialect::Ebb => port.write_byte(grbl::RESET_BYTE),
            Dialect::Marlin | Dialect::KAt => self.send(port, marlin::HELLO, true),
        }
    }

    /// 基类部分：标记已连接、广播、记日志、清状态。
    fn mark_connected(&mut self) {
        self.connected = true;
        let port = self.port_name.clone().unwrap_or_default();
        self.emit(Event::Connected {
            port,
            baud: self.baud,
        });
        self.log("连接成功");
        self.status = None;
    }

    /// `o()`：串口关闭后。
    pub fn on_port_closed(&mut self) {
        self.connected = false;
        self.grbl_reading_settings = false;
        self.grbl_poll_counter = 0;
        self.marlin_listing = false;
        self.emit(Event::Disconnected);
        self.log("断开连接");
        if self.dialect == Dialect::Grbl {
            self.grbl_polling = false;
        }
    }

    // ---- 收行 ----

    /// `b(String)`：处理收到的一行。
    pub fn handle_line(&mut self, port: &mut Port, line: &str) {
        match self.dialect {
            Dialect::Grbl => self.handle_grbl(port, line),
            Dialect::Marlin => self.handle_marlin(line, false),
            Dialect::KAt => {
                self.handle_marlin(line, true);
                if line.starts_with("Error:") {
                    self.emit(Event::Alert(kat::ERROR_ALERT.to_string()));
                } else if line == "paper ready" {
                    self.emit(Event::PaperReady);
                }
            }
            Dialect::Ebb => self.handle_ebb(line),
        }
    }

    fn handle_grbl(&mut self, port: &mut Port, line: &str) {
        if line.eq_ignore_ascii_case("ok") {
            self.emit(Event::ResponseOk);
            if self.grbl_reading_settings {
                self.emit(Event::Settings);
                self.grbl_reading_settings = false;
            }
        } else if line.starts_with("Grbl") {
            if let Some(v) = parse_grbl_version(line) {
                self.version = Some(v);
            }
            self.mark_connected();
            self.request_settings(port);
            if self.app.update_status {
                self.start_status_polling();
            }
        } else if self.grbl_reading_settings
            && re(&GRBL_SETTING, r"\$([0-9]+)=([^ ]*)\s?\(?([^)]*)?\)?").is_match(line)
        {
            // 解析失败时直接忽略该行，避免异常中断收行循环
            if let Some((id, value)) = parse_grbl_setting(line) {
                if let FirmwareSettings::Grbl(s) = &mut self.firmware {
                    s.read_from_machine(id, value);
                }
            }
        } else if line.starts_with('<') {
            if let Some(st) = parse_grbl_status(line) {
                self.status = Some(st.state.clone());
                self.emit(Event::Status(grbl::status_display(&st.state)));
            }
            self.grbl_poll_counter = 0;
            return; // 状态行不记日志
        } else if line.starts_with("error") {
            let (_, message) = grbl_error(line);
            self.emit(Event::Error(message));
        }
        self.log(format!("<<< {line}"));
    }

    fn handle_marlin(&mut self, line: &str, kat: bool) {
        let is_banner = if kat {
            line.contains("K_AT")
        } else {
            line.starts_with("Marlin")
                || line.starts_with("echo:Marlin")
                || line.starts_with("FIRMWARE_NAME:Marlin")
        };
        let is_marlin_ok = !line.ends_with('\r')
            && (line.eq_ignore_ascii_case("ok")
                || (line.len() >= 3
                    && line.as_bytes()[..2].eq_ignore_ascii_case(b"ok")
                    && line.as_bytes()[2] == b' '));
        if !self.connected && is_banner {
            if let Some(v) = parse_marlin_version(line) {
                self.version = Some(v);
            }
            self.mark_connected();
        } else if let Some(rest) = line.strip_prefix("echo:") {
            if let FirmwareSettings::Marlin(s) = &mut self.firmware {
                if s.parse_settings(rest) {
                    self.emit(Event::MarlinSettingsUpdated);
                }
            }
        } else if is_marlin_ok {
            self.marlin_listing = false;
            self.emit(Event::ResponseOk);
        } else if line.starts_with("Error:") {
            self.marlin_listing = false;
        } else if let Some(c) = re(&MARLIN_RESEND, r"^Resend: ([0-9]+)$").captures(line) {
            if let Some(n) = java_parse_int(&c[1]) {
                self.emit(Event::Resend(n));
            }
        } else if line.starts_with("File deleted") {
            self.emit(Event::FileDeleted(line.to_string()));
        } else if line.eq_ignore_ascii_case("Begin file list") {
            self.marlin_listing = true;
        } else if line.eq_ignore_ascii_case("End file list") {
            self.marlin_listing = false;
        } else if self.marlin_listing {
            self.emit(Event::FileListEntry(line.to_string()));
        }
        self.log(format!("<<< {line}"));
    }

    fn handle_ebb(&mut self, line: &str) {
        self.log(format!("<<< {line}"));
        if line == "OK" {
            self.emit(Event::ResponseOk);
        } else if line.contains("Steamduino DrawCore") {
            self.version = Some(line.to_string());
            self.emit(Event::ResponseOk);
            self.mark_connected();
        } else if let Some(c) = re(&EBB_VERSION, r"^EBB.*?(Version.*)$").captures(line) {
            self.version = Some(c[1].to_string());
            self.emit(Event::ResponseOk);
            self.mark_connected();
        }
    }

    // ---- 动作 ----

    /// `a(boolean)`：抬/落笔。Marlin/K_AT 先发一行 `G90`（不刷新）。
    pub fn pen(&mut self, port: &mut Port, up: bool) {
        if self.dialect.is_marlin_family() {
            self.send(port, marlin::ABSOLUTE, false);
        }
        let cmd = self.pen_command(up);
        self.send(port, &cmd, true);
    }

    /// `a(float, float, float, float)`：点动（相对移动）。
    ///
    /// - Grbl：版本 ≥ 1.1 用 `$J=`，否则普通 `G21G91`；版本未知时返回错误；
    /// - Marlin/K_AT：先 `G91`（不刷新）再 `G0 X..Y..F..`；
    /// - EBB：`XM`（毫米换步数）。
    pub fn jog(&mut self, port: &mut Port, x: f32, y: f32, z: f32, f: f32) -> Result<(), ProtocolError> {
        match self.dialect {
            Dialect::Grbl => {
                let v = self.version.clone();
                let ge = v
                    .as_deref()
                    .and_then(grbl::version_at_least_1_1)
                    .ok_or(ProtocolError::UnknownVersion(v))?;
                let cmd = grbl::jog(ge, x, y, z, f);
                self.send(port, &cmd, true);
            }
            Dialect::Marlin | Dialect::KAt => {
                self.send(port, marlin::RELATIVE, false);
                self.send(port, &marlin::jog(x, y, f), true);
            }
            Dialect::Ebb => {
                let cmd = self.ebb_xm(x, y, f, 0);
                self.send(port, &cmd, true);
            }
        }
        Ok(())
    }

    /// `e()`：休眠 / 关电机。
    pub fn sleep(&mut self, port: &mut Port) {
        match self.dialect {
            Dialect::Grbl => self.send(port, grbl::SLEEP, true),
            Dialect::Marlin | Dialect::KAt => self.send(port, marlin::SLEEP, true),
            Dialect::Ebb => {
                let [a, b] = ebb::sleep_lines();
                self.send(port, &a, true);
                self.send(port, &b, true);
            }
        }
    }

    /// `f()`：设当前位置为原点。EBB 只清零累计步数，不发指令。
    pub fn set_zero(&mut self, port: &mut Port) {
        match self.set_zero_command() {
            Some(cmd) => self.send(port, &cmd, true),
            None => self.ebb_pos = (0, 0),
        }
    }

    /// `g()`：回原点（Marlin/K_AT 先发 `G90` 不刷新）。
    pub fn go_home(&mut self, port: &mut Port) {
        if self.dialect.is_marlin_family() {
            self.send(port, marlin::ABSOLUTE, false);
        }
        let cmd = self.home_command();
        self.send(port, &cmd, true);
    }

    /// `h()`：回机械原点。Grbl `$H`，Marlin/K_AT `G28 Z`，EBB 无。
    pub fn homing_cycle(&mut self, port: &mut Port) {
        match self.dialect {
            Dialect::Grbl => self.send(port, grbl::HOMING_CYCLE, true),
            Dialect::Marlin | Dialect::KAt => self.send(port, marlin::HOMING, true),
            Dialect::Ebb => {}
        }
    }

    /// `i()`：解锁。只有 Grbl（`$X`）。
    pub fn unlock(&mut self, port: &mut Port) {
        if self.dialect == Dialect::Grbl {
            self.send(port, grbl::UNLOCK, true);
        }
    }

    /// `j()`：复位。Grbl 发实时字节 `0x18`，EBB 发 `R`，Marlin 无。
    pub fn reset(&mut self, port: &mut Port) {
        match self.dialect {
            Dialect::Grbl => port.write_byte(grbl::RESET_BYTE),
            Dialect::Ebb => self.send(port, ebb::RESET, true),
            Dialect::Marlin | Dialect::KAt => {}
        }
    }

    /// Grbl `q()`：清空 `kv`，发 `$$`，进入读设置状态。
    pub fn request_settings(&mut self, port: &mut Port) {
        if let FirmwareSettings::Grbl(s) = &mut self.firmware {
            s.kv.clear();
        }
        self.send(port, grbl::READ_SETTINGS, true);
        self.grbl_reading_settings = true;
    }

    /// Grbl `k()`：打开状态轮询（之后由调用方每 500ms 调一次 [`Controller::status_tick`]）。
    pub fn start_status_polling(&mut self) {
        if self.dialect == Dialect::Grbl && !self.grbl_polling {
            self.grbl_polling = true;
        }
    }

    /// Grbl `l()`：关状态轮询。
    pub fn stop_status_polling(&mut self) {
        self.grbl_polling = false;
    }

    /// 轮询线程的一轮（标准 每轮之后 `sleep(500)`）：
    /// 计数为 0 时发 `?` 并计数加 1；否则只加 1，到 20（约 10 秒没回状态）归零重发。
    /// 收到 `<...>` 状态行时计数清零。返回轮询是否还在继续。
    pub fn status_tick(&mut self, port: &mut Port) -> bool {
        if !self.grbl_polling || !port.is_open() {
            return false;
        }
        if self.grbl_poll_counter == 0 {
            self.grbl_poll_counter += 1;
            port.write_byte(grbl::STATUS_BYTE);
        } else {
            self.grbl_poll_counter += 1;
            if self.grbl_poll_counter >= 20 {
                self.grbl_poll_counter = 0;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_grbl_lines() {
        assert_eq!(classify_grbl("ok"), GrblResponse::Ok);
        assert_eq!(classify_grbl("OK"), GrblResponse::Ok);
        assert_eq!(
            classify_grbl("Grbl 1.1h ['$' for help]"),
            GrblResponse::Banner {
                version: Some("1.1".into())
            }
        );
        assert_eq!(
            classify_grbl("Grbl 0.9j ['$' for help]"),
            GrblResponse::Banner {
                version: Some("0.9".into())
            }
        );
        assert_eq!(
            classify_grbl("error:9"),
            GrblResponse::Error {
                code: Some(9),
                message: grbl::error_message(9)
            }
        );
        assert_eq!(
            classify_grbl("error:Bad number format"),
            GrblResponse::Error {
                code: None,
                message: "Bad number format".into()
            }
        );
        assert_eq!(classify_grbl("ALARM:1"), GrblResponse::Alarm("1".into()));
        assert_eq!(
            classify_grbl("$110=8000.000"),
            GrblResponse::Setting { id: 110, value: 8000.0 }
        );
        // Grbl 0.9 的 $$ 行带说明
        assert_eq!(
            classify_grbl("$0=10 (step pulse, usec)"),
            GrblResponse::Setting { id: 0, value: 10.0 }
        );
        assert_eq!(classify_grbl("[MSG:'$H'|'$X' to unlock]"), GrblResponse::Other);
        assert_eq!(classify_grbl("$N0="), GrblResponse::Other);
    }

    #[test]
    fn status_split() {
        let s = parse_grbl_status("<Idle|MPos:1.000,2.500,0.000|FS:0,0|WCO:0.000,0.000,0.000>").unwrap();
        assert_eq!(s.state, "Idle");
        assert_eq!(
            s.fields,
            vec!["Idle", "MPos:1.000", "2.500", "0.000", "FS:0", "0", "WCO:0.000", "0.000", "0.000"]
        );
        // Grbl 0.9 格式
        let s = parse_grbl_status("<Run,MPos:5.529,0.560,7.000,WPos:1.529,-5.440,-0.000>").unwrap();
        assert_eq!(s.state, "Run");
        assert_eq!(s.fields.len(), 7);
        assert_eq!(parse_grbl_status("<>").unwrap().state, "");
        assert!(parse_grbl_status("<Idle|MPos").is_none());
    }

    #[test]
    fn versions() {
        assert_eq!(
            parse_marlin_version("FIRMWARE_NAME:Marlin 2.0.9.3 (Github) SOURCE_CODE_URL:..."),
            Some("2.0.9".into())
        );
        assert_eq!(parse_marlin_version("echo:Marlin bugfix"), None);
        assert_eq!(parse_grbl_version("Grbl"), None);
    }
}
