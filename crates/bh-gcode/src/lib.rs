//! 路径 → G-code，行为逐条
//! - 生成器基类 `c.a`（设置里的旋转）和路径生成器 `c.c`（拆分、最近邻排序、合并、去重点、抬落笔）；
//! - 方言 `machine.grbl.a`、`machine.marlin.a`、`machine.kat.a`、`machine.ebb.a`（开头、结尾、延时、坐标写法）；
//! - 抬落笔、回原点、设原点的指令字符串复用 `bh-serial::commands`。
//!
//! 行尾一律 `\r\n`，坐标格式见 [`fmt::decimal3`]。对照基准：`golden\data\*\gcode\*.gcode`（`tests\golden.rs`）。

pub mod fmt;
pub mod path;

use bh_serial::commands;
use bh_serial::javafmt::java_float;
use bh_serial::{AppSettings, EbbSettings, GrblSettings, MarlinSettings};
use bh_svg::affine::{to_radians, Affine};

pub use path::{parse_paths_txt, Path, LINE, MOVE};

/// 生成 G-code 用到的设置。
#[derive(Debug, Clone, PartialEq)]
pub struct GenSettings {
    pub feed_rate: i32,
    pub jog_speed: i32,
    /// 落笔后等待（秒）。
    pub tool_on_delay: f32,
    /// 抬笔后等待（秒）。
    pub tool_off_delay: f32,
    /// 整体旋转（度），0 不转。
    pub rotate: f32,
    pub offset_x: f32,
    pub offset_y: f32,
    pub start_gcode: String,
    pub end_gcode: String,
}

impl GenSettings {
    fn app(&self) -> AppSettings {
        AppSettings {
            feed_rate: self.feed_rate,
            jog_speed: self.jog_speed,
            tool_on_delay: self.tool_on_delay,
            tool_off_delay: self.tool_off_delay,
            offset_x: self.offset_x,
            offset_y: self.offset_y,
            ..AppSettings::default()
        }
    }
}

/// 机器方言。
#[derive(Debug, Clone, PartialEq)]
pub enum Dialect {
    Grbl(GrblSettings),
    Marlin(MarlinSettings),
    /// 自动换纸写字机：Marlin 的写法，抬落笔和结尾不同。
    Kat(MarlinSettings),
    /// EiBotBoard：不是 G-code，是 `SP`/`XM` 指令，坐标换成步数累计。
    Ebb(EbbSettings),
}

/// 路径怎么交给生成器（）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Options {
    /// 首尾距离不超过它的两条路径接成一条（mm），只在 `sort` 时用。
    pub near_dst: f32,
    /// 先拆分再按最近邻排序（实心图、SVG、边缘图等页签用；表格、笔记等页签不排）。
    pub sort: bool,
}

/// 生成 G-code。
pub fn generate(paths: &[Path], opt: Options, s: &GenSettings, d: &Dialect) -> String {
    let mut w = Writer::new(s, d);
    w.start();
    let sorted;
    let list: &[Path] = if opt.sort {
        sorted = sort_paths(paths, opt.near_dst);
        &sorted
    } else {
        paths
    };
    // 标准 c.c：和上一个点（不管类型）完全相同就跳过；初值 NaN，第一个点一定输出
    let (mut lx, mut ly) = (f32::NAN, f32::NAN);
    let mut pen_is_down = false;
    for p in list {
        for (t, x, y) in p.iter() {
            if !x.is_finite() || !y.is_finite() || x.abs() > 1.0e7 || y.abs() > 1.0e7 {
                continue;
            }
            if x != lx || y != ly {
                lx = x;
                ly = y;
                if t == MOVE {
                    w.pen_up();
                    w.point(x, y, true);
                    w.pen_down();
                    pen_is_down = true;
                } else if t == LINE {
                    if !pen_is_down {
                        w.pen_down();
                        pen_is_down = true;
                    }
                    w.point(x, y, false);
                }
            }
        }
    }
    w.end();
    w.out
}

/// 标准 c.c 的「1、拆分」+「2、排序」。
pub fn sort_paths(paths: &[Path], near_dst: f32) -> Vec<Path> {
    // 拆分：每个移动点开一条新路径
    let mut pool: Vec<Path> = Vec::new();
    let mut cur: Option<Path> = None;
    for p in paths {
        for (t, x, y) in p.iter() {
            if !x.is_finite() || !y.is_finite() || x.abs() > 1.0e7 || y.abs() > 1.0e7 {
                continue;
            }
            if t == MOVE {
                if let Some(c) = cur.take() {
                    pool.push(c);
                }
                let mut n = Path::new();
                n.move_to(x, y);
                cur = Some(n);
            } else if t == LINE {
                if let Some(c) = cur.as_mut() {
                    c.line_to(x, y);
                }
            }
        }
    }
    if let Some(c) = cur {
        pool.push(c);
    }
    if pool.is_empty() {
        return pool;
    }

    let dist2 = |a: (f32, f32), b: (f32, f32)| {
        let dx = a.0 - b.0;
        let dy = a.1 - b.1;
        dx * dx + dy * dy
    };
    let mut out: Vec<Path> = Vec::with_capacity(pool.len());
    let mut next = Some(pool.remove(0));
    while let Some(c) = next {
        // 和已排好的最后一条首尾足够近就接上
        let merged = match out.last_mut() {
            Some(last) => {
                let (ex, ey) = last.last();
                let (sx, sy) = c.first();
                let dx = ex - sx;
                let dy = ey - sy;
                if ((dx * dx + dy * dy) as f64).sqrt() <= near_dst as f64 {
                    last.append(&c);
                    true
                } else {
                    false
                }
            }
            None => false,
        };
        if !merged {
            out.push(c);
        }
        // 从当前终点找最近的一条（首或尾），尾更近就倒过来
        let end = out.last().expect("刚放进去").last();
        let mut best: Option<usize> = None;
        let mut best_d = f32::MAX;
        let mut reverse = false;
        for (i, p) in pool.iter().enumerate() {
            let ds = dist2(end, p.first());
            let de = dist2(end, p.last());
            let m = ds.min(de);
            if m < best_d {
                best_d = m;
                reverse = de < ds;
                best = Some(i);
            }
        }
        if best.is_none() && !pool.is_empty() {
            best = Some(0);
            reverse = false;
        }
        next = best.map(|i| {
            let mut p = pool.remove(i);
            if reverse {
                p.reverse();
            }
            p
        });
    }
    out
}

/// 输出状态：方言 + EBB 的位置记账。
struct Writer<'a> {
    s: &'a GenSettings,
    d: &'a Dialect,
    app: AppSettings,
    rot: Option<Affine>,
    out: String,
    // EBB
    last: (f32, f32),
    err: [f32; 2],
    steps: (i32, i32),
    pen_down: bool,
}

impl<'a> Writer<'a> {
    fn new(s: &'a GenSettings, d: &'a Dialect) -> Self {
        let rot = (s.rotate.is_finite() && s.rotate != 0.0).then(|| {
            // 标准 j.a：单位矩阵 concatenate(getRotateInstance(Math.toRadians(角度)))
            let mut a = Affine::identity();
            a.concatenate(&Affine::rotate_instance(to_radians(s.rotate as f64)));
            a
        });
        Writer { s, d, app: s.app(), rot, out: String::new(), last: (0.0, 0.0), err: [0.0; 2], steps: (0, 0), pen_down: false }
    }

    fn line(&mut self, l: &str) {
        self.out.push_str(l);
        self.out.push_str("\r\n");
    }

    /// 输出自定义起止 G-code：保留空串输出一行空行；
    /// 当配置中按 `default.properties` 约定用 `;` 分隔多条指令时拆成多行，防止被串口层当作注释截断。
    fn custom_gcode(&mut self, raw: &str) {
        if raw.is_empty() || !raw.contains(';') {
            self.line(raw);
            return;
        }
        let mut emitted = false;
        for part in raw.split(['\n', ';']) {
            let trimmed = part.trim_matches(|c| c == '\r' || c == ' ' || c == '\t');
            if !trimmed.is_empty() {
                self.line(trimmed);
                emitted = true;
            }
        }
        if !emitted {
            self.line("");
        }
    }

    fn pen_cmd(&self, up: bool) -> String {
        match self.d {
            Dialect::Grbl(g) => commands::grbl::pen(g, up),
            Dialect::Marlin(m) => commands::marlin::pen(m, up),
            Dialect::Kat(_) => commands::kat::pen(up),
            Dialect::Ebb(_) => unreachable!("EBB 的抬落笔走自己的写法"),
        }
    }

    /// 输出当前方言的作业起始指令头。
    fn start(&mut self) {
        match self.d {
            Dialect::Grbl(_) => {
                let s = self.s.start_gcode.clone();
                self.custom_gcode(&s);
                self.line("G21");
                self.line("G90");
                let f = format!("F{}", self.s.feed_rate);
                self.line(&f);
                let up = self.pen_cmd(true);
                self.line(&up);
            }
            Dialect::Marlin(_) => {
                let s = self.s.start_gcode.clone();
                self.custom_gcode(&s);
                self.line("G21");
                self.line("G90");
                let z = commands::marlin::set_zero(&self.app);
                self.line(&z);
            }
            Dialect::Kat(_) => {}
            Dialect::Ebb(_) => {
                self.last = (0.0, 0.0);
                self.err = [0.0; 2];
                self.steps = (0, 0);
                let s = self.s.start_gcode.clone();
                self.custom_gcode(&s);
            }
        }
    }

    /// 输出当前方言的作业收尾指令（抬笔、归位、自定义结尾指令）。
    fn end(&mut self) {
        self.dialect_pen(true);
        self.delay(false);
        match self.d {
            Dialect::Grbl(_) => {
                self.line(&commands::grbl::home());
                let e = self.s.end_gcode.clone();
                self.custom_gcode(&e);
            }
            Dialect::Marlin(_) => {
                let h = commands::marlin::home(&self.app);
                self.line(&h);
                let e = self.s.end_gcode.clone();
                self.custom_gcode(&e);
            }
            Dialect::Kat(_) => {
                self.line(&commands::kat::eject_x());
                self.line(&commands::kat::eject_y());
            }
            Dialect::Ebb(e) => {
                // 回到起点：按已走的步数反向走（mode 1 = 步数）
                let back = commands::ebb::xm(e.mm_to_steps, (self.steps.0.wrapping_neg()) as f32, (self.steps.1.wrapping_neg()) as f32, self.s.jog_speed as f32, 1, None, None);
                self.line(&back);
                let e = self.s.end_gcode.clone();
                self.custom_gcode(&e);
            }
        }
    }

    /// 按当前方言输出落笔或抬笔指令。
    fn dialect_pen(&mut self, up: bool) {
        if let Dialect::Ebb(_) = self.d {
            let delay = if up { self.s.tool_off_delay } else { self.s.tool_on_delay };
            let l = format!("SP,{},{}", if up { 1 } else { 0 }, (delay * 1000.0) as i32);
            self.line(&l);
            self.pen_down = !up;
        } else {
            let l = self.pen_cmd(up);
            self.line(&l);
        }
    }

    /// 按当前方言输出落笔后或抬笔后延时指令。
    fn delay(&mut self, on: bool) {
        let v = if on { self.s.tool_on_delay } else { self.s.tool_off_delay };
        if v <= 0.0 {
            return;
        }
        match self.d {
            Dialect::Grbl(_) => {
                let l = format!("G4 P{}", java_float(v));
                self.line(&l);
            }
            Dialect::Marlin(_) | Dialect::Kat(_) => {
                let l = format!("G4 P{}", (v * 1000.0) as i32);
                self.line(&l);
            }
            Dialect::Ebb(_) => {}
        }
    }

    /// 落笔并等待设定延时。
    fn pen_down(&mut self) {
        self.dialect_pen(false);
        self.delay(true);
    }

    /// 抬笔并等待设定延时。
    fn pen_up(&mut self) {
        self.dialect_pen(true);
        self.delay(false);
    }

    /// 输出单点移动指令：先应用全局旋转，再按当前方言格式化坐标行。
    fn point(&mut self, x: f32, y: f32, rapid: bool) {
        let mut p = [x, y];
        if let Some(r) = &self.rot {
            r.transform_f32(&mut p);
        }
        let (x, y) = (p[0], p[1]);
        match self.d {
            Dialect::Grbl(_) | Dialect::Marlin(_) | Dialect::Kat(_) => {
                let l = if rapid {
                    format!("G0 X{}Y{}F{}", fmt::decimal3(x), fmt::decimal3(y), self.s.jog_speed)
                } else {
                    format!("G1 X{}Y{}F{}", fmt::decimal3(x), fmt::decimal3(y), self.s.feed_rate)
                };
                self.line(&l);
            }
            Dialect::Ebb(e) => {
                let dx = x - self.last.0;
                let dy = y - self.last.1;
                self.last = (x, y);
                if dx == 0.0 && dy == 0.0 {
                    return; // 标准 返回 false，不写这一行
                }
                // 速度看笔的状态，不看是不是空走
                let speed = if self.pen_down { self.s.feed_rate } else { self.s.jog_speed } as f32;
                let mut moved = [0i32; 2];
                let l = commands::ebb::xm(e.mm_to_steps, dx, dy, speed, 0, Some(&mut self.err), Some(&mut moved));
                self.steps.0 = self.steps.0.wrapping_add(moved[0]);
                self.steps.1 = self.steps.1.wrapping_add(moved[1]);
                self.line(&l);
            }
        }
    }
}

#[cfg(test)]
mod round5_tests {
    use super::*;

    #[test]
    fn custom_gcode_splits_semicolons_and_preserves_empty_line() {
        let mut p = Path::default();
        p.move_to(0.0, 0.0);
        p.line_to(10.0, 0.0);
        let gs_semi = GenSettings {
            feed_rate: 1500,
            jog_speed: 3000,
            tool_on_delay: 0.0,
            tool_off_delay: 0.0,
            rotate: 0.0,
            offset_x: 0.0,
            offset_y: 0.0,
            start_gcode: "G21;G90;M8".into(),
            end_gcode: "M9;G0 X0Y0".into(),
        };
        let gc = generate(
            &[p.clone()],
            Options { near_dst: 0.3, sort: false },
            &gs_semi,
            &Dialect::Grbl(bh_serial::GrblSettings::default()),
        );
        assert!(gc.contains("G21\r\nG90\r\nM8\r\n"), "start_gcode 应按分号拆行: {gc}");
        assert!(gc.contains("M9\r\nG0 X0Y0\r\n"), "end_gcode 应按分号拆行: {gc}");

        let gs_empty = GenSettings {
            start_gcode: String::new(),
            end_gcode: String::new(),
            ..gs_semi
        };
        let gc_empty = generate(
            &[p],
            Options { near_dst: 0.3, sort: false },
            &gs_empty,
            &Dialect::Grbl(bh_serial::GrblSettings::default()),
        );
        assert!(gc_empty.starts_with("\r\n"), "空 start_gcode 应维持空行以对齐 golden");
    }
}
