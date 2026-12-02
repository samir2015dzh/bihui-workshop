//! OLE2 复合文档（CFB / MS-CFB）读取：头、DIFAT、FAT、迷你 FAT、目录项，按名字取根目录下的流。
//! 只读，不校验多余的东西；链断了、扇区越界时尽量读出能读的部分（同 POI 一样，最后交给 BIFF 解析去报错）。

use crate::model::Error;

const SIGNATURE: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
const MAX_REG_SECT: u32 = 0xFFFF_FFFA;
const NO_STREAM: u32 = 0xFFFF_FFFF;

pub(crate) struct Cfb<'a> {
    data: &'a [u8],
    shift: u32,
    mini_shift: u32,
    mini_cutoff: u32,
    fat: Vec<u32>,
    minifat: Vec<u32>,
    dir: Vec<DirEntry>,
    mini_stream: Vec<u8>,
}

#[derive(Debug, Clone)]
struct DirEntry {
    name: String,
    kind: u8,
    left: u32,
    right: u32,
    child: u32,
    start: u32,
    size: u64,
}

fn u16_at(b: &[u8], off: usize) -> u16 {
    b.get(off..off + 2)
        .map_or(0, |s| u16::from_le_bytes([s[0], s[1]]))
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    b.get(off..off + 4)
        .map_or(0, |s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

impl<'a> Cfb<'a> {
    pub(crate) fn open(data: &'a [u8]) -> Result<Cfb<'a>, Error> {
        if data.len() < 512 || data[..8] != SIGNATURE {
            return Err(Error::Format("不是 OLE2 复合文档".into()));
        }
        let shift = u16_at(data, 0x1E) as u32;
        let mini_shift = u16_at(data, 0x20) as u32;
        if !(7..=16).contains(&shift) || mini_shift >= shift {
            return Err(Error::Format(format!("复合文档扇区大小不对（2^{shift}）")));
        }
        let mut cfb = Cfb {
            data,
            shift,
            mini_shift,
            mini_cutoff: u32_at(data, 0x38),
            fat: Vec::new(),
            minifat: Vec::new(),
            dir: Vec::new(),
            mini_stream: Vec::new(),
        };
        let num_fat = u32_at(data, 0x2C) as usize;
        let first_dir = u32_at(data, 0x30);
        let first_minifat = u32_at(data, 0x3C);
        let first_difat = u32_at(data, 0x44);
        let num_difat = u32_at(data, 0x48) as usize;

        // DIFAT：头里 109 项，再接 DIFAT 扇区链（每个扇区最后一项是下一个 DIFAT 扇区）。
        let max_sec = cfb.sector_count();
        let mut difat: Vec<u32> = (0..109).map(|i| u32_at(data, 0x4C + 4 * i)).collect();
        let per = cfb.sector_size() / 4;
        let mut sec = first_difat;
        let mut seen_difat = std::collections::HashSet::new();
        let max_difat_steps = num_difat.saturating_add(1).min(max_sec);
        while sec <= MAX_REG_SECT && seen_difat.len() < max_difat_steps {
            if !seen_difat.insert(sec) {
                break;
            }
            let Some(s) = cfb.sector(sec) else { break };
            difat.extend((0..per - 1).map(|i| u32_at(s, 4 * i)));
            sec = u32_at(s, 4 * (per - 1));
        }
        let mut seen_fat = std::collections::HashSet::new();
        let fat_sectors: Vec<u32> = difat
            .into_iter()
            .filter(|&s| s <= MAX_REG_SECT && (s as usize) < max_sec && seen_fat.insert(s))
            .take(num_fat.max(1).min(max_sec))
            .collect();
        for s in fat_sectors {
            if let Some(b) = cfb.sector(s) {
                cfb.fat.extend((0..per).map(|i| u32_at(b, 4 * i)));
            }
        }

        // 目录
        let dir_bytes = cfb.read_chain(first_dir, None);
        for e in dir_bytes.as_chunks::<128>().0 {
            let name_len = (u16_at(e, 0x40) as usize).min(64);
            let units: Vec<u16> = (0..name_len / 2)
                .map(|i| u16_at(e, 2 * i))
                .take_while(|&c| c != 0)
                .collect();
            let size = if shift == 9 {
                u32_at(e, 0x78) as u64
            } else {
                u32_at(e, 0x78) as u64 | (u32_at(e, 0x7C) as u64) << 32
            };
            cfb.dir.push(DirEntry {
                name: String::from_utf16_lossy(&units),
                kind: e[0x42],
                left: u32_at(e, 0x44),
                right: u32_at(e, 0x48),
                child: u32_at(e, 0x4C),
                start: u32_at(e, 0x74),
                size,
            });
        }
        let Some(root) = cfb.dir.first().cloned() else {
            return Err(Error::Format("复合文档没有根目录".into()));
        };

        // 迷你 FAT 和迷你流（根目录项的数据）
        let mf = cfb.read_chain(first_minifat, None);
        cfb.minifat = (0..mf.len() / 4).map(|i| u32_at(&mf, 4 * i)).collect();
        cfb.mini_stream = cfb.read_chain(root.start, Some(root.size));
        Ok(cfb)
    }

    fn sector_size(&self) -> usize {
        1 << self.shift
    }

    fn sector_count(&self) -> usize {
        (self.data.len() >> self.shift).saturating_sub(1) + 1
    }

    /// 第 `id` 个扇区（文件末尾不满一个扇区时给出剩下的部分）。
    fn sector(&self, id: u32) -> Option<&'a [u8]> {
        let off = (id as usize + 1).checked_mul(self.sector_size())?;
        if off >= self.data.len() {
            return None;
        }
        Some(&self.data[off..(off + self.sector_size()).min(self.data.len())])
    }

    /// 顺着 FAT 链读；`size` 给出时截到这个长度。
    fn read_chain(&self, start: u32, size: Option<u64>) -> Vec<u8> {
        let mut out = Vec::new();
        let mut sec = start;
        let max_steps = self.sector_count();
        let mut visited = std::collections::HashSet::new();
        while sec <= MAX_REG_SECT && visited.len() < max_steps {
            if size.is_some_and(|s| out.len() as u64 >= s) {
                break;
            }
            if !visited.insert(sec) {
                break;
            }
            let Some(b) = self.sector(sec) else { break };
            out.extend_from_slice(b);
            sec = self.fat.get(sec as usize).copied().unwrap_or(NO_STREAM);
        }
        if let Some(s) = size {
            out.truncate(s.min(out.len() as u64) as usize);
        }
        out
    }

    fn read_mini_chain(&self, start: u32, size: u64) -> Vec<u8> {
        let ms = 1usize << self.mini_shift;
        let max_steps = (self.mini_stream.len() >> self.mini_shift).saturating_add(1);
        let mut out = Vec::new();
        let mut sec = start;
        let mut visited = std::collections::HashSet::new();
        while sec <= MAX_REG_SECT && visited.len() < max_steps && (out.len() as u64) < size {
            if !visited.insert(sec) {
                break;
            }
            let Some(off) = (sec as usize).checked_mul(ms) else { break };
            if off >= self.mini_stream.len() {
                break;
            }
            out.extend_from_slice(&self.mini_stream[off..(off + ms).min(self.mini_stream.len())]);
            sec = self.minifat.get(sec as usize).copied().unwrap_or(NO_STREAM);
        }
        out.truncate(size.min(out.len() as u64) as usize);
        out
    }

    /// 根目录下的直接子项名字（顺着红黑树的左右兄弟遍历）。
    fn root_children(&self) -> Vec<usize> {
        let mut out = Vec::new();
        let Some(root) = self.dir.first() else {
            return out;
        };
        let mut stack = vec![root.child];
        let mut seen = vec![false; self.dir.len()];
        while let Some(i) = stack.pop() {
            let Some(e) = self.dir.get(i as usize) else {
                continue;
            };
            if std::mem::replace(&mut seen[i as usize], true) {
                continue;
            }
            out.push(i as usize);
            stack.push(e.left);
            stack.push(e.right);
        }
        out
    }

    pub(crate) fn has_entry(&self, name: &str) -> bool {
        self.root_children()
            .into_iter()
            .any(|i| self.dir[i].name == name)
    }

    /// 根目录下名为 `name` 的流（名字区分大小写，同 POI `DirectoryNode.hasEntry`）。
    pub(crate) fn stream(&self, name: &str) -> Option<Vec<u8>> {
        let i = self
            .root_children()
            .into_iter()
            .find(|&i| self.dir[i].name == name && self.dir[i].kind == 2)?;
        let e = &self.dir[i];
        Some(if e.size < self.mini_cutoff as u64 {
            self.read_mini_chain(e.start, e.size)
        } else {
            self.read_chain(e.start, Some(e.size))
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    /// 测试用的最小 CFB 写出：每个流单独占扇区（或迷你扇区），只支持一层目录，DIFAT 只用头里的 109 项。
    pub(crate) fn build(streams: &[(&str, &[u8])], shift: u32) -> Vec<u8> {
        const END: u32 = 0xFFFF_FFFE;
        let ss = 1usize << shift;
        let cutoff = 4096usize;
        let mut sectors: Vec<Vec<u8>> = Vec::new();
        let mut fat: Vec<u32> = Vec::new();
        let put_chain = |bytes: &[u8], sectors: &mut Vec<Vec<u8>>, fat: &mut Vec<u32>| -> u32 {
            if bytes.is_empty() {
                return END;
            }
            let first = sectors.len() as u32;
            let n = bytes.len().div_ceil(ss);
            for k in 0..n {
                let mut s = bytes[k * ss..((k + 1) * ss).min(bytes.len())].to_vec();
                s.resize(ss, 0);
                sectors.push(s);
                fat.push(if k + 1 == n {
                    END
                } else {
                    first + k as u32 + 1
                });
            }
            first
        };
        // 迷你流
        let mut mini = Vec::new();
        let mut minifat: Vec<u32> = Vec::new();
        let mut entries = Vec::new();
        let mut big = Vec::new();
        for (name, data) in streams {
            if data.len() < cutoff {
                let first = (mini.len() / 64) as u32;
                let n = data.len().div_ceil(64).max(1);
                for k in 0..n {
                    let mut s =
                        data[(k * 64).min(data.len())..((k + 1) * 64).min(data.len())].to_vec();
                    s.resize(64, 0);
                    mini.extend(s);
                    minifat.push(if k + 1 == n {
                        END
                    } else {
                        first + k as u32 + 1
                    });
                }
                entries.push((name.to_string(), first, data.len()));
            } else {
                big.push(entries.len());
                entries.push((name.to_string(), 0, data.len()));
            }
        }
        for &i in &big {
            let data = streams[i].1;
            entries[i].1 = put_chain(data, &mut sectors, &mut fat);
        }
        let mini_start = put_chain(&mini, &mut sectors, &mut fat);
        let mf: Vec<u8> = minifat.iter().flat_map(|v| v.to_le_bytes()).collect();
        let minifat_start = put_chain(&mf, &mut sectors, &mut fat);
        // 目录：根 + 子项排成一条右链
        let mut dir = Vec::new();
        let mut dirent = |name: &str, kind: u8, child: u32, right: u32, start: u32, size: usize| {
            let mut e = vec![0u8; 128];
            let u: Vec<u16> = name.encode_utf16().chain([0]).collect();
            for (k, c) in u.iter().enumerate() {
                e[2 * k..2 * k + 2].copy_from_slice(&c.to_le_bytes());
            }
            e[0x40..0x42].copy_from_slice(&((u.len() * 2) as u16).to_le_bytes());
            e[0x42] = kind;
            e[0x44..0x48].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            e[0x48..0x4C].copy_from_slice(&right.to_le_bytes());
            e[0x4C..0x50].copy_from_slice(&child.to_le_bytes());
            e[0x74..0x78].copy_from_slice(&start.to_le_bytes());
            e[0x78..0x7C].copy_from_slice(&(size as u32).to_le_bytes());
            dir.extend(e);
        };
        let n = entries.len() as u32;
        dirent(
            "Root Entry",
            5,
            if n > 0 { 1 } else { 0xFFFF_FFFF },
            0xFFFF_FFFF,
            mini_start,
            mini.len(),
        );
        for (k, (name, start, size)) in entries.iter().enumerate() {
            let right = if (k as u32) + 1 < n {
                k as u32 + 2
            } else {
                0xFFFF_FFFF
            };
            dirent(name, 2, 0xFFFF_FFFF, right, *start, *size);
        }
        let dir_start = put_chain(&dir, &mut sectors, &mut fat);
        // FAT 扇区自己也要登记（标 0xFFFFFFFD）
        let per = ss / 4;
        let mut nfat = 1;
        while (sectors.len() + nfat) > nfat * per {
            nfat += 1;
        }
        let fat_first = sectors.len() as u32;
        fat.extend(std::iter::repeat_n(0xFFFF_FFFD, nfat));
        fat.resize(nfat * per, 0xFFFF_FFFF);
        for k in 0..nfat {
            sectors.push(
                fat[k * per..(k + 1) * per]
                    .iter()
                    .flat_map(|v| v.to_le_bytes())
                    .collect(),
            );
        }
        let mut h = vec![0u8; ss.max(512)];
        h[..8].copy_from_slice(&super::SIGNATURE);
        h[0x18..0x1A].copy_from_slice(&0x3Eu16.to_le_bytes());
        h[0x1A..0x1C].copy_from_slice(&(if shift == 9 { 3u16 } else { 4 }).to_le_bytes());
        h[0x1C..0x1E].copy_from_slice(&0xFFFEu16.to_le_bytes());
        h[0x1E..0x20].copy_from_slice(&(shift as u16).to_le_bytes());
        h[0x20..0x22].copy_from_slice(&6u16.to_le_bytes());
        h[0x2C..0x30].copy_from_slice(&(nfat as u32).to_le_bytes());
        h[0x30..0x34].copy_from_slice(&dir_start.to_le_bytes());
        h[0x38..0x3C].copy_from_slice(&(cutoff as u32).to_le_bytes());
        h[0x3C..0x40].copy_from_slice(&minifat_start.to_le_bytes());
        h[0x40..0x44].copy_from_slice(&(minifat.len().div_ceil(per) as u32).to_le_bytes());
        h[0x44..0x48].copy_from_slice(&0xFFFF_FFFEu32.to_le_bytes());
        for k in 0..109 {
            let v = if k < nfat {
                fat_first + k as u32
            } else {
                0xFFFF_FFFF
            };
            h[0x4C + 4 * k..0x50 + 4 * k].copy_from_slice(&v.to_le_bytes());
        }
        let mut out = h;
        for s in sectors {
            out.extend(s);
        }
        out
    }

    #[test]
    fn big_and_mini_streams_v3_v4() {
        let small: Vec<u8> = (0..300u32).map(|i| (i * 7) as u8).collect();
        let large: Vec<u8> = (0..20000u32).map(|i| (i * 13 + 1) as u8).collect();
        for shift in [9, 12] {
            let file = build(
                &[("Small", &small), ("Workbook", &large), ("Empty", &[])],
                shift,
            );
            let cfb = super::Cfb::open(&file).unwrap();
            assert_eq!(cfb.stream("Small").unwrap(), small);
            assert_eq!(cfb.stream("Workbook").unwrap(), large);
            assert_eq!(cfb.stream("Empty").unwrap(), Vec::<u8>::new());
            assert!(cfb.stream("workbook").is_none());
            assert!(cfb.has_entry("Small"));
        }
    }
}
