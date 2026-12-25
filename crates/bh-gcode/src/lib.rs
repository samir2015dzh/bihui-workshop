//! 路径 → G-code，行为逐条
//! - 生成器基类（设置里的旋转）和路径生成器（拆分、最近邻排序、合并、去重点、抬落笔）；
//! - 方言（开头、结尾、延时、坐标写法）；
//! - 抬落笔、回原点、设原点的指令字符串复用 `bh-serial::commands`。
//!
//! 行尾一律 `\r\n`，坐标格式见 [`fmt::decimal3`]。

pub mod fmt;
pub mod path;
pub mod tip;

use bh_serial::commands;
use bh_serial::javafmt::g_float;
use bh_serial::{AppSettings, EbbSettings, GrblSettings, MarlinSettings};
use bh_svg::affine::{to_radians, Affine};

pub use path::{parse_paths_txt, Path, Src, SrcKind, LINE, MOVE};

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
    /// 笔锋；只对文字、且靠步进升降笔的机器生效。
    pub tip: Option<tip::Tip>,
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

/// 一行 G-code 是从哪来的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineTag {
    pub src: Src,
    /// 这条路径里的第几笔（从 0 起）。
    pub stroke: u32,
}

/// 生成 G-code。
pub fn generate(paths: &[Path], opt: Options, s: &GenSettings, d: &Dialect) -> String {
    generate_tagged(paths, opt, s, d).0
}

/// 生成 G-code，并给出每一行的来源（和输出逐行对应；开头、结尾等不属于任何一笔的行是 `None`）。
pub fn generate_tagged(paths: &[Path], opt: Options, s: &GenSettings, d: &Dialect) -> (String, Vec<Option<LineTag>>) {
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
    let shaper = s.tip.as_ref().zip(w.lift());
    for p in list {
        if let (Some((t, l)), SrcKind::Text) = (shaper, p.src.kind) {
            for (i, pts) in split(p).iter().enumerate() {
                w.tag = Some(LineTag { src: p.src, stroke: i as u32 });
                w.shaped(t, l, pts);
                // 笔锋收笔停在半轻的深度：下一笔哪怕正好从这儿起，也要重新抬笔、落笔，不能接着用收笔的深度写
                if !pts.is_empty() {
                    (lx, ly) = (f32::NAN, f32::NAN);
                    pen_is_down = true;
                }
            }
            continue;
        }
        let mut stroke = 0u32;
        let mut seen_move = false;
        // 一条路径开头、或者移动点坏了（NaN、太远）被丢掉以后：下一个画线点得先抬笔走过去再落笔，
        // 不然从上一笔的末尾直接画过去，纸上多一道线（预览里却看不到）
        let mut need_move = true;
        for (t, x, y) in p.iter() {
            if !x.is_finite() || !y.is_finite() || x.abs() > 1.0e7 || y.abs() > 1.0e7 {
                need_move |= t == MOVE;
                continue;
            }
            let t = if t == LINE && need_move { MOVE } else { t };
            need_move = false;
            if t == MOVE {
                stroke += u32::from(seen_move);
                seen_move = true;
            }
            w.tag = Some(LineTag { src: p.src, stroke });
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
    w.tag = None;
    w.end();
    (w.out, w.tags)
}

/// 一条路径里的每一笔。
fn split(p: &Path) -> Vec<Vec<(f32, f32)>> {
    let mut out: Vec<Vec<(f32, f32)>> = Vec::new();
    let mut broken = false;
    for (t, x, y) in p.iter() {
        if !x.is_finite() || !y.is_finite() || x.abs() > 1.0e7 || y.abs() > 1.0e7 {
            // 移动点坏了：后面的画线点另起一笔，别接到上一笔上
            broken |= t == MOVE;
            continue;
        }
        let joined = t == LINE && !std::mem::take(&mut broken);
        match out.last_mut() {
            Some(l) if joined => {
                if l.last() != Some(&(x, y)) {
                    l.push((x, y));
                }
            }
            _ => out.push(vec![(x, y)]),
        }
    }
    out
}

/// 标准 c.c 的「1、拆分」+「2、排序」。
pub fn sort_paths(paths: &[Path], near_dst: f32) -> Vec<Path> {
    // 拆分：每个移动点开一条新路径
    let mut pool: Vec<Path> = Vec::new();
    let mut cur: Option<Path> = None;
    for p in paths {
        // 每条路径各算各的：没有移动点打头的画线点、或移动点坏了以后的画线点，自己另起一笔（不接到别的笔后面，也不丢）
        if let Some(c) = cur.take() {
            pool.push(c);
        }
        for (t, x, y) in p.iter() {
            if !x.is_finite() || !y.is_finite() || x.abs() > 1.0e7 || y.abs() > 1.0e7 {
                if t == MOVE {
                    if let Some(c) = cur.take() {
                        pool.push(c);
                    }
                }
                continue;
            }
            let t = if t == LINE && cur.is_none() { MOVE } else { t };
            if t == MOVE {
                if let Some(c) = cur.take() {
                    pool.push(c);
                }
                let mut n = p.like();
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

    let mut near = Nearest::new(&pool);
    let mut pool: Vec<Option<Path>> = pool.into_iter().map(Some).collect();
    let mut out: Vec<Path> = Vec::with_capacity(pool.len());
    near.take(0);
    let mut next = pool[0].take();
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
                    if last.src != c.src {
                        last.src = Src::default();
                    }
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
        next = near.find(end).and_then(|(i, reverse)| {
            near.take(i);
            let mut p = pool[i].take()?;
            if reverse {
                p.reverse();
            }
            Some(p)
        });
    }
    out
}

fn dist2(a: (f32, f32), b: (f32, f32)) -> f32 {
    let dx = a.0 - b.0;
    let dy = a.1 - b.1;
    dx * dx + dy * dy
}

/// 找离某点最近的一笔（首或尾）。端点按格子存，从所在的格子一圈圈往外找；
/// 挑出来的和挨个比一遍完全一样（一样近时取排在前面的），只是笔画上万时不用每次都比全部。
struct Nearest {
    ends: Vec<[(f32, f32); 2]>,
    alive: Vec<bool>,
    left: usize,
    /// 建格子时还剩几笔：少了一半就重建，格子不会越来越空。
    built: usize,
    min: (f32, f32),
    cell: f32,
    nx: usize,
    ny: usize,
    cells: Vec<Vec<u32>>,
}

impl Nearest {
    fn new(pool: &[Path]) -> Self {
        let ends = pool.iter().map(|p| [p.first(), p.last()]).collect::<Vec<_>>();
        let n = ends.len();
        let mut s = Self { ends, alive: vec![true; n], left: n, built: n, min: (0.0, 0.0), cell: 1.0, nx: 1, ny: 1, cells: Vec::new() };
        s.build();
        s
    }

    fn build(&mut self) {
        let live = || self.ends.iter().zip(&self.alive).enumerate().filter(|(_, (_, a))| **a).map(|(i, (e, _))| (i, e));
        let (mut a, mut b) = ((f32::MAX, f32::MAX), (f32::MIN, f32::MIN));
        for (x, y) in live().flat_map(|(_, e)| *e) {
            a = (a.0.min(x), a.1.min(y));
            b = (b.0.max(x), b.1.max(y));
        }
        let (w, h) = ((b.0 - a.0).max(1e-3), (b.1 - a.1).max(1e-3));
        let n = self.left.max(1) as f32;
        // 平均每格一两个端点；细长的图形格子边长不能小到格子数爆掉
        let cell = (w * h / n).sqrt().max(w.max(h) / n).max(1e-3);
        let (nx, ny) = ((w / cell) as usize + 1, (h / cell) as usize + 1);
        let mut cells = vec![Vec::new(); nx * ny];
        for (i, e) in live() {
            for p in e {
                let c = (((p.0 - a.0) / cell) as usize).min(nx - 1) + (((p.1 - a.1) / cell) as usize).min(ny - 1) * nx;
                cells[c].push(i as u32);
            }
        }
        (self.min, self.cell, self.nx, self.ny, self.cells, self.built) = (a, cell, nx, ny, cells, self.left);
    }

    fn take(&mut self, i: usize) {
        if std::mem::replace(&mut self.alive[i], false) {
            self.left -= 1;
        }
        if self.left > 0 && self.left * 2 < self.built {
            self.build();
        }
    }

    /// 最近的一笔的序号，以及要不要倒过来写（尾更近）。
    fn find(&self, at: (f32, f32)) -> Option<(usize, bool)> {
        if self.left == 0 {
            return None;
        }
        let g = |v: f32, m: f32| ((v - m) / self.cell).floor();
        let (cx, cy) = (g(at.0, self.min.0), g(at.1, self.min.1));
        // 起点可能落在格子外面（格子重建过、只围着剩下的笔画）：先从碰得到格子的那一圈找起
        let out = |c: f32, n: usize| (-c).max(c - (n as f32 - 1.0)).max(0.0);
        let mut r = out(cx, self.nx).max(out(cy, self.ny)) as i64;
        let (cx, cy) = (cx as i64, cy as i64);
        let (nx, ny) = (self.nx as i64, self.ny as i64);
        let last = cx.max(nx - 1 - cx).max(cy).max(ny - 1 - cy);
        let mut best: Option<(f32, usize, bool)> = None;
        while r <= last {
            for y in (cy - r).max(0)..=(cy + r).min(ny - 1) {
                let edge = y == cy - r || y == cy + r;
                let step = if edge || r == 0 { 1 } else { 2 * r };
                let mut x = cx - r;
                if edge && x < 0 {
                    x = 0;
                }
                while x <= (cx + r).min(nx - 1) {
                    if x >= 0 {
                        for &i in &self.cells[(x + y * nx) as usize] {
                            let i = i as usize;
                            if !self.alive[i] {
                                continue;
                            }
                            let (ds, de) = (dist2(at, self.ends[i][0]), dist2(at, self.ends[i][1]));
                            let m = ds.min(de);
                            if best.is_none_or(|(d, j, _)| m < d || (m == d && i < j)) {
                                best = Some((m, i, de < ds));
                            }
                        }
                    }
                    x += step;
                }
            }
            // 再外面一圈的点至少隔着 r 个格子（留一点余量给浮点误差）
            if best.is_some_and(|(d, ..)| d < (r as f32 * self.cell * 0.999).powi(2)) {
                break;
            }
            r += 1;
        }
        best.map(|(_, i, rev)| (i, rev))
    }
}

/// 步进升降笔的参数。
#[derive(Clone, Copy)]
struct Lift {
    axis: char,
    down: f32,
    up: f32,
    speed: i32,
}

/// 输出状态：方言 + EBB 的位置记账。
struct Writer<'a> {
    s: &'a GenSettings,
    d: &'a Dialect,
    app: AppSettings,
    rot: Option<Affine>,
    out: String,
    /// 当前写的行属于哪一笔。
    tag: Option<LineTag>,
    tags: Vec<Option<LineTag>>,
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
        Writer { s, d, app: s.app(), rot, out: String::new(), tag: None, tags: Vec::new(), last: (0.0, 0.0), err: [0.0; 2], steps: (0, 0), pen_down: false }
    }

    fn line(&mut self, l: &str) {
        self.out.push_str(l);
        self.out.push_str("\r\n");
        // 自定义起止 G-code 可能自带换行，一次写出多行
        self.tags.extend(std::iter::repeat_n(self.tag, 1 + l.matches('\n').count()));
    }

    /// 输出自定义起止 G-code：保留空串输出一行空行；
    /// 当配置中按 `default.properties` 约定用 `;` 分隔多条指令时拆成多行，防止被串口层当作注释截断。
    fn custom_gcode(&mut self, raw: &str) {
        if raw.is_empty() || !raw.contains(';') {
            self.line(raw);
            return;
        }
        // `;` 既当分隔又是 G-code 的注释：`M3 S0 ; 主轴` 拆开后「主轴」不是指令，发过去固件会报错，丢掉；`( … )` 注释先去掉
        let mut plain = String::with_capacity(raw.len());
        let mut depth = 0;
        for c in raw.chars() {
            match c {
                '(' => depth += 1,
                ')' if depth > 0 => depth -= 1,
                _ if depth == 0 => plain.push(c),
                _ => {}
            }
        }
        let is_cmd = |s: &str| {
            let mut c = s.chars();
            match (c.next(), c.next()) {
                (Some('$' | '%'), _) => true,
                (Some(a), b) if a.is_ascii_alphabetic() => b.is_none_or(|b| b.is_ascii_digit() || matches!(b, '-' | '.' | '+' | ' ' | '\t')),
                _ => false,
            }
        };
        let mut emitted = false;
        for part in plain.split(['\n', ';']) {
            let trimmed = part.trim_matches(|c| c == '\r' || c == ' ' || c == '\t');
            if !trimmed.is_empty() && is_cmd(trimmed) {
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

    /// 靠步进升降笔的机器：轴名、落笔位置、抬笔位置、升降速度。
    fn lift(&self) -> Option<Lift> {
        use bh_serial::{GrblPenType, MarlinPenType};
        let (axis, down, up, speed) = match self.d {
            Dialect::Grbl(g) if g.pen_type == GrblPenType::Stepper => ('Z', g.z_on, g.z_off, g.z_speed),
            Dialect::Marlin(m) if m.pen_type == MarlinPenType::Stepper => ('Z', m.pen_down_mm, m.pen_up_mm, m.z_speed),
            Dialect::Marlin(m) if m.pen_type == MarlinPenType::EStepper => ('E', m.pen_down_mm, m.pen_up_mm, m.z_speed),
            _ => return None,
        };
        (down != up).then_some(Lift { axis, down, up, speed })
    }

    /// 带笔锋写一笔。
    fn shaped(&mut self, t: &tip::Tip, l: Lift, pts: &[(f32, f32)]) {
        let Some(&(x, y)) = pts.first() else { return };
        let dir = if l.down > l.up { 1.0 } else { -1.0 };
        let way = tip::shape(t, pts, (l.down - l.up).abs());
        self.pen_up();
        self.point(x, y, true);
        if way.is_empty() {
            self.pen_down();
            for p in &pts[1..] {
                self.point(p.0, p.1, false);
            }
            return;
        }
        let z = |a: &tip::At| fmt::decimal3(l.down + dir * a.dz);
        let first = format!("G1G90 {}{}F{}", l.axis, z(&way[0].2), l.speed);
        self.line(&first);
        self.delay(true);
        for (x, y, a) in &way[1..] {
            let mut p = [*x, *y];
            if let Some(r) = &self.rot {
                r.transform_f32(&mut p);
            }
            let f = (self.s.feed_rate as f32 * a.speed / 100.0).round().max(1.0);
            let s = format!("G1 X{}Y{}{}{}F{f}", fmt::decimal3(p[0]), fmt::decimal3(p[1]), l.axis, z(a));
            self.line(&s);
        }
    }

    /// 方言 `a(StringBuffer)`。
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
                let h = self.home_line(commands::grbl::home());
                self.line(&h);
                self.rest_z();
                let e = self.s.end_gcode.clone();
                self.custom_gcode(&e);
            }
            Dialect::Marlin(_) => {
                let h = self.home_line(commands::marlin::home(&self.app));
                self.line(&h);
                self.rest_z();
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

    /// 写完回到这一页开头笔所在的地方。开头设零把那里定成 (偏移 X, 偏移 Y)；回 X0Y0 就差了一个偏移量，
    /// 下一页在那儿再设一次零，整页就挪一个偏移量，连写几页越写越偏。偏移是 0 时和原来一字不差。
    fn home_line(&self, plain: String) -> String {
        let (ox, oy) = (self.app.offset_x, self.app.offset_y);
        if (ox == 0.0 && oy == 0.0) || !ox.is_finite() || !oy.is_finite() {
            return plain;
        }
        let xy = format!("X{}Y{}", fmt::decimal3(ox), fmt::decimal3(oy));
        plain.replacen("X0Y0", &xy, 1)
    }

    /// 步进升降笔：开头设零时 Z 记成 0，写完停在抬笔高度。两者不一样时下一页的 0 就挪了，落笔一页比一页高（写不上）。
    /// 0 在抬笔位置更上面（离纸更远）时回到 0；0 在落笔那一侧（开头笔就贴着纸）时不动，免得在原点点一下。
    fn rest_z(&mut self) {
        let Some(l) = self.lift() else { return };
        let away = if l.down > l.up { 0.0 < l.up } else { 0.0 > l.up };
        if l.up != 0.0 && away {
            let z = format!("G0 {}0", l.axis);
            self.line(&z);
        }
    }

    /// 方言 `c()`（落笔）/ `d()`（抬笔）。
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
                let l = format!("G4 P{}", g_float(v));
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
            tip: None,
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
        assert!(gc_empty.starts_with("\r\n"), "空 start_gcode 应维持空行");

        // 注释不当指令发
        let gs_note = GenSettings { start_gcode: "M3 S0 ; 主轴 (先关);G4 P0.5 ; wait".into(), ..gs_empty.clone() };
        let gc = generate(&[], Options { near_dst: 0.3, sort: false }, &gs_note, &Dialect::Grbl(bh_serial::GrblSettings::default()));
        assert!(gc.starts_with("M3 S0\r\nG4 P0.5\r\nG21"), "{gc}");
    }

    #[test]
    fn page_end_returns_to_where_it_started() {
        let mut p = Path::default();
        p.move_to(1.0, 1.0);
        p.line_to(10.0, 1.0);
        let gs = GenSettings {
            feed_rate: 1500, jog_speed: 3000, tool_on_delay: 0.0, tool_off_delay: 0.0, rotate: 0.0,
            offset_x: 5.0, offset_y: -3.0, start_gcode: String::new(), end_gcode: String::new(), tip: None,
        };
        let o = Options { near_dst: 0.3, sort: false };
        let g = generate(&[p.clone()], o, &gs, &Dialect::Grbl(bh_serial::GrblSettings::default()));
        assert!(g.contains("G90G0 X5.000Y-3.000\r\n"), "{g}");
        let m = generate(&[p.clone()], o, &gs, &Dialect::Marlin(bh_serial::MarlinSettings::default()));
        assert!(m.contains("G92X5.0Y-3.0Z0") && m.contains("G0 X5.000Y-3.000F3000"), "{m}");
        // 偏移是 0：和原来一样回 X0Y0
        let z = generate(&[p], o, &GenSettings { offset_x: 0.0, offset_y: 0.0, ..gs }, &Dialect::Grbl(bh_serial::GrblSettings::default()));
        assert!(z.contains("G90G0 X0Y0\r\n"));
    }
}

#[cfg(test)]
mod sort_tests {
    use super::*;

    /// 老办法：每次把剩下的全比一遍。
    fn slow(paths: &[Path]) -> Vec<Vec<(i32, f32, f32)>> {
        let mut pool: Vec<Path> = paths.to_vec();
        let mut out = vec![pool.remove(0)];
        while !pool.is_empty() {
            let end = out[out.len() - 1].last();
            let (mut best, mut best_d, mut rev) = (0, f32::MAX, false);
            for (i, p) in pool.iter().enumerate() {
                let (ds, de) = (dist2(end, p.first()), dist2(end, p.last()));
                if ds.min(de) < best_d {
                    (best, best_d, rev) = (i, ds.min(de), de < ds);
                }
            }
            let mut p = pool.remove(best);
            if rev {
                p.reverse();
            }
            out.push(p);
        }
        out.iter().map(|p| p.iter().map(|(t, x, y)| (t as i32, x, y)).collect()).collect()
    }

    fn lines(n: usize, w: f32, h: f32, grid: f32) -> Vec<Path> {
        let mut s = 11u32;
        let mut r = |m: f32| {
            s = s.wrapping_mul(1103515245).wrapping_add(12345);
            let v = (s >> 8) as f32 / 16777216.0 * m;
            // 对齐到格子上，故意造出很多一样近的
            if grid > 0.0 { (v / grid).round() * grid } else { v }
        };
        (0..n)
            .map(|_| {
                let mut p = Path::new();
                p.move_to(r(w), r(h));
                p.line_to(r(w), r(h));
                p
            })
            .collect()
    }

    #[test]
    fn fast_sort_picks_the_same_order() {
        for (n, w, h, g) in [(1, 10.0, 10.0, 0.0), (2, 10.0, 10.0, 0.0), (300, 200.0, 280.0, 0.0), (400, 200.0, 280.0, 5.0), (300, 200.0, 0.0, 0.0), (300, 0.5, 900.0, 0.0), (50, 0.0, 0.0, 0.0)] {
            let p = lines(n, w, h, g);
            // 负的「接上」距离：都不接，只比顺序
            let got: Vec<Vec<_>> = sort_paths(&p, -1.0).iter().map(|p| p.iter().map(|(t, x, y)| (t as i32, x, y)).collect()).collect();
            assert!(got == slow(&p), "{n} 笔 {w}×{h}");
        }
    }

    #[test]
    fn sorting_many_strokes_is_quick() {
        let p = lines(20_000, 200.0, 280.0, 0.0);
        let t = std::time::Instant::now();
        assert_eq!(sort_paths(&p, -1.0).len(), 20_000);
        eprintln!("两万笔排序 {:?}", t.elapsed());
    }
}
