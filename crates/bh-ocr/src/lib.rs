//! 笔绘工坊文字识别底座。
//!
//! 云端和本地给同一套输出 [`OcrDoc`]：每行、每字的内容、位置、大小和把握程度。后面的识别类功能只认这套输出。
//! 位置以本机找到的行框为准（[`lines::find_lines`]），云端给的文字按顺序或按位置对上去。
//!
//! 图片只在调用 [`recognize_cloud`] 时发出去，发到设置里填的服务地址；密钥不进日志、不进导出的设置。

pub mod cloud;
pub mod flow;
pub mod latex;
pub mod lines;
pub mod local;
pub mod net;

use cloud::{CloudCfg, Piece, Usage};
use lines::{find_regions, split_chars, weight, Gray, Region, Slant};
use serde::{Deserialize, Serialize};
use std::time::Instant;

pub const NO_KEY: &str = "还没填云端识别的密钥：到「设置 → 文字识别」里填，或者改用本地识别";
/// 用户点了停。
pub const HALTED: &str = "已停止识别";
pub const LOCAL_MISSING: &str =
    "本地识别要先下载模型：到「设置 → 文字识别」里点「下载」（快速档约 21MB）；现在可以先用云端识别";

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct OcrChar {
    pub text: String,
    /// 原图像素 `[x0, y0, x1, y1]`。
    pub bbox: [f32; 4],
    /// 把握程度 0～1。
    pub conf: f32,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct OcrLine {
    pub text: String,
    pub bbox: [f32; 4],
    pub conf: f32,
    pub chars: Vec<OcrChar>,
    /// 斜着写的行；`bbox` 是它的外框。
    pub slant: Option<Slant>,
    /// 没对上位置：`bbox` 是随便排的，不能照着它擦原图。
    pub adrift: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct OcrDoc {
    pub width: u32,
    pub height: u32,
    /// "cloud" / "local" / "boxes"（只找框）。
    pub engine: String,
    pub model: String,
    pub lines: Vec<OcrLine>,
    pub usage: Option<Usage>,
    pub millis: u64,
    /// 云端的回答太长、被截断了：后面的字没有认全。
    pub cut: bool,
    /// 云端的回答里有几行写坏了（文字里的引号没转义），没读出来。
    pub bad: usize,
    /// 像是竖着排的字：只认横排，认出来的顺序是乱的。
    pub vertical: bool,
}

impl OcrDoc {
    /// 几行没对上位置。
    pub fn adrift(&self) -> usize {
        self.lines.iter().filter(|l| l.adrift).count()
    }

    pub fn text(&self) -> String {
        self.lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum Engine {
    #[default]
    Cloud,
    Local,
}

/// 识别设置（不含密钥，密钥单独加密存）。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub engine: Engine,
    pub cloud: CloudCfg,
    /// 每月花费上限（元），0 表示不限。
    pub budget_yuan: f64,
    /// 已经同意把图片发到这个地址（第一次用时问）。
    pub consented: String,
    /// 本地模型放哪儿（选了本地才下载）。空着就用程序目录下的 `ocr`。
    pub local_dir: String,
    /// 本地文字识别用快速档还是精确档。
    pub local_tier: local::Tier,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            engine: Engine::Cloud,
            cloud: CloudCfg::default(),
            budget_yuan: 30.0,
            consented: String::new(),
            local_dir: String::new(),
            local_tier: local::Tier::Fast,
        }
    }
}

impl Settings {
    /// 第一次往这个地址发图之前要问一下。
    pub fn needs_consent(&self) -> bool {
        self.consented.trim() != self.cloud.base_url.trim()
    }
}

/// 本月用量账本。
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Ledger {
    /// "2026-12"
    pub month: String,
    pub yuan: f64,
    pub calls: u32,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

/// 当前月份，按本机时区算（以前写死东八区，别的时区月初几个小时会算到上个月）。
pub fn this_month() -> String {
    chrono::Local::now().format("%Y-%m").to_string()
}

impl Ledger {
    /// 换月了就清零。
    pub fn roll(&mut self, month: &str) {
        if self.month != month {
            *self = Ledger {
                month: month.into(),
                ..Default::default()
            };
        }
    }

    pub fn check(&self, budget: f64) -> Result<(), String> {
        if budget > 0.0 && self.yuan >= budget {
            return Err(format!("本月云端识别估算已花 {:.2} 元，到了每月上限 {budget} 元。可以到设置里调高上限，或改用本地识别", self.yuan));
        }
        Ok(())
    }

    pub fn add(&mut self, u: &Usage) {
        self.calls += 1;
        self.prompt_tokens += u.prompt_tokens;
        self.completion_tokens += u.completion_tokens;
        self.yuan += u.yuan;
    }
}

/// 只找框，不认字（给「对比」和调试用；断网也能用）。
pub fn find_boxes(rgba: &[u8], w: u32, h: u32) -> OcrDoc {
    let t = Instant::now();
    let g = lines::gray_of(rgba);
    let lines = find_regions(&Gray { px: &g, w, h })
        .into_iter()
        .map(|r| OcrLine {
            bbox: r.bbox,
            slant: r.slant,
            conf: 0.0,
            ..Default::default()
        })
        .collect();
    OcrDoc {
        width: w,
        height: h,
        engine: "boxes".into(),
        lines,
        millis: t.elapsed().as_millis() as u64,
        ..Default::default()
    }
}

/// 云端识别。先查本月花费有没有超，再发图，回来后按本机行框对齐，记账。
/// 发图问一句（公式转 LaTeX、看流程图……），和识别走同样的密钥、预算检查和记账。返回回答原文和用量。
#[allow(clippy::too_many_arguments)]
pub fn ask_cloud(rgba: &[u8], w: u32, h: u32, s: &Settings, key: &str, ledger: &mut Ledger, prompt: &str, stop: &dyn Fn() -> bool) -> Result<(String, Usage), String> {
    if key.trim().is_empty() {
        return Err(NO_KEY.into());
    }
    ledger.roll(&this_month());
    ledger.check(s.budget_yuan)?;
    let (b64, _) = cloud::encode(rgba, w, h, 1600)?;
    let a = cloud::chat(&s.cloud, key, &b64, prompt, stop)?;
    ledger.add(&a.usage);
    if a.cut {
        return Err("云端的回答太长、被截断了，换小一点的图再试".into());
    }
    Ok((a.text, a.usage))
}

/// 公式图片 → LaTeX。
pub fn formula_cloud(rgba: &[u8], w: u32, h: u32, s: &Settings, key: &str, ledger: &mut Ledger, stop: &dyn Fn() -> bool) -> Result<(String, Usage), String> {
    let (reply, u) = ask_cloud(rgba, w, h, s, key, ledger, latex::prompt_for(&s.cloud.model), stop)?;
    let t = latex::clean(&reply);
    if t.is_empty() {
        return Err("没认出公式，换一张清楚点的图再试".into());
    }
    Ok((t, u))
}

pub fn recognize_cloud(
    rgba: &[u8],
    w: u32,
    h: u32,
    s: &Settings,
    key: &str,
    ledger: &mut Ledger,
    stop: &dyn Fn() -> bool,
) -> Result<OcrDoc, String> {
    if key.trim().is_empty() {
        return Err(NO_KEY.into());
    }
    ledger.roll(&this_month());
    ledger.check(s.budget_yuan)?;
    let t = Instant::now();
    // 先在本机找好文字行再发图：这一步停下来不花钱
    let g = lines::gray_of(rgba);
    let gray = Gray { px: &g, w, h };
    let regions = lines::find_regions_until(&gray, stop).ok_or(HALTED)?;
    let (b64, sent) = cloud::encode(rgba, w, h, 1600)?;
    let (prompt, coords) = cloud::prompt_for(&s.cloud.model);
    let cloud::Answer { text: reply, usage, cut } = cloud::chat(&s.cloud, key, &b64, prompt, stop)?;
    ledger.add(&usage);
    let (pieces, bad) = cloud::parse_reply(&reply, coords, w, h, sent);
    let lines = align(&pieces, &regions, &gray);
    let vertical = lines::looks_vertical(&gray, &regions);
    Ok(OcrDoc {
        width: w,
        height: h,
        engine: "cloud".into(),
        model: s.cloud.model.clone(),
        lines,
        usage: Some(usage),
        millis: t.elapsed().as_millis() as u64,
        cut,
        bad,
        vertical,
    })
}

/// 本地识别（PP-OCRv5）。模型没下载就提示。
pub fn recognize_local(rgba: &[u8], w: u32, h: u32, s: &Settings, stop: &dyn Fn() -> bool) -> Result<OcrDoc, String> {
    local_status(s)?;
    local::recognize_until(rgba, w, h, std::path::Path::new(s.local_dir.trim()), s.local_tier, stop)
}

/// 本地文字模型在不在（至少要有快速档）。
pub fn local_status(s: &Settings) -> Result<(), String> {
    let d = std::path::Path::new(s.local_dir.trim());
    if !s.local_dir.trim().is_empty() && local::have(d, &local::FAST) {
        Ok(())
    } else {
        Err(LOCAL_MISSING.into())
    }
}

/// 本地认公式。
pub fn formula_local(rgba: &[u8], w: u32, h: u32, s: &Settings, stop: &dyn Fn() -> bool) -> Result<String, String> {
    local::formula(rgba, w, h, std::path::Path::new(s.local_dir.trim()), stop)
}

fn union(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

fn area(b: [f32; 4]) -> f32 {
    (b[2] - b[0]).max(0.0) * (b[3] - b[1]).max(0.0)
}

fn inter(a: [f32; 4], b: [f32; 4]) -> f32 {
    area([
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ])
}

fn same_row(a: [f32; 4], b: [f32; 4]) -> bool {
    let ov = (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
    ov > 0.5 * (a[3] - a[1]).min(b[3] - b[1])
}

fn text_w(t: &str) -> f32 {
    // 夹着的公式（$…$ 或 \\( … \\)）按看得见的宽度算，不按 LaTeX 源码的字数
    let t = t.replace("\\(", "$").replace("\\)", "$");
    let mut w = 0.0;
    for (k, part) in t.split('$').enumerate() {
        w += if k % 2 == 1 && t.matches('$').count() >= 2 { math_w(part) } else { part.chars().map(weight).sum::<f32>() };
    }
    w.max(0.3)
}

/// LaTeX 排出来大约多宽（以汉字为 1）：命令名、括号、上下标符号不占宽，分数的分子分母叠着算一份。
fn math_w(src: &str) -> f32 {
    let mut n = 0.0;
    let mut cs = src.chars().peekable();
    while let Some(c) = cs.next() {
        if c == '\\' {
            let mut name = String::new();
            while let Some(&d) = cs.peek().filter(|d| d.is_ascii_alphabetic()) {
                name.push(d);
                cs.next();
            }
            // 希腊字母、运算符算一个字宽的一半；frac、left 这类不占
            if !matches!(name.as_str(), "frac" | "dfrac" | "left" | "right" | "mathrm" | "text" | "quad" | "" ) {
                n += 0.55;
            }
        } else if !"{}^_ ".contains(c) {
            n += weight(c);
        }
    }
    let fracs = src.matches("frac").count() as f32;
    // 一个分数的分子分母叠着：大约少算一半
    (n * if fracs > 0.0 { 0.6 } else { 1.0 }).max(0.5)
}

/// 宽高比和字数对不对得上，0 最好。
fn fit_cost(t: &str, b: [f32; 4]) -> f32 {
    let (w, h) = ((b[2] - b[0]).max(1.0), (b[3] - b[1]).max(1.0));
    // 字距行距让一个字大约占 1.05 个行高
    (w / (text_w(t) * h * 0.95)).ln().abs().min(3.0)
}

/// 一行放在哪。
#[derive(Debug)]
struct Placed {
    text: String,
    bbox: [f32; 4],
    slant: Option<Slant>,
    conf: f32,
    adrift: bool,
}

/// 把云端的行和本机的行框对上，再切出每个字。
pub fn align(pieces: &[Piece], regions: &[Region], g: &Gray) -> Vec<OcrLine> {
    let with_box = pieces.iter().filter(|p| p.bbox.is_some()).count();
    let mut placed = if with_box * 2 >= pieces.len() && with_box > 0 {
        by_box(pieces, regions)
    } else {
        by_order(pieces, regions)
    };
    // 没对上位置的行不知道在哪：排在所有字的下面，不压着别的行，也不许拿去擦图
    let mut hs: Vec<f32> = regions.iter().filter(|r| r.slant.is_none()).map(|r| r.bbox[3] - r.bbox[1]).collect();
    hs.sort_by(f32::total_cmp);
    let lh = hs.get(hs.len() / 2).copied().unwrap_or(30.0);
    let left = regions.iter().map(|r| r.bbox[0]).fold(f32::MAX, f32::min).min(g.w as f32);
    let mut y = regions.iter().map(|r| r.bbox[3]).fold(0.0, f32::max) + 0.5 * lh;
    for p in placed.iter_mut().filter(|p| p.adrift) {
        let x = if left < g.w as f32 { left } else { 0.0 };
        let top = y.min(g.h as f32 - lh).max(0.0);
        p.bbox = [x, top, x + text_w(&p.text) * lh * 0.95, top + lh];
        y += 1.3 * lh;
    }
    placed
        .into_iter()
        .map(|p| {
            let cs = match (&p.slant, p.adrift) {
                (Some(s), _) => lines::split_slanted(g, s, &p.text),
                (None, true) => Vec::new(),
                (None, false) => split_chars(g, p.bbox, &p.text),
            };
            let chars = cs.into_iter().map(|(c, b)| OcrChar { text: c.to_string(), bbox: b, conf: p.conf }).collect();
            OcrLine { text: p.text, bbox: p.bbox, conf: p.conf, chars, slant: p.slant, adrift: p.adrift }
        })
        .collect()
}

/// 几个框合成一行放一段字。只有一个框时保留它的斜度。
fn joined(rs: &[Region]) -> (Option<Slant>, [f32; 4]) {
    match rs {
        [r] => (r.slant, r.bbox),
        _ => (None, rs.iter().map(|r| r.bbox).reduce(union).unwrap_or_default()),
    }
}

/// 云端给了位置：用它去找本机的行框，框以本机为准。
fn by_box(pieces: &[Piece], regions: &[Region]) -> Vec<Placed> {
    let mut used = vec![false; regions.len()];
    let mut out = Vec::new();
    for p in pieces {
        let Some(b) = p.bbox else {
            out.push(Placed { text: p.text.clone(), bbox: [0.0; 4], slant: None, conf: 0.3, adrift: true });
            continue;
        };
        let pad = 0.35 * (b[3] - b[1]);
        let grown = [b[0] - pad, b[1] - pad, b[2] + pad, b[3] + pad];
        // 大半在云端框里的本机框都算这一行的
        let hits: Vec<usize> = (0..regions.len())
            .filter(|&i| !used[i] && inter(regions[i].bbox, grown) >= 0.5 * area(regions[i].bbox))
            .collect();
        let (bbox, slant, conf) = if hits.is_empty() {
            // 退一步：中心最近、且同一行的
            let c = [(b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0];
            let near = (0..regions.len())
                .filter(|&i| !used[i] && same_row(regions[i].bbox, b))
                .min_by(|&i, &j| {
                    let d = |k: usize| ((regions[k].bbox[0] + regions[k].bbox[2]) / 2.0 - c[0]).abs();
                    d(i).total_cmp(&d(j))
                });
            match near {
                Some(i) if inter(regions[i].bbox, grown) > 0.0 => {
                    used[i] = true;
                    (regions[i].bbox, regions[i].slant, 0.75)
                }
                _ => (b, None, 0.55),
            }
        } else {
            hits.iter().for_each(|&i| used[i] = true);
            let rs: Vec<Region> = hits.iter().map(|&i| regions[i]).collect();
            // 竖着叠了好几行的框、模型却当成一行：照样分到各行
            let rows = rows_of(&rs);
            if rows.len() > 1 && fit_rows(&p.text, &rows) < fit_cost(&p.text, joined(&rs).1) {
                out.extend(spread(&p.text, &rows, 0.75));
                continue;
            }
            let (slant, bbox) = joined(&rs);
            (bbox, slant, 0.9)
        };
        out.push(Placed { text: p.text.clone(), bbox, slant, conf, adrift: false });
    }
    out
}

/// 挨着的框按行归拢（顺序不变）。
fn rows_of(rs: &[Region]) -> Vec<Vec<Region>> {
    let mut out: Vec<Vec<Region>> = Vec::new();
    for r in rs {
        match out.last_mut() {
            Some(l) if same_row(l[l.len() - 1].flat(), r.flat()) => l.push(*r),
            _ => out.push(vec![*r]),
        }
    }
    out
}

/// 一段字分在好几行上时，总宽度和字数对不对得上。
fn fit_rows(t: &str, rows: &[Vec<Region>]) -> f32 {
    let em: f32 = rows
        .iter()
        .map(|r| {
            let b = r.iter().map(Region::flat).reduce(union).unwrap_or_default();
            (b[2] - b[0]).max(1.0) / ((b[3] - b[1]).max(1.0) * 0.95)
        })
        .sum();
    (em / text_w(t)).ln().abs().min(3.0)
}

/// 一段字按各行的宽度分开。
fn spread(t: &str, rows: &[Vec<Region>], conf: f32) -> Vec<Placed> {
    let em = |r: &Vec<Region>| {
        let b = r.iter().map(Region::flat).reduce(union).unwrap_or_default();
        (b[2] - b[0]).max(1.0) / (b[3] - b[1]).max(1.0)
    };
    let total: f32 = rows.iter().map(em).sum();
    let cs: Vec<char> = t.chars().collect();
    let all: f32 = cs.iter().map(|&c| weight(c)).sum::<f32>().max(0.1);
    let (mut out, mut i, mut acc, mut want) = (Vec::new(), 0, 0.0, 0.0);
    for (k, r) in rows.iter().enumerate() {
        want += em(r) / total * all;
        let st = i;
        while i < cs.len() && (k + 1 == rows.len() || acc + weight(cs[i]) / 2.0 <= want) {
            acc += weight(cs[i]);
            i += 1;
        }
        let part: String = cs[st..i].iter().collect::<String>().trim().to_string();
        if !part.is_empty() {
            let (slant, bbox) = joined(r);
            out.push(Placed { text: part, bbox, slant, conf, adrift: false });
        }
    }
    out
}

/// 云端没给位置：按阅读顺序把文字行和本机行框配对。允许一段字对同一排的几个框、一段字跨两三行、
/// 多出的框（是插图）、多出的字（没对上）。
fn by_order(pieces: &[Piece], regions: &[Region]) -> Vec<Placed> {
    let (n, m) = (pieces.len(), regions.len());
    const SKIP_BOX: f32 = 1.2;
    const SKIP_TEXT: f32 = 1.5;
    /// 一步：一段字用掉几个框；`None` 是这段字没对上，`Some(0)` 是跳过一个框。
    type Mv = Option<usize>;
    let mut d = vec![vec![f32::INFINITY; m + 1]; n + 1];
    let mut mv: Vec<Vec<Mv>> = vec![vec![None; m + 1]; n + 1];
    d[0][0] = 0.0;
    // 每段字用掉从 j 起的 k 个框要花多少
    let cost = |t: &str, rs: &[Region]| -> Option<f32> {
        let rows = rows_of(rs);
        let extra = 0.2 * (rs.len() - 1) as f32;
        // 几行的高矮要差不多：高出一大截的是插图；夹着公式的没法按字数拆开
        let hs = || rs.iter().map(|r| r.flat()).map(|b| b[3] - b[1]);
        let even = hs().fold(0.0, f32::max) <= 1.6 * hs().fold(f32::MAX, f32::min);
        match rows.len() {
            1 => Some(fit_cost(t, rs.iter().map(Region::flat).reduce(union)?) + extra),
            2 | 3 if even && !t.contains('$') && !t.contains("\\(") => Some(2.0 * fit_rows(t, &rows) + 0.4 * (rows.len() - 1) as f32 + 0.1 * extra),
            _ => None,
        }
    };
    for i in 0..=n {
        for j in 0..=m {
            let cur = d[i][j];
            if !cur.is_finite() {
                continue;
            }
            let mut relax = |a: usize, b: usize, c: f32, k: Mv| {
                if c < d[a][b] {
                    d[a][b] = c;
                    mv[a][b] = k;
                }
            };
            if i < n {
                for k in 1..=4usize.min(m - j) {
                    if let Some(c) = cost(&pieces[i].text, &regions[j..j + k]) {
                        relax(i + 1, j + k, cur + c, Some(k));
                    }
                }
                relax(i + 1, j, cur + SKIP_TEXT, None);
            }
            if j < m {
                relax(i, j + 1, cur + SKIP_BOX, Some(0));
            }
        }
    }
    let mut steps = Vec::new();
    let (mut i, mut j) = (n, m);
    while i > 0 || j > 0 {
        let k = mv[i][j];
        steps.push((i, j, k));
        match k {
            Some(0) => j -= 1,
            Some(k) => (i, j) = (i - 1, j - k),
            None => i -= 1,
        }
    }
    steps.reverse();
    let mut out = Vec::new();
    for (i, j, k) in steps {
        match k {
            Some(0) => {}
            Some(k) => {
                let rs = &regions[j - k..j];
                let rows = rows_of(rs);
                let t = &pieces[i - 1].text;
                if rows.len() > 1 {
                    out.extend(spread(t, &rows, (0.85 - 0.15 * fit_rows(t, &rows)).clamp(0.4, 0.85)));
                    continue;
                }
                let flat = rs.iter().map(Region::flat).reduce(union).unwrap_or_default();
                let top = if k == 1 { 0.95 } else { 0.9 };
                let (slant, bbox) = joined(rs);
                out.push(Placed { text: t.clone(), bbox, slant, conf: (top - 0.15 * fit_cost(t, flat)).clamp(0.4, top), adrift: false });
            }
            // 没对上框的字：把握很低，位置由 [`align`] 另排
            None => out.push(Placed { text: pieces[i - 1].text.clone(), bbox: [0.0; 4], slant: None, conf: 0.3, adrift: true }),
        }
    }
    out
}

#[cfg(test)]
mod tests;
