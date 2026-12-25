//! 串口收发缓冲与行切分器。
//!
//! - 发送：普通指令先写入 1024 字节发送缓冲，随后一次性刷出；
//!   单字节实时指令（如 Grbl 的 `?`、`0x18`）立即写出。
//! - 接收：将读取到的字节追加到接收缓冲末尾，按 UTF-8 解码后依据固件行结束符
//!   （Grbl/EBB 为 `\r\n`，Marlin/K_AT 为 `\n`）切分完整行，剩余半行保留在缓冲中等待下次拼接。
//!
//! 由调用方按周期轮询 [`Port::read_lines`]，不内部创建后台线程。

use std::io;

use crate::transport::Transport;

/// 默认接收缓冲容量（字节）。
pub const RX_BUFFER_CAPACITY: usize = 1024;

/// 按行结束符切分串口输入流的缓冲器。
#[derive(Debug, Clone)]
pub struct LineSplitter {
    delimiter: String,
    buf: Vec<u8>,
}

impl LineSplitter {
    pub fn new(delimiter: &str) -> Self {
        assert!(!delimiter.is_empty(), "行结束符不能为空");
        Self {
            delimiter: delimiter.to_string(),
            buf: Vec::new(),
        }
    }

    /// 喂一块字节，返回其中完整的非空行。
    ///
    /// 和原实现的不同：
    /// - 不管方言，一律按 `\n` 切、去掉行尾的 `\r`：有的 Grbl 克隆板只回 `\n`，以前一行都切不出来；有的 Marlin 回 `\r\n`，以前不算 ok；
    /// - 按字节攒半行，凑成整行再解码：半个汉字被拆在两次读里不会变成乱码；
    /// - 收缓冲满了不再把新来的一整块丢掉（里面的 ok 丢了，发送队列就永远等着）：只丢掉那条超过 1024 字节还没结束的乱码行。
    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        let _ = &self.delimiter;
        let mut lines = Vec::new();
        for &b in chunk {
            if b == b'\n' {
                let mut line = std::mem::take(&mut self.buf);
                while line.last() == Some(&b'\r') {
                    line.pop();
                }
                // 刚连上时波特率还没对齐会收到一串乱码，和后面的应答连成一行：去掉开头的乱码，不然 `ok` 认不出来
                let text = String::from_utf8_lossy(&line);
                let text = text.trim_start_matches(|c: char| c == '\u{FFFD}' || (c.is_control() && c != '\t'));
                if !text.is_empty() {
                    lines.push(text.to_string());
                }
            } else if self.buf.len() < RX_BUFFER_CAPACITY {
                self.buf.push(b);
            } else {
                // 一行超过 1024 字节还没结束：是乱码，丢掉重新攒
                self.buf.clear();
            }
        }
        lines
    }

    /// 还没凑成一行的字节。
    pub fn pending(&self) -> &[u8] {
        &self.buf
    }

    pub fn clear(&mut self) {
        self.buf.clear();
    }
}

/// 一个串口连接的收发两端。
pub struct Port {
    transport: Option<Box<dyn Transport>>,
    tx: Vec<u8>,
    rx: LineSplitter,
    /// 标准 字段 `a`：`b(String,int)` 打开成功后为真，`c()` 关闭后为假。
    opened: bool,
    last_error: Option<io::Error>,
}

impl Port {
    /// `delimiter` 是控制器的收行结束符（）。
    pub fn new(delimiter: &str) -> Self {
        Self {
            transport: None,
            tx: Vec::new(),
            rx: LineSplitter::new(delimiter),
            opened: false,
            last_error: None,
        }
    }

    /// 装上已经打开的传输；返回是否处于打开状态（返回值）。
    pub fn attach(&mut self, transport: Box<dyn Transport>) -> bool {
        self.opened = transport.is_open();
        self.transport = Some(transport);
        // 上次断开时往坏掉的口写抬笔留下的错，和新换上的口无关
        self.last_error = None;
        self.rx.clear();
        self.tx.clear();
        self.opened
    }

    /// 传输存在且打开着。
    pub fn is_open(&self) -> bool {
        self.transport.as_ref().is_some_and(|t| t.is_open())
    }

    /// 标准 字段 `a`（收行线程靠它决定继续不继续）。
    pub fn opened_flag(&self) -> bool {
        self.opened
    }

    /// 字节攒进发送缓冲，不立即写。
    pub fn queue(&mut self, text: &str) {
        self.tx.extend_from_slice(text.as_bytes());
    }

    /// 发送缓冲里还没写出的字节。
    pub fn pending_tx(&self) -> &[u8] {
        &self.tx
    }

    /// 把发送缓冲一次性写出并清空。
    ///
    /// jssc 的 `writeBytes` 异常在 里被吞掉（只打印栈），这里同样不往上抛，
    /// 只记进 [`Port::take_last_error`]。
    pub fn flush(&mut self) {
        if self.tx.is_empty() {
            return;
        }
        let data = std::mem::take(&mut self.tx);
        match self.transport.as_mut() {
            Some(t) => {
                if let Err(e) = t.write(&data) {
                    self.last_error = Some(e);
                }
            }
            None => {
                self.last_error = Some(io::Error::new(io::ErrorKind::NotConnected, "没有串口"));
            }
        }
    }

    /// 立即写一个字节（不经过发送缓冲）。
    pub fn write_byte(&mut self, b: u8) {
        if let Some(t) = self.transport.as_mut() {
            if let Err(e) = t.write(&[b]) {
                self.last_error = Some(e);
            }
        }
    }

    /// 读出当前所有可用字节，切成行。读出错同样只记录不抛（jssc 回调里也是 catch 掉）。
    pub fn read_lines(&mut self) -> Vec<String> {
        let mut lines = Vec::new();
        let Some(t) = self.transport.as_mut() else {
            return lines;
        };
        let mut buf = [0u8; RX_BUFFER_CAPACITY];
        for _ in 0..64 {
            match t.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => lines.extend(self.rx.push(&buf[..n])),
                Err(e) => {
                    self.last_error = Some(e);
                    break;
                }
            }
        }
        lines
    }

    /// 前半段：关串口、`a = false`。
    pub fn close(&mut self) {
        if let Some(mut t) = self.transport.take() {
            t.close();
        }
        self.opened = false;
        self.tx.clear();
        self.rx.clear();
    }

    /// 取出最近一次被吞掉的读写错误。
    pub fn take_last_error(&mut self) -> Option<io::Error> {
        self.last_error.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_crlf_and_keeps_tail() {
        let mut s = LineSplitter::new("\r\n");
        assert_eq!(s.push(b"ok\r\nGrbl 1.1h ['$' for"), vec!["ok"]);
        assert_eq!(s.pending(), b"Grbl 1.1h ['$' for");
        assert_eq!(s.push(b" help]\r\n\r\nok\r"), vec!["Grbl 1.1h ['$' for help]"]);
        assert_eq!(s.push(b"\n"), vec!["ok"]);
        assert!(s.pending().is_empty());
    }

    #[test]
    fn any_line_ending_works() {
        let mut s = LineSplitter::new("\n");
        assert_eq!(s.push(b"ok\nok\r\n"), vec!["ok", "ok"]);
        let mut g = LineSplitter::new("\r\n");
        assert_eq!(g.push(b"ok\nok\r\n"), vec!["ok", "ok"]);
    }

    #[test]
    fn full_buffer_does_not_drop_the_next_ok() {
        let mut s = LineSplitter::new("\r\n");
        assert!(s.push(&[b'a'; 1000]).is_empty());
        assert_eq!(s.push(b"bb\r\nok\r\n"), vec![format!("{}bb", "a".repeat(1000)), "ok".into()]);
        // 超长乱码行丢掉，后面的应答照样收
        assert!(s.push(&[b'x'; 3000]).is_empty());
        assert_eq!(s.push(b"\r\nok\r\n").last().map(String::as_str), Some("ok"));
    }

    #[test]
    fn split_utf8_char_survives() {
        let mut s = LineSplitter::new("\n");
        let bytes = "纸".as_bytes();
        assert!(s.push(&bytes[..2]).is_empty());
        assert_eq!(s.push(&[bytes[2], b'\n']), vec!["纸"]);
    }

    #[test]
    fn non_utf8_noise_burst_does_not_brick_splitter() {
        let mut s = LineSplitter::new("\r\n");
        // 350 个 0xFF 经 lossy UTF-8 膨胀到 1050 > 1024，不应永久锁死后续正常应答
        let _ = s.push(&[0xFF; 350]);
        assert_eq!(s.push(b"ok\r\n"), vec!["ok"]);
    }
}
