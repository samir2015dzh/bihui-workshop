//! 固件控制器：（基类）和四个方言子类
//!
//! 标准控制器通过 `dispatchEvent` 广播事件；这里把事件按顺序攒在 [`Controller`] 里，
//! 由 [`crate::Machine`] 取走并转给发送队列。

use std::sync::OnceLock;

use regex::Regex;

use crate::commands::{ebb, grbl, kat, marlin};
use crate::javafmt::{g_float, java_parse_float, java_parse_int};
use crate::port::Port;
use crate::settings::{AppSettings, EbbSettings, FirmwareSettings, GrblPenType, GrblSettings, MarlinPenType, MarlinSettings};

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
    /// 连着的时候固件又打出开机横幅：自己复位了，没应答的行不会再有 ok，位置也丢了。
    FirmwareReset,
    /// 原实现弹对话框的文字。
    Alert(String),
    /// 发送队列的事件；`aux` 为真表示是临时队列（写固件设置用的）发出的。
    Stream { aux: bool, event: StreamEvent },
}

/// G-code 的几样模态：运动方式（G0～G3）、相对坐标（G91）、单位（G20 英寸）、进给速度（F 后面原样的数）、
/// 主轴或激光（M3～M5 和 S 后面原样的数）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Modal {
    pub motion: Option<u8>,
    pub relative: Option<bool>,
    pub feed: Option<String>,
    pub inch: Option<bool>,
    pub spindle: Option<u8>,
    pub power: Option<String>,
}

impl Modal {
    /// 看一行发出去的 G-code，更新模态。
    pub fn absorb(&mut self, line: &str) {
        let b = line.as_bytes();
        let mut i = 0;
        while i < b.len() {
            let c = b[i].to_ascii_uppercase();
            i += 1;
            if !matches!(c, b'G' | b'F' | b'M' | b'S') {
                continue;
            }
            let start = i;
            while i < b.len() && (b[i].is_ascii_digit() || matches!(b[i], b'.' | b'-' | b'+' | b' ')) {
                i += 1;
            }
            let num = line[start..i].trim().replace(' ', "");
            if num.is_empty() {
                continue;
            }
            if c == b'F' {
                self.feed = Some(num);
            } else if c == b'S' {
                self.power = Some(num);
            } else if c == b'M' {
                if let Some(m) = num.parse().ok().filter(|m| (3..=5).contains(m)) {
                    self.spindle = Some(m);
                }
            } else if let Ok(g) = num.parse::<f32>() {
                // 带小数的是另一回事：G91.1 说的是圆弧的 I、J 按增量算，不是相对坐标
                if g.fract() != 0.0 {
                    continue;
                }
                match g as i32 {
                    0..=3 => self.motion = Some(g as u8),
                    90 => self.relative = Some(false),
                    91 => self.relative = Some(true),
                    // `$J=G21…` 只管点动自己，不改机器的单位
                    20 | 21 if !line.starts_with('$') => self.inch = Some(g == 20.0),
                    _ => {}
                }
            }
        }
    }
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
    /// 这次连接里发过抬笔或落笔，`pen_up` 说的是真的（刚连上、固件重启以后不知道笔在哪）。
    pen_known: bool,
    /// 笔现在的高低不是照本机设置来的（外部文件自己写的高度、功率，点阵图的 `M3S0`）：继续书写时要原样恢复的那一行。
    pen_line: Option<String>,
    /// 发过 `$SLP` 休眠了：Grbl 这时只认软复位，别的都不回应。
    asleep: bool,
    /// 发出去的行留下的模态：运动方式、绝对 / 相对坐标、进给速度（暂停插抬笔后要还原）。
    modal: Modal,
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

/// `G0`、`G1`、`G00`、`G01` 开头的走线（`G10` 设零点、`G17` 这些不算）。
fn is_move(t: &str) -> bool {
    let Some(r) = t.strip_prefix(['G', 'g']) else { return false };
    let n = r.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(r.len());
    r[..n].parse::<f32>().is_ok_and(|v| v == 0.0 || v == 1.0)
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
            pen_known: false,
            pen_line: None,
            asleep: false,
            modal: Modal::default(),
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
    /// 忘掉上次的状态（等下一次 `?` 的回答）：免得拿写之前的旧「Idle」当成已经停下了。
    pub fn forget_status(&mut self) {
        self.status = None;
    }
    pub fn port_name(&self) -> Option<&str> {
        self.port_name.as_deref()
    }
    pub fn baud(&self) -> i32 {
        self.baud
    }
    pub fn pen_is_up(&self) -> bool {
        self.pen_up
    }
    /// 这次连接里把笔落下去了、还没抬（刚连上、固件重启以后不知道，返回假）。
    pub fn pen_known_down(&self) -> bool {
        self.pen_known && !self.pen_up
    }
    /// 笔是程序抬起来的、高度没再动过，而且抬笔高度不是 0：这时把现在的高度记成 0，抬笔、落笔会整体挪一截。
    pub fn pen_lifted_off_zero(&self) -> bool {
        self.pen_known && self.pen_up && self.lift_height() != 0.0
    }
    /// 步进抬笔的机器抬笔走到的高度；舵机、激光这类和坐标无关，算 0。
    fn lift_height(&self) -> f32 {
        match &self.firmware {
            FirmwareSettings::Grbl(s) if s.pen_type == GrblPenType::Stepper => s.z_off,
            FirmwareSettings::Marlin(s) if matches!(s.pen_type, MarlinPenType::Stepper | MarlinPenType::EStepper) => s.pen_up_mm,
            _ => 0.0,
        }
    }
    /// 设零点指令，不动高度。
    pub fn set_zero_xy_command(&self) -> Option<String> {
        self.set_zero_command().map(|c| c.strip_suffix("Z0").map(str::to_string).unwrap_or(c))
    }
    /// 发出去的指令里最后停在相对坐标（点动以后）。
    pub fn is_relative(&self) -> bool {
        self.modal.relative == Some(true)
    }
    /// 发出去的指令里最后停在英寸（写过 G20 的外部文件）。
    pub fn is_inch(&self) -> bool {
        self.modal.inch == Some(true)
    }
    /// Grbl 正在休眠。
    pub fn is_asleep(&self) -> bool {
        self.asleep
    }
    /// 暂停后要原样恢复的抬落笔（见 `pen_line` 字段）；照本机设置的返回 `None`。
    pub fn pen_line(&self) -> Option<String> {
        self.pen_line.clone()
    }
    /// 固件重启了：不知道笔在哪了。
    pub fn forget_pen(&mut self) {
        self.pen_known = false;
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
    /// 现在的模态（暂停时记下来）。
    pub fn modal(&self) -> Modal {
        self.modal.clone()
    }

    /// 发了 `pen` 这行（暂停、继续时插的抬落笔）以后，把模态还原成 `saved` 要补发的一行；不用补时为 `None`。
    ///
    /// 步进笔的抬落是 `G1G90 Z..F..`：不还原的话，继续以后外部文件里只写过一次 F 的写字速度变成抬笔速度，
    /// 用相对坐标（G91）的被当成绝对坐标乱走。本程序自己生成的每一行都带 F 和绝对坐标，不受影响。
    pub fn modal_restore(pen: &str, saved: &Modal) -> Option<String> {
        let mut p = Modal::default();
        p.absorb(pen);
        let mut parts: Vec<String> = Vec::new();
        let mut motion = None;
        if p.motion.is_some() && saved.motion != p.motion && matches!(saved.motion, Some(0 | 1)) {
            motion = saved.motion;
        }
        if let (Some(_), Some(s)) = (p.relative, saved.relative) {
            if p.relative != saved.relative {
                parts.push(if s { "G91".into() } else { "G90".into() });
            }
        }
        if let (Some(pf), Some(sf)) = (&p.feed, &saved.feed) {
            if pf != sf {
                parts.push(format!("F{sf}"));
            }
        }
        if parts.is_empty() && motion.is_none() {
            return None;
        }
        // 光写 `F..` 一行 Marlin 不认，前面带上运动方式（没有坐标，不会动）
        let m = motion.or(p.motion).unwrap_or(1);
        parts.insert(0, format!("G{m}"));
        Some(parts.join(" "))
    }

    /// Grbl / Marlin / K_AT：照发出去的行记下笔现在是抬着还是落着（EBB 由 `track_sent` 记）。
    /// 暂停时按这个记下、继续时恢复：以前这三种固件一直当「落着」，在空走段暂停再继续就落笔，空走划出一道线。
    fn track_pen(&mut self, line: &str) {
        // 不比速度：书写中换快慢档，抬落笔的 F 马上变了，这一页早先生成的行还是旧的 F
        let key = |s: &str| s.split('F').next().unwrap_or_default().trim_end().to_string();
        let t = line.trim();
        let k = key(t);
        let inch = self.is_inch();
        let (up, raw) = if k == key(&self.pen_in(true, inch)) {
            (true, None)
        } else if k == key(&self.pen_in(false, inch)) {
            (false, None)
        } else if is_move(t) && t.contains(['X', 'Y']) && t.contains(['Z', 'E']) && self.dialect != Dialect::KAt {
            // 带笔锋的一笔：边走边改深浅，笔在纸上
            (false, None)
        } else if let Some(x) = self.read_pen(t) {
            x
        } else {
            return;
        };
        self.pen_up = up;
        self.pen_line = raw;
        self.pen_known = true;
    }

    /// 写法和本机设置不一样的抬落笔（外部文件、改设置以前排进队列的页、点阵图的 `S0`/`S1000`）：
    /// 看含义判断是抬是落，并给出继续书写时要原样恢复的那一行。和抬落笔无关的返回 `None`。
    /// 调用时 `modal` 已经记进了这一行。
    fn read_pen(&self, t: &str) -> Option<(bool, Option<String>)> {
        if t.starts_with('$') {
            return None;
        }
        let word = |c: char| -> Option<&str> {
            let i = t.to_ascii_uppercase().find(c)?;
            let rest = t[i + 1..].trim_start();
            let n = rest.find(|x: char| !(x.is_ascii_digit() || matches!(x, '.' | '-' | '+'))).unwrap_or(rest.len());
            (n > 0).then(|| &rest[..n])
        };
        let nearer_up = |v: f32, up: f32, down: f32| (v - up).abs() <= (v - down).abs();
        match &self.firmware {
            FirmwareSettings::Grbl(s) if s.pen_type != GrblPenType::Stepper => {
                let on = word('M').and_then(|m| m.parse::<u8>().ok()).filter(|m| (3..=5).contains(m));
                if on == Some(5) {
                    return Some((true, None));
                }
                // 单独的 `S500` 只有主轴（激光）开着才算数
                let m = self.modal.spindle.filter(|m| *m != 5 && (on.is_some() || word('S').is_some()))?;
                let Some(p) = &self.modal.power else { return Some((false, Some(format!("M{m}")))) };
                let v: f32 = p.parse().ok()?;
                let up = match s.pen_type {
                    GrblPenType::ServoBachin => nearer_up(v, s.pen_up_pos as f32, s.pen_down_pos as f32),
                    _ => v <= 0.0,
                };
                Some((up, Some(format!("M{m} S{p}"))))
            }
            FirmwareSettings::Marlin(s) if s.pen_type == MarlinPenType::Servo && self.dialect == Dialect::Marlin => {
                (word('M')? == "280").then_some(())?;
                let v: f32 = word('S')?.parse().ok()?;
                Some((nearer_up(v, s.pen_up_pos as f32, s.pen_down_pos as f32), Some(t.into())))
            }
            FirmwareSettings::Marlin(s) if s.pen_type == MarlinPenType::Fan && self.dialect == Dialect::Marlin => match word('M')? {
                "107" => Some((true, None)),
                "106" => Some((word('S').is_some_and(|v| v.parse() == Ok(0.0)), Some(t.into()))),
                _ => None,
            },
            _ => {
                let (axis, up, down, f) = self.lift().filter(|l| l.1 != l.2 && self.dialect != Dialect::KAt)?;
                // 相对坐标不知道停在多高；G92、G10、G28 不是抬落笔
                let g = word('G').map_or(Some(1), |g| g.parse::<f32>().ok().map(|g| g as i32));
                if self.is_relative() || word('X').is_some() || word('Y').is_some() || !matches!(g, Some(0 | 1 | 20 | 21 | 90)) {
                    return None;
                }
                let raw = word(axis)?;
                let (k, f) = if self.is_inch() { (25.4, g_float(f / 25.4)) } else { (1.0, format!("{f}")) };
                let v: f32 = raw.parse().ok()?;
                Some((nearer_up(v * k, up, down), Some(format!("G1G90 {axis}{raw}F{f}"))))
            }
        }
    }

    /// 靠步进电机抬落笔的机器：哪个轴、抬笔高度、落笔高度（毫米）、速度。
    fn lift(&self) -> Option<(char, f32, f32, f32)> {
        match &self.firmware {
            FirmwareSettings::Grbl(s) if s.pen_type == GrblPenType::Stepper => Some(('Z', s.z_off, s.z_on, s.z_speed as f32)),
            FirmwareSettings::Marlin(s) if s.pen_type == MarlinPenType::Stepper => Some(('Z', s.pen_up_mm, s.pen_down_mm, s.z_speed as f32)),
            FirmwareSettings::Marlin(s) if s.pen_type == MarlinPenType::EStepper => Some(('E', s.pen_up_mm, s.pen_down_mm, s.z_speed as f32)),
            _ => None,
        }
    }

    /// 机器停在英寸（`inch`）时用的抬落笔：高度、速度换成英寸，免得 5 毫米变成 5 英寸扎下去。
    pub fn pen_in(&self, up: bool, inch: bool) -> String {
        match self.lift() {
            Some((axis, u, d, f)) if inch && self.dialect != Dialect::KAt => {
                format!("G1G90 {axis}{}F{}", g_float(if up { u } else { d } / 25.4), g_float(f / 25.4))
            }
            _ => self.pen_command(up),
        }
    }

    /// 程序自己要动机器之前：停在英寸的先换回毫米。
    fn ensure_mm(&mut self, port: &mut Port) {
        if self.is_inch() {
            self.send(port, "G21", false);
        }
    }

    /// 这一行就是本机的抬笔或落笔指令（不比速度）。
    pub fn is_pen_line(&self, line: &str) -> bool {
        let key = |s: &str| s.split('F').next().unwrap_or_default().trim().to_string();
        [true, false].iter().any(|&up| key(line) == key(&self.pen_command(up)))
    }

    pub fn pen_command(&self, up: bool) -> String {
        match (self.dialect, &self.firmware) {
            (Dialect::Grbl, FirmwareSettings::Grbl(s)) => grbl::pen(s, up),
            (Dialect::Marlin, FirmwareSettings::Marlin(s)) => marlin::pen(s, up),
            (Dialect::KAt, _) => kat::pen(up),
            (Dialect::Ebb, _) => ebb::pen(&self.app, up),
            _ => String::new(),
        }
    }

    /// `b()`：回原点指令。设了偏移时，写之前笔所在的地方坐标是偏移量，不是 0：要回到那里，
    /// 不然停一次、再开始写，整页就挪一个偏移。
    pub fn home_command(&self) -> String {
        let (x, y) = (self.app.offset_x, self.app.offset_y);
        let plain = self.home_plain();
        if self.dialect == Dialect::Ebb || (x == 0.0 && y == 0.0) {
            return plain;
        }
        plain.replacen("X0Y0", &format!("X{}Y{}", g_float(x), g_float(y)), 1)
    }

    fn home_plain(&self) -> String {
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
        if self.dialect != Dialect::Ebb {
            self.modal.absorb(line);
            self.track_pen(line);
            if self.dialect == Dialect::Grbl && line.trim() == grbl::SLEEP {
                self.asleep = true;
            }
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
        self.pen_known = false;
        self.asleep = false;
        // 断开以后笔架可能被推动过，EBB 的步数作废：不然重连后点「回原点」照旧步数走一大段，撞上机架
        self.ebb_pos = (0, 0);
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
                // 校验和、行号不对这类错固件会接着回 `Resend: N`，自己重发就好，不是缺纸、传感器坏
                let l = line.to_ascii_lowercase();
                let resendable = l.contains("checksum") || l.contains("line number") || l.contains("last line");
                if line.starts_with("Error:") && !resendable {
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
            // 已经连上了又出横幅：固件自己复位了（舵机电流拉低电压、看门狗），缓冲里的行全丢了，位置也不对了
            if self.connected {
                self.emit(Event::FirmwareReset);
            }
            self.asleep = false;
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
                self.asleep = st.state == "Sleep";
                self.status = Some(st.state.clone());
                self.emit(Event::Status(grbl::status_display(&st.state)));
            }
            self.grbl_poll_counter = 0;
            return; // 状态行不记日志
        } else if line.starts_with("error") {
            // `$$` 被拒（报警锁定时回 error:9）：不会再有它的 ok 了，别把下一行的 ok 当成「设置读完」吞掉
            self.grbl_reading_settings = false;
            // 还会回报错就没睡着（正在走动时发 `$SLP` 会被拒）
            self.asleep = false;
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
        if self.connected && line == "start" {
            // Marlin 重启会先打一行 `start`
            self.emit(Event::FirmwareReset);
        }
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
        } else if let Some(c) = re(&MARLIN_RESEND, r"^Resend:\s*([0-9]+)\s*$").captures(line) {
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
        self.ensure_mm(port);
        if self.dialect.is_marlin_family() {
            self.send(port, marlin::ABSOLUTE, false);
        }
        let cmd = self.pen_command(up);
        self.send(port, &cmd, true);
    }

    /// 固件自己重启以后把笔抬起来。开着归零（`$22=1`）的 Grbl 重启后锁着，什么都不收，先解锁。坐标已经归零，靠 Z / E 轴步进抬笔的不能再走绝对位置
    /// （落着的地方成了 0，发 `Z0` 不动，还可能往下扎），按落笔到抬笔的距离相对抬；
    /// 重启前笔就抬着的不动。舵机、激光、风扇的指令和坐标无关，照常抬。
    pub fn lift_after_reset(&mut self, port: &mut Port) {
        if self.dialect == Dialect::Grbl {
            self.send(port, "$X", false);
        }
        let (axis, d, f) = match &self.firmware {
            FirmwareSettings::Grbl(s) if s.pen_type == GrblPenType::Stepper => ('Z', s.z_off - s.z_on, s.z_speed),
            FirmwareSettings::Marlin(s) if s.pen_type == MarlinPenType::Stepper => ('Z', s.pen_up_mm - s.pen_down_mm, s.z_speed),
            FirmwareSettings::Marlin(s) if s.pen_type == MarlinPenType::EStepper => ('E', s.pen_up_mm - s.pen_down_mm, s.z_speed),
            _ => {
                self.pen(port, true);
                return self.forget_pen();
            }
        };
        if self.pen_known_down() {
            self.send(port, "G91", false);
            self.send(port, &format!("G1 {axis}{}F{f}", g_float(d)), false);
            self.send(port, "G90", true);
        }
        self.forget_pen();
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
                self.ensure_mm(port);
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
        self.ensure_mm(port);
        match self.set_zero_command() {
            Some(cmd) => self.send(port, &cmd, true),
            None => self.ebb_pos = (0, 0),
        }
    }

    /// `g()`：回原点（Marlin/K_AT 先发 `G90` 不刷新）。
    pub fn go_home(&mut self, port: &mut Port) {
        self.ensure_mm(port);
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

    /// 外部文件开头常见的 G91.1 说的是圆弧，不是相对坐标：暂停后继续不能补一句 G91。
    #[test]
    fn g91_1_is_not_relative() {
        let mut m = Modal::default();
        m.absorb("G21 G90 G91.1");
        m.absorb("G1 X5 F800");
        assert_eq!((m.relative, m.motion), (Some(false), Some(1)));
        m.absorb("G38.2 Z-1");
        assert_eq!(m.motion, Some(1));
        let r = Controller::modal_restore("G1G90 Z5 F3000", &m).unwrap_or_default();
        assert!(!r.contains("G91"), "{r}");
        m.absorb("G91");
        assert_eq!(m.relative, Some(true));
    }
}
