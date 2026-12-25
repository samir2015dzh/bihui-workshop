//! 字节传输层：真实串口（`serialport`）和测试用的内存假串口都实现 [`Transport`]。
//!
//! （jssc 串口）里真正碰硬件的那几个方法：
//! `openPort` + `setParams(baud, 8, 1, 0, RTS=true, DTR=true)`、`writeBytes`/`writeByte`、
//! `readBytes`、`isOpened`、`closePort`。

use std::cmp::Ordering;
use std::io;
use std::time::Duration;

/// 读/写字节的最小接口。
///
/// `read` 没有数据时返回 `Ok(0)`（不阻塞太久），标准 那边是 jssc 的事件回调，
/// 这里改成调用方轮询。
pub trait Transport: Send {
    /// 写出全部字节。
    fn write(&mut self, data: &[u8]) -> io::Result<()>;
    /// 读当前可用的字节；暂时没有数据时返回 `Ok(0)`。
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize>;
    /// 对应 jssc `isOpened()`。
    fn is_open(&self) -> bool;
    /// 对应 jssc `closePort()`；重复关闭无害。
    fn close(&mut self);
}

/// 打开/枚举串口的错误。
#[derive(Debug, thiserror::Error)]
pub enum SerialError {
    #[error("串口错误：{0}")]
    Serial(#[from] serialport::Error),
}

/// 列出系统里的串口名（只枚举，不打开任何口）。
///
///
/// 结果按 jssc 的习惯做「自然排序」：`COM2` 排在 `COM10` 前面，不区分大小写。
pub fn list_ports() -> Result<Vec<String>, SerialError> {
    let mut names: Vec<String> = serialport::available_ports()?
        .into_iter()
        .map(|p| p.port_name)
        .collect();
    sort_port_names(&mut names);
    Ok(names)
}

/// jssc `PORTNAMES_COMPARATOR` 的效果：数字段按数值比，其余字符不区分大小写；去重。
pub fn sort_port_names(names: &mut Vec<String>) {
    names.sort_by(|a, b| natural_cmp(a, b));
    names.dedup();
}

/// 按数字大小比：`COM2` 在 `COM10` 前，`第2页` 在 `第10页` 前。
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let ra = runs(a);
    let rb = runs(b);
    for (x, y) in ra.iter().zip(rb.iter()) {
        let ord = match (x, y) {
            (Run::Num(p), Run::Num(q)) => {
                // 去掉前导 0 后先比长度再比字典序，等价于按数值比且不会溢出
                let p2 = p.trim_start_matches('0');
                let q2 = q.trim_start_matches('0');
                p2.len().cmp(&q2.len()).then_with(|| p2.cmp(q2))
            }
            (Run::Text(p), Run::Text(q)) => p.to_lowercase().cmp(&q.to_lowercase()),
            (Run::Num(_), Run::Text(_)) => Ordering::Less,
            (Run::Text(_), Run::Num(_)) => Ordering::Greater,
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    ra.len()
        .cmp(&rb.len())
        .then_with(|| a.to_lowercase().cmp(&b.to_lowercase()))
        .then_with(|| a.cmp(b))
}

enum Run<'a> {
    Num(&'a str),
    Text(&'a str),
}

fn runs(s: &str) -> Vec<Run<'_>> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut cur_digit: Option<bool> = None;
    for (i, c) in s.char_indices() {
        let d = c.is_ascii_digit();
        if let Some(prev) = cur_digit {
            if prev != d {
                out.push(if prev { Run::Num(&s[start..i]) } else { Run::Text(&s[start..i]) });
                start = i;
            }
        }
        cur_digit = Some(d);
    }
    if let Some(prev) = cur_digit {
        out.push(if prev { Run::Num(&s[start..]) } else { Run::Text(&s[start..]) });
    }
    out
}

/// 真实串口。
///
/// **注意**：打开串口会拉高 DTR/RTS，Arduino 类主板会因此复位；
/// 测试里一律用 [`crate::mock::MockTransport`]，不要打开真实串口。
pub struct SerialTransport {
    port: Option<Box<dyn serialport::SerialPort>>,
}

impl SerialTransport {
    /// 按波特率打开串口：8 数据位、1 停止位、无校验、无流控，打开后置 RTS、DTR 为高。
    ///
    /// 对应 `a(String, int)`：
    /// `openPort(); setParams(baud, 8, 1, 0, true, true)`。
    pub fn open(name: &str, baud: u32) -> Result<Self, SerialError> {
        let mut port = serialport::new(name, baud)
            .data_bits(serialport::DataBits::Eight)
            .stop_bits(serialport::StopBits::One)
            .parity(serialport::Parity::None)
            .flow_control(serialport::FlowControl::None)
            .timeout(Duration::from_millis(20))
            .open()?;
        port.write_request_to_send(true)?;
        port.write_data_terminal_ready(true)?;
        Ok(Self { port: Some(port) })
    }
}

impl Transport for SerialTransport {
    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        match self.port.as_mut() {
            Some(p) => {
                // 串口超时只有 20ms：机器忙、USB 堵的时候一次可能只写出一半就超时。
                // `write_all` 超时就返回、不知道写了多少，下一批接着发，固件收到半行 + 下一行粘在一起。
                // 这里写出多少算多少，超时接着写，最多等 2 秒才算写不出去
                let deadline = std::time::Instant::now() + Duration::from_secs(2);
                let mut rest = data;
                while !rest.is_empty() {
                    match io::Write::write(p, rest) {
                        Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "串口写不进去")),
                        Ok(n) => rest = &rest[n..],
                        Err(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock)
                            && std::time::Instant::now() < deadline => {}
                        Err(e) if e.kind() == io::ErrorKind::TimedOut => {
                            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "串口 2 秒写不出去，机器可能没响应了"));
                        }
                        Err(e) => return Err(e),
                    }
                }
                io::Write::flush(p)
            }
            None => Err(io::Error::new(io::ErrorKind::NotConnected, "串口已关闭")),
        }
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.port.as_mut() {
            // 先看驱动缓冲区里有没有字节：没有就立刻返回，不阻塞等满读超时。
            // 标准 是 jssc 收到字节即回调，应答到了马上处理；
            // 这里配合后台线程的短轮询，避免每条 ok 都晚几十毫秒、逐行模式（EBB / 单步）写得断断续续。
            Some(p) if p.bytes_to_read().map(|n| n == 0).unwrap_or(false) => Ok(0),
            Some(p) => match io::Read::read(p, buf) {
                Ok(n) => Ok(n),
                Err(e) if e.kind() == io::ErrorKind::TimedOut => Ok(0),
                Err(e) => Err(e),
            },
            None => Ok(0),
        }
    }

    fn is_open(&self) -> bool {
        self.port.is_some()
    }

    fn close(&mut self) {
        self.port = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_names_sort_naturally() {
        let mut v: Vec<String> = ["COM10", "com3", "COM1", "COM2", "COM3", "COM1"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        sort_port_names(&mut v);
        assert_eq!(v, vec!["COM1", "COM2", "COM3", "com3", "COM10"]);
    }
}
