//! 手机录字：在局域网上临时开一个只管录字的小网页，手机扫码打开就能写。
//!
//! - 不碰程序本来的接口（那个只许本机访问）；单独开一个随机端口，只认 4 个地址。
//! - 每次打开换一个一次性口令，地址里不带口令的一律拒绝。
//! - 点「手机录字」才开，关掉录字窗口、点「停止」或者 15 分钟没人用就自动关。

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub type P = [f32; 2];

/// 手机网页看到的状态。
#[derive(Debug, Clone, Default, Serialize)]
pub struct Shared {
    /// 正在写的字（空表示写完了）。
    pub ch: String,
    /// 参考笔画（0～1 方格），网页上画成淡灰的模板字。
    pub refr: Vec<Vec<P>>,
    /// 第几个、一共几个、写好几个。
    pub i: usize,
    pub n: usize,
    pub done: usize,
    /// 字表里当前字附近的一段（字、写没写），手机上排成格子，点哪个写哪个。
    pub grid: Vec<(String, bool)>,
    /// 格子里第一个字在字表里的位置。
    pub grid_from: usize,
}

/// 回手机的话：存成了没有。没回就丢掉的算没存成。
#[derive(Debug, Clone, Default)]
pub struct Ack(Option<Sender<bool>>);

impl Ack {
    pub fn done(&self, ok: bool) {
        if let Some(t) = &self.0 {
            let _ = t.send(ok);
        }
    }
}

impl PartialEq for Ack {
    fn eq(&self, _: &Ack) -> bool {
        true
    }
}

/// 手机发来的。
#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    /// 写好的一个字。存完（或没存成）要用 `ack` 回一声，手机等着。
    Put { ch: String, strokes: Vec<Vec<P>>, ack: Ack },
    Skip { ch: String },
    /// 在手机上点了格子里的某个字。
    Goto { ch: String },
}

#[derive(Deserialize)]
struct PutBody {
    ch: String,
    strokes: Vec<Vec<P>>,
}

pub struct Lan {
    pub url: String,
    pub token: String,
    pub rx: Receiver<Msg>,
    pub state: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) port: u16,
}

impl Lan {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
    /// 服务还开着吗（超时会自己关）。
    pub fn alive(&self) -> bool {
        !self.stop.load(Ordering::Relaxed)
    }
}

impl Drop for Lan {
    fn drop(&mut self) {
        self.stop();
    }
}

fn token() -> String {
    let mut s = String::new();
    for k in 0..2u64 {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(k);
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
        s += &format!("{:016x}", h.finish());
    }
    s
}

/// 本机在局域网里的地址：UDP「连」一个内网地址只是让系统选网卡，不会真发包。
fn local_ip() -> Option<std::net::IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("10.254.254.254:1").ok()?;
    let ip = s.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

const IDLE: Duration = Duration::from_secs(15 * 60);
const MAX_BODY: usize = 512 * 1024;
/// 同时最多几个连接。
const MAX_BUSY: usize = 24;

/// 把字表当前字附近的一段放进手机格子：从当前字往上两行开始，一共 5 行 × 7 列。
pub fn grid_of(chars: &[char], done: impl Fn(char) -> bool, i: usize) -> (Vec<(String, bool)>, usize) {
    let from = (i / 7).saturating_sub(2) * 7;
    (chars.iter().skip(from).take(35).map(|c| (c.to_string(), done(*c))).collect(), from)
}

/// 打开手机录字服务。`bind_loopback` 只给测试用（只绑本机）。
pub fn start(init: Shared, bind_loopback: bool) -> Result<Lan, String> {
    let ip = if bind_loopback { Some("127.0.0.1".parse().unwrap()) } else { local_ip() };
    let ip = ip.ok_or("这台电脑没有连到局域网（Wi-Fi 或网线），手机连不过来")?;
    // 只听二维码上那个局域网地址：VPN、虚拟网卡、有公网地址的网卡上的人连不进来
    let listener = TcpListener::bind((ip, 0)).map_err(|e| format!("开不了手机录字的端口：{e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let tok = token();
    let url = format!("http://{ip}:{port}/?t={tok}");
    let state = Arc::new(Mutex::new(init));
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = channel();
    let (st, sp, tk) = (state.clone(), stop.clone(), tok.clone());
    std::thread::spawn(move || serve(listener, Ctx { tok: tk, state: st, tx, owner: Mutex::new(None), last: Mutex::new(Instant::now()) }, sp));
    Ok(Lan { url, token: tok, rx, state, stop, port })
}

/// 状态码、内容类型、内容。
type Reply = (u16, &'static str, String);

const TEXT: &str = "text/plain; charset=utf-8";
const JSON: &str = "application/json; charset=utf-8";

fn text(code: u16, s: &str) -> Reply {
    (code, TEXT, s.into())
}

/// 收、发一份请求最多花多久：走出 Wi-Fi、故意慢慢发的连接到点就断，不会一直占着。
const LIMIT: Duration = Duration::from_secs(10);
/// 等电脑这边把字存进字库最多多久。
const SAVE_WAIT: Duration = Duration::from_secs(20);
const MAX_HEAD: usize = 16 * 1024;

struct Req {
    post: bool,
    path: String,
    query: String,
    len: Result<usize, Reply>,
    /// 跟着请求头一起收到的那一截内容。
    rest: Vec<u8>,
}

/// 收一截，超过总时限就算失败。
fn some(s: &mut TcpStream, buf: &mut Vec<u8>, until: Instant) -> Option<()> {
    let left = until.checked_duration_since(Instant::now()).filter(|d| !d.is_zero())?;
    s.set_read_timeout(Some(left)).ok()?;
    let mut b = [0u8; 8192];
    match s.read(&mut b) {
        Ok(0) | Err(_) => None,
        Ok(n) => {
            buf.extend_from_slice(&b[..n]);
            Some(())
        }
    }
}

/// 收请求头。说自己有多长不算数：只记下来，超过 [`MAX_BODY`] 的不收，也不按它去要内存。
fn head(s: &mut TcpStream, until: Instant) -> Option<Req> {
    let mut buf = Vec::new();
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > MAX_HEAD {
            return None;
        }
        some(s, &mut buf, until)?;
    };
    let rest = buf.split_off(end + 4);
    let h = String::from_utf8_lossy(&buf).into_owned();
    let mut lines = h.lines();
    let mut first = lines.next()?.split(' ');
    let (method, url) = (first.next()?, first.next()?);
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let field = |name: &str| h.lines().skip(1).filter_map(|l| l.split_once(':')).find(|(k, _)| k.trim().eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_string());
    let len = match field("content-length") {
        _ if field("transfer-encoding").is_some() => Err(text(411, "要写明内容多长")),
        None => Ok(0),
        // 位数再多、大得放不下的数也是「太大了」
        Some(v) if !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) => match v.parse::<usize>() {
            Ok(n) if n <= MAX_BODY => Ok(n),
            _ => Err(text(413, "太大了")),
        },
        Some(_) => Err(text(400, "数据不对")),
    };
    Some(Req { post: method == "POST", path: path.into(), query: query.into(), len, rest })
}

fn send(s: &mut TcpStream, (code, ctype, body): Reply) {
    let why = if code == 200 { "OK" } else { "Error" };
    let h = format!("HTTP/1.1 {code} {why}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n", body.len());
    let _ = s.set_write_timeout(Some(LIMIT));
    let _ = s.write_all(h.as_bytes()).and_then(|()| s.write_all(body.as_bytes()));
    let _ = s.shutdown(std::net::Shutdown::Write);
}

/// 手机发来的一份内容（存字、跳过、换字）。
fn take(body: &[u8], path: &str, tx: &Sender<Msg>) -> Reply {
    let Ok(b) = serde_json::from_slice::<PutBody>(body) else { return text(400, "数据不对") };
    let gone = || text(503, "电脑上的手机录字已经关了");
    let msg = match path {
        "/skip" => Msg::Skip { ch: b.ch },
        "/goto" => Msg::Goto { ch: b.ch },
        _ => {
            let clean: Vec<Vec<P>> = b
                .strokes
                .into_iter()
                .take(64)
                .map(|s| s.into_iter().take(4000).filter(|p| p.iter().all(|v| v.is_finite())).map(|p| [p[0].clamp(-0.2, 1.2), p[1].clamp(-0.2, 1.2)]).collect::<Vec<P>>())
                .filter(|s| !s.is_empty())
                .collect();
            if clean.is_empty() {
                return text(400, "没有笔画");
            }
            // 等电脑真的存进字库再回话：存不成（磁盘满、字库被占）手机上的笔画还留着，能再点一次
            let (ack, saved) = channel();
            if tx.send(Msg::Put { ch: b.ch, strokes: clean, ack: Ack(Some(ack)) }).is_err() {
                return gone();
            }
            return match saved.recv_timeout(SAVE_WAIT) {
                Ok(true) => (200, JSON, "{}".into()),
                _ => text(500, "电脑上没存成"),
            };
        }
    };
    if tx.send(msg).is_err() {
        return gone();
    }
    (200, JSON, "{}".into())
}

struct Ctx {
    tok: String,
    state: Arc<Mutex<Shared>>,
    tx: Sender<Msg>,
    /// 第一台带对口令连上来的设备：之后只认它（看见过网址的别人拿同一个口令也进不来）。
    owner: Mutex<Option<IpAddr>>,
    /// 最近一次真在录（存字、跳过、换字）。
    last: Mutex<Instant>,
}

fn answer(c: &Ctx, s: &mut TcpStream, from: IpAddr) -> Option<Reply> {
    let until = Instant::now() + LIMIT;
    let mut r = head(s, until)?;
    if !r.query.split('&').any(|kv| kv.strip_prefix("t=") == Some(c.tok.as_str())) {
        return Some(text(403, "口令不对。请在电脑上重新扫码。"));
    }
    if *c.owner.lock().ok()?.get_or_insert(from) != from {
        return Some(text(403, "已经有一台手机在录了。要换手机，在电脑上关掉手机录字再重新扫码。"));
    }
    // 只有真在录才算有人用：页面开着自己每 1.5 秒拉一次状态不算，放着不写 15 分钟就关
    if r.post {
        *c.last.lock().ok()? = Instant::now();
    }
    Some(match (r.post, r.path.as_str()) {
        (false, "/") => (200, "text/html; charset=utf-8", PAGE.into()),
        (false, "/state") => {
            let s = c.state.lock().map(|s| s.clone()).unwrap_or_default();
            (200, JSON, serde_json::to_string(&s).unwrap_or_default())
        }
        (true, "/put" | "/skip" | "/goto") => {
            let n = match r.len {
                Ok(n) => n,
                Err(e) => return Some(e),
            };
            while r.rest.len() < n {
                some(s, &mut r.rest, until)?;
            }
            take(&r.rest[..n], &r.path, &c.tx)
        }
        _ => text(404, "没有这个地址"),
    })
}

fn serve(listener: TcpListener, ctx: Ctx, stop: Arc<AtomicBool>) {
    let ctx = Arc::new(ctx);
    let busy = Arc::new(AtomicUsize::new(0));
    let others = Arc::new(AtomicUsize::new(0));
    while !stop.load(Ordering::Relaxed) {
        if ctx.last.lock().is_ok_and(|t| t.elapsed() > IDLE) {
            stop.store(true, Ordering::Relaxed);
            break;
        }
        let Ok((mut s, from)) = listener.accept() else {
            std::thread::sleep(Duration::from_millis(30));
            continue;
        };
        // 正在录的那台和别的设备分开计数：别的设备连得再多也占不掉它的位置
        let owner = ctx.owner.lock().ok().and_then(|o| *o);
        let (count, max) = if owner.is_some_and(|o| o != from.ip()) { (&others, 4) } else { (&busy, MAX_BUSY) };
        if count.load(Ordering::Relaxed) >= max {
            continue;
        }
        count.fetch_add(1, Ordering::Relaxed);
        let (ctx, count) = (ctx.clone(), count.clone());
        std::thread::spawn(move || {
            let _ = s.set_nonblocking(false);
            if let Some(r) = answer(&ctx, &mut s, from.ip()) {
                send(&mut s, r);
            }
            count.fetch_sub(1, Ordering::Relaxed);
        });
    }
}

/// 手机上的录字页面（不引用任何外部资源）。
const PAGE: &str = r##"<!DOCTYPE html><html lang="zh"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,maximum-scale=1,user-scalable=no">
<title>手机录字</title><style>
*{box-sizing:border-box;-webkit-user-select:none;user-select:none}
body{margin:0;font-family:system-ui,sans-serif;background:#f4f5f7;color:#222}
header{background:#2f6fed;color:#fff;padding:10px 14px;display:flex;justify-content:space-between;font-size:15px}
#grid{display:grid;grid-template-columns:repeat(7,1fr);gap:5px;padding:8px 10px 0;max-height:150px;overflow:auto}
#grid div{border:1px solid #cfd6e4;border-radius:6px;text-align:center;font-size:17px;padding:5px 0;background:#fff;color:#888}
#grid div.ok{background:#e6f6ec;border-color:#9bd3ae;color:#16733a}#grid div.cur{border:2px solid #2f6fed;color:#2f6fed;font-weight:700}
#tip{padding:8px 14px 4px;font-size:14px}#ch{font-size:22px;font-weight:700;margin-left:6px}
.opts{display:flex;gap:6px;padding:0 14px 8px;align-items:center;font-size:13px;color:#666}
.opts button{flex:none;font-size:13px;padding:5px 10px;border-radius:6px}.opts button.on{background:#e8efff;border-color:#2f6fed;color:#2f6fed}
#box{margin:0 auto;display:block;background:#fff;border-radius:12px;touch-action:none;box-shadow:0 1px 4px #0002}
.bar{display:flex;gap:8px;padding:12px 14px}
button{flex:1;font-size:16px;padding:12px 0;border-radius:9px;border:1px solid #ccd;background:#fff}
button.go{background:#2f6fed;color:#fff;border-color:#2f6fed;flex:2}
#msg{text-align:center;color:#888;font-size:13px;min-height:18px}
</style></head><body>
<header><span>我的手写 · 手机录字</span><span id="prog"></span></header>
<div id="grid"></div>
<div id="tip">正在写<span id="ch"></span><div style="font-size:12px;color:#888">淡灰的是模板字，仅供参照，不必照着写</div></div>
<div class="opts"><button id="ref" class="on">参照：框内</button><span style="margin-left:8px">框</span><button data-b="0">小</button><button data-b="1" class="on">中</button><button data-b="2">大</button></div>
<canvas id="box"></canvas>
<div id="msg"></div>
<div class="bar"><button id="undo">撤销</button><button id="clear">清除</button><button id="skip">跳过</button><button id="ok" class="go">完成 · 下一字</button></div>
<script>
const T=new URLSearchParams(location.search).get('t');const q=p=>p+'?t='+T;
const cv=document.getElementById('box'),g=cv.getContext('2d');let S=null,strokes=[],cur=null,W=0,REF=true,BX=1;
// 写字框（橙色虚线）在画布里的位置：字的 0～1 方格就是这个框
const bx=()=>{const k=[0.62,0.78,0.94][BX];return{o:W*(1-k)/2,s:W*k}};
const X=p=>{const b=bx();return[b.o+p[0]*b.s,b.o+p[1]*b.s]};
function size(){W=Math.min(innerWidth-28,innerHeight-330,520);const r=devicePixelRatio||1;cv.width=W*r;cv.height=W*r;cv.style.width=W+'px';cv.style.height=W+'px';g.setTransform(r,0,0,r,0,0);draw()}
function draw(){g.clearRect(0,0,W,W);g.strokeStyle='#e8b4a8';g.setLineDash([6,6]);g.lineWidth=1;g.beginPath();g.moveTo(W/2,0);g.lineTo(W/2,W);g.moveTo(0,W/2);g.lineTo(W,W/2);g.stroke();g.setLineDash([]);
g.strokeRect(1,1,W-2,W-2);const b=bx();g.strokeStyle='#f0a07a';g.setLineDash([5,4]);g.strokeRect(b.o,b.o,b.s,b.s);g.setLineDash([]);g.lineCap='round';g.lineJoin='round';
const line=s=>{g.beginPath();s.forEach((p,i)=>{const q=X(p);i?g.lineTo(q[0],q[1]):g.moveTo(q[0],q[1])});g.stroke()};
if(REF&&S&&S.refr){g.strokeStyle='#d9dbe0';g.lineWidth=b.s*0.06;S.refr.forEach(line)}
g.strokeStyle='#1c2340';g.lineWidth=Math.max(3,W*0.012);strokes.concat(cur?[cur]:[]).forEach(line)}
function pt(e){const r=cv.getBoundingClientRect(),b=bx();return[(e.clientX-r.left-b.o)/b.s,(e.clientY-r.top-b.o)/b.s]}
cv.onpointerdown=e=>{cv.setPointerCapture(e.pointerId);cur=[pt(e)];draw()};
cv.onpointermove=e=>{if(cur){cur.push(pt(e));draw()}};
cv.onpointerup=cv.onpointercancel=()=>{if(cur&&cur.length>0){if(cur.length==1)cur.push(cur[0]);strokes.push(cur)}cur=null;draw()};
async function load(){try{const r=await fetch(q('/state'));if(r.status==403){msg('口令失效了，请在电脑上重新扫码');return}const s=await r.json();
if(!S||s.ch!==S.ch){strokes=[]}S=s;document.getElementById('ch').textContent=s.ch||'（写完了）';document.getElementById('prog').textContent=s.done+'/'+s.n;grid();draw()}catch(e){msg('连不上电脑，录字可能已经关了')}}
function grid(){const el=document.getElementById('grid');el.innerHTML='';(S.grid||[]).forEach((c,k)=>{const d=document.createElement('div');d.textContent=c[0];
if(c[1])d.className='ok';if(S.grid_from+k===S.i)d.className='cur';d.onclick=async()=>{await post('/goto',{ch:c[0],strokes:[]});setTimeout(load,250)};el.appendChild(d)})}
document.getElementById('ref').onclick=e=>{REF=!REF;e.target.textContent=REF?'参照：框内':'参照：不显示';e.target.classList.toggle('on',REF);draw()};
document.querySelectorAll('[data-b]').forEach(el=>el.onclick=()=>{BX=+el.dataset.b;document.querySelectorAll('[data-b]').forEach(x=>x.classList.toggle('on',x===el));strokes=[];draw()});
function msg(t){document.getElementById('msg').textContent=t}
async function post(p,b){try{const r=await fetch(q(p),{method:'POST',body:JSON.stringify(b)});return r.ok}catch(e){return false}}
document.getElementById('undo').onclick=()=>{strokes.pop();draw()};
document.getElementById('clear').onclick=()=>{strokes=[];draw()};
document.getElementById('skip').onclick=async()=>{if(S&&S.ch){await post('/skip',{ch:S.ch,strokes:[]});setTimeout(load,300)}};
document.getElementById('ok').onclick=async()=>{if(!S||!S.ch)return;if(!strokes.length){msg('还没写');return}
msg('正在保存…');if(await post('/put',{ch:S.ch,strokes})){msg('已保存「'+S.ch+'」');strokes=[];setTimeout(load,300)}else msg('电脑上没存成，再点一次「完成」')};
addEventListener('resize',size);size();load();setInterval(load,1500);
</script></body></html>"##;

#[cfg(test)]
mod tests {
    use super::*;

    fn http(port: u16, req: &str) -> (u16, String) {
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(req.as_bytes()).unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        let code = out.split(' ').nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
        (code, out.split("\r\n\r\n").nth(1).unwrap_or("").to_string())
    }

    #[test]
    fn token_required_only_four_paths_and_strokes_arrive() {
        let lan = start(Shared { ch: "海".into(), i: 0, n: 3, ..Default::default() }, true).unwrap();
        assert!(lan.url.contains(&lan.token) && lan.token.len() == 32);
        let p = lan.port;
        let t = lan.token.clone();
        assert_eq!(http(p, "GET /state HTTP/1.0\r\n\r\n").0, 403);
        assert_eq!(http(p, "GET /state?t=wrong HTTP/1.0\r\n\r\n").0, 403);
        let (c, body) = http(p, &format!("GET /state?t={t} HTTP/1.0\r\n\r\n"));
        assert_eq!(c, 200);
        assert!(body.contains("\"ch\":\"海\""), "{body}");
        assert!(http(p, &format!("GET /?t={t} HTTP/1.0\r\n\r\n")).1.contains("手机录字"));
        assert_eq!(http(p, &format!("GET /api/doc?t={t} HTTP/1.0\r\n\r\n")).0, 404);
        let b = r#"{"ch":"海","strokes":[[[0.1,0.2],[0.3,0.4]],[]]}"#;
        let put = |b: &str| {
            let r = format!("POST /put?t={t} HTTP/1.0\r\nContent-Length: {}\r\n\r\n{b}", b.len());
            std::thread::spawn(move || http(p, &r).0)
        };
        // 电脑存成了才说存好了；没存成、没人理都不能说存好了
        for (say, code) in [(Some(true), 200), (Some(false), 500), (None, 500)] {
            let h = put(b);
            let m = lan.rx.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(m, Msg::Put { ch: "海".into(), strokes: vec![vec![[0.1, 0.2], [0.3, 0.4]]], ack: Ack::default() });
            if let (Msg::Put { ack, .. }, Some(ok)) = (&m, say) {
                ack.done(ok);
            }
            drop(m);
            assert_eq!(h.join().unwrap(), code);
        }
        let b = r#"{"ch":"海","strokes":[]}"#;
        assert_eq!(http(p, &format!("POST /put?t={t} HTTP/1.0\r\nContent-Length: {}\r\n\r\n{b}", b.len())).0, 400);
        // 发到一半断了的那份不挡别人
        let mut half = std::net::TcpStream::connect(("127.0.0.1", p)).unwrap();
        half.write_all(format!("POST /put?t={t} HTTP/1.1\r\nHost: x\r\nContent-Length: 4000\r\n\r\n{{\"ch\"").as_bytes()).unwrap();
        std::thread::sleep(Duration::from_millis(400));
        let b = r#"{"ch":"海","strokes":[]}"#;
        assert_eq!(http(p, &format!("POST /skip?t={t} HTTP/1.0\r\nContent-Length: {}\r\n\r\n{b}", b.len())).0, 200);
        assert_eq!(lan.rx.recv_timeout(Duration::from_secs(2)).unwrap(), Msg::Skip { ch: "海".into() });
        drop(half);
        // 说自己有几百 GB：不照着要内存，马上拒绝；没带口令的也一样，服务还活着
        for q in [format!("?t={t}"), String::new()] {
            for n in ["900000000000", "18446744073709551615", "99999999999999999999999999"] {
                let c = http(p, &format!("POST /put{q} HTTP/1.1\r\nContent-Length: {n}\r\n\r\nx")).0;
                assert_eq!(c, if q.is_empty() { 403 } else { 413 });
            }
        }
        // 连上不说话的占着位置，别的照样能用
        let idle: Vec<_> = (0..10).map(|_| std::net::TcpStream::connect(("127.0.0.1", p)).unwrap()).collect();
        assert_eq!(http(p, &format!("GET /state?t={t} HTTP/1.1\r\n\r\n")).0, 200);
        drop(idle);
        lan.stop();
        std::thread::sleep(Duration::from_millis(500));
        assert!(std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], p).into(), Duration::from_millis(300)).is_err() || http(p, &format!("GET /state?t={t} HTTP/1.0\r\n\r\n")).0 == 0);
    }
}
