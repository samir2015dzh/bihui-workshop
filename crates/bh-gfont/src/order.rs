//! 标准笔顺数据：每个汉字按书写顺序的笔画中线（排笔顺、补字用）。
//!
//! 数据来自 Make Me a Hanzi 的 `graphics.txt`（Arphic Public License），用 `scripts/pack_hanzi.py`
//! 抽成 `config/hanzi/medians.bin`，和许可证 `ARPHICPL.TXT` 放在一起。没有这个文件时，造字照常能用，只是不能自动排笔顺、补字。
//!
//! 坐标是 0～1 的方格，y 朝下，和录字的田字格一样。

use std::collections::HashMap;
use std::path::Path;

pub type P = [f32; 2];

/// 文件名（放在 `config/hanzi/` 下）。
pub const FILE: &str = "medians.bin";

#[derive(Debug, Default, Clone)]
pub struct Medians {
    map: HashMap<u16, Vec<Vec<P>>>,
}

impl Medians {
    pub fn from_bytes(b: &[u8]) -> Result<Medians, String> {
        if b.len() < 9 || &b[..4] != b"BHMD" || b[4] != 1 {
            return Err("笔顺数据文件格式不对".into());
        }
        let n = u32::from_le_bytes([b[5], b[6], b[7], b[8]]) as usize;
        let mut i = 9;
        let mut take = |k: usize| -> Result<&[u8], String> {
            let s = b.get(i..i + k).ok_or("笔顺数据文件不完整")?;
            i += k;
            Ok(s)
        };
        // 条数来自文件：坏了的话别照着去预留几百 GB（每条至少 3 个字节）
        let mut map = HashMap::with_capacity(n.min(b.len() / 3));
        for _ in 0..n {
            let h = take(3)?;
            let (ch, ns) = (u16::from_le_bytes([h[0], h[1]]), h[2] as usize);
            let mut strokes = Vec::with_capacity(ns);
            for _ in 0..ns {
                let np = take(1)?[0] as usize;
                let pts = take(np * 2)?;
                strokes.push(pts.chunks(2).map(|p| [p[0] as f32 / 256.0, p[1] as f32 / 256.0]).collect());
            }
            map.insert(ch, strokes);
        }
        Ok(Medians { map })
    }

    /// 读 `dir/medians.bin`。
    pub fn open(dir: &Path) -> Result<Medians, String> {
        let b = std::fs::read(dir.join(FILE)).map_err(|_| "没有找到笔顺数据（config/hanzi/medians.bin）".to_string())?;
        Medians::from_bytes(&b)
    }

    /// 某个字的标准笔画（书写顺序，每笔从起笔到收笔）。
    pub fn get(&self, ch: char) -> Option<&Vec<Vec<P>>> {
        u16::try_from(ch as u32).ok().and_then(|c| self.map.get(&c))
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn has(&self, ch: char) -> bool {
        self.get(ch).is_some()
    }

    /// 测试和别处造数据用。
    pub fn insert(&mut self, ch: char, strokes: Vec<Vec<P>>) {
        if let Ok(c) = u16::try_from(ch as u32) {
            self.map.insert(c, strokes);
        }
    }

    /// 按 [`from_bytes`](Self::from_bytes) 的格式写出。
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut keys: Vec<&u16> = self.map.keys().collect();
        keys.sort();
        let mut b = b"BHMD".to_vec();
        b.push(1);
        b.extend((keys.len() as u32).to_le_bytes());
        let q = |v: f32| (v * 256.0).round().clamp(0.0, 255.0) as u8;
        for k in keys {
            let s = &self.map[k];
            b.extend(k.to_le_bytes());
            b.push(s.len().min(255) as u8);
            for st in s.iter().take(255) {
                b.push(st.len().min(255) as u8);
                for p in st.iter().take(255) {
                    b.push(q(p[0]));
                    b.push(q(p[1]));
                }
            }
        }
        b
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_rejects_garbage() {
        let mut m = Medians::default();
        m.insert('一', vec![vec![[0.1, 0.5], [0.9, 0.5]]]);
        m.insert('十', vec![vec![[0.1, 0.5], [0.9, 0.5]], vec![[0.5, 0.1], [0.5, 0.9]]]);
        let back = Medians::from_bytes(&m.to_bytes()).unwrap();
        assert_eq!(back.len(), 2);
        let s = back.get('十').unwrap();
        assert_eq!(s.len(), 2);
        assert!((s[1][1][1] - 0.9).abs() < 0.01);
        assert!(Medians::from_bytes(b"nope").is_err());
        let mut cut = m.to_bytes();
        cut.truncate(cut.len() - 3);
        assert!(Medians::from_bytes(&cut).is_err());
    }
}
