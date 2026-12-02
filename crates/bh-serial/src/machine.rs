//! 把串口、控制器、发送队列接在一起：（机器管理单例）
//! 加上 里打开/关闭时调控制器的那部分。
//!
//! 标准 靠两三个线程驱动（收行线程、Grbl 状态轮询线程、发送队列的超时定时器）；
//! 这里全部改成由调用方驱动：
//! - [`Machine::poll`]：读串口、逐行交给控制器、把 `ok`/`Resend` 转给发送队列；
//! - [`Machine::status_tick`]：Grbl 状态轮询，建议每 500ms 调一次；
//! - [`Machine::timer_tick`]：主发送队列的超时定时器，建议每 1000ms 调一次。
//!
//! 事件顺序和 标准 同步广播一致：例如收到 `ok` 时，先是 `ResponseOk`，然后是发送队列
//! 因此发出下一批行产生的事件/日志，最后才是 `<<< ok` 那条日志。

use crate::controller::{Controller, Dialect, Event};
use crate::port::Port;
use crate::settings::{AppSettings, FirmwareSettings};
use crate::streamer::Streamer;
use crate::transport::Transport;

/// 一台机器。
pub struct Machine {
    pub controller: Controller,
    pub port: Port,
    /// 主发送队列（启用窗口流控与超时计时）。
    pub streamer: Streamer,
    /// 临时发送队列（写固件设置时创建），完成后自动移除。
    aux: Vec<Streamer>,
    /// 「保存到SD卡」的逐行上传队列。
    sd_upload: Option<Streamer>,
    /// 上传队列发完了，等调用方 [`Machine::take_sd_upload_finished`] 取走。
    sd_upload_finished: bool,
    out: Vec<Event>,
}

impl Machine {
    /// 按固件方言创建控制器和主发送队列。
    pub fn new(dialect: Dialect, app: AppSettings, firmware: FirmwareSettings) -> Self {
        Self {
            controller: Controller::new(dialect, app, firmware),
            port: Port::new(dialect.rx_delimiter()),
            streamer: Streamer::new(true, true),
            aux: Vec::new(),
            sd_upload: None,
            sd_upload_finished: false,
            out: Vec::new(),
        }
    }

    /// 用默认设置（`default.properties`）建一台机器。
    pub fn with_defaults(dialect: Dialect) -> Self {
        Self::new(dialect, AppSettings::default(), dialect.default_firmware())
    }

    /// `a.b(String, int)`：装上已打开的传输，打开成功就通知控制器
    /// （Grbl/EBB 发 `0x18`，Marlin/K_AT 发 `M115`；EBB 接着写固件设置）。
    /// 返回是否打开。
    pub fn connect(&mut self, transport: Box<dyn Transport>, port_name: &str, baud: i32, now: i64) -> bool {
        let ok = self.port.attach(transport);
        if ok {
            self.controller.on_port_opened(&mut self.port, port_name, baud);
            if self.controller.dialect == Dialect::Ebb {
                self.apply_firmware_settings(now);
            }
        }
        self.collect();
        ok
    }

    /// `a.c()`：关串口并通知控制器（总会广播「断开连接」）。
    pub fn disconnect(&mut self) {
        self.port.close();
        self.controller.on_port_closed();
        self.aux.clear();
        self.sd_upload = None;
        self.sd_upload_finished = false;
        self.streamer.clear();
        self.collect();
    }

    /// 读串口并处理所有完整的行，返回这期间产生的全部事件。
    pub fn poll(&mut self, now: i64) -> Vec<Event> {
        for line in self.port.read_lines() {
            self.handle_line(&line, now);
        }
        self.take_events()
    }

    /// 处理一行应答（不经过串口，测试或回放日志用）。
    pub fn handle_line(&mut self, line: &str, now: i64) {
        self.collect();
        let was_reading_settings = self.controller.is_reading_settings();
        self.controller.handle_line(&mut self.port, line);
        for ev in self.controller.take_events() {
            let dispatch = match ev {
                Event::ResponseOk => !was_reading_settings,
                Event::Resend(_) => true,
                _ => false,
            };
            self.out.push(ev.clone());
            if dispatch {
                self.streamer
                    .on_event(&mut self.controller, &mut self.port, &ev, now);
                for s in &mut self.aux {
                    s.on_event(&mut self.controller, &mut self.port, &ev, now);
                }
                self.aux.retain(|s| !s.is_detached());
                if let Some(up) = &mut self.sd_upload {
                    up.on_event(&mut self.controller, &mut self.port, &ev, now);
                    if up.is_detached() {
                        self.sd_upload = None;
                        self.sd_upload_finished = true;
                    }
                }
                self.collect();
            }
        }
    }

    fn collect(&mut self) {
        self.out.extend(self.controller.take_events());
    }

    /// 取走攒下的事件（直接调用动作方法后用它拿日志）。
    pub fn take_events(&mut self) -> Vec<Event> {
        self.collect();
        std::mem::take(&mut self.out)
    }

    /// Grbl 状态轮询的一轮（见 [`Controller::status_tick`]）。
    pub fn status_tick(&mut self) -> bool {
        let r = self.controller.status_tick(&mut self.port);
        self.collect();
        r
    }

    /// 主发送队列超时定时器的一轮（见 [`Streamer::timer_tick`]）。
    pub fn timer_tick(&mut self, now: i64) {
        self.streamer
            .timer_tick(&mut self.controller, &mut self.port, now);
        self.collect();
    }

    /// 还在跑的临时发送队列个数。
    pub fn aux_streamers(&self) -> usize {
        self.aux.len()
    }

    /// `FirmwareSettings.applyToMachine()`：
    /// - Grbl：已连接且版本 ≥ 1.1 时，用一个**逐行等应答**的临时队列（`h(false,false)`）
    ///   发 `$30=..`、`$31=..`、`$6=..`；
    /// - EBB：串口开着时，用一个临时队列（`h()`，EBB 本身就是逐行）发 `SC,4/5/11/12` 和 `V`；
    /// - Marlin/K_AT：什么也不做。
    ///
    /// 返回是否真的开始发送。（还要求主队列没在跑，那一层留给调用方。）
    pub fn apply_firmware_settings(&mut self, now: i64) -> bool {
        let (lines, windowed) = match &self.controller.firmware {
            FirmwareSettings::Grbl(s) => {
                let ok = self.controller.is_connected()
                    && self
                        .controller
                        .version()
                        .and_then(crate::commands::grbl::version_at_least_1_1)
                        .unwrap_or(false);
                if !ok {
                    return false;
                }
                (s.apply_lines(), false)
            }
            FirmwareSettings::Ebb(s) => {
                if !self.port.is_open() {
                    return false;
                }
                (s.apply_lines(), true)
            }
            FirmwareSettings::Marlin(_) => return false,
        };
        if lines.is_empty() {
            return false;
        }
        let mut st = Streamer::new(windowed, false);
        st.set_aux(true);
        st.set_auto_detach();
        st.load_lines(&self.controller, &lines);
        st.start(&mut self.controller, &mut self.port, now);
        if !st.is_detached() {
            self.aux.push(st);
        }
        self.collect();
        true
    }

    // ---- 「保存到SD卡」（Marlin） ----

    /// 的 `a(int)`：用一个**逐行等应答**的临时队列（`h(false, false)`，发完自动解除监听）把一页
    /// G-code 写进 SD 卡：`M110 N0`、`M28 {name}.gco`、带行号校验和的各行、`M29`。
    ///
    /// 只有 Marlin、串口开着、主队列和上一个上传都没在跑时才开始，返回是否开始。
    pub fn start_sd_upload(&mut self, name: &str, gcode: &str, now: i64) -> bool {
        if self.controller.dialect != Dialect::Marlin
            || !self.port.is_open()
            || self.streamer.is_running()
            || self.sd_upload.is_some()
        {
            return false;
        }
        let mut st = Streamer::new(false, false);
        st.set_aux(true);
        st.set_auto_detach();
        st.load_sd_upload(&self.controller, name, gcode);
        self.sd_upload_finished = false;
        st.start(&mut self.controller, &mut self.port, now);
        if st.is_detached() {
            self.sd_upload_finished = true;
        } else {
            self.sd_upload = Some(st);
        }
        self.collect();
        true
    }

    /// 上传进度（0~1）；没有在上传时为 `None`。
    pub fn sd_upload_progress(&self) -> Option<f32> {
        self.sd_upload.as_ref().map(Streamer::progress)
    }

    /// 上传是否发完了（取走后复位）。
    pub fn take_sd_upload_finished(&mut self) -> bool {
        std::mem::take(&mut self.sd_upload_finished)
    }

    /// 中途取消上传：不再发剩下的行，补一个 `M29` 让固件关闭文件。
    ///
    /// （标准 取消时调的是 `h.g()`，会把抬笔、回原点两行也写进正在保存的文件里，这里不照搬。）
    pub fn cancel_sd_upload(&mut self) -> bool {
        let Some(mut st) = self.sd_upload.take() else { return false };
        st.detach();
        self.sd_upload_finished = false;
        if self.port.is_open() {
            self.controller.send(&mut self.port, "M29", true);
        }
        self.collect();
        true
    }

    // ---- 读写机器固件参数 ----

    /// 读回机器参数：Grbl 清空 `kv` 后发 `$$`，读完时控制器发 [`Event::Settings`]；
    /// Marlin 发 `M501`（固件从 EEPROM 载入并回显 `echo:  M92/M203/M201 ...`，每行发
    /// [`Event::MarlinSettingsUpdated`]）。K_AT / EBB 没有这项，返回 `false`。
    pub fn read_firmware_params(&mut self) -> bool {
        if !self.port.is_open()
            || self.streamer.is_running()
            || !self.aux.is_empty()
            || self.sd_upload.is_some()
        {
            return false;
        }
        match self.controller.dialect {
            Dialect::Grbl => self.controller.request_settings(&mut self.port),
            Dialect::Marlin => self.controller.send(&mut self.port, crate::commands::marlin::LOAD_EEPROM, true),
            Dialect::KAt | Dialect::Ebb => return false,
        }
        self.collect();
        true
    }

    /// Grbl「应用」：只下发和 `kv` 里不同的项，每项一行 `$N=值`，用逐行等应答、
    /// 发完自动解除的临时队列发（+ `a()`）。返回实际要下发的行。
    ///
    /// 要求已连接、主队列没在跑、没有别的临时队列在跑；值必须是有限数。
    pub fn write_grbl_params(&mut self, values: &[(i32, f32)], now: i64) -> Result<Vec<String>, &'static str> {
        let FirmwareSettings::Grbl(gs) = &self.controller.firmware else {
            return Err("当前不是 Grbl 固件");
        };
        if values.iter().any(|(_, v)| !v.is_finite()) {
            return Err("参数值必须是数字");
        }
        let lines: Vec<String> = values
            .iter()
            .filter(|(id, v)| *id >= 0 && gs.kv.get(id) != Some(v))
            .map(|(id, v)| format!("${id}={}", crate::javafmt::java_float(*v)))
            .collect();
        self.run_param_lines(&lines, now)?;
        Ok(lines)
    }

    /// Marlin「保存并关闭」：每毫米步数、最大速度、加速度三组里有变化的，分别发
    /// `M92` / `M203` / `M201 X.. Y.. Z.. E..`，最后补 `M500` 存进 EEPROM。
    /// 返回实际要下发的行（没有变化时为空，不发任何东西）。
    pub fn write_marlin_params(
        &mut self,
        steps_per_unit: [f32; 4],
        velocity: [f32; 4],
        acc: [f32; 4],
        now: i64,
    ) -> Result<Vec<String>, &'static str> {
        if self.controller.dialect != Dialect::Marlin {
            return Err("当前不是 Marlin 固件");
        }
        let FirmwareSettings::Marlin(ms) = &self.controller.firmware else {
            return Err("当前不是 Marlin 固件");
        };
        if steps_per_unit.iter().chain(&velocity).chain(&acc).any(|v| !v.is_finite()) {
            return Err("参数值必须是数字");
        }
        let f = crate::javafmt::java_float;
        let group = |m: i32, v: [f32; 4]| format!("M{m} X{} Y{} Z{} E{}", f(v[0]), f(v[1]), f(v[2]), f(v[3]));
        let mut lines = Vec::new();
        if steps_per_unit != ms.steps_per_unit {
            lines.push(group(92, steps_per_unit));
        }
        if velocity != ms.velocity {
            lines.push(group(203, velocity));
        }
        if acc != ms.acc {
            lines.push(group(201, acc));
        }
        if !lines.is_empty() {
            lines.push(crate::commands::marlin::SAVE_EEPROM.to_string());
        }
        self.run_param_lines(&lines, now)?;
        Ok(lines)
    }

    /// Marlin「恢复出厂设置」：`M502`、`M500`（都不立即刷出）、`M501`（刷出并回读）。
    pub fn marlin_factory_reset(&mut self) -> bool {
        if self.controller.dialect != Dialect::Marlin || !self.port.is_open() {
            return false;
        }
        self.controller.send(&mut self.port, crate::commands::marlin::FACTORY_RESET, false);
        self.controller.send(&mut self.port, crate::commands::marlin::SAVE_EEPROM, false);
        self.controller.send(&mut self.port, crate::commands::marlin::LOAD_EEPROM, true);
        self.collect();
        true
    }

    /// 写参数的临时队列还在发。
    pub fn params_writing(&self) -> bool {
        !self.aux.is_empty()
    }

    /// 主流式发送队列当前已确认完成的 1-based 行号。
    pub fn stream_done_line(&self) -> usize {
        self.streamer.done_line()
    }

    /// 当前 Grbl 固件是否因读到 `$83` 自动锁定为 `ServoBachin`。
    pub fn grbl_locked_bachin(&self) -> bool {
        match &self.controller.firmware {
            FirmwareSettings::Grbl(gs) => gs.has_bachin_lock(),
            _ => false,
        }
    }

    fn run_param_lines(&mut self, lines: &[String], now: i64) -> Result<(), &'static str> {
        if !self.port.is_open() || !self.controller.is_connected() {
            return Err("写字机未连接");
        }
        if self.streamer.is_running() || self.sd_upload.is_some() {
            return Err("正在书写或保存到 SD 卡，请先结束");
        }
        if !self.aux.is_empty() {
            return Err("上一批参数还在写入");
        }
        if lines.is_empty() {
            return Ok(());
        }
        let mut st = Streamer::new(false, false);
        st.set_aux(true);
        st.set_auto_detach();
        st.load_lines(&self.controller, lines);
        st.start(&mut self.controller, &mut self.port, now);
        if !st.is_detached() {
            self.aux.push(st);
        }
        self.collect();
        Ok(())
    }

    // ---- 主发送队列的便捷入口 ----

    /// 装入一段 G-code 并开始发送（`h.a(String)` + `h.e()`）。
    pub fn stream_text(&mut self, text: &str, now: i64) {
        self.streamer.load_text(&self.controller, text);
        self.streamer
            .start(&mut self.controller, &mut self.port, now);
        self.collect();
    }

    /// 暂停/继续（`h.f()`）。
    pub fn toggle_pause(&mut self, now: i64) {
        self.streamer
            .toggle_pause(&mut self.controller, &mut self.port, now);
        self.collect();
    }

    /// 停止（`g.j()` → `h.g()`）。
    pub fn stop(&mut self, now: i64) {
        self.streamer.stop(&mut self.controller, &mut self.port, now);
        self.collect();
    }

    // ---- 控制器动作的便捷入口（都会把日志收进事件） ----

    /// 直接发一行（）。
    pub fn send(&mut self, line: &str, flush: bool) {
        self.controller.send(&mut self.port, line, flush);
        self.collect();
    }

    pub fn pen(&mut self, up: bool) {
        self.controller.pen(&mut self.port, up);
        self.collect();
    }

    pub fn jog(&mut self, x: f32, y: f32, z: f32, f: f32) -> Result<(), crate::controller::ProtocolError> {
        let r = self.controller.jog(&mut self.port, x, y, z, f);
        self.collect();
        r
    }

    pub fn go_home(&mut self) {
        self.controller.go_home(&mut self.port);
        self.collect();
    }

    pub fn set_zero(&mut self) {
        self.controller.set_zero(&mut self.port);
        self.collect();
    }

    pub fn sleep(&mut self) {
        self.controller.sleep(&mut self.port);
        self.collect();
    }

    pub fn homing_cycle(&mut self) {
        self.controller.homing_cycle(&mut self.port);
        self.collect();
    }

    pub fn unlock(&mut self) {
        self.controller.unlock(&mut self.port);
        self.collect();
    }

    pub fn reset(&mut self) {
        self.controller.reset(&mut self.port);
        self.collect();
    }
}
