//! 只开一个程序：第一个启动的程序开一条命名管道等着；再双击程序（或双击文件、把文件拖到程序图标上）时，
//! 新进程连上这条管道，把「叫到前面」或「打开这个文件」交给已经开着的那个，自己退出。
//! 两个窗口同时开着会抢同一个串口、同一份自动备份，容易出乱子。
//!
//! 管道名按 exe 路径和用户名算：同一个 exe 只开一个；别处的另一份程序（打包目录、开发时编的测试版）各管各的。

use std::io::{Read, Write};
use std::os::windows::io::FromRawHandle;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, HANDLE};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};

/// 一条消息最多读这么多，多了不要（只是几个文件路径）。
const MAX_MSG: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    /// 把窗口叫到前面。
    Show,
    /// 打开这个文件（也会把窗口叫到前面）。
    Open(String),
}

/// 命令行第一个参数是字库转换工具（shptool 等）时照旧，不管单实例：那是另一种用法。
pub fn is_tool_arg(a: &str) -> bool {
    matches!(a.trim().trim_start_matches('-'), "shptool" | "gfonttool" | "oldtool")
}

/// 命令行里要打开的文件（双击文件、拖到程序图标上时系统把路径放在这里）。不存在的、文件夹不算。
pub fn file_args(args: &[String]) -> Vec<String> {
    args.iter()
        .skip(1)
        .filter(|a| std::path::Path::new(a).is_file())
        .map(|a| std::fs::canonicalize(a).map_or_else(|_| a.clone(), |p| plain_path(&p)))
        .collect()
}

/// `canonicalize` 在 Windows 上给出 `\\?\D:\…`，界面上显示、记路径都用普通写法。
fn plain_path(p: &std::path::Path) -> String {
    let s = p.display().to_string();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => rest.to_string(),
        _ => s,
    }
}

pub fn encode(files: &[String]) -> String {
    if files.is_empty() {
        "show\n".into()
    } else {
        files.iter().map(|f| format!("open\t{f}\n")).collect()
    }
}

pub fn decode(s: &str) -> Vec<Msg> {
    s.lines()
        .filter_map(|l| match l.split_once('\t') {
            Some(("open", p)) if !p.trim().is_empty() => Some(Msg::Open(p.trim().to_string())),
            _ if l.trim() == "show" => Some(Msg::Show),
            _ => None,
        })
        .collect()
}

fn pipe_name() -> String {
    let exe = std::env::current_exe().map(|p| p.display().to_string().to_lowercase()).unwrap_or_default();
    let user = std::env::var("USERNAME").unwrap_or_default().to_lowercase();
    // FNV-1a：只要稳定，不要求防碰撞
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in exe.bytes().chain([0]).chain(user.bytes()) {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!(r"\\.\pipe\bihui-workshop-{h:016x}")
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn create(name: &[u16], first: bool) -> Option<HANDLE> {
    let mut open = PIPE_ACCESS_INBOUND;
    if first {
        // 同名管道已经有人开了就失败：两个程序同时启动时只有一个能当「第一个」
        open |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    let h = unsafe {
        CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            open,
            PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            0,
            MAX_MSG as u32,
            0,
            None,
        )
    };
    (!h.is_invalid()).then_some(h)
}

/// 抢到了「第一个程序」的位置，管道已经建好；界面起来后调 [`Claim::listen`] 开始收消息。
pub struct Claim {
    name: Vec<u16>,
    first: HANDLE,
}

// 句柄只是交给收消息的线程用
unsafe impl Send for Claim {}

impl Claim {
    /// 在后台线程里一条条收消息，收到就交给 `on_msg`（在后台线程里调，自己转回界面线程）。
    pub fn listen(self, on_msg: impl Fn(Vec<Msg>) + Send + 'static) {
        let Claim { name, first } = self;
        let first = first.0 as isize;
        let r = std::thread::Builder::new().name("单实例".into()).spawn(move || {
            let mut cur = HANDLE(first as *mut _);
            loop {
                let connected = match unsafe { ConnectNamedPipe(cur, None) } {
                    Ok(()) => true,
                    // 对方在我们调 ConnectNamedPipe 之前就连上了（PIPE_CONNECTED），甚至已经写完关掉了（NO_DATA）：
                    // 都算连上，写进来的内容还在管道里读得到。以前 NO_DATA 当没连上，程序刚启动那一下双击的文件就丢了
                    Err(e) => e.code() == ERROR_PIPE_CONNECTED.to_hresult() || e.code() == ERROR_NO_DATA.to_hresult(),
                };
                // 先把下一个口子开好再读，读的这一会儿再来的程序也连得上，不会以为没人开着
                let next = create(&name, false);
                if connected {
                    let f = unsafe { std::fs::File::from_raw_handle(cur.0) };
                    let mut s = String::new();
                    let _ = f.take(MAX_MSG).read_to_string(&mut s);
                    let msgs = decode(&s);
                    if !msgs.is_empty() {
                        on_msg(msgs);
                    }
                } else {
                    unsafe {
                        let _ = CloseHandle(cur);
                    }
                }
                match next {
                    Some(h) => cur = h,
                    None => break,
                }
            }
        });
        if let Err(e) = r {
            bh_desk::errlog::log("启动", &format!("单实例线程启动失败：{e}"));
        }
    }
}

pub enum Start {
    /// 这是第一个程序，照常启动。
    First(Claim),
    /// 已经有一个开着，事情交过去了，这个进程退出。
    Handed,
    /// 管道出了问题，单实例不管了，照常启动（宁可开两个，也不能让用户打不开程序）。
    Alone,
}

/// 程序一启动就调（在读配置、开串口之前）。
pub fn start(files: &[String]) -> Start {
    let name = pipe_name();
    let wname = wide(&name);
    for _ in 0..5 {
        if let Some(h) = create(&wname, true) {
            return Start::First(Claim { name: wname, first: h });
        }
        // 建不了：多半是已经有一个开着，把事交给它
        match std::fs::OpenOptions::new().write(true).open(&name) {
            Ok(mut f) => {
                // 让开着的那个能把自己的窗口放到最前面（Windows 默认不许后台程序抢前台）
                unsafe {
                    let _ = AllowSetForegroundWindow(ASFW_ANY);
                }
                if f.write_all(encode(files).as_bytes()).is_ok() {
                    return Start::Handed;
                }
            }
            // 口子都占着（对方正在读上一条），等一下再连
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => {}
            // 对方刚好退出了：下一轮自己当第一个
            Err(_) => {}
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Start::Alone
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip() {
        assert_eq!(decode(&encode(&[])), vec![Msg::Show]);
        let files = vec![r"D:\模板\表 1.json".to_string(), r"C:\a b\c.png".to_string()];
        assert_eq!(decode(&encode(&files)), files.iter().cloned().map(Msg::Open).collect::<Vec<_>>());
        assert_eq!(decode("乱七八糟\nopen\t\nshow\r\n"), vec![Msg::Show]);
    }

    #[test]
    fn tool_args_and_file_args() {
        assert!(is_tool_arg("shptool") && is_tool_arg("--gfonttool") && !is_tool_arg("a.json"));
        let me = std::env::current_exe().unwrap().display().to_string();
        let args = vec!["笔绘工坊.exe".to_string(), me.clone(), r"D:\没有这个文件.json".into()];
        let got = file_args(&args);
        assert_eq!(got.len(), 1);
        assert!(!got[0].starts_with(r"\\?\"));
    }

    /// 真走一遍命名管道：先占位当第一个，再模拟第二次启动把文件交过来，收到的要和发的一样；
    /// 第一个还开着时，再来的都只能交过去，不能自己也当第一个。
    #[test]
    fn second_start_hands_files_to_the_first() {
        let Start::First(claim) = start(&[]) else { panic!("测试进程里应该能占到第一个") };
        // 先发、后开始收：第二个程序写完就关掉了，第一个才开始听（程序刚启动那一下双击文件就是这样），也不能丢
        let files = vec![r"D:\笔绘\模板.json".to_string()];
        assert!(matches!(start(&files), Start::Handed));
        let (tx, rx) = std::sync::mpsc::channel();
        claim.listen(move |m| {
            let _ = tx.send(m);
        });
        assert!(matches!(start(&[]), Start::Handed));
        let t = std::time::Duration::from_secs(5);
        assert_eq!(rx.recv_timeout(t).unwrap(), vec![Msg::Open(files[0].clone())]);
        assert_eq!(rx.recv_timeout(t).unwrap(), vec![Msg::Show]);
    }

    #[test]
    fn plain_path_drops_verbatim_prefix() {
        assert_eq!(plain_path(std::path::Path::new(r"\\?\D:\a\b.json")), r"D:\a\b.json");
        assert_eq!(plain_path(std::path::Path::new(r"\\?\UNC\srv\s\a")), r"\\?\UNC\srv\s\a");
    }
}
