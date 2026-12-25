//! 联网和密钥：HTTPS 走 Windows 自带的 WinHTTP（跟系统代理和证书），密钥用 Windows 自带的加密（DPAPI）保存，
//! 只有当前 Windows 用户能解开。

use std::fmt;

/// 一次请求的结果。
pub struct Resp {
    pub status: u16,
    pub body: Vec<u8>,
}

/// 联网出错，分几类给界面看。
#[derive(Debug, Clone, PartialEq)]
pub enum NetErr {
    Timeout,
    NoHost,
    Refused,
    Tls,
    BadUrl(String),
    /// 用户点了停。
    Cancelled,
    Other(String),
}

impl fmt::Display for NetErr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NetErr::Timeout => write!(f, "连接超时，服务没有及时回应，稍后再试"),
            NetErr::NoHost => write!(f, "找不到服务地址，检查网络或设置里的服务地址"),
            NetErr::Refused => write!(f, "连不上服务，检查网络、代理或服务地址"),
            NetErr::Tls => write!(f, "安全连接失败，检查系统时间、代理或服务地址"),
            NetErr::BadUrl(u) => write!(f, "服务地址不对：{u}"),
            NetErr::Cancelled => write!(f, "已停止"),
            NetErr::Other(e) => write!(f, "联网出错：{e}"),
        }
    }
}

struct Url {
    secure: bool,
    host: String,
    port: u16,
    path: String,
}

fn parse_url(url: &str) -> Result<Url, NetErr> {
    let bad = || NetErr::BadUrl(url.to_string());
    let (secure, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(bad());
    };
    let (hp, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let def = if secure { 443 } else { 80 };
    let (host, port) = if hp.starts_with('[') {
        // IPv6：`[::1]` 或 `[::1]:8080`，地址里本身有冒号
        match hp.split_once(']') {
            Some((h, "")) => (&hp[..h.len() + 1], def),
            Some((h, p)) => (&hp[..h.len() + 1], p.strip_prefix(':').and_then(|p| p.parse().ok()).ok_or_else(bad)?),
            None => return Err(bad()),
        }
    } else {
        match hp.rsplit_once(':') {
            Some((h, p)) => (h, p.parse().map_err(|_| bad())?),
            None => (hp, def),
        }
    };
    if host.is_empty() {
        return Err(bad());
    }
    Ok(Url {
        secure,
        host: host.to_string(),
        port,
        path: path.to_string(),
    })
}

/// 本机地址不走代理（假服务器、自己架的服务）。
fn is_local(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

pub fn request(method: &str, url: &str, headers: &[(&str, &str)], body: &[u8], timeout_ms: i32) -> Result<Resp, NetErr> {
    request_with(method, url, headers, body, timeout_ms, &mut |_, _| true)
}

/// 同 [`request`]，等回答的时候也能停：模型想半天才回第一个字，这段时间里请求卡在系统调用里打断不了，
/// 所以放到另一条线程上等，`stop` 返回真就不等了（图已经发出去的收不回来，那条线程收完自己结束）。
pub fn request_until(method: &'static str, url: &str, headers: &[(&'static str, &str)], body: Vec<u8>, timeout_ms: i32, stop: &dyn Fn() -> bool) -> Result<Resp, NetErr> {
    if stop() {
        return Err(NetErr::Cancelled);
    }
    let url = url.to_string();
    let headers: Vec<(&'static str, String)> = headers.iter().map(|(k, v)| (*k, v.to_string())).collect();
    let (tx, rx) = std::sync::mpsc::channel();
    let off = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let off2 = off.clone();
    std::thread::spawn(move || {
        let hs: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let go = || !off2.load(std::sync::atomic::Ordering::Relaxed);
        let _ = tx.send(request_with(method, &url, &hs, &body, timeout_ms, &mut |_, _| go()));
    });
    loop {
        match rx.recv_timeout(std::time::Duration::from_millis(50)) {
            Ok(r) => return r,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if stop() {
                    off.store(true, std::sync::atomic::Ordering::Relaxed);
                    return Err(NetErr::Cancelled);
                }
            }
            Err(_) => return Err(NetErr::Other("联网线程意外结束".into())),
        }
    }
}

/// 同 [`request`]，边收边报（已收字节数，总字节数——服务器没给就是 0）；`on` 返回假就中止（返回 [`NetErr::Cancelled`]）。
#[cfg(windows)]
pub fn request_with(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: &[u8],
    timeout_ms: i32,
    on: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<Resp, NetErr> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Networking::WinHttp::*;

    struct H(*mut core::ffi::c_void);
    impl Drop for H {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }
    fn last() -> NetErr {
        map_err(windows::core::Error::from_thread())
    }
    fn map_err(e: windows::core::Error) -> NetErr {
        match e.code().0 as u32 & 0xFFFF {
            12002 => NetErr::Timeout,
            12007 => NetErr::NoHost,
            12029..=12031 => NetErr::Refused,
            12175 | 12157 | 12045 | 12044 | 12038 | 12037 => NetErr::Tls,
            _ => NetErr::Other(e.message().to_string()),
        }
    }

    let u = parse_url(url)?;
    unsafe {
        let access = if is_local(&u.host) {
            WINHTTP_ACCESS_TYPE_NO_PROXY
        } else {
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY
        };
        let ses = H(WinHttpOpen(
            &HSTRING::from("BihuiWorkshop/1.0"),
            access,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ));
        if ses.0.is_null() {
            return Err(last());
        }
        // 解析地址、建连接最多等 15 秒（连不上早点说，别让「停止」等半天）；收发按调用方给的
        let short = timeout_ms.min(15_000);
        WinHttpSetTimeouts(ses.0, short, short, timeout_ms, timeout_ms)
            .map_err(map_err)?;
        let con = H(WinHttpConnect(
            ses.0,
            &HSTRING::from(u.host.as_str()),
            u.port,
            0,
        ));
        if con.0.is_null() {
            return Err(last());
        }
        let flags = if u.secure {
            WINHTTP_FLAG_SECURE
        } else {
            WINHTTP_OPEN_REQUEST_FLAGS(0)
        };
        let req = H(WinHttpOpenRequest(
            con.0,
            &HSTRING::from(method),
            &HSTRING::from(u.path.as_str()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        ));
        if req.0.is_null() {
            return Err(last());
        }
        // 等回应头的时间另有一项，不设的话默认要等 90 秒
        let ms = (timeout_ms as u32).to_le_bytes();
        WinHttpSetOption(
            Some(req.0 as *const _),
            WINHTTP_OPTION_RECEIVE_RESPONSE_TIMEOUT,
            Some(&ms),
        )
        .map_err(map_err)?;
        // 带着密钥的请求不跟着跳转走：地址填错、被劫持时，跳到别的主机会把密钥一起带过去。正常的接口不用跳转
        if headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization")) {
            let never = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_le_bytes();
            WinHttpSetOption(Some(req.0 as *const _), WINHTTP_OPTION_REDIRECT_POLICY, Some(&never)).map_err(map_err)?;
        }
        let hdr: Vec<u16> = headers
            .iter()
            .map(|(k, v)| format!("{k}: {v}\r\n"))
            .collect::<String>()
            .encode_utf16()
            .collect();
        let opt = if body.is_empty() {
            None
        } else {
            Some(body.as_ptr() as *const core::ffi::c_void)
        };
        WinHttpSendRequest(
            req.0,
            (!hdr.is_empty()).then_some(&hdr[..]),
            opt,
            body.len() as u32,
            body.len() as u32,
            0,
        )
        .map_err(map_err)?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).map_err(map_err)?;
        let mut code: u32 = 0;
        let mut len = 4u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut code as *mut u32 as *mut _),
            &mut len,
            std::ptr::null_mut(),
        )
        .map_err(map_err)?;
        let mut total: u64 = 0;
        {
            let mut v = [0u16; 32];
            let mut len = (v.len() * 2) as u32;
            if WinHttpQueryHeaders(req.0, WINHTTP_QUERY_CONTENT_LENGTH, PCWSTR::null(), Some(v.as_mut_ptr() as *mut _), &mut len, std::ptr::null_mut()).is_ok() {
                total = String::from_utf16_lossy(&v[..len as usize / 2]).trim().parse().unwrap_or(0);
            }
        }
        // 回答最多收这么多：最大的模型文件不到 100MB；地址填错、对方乱回时不至于把内存吃光
        const MAX_BODY: usize = 256 << 20;
        let mut out = Vec::with_capacity(total.min(MAX_BODY as u64) as usize);
        loop {
            if !on(out.len() as u64, total) {
                return Err(NetErr::Cancelled);
            }
            if out.len() > MAX_BODY {
                return Err(NetErr::Other("服务回的内容太大，不像是正常回答".into()));
            }
            let mut n = 0u32;
            WinHttpQueryDataAvailable(req.0, &mut n).map_err(map_err)?;
            if n == 0 {
                break;
            }
            let at = out.len();
            out.resize(at + n as usize, 0);
            let mut got = 0u32;
            WinHttpReadData(req.0, out[at..].as_mut_ptr() as *mut _, n, &mut got)
                .map_err(map_err)?;
            out.truncate(at + got as usize);
            if got == 0 {
                break;
            }
        }
        Ok(Resp {
            status: code as u16,
            body: out,
        })
    }
}

#[cfg(not(windows))]
pub fn request_with(
    _method: &str,
    url: &str,
    _headers: &[(&str, &str)],
    _body: &[u8],
    _timeout_ms: i32,
    _on: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<Resp, NetErr> {
    parse_url(url)?;
    Err(NetErr::Other("这个系统上还不能联网识别".into()))
}

const ENTROPY: &[u8] = b"bihui-workshop-ocr-key";

/// 用当前 Windows 用户的身份加密。
#[cfg(windows)]
pub fn protect(plain: &[u8]) -> Result<Vec<u8>, String> {
    dpapi(plain, true)
}

/// 解开 `protect` 存下的东西；换了 Windows 用户或换了电脑就解不开。
#[cfg(windows)]
pub fn unprotect(sealed: &[u8]) -> Result<Vec<u8>, String> {
    dpapi(sealed, false)
}

#[cfg(windows)]
fn dpapi(data: &[u8], seal: bool) -> Result<Vec<u8>, String> {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::*;
    let inp = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    };
    let ent = CRYPT_INTEGER_BLOB {
        cbData: ENTROPY.len() as u32,
        pbData: ENTROPY.as_ptr() as *mut u8,
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        let r = if seal {
            CryptProtectData(
                &inp,
                &HSTRING::from("bihui-ocr"),
                Some(&ent),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &inp,
                None,
                Some(&ent),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        r.map_err(|e| {
            if seal {
                format!("密钥加密失败：{}", e.message())
            } else {
                "保存的密钥解不开（可能换了 Windows 用户或电脑），请重新填写".to_string()
            }
        })?;
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData as *mut _)));
        Ok(v)
    }
}

#[cfg(not(windows))]
pub fn protect(_plain: &[u8]) -> Result<Vec<u8>, String> {
    Err("这个系统上还不能保存密钥".into())
}

#[cfg(not(windows))]
pub fn unprotect(_sealed: &[u8]) -> Result<Vec<u8>, String> {
    Err("这个系统上还不能保存密钥".into())
}

/// 服务地址里的主机（带端口），密钥认它：只发给填密钥时的那个服务。
pub fn host_of(url: &str) -> String {
    parse_url(url.trim()).map(|u| format!("{}:{}", u.host.to_ascii_lowercase(), u.port)).unwrap_or_default()
}

/// 地址不加密（http，又不是本机）：图片和密钥一路上谁都看得见。
pub fn is_plain(url: &str) -> bool {
    parse_url(url.trim()).is_ok_and(|u| !u.secure && !is_local(&u.host))
}

/// 把密钥（连同它是给哪个主机用的）加密后存进文件；空字符串就删掉文件。
pub fn save_key(path: &std::path::Path, key: &str, host: &str) -> Result<(), String> {
    let key = key.trim();
    if key.is_empty() {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("删除密钥失败：{e}")),
            _ => Ok(()),
        };
    }
    let sealed = protect(format!("{host}\n{key}").as_bytes())?;
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).map_err(|e| format!("保存密钥失败：{e}"))?;
    }
    std::fs::write(path, sealed).map_err(|e| format!("保存密钥失败：{e}"))
}

/// 读出（密钥，给哪个主机用的）；没存过返回 `Ok(None)`。以前存的没记主机，主机是空的。
pub fn load_key(path: &std::path::Path) -> Result<Option<(String, String)>, String> {
    let sealed = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("读取密钥失败：{e}")),
    };
    let plain = unprotect(&sealed)?;
    let s = String::from_utf8(plain).map_err(|_| "保存的密钥损坏，请重新填写")?;
    Ok(Some(match s.split_once('\n') {
        Some((h, k)) => (k.to_string(), h.to_string()),
        None => (s, String::new()),
    }))
}

/// 给人看的密钥：只露头尾几位。
pub fn mask(key: &str) -> String {
    let c: Vec<char> = key.chars().collect();
    if c.len() <= 8 {
        return "•".repeat(c.len());
    }
    format!(
        "{}••••{}",
        c[..4].iter().collect::<String>(),
        c[c.len() - 4..].iter().collect::<String>()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let u = parse_url("https://api.siliconflow.cn/v1/chat/completions").unwrap();
        assert!(
            u.secure
                && u.host == "api.siliconflow.cn"
                && u.port == 443
                && u.path == "/v1/chat/completions"
        );
        let u = parse_url("http://127.0.0.1:8123").unwrap();
        assert!(!u.secure && u.port == 8123 && u.path == "/");
        assert!(parse_url("ftp://x").is_err());
        let u = parse_url("http://[::1]/v1").unwrap();
        assert!(u.host == "[::1]" && u.port == 80 && u.path == "/v1");
        let u = parse_url("http://[::1]:8080").unwrap();
        assert!(u.host == "[::1]" && u.port == 8080);
        assert_eq!(mask("sk-abcdefghijklmn"), "sk-a••••klmn");
    }

    #[cfg(windows)]
    #[test]
    fn key_round_trip_is_not_plain_text() {
        let dir = std::env::temp_dir().join(format!("bh_ocr_key_{}", std::process::id()));
        let p = dir.join("secret").join("ocr-key.bin");
        save_key(&p, "  sk-test-1234567890  ", "a.b:443").unwrap();
        let raw = std::fs::read(&p).unwrap();
        assert!(
            !raw.windows(10).any(|w| w == b"1234567890"),
            "文件里不能有明文"
        );
        assert_eq!(load_key(&p).unwrap(), Some(("sk-test-1234567890".to_string(), "a.b:443".to_string())));
        // 以前存的没记主机，照样读得出
        std::fs::write(&p, protect(b"sk-old").unwrap()).unwrap();
        assert_eq!(load_key(&p).unwrap(), Some(("sk-old".to_string(), String::new())));
        std::fs::write(&p, b"garbage").unwrap();
        assert!(load_key(&p).unwrap_err().contains("重新填写"));
        save_key(&p, "", "").unwrap();
        assert_eq!(load_key(&p).unwrap(), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}
