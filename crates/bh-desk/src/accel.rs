//! 快慢档要动加速度时（「狂速」），写之前改 Grbl 的 `$120`～`$122`，写完改回原值。
//!
//! 这几个参数存在机器自己的存储里，断电也留着。所以改之前先把原值记进硬盘；没来得及改回就断了线、断了电，
//! 下次连上读到的还是改过的值，就自动改回去。
//!
//! 写参数要等机器停稳：先发一行 `G4 P0`，它的应答要等前面的动作全走完才来。写完再读一遍 `$$` 核对。

use super::*;

type Vals = Vec<(i32, f32)>;

/// 认机器用的参数：每毫米步数和行程。加速度碰巧一样的另一台机器不能乱改。
const WHO: [i32; 6] = [100, 101, 102, 130, 131, 132];
const TRIES: u32 = 5;
/// 复位以后等多久再发参数。
const QUIET_MS: i64 = 1500;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Saved {
    who: Vals,
    orig: Vals,
    up: Vals,
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
enum Step {
    #[default]
    Rest,
    Write,
    Read,
}

#[derive(Debug, Default)]
pub(super) struct Accel {
    path: Option<PathBuf>,
    saved: Vec<Saved>,
    /// 连着的这台机器现在是改过的。
    on: Option<Saved>,
    /// 是上次没来得及改回的。
    late: bool,
    step: Step,
    /// 开始这一页之前已经试着改成这组值。
    asked: Option<Vals>,
    since: i64,
    tries: u32,
    pub(super) next: i64,
    /// 在这之前什么都不发：复位以后解锁、抬笔那几行的 ok 没人记账，会算到这里发的参数头上。
    pub(super) quiet: i64,
    /// 报警锁着，等解锁或复位。
    pub(super) locked: bool,
}

fn same(a: &[(i32, f32)], b: &[(i32, f32)]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.0 == y.0 && (x.1 - y.1).abs() < 0.01)
}

fn text(v: &[(i32, f32)]) -> String {
    v.iter().map(|(n, x)| format!("${n}={}", bh_serial::javafmt::g_float(*x))).collect::<Vec<_>>().join("、")
}

impl SerialManager {
    pub fn bind_accel(&mut self, path: PathBuf) {
        self.accel.saved = std::fs::read_to_string(&path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        self.accel.path = Some(path);
    }

    fn accel_save(&self) -> Result<(), String> {
        let Some(p) = &self.accel.path else { return Err("没有配置目录".into()) };
        if self.accel.saved.is_empty() {
            return match std::fs::remove_file(p) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.to_string()),
                _ => Ok(()),
            };
        }
        let s = serde_json::to_vec(&self.accel.saved).map_err(|e| e.to_string())?;
        crate::write_file_atomic(p, s).map_err(|e| e.to_string())
    }

    /// 机器报上来的这几个参数；没读全就没有。
    fn kv(&self, ids: &[i32]) -> Option<Vals> {
        let FirmwareSettings::Grbl(g) = &self.machine.controller.firmware else { return None };
        ids.iter().map(|n| Some((*n, *g.kv.get(n)?))).collect()
    }

    fn accel_now(&self) -> Option<Vals> {
        // 靠 Z 轴抬落笔的，抬落笔也要跟着快
        let z = matches!(&self.machine.controller.firmware, FirmwareSettings::Grbl(g) if g.pen_type == GrblPenType::Stepper);
        let ids: &[i32] = if z { &[120, 121, 122] } else { &[120, 121] };
        match &self.accel.on {
            Some(s) => self.kv(&s.orig.iter().map(|x| x.0).collect::<Vec<_>>()),
            None => self.kv(ids),
        }
    }

    fn accel_orig(&self) -> Option<Vals> {
        match &self.accel.on {
            Some(s) => Some(s.orig.clone()),
            None => self.accel_now().filter(|v| v.iter().all(|x| x.1 > 0.0)),
        }
    }

    /// 写这一页要的加速度。
    fn accel_goal(&self) -> Option<Vals> {
        let k = self.tempo.acc / 100.0;
        let v = self.accel_orig()?;
        Some(if k == 1.0 { v } else { v.into_iter().map(|(n, x)| (n, (x * k).round().max(1.0))).collect() })
    }

    /// 开始写之前要不要先动加速度。
    pub(super) fn accel_first(&self) -> bool {
        self.kind() == MachineType::Grbl
            && (self.accel.on.is_some()
                || self.tempo.acc != 100.0 && self.accel.path.is_some() && (self.machine.controller.is_reading_settings() || self.accel_orig().is_some()))
    }

    /// 正在自己改加速度（不是用户在写固件参数）。
    pub(super) fn accel_busy(&self) -> bool {
        self.accel.step == Step::Write
    }

    /// 还没改回原值，而且还在想办法改。
    pub(super) fn accel_raised(&self) -> bool {
        self.accel.on.is_some() && self.accel.tries < TRIES
    }

    /// 正在改回原值，值得等一等再断开：试满次数的、报警锁着什么都不收的，等也没用。
    pub(crate) fn accel_returning(&self) -> bool {
        let a = &self.accel;
        a.on.is_some() && !a.locked && (a.tries < TRIES || a.step != Step::Rest) && self.machine.port.is_open() && self.machine.controller.is_connected()
    }

    /// 机器里的加速度现在是调过的值。
    pub(crate) fn accel_on(&self) -> bool {
        self.accel.on.is_some()
    }

    /// 刚复位过，等那几行没人记账的 ok 都到齐。
    pub(super) fn accel_hold(&mut self) {
        self.accel.quiet = now_ms() + QUIET_MS;
    }

    /// 给别处看的参数值：临时改过的显示原值。
    pub(super) fn true_kv(&self, id: i32, v: f32) -> f32 {
        self.accel.on.iter().flat_map(|s| &s.orig).find(|x| x.0 == id).map_or(v, |x| x.1)
    }

    /// 机器自己的最高速度（毫米/分）和加速度（毫米/秒²），X、Y、Z。
    pub(super) fn motion(&self) -> Option<tempo::Motion> {
        let three = |a: i32| self.kv(&[a, a + 1, a + 2]).map(|v| [0, 1, 2].map(|i| self.true_kv(v[i].0, v[i].1)));
        Some(tempo::Motion { v: three(110)?, a: three(120)? }).filter(|m| m.v.iter().chain(&m.a).all(|x| *x > 0.0))
    }

    /// 准备写一页：下一轮 `accel_tick` 开始改。
    pub(super) fn accel_prepare(&mut self, now: i64) {
        let a = &mut self.accel;
        (a.asked, a.since, a.tries, a.next) = (None, now, 0, 0);
    }

    /// 机器重启、刚连上：之前发的不算数了，重新来。
    pub(super) fn accel_restart(&mut self) {
        if self.accel.step == Step::Write {
            self.machine.drop_aux();
        }
        let a = &mut self.accel;
        (a.step, a.asked, a.tries, a.next, a.locked, a.since) = (Step::Rest, None, 0, 0, false, now_ms());
    }

    pub(super) fn accel_offline(&mut self) {
        self.accel_restart();
        (self.accel.late, self.accel.quiet) = (false, 0);
        if self.accel.on.take().is_some() {
            self.warn("断开时机器的加速度还停在调过的值，没来得及改回。下次用这个程序连上会自动改回去。".into());
        }
    }

    /// 读完 `$$`：是不是上次没改回来的那台。
    pub(super) fn accel_seen(&mut self) {
        if self.accel.on.is_some() {
            return;
        }
        let Some(who) = self.kv(&WHO) else { return };
        let Some(i) = self.accel.saved.iter().position(|s| same(&s.who, &who)) else { return };
        let s = self.accel.saved[i].clone();
        let Some(now) = self.kv(&s.orig.iter().map(|x| x.0).collect::<Vec<_>>()) else { return };
        if same(&now, &s.orig) {
            self.accel.saved.remove(i);
            let _ = self.accel_save();
        } else if now.iter().zip(&s.orig).zip(&s.up).all(|((n, a), b)| (n.1 - a.1).abs() < 0.01 || (n.1 - b.1).abs() < 0.01) {
            (self.accel.on, self.accel.late, self.accel.tries, self.accel.next) = (Some(s), true, 0, 0);
        }
    }

    fn accel_done(&mut self) {
        let Some(s) = self.accel.on.take() else { return };
        self.accel.saved.retain(|x| x.who != s.who);
        let _ = self.accel_save();
        if std::mem::take(&mut self.accel.late) {
            self.warn(format!("上次写到一半断开，机器的加速度没来得及改回，刚才已经自动改回原值（{}）。", text(&s.orig)));
        } else {
            self.push_log(format!("[快慢] 加速度已改回 {}", text(&s.orig)));
        }
    }

    fn accel_write(&mut self, goal: &Vals, now: i64) -> Result<(), String> {
        let orig = self.accel_orig().ok_or("没读到机器的加速度")?;
        if !same(goal, &orig) {
            let s = Saved { who: self.kv(&WHO).ok_or("机器的参数没读全")?, orig, up: goal.clone() };
            self.accel.saved.retain(|x| !same(&x.who, &s.who));
            self.accel.saved.push(s.clone());
            // 原值没记进硬盘就不改：中途断电以后找不回来
            if let Err(e) = self.accel_save() {
                if self.accel.on.is_none() {
                    self.accel.saved.pop();
                }
                return Err(format!("原来的加速度存不进硬盘：{e}"));
            }
            self.accel.on = Some(s);
        }
        self.machine.write_grbl_params_settled(goal, now)?;
        (self.accel.step, self.accel.since) = (Step::Write, now);
        Ok(())
    }

    /// 改加速度的一小步，每轮 `tick` 走一次。
    pub(super) fn accel_tick(&mut self, now: i64) {
        if self.kind() != MachineType::Grbl || !self.machine.controller.is_connected() {
            return;
        }
        let starting = self.pending_kat_gcode.is_some();
        if !starting && self.accel.on.is_none() && self.accel.step == Step::Rest {
            return;
        }
        if now < self.accel.quiet {
            return;
        }
        let waited = now - self.accel.since;
        match self.accel.step {
            Step::Rest if self.machine.controller.is_reading_settings() || self.machine.params_writing() => {
                if starting && waited > 5000 {
                    self.accel_silent();
                }
            }
            Step::Rest if starting => {
                let goal = self.accel_goal();
                let have = self.accel_now();
                let ok = matches!((&goal, &have), (Some(g), Some(h)) if same(g, h));
                if ok && self.tempo.acc == 100.0 {
                    self.accel_done();
                }
                let Some(goal) = goal.filter(|_| !ok) else { return self.accel_go(now) };
                if self.accel.asked.as_ref() == Some(&goal) {
                    self.push_log("[快慢] 机器没收下新的加速度，这一页按原来的加速度写".into());
                    return self.accel_go(now);
                }
                if let Err(e) = self.accel_write(&goal, now) {
                    self.push_log(format!("[快慢] 这一页没有改加速度（{e}）"));
                    return self.accel_go(now);
                }
                self.push_log(format!("[快慢] 加速度改成 {}，写完改回", text(&goal)));
                self.accel.asked = Some(goal);
            }
            Step::Rest => {
                let Some(orig) = self.accel_orig() else { return };
                if self.accel_now().is_some_and(|v| same(&v, &orig)) {
                    self.accel_done();
                } else if self.accel.tries < TRIES && now >= self.accel.next && !self.accel.locked && !self.reset_recover && !self.machine.streamer.is_busy() {
                    self.accel.tries += 1;
                    self.accel.next = now + 5000;
                    let _ = self.accel_write(&orig, now);
                } else if self.accel.tries == TRIES && now >= self.accel.next {
                    self.accel.tries += 1;
                    self.warn_stop(format!("机器的加速度没能改回原值。请打开「固件参数」，里面显示的已经是原值（{}），什么都不用改，直接点一次「应用」就会写回机器。", text(&orig)));
                }
            }
            Step::Write if !self.machine.params_writing() => {
                if self.machine.read_firmware_params() {
                    (self.accel.step, self.accel.since) = (Step::Read, now);
                } else {
                    self.accel.step = Step::Rest;
                }
            }
            // 要等机器把手上的动作走完，给得宽一点
            Step::Write if waited > 30_000 => {
                self.machine.drop_aux();
                self.accel.step = Step::Rest;
                if starting {
                    self.accel_silent();
                }
            }
            Step::Read if !self.machine.controller.is_reading_settings() => {
                (self.accel.step, self.accel.since) = (Step::Rest, now);
            }
            Step::Read if waited > 5000 => {
                self.accel.step = Step::Rest;
                if starting {
                    self.accel_silent();
                }
            }
            _ => {}
        }
        self.drain_after_action();
    }

    fn accel_silent(&mut self) {
        self.abort_queue_state();
        self.persist_queue_cache();
        self.stream_started_ms = None;
        self.status_text = "写字机没有应答".into();
        self.warn_stop("写字机没有应答，这一页没有开始写。检查电源和数据线，重新连接后再试。".into());
    }

    /// 准备好了，把等着的这一页发出去。
    fn accel_go(&mut self, now: i64) {
        let Some(mut g) = self.pending_kat_gcode.take() else { return };
        if self.tempo != self.baked && !self.active_trace_ctx.is_external {
            // 等的时候又换了档
            g = self.retime(&g, self.baked);
            self.baked = self.tempo;
            self.active_stream_gcode = g.clone();
        }
        self.send_page(&g, now);
        self.drain_after_action();
    }
}
