//! 断点续写：开始写的时候把整页指令存盘，边写边记进度；停止、断线、断电、程序关掉以后，从断掉的那一笔接着写。
//!
//! 固件回 `ok` 只表示「收到了」，所以记下的进度比笔尖实际位置超前，续写时要往回退几笔。

use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};

use bh_config::model::MachineType;
use bh_serial::controller::Modal;
use serde::{Deserialize, Serialize};

use crate::porting_ext::{build_stream_trace_segs_with_ctx, StreamTraceContext};
use crate::serial_mgr::{now_ms, TelemetrySnapshot};
use crate::tempo::Ratio;
use crate::SharedState;

/// 一笔：从空走那一行开始，到下一笔空走之前。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stroke {
    /// 空走那一行（从 0 起）。
    pub line: usize,
    /// 起点：机器坐标（毫米），EBB 是从原点算起的步数。
    pub at: (f64, f64),
}

pub(crate) fn words(l: &str) -> impl Iterator<Item = (char, f64)> + '_ {
    let b = l.as_bytes();
    let mut i = 0;
    std::iter::from_fn(move || {
        while i < b.len() && !b[i].is_ascii_alphabetic() {
            i += 1;
        }
        if i >= b.len() {
            return None;
        }
        let c = b[i].to_ascii_uppercase() as char;
        i += 1;
        let s = i;
        while i < b.len() && !b[i].is_ascii_alphabetic() {
            i += 1;
        }
        Some((c, l[s..i].trim().parse().unwrap_or(f64::NAN)))
    })
}

/// 空走到哪；不是空走返回 `None`。
fn travel(l: &str, last: (f64, f64)) -> Option<(f64, f64)> {
    let mut w = words(l);
    if w.next() != Some(('G', 0.0)) {
        return None;
    }
    let (mut p, mut hit) = (last, false);
    for (c, v) in w {
        match c {
            'X' if v.is_finite() => (p.0, hit) = (v, true),
            'Y' if v.is_finite() => (p.1, hit) = (v, true),
            'G' => return None,
            _ => {}
        }
    }
    hit.then_some(p)
}

/// 把整页指令按笔切开。相对坐标写的外部文件切不了，返回错误。
pub fn strokes(gcode: &str, kind: MachineType) -> Result<Vec<Stroke>, String> {
    let mut out: Vec<Stroke> = Vec::new();
    // 每一笔里有没有真的动笔
    let mut inked: Vec<bool> = Vec::new();
    if kind == MachineType::Ebb {
        let (mut pos, mut down) = ((0f64, 0f64), false);
        for (i, l) in gcode.lines().enumerate() {
            let f: Vec<&str> = l.trim().split(',').collect();
            match f.as_slice() {
                ["SP", s, ..] => {
                    down = *s == "0";
                    if let (true, Some(k)) = (down, inked.last_mut()) {
                        *k = true;
                    }
                }
                ["XM", _, a, b] => {
                    pos.0 += a.parse::<f64>().unwrap_or(0.0);
                    pos.1 += b.parse::<f64>().unwrap_or(0.0);
                    if !down {
                        out.push(Stroke { line: i, at: pos });
                        inked.push(false);
                    }
                }
                _ => {}
            }
        }
    } else {
        let mut pos = (0.0, 0.0);
        // G20 的文件是英寸；起点要给毫米
        let mut unit = 1.0;
        for (i, l) in gcode.lines().enumerate() {
            let l = l.trim();
            for (_, g) in words(l).filter(|w| w.0 == 'G') {
                unit = if g == 20.0 { 25.4 } else if g == 21.0 { 1.0 } else { unit };
            }
            if words(l).any(|w| w == ('G', 91.0)) {
                return Err("这份 G-code 用的是相对坐标，不能从中间接着写".into());
            }
            if let Some(p) = travel(l, pos) {
                pos = p;
                out.push(Stroke { line: i, at: (p.0 * unit, p.1 * unit) });
                inked.push(false);
                continue;
            }
            for (c, v) in words(l) {
                match c {
                    'X' if v.is_finite() => pos.0 = v,
                    'Y' if v.is_finite() => pos.1 = v,
                    _ => continue,
                }
            }
            if let Some(k) = inked.last_mut() {
                *k = true;
            }
        }
        // 最后那次回原点后面可能还跟着结尾指令
        if let (Some(k), Some(s)) = (inked.last_mut(), out.last()) {
            let tail = gcode.lines().skip(s.line + 1).any(|l| words(l.trim()).any(|w| matches!(w.0, 'X' | 'Y' | 'P' | 'M')));
            *k = *k && tail;
        }
    }
    let mut it = inked.iter();
    out.retain(|_| *it.next().unwrap_or(&false));
    if out.is_empty() {
        return Err("这份指令里没有可以接着写的笔画".into());
    }
    Ok(out)
}

/// 从第 `k` 笔起的续写程序，以及它里面第一行对应的「开头」有几行。
///
/// 开头照抄第一笔之前的行，但去掉「把当前位置设为原点」，笔这时已经在起点上方了。
pub fn program(gcode: &str, kind: MachineType, all: &[Stroke], k: usize, pen_up: &str) -> (String, usize) {
    let lines: Vec<&str> = gcode.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let mut out: Vec<&str> = Vec::new();
    if let Some(first) = all.first() {
        out.extend(lines[..first.line].iter().filter(|l| !is_zero(l)));
    }
    // 从头到这一笔之前，机器停在什么状态（单位、激光开没开）；`cur` 是照抄开头以后的状态
    let (mut then, mut cur) = (Modal::default(), Modal::default());
    if kind != MachineType::Ebb {
        lines[..all[k].line.min(lines.len())].iter().for_each(|l| then.absorb(code(l)));
        out.iter().for_each(|l| cur.absorb(code(l)));
    }
    // 抬笔高度是毫米：英寸文件里先换回毫米，抬完再换回去，不然 5 毫米变成 5 英寸
    if cur.inch == Some(true) {
        out.push("G21");
    }
    out.push(pen_up);
    if then.inch == Some(true) {
        out.push("G20");
    }
    let from = all[k].line + usize::from(kind == MachineType::Ebb);
    // 跳过的那些行里设过的速度（F）和走法（G0/G1）是「模态」的，后面的行不再写：
    // 断电重连后机器已复位，不补上的话外部文件续写第一条 G1 就报没有进给速度（Grbl error:22）
    let modal = (kind != MachineType::Ebb).then(|| {
        let (mut f, mut g) = (None, None);
        for l in &lines[..from.min(lines.len())] {
            for (c, v) in words(code(l)) {
                match c {
                    'F' if v.is_finite() && v > 0.0 => f = Some(v),
                    'G' if v == 0.0 || v == 1.0 => g = Some(v as u8),
                    _ => {}
                }
            }
        }
        f.map(|f| format!("G{} F{}", g.unwrap_or(1), f))
    }).flatten();
    if let Some(m) = &modal {
        out.push(m);
    }
    // 激光点阵、只在开头写一次 M3 的文件：上面的抬笔（M5）把激光关了，不重新打开的话后面全是空走
    pen_up.lines().for_each(|l| cur.absorb(l));
    let light = then.spindle.filter(|&m| kind == MachineType::Grbl && m != 5 && (cur.spindle, &cur.power) != (then.spindle, &then.power));
    let light = light.map(|m| then.power.as_ref().map_or(format!("M{m}"), |p| format!("M{m} S{p}")));
    if let Some(l) = &light {
        out.push(l);
    }
    let head = out.len();
    out.extend(&lines[from..]);
    let mut s = out.join("\n");
    s.push('\n');
    (s, head)
}

/// 去掉注释。
fn code(l: &str) -> &str {
    l.split([';', '(']).next().unwrap_or("")
}

fn is_zero(l: &str) -> bool {
    l.starts_with("G92") || l.starts_with("G10 ")
}

/// 收到 `ok` 但可能还没写的行数：固件的运动缓冲加一点余量。
fn buffered(kind: MachineType) -> usize {
    match kind {
        MachineType::Grbl => 20,
        MachineType::Marlin | MachineType::KAt => 36,
        MachineType::Ebb => 6,
    }
}

/// 一次书写任务的进度。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub label: String,
    pub kind: MachineType,
    /// 已经确认收到的行数（按整页原稿算）。
    pub acked: usize,
    pub ctx: StreamTraceContext,
    pub tempo: Ratio,
    /// 队列里那一项的名字，续写完要从队列里扣掉一份。
    #[serde(default)]
    pub queue: Option<String>,
    pub time: i64,
    /// 机器已经不知道自己在哪：断开过、报警过，或者程序重开过。
    #[serde(skip, default = "yes")]
    pub lost: bool,
    #[serde(skip)]
    pub gcode: Arc<str>,
    /// `gcode` 有几行（心跳里反复要用，不能每次数一遍）。
    #[serde(skip)]
    pub lines: usize,
    /// EBB：开写时机器累计走了多少步。这一页的步数从这里算起。
    #[serde(skip)]
    pub origin: (i32, i32),
    /// 正在发的程序从原稿第几行开始，前面另有几行开头。
    #[serde(skip)]
    pub base: (usize, usize),
}

fn yes() -> bool {
    true
}

impl Job {
    pub fn new(label: &str, kind: MachineType, gcode: &str, ctx: StreamTraceContext, tempo: Ratio) -> Self {
        Job {
            label: label.into(),
            kind,
            acked: 0,
            ctx,
            tempo,
            queue: None,
            time: now_ms(),
            lost: false,
            gcode: gcode.into(),
            lines: gcode.lines().count(),
            origin: (0, 0),
            base: (0, 0),
        }
    }

    /// EBB：这一页里的位置换成机器的累计步数。
    pub fn steps_at(&self, at: (f64, f64)) -> (f64, f64) {
        (at.0 + self.origin.0 as f64, at.1 + self.origin.1 as f64)
    }

    /// 发送队列确认到第 `n` 行（从 1 起）。
    pub fn ack(&mut self, n: usize) {
        self.acked = (self.base.0 + n.saturating_sub(self.base.1)).max(self.acked);
        self.time = now_ms();
    }

    pub fn total(&self) -> usize {
        self.lines.max(1)
    }

    pub fn set_gcode(&mut self, g: Arc<str>) {
        self.lines = g.lines().count();
        self.gcode = g;
    }

    /// 写到一半、值得续写。
    pub fn worth(&self) -> bool {
        self.kind != MachineType::KAt && self.acked > 0 && self.acked < self.total()
    }

    /// 确认收到的那一笔，和建议接着写的那一笔（往回退了缓冲里可能还没写的，再多退一笔）。
    pub fn at(&self, all: &[Stroke]) -> (usize, usize) {
        let of = |line: usize| all.partition_point(|s| s.line < line).saturating_sub(1);
        let done = of(self.acked);
        (done, of(self.acked.saturating_sub(buffered(self.kind))).min(done).saturating_sub(1))
    }
}

/// 存盘：整页指令写一次，进度反复写。写盘放在单独的线程，不耽误发送。
pub struct Store {
    dir: PathBuf,
    tx: Sender<Cmd>,
    last: i64,
    /// 写盘线程这一页头一次出的错；取走以后这一页不再报。
    err: Arc<Mutex<Failed>>,
}

#[derive(Default)]
struct Failed {
    msg: Option<String>,
    told: bool,
}

enum Cmd {
    Begin(Arc<str>, String),
    Step(String),
    Clear,
    #[cfg(test)]
    Sync(Sender<()>),
}

fn put(p: &Path, s: &str) -> std::io::Result<()> {
    let tmp = p.with_extension("tmp");
    crate::craft::write_synced(&tmp, s.as_bytes())?;
    std::fs::rename(&tmp, p)
}

impl Store {
    pub fn new(dir: PathBuf) -> Self {
        let (tx, rx) = channel();
        let d = dir.clone();
        let err: Arc<Mutex<Failed>> = Arc::default();
        let e2 = err.clone();
        std::thread::spawn(move || {
            let note = |r: std::io::Result<()>| {
                if let (Err(e), Ok(mut f)) = (r, e2.lock()) {
                    if !f.told {
                        f.msg = Some(e.to_string());
                        f.told = true;
                    }
                }
            };
            for c in rx {
                match c {
                    Cmd::Begin(g, j) => {
                        let _ = std::fs::create_dir_all(&d);
                        // 先删旧进度，中途断电也不会拿新指令配旧进度
                        let _ = std::fs::remove_file(d.join("job.json"));
                        if let Ok(mut f) = e2.lock() {
                            *f = Failed::default();
                        }
                        note(put(&d.join("job.gcode"), &g).and_then(|()| put(&d.join("job.json"), &j)));
                    }
                    Cmd::Step(j) => note(put(&d.join("job.json"), &j)),
                    Cmd::Clear => {
                        let _ = std::fs::remove_file(d.join("job.json"));
                        let _ = std::fs::remove_file(d.join("job.gcode"));
                        let _ = std::fs::remove_dir(&d);
                    }
                    #[cfg(test)]
                    Cmd::Sync(t) => {
                        let _ = t.send(());
                    }
                }
            }
        });
        Store { dir, tx, last: 0, err }
    }

    /// 这一页的断点没存进去：头一次问时给出原因，之后不再给。
    pub fn failed(&self) -> Option<String> {
        self.err.lock().ok()?.msg.take()
    }

    pub fn load(&self) -> Option<Job> {
        let mut j: Job = serde_json::from_str(&std::fs::read_to_string(self.dir.join("job.json")).ok()?).ok()?;
        j.set_gcode(std::fs::read_to_string(self.dir.join("job.gcode")).ok()?.into());
        j.worth().then_some(j)
    }

    pub fn begin(&mut self, j: &Job) {
        self.last = now_ms();
        let _ = self.tx.send(Cmd::Begin(j.gcode.clone(), serde_json::to_string(j).unwrap_or_default()));
    }

    /// 约每秒一次；`now` 为真时马上写。
    pub fn step(&mut self, j: &Job, now: bool) {
        let t = now_ms();
        if now || t - self.last >= 1000 {
            self.last = t;
            let _ = self.tx.send(Cmd::Step(serde_json::to_string(j).unwrap_or_default()));
        }
    }

    pub fn clear(&self) {
        let _ = self.tx.send(Cmd::Clear);
    }

    /// 等前面的都写完（测试用）。
    #[cfg(test)]
    pub fn sync(&self) {
        let (t, r) = channel();
        let _ = self.tx.send(Cmd::Sync(t));
        let _ = r.recv();
    }
}

/// 遥测里带的一句话。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResumeBrief {
    pub label: String,
    pub pct: i32,
}

/// 开始写新的一页会换掉哪个断点；没有要换掉的是 `None`。
pub fn resume_left(state: &SharedState) -> Result<Option<ResumeBrief>, String> {
    Ok(state.serial.lock().map_err(|_| "串口锁异常")?.resume_left())
}

/// 续写窗口要的全部内容。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResumeView {
    pub label: String,
    pub time: String,
    pub page_mm: (f32, f32),
    /// 每一笔的线，纸面毫米。
    pub strokes: Vec<Vec<[f32; 2]>>,
    /// 机器确认收到的最后一笔。
    pub done: usize,
    /// 建议从哪一笔接着写。
    pub suggest: usize,
    pub lost: bool,
}

pub fn resume_view(state: &SharedState) -> Result<ResumeView, String> {
    let profile = state.inner.lock().map_err(|_| "状态锁异常")?.profile.clone();
    let job = state.serial.lock().map_err(|_| "串口锁异常")?.job.clone().filter(Job::worth).ok_or("现在没有写到一半的内容。书写中途停止、断线或关掉程序后，可以从这里接着写")?;
    let all = strokes(&job.gcode, job.kind)?;
    let mut lines: Vec<Vec<[f32; 2]>> = vec![Vec::new(); all.len()];
    let same = profile.machine.kind.unwrap_or(MachineType::Grbl) == job.kind;
    if !same {
        return Err("写到一半的内容是给另一种机型的，请先切换回原来的机器".into());
    }
    for s in build_stream_trace_segs_with_ctx(&job.gcode, &profile, &job.ctx).iter().filter(|s| !s.is_travel) {
        let l = &mut lines[all.partition_point(|x| x.line < s.line_no as usize).saturating_sub(1)];
        if l.last() != Some(&[s.x0, s.y0]) {
            l.push([s.x0, s.y0]);
        }
        l.push([s.x1, s.y1]);
    }
    let (done, suggest) = job.at(&all);
    let at = std::time::UNIX_EPOCH + std::time::Duration::from_millis(job.time.max(0) as u64);
    Ok(ResumeView {
        label: job.label,
        time: crate::autosave::format_local(at, crate::autosave::Stamp::Prompt),
        page_mm: (job.ctx.page_w_mm, job.ctx.page_h_mm),
        strokes: lines,
        done,
        suggest,
        lost: job.lost,
    })
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "cmd", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ResumeCmd {
    /// 抬笔移到第 `stroke` 笔的起点上方；`zero` 表示笔现在就在原点，先设零点。
    Goto { stroke: usize, zero: bool },
    /// 从第 `stroke` 笔开始落笔接着写。
    Run { stroke: usize },
    /// 不写了，抬笔回原点。
    Back,
    /// 丢掉断点记录。
    Drop,
}

pub fn resume_action(state: &SharedState, cmd: ResumeCmd) -> Result<TelemetrySnapshot, String> {
    if !matches!(cmd, ResumeCmd::Drop) {
        crate::serial_mgr::wait_jog(&state.serial)?;
    }
    let mut m = state.serial.lock().map_err(|_| "串口锁异常")?;
    match cmd {
        ResumeCmd::Goto { stroke, zero } => m.resume_goto(stroke, zero)?,
        ResumeCmd::Run { stroke } => m.resume_run(stroke)?,
        ResumeCmd::Back => m.resume_back()?,
        ResumeCmd::Drop => m.resume_drop(),
    }
    Ok(m.snapshot())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{kit, Kit, RecPort};
    use std::collections::BTreeMap;

    type Seg = [i64; 4];

    /// 按行跑一遍，返回落笔画出的线段（坐标放大取整）和它们的次数。
    fn ink(lines: &[String], kind: MachineType) -> BTreeMap<Seg, u32> {
        let mut out = BTreeMap::new();
        let (mut p, mut down) = ((0f64, 0f64), false);
        let mut add = |a: (f64, f64), b: (f64, f64)| {
            let k = |v: f64| (v * 1000.0).round() as i64;
            *out.entry([k(a.0), k(a.1), k(b.0), k(b.1)]).or_default() += 1;
        };
        for l in lines {
            let f: Vec<&str> = l.split(',').collect();
            match f.as_slice() {
                ["SP", s, ..] => down = *s == "0",
                ["XM", _, a, b] => {
                    let n = (p.0 + a.parse::<f64>().unwrap(), p.1 + b.parse::<f64>().unwrap());
                    if down {
                        add(p, n);
                    }
                    p = n;
                }
                _ if kind == MachineType::Ebb => {}
                _ => {
                    if let Some(n) = travel(l, p) {
                        p = n;
                    } else if l.starts_with("G1 ") && l.contains(['X', 'Y']) {
                        // 不带坐标的 G1（只设速度）不动、不画
                        let mut n = p;
                        for (c, v) in words(l) {
                            match c {
                                'X' => n.0 = v,
                                'Y' => n.1 = v,
                                _ => {}
                            }
                        }
                        add(p, n);
                        p = n;
                    }
                }
            }
        }
        out
    }

    fn run(k: &Kit, rounds: usize) {
        for _ in 0..rounds {
            let mut m = k.state.serial.lock().unwrap();
            m.tick();
            // 停下以后收尾的抬笔、回原点也要等它发完
            if !m.snapshot_is_streaming() && !m.machine.streamer.is_busy() {
                break;
            }
        }
    }

    /// 随机断 50 次：断电重连、设零、续写，合起来和一次写完相比一笔不漏，重复的不多。
    #[test]
    fn random_cuts_lose_nothing() {
        for kind in [MachineType::Grbl, MachineType::Marlin, MachineType::Ebb] {
            let k = kit(&format!("resume_{kind:?}"), kind);
            k.text(None, &"一二三四五六七八九十".repeat(6), 20.0, 20.0);
            k.line(vec![[0.0, 0.0], [30.0, 0.0], [30.0, 20.0], [0.0, 20.0]], 60.0, 150.0);
            k.state.serial.lock().unwrap().bind_resume(k.dir.join("断点续写"));
            let gcode = k.gcode(0).unwrap();
            let full = ink(&gcode.lines().map(str::to_string).collect::<Vec<_>>(), kind);
            let total = gcode.lines().count();
            let mut seed = 7usize;
            let mut rnd = |n: usize| {
                seed = seed.wrapping_mul(1103515245).wrapping_add(12345) & 0x7fff_ffff;
                (seed >> 8) % n
            };
            for round in 0..50 {
                let cut = 12 + rnd(total - 40);
                let port = RecPort::new(kind);
                port.plug(&k.state);
                port.0.lock().unwrap().left = Some(cut);
                crate::stream_start(&k.state, 0).unwrap();
                run(&k, 60);
                // 收到了但断电前没来得及写的
                let lag = rnd(if kind == MachineType::Ebb { 2 } else { 17 });
                let mut done = port.0.lock().unwrap().lines.clone();
                done.truncate(done.len() - lag);

                // 拔线；一半的轮次连程序也重开
                k.state.serial.lock().unwrap().disconnect();
                if round % 2 == 0 {
                    let mut m = k.state.serial.lock().unwrap();
                    m.store.as_ref().unwrap().sync();
                    m.bind_resume(k.dir.join("断点续写"));
                }
                let v = resume_view(&k.state).unwrap();
                assert!(v.lost, "断开以后必须重新对原点");
                let port = RecPort::new(kind);
                port.plug(&k.state);
                let act = |c| resume_action(&k.state, c);
                assert!(act(ResumeCmd::Run { stroke: v.suggest }).is_err(), "没对原点不能落笔");
                assert!(act(ResumeCmd::Goto { stroke: v.suggest, zero: false }).is_err());
                act(ResumeCmd::Goto { stroke: v.suggest, zero: true }).unwrap();
                run(&k, 3);
                act(ResumeCmd::Run { stroke: v.suggest }).unwrap();
                run(&k, 5000);
                assert!(k.state.serial.lock().unwrap().job.is_none(), "写完要清掉断点");
                let more = port.0.lock().unwrap().lines.clone();
                assert!(ink(&more, kind).keys().all(|s| full.contains_key(s)), "{kind:?} 续写多画了线");
                let mut all = ink(&done, kind);
                for (s, n) in ink(&more, kind) {
                    *all.entry(s).or_default() += n;
                }
                let miss = full.keys().filter(|s| !all.contains_key(*s)).count();
                assert_eq!(miss, 0, "{kind:?} 第 {round} 次断在 {cut} 行，漏了 {miss} 段");
                let again = v.done - v.suggest;
                assert!(again <= 9, "{kind:?} 最多重写 {again} 笔");
            }
        }
    }

    /// 按「终止」停下来的，机器知道自己在哪，不用重新对原点；续写到一半再停，还能接着写。
    #[test]
    fn stop_then_resume_twice() {
        let k = kit("resume_stop", MachineType::Grbl);
        k.text(None, &"一二三四五六七八九十".repeat(6), 20.0, 20.0);
        let port = RecPort::new(MachineType::Grbl);
        port.plug(&k.state);
        let full = ink(&k.gcode(0).unwrap().lines().map(str::to_string).collect::<Vec<_>>(), MachineType::Grbl);
        let left = || resume_left(&k.state).unwrap().map(|r| r.label);
        assert_eq!(left(), None);
        crate::stream_start(&k.state, 0).unwrap();
        run(&k, 12);
        assert_eq!(left(), None, "正在写的不算没写完");
        crate::stream_stop(&k.state).unwrap();
        run(&k, 5);
        assert_eq!(left().as_deref(), Some("第 1 页"), "再写新的要先问");
        let a = resume_view(&k.state).unwrap();
        assert!(!a.lost && a.suggest > 0);
        resume_action(&k.state, ResumeCmd::Goto { stroke: a.suggest, zero: false }).unwrap();
        resume_action(&k.state, ResumeCmd::Run { stroke: a.suggest }).unwrap();
        run(&k, 12);
        crate::stream_stop(&k.state).unwrap();
        run(&k, 5);
        let b = resume_view(&k.state).unwrap();
        assert!(b.suggest > a.suggest && b.strokes.len() == a.strokes.len(), "第二次从更后面接着写");
        resume_action(&k.state, ResumeCmd::Goto { stroke: b.suggest, zero: false }).unwrap();
        resume_action(&k.state, ResumeCmd::Run { stroke: b.suggest }).unwrap();
        run(&k, 5000);
        let got = ink(&port.0.lock().unwrap().lines, MachineType::Grbl);
        assert!(full.keys().all(|s| got.contains_key(s)) && got.keys().all(|s| full.contains_key(s)));
        assert!(resume_view(&k.state).is_err());
    }

    #[test]
    fn external_files_split_or_refuse() {
        let g = "G21\nG90\nM5\nG0 X10 Y10\nM3 S30\nG1 X20 Y10 F800\nX20 Y20\nM5\nG0 X5 Y5\nM3 S30\nG4 P0.1\nM5\nG0 X0 Y0\n";
        let s = strokes(g, MachineType::Grbl).unwrap();
        assert_eq!(s, [Stroke { line: 3, at: (10.0, 10.0) }, Stroke { line: 8, at: (5.0, 5.0) }]);
        let (p, head) = program(g, MachineType::Grbl, &s, 1, "M5");
        // 跳过的那段里设的速度要补上（G1 F800），开头多一行
        assert_eq!((p.lines().next(), head), (Some("G21"), 5));
        assert!(p.contains("M5\nG1 F800\nG0 X5 Y5\nM3 S30"), "{p}");
        assert!(strokes("G91\nG0 X1\nG1 X2", MachineType::Grbl).is_err());
    }

    /// 外部文件里的 G20（英寸）、行内的 G91、G91.1。
    #[test]
    fn external_units_and_modes() {
        let g = "G20 G90 G91.1\nM5\nG0 X1 Y2\nM3 S30\nG1 X2 Y2 F40\nM5\nG21\nG0 X5 Y5\nM3 S30\nG1 X9\nM5\n";
        let s = strokes(g, MachineType::Grbl).unwrap();
        assert_eq!(s.iter().map(|s| s.at).collect::<Vec<_>>(), [(25.4, 50.8), (5.0, 5.0)]);
        assert!(strokes("G21 G91\nG0 X1\nG1 X2", MachineType::Grbl).is_err());
    }

    /// 接着写时，前面那段里开过的激光、换过的单位都要接上。
    #[test]
    fn program_restores_laser_and_units() {
        let g = "G21\nG90\nM3 S0\nG0 X1 Y1\nS500\nG1 X2 Y1 F800\nS0\nG0 X5 Y5\nS500\nG1 X9 Y5\nS0\n";
        let mut m = Modal::default();
        let all = [
            Stroke { line: 3, ..strokes("G90\nG0 X1 Y1\nM3 S1\nG1 X2 Y1 F800\nM5\n", MachineType::Grbl).unwrap()[0] },
            Stroke { line: 7, ..strokes("G90\nG0 X5 Y5\nM3 S1\nG1 X9 Y5 F800\nM5\n", MachineType::Grbl).unwrap()[0] },
        ];
        let (p, _) = program(g, MachineType::Grbl, &all, 1, "M5");
        for l in p.lines().take_while(|l| !l.contains("X9")) {
            m.absorb(l);
        }
        assert_eq!((m.spindle, m.power.as_deref()), (Some(3), Some("500")), "{p}");
        // 英寸：抬笔前换成毫米，抬完换回去
        let g = "G20\nG90\nM5\nG0 X1 Y1\nM3 S30\nG1 X2 Y1 F40\nM5\nG0 X3 Y3\nM3 S30\nG1 X4 Y3\nM5\n";
        let all = strokes(g, MachineType::Grbl).unwrap();
        let (p, _) = program(g, MachineType::Grbl, &all, 1, "G1G90 Z0.0F10000");
        assert!(p.contains("G21\nG1G90 Z0.0F10000\nG20\n"), "{p}");
    }

    /// EBB 写之前手动挪过笔：停下以后续写要从这一页自己的起点算，不能差那一截。
    #[test]
    fn ebb_resume_counts_from_where_the_page_began() {
        let k = kit("ebb_origin", MachineType::Ebb);
        let ctx = crate::current_stream_trace_ctx(&k.state.inner.lock().unwrap());
        let mut j = Job::new("x", MachineType::Ebb, "SP,0\n", ctx, k.state.serial.lock().unwrap().tempo);
        j.origin = (100, -40);
        assert_eq!(j.steps_at((7.0, 3.0)), (107.0, -37.0));
        assert_eq!(j.lines, 1);
        j.set_gcode("a\nb\nc".into());
        assert_eq!(j.lines, 3);
    }
}
