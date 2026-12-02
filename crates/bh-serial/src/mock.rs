//! 内存假串口：记录写出的字节，回放脚本化的应答。测试和离线调试用。
//!
//! 克隆出来的句柄共享同一份状态：把一份交给 [`crate::Machine`]，自己留一份查看/注入。

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::transport::Transport;

/// 收到一次写入后决定回什么字节（返回空就是不回）。
pub type Responder = Box<dyn FnMut(&[u8]) -> Vec<u8> + Send>;

#[derive(Default)]
struct Inner {
    open: bool,
    /// 每次 `write` 调用的内容，按顺序。
    writes: Vec<Vec<u8>>,
    /// 等着被 `read` 取走的字节块（一块对应 jssc 一次 `readBytes`）。
    rx: VecDeque<Vec<u8>>,
    responder: Option<Responder>,
}

/// 内存假串口。
#[derive(Clone)]
pub struct MockTransport {
    inner: Arc<Mutex<Inner>>,
}

impl Default for MockTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl MockTransport {
    /// 新建一个「已打开」的假串口。
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                open: true,
                ..Default::default()
            })),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 注入一块待读字节（下一次 `read` 原样拿到这一块）。
    pub fn push_rx(&self, data: impl AsRef<[u8]>) {
        self.lock().rx.push_back(data.as_ref().to_vec());
    }

    /// 设置自动应答：每次写入后调用，返回的字节排进待读队列。
    pub fn set_responder(&self, f: impl FnMut(&[u8]) -> Vec<u8> + Send + 'static) {
        self.lock().responder = Some(Box::new(f));
    }

    /// 取消自动应答。
    pub fn clear_responder(&self) {
        self.lock().responder = None;
    }

    /// 每次 `write` 调用的内容（不清空）。
    pub fn writes(&self) -> Vec<Vec<u8>> {
        self.lock().writes.clone()
    }

    /// 所有写出的字节连在一起（不清空）。
    pub fn written(&self) -> Vec<u8> {
        self.lock().writes.concat()
    }

    /// 所有写出的字节，按 UTF-8 转成字符串（不清空）。
    pub fn written_string(&self) -> String {
        String::from_utf8_lossy(&self.written()).into_owned()
    }

    /// 取走并清空写入记录。
    pub fn take_writes(&self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.lock().writes)
    }

    /// 取走写入记录，连成字符串。
    pub fn take_written_string(&self) -> String {
        String::from_utf8_lossy(&self.take_writes().concat()).into_owned()
    }

    /// 还有多少块待读。
    pub fn pending_rx(&self) -> usize {
        self.lock().rx.len()
    }

    /// 模拟拔线/对端关闭。
    pub fn set_open(&self, open: bool) {
        self.lock().open = open;
    }
}

impl Transport for MockTransport {
    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        let mut g = self.lock();
        if !g.open {
            return Err(io::Error::new(io::ErrorKind::NotConnected, "假串口已关闭"));
        }
        g.writes.push(data.to_vec());
        if let Some(mut r) = g.responder.take() {
            let reply = r(data);
            g.responder = Some(r);
            if !reply.is_empty() {
                g.rx.push_back(reply);
            }
        }
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut g = self.lock();
        let Some(mut chunk) = g.rx.pop_front() else {
            return Ok(0);
        };
        let n = chunk.len().min(buf.len());
        buf[..n].copy_from_slice(&chunk[..n]);
        if n < chunk.len() {
            let rest = chunk.split_off(n);
            g.rx.push_front(rest);
        }
        Ok(n)
    }

    fn is_open(&self) -> bool {
        self.lock().open
    }

    fn close(&mut self) {
        self.lock().open = false;
    }
}
