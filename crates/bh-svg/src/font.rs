//! 系统 TrueType 字体 → 字形轮廓，（JDK 21 内置 FreeType 字体栅格器）的
//! `Font.createGlyphVector(frc, text).getOutline(x, y)`。
//!
//! 标准轮廓不是直接按 `字体单位 × 字号 / unitsPerEm` 算的浮点数，而是 FreeType
//! 不做 hinting 加载字形的结果，有整数量化：
//! - `FT_Set_Char_Size(0, (int)(字号*64), 72, 72)` → `x_scale = FT_DivFix(字号64, unitsPerEm)`；
//! - 每个点 `FT_MulFix(字体单位, x_scale)`，得到 26.6 定点（1/64 像素）；
//! - 两个相邻控制点之间的隐含中点在 26.6 整数上算（C 的整数除法，向零取整）；
//! - `FT_Outline_Decompose` 出 moveTo/lineTo/conicTo，标准 转成 `float`（÷64，y 取反）；
//! - 每个轮廓结尾：最后一段不是曲线就补一条回到起点的直线，再加 close；
//! - 字形位置：`linearHoriAdvance = FT_MulDiv(advance, x_scale, 64)`（16.16），转 `float`
//!   ÷65536 后逐个 `float` 累加；字形轮廓再整体平移 `(float)(坐标 + 位置)`。
//!
//! 字体按名字找：`C:\Windows\Fonts` 和用户字体目录里所有 TTF/TTC/OTF 的 name 表
//! （族名 ID 1、全名 ID 4，任何语言），族名优先，族内取非粗非斜的那个。找不到时跟 标准
//! 一样退到逻辑字体 Dialog（中文 GBK 环境：Arial → SimSun → Wingdings → Symbol → SimSun-ExtB，
//! 逐字取第一个有这个字的）。

use std::collections::HashMap;
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// GeneralPath 的一段。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Seg {
    Move(f32, f32),
    Line(f32, f32),
    Quad(f32, f32, f32, f32),
    Cubic(f32, f32, f32, f32, f32, f32),
    Close,
}

// ---------------------------------------------------------------- FreeType 定点运算

fn mul_fix(a: i64, b: i64) -> i64 {
    let ab = (a as i128) * (b as i128);
    let r = (ab + 0x8000 - i128::from(ab < 0)) >> 16;
    r.clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

fn div_fix(a: i64, b: i64) -> i64 {
    let s = (a < 0) != (b < 0);
    let (a, b) = (a.unsigned_abs() as u128, b.unsigned_abs() as u128);
    let q = ((a << 16) + (b >> 1)).checked_div(b).unwrap_or(0x7FFF_FFFF);
    let q = q.min(i64::MAX as u128) as i64;
    if s {
        -q
    } else {
        q
    }
}

fn mul_div(a: i64, b: i64, c: i64) -> i64 {
    let s = ((a < 0) ^ (b < 0)) ^ (c < 0);
    let (a, b, c) = (a.unsigned_abs() as u128, b.unsigned_abs() as u128, c.unsigned_abs() as u128);
    let d = (a * b + (c >> 1)).checked_div(c).unwrap_or(0x7FFF_FFFF);
    let d = d.min(i64::MAX as u128) as i64;
    if s {
        -d
    } else {
        d
    }
}

// ---------------------------------------------------------------- 字体目录

#[derive(Clone, Debug)]
struct FaceInfo {
    path: PathBuf,
    index: u32,
    families: Vec<String>,
    full_names: Vec<String>,
    bold: bool,
    italic: bool,
}

fn read_u16(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*b.get(o)?, *b.get(o + 1)?]))
}

fn read_u32(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_be_bytes([*b.get(o)?, *b.get(o + 1)?, *b.get(o + 2)?, *b.get(o + 3)?]))
}

fn read_at(f: &mut std::fs::File, file_len: u64, off: u64, len: usize) -> Option<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    if len > 32 * 1024 * 1024 || off.checked_add(len as u64)? > file_len {
        return None;
    }
    f.seek(SeekFrom::Start(off)).ok()?;
    let mut v = vec![0u8; len];
    f.read_exact(&mut v).ok()?;
    Some(v)
}

/// 只读文件头、表目录、name/OS2/head 表，不把整个字体读进内存。
fn scan_file(path: &FsPath) -> Vec<FaceInfo> {
    let mut out = Vec::new();
    let Ok(mut f) = std::fs::File::open(path) else { return out };
    let Ok(meta) = f.metadata() else { return out };
    let file_len = meta.len();
    let Some(head) = read_at(&mut f, file_len, 0, 12) else { return out };
    let offsets: Vec<u32> = if &head[0..4] == b"ttcf" {
        let n = read_u32(&head, 8).unwrap_or(0).min(256) as usize;
        match read_at(&mut f, file_len, 12, n * 4) {
            Some(b) => (0..n).filter_map(|i| read_u32(&b, i * 4)).collect(),
            None => return out,
        }
    } else {
        vec![0]
    };
    for (index, off) in offsets.into_iter().enumerate() {
        let Some(h) = read_at(&mut f, file_len, off as u64, 12) else { continue };
        let num_tables = read_u16(&h, 4).unwrap_or(0) as usize;
        let Some(dir) = read_at(&mut f, file_len, off as u64 + 12, num_tables * 16) else { continue };
        let mut tables = HashMap::new();
        for t in 0..num_tables {
            let r = &dir[t * 16..t * 16 + 16];
            let tag = [r[0], r[1], r[2], r[3]];
            tables.insert(tag, (read_u32(r, 8).unwrap(), read_u32(r, 12).unwrap()));
        }
        let mut info = FaceInfo {
            path: path.to_path_buf(),
            index: index as u32,
            families: Vec::new(),
            full_names: Vec::new(),
            bold: false,
            italic: false,
        };
        if let Some(&(o, l)) = tables.get(b"name") {
            if let Some(name) = read_at(&mut f, file_len, o as u64, l as usize) {
                parse_names(&name, &mut info);
            }
        }
        let mut styled = false;
        if let Some(&(o, l)) = tables.get(b"OS/2") {
            if let Some(os2) = read_at(&mut f, file_len, o as u64, (l as usize).min(64)) {
                if let Some(fs) = read_u16(&os2, 62) {
                    info.italic = fs & 1 != 0;
                    info.bold = fs & 0x20 != 0;
                    styled = true;
                }
            }
        }
        if !styled {
            if let Some(&(o, _)) = tables.get(b"head") {
                if let Some(hd) = read_at(&mut f, file_len, o as u64, 54) {
                    let ms = read_u16(&hd, 44).unwrap_or(0);
                    info.bold = ms & 1 != 0;
                    info.italic = ms & 2 != 0;
                }
            }
        }
        if !info.families.is_empty() {
            out.push(info);
        }
    }
    out
}

fn parse_names(b: &[u8], info: &mut FaceInfo) {
    let count = read_u16(b, 2).unwrap_or(0) as usize;
    let storage = read_u16(b, 4).unwrap_or(0) as usize;
    for i in 0..count {
        let r = 6 + i * 12;
        let (Some(pid), Some(eid), Some(nid), Some(len), Some(off)) =
            (read_u16(b, r), read_u16(b, r + 2), read_u16(b, r + 6), read_u16(b, r + 8), read_u16(b, r + 10))
        else {
            break;
        };
        if nid != 1 && nid != 4 {
            continue;
        }
        let s = storage + off as usize;
        let Some(raw) = b.get(s..s + len as usize) else { continue };
        let text = if pid == 3 || pid == 0 {
            let u: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).collect();
            String::from_utf16_lossy(&u)
        } else if pid == 1 && eid == 0 {
            raw.iter().map(|&c| c as char).collect()
        } else {
            continue;
        };
        let text = text.to_lowercase();
        let list = if nid == 1 { &mut info.families } else { &mut info.full_names };
        if !text.is_empty() && !list.contains(&text) {
            list.push(text);
        }
    }
}

fn default_font_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    let win = std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Windows"));
    v.push(win.join("Fonts"));
    if let Some(l) = std::env::var_os("LOCALAPPDATA") {
        v.push(PathBuf::from(l).join("Microsoft").join("Windows").join("Fonts"));
    }
    v
}

/// 一个字体（一个 TTF，或 TTC 里的一个 face）。
#[derive(Clone)]
pub struct FontFace {
    data: Arc<Vec<u8>>,
    index: u32,
    pub path: PathBuf,
}

impl std::fmt::Debug for FontFace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "FontFace({}#{})", self.path.display(), self.index)
    }
}

/// 按名字找到的字体：普通字体是一个 face；逻辑字体（Dialog 等）是按顺序逐字回退的几个。
#[derive(Clone, Debug)]
pub struct ResolvedFont {
    pub slots: Vec<FontFace>,
}

/// 字体库：扫描目录建索引，按名字查找，缓存已读入的字体文件。
pub struct FontLibrary {
    faces: Vec<FaceInfo>,
    files: Mutex<HashMap<PathBuf, Arc<Vec<u8>>>>,
}

impl FontLibrary {
    pub fn new(dirs: &[PathBuf]) -> Self {
        let mut faces = Vec::new();
        for d in dirs {
            let Ok(rd) = std::fs::read_dir(d) else { continue };
            let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
            entries.sort();
            for p in entries {
                let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
                if matches!(ext.as_str(), "ttf" | "ttc" | "otf") {
                    faces.extend(scan_file(&p));
                }
            }
        }
        FontLibrary { faces, files: Mutex::new(HashMap::new()) }
    }

    /// 系统字体目录（进程内只扫一次）。
    pub fn system() -> &'static FontLibrary {
        static LIB: OnceLock<FontLibrary> = OnceLock::new();
        LIB.get_or_init(|| FontLibrary::new(&default_font_dirs()))
    }

    fn load(&self, info: &FaceInfo) -> Option<FontFace> {
        let mut files = self.files.lock().ok()?;
        let data = match files.get(&info.path) {
            Some(d) => d.clone(),
            None => {
                let d = Arc::new(std::fs::read(&info.path).ok()?);
                files.insert(info.path.clone(), d.clone());
                d
            }
        };
        ttf_parser::Face::parse(&data, info.index).ok()?;
        Some(FontFace { data, index: info.index, path: info.path.clone() })
    }

    /// 找物理字体：族名（族内取常规体），再找全名。
    pub fn find_physical(&self, name: &str) -> Option<FontFace> {
        let lower = name.to_lowercase();
        let fam: Vec<&FaceInfo> = self.faces.iter().filter(|f| f.families.contains(&lower)).collect();
        if !fam.is_empty() {
            let pick = fam.iter().find(|f| !f.bold && !f.italic).copied().unwrap_or(fam[0]);
            return self.load(pick);
        }
        let full = self.faces.iter().find(|f| f.full_names.contains(&lower))?;
        self.load(full)
    }

    /// `new Font(name, PLAIN, 1)` 对应的字体。
    pub fn resolve(&self, name: &str) -> Option<ResolvedFont> {
        let lower = name.to_lowercase();
        let logical = match lower.as_str() {
            "serif" => Some("Times New Roman"),
            "sansserif" | "dialog" => Some("Arial"),
            "monospaced" | "dialoginput" => Some("Courier New"),
            _ => None,
        };
        if logical.is_none() {
            if let Some(f) = self.find_physical(name) {
                // 这个字体里没有的字（英文字体写中文）换成宋体、微软雅黑，不写方框
                let more = ["SimSun", "Microsoft YaHei", "Arial", "Symbol"].iter().filter_map(|n| self.find_physical(n));
                return Some(ResolvedFont { slots: std::iter::once(f).chain(more).collect() });
            }
        }
        // 逻辑字体 / 找不到 → Dialog
        let first = logical.unwrap_or("Arial");
        let order: Vec<&str> = if lower == "monospaced" {
            vec!["SimSun", first, "Wingdings", "Symbol", "SimSun-ExtB"]
        } else {
            vec![first, "SimSun", "Wingdings", "Symbol", "SimSun-ExtB"]
        };
        let slots: Vec<FontFace> = order.iter().filter_map(|n| self.find_physical(n)).collect();
        if slots.is_empty() {
            None
        } else {
            Some(ResolvedFont { slots })
        }
    }
}

// ---------------------------------------------------------------- 字形加载（FreeType 无 hinting）

/// 26.6 定点的字形点和轮廓。
#[derive(Default, Debug, Clone)]
struct Outline {
    points: Vec<(i64, i64)>,
    on: Vec<bool>,
    ends: Vec<usize>,
}

struct GlyfTables<'a> {
    glyf: &'a [u8],
    loca: &'a [u8],
    long_loca: bool,
    num_glyphs: u16,
}

impl<'a> GlyfTables<'a> {
    fn glyph_data(&self, gid: u16) -> Option<&'a [u8]> {
        if gid >= self.num_glyphs {
            return None;
        }
        let i = gid as usize;
        let (a, b) = if self.long_loca {
            (read_u32(self.loca, i * 4)? as usize, read_u32(self.loca, i * 4 + 4)? as usize)
        } else {
            (read_u16(self.loca, i * 2)? as usize * 2, read_u16(self.loca, i * 2 + 2)? as usize * 2)
        };
        if b <= a {
            return Some(&[]);
        }
        self.glyf.get(a..b)
    }
}

const ARG_1_AND_2_ARE_WORDS: u16 = 0x0001;
const ARGS_ARE_XY_VALUES: u16 = 0x0002;
const WE_HAVE_A_SCALE: u16 = 0x0008;
const MORE_COMPONENTS: u16 = 0x0020;
const WE_HAVE_AN_X_AND_Y_SCALE: u16 = 0x0040;
const WE_HAVE_A_TWO_BY_TWO: u16 = 0x0080;
const USE_MY_METRICS: u16 = 0x0200;
const SCALED_COMPONENT_OFFSET: u16 = 0x0800;

fn hypot_fix(a: i64, b: i64) -> i64 {
    // FT_Hypot：这里只在少见的 SCALED_COMPONENT_OFFSET 分支用，按浮点近似
    ((a as f64).hypot(b as f64)).round() as i64
}

impl FontFace {
    fn face(&self) -> ttf_parser::Face<'_> {
        ttf_parser::Face::parse(&self.data, self.index).expect("已校验过的字体")
    }

    /// cmap 查字形号；没有就是 0（缺字框）。
    pub fn glyph_id(&self, c: char) -> u16 {
        let f = self.face();
        match f.glyph_index(c) {
            Some(g) if g.0 < f.number_of_glyphs() => g.0,
            _ => 0,
        }
    }

    pub fn has_glyph(&self, c: char) -> bool {
        self.face().glyph_index(c).is_some_and(|g| g.0 != 0)
    }

    pub fn units_per_em(&self) -> i64 {
        self.face().units_per_em() as i64
    }

    /// `ptsz64`：`(int)(max(字号, 1) * 64)`。
    fn ptsz64(size: f32) -> i64 {
        let s = (size as f64).abs();
        let s = if s < 1.0 { 1.0 } else { s };
        (s * 64.0) as i32 as i64
    }

    /// 内嵌点阵的尺寸（EBLC/bloc 的 ppemX, ppemY）。
    fn strikes(&self) -> Vec<(u8, u8)> {
        let f = self.face();
        let raw = f.raw_face();
        let Some(t) = raw
            .table(ttf_parser::Tag::from_bytes(b"EBLC"))
            .or_else(|| raw.table(ttf_parser::Tag::from_bytes(b"bloc")))
        else {
            return Vec::new();
        };
        let n = read_u32(t, 4).unwrap_or(0) as usize;
        (0..n.min(0x10000))
            .filter_map(|i| {
                let r = 8 + i * 48;
                Some((*t.get(r + 44)?, *t.get(r + 45)?))
            })
            .collect()
    }

    /// `x_scale`（16.16）。字号（四舍五入到整像素后）正好有内嵌点阵时，FreeType 的
    /// `tt_size_request` 会选中那个点阵（`FT_Match_Size` → `FT_Select_Metrics`），
    /// 缩放改用点阵的整数 ppem——宋体 13.5 号的轮廓、字宽都按 14 号算，就是这个原因。
    fn x_scale(&self, size: f32) -> i64 {
        let p64 = Self::ptsz64(size);
        let w = (p64 + 32) & !63;
        for (px, py) in self.strikes() {
            let (bx, by) = ((px as i64) << 6, (py as i64) << 6);
            if w == ((by + 32) & !63) && w == ((bx + 32) & !63) {
                return div_fix(bx, self.units_per_em());
            }
        }
        div_fix(p64, self.units_per_em())
    }

    /// 字形前进量。
    pub fn advance(&self, gid: u16, size: f32) -> f32 {
        if gid >= 0xFFFE {
            return 0.0;
        }
        let f = self.face();
        let adv = f.glyph_hor_advance(ttf_parser::GlyphId(gid)).unwrap_or(0) as i64;
        let lin = mul_div(adv, self.x_scale(size), 64);
        let advh = lin as f32 / 65536.0f32;
        advh * 1.0f32
    }

    /// 字形轮廓。
    pub fn glyph_outline(&self, gid: u16, size: f32) -> Vec<Seg> {
        if gid >= 0xFFFE {
            return Vec::new();
        }
        let f = self.face();
        let raw = f.raw_face();
        let tag = |t: &[u8; 4]| raw.table(ttf_parser::Tag::from_bytes(t));
        let (Some(glyf), Some(loca), Some(head)) = (tag(b"glyf"), tag(b"loca"), tag(b"head")) else {
            // CFF 轮廓（.otf）：直接用 ttf-parser 的三次曲线，按 26.6 量化
            return self.cff_outline(gid, size);
        };
        let t = GlyfTables {
            glyf,
            loca,
            long_loca: read_u16(head, 50).unwrap_or(0) != 0,
            num_glyphs: f.number_of_glyphs(),
        };
        let scale = self.x_scale(size);
        let mut ol = Outline::default();
        let mut pp1x = 0i64;
        self.load_glyph(&t, &f, gid, scale, &mut ol, &mut pp1x, 0);
        if pp1x != 0 {
            for p in &mut ol.points {
                p.0 -= pp1x;
            }
        }
        decompose(&ol)
    }

    #[allow(clippy::too_many_arguments)]
    fn load_glyph(&self, t: &GlyfTables, f: &ttf_parser::Face, gid: u16, scale: i64, ol: &mut Outline, pp1x: &mut i64, depth: u32) {
        if depth > 8 {
            return;
        }
        let Some(d) = t.glyph_data(gid) else { return };
        let lsb = f.glyph_hor_side_bearing(ttf_parser::GlyphId(gid)).unwrap_or(0) as i64;
        if d.len() < 10 {
            // 空字形（空格）：pp1.x = 0 - lsb
            *pp1x = mul_fix(-lsb, scale);
            return;
        }
        let n_contours = read_u16(d, 0).unwrap() as i16;
        let xmin = read_u16(d, 2).unwrap() as i16 as i64;
        *pp1x = mul_fix(xmin - lsb, scale);
        if n_contours >= 0 {
            simple_glyph(d, n_contours as usize, scale, ol);
            return;
        }
        // 复合字形
        let mut p = 10usize;
        loop {
            let Some(flags) = read_u16(d, p) else { return };
            let Some(sub) = read_u16(d, p + 2) else { return };
            p += 4;
            let (a1, a2): (i64, i64);
            if flags & ARG_1_AND_2_ARE_WORDS != 0 {
                let (x, y) = (read_u16(d, p).unwrap_or(0), read_u16(d, p + 2).unwrap_or(0));
                if flags & ARGS_ARE_XY_VALUES != 0 {
                    a1 = x as i16 as i64;
                    a2 = y as i16 as i64;
                } else {
                    a1 = x as i64;
                    a2 = y as i64;
                }
                p += 4;
            } else {
                let (x, y) = (*d.get(p).unwrap_or(&0), *d.get(p + 1).unwrap_or(&0));
                if flags & ARGS_ARE_XY_VALUES != 0 {
                    a1 = x as i8 as i64;
                    a2 = y as i8 as i64;
                } else {
                    a1 = x as i64;
                    a2 = y as i64;
                }
                p += 2;
            }
            let rd = |o: usize| read_u16(d, o).unwrap_or(0) as i16 as i64 * 4;
            let (mut xx, mut xy, mut yx, mut yy) = (0x10000i64, 0i64, 0i64, 0x10000i64);
            let mut have_scale = false;
            if flags & WE_HAVE_A_SCALE != 0 {
                xx = rd(p);
                yy = xx;
                p += 2;
                have_scale = true;
            } else if flags & WE_HAVE_AN_X_AND_Y_SCALE != 0 {
                xx = rd(p);
                yy = rd(p + 2);
                p += 4;
                have_scale = true;
            } else if flags & WE_HAVE_A_TWO_BY_TWO != 0 {
                xx = rd(p);
                yx = rd(p + 2);
                xy = rd(p + 4);
                yy = rd(p + 6);
                p += 8;
                have_scale = true;
            }
            let base = ol.points.len();
            let start_point = 0usize;
            let saved_pp1 = *pp1x;
            let mut comp_pp1 = 0i64;
            self.load_glyph(t, f, sub, scale, ol, &mut comp_pp1, depth + 1);
            *pp1x = if flags & USE_MY_METRICS != 0 { comp_pp1 } else { saved_pp1 };
            let n = ol.points.len();
            if n > base {
                if have_scale {
                    for pt in &mut ol.points[base..n] {
                        let (x, y) = *pt;
                        *pt = (mul_fix(x, xx) + mul_fix(y, xy), mul_fix(x, yx) + mul_fix(y, yy));
                    }
                }
                let (mut x, mut y);
                if flags & ARGS_ARE_XY_VALUES == 0 {
                    let k = a1 as usize + start_point;
                    let l = a2 as usize + base;
                    if k >= base || l >= n {
                        return;
                    }
                    x = ol.points[k].0 - ol.points[l].0;
                    y = ol.points[k].1 - ol.points[l].1;
                } else {
                    x = a1;
                    y = a2;
                    if x != 0 || y != 0 {
                        if have_scale && flags & SCALED_COMPONENT_OFFSET != 0 {
                            x = mul_fix(x, hypot_fix(xx, xy));
                            y = mul_fix(y, hypot_fix(yy, yx));
                        }
                        x = mul_fix(x, scale);
                        y = mul_fix(y, scale);
                    }
                }
                if x != 0 || y != 0 {
                    for pt in &mut ol.points[base..n] {
                        pt.0 += x;
                        pt.1 += y;
                    }
                }
            }
            if flags & MORE_COMPONENTS == 0 {
                break;
            }
        }
    }

    fn cff_outline(&self, gid: u16, size: f32) -> Vec<Seg> {
        struct B {
            segs: Vec<Seg>,
            k: f64,
        }
        impl B {
            fn q(&self, v: f32) -> f32 {
                // 26.6 量化后转 float
                ((v as f64 * self.k).round() as i64) as f32 / 64.0
            }
        }
        impl ttf_parser::OutlineBuilder for B {
            fn move_to(&mut self, x: f32, y: f32) {
                if !self.segs.is_empty() {
                    self.segs.push(Seg::Close);
                }
                self.segs.push(Seg::Move(self.q(x), -self.q(y)));
            }
            fn line_to(&mut self, x: f32, y: f32) {
                self.segs.push(Seg::Line(self.q(x), -self.q(y)));
            }
            fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
                self.segs.push(Seg::Quad(self.q(x1), -self.q(y1), self.q(x), -self.q(y)));
            }
            fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
                self.segs.push(Seg::Cubic(self.q(x1), -self.q(y1), self.q(x2), -self.q(y2), self.q(x), -self.q(y)));
            }
            fn close(&mut self) {}
        }
        let f = self.face();
        let mut b = B { segs: Vec::new(), k: Self::ptsz64(size) as f64 / (f.units_per_em().max(1)) as f64 };
        f.outline_glyph(ttf_parser::GlyphId(gid), &mut b);
        if !b.segs.is_empty() {
            b.segs.push(Seg::Close);
        }
        b.segs
    }
}

fn simple_glyph(d: &[u8], n_contours: usize, scale: i64, ol: &mut Outline) {
    let mut p = 10usize;
    let mut ends = Vec::with_capacity(n_contours);
    for _ in 0..n_contours {
        let Some(e) = read_u16(d, p) else { return };
        ends.push(e as usize);
        p += 2;
    }
    let n_points = ends.last().map(|e| e + 1).unwrap_or(0);
    let Some(ilen) = read_u16(d, p) else { return };
    p += 2 + ilen as usize;
    let mut flags = Vec::with_capacity(n_points);
    while flags.len() < n_points {
        let Some(&fl) = d.get(p) else { return };
        p += 1;
        flags.push(fl);
        if fl & 8 != 0 {
            let Some(&rep) = d.get(p) else { return };
            p += 1;
            for _ in 0..rep {
                flags.push(fl);
            }
        }
    }
    flags.truncate(n_points);
    let mut xs = Vec::with_capacity(n_points);
    let mut v = 0i64;
    for &fl in &flags {
        if fl & 2 != 0 {
            let Some(&b) = d.get(p) else { return };
            p += 1;
            v += if fl & 0x10 != 0 { b as i64 } else { -(b as i64) };
        } else if fl & 0x10 == 0 {
            let Some(w) = read_u16(d, p) else { return };
            p += 2;
            v += w as i16 as i64;
        }
        xs.push(v);
    }
    let mut ys = Vec::with_capacity(n_points);
    v = 0;
    for &fl in &flags {
        if fl & 4 != 0 {
            let Some(&b) = d.get(p) else { return };
            p += 1;
            v += if fl & 0x20 != 0 { b as i64 } else { -(b as i64) };
        } else if fl & 0x20 == 0 {
            let Some(w) = read_u16(d, p) else { return };
            p += 2;
            v += w as i16 as i64;
        }
        ys.push(v);
    }
    let base = ol.points.len();
    for i in 0..n_points {
        ol.points.push((mul_fix(xs[i], scale), mul_fix(ys[i], scale)));
        ol.on.push(flags[i] & 1 != 0);
    }
    for e in ends {
        ol.ends.push(base + e);
    }
}

/// `FT_Outline_Decompose` + JDK `addToGP`（坐标 ÷64 转 float，y 取反）。
fn decompose(ol: &Outline) -> Vec<Seg> {
    let cv = |p: (i64, i64)| (p.0 as f32 / 64.0f32, -(p.1 as f32 / 64.0f32));
    let mut segs: Vec<Seg> = Vec::new();
    let mut first = 0usize;
    for &last in &ol.ends {
        if last < first || last >= ol.points.len() {
            break;
        }
        let pts = &ol.points;
        let mut v_start = pts[first];
        let v_last = pts[last];
        let mut limit = last as isize;
        let mut point = first as isize;
        if !ol.on[first] {
            if ol.on[last] {
                // 起点是控制点、终点在曲线上：从终点开始
                v_start = v_last;
                limit -= 1;
            } else {
                v_start = ((v_start.0 + v_last.0) / 2, (v_start.1 + v_last.1) / 2);
            }
            point -= 1;
        }
        if !segs.is_empty() {
            segs.push(Seg::Close);
        }
        let s = cv(v_start);
        segs.push(Seg::Move(s.0, s.1));
        let mut closed_by_conic = false;
        'outer: while point < limit {
            point += 1;
            let i = point as usize;
            if ol.on[i] {
                let p = cv(pts[i]);
                segs.push(Seg::Line(p.0, p.1));
                continue;
            }
            let mut v_control = pts[i];
            loop {
                if point < limit {
                    point += 1;
                    let j = point as usize;
                    let vec = pts[j];
                    if ol.on[j] {
                        let c = cv(v_control);
                        let e = cv(vec);
                        segs.push(Seg::Quad(c.0, c.1, e.0, e.1));
                        continue 'outer;
                    }
                    let mid = ((v_control.0 + vec.0) / 2, (v_control.1 + vec.1) / 2);
                    let c = cv(v_control);
                    let e = cv(mid);
                    segs.push(Seg::Quad(c.0, c.1, e.0, e.1));
                    v_control = vec;
                    continue;
                }
                let c = cv(v_control);
                let e = cv(v_start);
                segs.push(Seg::Quad(c.0, c.1, e.0, e.1));
                closed_by_conic = true;
                break 'outer;
            }
        }
        if !closed_by_conic {
            let e = cv(v_start);
            segs.push(Seg::Line(e.0, e.1));
        }
        first = last + 1;
    }
    if !segs.is_empty() {
        segs.push(Seg::Close);
    }
    segs
}

// ---------------------------------------------------------------- GlyphVector

/// `Font.createGlyphVector(frc, text)` 的结果：每个 UTF-16 单元一个字形。
#[derive(Clone, Debug)]
pub struct GlyphRun {
    /// (所用字体在 slots 里的序号, 字形号)；0xFFFF 是不可见字形（代理对的后半）。
    pub glyphs: Vec<(usize, u16)>,
    /// 每个字形的 x 位置，最后多一个是总宽度。
    pub positions: Vec<f32>,
}

impl ResolvedFont {
    pub fn layout(&self, text: &str, size: f32) -> GlyphRun {
        let mut glyphs = Vec::new();
        for c in text.chars() {
            let slot = if self.slots.len() == 1 {
                0
            } else {
                self.slots.iter().position(|f| f.has_glyph(c)).unwrap_or(0)
            };
            glyphs.push((slot, self.slots[slot].glyph_id(c)));
            if c.len_utf16() == 2 {
                glyphs.push((slot, 0xFFFF));
            }
        }
        let mut positions = Vec::with_capacity(glyphs.len() + 1);
        let mut x = 0.0f32;
        for &(s, g) in &glyphs {
            positions.push(x);
            x += self.slots[s].advance(g, size) + 0.0f32;
        }
        positions.push(x);
        GlyphRun { glyphs, positions }
    }

    /// `getLogicalBounds().getWidth()`
    pub fn logical_width(run: &GlyphRun) -> f64 {
        *run.positions.last().unwrap_or(&0.0) as f64
    }

    /// 所有字形轮廓拼成一条 GeneralPath。
    pub fn outline(&self, run: &GlyphRun, size: f32, x: f32, y: f32) -> Vec<Seg> {
        let mut out = Vec::new();
        for (i, &(s, g)) in run.glyphs.iter().enumerate() {
            let px = x + run.positions[i];
            let py = y + 0.0f32;
            let segs = self.slots[s].glyph_outline(g, size);
            let tr = |vx: f32, vy: f32| -> (f32, f32) {
                if px != 0.0 || py != 0.0 {
                    (((vx as f64) + px as f64) as f32, ((vy as f64) + py as f64) as f32)
                } else {
                    (vx, vy)
                }
            };
            for sg in segs {
                out.push(match sg {
                    Seg::Move(a, b) => {
                        let p = tr(a, b);
                        Seg::Move(p.0, p.1)
                    }
                    Seg::Line(a, b) => {
                        let p = tr(a, b);
                        Seg::Line(p.0, p.1)
                    }
                    Seg::Quad(a, b, c, d) => {
                        let p = tr(a, b);
                        let q = tr(c, d);
                        Seg::Quad(p.0, p.1, q.0, q.1)
                    }
                    Seg::Cubic(a, b, c, d, e, f) => {
                        let p = tr(a, b);
                        let q = tr(c, d);
                        let r = tr(e, f);
                        Seg::Cubic(p.0, p.1, q.0, q.1, r.0, r.1)
                    }
                    Seg::Close => Seg::Close,
                });
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_point() {
        assert_eq!(mul_fix(3, 0x8000), 2);
        assert_eq!(mul_fix(-3, 0x8000), -2);
        assert_eq!(div_fix(1024, 2048), 0x8000);
        assert_eq!(mul_div(1300, 32768, 64), 665600);
    }
}
