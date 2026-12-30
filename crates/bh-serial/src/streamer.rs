//! G-code 发送队列与流式流控引擎。
//!
//! ## 流控方式
//!
//! **按字节计数的窗口流控**（Grbl character-counting 协议）：
//! - 每行占用 `len + 1` 字节（含换行符 `\n`），追踪所有已发未应答的字节总和；
//! - 只要 `下一行字节数 + 在途字节数 < 窗口上限` 即继续下发（Grbl 为 100 字节，Marlin/K_AT 为 96 字节）；
//! - 每收到一个 `ok` 应答，从队头弹出已确认行并释放其窗口计数，再补发后续行；
//! - 本轮有新发送内容时一次性刷出发送缓冲。
//!
//! **逐行等应答**：当窗口为 -1（EBB）、非窗口队列或开启单步模式时，每次只发送一行并等待 `ok`。
//!
//! 时间戳由调用方以单调毫秒传入，便于确定性回放测试。

use std::collections::VecDeque;

use crate::commands::{kat, marlin, window_cost};
use crate::controller::{Controller, Dialect, Event, StreamEvent};
use crate::gcode_line::GcodeLine;
use crate::port::Port;

/// 开头规划缓冲灌满那一批 ok 是秒回的，过了这么多行才开始计速（`WARM_LINES`）。
const WARM_LINES: i32 = 16;
/// 估时用的名义加速度 mm/s²（`NOMINAL_ACCEL`）。
const NOMINAL_ACCEL: f64 = 500.0;
/// 每行固定开销，秒（`LINE_OVERHEAD`）。
const LINE_OVERHEAD: f64 = 0.004;

/// 的一个实例。
#[derive(Debug, Clone)]
pub struct Streamer {
    /// 发出的事件标成临时队列。
    aux: bool,
    /// `c`：待发队列。
    queue: VecDeque<GcodeLine>,
    /// `d`：任务进行中。
    running: bool,
    /// `e`：是否用窗口流控。
    windowed: bool,
    /// `f`：本次任务的全部行。
    lines: Vec<GcodeLine>,
    /// `g`：静态预计总时间（EBB 逐行估时之和；其它固件每行 -1，加起来是负数）。
    static_total_ms: i64,
    /// `h`：暂停中。
    paused: bool,
    /// 暂停抬笔指令尚在 `queue` 队头等待发出（若在发出前就恢复，直接撤回该抬笔行避免顺序反置）。
    pause_pen_queued: bool,
    /// 当前暂停开始的时刻，以及累计暂停毫秒数（避免暂停时长污染动态 ETA）。
    paused_at: Option<i64>,
    paused_accum_ms: i64,
    /// `i`：暂停时记下的笔状态。
    saved_pen_up: bool,
    /// 暂停时的模态，继续时插完抬落笔后还原。
    saved_modal: crate::controller::Modal,
    /// 暂停时笔的高低不是照本机设置来的，继续时原样恢复这一行。
    saved_pen_line: Option<String>,
    /// `j`：已发未应答。
    in_flight: VecDeque<GcodeLine>,
    /// `k`：暂停时挪出来的待发行。
    paused_queue: Vec<GcodeLine>,
    /// `l`：已发未应答的字节数。
    in_flight_bytes: i32,
    /// `m`：粗估速度的起点时刻。
    rate_start_ms: i64,
    /// `n`：起点之后发出的行数。
    sent_count: i32,
    /// `p`：完成后自动解除监听。
    auto_detach: bool,
    /// `b()` 调过了（不再收事件）。
    detached: bool,
    /// `q`：剩余预计执行时间（EBB 才有），超时判断用。
    remaining_ms: i64,
    /// `r`：有没有每秒一次的超时定时器。
    has_timer: bool,
    /// `s`：连续超时次数（收到 ok 时减 1）。
    timeouts: i32,
    /// `t`：最近一次写出的时刻。
    last_send_ms: i64,
    /// 最近一次收到 ok 的时刻。
    last_ok_ms: i64,
    /// `u`：Marlin 带行号校验和模式。
    numbered: bool,
    // ---- 动态预计时间 ----
    job_start: i64,
    last_line: i32,
    done_line: i32,
    rate_t: i64,
    rate_base: i32,
    warm: bool,
    cost_prefix: Vec<f64>,
    /// 估算的一秒实际用了多少毫秒；还没量出来是 0。
    last_rate: f64,
    /// 算 `cost_prefix` 时用的固件种类，写到一半改写了还要再算。
    marlin_family: bool,
    /// Marlin 重发：`Resend: N` 后面紧跟的那个 ok 是坏行的，不能算到重发的新行上。
    skip_ok: u32,
    /// 重发以后一行一行等应答，直到重发的行有了应答（不再一下灌满一整窗，免得又溢出、连锁重发）。
    resync: bool,
}

impl Streamer {
    /// 创建发送队列：主队列启用窗口流控与超时计时，固件参数写入按方言选择逐行或窗口模式。
    pub fn new(windowed: bool, timer: bool) -> Self {
        Self {
            aux: false,
            queue: VecDeque::new(),
            running: false,
            windowed,
            lines: Vec::new(),
            static_total_ms: 0,
            paused: false,
            pause_pen_queued: false,
            paused_at: None,
            paused_accum_ms: 0,
            saved_pen_up: false,
            saved_modal: Default::default(),
            saved_pen_line: None,
            in_flight: VecDeque::new(),
            paused_queue: Vec::new(),
            in_flight_bytes: 0,
            rate_start_ms: 0,
            sent_count: 0,
            auto_detach: false,
            detached: false,
            remaining_ms: 0,
            has_timer: timer,
            timeouts: 0,
            last_send_ms: 0,
            last_ok_ms: 0,
            numbered: false,
            job_start: 0,
            last_line: 0,
            done_line: 0,
            rate_t: 0,
            rate_base: 0,
            warm: false,
            cost_prefix: vec![0.0],
            last_rate: 0.0,
            marlin_family: false,
            skip_ok: 0,
            resync: false,
        }
    }

    pub(crate) fn set_aux(&mut self, aux: bool) {
        self.aux = aux;
    }

    fn emit(&self, ctrl: &mut Controller, e: StreamEvent) {
        ctrl.emit(Event::Stream {
            aux: self.aux,
            event: e,
        });
    }

    /// `a()`：完成后自动解除监听（临时队列用）。
    pub fn set_auto_detach(&mut self) {
        self.auto_detach = true;
    }

    /// `b()`：解除监听、停掉定时器。
    pub fn detach(&mut self) {
        self.detached = true;
        self.has_timer = false;
    }

    pub fn is_detached(&self) -> bool {
        self.detached
    }

    /// 最近收到 `ok` 确认的 1-based 指令行号（用于真机书写时画布实时进度上色）。
    pub fn done_line(&self) -> usize {
        self.done_line.max(0) as usize
    }

    /// 带正行号（`number > 0`）的有效载荷指令行数（不含 K_AT/SD 的 `M110 N0` 等前缀控制行），与 [`Self::done_line`] 口径一致。
    pub fn payload_line_count(&self) -> usize {
        self.lines.iter().filter(|l| l.number > 0).count()
    }

    /// `c()`：清空一切。
    pub fn clear(&mut self) {
        self.queue.clear();
        self.lines.clear();
        self.in_flight.clear();
        self.paused_queue.clear();
        self.running = false;
        self.paused = false;
        self.pause_pen_queued = false;
        self.paused_at = None;
        self.paused_accum_ms = 0;
        self.static_total_ms = 0;
        self.in_flight_bytes = 0;
        self.timeouts = 0;
        self.numbered = false;
        self.last_send_ms = 0;
        self.sent_count = 0;
        self.skip_ok = 0;
        self.resync = false;
    }

    /// `a(String...)`：装入若干行，行号从 1 起（不去首尾空白，不跳空行）。
    pub fn load_lines<S: AsRef<str>>(&mut self, ctrl: &Controller, lines: &[S]) {
        self.clear();
        for (i, l) in lines.iter().enumerate() {
            self.add_line(ctrl, l.as_ref(), i as i32 + 1);
        }
    }

    /// `a(String)`：一整段 G-code 按 `\n` 拆行，去首尾空白，跳过空行，行号从 1 起。
    pub fn load_text(&mut self, ctrl: &Controller, text: &str) {
        self.clear();
        let mut n = 1;
        for raw in text.split('\n') {
            let t = raw.trim();
            if !t.is_empty() {
                self.add_line(ctrl, t, n);
                n += 1;
            }
        }
    }

    /// `a(String, String)`：Marlin 写 SD 卡：`M110 N0`、`M28 {name}.gco`、带校验和的各行、`M29`。
    /// （标准 这里没有先 `c()` 清空。）
    pub fn load_sd_upload(&mut self, ctrl: &Controller, name: &str, text: &str) {
        self.clear();
        self.numbered = true;
        self.lines.push(GcodeLine::command("M110 N0"));
        self.lines.push(GcodeLine::command(&format!("M28 {name}.gco")));
        let mut n = 1;
        for raw in text.split('\n') {
            let t = raw.trim();
            if !t.is_empty() && self.add_line(ctrl, t, n) {
                n += 1;
            }
        }
        self.lines.push(GcodeLine::command("M29"));
    }

    /// `a(boolean, List)`：Marlin 带校验和发送（K_AT 换纸书写用）：先 `M110 N0`，各行带行号校验和。
    pub fn load_numbered<S: AsRef<str>>(&mut self, ctrl: &Controller, lines: &[S]) {
        self.clear();
        self.numbered = true;
        self.lines.push(GcodeLine::command("M110 N0"));
        let mut n = 1;
        for l in lines {
            let t = l.as_ref().trim();
            if !t.is_empty() && self.add_line(ctrl, t, n) {
                n += 1;
            }
        }
    }

    /// 私有 `a(String, int)`：带行号校验和模式下先剥除注释再算 `*cs`，防止 `; comment` 吞掉末尾校验和。
    fn add_line(&mut self, ctrl: &Controller, line: &str, n: i32) -> bool {
        let item = if self.numbered && n > 0 {
            let stripped = GcodeLine::new(line, n);
            if stripped.text.trim().is_empty() {
                return false;
            }
            GcodeLine {
                text: marlin::with_checksum(stripped.text.trim(), n),
                number: n,
            }
        } else {
            GcodeLine::new(line, n)
        };
        self.lines.push(item);
        self.static_total_ms += ctrl.estimate_ms(line);
        true
    }

    /// 本次任务的全部行（`f`）。
    pub fn lines(&self) -> &[GcodeLine] {
        &self.lines
    }

    /// 还没发的行数。
    pub fn queued(&self) -> usize {
        self.queue.len()
    }

    /// 已发未应答的行数。
    pub fn in_flight(&self) -> usize {
        self.in_flight.len()
    }

    /// 已发未应答的字节数（`l`）。
    pub fn in_flight_bytes(&self) -> i32 {
        self.in_flight_bytes
    }

    /// `i()`。
    pub fn is_running(&self) -> bool {
        self.running
    }

    /// `j()`。
    /// 还有事没完：在跑，或者停止以后收尾的抬笔、回原点还没发完、发出去的还没等到应答。
    /// 这时开新任务会把旧的在途记录清掉，旧行的 ok 记到新行上，固件接收缓冲溢出。
    pub fn is_busy(&self) -> bool {
        self.running || !self.in_flight.is_empty() || !self.queue.is_empty()
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// 已用有效书写时间（毫秒，暂停期间自动冻结，与 `eta_ms` 同口径，避免出现已用时 > 预计总时）。
    pub fn elapsed_ms(&self, now: i64) -> i64 {
        if !self.running {
            return 0;
        }
        let eff_now = self.paused_at.unwrap_or(now);
        (eff_now - self.job_start - self.paused_accum_ms).max(0)
    }

    /// `h()`：进度 `(总行数 - 待发行数 - 暂停暂存数) / 总行数`。
    pub fn progress(&self) -> f32 {
        if self.lines.is_empty() {
            return 0.0;
        }
        let pending = self.queue.len().saturating_add(self.paused_queue.len());
        let done = self.lines.len().saturating_sub(pending);
        (done as f32 / self.lines.len() as f32).clamp(0.0, 1.0)
    }

    /// `d()`：预计总时间（毫秒，含已用时间；暂停期间冻结计速时钟）。
    ///
    /// - EBB（每行能估时，`g >= 0`）：待发或暂停队列非空时返回静态总时间，否则 0；
    /// - 其它：按已回 ok 的行和每行 G-code 估出的相对耗时动态推算。
    pub fn eta_ms(&mut self, now: i64) -> i64 {
        if self.static_total_ms >= 0 {
            return if self.queue.is_empty() && self.paused_queue.is_empty() {
                0
            } else {
                self.static_total_ms
            };
        }
        if !self.running || self.last_line <= 0 {
            return 0;
        }
        let eff_now = self.paused_at.unwrap_or(now);
        let elapsed = (eff_now - self.job_start - self.paused_accum_ms).max(0);
        let p = |i: i32| -> f64 {
            let i = (i.max(0) as usize).min(self.cost_prefix.len() - 1);
            self.cost_prefix[i]
        };
        let done_cost = p(self.done_line) - p(self.rate_base);
        let remaining_cost = (p(self.last_line) - p(self.done_line)).max(0.0);
        if !self.paused && self.warm && done_cost > 0.0 && eff_now > self.rate_t {
            self.last_rate = (eff_now - self.rate_t) as f64 / done_cost;
            return elapsed.saturating_add(java_round_f64(self.last_rate * remaining_cost).max(0));
        }
        if self.last_rate > 0.0 {
            return elapsed.saturating_add(java_round_f64(self.last_rate * remaining_cost).max(0));
        }
        if self.sent_count > 0 {
            let span = (eff_now - self.rate_start_ms).max(0) as f64;
            let per_line = span / self.sent_count as f64;
            return elapsed.saturating_add(
                java_round_f64(per_line * (self.last_line - self.done_line).max(0) as f64).max(0),
            );
        }
        0
    }

    /// `buildCost()`：按行号算每行相对耗时的前缀和。Grbl 的 `G4 P` 是秒，Marlin 的是毫秒、`S` 是秒。
    fn build_cost(&mut self) {
        let marlin_family = self.marlin_family;
        let n = self.last_line.max(0) as usize;
        let mut cost = vec![0f64; n + 1];
        let (mut x, mut y, mut z, mut feed) = (0f64, 0f64, 0f64, 1000f64);
        for p in &self.lines {
            let ln = p.number;
            if ln <= 0 || ln > self.last_line {
                continue;
            }
            // 按字节扫，不分配：一页几万行，开始写之前要整个扫完
            let s = p.text.as_bytes();
            let mut t = LINE_OVERHEAD;
            let mut dwell = false;
            let (mut nx, mut ny, mut nz) = (x, y, z);
            let (mut pv, mut sv) = (f64::NAN, f64::NAN);
            let mut i = 0;
            while i < s.len() {
                let k = s[i].to_ascii_uppercase();
                if !k.is_ascii_uppercase() {
                    i += 1;
                    continue;
                }
                let mut j = i + 1;
                while j < s.len()
                    && (s[j].is_ascii_digit() || s[j] == b'.' || s[j] == b'-' || (s[j] == b' ' && j == i + 1))
                {
                    j += 1;
                }
                let Ok(v) = std::str::from_utf8(&s[i + 1..j]).unwrap_or("").trim().parse::<f64>() else {
                    i += 1;
                    continue;
                };
                match k {
                    b'G' => {
                        if v == 4.0 {
                            dwell = true;
                        }
                    }
                    b'F' => {
                        if v > 0.0 {
                            feed = v;
                        }
                    }
                    b'X' => nx = v,
                    b'Y' => ny = v,
                    b'Z' => nz = v,
                    b'P' => pv = v,
                    b'S' => sv = v,
                    _ => {}
                }
                i = j; // i = j - 1，再 i++
            }
            if dwell {
                if pv.is_finite() && pv > 0.0 {
                    t += if marlin_family { pv / 1000.0 } else { pv };
                } else if sv.is_finite() && sv > 0.0 {
                    t += sv;
                }
            } else if nx.is_finite() && ny.is_finite() && nz.is_finite() {
                let d = ((nx - x).powi(2) + (ny - y).powi(2) + (nz - z).powi(2)).sqrt();
                if d > 0.0 {
                    let vel = feed / 60.0;
                    t += if d >= vel * vel / NOMINAL_ACCEL {
                        d / vel + vel / NOMINAL_ACCEL
                    } else {
                        2.0 * (d / NOMINAL_ACCEL).sqrt()
                    };
                }
                x = nx;
                y = ny;
                z = nz;
            }
            cost[ln as usize] += t;
        }
        self.cost_prefix = vec![0f64; n + 1];
        for i in 1..=n {
            self.cost_prefix[i] = self.cost_prefix[i - 1] + cost[i];
        }
    }

    fn acked(&mut self, line: i32, now: i64) {
        if line <= self.done_line {
            return;
        }
        self.done_line = line;
        if !self.warm && self.done_line - self.rate_base >= WARM_LINES {
            self.warm = true;
            self.rate_t = now;
            self.rate_base = self.done_line;
        }
    }

    fn reset_rate(&mut self, now: i64) {
        self.rate_t = now;
        self.rate_base = self.done_line;
        self.warm = false;
    }

    /// 还没发出去的行整体改写（写到一半换快慢），剩余时间跟着重算；行数不能变，变了就不动、返回假。
    pub fn rewrite_unsent(&mut self, now: i64, f: impl FnOnce(&str) -> String) -> bool {
        // 按改之前的行算出「估的 1 秒实际走多久」，改完接着用
        self.eta_ms(now);
        let rows = || self.queue.iter().chain(&self.paused_queue);
        let old: Vec<&str> = rows().map(|l| l.text.as_str()).collect();
        let new = f(&old.join("\n"));
        let new: Vec<&str> = new.lines().collect();
        if new.len() != old.len() {
            return false;
        }
        // 行号是连着的：第一条带行号的行排在哪，后面的就往后数
        let base = self.lines.iter().position(|l| l.number > 0).unwrap_or(0);
        for (l, t) in self.queue.iter_mut().chain(&mut self.paused_queue).zip(new) {
            l.text = t.to_string();
            if l.number > 0 {
                if let Some(x) = self.lines.get_mut(base + l.number as usize - 1).filter(|x| x.number == l.number) {
                    x.text.clone_from(&l.text);
                }
            }
        }
        self.build_cost();
        self.reset_rate(self.paused_at.unwrap_or(now));
        true
    }

    /// `e()`：开始发送。
    pub fn start(&mut self, ctrl: &mut Controller, port: &mut Port, now: i64) {
        if self.running {
            return;
        }
        self.begin(ctrl, now);
        self.send_more(ctrl, port, now);
    }

    fn begin(&mut self, ctrl: &mut Controller, now: i64) {
        self.running = true;
        self.paused = false;
        self.pause_pen_queued = false;
        self.paused_at = None;
        self.paused_accum_ms = 0;
        self.paused_queue.clear();
        self.in_flight.clear();
        self.in_flight_bytes = 0;
        self.rate_start_ms = now;
        self.sent_count = 0;
        self.timeouts = 0;
        self.remaining_ms = 0;
        self.skip_ok = 0;
        self.resync = false;
        self.queue.clear();
        self.queue.extend(self.lines.iter().cloned());
        self.job_start = now;
        self.done_line = 0;
        self.last_line = self.lines.iter().map(|l| l.number).fold(0, i32::max);
        self.marlin_family = ctrl.dialect.is_marlin_family();
        self.build_cost();
        self.last_rate = 0.0;
        self.reset_rate(now);
    }

    /// 开始，但一行都不发、直接处在暂停里（K_AT「进纸后暂停」：纸一进好就停，不先写一小段）。
    /// 点继续时先补抬笔，再接着发。
    pub fn start_paused(&mut self, ctrl: &mut Controller, now: i64) {
        if self.running {
            return;
        }
        self.begin(ctrl, now);
        self.paused = true;
        self.paused_at = Some(now);
        self.paused_queue.extend(self.queue.drain(..));
        self.saved_pen_up = true;
        self.saved_pen_line = None;
        self.saved_modal = ctrl.modal();
    }

    /// `f()`：暂停 / 继续（切换）。
    ///
    /// 暂停：把待发行挪进暂停队列，记下笔状态，只发一行抬笔；
    /// 继续：待发行挪回来，队头插一行恢复原来笔状态的指令（若暂停抬笔尚未发出则直接撤回，防止落笔后再抬笔）。
    /// 两种情况都只在没有已发未应答的行时立即尝试发送。
    pub fn toggle_pause(&mut self, ctrl: &mut Controller, port: &mut Port, now: i64) {
        if !self.running {
            return;
        }
        self.paused = !self.paused;
        if !self.paused {
            if let Some(t0) = self.paused_at.take() {
                self.paused_accum_ms = self.paused_accum_ms.saturating_add((now - t0).max(0));
            }
            self.rate_start_ms = now;
            self.sent_count = 0;
            self.reset_rate(now);
            let pen_was_not_sent = self.pause_pen_queued && !self.queue.is_empty();
            if pen_was_not_sent {
                self.queue.pop_front();
            }
            self.pause_pen_queued = false;
            self.queue.extend(self.paused_queue.drain(..));
            // 暂停前笔是抬着的就保持抬着（Grbl / Marlin / K_AT 以前一律当落着，空走段暂停再继续会落笔划线）
            if !pen_was_not_sent {
                // 暂停插的抬笔改了模态（步进笔是 `G1G90 Z..F..`），继续前补一行还原
                let inch = self.saved_modal.inch == Some(true);
                let pen = self.saved_pen_line.take().unwrap_or_else(|| ctrl.pen_in(self.saved_pen_up, inch));
                if let Some(r) = Controller::modal_restore(&pen, &self.saved_modal) {
                    self.queue.push_front(GcodeLine::command(&r));
                }
                self.queue.push_front(GcodeLine::command(&pen));
                // 暂停期间手动动过机器，单位换成了毫米
                if inch && !ctrl.is_inch() {
                    self.queue.push_front(GcodeLine::command("G20"));
                }
            }
        } else {
            self.paused_at = Some(now);
            self.paused_queue.extend(self.queue.drain(..));
            self.saved_pen_up = ctrl.pen_is_up();
            self.saved_modal = ctrl.modal();
            self.saved_pen_line = ctrl.pen_line();
            self.queue.push_front(GcodeLine::command(&ctrl.pen_in(true, ctrl.is_inch())));
            self.pause_pen_queued = true;
        }
        if self.in_flight.is_empty() {
            self.send_more(ctrl, port, now);
        }
    }

    /// `g()`：停止：清空待发与暂停暂存，发抬笔 + 回原点（K_AT 是抬笔 + `G0 X290 F3000` + `G0 Y420 F8000`）。
    pub fn stop(&mut self, ctrl: &mut Controller, port: &mut Port, now: i64) {
        self.queue.clear();
        self.paused_queue.clear();
        self.paused = false;
        self.pause_pen_queued = false;
        self.paused_at = None;
        self.running = false;
        if ctrl.dialect != Dialect::KAt {
            self.queue.push_front(GcodeLine::command(&ctrl.home_command()));
        } else {
            self.queue.push_front(GcodeLine::command(&kat::eject_y()));
            self.queue.push_front(GcodeLine::command(&kat::eject_x()));
        }
        self.queue.push_front(GcodeLine::command(&ctrl.pen_command(true)));
        if ctrl.is_inch() {
            self.queue.push_front(GcodeLine::command("G21"));
        }
        if self.in_flight.is_empty() {
            self.send_more(ctrl, port, now);
        }
    }

    /// 供桌面端在固件返回 `error:xx` 时释放单条已发指令占用的流控窗口，防止单行报错永久卡在 99%。
    pub fn ack_error(&mut self, ctrl: &mut Controller, port: &mut Port, now: i64) {
        if !self.in_flight.is_empty() {
            self.on_ok(ctrl, port, now);
        }
    }

    /// 报警、固件重启时整单作废：待发的、在途的（不会再有应答了）全清掉，什么也不发。
    /// 这时坐标已经不可信，不能像 [`Self::stop`] 那样回原点。
    pub fn emergency_abort(&mut self) {
        self.queue.clear();
        self.paused_queue.clear();
        self.in_flight.clear();
        self.in_flight_bytes = 0;
        self.running = false;
        self.paused = false;
        self.pause_pen_queued = false;
        self.paused_at = None;
        self.skip_ok = 0;
        self.resync = false;
    }

    /// `k()`：尽量多发（见模块说明的流控规则）。
    fn send_more(&mut self, ctrl: &mut Controller, port: &mut Port, now: i64) {
        self.emit(ctrl, StreamEvent::Progress);
        if self.queue.is_empty() && self.paused_queue.is_empty() && self.in_flight.is_empty() && self.running {
            self.running = false;
            // 暂停时正好全发完了：写完就是写完，别留个「已暂停」
            self.paused = false;
            self.pause_pen_queued = false;
            self.paused_at = None;
            self.emit(ctrl, StreamEvent::Complete);
            if self.auto_detach {
                self.detach();
            }
            return;
        }
        let mut sent = false;
        while let Some(front) = self.queue.front() {
            let cost = window_cost(&front.text);
            let window = ctrl.window();
            let est = ctrl.estimate_ms(&front.text);
            if est > 0 {
                self.remaining_ms += est;
            } else if est == 0 && self.remaining_ms == 0 && self.has_timer {
                self.remaining_ms = 50;
            }
            if window == -1 || !self.windowed || ctrl.app.single_step {
                let item = self.queue.pop_front().expect("队头存在");
                if self.paused && self.pause_pen_queued {
                    self.pause_pen_queued = false;
                }
                ctrl.send(port, &item.text, false);
                self.in_flight.push_back(item);
                self.in_flight_bytes += cost;
                self.sent_count += 1;
                sent = true;
                break;
            }
            if !self.in_flight.is_empty() && (self.resync || cost + self.in_flight_bytes >= window) {
                break;
            }
            let item = self.queue.pop_front().expect("队头存在");
            if self.paused && self.pause_pen_queued {
                self.pause_pen_queued = false;
            }
            ctrl.send(port, &item.text, false);
            self.in_flight.push_back(item);
            self.in_flight_bytes += cost;
            self.sent_count += 1;
            sent = true;
        }
        if sent {
            self.last_send_ms = now;
            port.flush();
        }
    }

    /// `onEvent`：只在控制器已连接（或是 EBB）时处理 `ok` 和 `Resend`。
    pub fn on_event(&mut self, ctrl: &mut Controller, port: &mut Port, ev: &Event, now: i64) {
        if self.detached || !(ctrl.is_connected() || ctrl.dialect == Dialect::Ebb) {
            return;
        }
        match ev {
            Event::ResponseOk => {
                self.last_ok_ms = now;
                self.on_ok(ctrl, port, now);
                self.timeouts = (self.timeouts - 1).max(0);
            }
            Event::Resend(n) => self.resend_from(ctrl, port, *n, now),
            _ => {}
        }
    }

    /// `l()`：收到一个 ok。
    fn on_ok(&mut self, ctrl: &mut Controller, port: &mut Port, now: i64) {
        self.remaining_ms -= (now - self.last_send_ms).max(0);
        if self.remaining_ms < 0 {
            self.remaining_ms = 0;
        }
        if self.skip_ok > 0 {
            self.skip_ok -= 1;
            return;
        }
        if let Some(item) = self.in_flight.pop_front() {
            self.resync = false;
            if item.number != -1 {
                self.acked(item.number, now);
                self.emit(ctrl, StreamEvent::CommandComplete(item.number));
            }
            self.in_flight_bytes = (self.in_flight_bytes - window_cost(&item.text)).max(0);
        }
        self.send_more(ctrl, port, now);
    }

    /// 私有 `a(int)`：Marlin `Resend: N`，从行号 N 那行起重发，已发未应答清空。
    fn resend_from(&mut self, ctrl: &mut Controller, port: &mut Port, n: i32, now: i64) {
        if !self.running {
            return;
        }
        // 这一个 Resend 后面还跟着坏行的 ok，不算到新发的行上
        self.skip_ok += 1;
        // 原先在途的后面几行到了固件也会各报一次同一个 N：已经从 N 重发过了，不再清一遍、灌一遍
        if self.resync && self.in_flight.front().is_some_and(|l| l.number == n) {
            return;
        }
        if let Some(idx) = self.lines.iter().position(|l| l.number == n) {
            self.resync = true;
            self.in_flight.clear();
            self.in_flight_bytes = 0;
            if self.paused {
                self.paused_queue.clear();
                self.paused_queue.extend(self.lines[idx..].iter().cloned());
                if self.pause_pen_queued && self.queue.is_empty() {
                    self.queue.push_front(GcodeLine::command(&ctrl.pen_in(true, ctrl.is_inch())));
                }
            } else {
                self.queue.clear();
                self.queue.extend(self.lines[idx..].iter().cloned());
            }
        }
        self.send_more(ctrl, port, now);
    }

    /// 还在等应答的话：从什么时候起再没有动静，以及手上这几行里最慢的一行大约要走多久（毫秒）。
    pub fn waiting(&self) -> Option<(i64, i64)> {
        if self.in_flight.is_empty() {
            return None;
        }
        // 固件自己还能再攒十几段：现在正走着的可能是二十行以前应答过的
        let n = self.cost_prefix.len() - 1;
        let hi = (self.done_line.max(0) as usize + self.in_flight.len() + 1).min(n);
        let lo = (self.done_line.max(0) as usize).saturating_sub(20).min(hi);
        let slow = self.cost_prefix[lo..=hi].windows(2).map(|w| w[1] - w[0]).fold(0.0, f64::max);
        Some((self.last_send_ms.max(self.last_ok_ms), (slow * self.last_rate.max(1000.0)) as i64))
    }

    /// 定时器：剩余预计时间 > 0、距上次发送超过它的 2 倍、
    /// 在跑且没暂停时，当作收到了 ok 继续发；连续 10 次就停止任务。只有 EBB 的剩余时间会大于 0。
    pub fn timer_tick(&mut self, ctrl: &mut Controller, port: &mut Port, now: i64) {
        if !self.has_timer || self.detached {
            return;
        }
        if self.remaining_ms > 0
            && now - self.last_send_ms > self.remaining_ms << 1
            && self.running
            && !self.paused
        {
            self.on_ok(ctrl, port, now);
            self.timeouts += 1;
            self.emit(ctrl, StreamEvent::ResponseTimeout);
            if self.timeouts >= 10 {
                self.stop(ctrl, port, now);
            }
        }
    }
}

fn java_round_f64(v: f64) -> i64 {
    if v.is_nan() {
        return 0;
    }
    (v + 0.5).floor() as i64
}

#[cfg(test)]
mod round3_tests {
    use super::*;
    use crate::settings::{AppSettings, FirmwareSettings};

    #[test]
    fn numbered_stream_skips_pure_comments_without_gap_in_line_numbers() {
        let ctrl = Controller::new(
            Dialect::Marlin,
            AppSettings::default(),
            Dialect::Marlin.default_firmware(),
        );
        let mut s = Streamer::new(true, true);
        s.load_sd_upload(&ctrl, "job", "; header comment\nG28\n(inline only)\nG1 X10 Y20\n");
        let lines = s.lines();
        assert_eq!(lines[0].text, "M110 N0");
        assert_eq!(lines[1].text, "M28 job.gco");
        assert_eq!(lines[2].number, 1);
        assert!(lines[2].text.starts_with("N1 G28*"), "got {}", lines[2].text);
        assert_eq!(lines[3].number, 2);
        assert!(lines[3].text.starts_with("N2 G1 X10 Y20*"), "got {}", lines[3].text);
        assert_eq!(lines[4].text, "M29");

        let mut s2 = Streamer::new(true, true);
        s2.load_numbered(&ctrl, &["; c1", "G28", "; c2", "G1 X5"]);
        let l2 = s2.lines();
        assert_eq!(l2[1].number, 1);
        assert!(l2[1].text.starts_with("N1 G28*"));
        assert_eq!(l2[2].number, 2);
        assert!(l2[2].text.starts_with("N2 G1 X5*"));
    }

    #[test]
    fn toggle_pause_when_idle_is_noop() {
        let mut ctrl = Controller::new(
            Dialect::Grbl,
            AppSettings::default(),
            FirmwareSettings::Grbl(Default::default()),
        );
        let mut port = Port::new(Dialect::Grbl.rx_delimiter());
        let mut s = Streamer::new(true, true);
        s.toggle_pause(&mut ctrl, &mut port, 100);
        assert!(!s.is_paused());
    }

    /// 量出速度以后（1 估算秒约 1000 毫秒），一行要走多久还是按毫秒算：以前又乘了一千，丢了应答要等几十分钟才提醒。
    #[test]
    fn slowest_line_is_in_milliseconds_once_the_rate_is_known() {
        let ctrl = Controller::new(Dialect::Marlin, AppSettings::default(), Dialect::Marlin.default_firmware());
        let mut s = Streamer::new(true, true);
        s.load_lines(&ctrl, &["G1 X100 F1000", "g1 x0"]);
        s.last_line = 2;
        s.build_cost();
        s.in_flight.push_back(s.lines()[0].clone());
        let slow = s.waiting().unwrap().1;
        assert!((6000..6500).contains(&slow), "100 毫米按每分钟 1000 走约 6 秒：{slow}");
        s.last_rate = 1000.0;
        assert_eq!(s.waiting().unwrap().1, slow);
        s.last_rate = 2000.0;
        assert!((s.waiting().unwrap().1 - 2 * slow).abs() <= 1);
    }
}
