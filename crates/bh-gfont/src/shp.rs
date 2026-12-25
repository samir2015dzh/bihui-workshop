//! AutoCAD `.shp` / `BIGFONT` 与 `.gfont` 单线手写字库的双向转换。
//!
//! 特性：
//! - `.shp` → `.gfont`：支持 AutoCAD 单线形状操作码（`0..=14` 含比例缩放、位置栈、子形状引用、八分/分数/凸度圆弧、竖排指令跳过及 `0x10..=0xFF` 16 向向量字节），剥离 `;` 行尾注释，自动兼容 UTF-8 与 GBK 编码，仅剥离末尾悬空 `moveTo`。
//! - `.gfont` → `.shp`：保留水平/垂直笔画、完整输出多段折线结束符、抑制浮点累积漂移并自动拆分超过 `±127` 的长矢量段。

use std::collections::HashMap;
use std::f32::consts::PI;

use crate::{write_gfont, Error, FontKind, GFont, Glyph, Header, DEFAULT_MAKER};

/// 预扫描 `.shp` 文件得到的头部元数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShpMeta {
    pub is_bigfont: bool,
    pub default_name: String,
    pub default_author: String,
    pub width_metric: i32,
    pub height_metric: i32,
    pub block_count: usize,
}

/// `.shp` 转 `.gfont` 参数（`shptool`）。
#[derive(Debug, Clone)]
pub struct ShpImportOptions {
    /// 留空时取 `.shp` 头部默认名称。
    pub font_name: Option<String>,
    /// 留空时取 `.shp` 头部默认作者。
    pub author: Option<String>,
    pub description: String,
    /// 基线滑块 `0..=100`，默认 `30`。
    pub baseline_slider: i32,
    /// 出品方字段 `Header.e`，默认 `"bihui"`。
    pub maker: String,
}

impl Default for ShpImportOptions {
    fn default() -> Self {
        Self {
            font_name: None,
            author: None,
            description: String::new(),
            baseline_slider: 30,
            maker: DEFAULT_MAKER.to_string(),
        }
    }
}

/// `.shp` 转 `.gfont` 产物。
#[derive(Debug, Clone)]
pub struct ShpImportOutput {
    pub meta: ShpMeta,
    pub gfont_bytes: Vec<u8>,
    pub glyph_count: usize,
    /// 空字形或解析失败的字符列表。
    pub missing_chars: Vec<char>,
}

/// `.gfont` 转 `.shp` 参数（`gfonttool`）。
#[derive(Debug, Clone)]
pub struct ShpExportOptions {
    /// 目标字形网格尺寸。
    pub target_size: i32,
    /// 基线滑块 `0..=100`。
    pub baseline_slider: i32,
}

impl Default for ShpExportOptions {
    fn default() -> Self {
        Self {
            target_size: 96,
            baseline_slider: 30,
        }
    }
}

/// `.gfont` 转 `.shp` 产物。
#[derive(Debug, Clone)]
pub struct ShpExportOutput {
    /// GBK 编码的 `.shp` 文本字节流。
    pub shp_bytes: Vec<u8>,
    pub exported_count: usize,
    /// 超出 GBK 编码范围而跳过的字符。
    pub skipped_non_gbk: Vec<char>,
}

#[derive(Debug, Clone)]
struct RawShpBlock {
    raw_code: u32,
    tokens: Vec<i32>,
}

struct ParsedShpFile {
    meta: ShpMeta,
    is_ext_bigfont: bool,
    blocks: Vec<RawShpBlock>,
    by_code: HashMap<u32, usize>,
}

fn decode_shp_text(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    let (cow, _, _) = encoding_rs::GBK.decode(bytes);
    cow.into_owned()
}

fn strip_shp_comment(line: &str) -> &str {
    match line.find(';') {
        Some(idx) => &line[..idx],
        None => line,
    }
}

fn parse_shp_int(tok: &str) -> Option<i32> {
    let t = tok.trim();
    if t.is_empty() {
        return None;
    }
    let (neg, rest) = if let Some(r) = t.strip_prefix('-') {
        (true, r.trim())
    } else if let Some(r) = t.strip_prefix('+') {
        (false, r.trim())
    } else {
        (false, t)
    };
    if rest.is_empty() || rest.starts_with('-') || rest.starts_with('+') {
        return None;
    }
    let val: i64 = if let Some(hex) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
        i64::from_str_radix(hex, 16).ok()?
    } else if (rest.starts_with('0') && rest.len() >= 2 && rest.bytes().all(|b| b.is_ascii_hexdigit()))
        || rest.bytes().any(|b| matches!(b, b'a'..=b'f' | b'A'..=b'F'))
    {
        i64::from_str_radix(rest, 16).ok()?
    } else {
        rest.parse::<i64>().ok()?
    };
    let signed = if neg { val.checked_neg()? } else { val };
    i32::try_from(signed).ok()
}

fn parse_header_code(tok: &str) -> Option<u32> {
    let t = tok.trim();
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).ok()
    } else if (t.starts_with('0') && t.len() >= 2 && t.bytes().all(|b| b.is_ascii_hexdigit()))
        || t.bytes().any(|b| matches!(b, b'a'..=b'f' | b'A'..=b'F'))
    {
        u32::from_str_radix(t, 16).ok()
    } else {
        t.parse::<u32>().ok()
    }
}

fn tokenize_body(body: &str) -> Vec<i32> {
    body.split(|c: char| c == ',' || c == '(' || c == ')' || c.is_ascii_whitespace())
        .filter(|s| !s.is_empty())
        .filter_map(parse_shp_int)
        .collect()
}

fn parse_shp_source(bytes: &[u8]) -> Result<ParsedShpFile, Error> {
    let text = decode_shp_text(bytes);
    let mut lines = text
        .lines()
        .map(|l| strip_shp_comment(l).trim())
        .filter(|l| !l.is_empty())
        .peekable();

    let first = lines
        .next()
        .ok_or_else(|| Error::InvalidFont("SHP 文件为空".into()))?;

    let (is_bigfont, star0_line) = if first.to_ascii_uppercase().contains("BIGFONT") {
        let next = lines
            .next()
            .ok_or_else(|| Error::InvalidFont("BIGFONT 缺少 *0 定义行".into()))?;
        (true, next)
    } else {
        (false, first)
    };

    let (default_name, metric_line) = if star0_line.starts_with('*') {
        let parts: Vec<&str> = star0_line.split(',').collect();
        let name = parts
            .get(2)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "SHP字体".to_string());
        let mline = lines
            .next()
            .ok_or_else(|| Error::InvalidFont("SHP 缺少度量行".into()))?;
        (name, mline)
    } else {
        ("SHP字体".to_string(), star0_line)
    };

    let mparts: Vec<&str> = metric_line.split(',').collect();
    let lx = mparts
        .first()
        .and_then(|s| parse_shp_int(s))
        .unwrap_or(96)
        .max(1);
    let ly_raw = mparts.get(3).and_then(|s| parse_shp_int(s)).unwrap_or(0);
    let ly = if ly_raw <= 0 { lx } else { ly_raw };
    let is_ext_bigfont = is_bigfont && mparts.get(4).and_then(|s| parse_shp_int(s)) == Some(2);

    let mut raw_blocks: Vec<(u32, String)> = Vec::new();
    for line in lines {
        if let Some(rest) = line.strip_prefix('*') {
            let code_str = rest.split(',').next().unwrap_or("");
            if let Some(code) = parse_header_code(code_str) {
                if code == 0 {
                    // 跳过可能滞后的 *0 度量块
                    continue;
                }
                raw_blocks.push((code, String::new()));
            }
        } else if let Some((_, acc)) = raw_blocks.last_mut() {
            if !acc.is_empty() {
                acc.push(',');
            }
            acc.push_str(line);
        }
    }

    let mut blocks = Vec::with_capacity(raw_blocks.len());
    let mut by_code = HashMap::with_capacity(raw_blocks.len());
    for (raw_code, body) in raw_blocks {
        let tokens = tokenize_body(&body);
        let idx = blocks.len();
        blocks.push(RawShpBlock { raw_code, tokens });
        by_code.entry(raw_code).or_insert(idx);
    }

    let meta = ShpMeta {
        is_bigfont,
        default_author: default_name.clone(),
        default_name,
        width_metric: lx,
        height_metric: ly,
        block_count: blocks.len(),
    };
    Ok(ParsedShpFile {
        meta,
        is_ext_bigfont,
        blocks,
        by_code,
    })
}

/// 预扫描 `.shp` 文件头与字形数量。
pub fn inspect_shp(bytes: &[u8]) -> Result<ShpMeta, Error> {
    Ok(parse_shp_source(bytes)?.meta)
}

fn decode_shp_char_code(code: u32, is_bigfont: bool) -> Option<u16> {
    if is_bigfont {
        let hi = ((code >> 8) & 0xFF) as u8;
        let lo = (code & 0xFF) as u8;
        if hi == 0 {
            return if lo == 0 { None } else { Some(lo as u16) };
        }
        let buf = [hi, lo];
        let (cow, _, had_errors) = encoding_rs::GBK.decode(&buf);
        if had_errors {
            return None;
        }
        cow.encode_utf16().next()
    } else if (1..=0xFFFF).contains(&code) {
        Some(code as u16)
    } else {
        None
    }
}

struct PathBuilder {
    coords: Vec<f32>,
    types: Vec<u8>,
}

impl PathBuilder {
    fn new() -> Self {
        Self {
            coords: Vec::new(),
            types: Vec::new(),
        }
    }

    /// 若上一点也是 `moveTo`（`0`），原地覆盖坐标，不留悬空孤点。
    fn move_to(&mut self, x: f32, y: f32) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        if self.types.last() == Some(&0) {
            let n = self.coords.len();
            self.coords[n - 2] = x;
            self.coords[n - 1] = y;
        } else {
            self.coords.push(x);
            self.coords.push(y);
            self.types.push(0);
        }
    }

    fn line_to(&mut self, from_x: f32, from_y: f32, x: f32, y: f32) {
        if !from_x.is_finite() || !from_y.is_finite() || !x.is_finite() || !y.is_finite() {
            return;
        }
        if self.types.is_empty() {
            self.move_to(from_x, from_y);
        }
        self.coords.push(x);
        self.coords.push(y);
        self.types.push(1);
    }

    fn step_to(&mut self, pen_down: bool, old_x: f32, old_y: f32, x: f32, y: f32) {
        if pen_down {
            self.line_to(old_x, old_y, x, y);
        } else {
            self.move_to(x, y);
        }
    }

    fn trim_trailing_move(&mut self) {
        while self.types.last() == Some(&0) {
            self.types.pop();
            self.coords.pop();
            self.coords.pop();
        }
    }
}

const DIR16: [(f32, f32); 16] = [
    (1.0, 0.0),
    (1.0, 0.5),
    (1.0, 1.0),
    (0.5, 1.0),
    (0.0, 1.0),
    (-0.5, 1.0),
    (-1.0, 1.0),
    (-1.0, 0.5),
    (-1.0, 0.0),
    (-1.0, -0.5),
    (-1.0, -1.0),
    (-0.5, -1.0),
    (0.0, -1.0),
    (0.5, -1.0),
    (1.0, -1.0),
    (1.0, -0.5),
];

struct EvalState {
    x: f32,
    y: f32,
    scale: f32,
    pen_down: bool,
    stack: Vec<(f32, f32)>,
}

fn eval_bulge_arc(
    pb: &mut PathBuilder,
    st: &mut EvalState,
    dx: f32,
    dy: f32,
    bulge_i: i32,
) {
    let x0 = st.x;
    let y0 = st.y;
    let x1 = x0 + dx;
    let y1 = y0 + dy;
    let b = (bulge_i.clamp(-127, 127) as f32) / 127.0;
    if !st.pen_down || b.abs() < 1e-4 || (dx == 0.0 && dy == 0.0) {
        st.x = x1;
        st.y = y1;
        pb.step_to(st.pen_down, x0, y0, x1, y1);
        return;
    }
    let chord = (dx * dx + dy * dy).sqrt();
    let theta = 4.0 * b.atan();
    let half_sin = (theta * 0.5).sin();
    if half_sin.abs() < 1e-5 {
        st.x = x1;
        st.y = y1;
        pb.step_to(true, x0, y0, x1, y1);
        return;
    }
    let radius = (chord * 0.5) / half_sin.abs();
    let mid_x = (x0 + x1) * 0.5;
    let mid_y = (y0 + y1) * 0.5;
    let cot_half = (1.0 - b * b) / (2.0 * b);
    let cx = mid_x - (dy * 0.5) * cot_half;
    let cy = mid_y + (dx * 0.5) * cot_half;
    let a0 = (y0 - cy).atan2(x0 - cx);
    let steps = ((theta.abs() / (PI / 12.0)).ceil() as usize).clamp(2, 48);
    let mut prev_x = x0;
    let mut prev_y = y0;
    for s in 1..=steps {
        let t = s as f32 / steps as f32;
        let (nx, ny) = if s == steps {
            (x1, y1)
        } else {
            let ang = a0 + theta * t;
            (cx + radius * ang.cos(), cy + radius * ang.sin())
        };
        pb.line_to(prev_x, prev_y, nx, ny);
        prev_x = nx;
        prev_y = ny;
    }
    st.x = x1;
    st.y = y1;
}

fn skip_one_instruction(tokens: &[i32], pos: &mut usize, is_bigfont: bool, in_ext_mode: bool) {
    let Some(&op) = tokens.get(*pos) else {
        return;
    };
    *pos += 1;
    match op {
        0..=2 | 5 | 6 => {}
        3 | 4 | 10 => {
            *pos = (*pos + 1 + usize::from(op == 10)).min(tokens.len());
        }
        7 => {
            if is_bigfont && tokens.get(*pos) == Some(&0) {
                if in_ext_mode {
                    let step = if tokens.get(*pos + 1).is_some_and(|&v| v > 255) { 6 } else { 7 };
                    *pos = (*pos + step).min(tokens.len());
                } else {
                    let step = if tokens.get(*pos + 1).is_some_and(|&v| v > 255) { 2 } else { 3 };
                    *pos = (*pos + step).min(tokens.len());
                }
            } else {
                *pos = (*pos + 1).min(tokens.len());
            }
        }
        8 => *pos = (*pos + 2).min(tokens.len()),
        9 => {
            while *pos + 1 < tokens.len() {
                let dx = tokens[*pos];
                let dy = tokens[*pos + 1];
                *pos += 2;
                if dx == 0 && dy == 0 {
                    break;
                }
            }
        }
        11 => *pos = (*pos + 5).min(tokens.len()),
        12 => *pos = (*pos + 3).min(tokens.len()),
        13 => {
            while *pos + 1 < tokens.len() {
                let dx = tokens[*pos];
                let dy = tokens[*pos + 1];
                *pos += 2;
                if dx == 0 && dy == 0 {
                    break;
                }
                *pos = (*pos + 1).min(tokens.len());
            }
        }
        _ => {}
    }
}

const MAX_SHP_EVAL_STEPS: usize = 65_536;
const MAX_SHP_STACK_LEN: usize = 256;

fn eval_shp_tokens(
    shp: &ParsedShpFile,
    tokens: &[i32],
    st: &mut EvalState,
    pb: &mut PathBuilder,
    depth: usize,
    steps_left: &mut usize,
) {
    if depth > 16 {
        return;
    }
    let mut in_ext_mode = shp.is_ext_bigfont;
    let mut i = 0usize;
    while i < tokens.len() {
        if *steps_left == 0 {
            break;
        }
        *steps_left -= 1;
        let op = tokens[i];
        i += 1;
        match op {
            0 => {
                // Extended Bigfont 定义体首字节以 `0` 作为扩展模式引导符，后续仍有非零操作码
                if shp.meta.is_bigfont && i == 1 && tokens[i..].iter().any(|&t| t != 0) {
                    in_ext_mode = true;
                    continue;
                }
                break;
            }
            1 => st.pen_down = true,
            2 => st.pen_down = false,
            3 => {
                if let Some(&div) = tokens.get(i) {
                    i += 1;
                    if div != 0 {
                        st.scale = (st.scale / div as f32).clamp(1e-4, 1e4);
                    }
                }
            }
            4 => {
                if let Some(&mul) = tokens.get(i) {
                    i += 1;
                    if mul != 0 {
                        st.scale = (st.scale * mul as f32).clamp(1e-4, 1e4);
                    }
                }
            }
            5 => {
                if st.stack.len() < MAX_SHP_STACK_LEN {
                    st.stack.push((st.x, st.y));
                }
            }
            6 => {
                if let Some((px, py)) = st.stack.pop() {
                    st.x = px;
                    st.y = py;
                    pb.move_to(px, py);
                }
            }
            7 => {
                if shp.meta.is_bigfont && tokens.get(i) == Some(&0) && in_ext_mode {
                    let parsed_ext = if tokens.get(i + 1).is_some_and(|&v| v > 255) && i + 5 < tokens.len() {
                        let code = u32::try_from(tokens[i + 1]).ok();
                        let geom = (tokens[i + 2], tokens[i + 3], tokens[i + 4], tokens[i + 5]);
                        i += 6;
                        code.map(|c| (c, geom))
                    } else if i + 6 < tokens.len() {
                        let hi = (tokens[i + 1] & 0xFF) as u32;
                        let lo = (tokens[i + 2] & 0xFF) as u32;
                        let geom = (tokens[i + 3], tokens[i + 4], tokens[i + 5], tokens[i + 6]);
                        i += 7;
                        Some(((hi << 8) | lo, geom))
                    } else {
                        i = tokens.len();
                        None
                    };
                    if let Some((code, (bx, by, w, h))) = parsed_ext {
                        if let Some(&sub_idx) = shp.by_code.get(&code) {
                            let mut sub_st = EvalState {
                                x: 0.0,
                                y: 0.0,
                                scale: 1.0,
                                pen_down: false,
                                stack: Vec::new(),
                            };
                            let mut sub_pb = PathBuilder::new();
                            eval_shp_tokens(
                                shp,
                                &shp.blocks[sub_idx].tokens,
                                &mut sub_st,
                                &mut sub_pb,
                                depth + 1,
                                steps_left,
                            );
                            sub_pb.trim_trailing_move();
                            let sx = (w as f32 / shp.meta.width_metric.max(1) as f32) * st.scale;
                            let sy = (h as f32 / shp.meta.height_metric.max(1) as f32) * st.scale;
                            let ox = bx as f32 * st.scale;
                            let oy = by as f32 * st.scale;
                            let mut prev = (0.0f32, 0.0f32);
                            for (ti, &ty) in sub_pb.types.iter().enumerate() {
                                let gx = sub_pb.coords[2 * ti] * sx + ox;
                                let gy = sub_pb.coords[2 * ti + 1] * sy + oy;
                                if ty == 0 {
                                    pb.move_to(gx, gy);
                                } else if ty == 1 {
                                    pb.line_to(prev.0, prev.1, gx, gy);
                                }
                                prev = (gx, gy);
                            }
                            pb.move_to(st.x, st.y);
                        }
                    }
                    continue;
                }
                let sub_code = if shp.meta.is_bigfont && tokens.get(i) == Some(&0) {
                    if tokens.get(i + 1).is_some_and(|&v| v > 255) {
                        let c = u32::try_from(tokens[i + 1]).ok();
                        i += 2;
                        c
                    } else if i + 2 < tokens.len() {
                        let hi = (tokens[i + 1] & 0xFF) as u32;
                        let lo = (tokens[i + 2] & 0xFF) as u32;
                        i += 3;
                        Some((hi << 8) | lo)
                    } else {
                        i = tokens.len();
                        None
                    }
                } else if let Some(&c) = tokens.get(i) {
                    i += 1;
                    u32::try_from(c).ok()
                } else {
                    None
                };
                if let Some(code) = sub_code {
                    if let Some(&sub_idx) = shp.by_code.get(&code) {
                        eval_shp_tokens(shp, &shp.blocks[sub_idx].tokens, st, pb, depth + 1, steps_left);
                    }
                }
            }
            8 => {
                if i + 1 < tokens.len() {
                    let dx = tokens[i] as f32 * st.scale;
                    let dy = tokens[i + 1] as f32 * st.scale;
                    i += 2;
                    let (ox, oy) = (st.x, st.y);
                    st.x += dx;
                    st.y += dy;
                    pb.step_to(st.pen_down, ox, oy, st.x, st.y);
                } else {
                    break;
                }
            }
            9 => {
                // 一条指令里可以有几十万对：每对都算一步，免得坏文件借子形状反复展开撑爆内存
                while i + 1 < tokens.len() && *steps_left > 0 {
                    *steps_left -= 1;
                    let rx = tokens[i];
                    let ry = tokens[i + 1];
                    i += 2;
                    if rx == 0 && ry == 0 {
                        break;
                    }
                    let (ox, oy) = (st.x, st.y);
                    st.x += rx as f32 * st.scale;
                    st.y += ry as f32 * st.scale;
                    pb.step_to(st.pen_down, ox, oy, st.x, st.y);
                }
            }
            10 => {
                if i + 1 < tokens.len() {
                    let r = (tokens[i].unsigned_abs() as f32) * st.scale;
                    let sc = tokens[i + 1];
                    i += 2;
                    let ccw = sc >= 0;
                    let u = sc.unsigned_abs();
                    let start_oct = ((u >> 4) & 7) as f32;
                    let span_oct = {
                        let c = u & 7;
                        if c == 0 { 8.0 } else { c as f32 }
                    };
                    let a0 = start_oct * (PI * 0.25);
                    let delta = (if ccw { 1.0 } else { -1.0 }) * span_oct * (PI * 0.25);
                    let cx = st.x - r * a0.cos();
                    let cy = st.y - r * a0.sin();
                    let steps = ((span_oct * 3.0) as usize).max(2);
                    for s in 1..=steps {
                        let ang = a0 + delta * (s as f32 / steps as f32);
                        let nx = cx + r * ang.cos();
                        let ny = cy + r * ang.sin();
                        pb.step_to(st.pen_down, st.x, st.y, nx, ny);
                        st.x = nx;
                        st.y = ny;
                    }
                } else {
                    break;
                }
            }
            11 => {
                if i + 4 < tokens.len() {
                    let so = (tokens[i] & 0xFF) as f32;
                    let eo = (tokens[i + 1] & 0xFF) as f32;
                    let hr = (tokens[i + 2] & 0xFF) as f32;
                    let rl = (tokens[i + 3] & 0xFF) as f32;
                    let sc = tokens[i + 4];
                    i += 5;
                    let r = (hr * 256.0 + rl) * st.scale;
                    let ccw = sc >= 0;
                    let u = sc.unsigned_abs();
                    let start_oct = ((u >> 4) & 7) as f32;
                    let span_oct = {
                        let c = u & 7;
                        if c == 0 { 8.0 } else { c as f32 }
                    };
                    let dir = if ccw { 1.0 } else { -1.0 };
                    let oct = PI * 0.25;
                    let a0 = start_oct * oct + dir * (so / 256.0) * oct;
                    let span_units = if eo == 0.0 {
                        span_oct - so / 256.0
                    } else {
                        (span_oct - 1.0).max(0.0) + (eo - so) / 256.0
                    };
                    let delta = dir * span_units * oct;
                    let cx = st.x - r * a0.cos();
                    let cy = st.y - r * a0.sin();
                    let steps = ((delta.abs() / (PI / 12.0)).ceil() as usize).clamp(2, 48);
                    for s in 1..=steps {
                        let ang = a0 + delta * (s as f32 / steps as f32);
                        let nx = cx + r * ang.cos();
                        let ny = cy + r * ang.sin();
                        pb.step_to(st.pen_down, st.x, st.y, nx, ny);
                        st.x = nx;
                        st.y = ny;
                    }
                } else {
                    break;
                }
            }
            12 => {
                if i + 2 < tokens.len() {
                    let dx = tokens[i] as f32 * st.scale;
                    let dy = tokens[i + 1] as f32 * st.scale;
                    let bulge = tokens[i + 2];
                    i += 3;
                    eval_bulge_arc(pb, st, dx, dy, bulge);
                } else {
                    break;
                }
            }
            13 => {
                while i + 1 < tokens.len() && *steps_left > 0 {
                    *steps_left -= 1;
                    let rx = tokens[i];
                    let ry = tokens[i + 1];
                    i += 2;
                    if rx == 0 && ry == 0 {
                        break;
                    }
                    if let Some(&bulge) = tokens.get(i) {
                        i += 1;
                        eval_bulge_arc(pb, st, rx as f32 * st.scale, ry as f32 * st.scale, bulge);
                    } else {
                        break;
                    }
                }
            }
            14 => {
                // 横排模式跳过下一条竖排专用指令
                skip_one_instruction(tokens, &mut i, shp.meta.is_bigfont, in_ext_mode);
            }
            v if (0x10..=0xFF).contains(&v) => {
                let len = ((v >> 4) & 0x0F) as f32;
                let dir = (v & 0x0F) as usize;
                let (ux, uy) = DIR16[dir];
                let (ox, oy) = (st.x, st.y);
                st.x += len * ux * st.scale;
                st.y += len * uy * st.scale;
                pb.step_to(st.pen_down, ox, oy, st.x, st.y);
            }
            _ => {}
        }
    }
}

/// 将 AutoCAD `.shp` / `BIGFONT` 转换为 `.gfont` v5 字节流（`shptool`）。
pub fn shp_to_gfont(bytes: &[u8], opts: &ShpImportOptions) -> Result<ShpImportOutput, Error> {
    let parsed = parse_shp_source(bytes)?;
    let lx = parsed.meta.width_metric;
    let ly = parsed.meta.height_metric;
    let tx = (-lx / 2) as f32;
    let baseline = ly as f32 * (opts.baseline_slider.clamp(0, 100) as f32 / 100.0);

    let mut glyphs = Vec::with_capacity(parsed.blocks.len());
    let mut seen_chars = HashMap::with_capacity(parsed.blocks.len());
    let mut missing_chars = Vec::new();

    for blk in &parsed.blocks {
        let Some(ch_u16) = decode_shp_char_code(blk.raw_code, parsed.meta.is_bigfont) else {
            continue;
        };
        let mut st = EvalState {
            x: 0.0,
            y: 0.0,
            scale: 1.0,
            pen_down: false,
            stack: Vec::new(),
        };
        let mut pb = PathBuilder::new();
        let mut steps_left = MAX_SHP_EVAL_STEPS;
        eval_shp_tokens(&parsed, &blk.tokens, &mut st, &mut pb, 0, &mut steps_left);
        pb.trim_trailing_move();

        if pb.types.is_empty() || !pb.types.contains(&1) {
            if let Some(ch) = char::from_u32(ch_u16 as u32) {
                missing_chars.push(ch);
            }
            continue;
        }

        // 平移 ((-lx)/2, -baseline) 再对 Y 轴镜像乘 -1：
        // x_gfont = x_shp + (-lx/2), y_gfont = -(y_shp - baseline) = -y_shp + baseline
        for pair in pb.coords.as_chunks_mut::<2>().0 {
            pair[0] += tx;
            pair[1] = -pair[1] + baseline;
        }

        let g = Glyph {
            ch: ch_u16,
            coords: pb.coords,
            types: pb.types,
        };
        if let Some(&prev_idx) = seen_chars.get(&ch_u16) {
            glyphs[prev_idx] = g;
        } else {
            seen_chars.insert(ch_u16, glyphs.len());
            glyphs.push(g);
        }
    }

    let name = opts
        .font_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&parsed.meta.default_name)
        .to_string();
    let author = opts
        .author
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&parsed.meta.default_author)
        .to_string();
    let maker = if opts.maker.trim().is_empty() {
        DEFAULT_MAKER.to_string()
    } else {
        opts.maker.trim().to_string()
    };

    let header = Header {
        version: 4,
        e: maker,
        kind: FontKind::None,
        name,
        author,
        c: opts.description.clone(),
        size: lx.max(ly).max(1),
        glyph_count: glyphs.len() as i32,
        n: String::new(),
        o: String::new(),
    };

    let gfont_bytes = write_gfont(&header, &glyphs)?;
    Ok(ShpImportOutput {
        meta: parsed.meta,
        gfont_bytes,
        glyph_count: glyphs.len(),
        missing_chars,
    })
}

fn encode_gbk_char_code(ch_u16: u16) -> Option<u32> {
    let ch = char::from_u32(ch_u16 as u32)?;
    if ch == '\0' {
        return None;
    }
    let mut buf = [0u8; 4];
    let s = ch.encode_utf8(&mut buf);
    let (cow, _, had_replacements) = encoding_rs::GBK.encode(s);
    if had_replacements {
        return None;
    }
    match cow.as_ref() {
        [b0] => Some(*b0 as u32),
        [b0, b1] => Some(((*b0 as u32) << 8) | (*b1 as u32)),
        _ => None,
    }
}

fn split_byte_steps(dx: i32, dy: i32) -> Vec<(i32, i32)> {
    if dx == 0 && dy == 0 {
        return Vec::new();
    }
    let max_abs = dx.unsigned_abs().max(dy.unsigned_abs());
    let n = max_abs.div_ceil(127) as usize;
    let mut steps = Vec::with_capacity(n);
    let mut prev_x = 0i32;
    let mut prev_y = 0i32;
    for k in 1..=n {
        let target_x = ((dx as f64) * (k as f64) / (n as f64)).round() as i32;
        let target_y = ((dy as f64) * (k as f64) / (n as f64)).round() as i32;
        let sx = (target_x - prev_x).clamp(-127, 127);
        let sy = (target_y - prev_y).clamp(-127, 127);
        if sx != 0 || sy != 0 {
            steps.push((sx, sy));
            prev_x += sx;
            prev_y += sy;
        }
    }
    while prev_x != dx || prev_y != dy {
        let sx = (dx - prev_x).clamp(-127, 127);
        let sy = (dy - prev_y).clamp(-127, 127);
        steps.push((sx, sy));
        prev_x += sx;
        prev_y += sy;
    }
    steps
}

/// 将 `.gfont` 导出为 AutoCAD `BIGFONT` `.shp` 文本字节流（`gfonttool`）。
pub fn gfont_to_shp(font: &mut GFont, opts: &ShpExportOptions) -> Result<ShpExportOutput, Error> {
    let target_size = opts.target_size.clamp(8, 4096);
    let slider_ratio = opts.baseline_slider.clamp(0, 100) as f32 / 100.0;
    let src_size = (font.header.size.max(1)) as f32;
    let scale = target_size as f32 / src_size;
    let half_d = src_size * 0.5;
    let base_d = src_size * slider_ratio;

    let glyphs = font.glyphs()?;
    let mut blocks_str = Vec::with_capacity(glyphs.len());
    let mut skipped_non_gbk = Vec::new();

    for g in &glyphs {
        let Some(gbk_code) = encode_gbk_char_code(g.ch) else {
            if let Some(c) = char::from_u32(g.ch as u32) {
                skipped_non_gbk.push(c);
            }
            continue;
        };

        let mut cur_ix = 0i32;
        let mut cur_iy = 0i32;
        let mut body = String::new();
        let mut has_draw = false;

        for stroke in g.strokes() {
            if stroke.len() < 2 {
                continue;
            }
            let mut qpts: Vec<(i32, i32)> = Vec::with_capacity(stroke.len());
            for &(gx, gy) in &stroke {
                if !gx.is_finite() || !gy.is_finite() {
                    continue;
                }
                let ix = ((gx + half_d) * scale).round().clamp(-32_768.0, 32_767.0) as i32;
                let iy = ((-gy + base_d) * scale).round().clamp(-32_768.0, 32_767.0) as i32;
                if qpts.last() != Some(&(ix, iy)) {
                    qpts.push((ix, iy));
                }
            }
            if qpts.len() < 2 {
                continue;
            }

            let (p0x, p0y) = qpts[0];
            let mdx = p0x - cur_ix;
            let mdy = p0y - cur_iy;
            let move_steps = split_byte_steps(mdx, mdy);
            if move_steps.len() == 1 {
                let (sx, sy) = move_steps[0];
                body.push_str(&format!("2,8,({sx},{sy}),"));
            } else if move_steps.len() > 1 {
                body.push_str("2,9,");
                for (sx, sy) in move_steps {
                    body.push_str(&format!("({sx},{sy}),"));
                }
                body.push_str("(0,0),");
            }
            cur_ix = p0x;
            cur_iy = p0y;

            let mut draw_steps: Vec<(i32, i32)> = Vec::new();
            for &(px, py) in &qpts[1..] {
                let seg = split_byte_steps(px - cur_ix, py - cur_iy);
                draw_steps.extend(seg);
                cur_ix = px;
                cur_iy = py;
            }
            if draw_steps.is_empty() {
                continue;
            }
            has_draw = true;
            if draw_steps.len() == 1 {
                let (sx, sy) = draw_steps[0];
                body.push_str(&format!("1,8,({sx},{sy}),"));
            } else {
                body.push_str("1,9,");
                for (sx, sy) in draw_steps {
                    body.push_str(&format!("({sx},{sy}),"));
                }
                body.push_str("(0,0),");
            }
        }

        if !has_draw {
            continue;
        }
        body.push('0');
        let defbytes = body.bytes().filter(|&b| b == b',').count() + 1;
        blocks_str.push(format!("*{gbk_code},{defbytes}\n{body}\n"));
    }

    let raw_title = if !font.header.author.trim().is_empty() {
        font.header.author.trim()
    } else if !font.header.name.trim().is_empty() {
        font.header.name.trim()
    } else {
        DEFAULT_MAKER
    };
    let clean_title: String = raw_title
        .chars()
        .map(|c| if c == ',' || c == '\r' || c == '\n' || c == ';' { '_' } else { c })
        .collect();

    let mut out = String::with_capacity(blocks_str.len() * 64 + 128);
    out.push_str(&format!("*BIGFONT {},1,081,0FE\n", blocks_str.len()));
    out.push_str(&format!("*0,5,{clean_title}\n"));
    out.push_str(&format!("{target_size},0,0,{target_size},0\n"));
    for b in &blocks_str {
        out.push_str(b);
    }

    let (gbk_cow, _, _) = encoding_rs::GBK.encode(&out);
    Ok(ShpExportOutput {
        shp_bytes: gbk_cow.into_owned(),
        exported_count: blocks_str.len(),
        skipped_non_gbk,
    })
}
