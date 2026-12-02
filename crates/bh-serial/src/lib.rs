//! 笔绘工坊串口传输与写字机/绘图仪固件行协议库。
//!
//! 模块概览：
//! - [`transport`]：真实串口读写抽象与端口枚举（[`Transport`]、[`SerialTransport`]、[`list_ports`]）；
//! - [`mock::MockTransport`]：用于无硬件回放测试与桌面端虚拟调试的假串口通道；
//! - [`port`]：行缓冲切分器（[`Port`]、[`LineSplitter`]）；
//! - [`controller`]：Grbl / Marlin / K_AT / EBB 控制器状态机与回包解析（[`Controller`]、[`Dialect`]、[`Event`]）；
//! - [`commands`]：各固件的点动、抬落笔、回原点与配置下发指令构建；
//! - [`streamer`]：按字符缓冲窗口流控与进度估算的 G-code 发送队列（[`Streamer`]）；
//! - [`gcode_line`]：G-code 行规范化与注释剥离；
//! - [`settings`]：固件与运动参数数据结构；
//! - [`machine`]：统一单线程轮询状态机入口（[`Machine`]）；
//! - [`sd`]：Marlin SD 卡目录树解析与分片上传（[`sd::SdTree`]）。
//!
//! 本库内部不主动创建后台线程；串口读取、状态轮询与超时检查均由宿主按周期驱动。

pub mod commands;
pub mod controller;
pub mod gcode_line;
mod grbl_errors;
pub mod grbl_setting_info;
pub mod javafmt;
pub mod machine;
pub mod mock;
pub mod port;
pub mod sd;
pub mod settings;
pub mod streamer;
pub mod transport;

pub use controller::{
    classify_grbl, parse_grbl_setting, parse_grbl_status, parse_grbl_version, parse_marlin_version,
    Controller, Dialect, Event, GrblResponse, GrblStatus, ProtocolError, StreamEvent,
};
pub use gcode_line::GcodeLine;
pub use machine::Machine;
pub use mock::MockTransport;
pub use port::{LineSplitter, Port};
pub use settings::{
    AppSettings, EbbSettings, FirmwareSettings, GrblPenType, GrblSettings, MarlinPenType,
    MarlinSettings,
};
pub use streamer::Streamer;
pub use transport::{list_ports, SerialError, SerialTransport, Transport};
