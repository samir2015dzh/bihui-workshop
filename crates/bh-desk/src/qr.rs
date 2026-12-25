//! 二维码（手机录字的扫码地址用）：字节模式、纠错等级 M、版本 1～10，够放 200 字节以内的网址。
//!
//! 按 ISO/IEC 18004 的做法写：数据加填充、分块算里德-所罗门纠错码、交织、放功能图形和数据、八种掩码挑罚分最低的。

/// 每块纠错码字数、块数（等级 M，版本 1～10）。
const ECC: [usize; 11] = [0, 10, 16, 26, 18, 24, 16, 18, 22, 22, 26];
const BLOCKS: [usize; 11] = [0, 1, 1, 1, 2, 2, 4, 4, 4, 5, 5];

fn raw_modules(v: usize) -> usize {
    let mut r = (16 * v + 128) * v + 64;
    if v >= 2 {
        let n = v / 7 + 2;
        r -= (25 * n - 10) * n - 55;
        if v >= 7 {
            r -= 36;
        }
    }
    r
}

fn data_codewords(v: usize) -> usize {
    raw_modules(v) / 8 - ECC[v] * BLOCKS[v]
}

fn gf_mul(x: u8, y: u8) -> u8 {
    let mut z: u16 = 0;
    for i in (0..8).rev() {
        z = (z << 1) ^ ((z >> 7) * 0x11D);
        z ^= ((y as u16 >> i) & 1) * x as u16;
    }
    z as u8
}

fn rs_divisor(deg: usize) -> Vec<u8> {
    let mut r = vec![0u8; deg];
    r[deg - 1] = 1;
    let mut root = 1u8;
    for _ in 0..deg {
        for j in 0..deg {
            r[j] = gf_mul(r[j], root);
            if j + 1 < deg {
                r[j] ^= r[j + 1];
            }
        }
        root = gf_mul(root, 0x02);
    }
    r
}

fn rs_remainder(data: &[u8], div: &[u8]) -> Vec<u8> {
    let mut r = vec![0u8; div.len()];
    for &b in data {
        let f = b ^ r[0];
        r.remove(0);
        r.push(0);
        for (x, &y) in r.iter_mut().zip(div) {
            *x ^= gf_mul(y, f);
        }
    }
    r
}

struct Grid {
    n: usize,
    m: Vec<bool>,
    f: Vec<bool>,
}

impl Grid {
    fn set(&mut self, x: usize, y: usize, v: bool) {
        self.m[y * self.n + x] = v;
        self.f[y * self.n + x] = true;
    }
    fn get(&self, x: usize, y: usize) -> bool {
        self.m[y * self.n + x]
    }

    fn finder(&mut self, cx: i32, cy: i32) {
        for dy in -4..=4 {
            for dx in -4..=4 {
                let (x, y) = (cx + dx, cy + dy);
                if x >= 0 && y >= 0 && (x as usize) < self.n && (y as usize) < self.n {
                    let dist = dx.abs().max(dy.abs());
                    self.set(x as usize, y as usize, dist != 2 && dist != 4);
                }
            }
        }
    }

    fn align(&mut self, cx: usize, cy: usize) {
        for dy in -2i32..=2 {
            for dx in -2i32..=2 {
                self.set((cx as i32 + dx) as usize, (cy as i32 + dy) as usize, dx.abs().max(dy.abs()) != 1);
            }
        }
    }

    fn format(&mut self, mask: usize) {
        // 等级 M 的两位是 00
        let data = mask as u32;
        let mut rem = data;
        for _ in 0..10 {
            rem = (rem << 1) ^ ((rem >> 9) * 0x537);
        }
        let bits = ((data << 10) | rem) ^ 0x5412;
        let bit = |i: u32| (bits >> i) & 1 != 0;
        let n = self.n;
        for i in 0..6 {
            self.set(8, i, bit(i as u32));
        }
        self.set(8, 7, bit(6));
        self.set(8, 8, bit(7));
        self.set(7, 8, bit(8));
        for i in 9..15 {
            self.set(14 - i, 8, bit(i as u32));
        }
        for i in 0..8 {
            self.set(n - 1 - i, 8, bit(i as u32));
        }
        for i in 8..15 {
            self.set(8, n - 15 + i, bit(i as u32));
        }
        self.set(8, n - 8, true);
    }
}

fn align_pos(v: usize) -> Vec<usize> {
    if v == 1 {
        return Vec::new();
    }
    let n = v / 7 + 2;
    let size = v * 4 + 17;
    let step = (v * 4 + n * 2 + 1) / (n * 2 - 2) * 2;
    let mut r = vec![6; n];
    for i in (1..n).rev() {
        r[i] = size - 7 - (n - 1 - i) * step;
    }
    r
}

// 八种掩码照标准原样写，好对照
#[allow(clippy::manual_is_multiple_of)]
fn masked(mask: usize, x: usize, y: usize) -> bool {
    match mask {
        0 => (x + y) % 2 == 0,
        1 => y % 2 == 0,
        2 => x % 3 == 0,
        3 => (x + y) % 3 == 0,
        4 => (x / 3 + y / 2) % 2 == 0,
        5 => x * y % 2 + x * y % 3 == 0,
        6 => (x * y % 2 + x * y % 3) % 2 == 0,
        _ => ((x + y) % 2 + x * y % 3) % 2 == 0,
    }
}

fn penalty(g: &Grid) -> usize {
    let n = g.n;
    let mut p = 0;
    // 连续同色
    for horiz in [true, false] {
        for a in 0..n {
            let (mut run, mut last) = (0, None);
            for b in 0..n {
                let v = if horiz { g.get(b, a) } else { g.get(a, b) };
                if Some(v) == last {
                    run += 1;
                    if run == 5 {
                        p += 3;
                    } else if run > 5 {
                        p += 1;
                    }
                } else {
                    run = 1;
                    last = Some(v);
                }
            }
        }
    }
    // 2×2 同色块
    for y in 0..n - 1 {
        for x in 0..n - 1 {
            let c = g.get(x, y);
            if c == g.get(x + 1, y) && c == g.get(x, y + 1) && c == g.get(x + 1, y + 1) {
                p += 3;
            }
        }
    }
    // 像定位图形的 1:1:3:1:1
    let pat = [true, false, true, true, true, false, true, false, false, false, false];
    for horiz in [true, false] {
        for a in 0..n {
            for b in 0..n.saturating_sub(10) {
                let at = |k: usize| if horiz { g.get(b + k, a) } else { g.get(a, b + k) };
                if (0..11).all(|k| at(k) == pat[k]) || (0..11).all(|k| at(k) == pat[10 - k]) {
                    p += 40;
                }
            }
        }
    }
    // 黑白比例
    let dark = g.m.iter().filter(|v| **v).count();
    let k = (dark * 20).abs_diff(n * n * 10) / (n * n);
    p + k * 10
}

/// 编出二维码，返回每行每格是不是黑的；太长放不下就是 `None`。
pub fn encode(text: &str) -> Option<Vec<Vec<bool>>> {
    let data = text.as_bytes();
    let v = (1..=10).find(|&v| {
        let cc = if v < 10 { 8 } else { 16 };
        4 + cc + data.len() * 8 <= data_codewords(v) * 8
    })?;
    let cap = data_codewords(v);
    // 比特流
    let mut bits: Vec<bool> = Vec::new();
    let mut put = |val: u32, len: usize| {
        for i in (0..len).rev() {
            bits.push((val >> i) & 1 != 0);
        }
    };
    put(0b0100, 4);
    put(data.len() as u32, if v < 10 { 8 } else { 16 });
    for &b in data {
        put(b as u32, 8);
    }
    let room = cap * 8;
    let term = (room - bits.len()).min(4);
    bits.extend(std::iter::repeat_n(false, term));
    while !bits.len().is_multiple_of(8) {
        bits.push(false);
    }
    let mut words: Vec<u8> = bits.chunks(8).map(|c| c.iter().fold(0u8, |a, &b| (a << 1) | b as u8)).collect();
    let mut pad = [0xECu8, 0x11].into_iter().cycle();
    while words.len() < cap {
        words.push(pad.next().unwrap_or(0));
    }
    // 分块加纠错码再交织
    let (nb, ecc) = (BLOCKS[v], ECC[v]);
    let raw = raw_modules(v) / 8;
    let short = nb - raw % nb;
    let short_len = raw / nb;
    let div = rs_divisor(ecc);
    let mut blocks: Vec<Vec<u8>> = Vec::new();
    let mut k = 0;
    for i in 0..nb {
        let len = short_len - ecc + usize::from(i >= short);
        let dat = &words[k..k + len];
        k += len;
        let mut b = dat.to_vec();
        let e = rs_remainder(dat, &div);
        if i < short {
            b.push(0);
        }
        b.extend(e);
        blocks.push(b);
    }
    let mut all = Vec::with_capacity(raw);
    for i in 0..blocks[0].len() {
        for (j, b) in blocks.iter().enumerate() {
            if i != short_len - ecc || j >= short {
                all.push(b[i]);
            }
        }
    }
    // 功能图形
    let n = v * 4 + 17;
    let mut g = Grid { n, m: vec![false; n * n], f: vec![false; n * n] };
    for i in 0..n {
        g.set(6, i, i % 2 == 0);
        g.set(i, 6, i % 2 == 0);
    }
    g.finder(3, 3);
    g.finder(n as i32 - 4, 3);
    g.finder(3, n as i32 - 4);
    let ap = align_pos(v);
    let na = ap.len();
    for i in 0..na {
        for j in 0..na {
            if (i == 0 && j == 0) || (i == 0 && j == na - 1) || (i == na - 1 && j == 0) {
                continue;
            }
            g.align(ap[i], ap[j]);
        }
    }
    g.format(0);
    if v >= 7 {
        let mut rem = v as u32;
        for _ in 0..12 {
            rem = (rem << 1) ^ ((rem >> 11) * 0x1F25);
        }
        let b = ((v as u32) << 12) | rem;
        for i in 0..18 {
            let bit = (b >> i) & 1 != 0;
            let (a, c) = (n - 11 + i % 3, i / 3);
            g.set(a, c, bit);
            g.set(c, a, bit);
        }
    }
    // 放数据
    let mut i = 0;
    let mut right = n as i32 - 1;
    while right >= 1 {
        if right == 6 {
            right = 5;
        }
        for vert in 0..n {
            for j in 0..2 {
                let x = (right - j) as usize;
                let up = (right + 1) & 2 == 0;
                let y = if up { n - 1 - vert } else { vert };
                if !g.f[y * n + x] && i < all.len() * 8 {
                    g.m[y * n + x] = (all[i >> 3] >> (7 - (i & 7))) & 1 != 0;
                    i += 1;
                }
            }
        }
        right -= 2;
    }
    // 挑掩码
    let mut best: Option<(usize, Grid)> = None;
    for mask in 0..8 {
        let mut t = Grid { n, m: g.m.clone(), f: g.f.clone() };
        for y in 0..n {
            for x in 0..n {
                if !t.f[y * n + x] && masked(mask, x, y) {
                    t.m[y * n + x] ^= true;
                }
            }
        }
        t.format(mask);
        let p = penalty(&t);
        if best.as_ref().is_none_or(|b| p < b.0) {
            best = Some((p, t));
        }
    }
    let g = best?.1;
    Some((0..n).map(|y| (0..n).map(|x| g.get(x, y)).collect()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_known_reed_solomon() {
        assert_eq!(encode("hello").unwrap().len(), 21);
        let url = "http://192.168.50.104:54321/?t=0123456789abcdef0123456789abcdef";
        let q = encode(url).unwrap();
        assert_eq!(q.len(), 5 * 4 + 17, "{} 字节放版本 5（版本 4-M 只放得下 62 字节）", url.len());
        // 三个角是定位图形
        assert!(q[0][0] && q[0][6] && !q[1][1] && q[2][2]);
        assert!(encode(&"x".repeat(400)).is_none());
        // 标准里的例子：版本 1-M「01234567」的数据码字算出的纠错码
        let data = [0x10, 0x20, 0x0C, 0x56, 0x61, 0x80, 0xEC, 0x11, 0xEC, 0x11, 0xEC, 0x11, 0xEC, 0x11, 0xEC, 0x11];
        assert_eq!(rs_remainder(&data, &rs_divisor(10)), [0xA5, 0x24, 0xD4, 0xC1, 0xED, 0x36, 0xC7, 0x87, 0x2C, 0x55]);
    }

    /// 写出几张图给外部解码器核对（`BH_QR_DUMP=目录` 时才写）。
    #[test]
    fn dump_for_external_check() {
        let Ok(dir) = std::env::var("BH_QR_DUMP") else { return };
        for (i, t) in ["hello", "http://192.168.50.104:54321/?t=0123456789abcdef0123456789abcdef", &format!("http://10.0.0.8:6000/?t={}", "ab".repeat(70))].iter().enumerate() {
            let q = encode(t).unwrap();
            let n = q.len();
            let s = 8;
            let w = (n + 8) * s;
            let mut pgm = format!("P5 {w} {w} 255\n").into_bytes();
            for y in 0..w {
                for x in 0..w {
                    let (qx, qy) = ((x / s) as i64 - 4, (y / s) as i64 - 4);
                    let dark = qx >= 0 && qy >= 0 && (qx as usize) < n && (qy as usize) < n && q[qy as usize][qx as usize];
                    pgm.push(if dark { 0 } else { 255 });
                }
            }
            std::fs::write(format!("{dir}/qr{i}.pgm"), pgm).unwrap();
            std::fs::write(format!("{dir}/qr{i}.txt"), t).unwrap();
        }
    }
}
