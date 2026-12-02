//! 派生字形：逐行。
//!
//! 字体文件里没有真字形（`!real_has(c)`）时，按候选规则用同一字体已有的真字形通过旋转、镜像、缩放、
//! 拼合、加笔画等变换生成新字形，使 IPA 音标、数学符号、上下标保持手写体同一笔迹。

use crate::{GFont, Glyph};

/// 有 NaN 返回 NaN，0 与 -0 取 -0。
#[inline]
fn jmin(a: f32, b: f32) -> f32 {
    if a.is_nan() {
        return a;
    }
    if a == 0.0 && b == 0.0 && b.is_sign_negative() {
        return b;
    }
    if a <= b { a } else { b }
}

/// 有 NaN 返回 NaN，-0 与 +0 取 +0。
#[inline]
fn jmax(a: f32, b: f32) -> f32 {
    if a.is_nan() {
        return a;
    }
    if a == 0.0 && b == 0.0 && a.is_sign_negative() {
        return b;
    }
    if a >= b { a } else { b }
}

/// 返回字符 `ch` 的派生候选规则列表。
pub fn rules(ch: u16) -> Option<&'static [&'static str]> {
    let c = char::from_u32(ch as u32)?;
    Some(match c {
        // IPA 音标
        'ə' => &["Re"],
        'ɐ' => &["Ra"],
        'ʌ' => &["Rv"],
        'ɹ' => &["Rr"],
        'ɯ' => &["Rm"],
        'ɒ' => &["Rɑ", "Rα", "Ra"],
        'ɘ' => &["Me"],
        'ɜ' => &["Mɛ", "Mε", "S3"],
        'ɪ' => &["SI"],
        'ʀ' => &["SR"],
        'ɴ' => &["SN"],
        'ʁ' => &["QR"],
        'æ' => &["Jae"],
        'œ' => &["Joe"],
        'ɨ' => &["Bi"],
        'ɵ' => &["Bo"],
        'ʊ' => &["Aυ", "QΩ", "SU"],
        // 英语音标（DJ/KK）常用
        'ɑ' => &["Aα", "Aa"],
        'ɔ' => &["Mc"],
        'ʃ' => &["A∫", "Fj"],
        'ʒ' => &["Z3"],
        'ŋ' => &["Aη", "Nn"],
        'θ' => &["C0", "CO"],
        'ð' => &["H6"],
        'ː' => &["A:", "K."],
        'ˈ' => &["A'"],
        'ˌ' => &["W'"],
        'ɤ' => &["Sγ"],
        'ʲ' => &["Uj"],
        'ʷ' => &["Uw"],
        'ǀ' => &["A|", "Al"],
        'ǁ' => &["G||", "Gll"],
        'ǃ' => &["A!"],
        'ǂ' => &["T|", "Tl"],
        // 数学 / 单位 / 公差
        '∀' => &["RA"],
        '∃' => &["ME"],
        '∇' => &["RΔ", "R∆"],
        '∆' => &["AΔ"],
        '∼' => &["A~"],
        '∓' => &["R±"],
        '∅' => &["L0", "LO"],
        '⌀' => &["Lo"],
        '‴' => &["G′′′", "G'''"],
        '⁰' => &["U0"],
        '⁵' => &["U5"],
        '⁶' => &["U6"],
        '⁷' => &["U7"],
        '⁸' => &["U8"],
        '⁹' => &["U9"],
        '₀' => &["D0"],
        '₅' => &["D5"],
        '₆' => &["D6"],
        '₇' => &["D7"],
        '₈' => &["D8"],
        '₉' => &["D9"],
        '⁺' => &["U+"],
        '⁻' => &["U-"],
        _ => return None,
    })
}

/// 全部定义了派生规则的字符列表（供测试和符号面板枚举）。
pub const ALL_DERIVED_CHARS: &[char] = &[
    'ə', 'ɐ', 'ʌ', 'ɹ', 'ɯ', 'ɒ', 'ɘ', 'ɜ', 'ɪ', 'ʀ', 'ɴ', 'ʁ', 'æ', 'œ', 'ɨ', 'ɵ', 'ʊ',
    'ɑ', 'ɔ', 'ʃ', 'ʒ', 'ŋ', 'θ', 'ð', 'ː', 'ˈ', 'ˌ', 'ɤ', 'ʲ', 'ʷ', 'ǀ', 'ǁ', 'ǃ', 'ǂ',
    '∀', '∃', '∇', '∆', '∼', '∓', '∅', '⌀', '‴',
    '⁰', '⁵', '⁶', '⁷', '⁸', '⁹', '₀', '₅', '₆', '₇', '₈', '₉', '⁺', '⁻',
];

/// 只看规则与所需真字形是否存在，不实际构造字形。
pub fn can(font: &GFont, ch: u16) -> bool {
    let Some(alts) = rules(ch) else {
        return false;
    };
    alts.iter().any(|alt| usable(font, alt))
}

fn usable(font: &GFont, alt: &str) -> bool {
    let units: Vec<u16> = alt.encode_utf16().collect();
    if units.len() < 2 {
        return false;
    }
    for &u in &units[1..] {
        if !font.real_has(u) {
            return false;
        }
    }
    let op = units[0] as u8 as char;
    !(matches!(op, 'S' | 'Q' | 'U' | 'D' | 'B' | 'G' | 'T' | 'Z' | 'W' | 'N' | 'F' | 'K')
        && !font.real_has('x' as u16)
        && !font.real_has('o' as u16))
}

/// 按候选顺序构造并缓存派生字形。
pub fn glyph(font: &mut GFont, ch: u16) -> Option<Glyph> {
    if let Some(cached) = font.derived_cache.get(&ch) {
        return Some(cached.clone());
    }
    let alts = rules(ch)?;
    for &alt in alts {
        if !usable(font, alt) {
            continue;
        }
        if let Some(s) = build(font, alt) {
            if s.n() < 2 || !s.p.iter().all(|v| v.is_finite()) {
                continue;
            }
            let g = Glyph { ch, coords: s.p, types: s.c };
            font.derived_cache.insert(ch, g.clone());
            return Some(g);
        }
    }
    None
}

/// 取真字形并检查 `a()` 能正常走完（会调 `g.a()`，数组越界抛 RuntimeException 跳下一个候选）。
fn base(font: &mut GFont, ch: u16) -> Option<Shape> {
    let g = if font.real_has(ch) {
        font.real_glyph(ch).ok().flatten()?
    } else {
        glyph(font, ch)?
    };
    let need = 2 * g.types.len();
    if g.types.is_empty() || g.coords.len() < need || !g.coords[..need].iter().all(|v| v.is_finite()) {
        return None;
    }
    let mut coords = g.coords;
    coords.truncate(need);
    Some(Shape { p: coords, c: g.types })
}

fn build(font: &mut GFont, alt: &str) -> Option<Shape> {
    let units: Vec<u16> = alt.encode_utf16().collect();
    let op = units[0] as u8 as char;
    let s = base(font, units[1])?;
    let b = s.bbox();
    let cx = 0.5_f32 * b[0] + 0.5_f32 * b[2];
    let cy = 0.5_f32 * b[1] + 0.5_f32 * b[3];
    match op {
        'A' => Some(s),
        'R' => Some(s.map(-1.0, 2.0 * cx, -1.0, 2.0 * cy)),
        'M' => Some(s.map(-1.0, 2.0 * cx, 1.0, 0.0)),
        'S' | 'Q' => {
            let m = Metrics::of(font)?;
            let h = m.base - b[1];
            if h <= 0.0 {
                return None;
            }
            let k = m.xh / h;
            let mut r = s.map(k, cx * (1.0 - k), k, m.base * (1.0 - k));
            if op == 'Q' {
                let rb = r.bbox();
                r = r.map(-1.0, rb[0] + rb[2], -1.0, rb[1] + rb[3]);
            }
            Some(r)
        }
        'U' => {
            let m = Metrics::of(font)?;
            let k = 0.6_f32;
            Some(s.map(k, cx * (1.0 - k), k, m.cap_top * (1.0 - k)))
        }
        'D' => {
            let m = Metrics::of(font)?;
            let k = 0.6_f32;
            let anchor = m.base + 0.15_f32 * (m.base - m.cap_top);
            Some(s.map(k, cx * (1.0 - k), k, m.base * (1.0 - k) + (anchor - m.base)))
        }
        'J' | 'G' => {
            let m = if op == 'G' { Some(Metrics::of(font)?) } else { None };
            let mut out = s;
            for &u in &units[2..] {
                let next = base(font, u)?;
                let ob = out.bbox();
                let nb = next.bbox();
                let nw = nb[2] - nb[0];
                let dx = if op == 'J' {
                    (ob[2] - 0.25_f32 * nw) - nb[0]
                } else {
                    (ob[2] + 0.25_f32 * m.as_ref().unwrap().xw) - nb[0]
                };
                out = out.append(&next.map(1.0, dx, 1.0, 0.0));
            }
            Some(out)
        }
        'B' => {
            let m = Metrics::of(font)?;
            let w = jmax(b[2] - b[0], 0.5_f32 * m.xw);
            let y = (m.x_top + m.base) / 2.0_f32;
            Some(s.line(cx - 0.7_f32 * w, y, cx + 0.7_f32 * w, y))
        }
        'C' => {
            let w = b[2] - b[0];
            Some(s.line(b[0] - 0.05_f32 * w, cy, b[2] + 0.05_f32 * w, cy))
        }
        'Z' => {
            let m = Metrics::of(font)?;
            let h = b[3] - b[1];
            if h <= 0.0 {
                return None;
            }
            let top = m.x_top;
            let bottom = m.base + 0.55_f32 * m.xh;
            let k = (bottom - top) / h;
            Some(s.map(k, cx * (1.0 - k), k, top - k * b[1]))
        }
        'W' => {
            let m = Metrics::of(font)?;
            Some(s.map(1.0, 0.0, 1.0, m.base + 0.05_f32 * m.xh - b[1]))
        }
        'H' => {
            let r = s.map(-1.0, 2.0 * cx, 1.0, 0.0);
            let w = b[2] - b[0];
            let h = b[3] - b[1];
            Some(r.line(b[0] + 0.2_f32 * w, b[1] + 0.32_f32 * h, b[0] + 0.9_f32 * w, b[1] + 0.12_f32 * h))
        }
        'N' => {
            let m = Metrics::of(font)?;
            let w = b[2] - b[0];
            let mut tx = b[2];
            let mut ty = -f32::MAX;
            let mut found = false;
            let mut i = 0;
            while i + 1 < s.p.len() {
                if s.p[i] >= cx && s.p[i + 1] > ty {
                    tx = s.p[i];
                    ty = s.p[i + 1];
                    found = true;
                }
                i += 2;
            }
            if !found {
                ty = b[3];
            }
            Some(s.append(&Shape {
                p: vec![
                    tx,
                    ty,
                    tx,
                    m.base + 0.45_f32 * m.xh,
                    tx - 0.2_f32 * w,
                    m.base + 0.62_f32 * m.xh,
                    tx - 0.45_f32 * w,
                    m.base + 0.52_f32 * m.xh,
                ],
                c: vec![0, 1, 1, 1],
            }))
        }
        'F' => {
            let m = Metrics::of(font)?;
            let body = s.drop_above(m.x_top + 0.1_f32 * m.xh)?;
            let mut tx = 0.0_f32;
            let mut ty = f32::MAX;
            let mut i = 0;
            while i + 1 < body.p.len() {
                if body.p[i + 1] < ty {
                    tx = body.p[i];
                    ty = body.p[i + 1];
                }
                i += 2;
            }
            let top = m.cap_top;
            Some(body.append(&Shape {
                p: vec![
                    tx,
                    ty,
                    tx,
                    top + 0.25_f32 * m.xh,
                    tx + 0.15_f32 * m.xw,
                    top,
                    tx + 0.45_f32 * m.xw,
                    top + 0.1_f32 * m.xh,
                ],
                c: vec![0, 1, 1, 1],
            }))
        }
        'K' => {
            let m = Metrics::of(font)?;
            let dup = s.map(1.0, 0.0, 1.0, m.x_top - b[1]);
            Some(s.append(&dup))
        }
        'L' => {
            let w = b[2] - b[0];
            let h = b[3] - b[1];
            Some(s.line(b[0] - 0.1_f32 * w, b[3] + 0.1_f32 * h, b[2] + 0.1_f32 * w, b[1] - 0.1_f32 * h))
        }
        'T' => {
            let m = Metrics::of(font)?;
            let w = 0.35_f32 * m.xw;
            let y1 = b[1] + 0.4_f32 * (b[3] - b[1]);
            let y2 = b[1] + 0.6_f32 * (b[3] - b[1]);
            Some(s.line(cx - w, y1, cx + w, y1).line(cx - w, y2, cx + w, y2))
        }
        _ => None,
    }
}

struct Metrics {
    x_top: f32,
    base: f32,
    xh: f32,
    xw: f32,
    cap_top: f32,
}

impl Metrics {
    fn of(font: &mut GFont) -> Option<Metrics> {
        let ref_ch = if font.real_has('x' as u16) { 'x' as u16 } else { 'o' as u16 };
        let x = base(font, ref_ch)?;
        let xb = x.bbox();
        let x_top = xb[1];
        let base_y = xb[3];
        let xh = jmax(1.0_f32, xb[3] - xb[1]);
        let xw = jmax(1.0_f32, xb[2] - xb[0]);
        let mut cap = None;
        for c in ['H', 'I', 'E', 'T', 'd', 'l'] {
            let u = c as u16;
            if font.real_has(u) {
                if let Some(s) = base(font, u) {
                    cap = Some(s);
                    break;
                }
            }
        }
        let mut cap_top = match cap {
            Some(c) => c.bbox()[1],
            None => base_y - 1.45_f32 * xh,
        };
        if cap_top >= x_top {
            cap_top = base_y - 1.45_f32 * xh;
        }
        Some(Metrics { x_top, base: base_y, xh, xw, cap_top })
    }
}

#[derive(Clone)]
struct Shape {
    p: Vec<f32>,
    c: Vec<u8>,
}

impl Shape {
    fn n(&self) -> usize {
        self.c.len()
    }

    fn bbox(&self) -> [f32; 4] {
        let mut r = [f32::MAX, f32::MAX, -f32::MAX, -f32::MAX];
        let mut i = 0;
        while i + 1 < self.p.len() {
            r[0] = jmin(r[0], self.p[i]);
            r[1] = jmin(r[1], self.p[i + 1]);
            r[2] = jmax(r[2], self.p[i]);
            r[3] = jmax(r[3], self.p[i + 1]);
            i += 2;
        }
        r
    }

    fn map(&self, sx: f32, tx: f32, sy: f32, ty: f32) -> Shape {
        let mut q = vec![0.0_f32; self.p.len()];
        let mut i = 0;
        while i + 1 < self.p.len() {
            q[i] = sx * self.p[i] + tx;
            q[i + 1] = sy * self.p[i + 1] + ty;
            i += 2;
        }
        Shape { p: q, c: self.c.clone() }
    }

    fn append(&self, o: &Shape) -> Shape {
        let mut q = Vec::with_capacity(self.p.len() + o.p.len());
        q.extend_from_slice(&self.p);
        q.extend_from_slice(&o.p);
        let mut d = Vec::with_capacity(self.c.len() + o.c.len());
        d.extend_from_slice(&self.c);
        d.extend_from_slice(&o.c);
        Shape { p: q, c: d }
    }

    fn drop_above(&self, y_limit: f32) -> Option<Shape> {
        let n = self.c.len();
        if self.p.len() < 2 * n {
            return None;
        }
        let mut start = 0;
        let mut runs = Vec::new();
        for (i, &cmd) in self.c.iter().enumerate().skip(1) {
            if cmd == 0 {
                runs.push((start, i));
                start = i;
            }
        }
        if n > 0 {
            runs.push((start, n));
        }
        let mut total = 0usize;
        let mut keep = vec![false; runs.len()];
        for (r, &(s, e)) in runs.iter().enumerate() {
            let mut max_y = -f32::MAX;
            for i in s..e {
                max_y = jmax(max_y, self.p[2 * i + 1]);
            }
            keep[r] = max_y > y_limit;
            if keep[r] {
                total += e - s;
            }
        }
        if total < 2 {
            return None;
        }
        let mut q = vec![0.0_f32; 2 * total];
        let mut d = vec![0u8; total];
        let mut k = 0usize;
        for (r, &(s, e)) in runs.iter().enumerate() {
            if !keep[r] {
                continue;
            }
            for i in s..e {
                q[2 * k] = self.p[2 * i];
                q[2 * k + 1] = self.p[2 * i + 1];
                d[k] = self.c[i];
                k += 1;
            }
        }
        d[0] = 0;
        Some(Shape { p: q, c: d })
    }

    fn line(&self, x1: f32, y1: f32, x2: f32, y2: f32) -> Shape {
        self.append(&Shape { p: vec![x1, y1, x2, y2], c: vec![0, 1] })
    }
}
