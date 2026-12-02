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
    /// 和 标准 一样：收缓冲（上次剩的半行 + 这一块）超过 1024 字节时 `ByteBuffer.put`
    /// 抛 `BufferOverflowException`，这一块整个丢掉，剩的半行保持不变。
    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        if self.buf.len() + chunk.len() > RX_BUFFER_CAPACITY {
            return Vec::new();
        }
        self.buf.extend_from_slice(chunk);
        let text = String::from_utf8_lossy(&self.buf).into_owned();
        self.buf.clear();
        let mut lines = Vec::new();
        let mut start = 0;
        while let Some(pos) = text[start..].find(&self.delimiter) {
            let piece = &text[start..start + pos];
            if !piece.is_empty() {
                lines.push(piece.to_string());
            }
            start += pos + self.delimiter.len();
        }
        if start < text.len() {
            let tail = &text[start..];
            let max_keep = RX_BUFFER_CAPACITY.saturating_sub(self.delimiter.len());
            if tail.len() <= max_keep {
                self.buf.extend_from_slice(tail.as_bytes());
            } else {
                // 防止非 UTF-8 乱码经 `from_utf8_lossy` 膨胀 3 倍超过 1024 字节导致后续收包永久死锁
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
    fn lf_dialect_keeps_cr() {
        // Marlin 按 "\n" 切行，"ok\r\n" 会保留末尾 "\r"（不匹配纯 "ok"）
        let mut s = LineSplitter::new("\n");
        assert_eq!(s.push(b"ok\nok\r\n"), vec!["ok", "ok\r"]);
    }

    #[test]
    fn overflow_drops_chunk_like_java() {
        let mut s = LineSplitter::new("\r\n");
        assert!(s.push(&[b'a'; 1000]).is_empty());
        // 1000 + 30 > 1024：整块丢掉
        assert!(s.push(&[b'b'; 30]).is_empty());
        assert_eq!(s.pending().len(), 1000);
        assert_eq!(s.push(b"\r\n"), vec!["a".repeat(1000)]);
    }

    #[test]
    fn split_utf8_char_becomes_replacement_like_java() {
        // 半个汉字被拆在两次读里：标准 new String(bytes) 会把残缺字节变成 U+FFFD 再存回去
        let mut s = LineSplitter::new("\n");
        let bytes = "纸".as_bytes();
        assert!(s.push(&bytes[..2]).is_empty());
        let lines = s.push(&[bytes[2], b'\n']);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains('\u{FFFD}'));
    }

    #[test]
    fn non_utf8_noise_burst_does_not_brick_splitter() {
        let mut s = LineSplitter::new("\r\n");
        // 350 个 0xFF 经 lossy UTF-8 膨胀到 1050 > 1024，不应永久锁死后续正常应答
        let _ = s.push(&[0xFF; 350]);
        assert_eq!(s.push(b"ok\r\n"), vec!["ok"]);
    }
}
