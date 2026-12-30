//! 读 G-code（Grbl / Marlin / K_AT / EBB，别的软件导出的也认）：一行行走一遍，说出笔怎么动。
//! 打开外部文件、书写时跟随上色、断点续写都用它。

use std::borrow::Cow;
use std::f32::consts::TAU;

use bh_config::model::{GrblType, MachineType, MarlinType};
use bh_config::MachineProfileConfig;
use bh_gcode::Path;

/// 只给半径（R）的圆弧：圆心相对起点的位置。`dx`、`dy` 是终点减起点，`cw` 是 G2。
/// R 是正数走短的那段，负数走长的；算不出来返回 (0, 0)。
pub fn arc_center(dx: f32, dy: f32, r: f32, cw: bool) -> (f32, f32) {
    let d = dx.hypot(dy);
    if d <= 1e-4 || r == 0.0 {
        return (0.0, 0.0);
    }
    let h = (r * r - d * d / 4.0).max(0.0).sqrt();
    let side = if cw == (r > 0.0) { 1.0 } else { -1.0 };
    (dx / 2.0 + side * h * dy / d, dy / 2.0 - side * h * dx / d)
}

/// 一行拆成「字母 + 数」，字母一律大写。
/// `G1 X10Y20E5` 里的 `E` 是挤出机的轴，不是科学计数法。
fn words(line: &str) -> impl Iterator<Item = (char, f32)> + '_ {
    let b = line.as_bytes();
    let mut i = 0;
    std::iter::from_fn(move || {
        while i < b.len() {
            i += 1;
            if !b[i - 1].is_ascii_alphabetic() {
                continue;
            }
            let letter = b[i - 1].to_ascii_uppercase() as char;
            let skip = |mut i: usize, ok: fn(&u8) -> bool| {
                while b.get(i).is_some_and(ok) {
                    i += 1;
                }
                i
            };
            let from = skip(i, |c| *c == b' ');
            let sign = from + usize::from(matches!(b.get(from), Some(b'+' | b'-')));
            i = skip(sign, u8::is_ascii_digit);
            if b.get(i) == Some(&b'.') {
                i = skip(i + 1, u8::is_ascii_digit);
            }
            // 只有字母、只有符号的读不出数，跳过
            if let Some(v) = line[from..i].parse::<f32>().ok().filter(|v| v.is_finite()) {
                return Some((letter, v));
            }
        }
        None
    })
}

fn code(line: &str) -> Cow<'_, str> {
    if line.contains([';', '(', '%']) {
        Cow::Owned(bh_serial::gcode_line::strip_comments(line))
    } else {
        Cow::Borrowed(line)
    }
}

/// 笔的一步。
pub enum Step {
    /// 换了抬落笔、设了零点：接下来的线另起一笔。
    Break,
    /// 激光原地停着打一个点。
    Dot([f32; 2]),
    /// `fresh`：这一行同时换了抬落笔，不和前一段连成一笔。
    Go { from: [f32; 2], to: [f32; 2], draw: bool, arc: Option<Arc>, fresh: bool },
}

pub struct Arc {
    c: [f32; 2],
    r: f32,
    a0: f32,
    sweep: f32,
}

impl Arc {
    fn new(from: [f32; 2], to: [f32; 2], ij: (f32, f32), cw: bool) -> Arc {
        let c = [from[0] + ij.0, from[1] + ij.1];
        let a0 = (from[1] - c[1]).atan2(from[0] - c[0]);
        let mut sweep = (to[1] - c[1]).atan2(to[0] - c[0]) - a0;
        if (to[0] - from[0]).hypot(to[1] - from[1]) <= 1e-4 {
            // 回到起点：整圆
            sweep = if cw { -TAU } else { TAU };
        } else if cw && sweep >= -1e-5 {
            sweep -= TAU;
        } else if !cw && sweep <= 1e-5 {
            sweep += TAU;
        }
        Arc { c, r: (from[0] - c[0]).hypot(from[1] - c[1]), a0, sweep }
    }

    /// 中间的点（不含两头）：每段约 `step` 毫米，最多 `most` 段。
    pub fn inner(&self, step: f32, most: usize) -> impl Iterator<Item = [f32; 2]> + '_ {
        let n = if self.r > 1e-4 { ((self.sweep.abs() * self.r / step).ceil() as usize).clamp(6, most) } else { 1 };
        (1..n).map(move |s| {
            let a = self.a0 + self.sweep * (s as f32 / n as f32);
            [self.c[0] + self.r * a.cos(), self.c[1] + self.r * a.sin()]
        })
    }
}

/// 走到哪一行为止机器是什么样。
pub struct Reader {
    ebb_steps: f32,
    /// 设置里舵机抬笔的角度（Marlin / K_AT 的 M280）。
    servo_up: Option<f32>,
    z_up: Option<f32>,
    s_up: Option<f32>,
    /// 没有 M5 的文件：`M3 S50` 后面紧跟空走，说明 S50 是抬笔（反相舵机）。
    guess_servo: bool,
    at: [f32; 2],
    z: f32,
    e: f32,
    relative: bool,
    /// G20 的文件长度是英寸。
    unit: f32,
    /// 0=G0 1=G1 2=G2（顺时针） 3=G3。
    mode: i32,
    down: bool,
    saw_pen: bool,
    saw_xy: bool,
    pending_s: Option<f32>,
    armed: bool,
}

impl Reader {
    /// `raw` 是整份文件：先看一遍有没有 M5。
    pub fn new(raw: &str, profile: Option<&MachineProfileConfig>) -> Reader {
        let kind = profile.map(|p| p.machine.kind.unwrap_or(MachineType::Grbl));
        let grbl = profile.filter(|_| kind == Some(MachineType::Grbl)).map(|p| &p.grbl);
        let marlin = profile.and_then(|p| match kind {
            Some(MachineType::Marlin) => Some((p.marlin.kind, p.marlin.pen_up_mm, p.marlin.pen_down_mm, p.marlin.pen_up_pos)),
            Some(MachineType::KAt) => Some((p.kat.kind, p.kat.pen_up_mm, p.kat.pen_down_mm, p.kat.pen_up_pos)),
            _ => None,
        });
        let z_grbl = grbl.filter(|g| g.kind == Some(GrblType::Stepper)).map(|g| (g.z_off, g.z_on));
        let z_marlin = marlin.filter(|m| m.0 == Some(MarlinType::Stepper)).map(|m| (m.1, m.2));
        // 凡是有 M5（关激光、抬笔）的都是标准写法，不去猜反相舵机
        let has_m5 = raw.lines().any(|l| l.contains(['M', 'm']) && words(&code(l)).any(|(c, v)| c == 'M' && v.round() as i32 == 5));
        Reader {
            ebb_steps: profile.map_or(80.0, |p| p.ebb.mm_to_steps.max(1) as f32),
            servo_up: marlin.map(|m| m.3 as f32),
            z_up: z_grbl.or(z_marlin).filter(|(up, down)| (down - up).abs() > 1e-4).map(|z| z.0),
            s_up: grbl.filter(|g| g.kind == Some(GrblType::ServoBachin) && g.pen_up_pos != g.pen_down_pos).map(|g| g.pen_up_pos as f32),
            guess_servo: !has_m5 && !grbl.is_some_and(|g| matches!(g.kind, Some(GrblType::Laser | GrblType::Servo))),
            at: [0.0; 2],
            z: 0.0,
            e: 0.0,
            relative: false,
            unit: 1.0,
            mode: 0,
            down: false,
            saw_pen: false,
            saw_xy: false,
            pending_s: None,
            armed: false,
        }
    }

    fn pen(&mut self, down: bool) {
        self.saw_pen = true;
        self.down = down;
    }

    fn s_is_down(&self, s: f32) -> bool {
        self.s_up.map_or(s > 0.0, |up| (s - up).abs() > 0.5)
    }

    fn go(&mut self, to: [f32; 2], draw: bool, arc: Option<Arc>, fresh: bool) -> Step {
        self.saw_xy = true;
        Step::Go { from: std::mem::replace(&mut self.at, to), to, draw, arc, fresh }
    }

    /// EBB（EiBotBoard）的指令：`SP,0` 落笔、`SP,1` 抬笔、`SM,时长,步1,步2` / `XM,时长,dx,dy` 走步。
    fn ebb(&mut self, line: &str) -> Option<Option<Step>> {
        let (cmd, rest) = line.split_at_checked(3)?;
        if cmd.eq_ignore_ascii_case("SP,") {
            self.pen(rest.split(',').next().is_some_and(|s| s.trim().parse() == Ok(0)));
            return Some(Some(Step::Break));
        }
        let xm = cmd.eq_ignore_ascii_case("XM,");
        if !xm && !cmd.eq_ignore_ascii_case("SM,") {
            return None;
        }
        let v: Vec<f32> = rest.split(',').filter_map(|s| s.trim().parse().ok()).collect();
        let [_, a, b, ..] = v[..] else { return Some(None) };
        let [dx, dy] = if xm { [a, b] } else { [(a + b) * 0.5, (a - b) * 0.5] };
        Some(Some(self.go([self.at[0] + dx / self.ebb_steps, self.at[1] + dy / self.ebb_steps], self.down, None, false)))
    }

    /// 读一行。
    pub fn line(&mut self, raw: &str) -> Option<Step> {
        let stripped = code(raw);
        let line = stripped.trim();
        if let Some(step) = self.ebb(line) {
            return step;
        }
        let [mut x, mut y, mut z, mut e, mut r, mut s] = [None::<f32>; 6];
        let (mut i, mut j) = (0.0, 0.0);
        let mut m_codes = Vec::new();
        let (mut dwell, mut zero, mut other) = (false, false, false);
        for (letter, v) in words(line) {
            match letter {
                // G91.1（圆弧按增量）、G38.2 这类带小数的不是 G91、G38
                'G' if v.fract() != 0.0 => {}
                'G' => match v as i32 {
                    g @ 0..=3 => self.mode = g,
                    4 => dwell = true,
                    10 | 28 | 53 => other = true,
                    20 => self.unit = 25.4,
                    21 => self.unit = 1.0,
                    90 => self.relative = false,
                    91 => self.relative = true,
                    92 => zero = true,
                    _ => {}
                },
                'M' => m_codes.push(v.round() as i32),
                'X' => x = Some(v),
                'Y' => y = Some(v),
                'Z' => z = Some(v),
                'E' => e = Some(v),
                'I' => i = v,
                'J' => j = v,
                'R' => r = Some(v),
                'S' => s = Some(v),
                _ => {}
            }
        }
        for v in [&mut x, &mut y, &mut z, &mut e, &mut r].into_iter().flatten().chain([&mut i, &mut j]) {
            *v *= self.unit;
        }
        if zero {
            self.at = [x.unwrap_or(self.at[0]), y.unwrap_or(self.at[1])];
            (self.z, self.e) = (z.unwrap_or(self.z), e.unwrap_or(self.e));
            return Some(Step::Break);
        }
        if other {
            return Some(Step::Break);
        }
        if dwell {
            return std::mem::take(&mut self.armed).then(|| {
                self.pending_s = None;
                Step::Dot(self.at)
            });
        }
        let still = x.is_none() && y.is_none();
        let mut dynamic = false;
        let mut fresh = z.is_some();
        for &m in &m_codes {
            fresh |= matches!(m, 3 | 4 | 5 | 106 | 107) || m == 280 && s.is_some();
            match m {
                3 | 4 => {
                    let v = s.unwrap_or(1000.0);
                    self.pen(self.s_is_down(v));
                    dynamic |= m == 4;
                    self.pending_s = s.filter(|v| self.down && self.guess_servo && m == 3 && *v > 0.0 && *v <= 255.0);
                    self.armed = self.down && !dynamic && still;
                }
                5 | 107 => {
                    self.pen(false);
                    (self.pending_s, self.armed) = (None, false);
                }
                106 => self.pen(s.unwrap_or(255.0) > 0.0),
                280 => {
                    let down = s.map_or(self.down, |v| self.servo_up.map_or(v < 35.0, |up| (v - up).abs() > 0.5));
                    self.pen(down);
                }
                _ => {}
            }
        }
        let axis = |rel: bool, was: f32, v: Option<f32>| v.map_or(was, |v| if rel { was + v } else { v });
        if still {
            // 只动 Z（或 Marlin 的挤出机轴）的行是抬落笔；没有轴、只有 S 的是激光开关
            if let Some(v) = z.or(e) {
                let is_z = z.is_some();
                let at = if is_z { &mut self.z } else { &mut self.e };
                *at = axis(self.relative, *at, Some(v));
                let v = *at;
                if self.mode == 0 || (!self.saw_xy && self.z_up.is_none() && v > 0.0) {
                    self.z_up = Some(v);
                    self.pen(false);
                } else {
                    self.pen(self.depth_is_down(v, is_z));
                }
                fresh = true;
            } else if let Some(v) = s.filter(|_| m_codes.is_empty()) {
                self.pen(self.s_is_down(v));
                (self.pending_s, self.armed) = (None, self.down);
                fresh = true;
            }
            return fresh.then_some(Step::Break);
        }
        if z.is_some() {
            self.z = axis(self.relative, self.z, z);
            self.pen(self.depth_is_down(self.z, true));
        }
        if self.mode == 0 && self.down {
            if let Some(v) = self.pending_s.take().filter(|_| self.s_up.is_none()) {
                self.s_up = Some(v);
                self.down = false;
            }
        }
        self.armed = false;
        if let Some(v) = s.filter(|_| m_codes.is_empty()) {
            self.pen(self.s_is_down(v));
        }
        let to = [axis(self.relative, self.at[0], x), axis(self.relative, self.at[1], y)];
        let draw = self.mode >= 1 && (self.down || !self.saw_pen);
        let mut arc = None;
        if draw {
            self.pending_s = None;
            if self.mode >= 2 {
                let cw = self.mode == 2;
                if let Some(r) = r.filter(|_| i == 0.0 && j == 0.0) {
                    (i, j) = arc_center(to[0] - self.at[0], to[1] - self.at[1], r, cw);
                }
                arc = (i != 0.0 || j != 0.0).then(|| Arc::new(self.at, to, (i, j), cw));
            }
        }
        Some(self.go(to, draw, arc, fresh))
    }

    fn depth_is_down(&self, v: f32, z: bool) -> bool {
        match self.z_up {
            Some(up) => (v - up).abs() > 0.02,
            None => z && v < 0.0 || v > 0.05 && self.mode == 1,
        }
    }
}

/// 外部 G-code → 一条路径（抬笔处断开）；一笔都没有返回空。
pub fn parse_external_gcode_with_profile(raw: &str, profile: Option<&MachineProfileConfig>) -> Vec<Path> {
    let mut reader = Reader::new(raw, profile);
    let mut out = Path::new();
    let mut started = false;
    for step in raw.lines().filter_map(|l| reader.line(l)) {
        match step {
            Step::Break => started = false,
            Step::Dot([x, y]) => {
                out.move_to(x, y);
                out.line_to(x + 0.12, y);
                started = false;
            }
            Step::Go { draw: false, .. } => started = false,
            Step::Go { from, to, arc, fresh, .. } => {
                if fresh | !std::mem::replace(&mut started, true) {
                    out.move_to(from[0], from[1]);
                }
                for [x, y] in arc.iter().flat_map(|a| a.inner(0.5, 128)).chain([to]) {
                    out.line_to(x, y);
                }
            }
        }
    }
    if out.is_empty() { Vec::new() } else { vec![out] }
}

#[cfg(test)]
pub fn parse_external_gcode_str(raw: &str) -> Vec<Path> {
    parse_external_gcode_with_profile(raw, None)
}
