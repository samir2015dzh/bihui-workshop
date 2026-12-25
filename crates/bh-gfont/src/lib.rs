//! 笔绘工坊 `.gfont` 单线手写字体读取、写出与转换模块。
//!
//! 文件布局（大端字节序）：
//! 1. `i32` 版本号 `version`（支持 `0..=5`）。
//! 2. 文件头：`version >= 5` 时为 `i32` 长度 + TEA 密文（见 [`tea`]，密钥由运行时注入），
//!    `version <= 4` 时明文字段直接紧随版本号之后。
//!    字段依次为 `UTF maker(e)`、`i32 字库类型`、`UTF 字体名`、`UTF 作者`、`UTF 说明(c)`、
//!    `i32 设计字号`、`i32 字形数`，`version >= 2` 附加 `UTF n`，`version >= 4` 附加 `UTF o`。
//! 3. `i32` 预览字形数，随后依次存放预览字形（最多 30 个）。
//! 4. 其余字节为 ZIP 归档（`glyph_count != 0` 时存在）：每个条目对应一个无加密字形，
//!    条目名在 `version < 3` 时为字符本身，`version >= 3` 时为 UTF-16 码点的十进制数字。
//!
//! 单个字形：`u16` 码元、`i32` 坐标数 `n`、`n` 个 `f32`（x, y 交替）、`i32` 类型数 `m`、
//! `m` 个 `u8` 点类型（`0` 抬笔移动到，`1` 落笔画到）。

pub mod craft;
pub mod derived;
pub mod learn;
pub mod order;
pub mod shp;
pub mod tea;
mod javaio;

use std::collections::HashMap;
use std::io::{Cursor, Read, Write};
use std::path::Path;

use javaio::{Reader, Writer};

/// 默认出品方字段值。
pub const DEFAULT_MAKER: &str = "bihui";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("读文件失败：{0}")]
    Io(#[from] std::io::Error),
    #[error("文件在偏移 {0} 处提前结束")]
    Truncated(usize),
    #[error("偏移 {0} 处的长度不合法：{1}")]
    BadLength(usize, i32),
    #[error("偏移 {0} 处的字符串不是合法的改良 UTF-8")]
    BadUtf(usize),
    #[error("不支持的字体版本 {0}（当前软件不支持此字体）")]
    UnsupportedVersion(i32),
    #[error("打开或写出加密 v5 字库需要提供 16 字节密钥：请设置环境变量 BIHUI_GFONT_KEY 或在配置目录放置 gfont.key")]
    MissingKey,
    #[error("文件头解密失败（请检查 BIHUI_GFONT_KEY 或 gfont.key 是否正确）")]
    Decrypt,
    #[error("字形 zip 打不开：{0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("zip 条目名不合法：{0:?}")]
    BadEntryName(String),
    #[error("字体数据不合法：{0}")]
    InvalidFont(String),
}

/// 字库分类（按序号存储）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontKind {
    Chinese2500,
    English,
    Chinese3500,
    None,
    Other,
}

impl FontKind {
    fn from_ordinal(n: i32) -> Self {
        match n {
            0 => FontKind::Chinese2500,
            1 => FontKind::English,
            2 => FontKind::Chinese3500,
            3 => FontKind::None,
            _ => FontKind::Other,
        }
    }

    pub fn ordinal(self) -> i32 {
        self as i32
    }
}

/// 字体文件头元数据。
#[derive(Debug, Clone, PartialEq)]
pub struct Header {
    /// 文件格式版本号（`0..=5`）。
    pub version: i32,
    /// 出品方/来源标识（默认 `"bihui"`）。
    pub e: String,
    /// 字库分类。
    pub kind: FontKind,
    /// 字体名称。
    pub name: String,
    /// 作者名称。
    pub author: String,
    /// 字体备注/说明。
    pub c: String,
    /// 字号设计框尺寸（设计单位，> 0）。
    pub size: i32,
    /// 字形总数。
    pub glyph_count: i32,
    /// 扩展字段 1（`version >= 2`）。
    pub n: String,
    /// 扩展字段 2（`version >= 4`）。
    pub o: String,
}

/// 单个手写字形，坐标采用字体的设计单位。
#[derive(Debug, Clone, PartialEq)]
pub struct Glyph {
    /// 字符编码（UTF-16 码元）。
    pub ch: u16,
    /// 坐标点序列（x, y 交替）。
    pub coords: Vec<f32>,
    /// 点类型序列：0 表示抬笔移动到，1 表示落笔画到，其他值忽略。
    pub types: Vec<u8>,
}

impl Glyph {
    fn read(r: &mut Reader) -> Result<Glyph, Error> {
        let ch = r.u16()?;
        let at_n = r.pos();
        let n = r.len()?;
        let Some(coord_bytes) = n.checked_mul(4) else {
            return Err(Error::BadLength(at_n, i32::MAX));
        };
        if coord_bytes > r.remaining() {
            return Err(Error::Truncated(r.pos()));
        }
        let mut coords = Vec::with_capacity(n);
        for _ in 0..n {
            coords.push(r.f32()?);
        }
        let m = r.len()?;
        if m > r.remaining() {
            return Err(Error::Truncated(r.pos()));
        }
        let types = r.bytes(m)?.to_vec();
        Ok(Glyph { ch, coords, types })
    }

    /// 按笔画拆分成折线列表：类型 0 开启新笔画，类型 1 续画当前笔画。
    pub fn strokes(&self) -> Vec<Vec<(f32, f32)>> {
        let mut out: Vec<Vec<(f32, f32)>> = Vec::new();
        for (i, &t) in self.types.iter().enumerate() {
            let (Some(&x), Some(&y)) = (self.coords.get(2 * i), self.coords.get(2 * i + 1)) else {
                break;
            };
            match t {
                0 => out.push(vec![(x, y)]),
                1 => match out.last_mut() {
                    Some(s) => s.push((x, y)),
                    None => out.push(vec![(x, y)]),
                },
                _ => {}
            }
        }
        out
    }

    fn glyph_hash_term(&self) -> i64 {
        let mut hf: i32 = 1;
        for f in &self.coords {
            let bits = if f.is_nan() { 0x7fc0_0000 } else { f.to_bits() as i32 };
            hf = hf.wrapping_mul(31).wrapping_add(bits);
        }
        let mut hb: i32 = 1;
        for &b in &self.types {
            hb = hb.wrapping_mul(31).wrapping_add(b as i8 as i32);
        }
        (self.ch as i64).wrapping_add((hf as i64).wrapping_mul(7)).wrapping_add(hb as i64)
    }

    fn write(&self, w: &mut Writer) -> Result<(), Error> {
        let n = i32::try_from(self.coords.len()).map_err(|_| Error::BadLength(0, i32::MAX))?;
        let m = i32::try_from(self.types.len()).map_err(|_| Error::BadLength(0, i32::MAX))?;
        w.u16(self.ch);
        w.i32(n);
        for &c in &self.coords {
            w.f32(c);
        }
        w.i32(m);
        w.bytes(&self.types);
        Ok(())
    }

    fn byte_weight(&self) -> usize {
        self.coords.len().saturating_mul(4).saturating_add(self.types.len())
    }
}

/// 已打开的手写字体对象。
pub struct GFont {
    pub header: Header,
    /// 内置预览字形，按字符索引；读取字形时优先命中。
    previews: HashMap<u16, Glyph>,
    preview_order: Vec<u16>,
    zip: Option<zip::ZipArchive<Cursor<Vec<u8>>>>,
    /// ZIP 条目表：(条目索引, UTF-16 码元)。
    entries: Vec<(usize, u16)>,
    by_char: HashMap<u16, usize>,
    /// 已解压的真字形缓存。
    real_cache: HashMap<u16, Glyph>,
    /// 派生字形缓存。
    pub(crate) derived_cache: HashMap<u16, Glyph>,
}

impl std::fmt::Debug for GFont {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GFont")
            .field("header", &self.header)
            .field("previews", &self.previews.len())
            .field("entries", &self.entries.len())
            .finish()
    }
}

const MAX_HEADER_CIPHER_LEN: usize = 1024 * 1024;
const MAX_GLYPH_ENTRY_BYTES: u64 = 16 * 1024 * 1024;

impl GFont {
    /// 打开 `.gfont` 文件（若为加密 v5，则自动从运行时环境/本地密钥文件读取密钥）。
    pub fn open(path: impl AsRef<Path>) -> Result<GFont, Error> {
        let key = tea::load_runtime_key();
        GFont::from_bytes_with_key(std::fs::read(path)?, key.as_ref())
    }

    /// 使用指定可选密钥打开 `.gfont` 文件。
    pub fn open_with_key(path: impl AsRef<Path>, key: Option<&[u8; 16]>) -> Result<GFont, Error> {
        GFont::from_bytes_with_key(std::fs::read(path)?, key)
    }

    /// 仅读取文件头与内置预览字形（跳过末尾体积较大的字形 ZIP），用于字体选择器快速预览。
    pub fn read_header_and_previews(path: impl AsRef<Path>, max_glyphs: usize) -> Result<(Header, Vec<Glyph>), Error> {
        let key = tea::load_runtime_key();
        Self::read_header_and_previews_with_key(path, max_glyphs, key.as_ref())
    }

    /// 使用指定可选密钥读取文件头与内置预览字形。
    pub fn read_header_and_previews_with_key(
        path: impl AsRef<Path>,
        max_glyphs: usize,
        key: Option<&[u8; 16]>,
    ) -> Result<(Header, Vec<Glyph>), Error> {
        let p = path.as_ref();
        let mut prefix = Vec::with_capacity(64 * 1024);
        std::fs::File::open(p)?.take(256 * 1024).read_to_end(&mut prefix)?;
        match Self::parse_header_and_previews(&prefix, max_glyphs, key) {
            Ok(res) => Ok(res),
            Err(Error::Truncated(_)) if prefix.len() >= 256 * 1024 => {
                let mut full = Vec::new();
                std::fs::File::open(p)?.take(8 * 1024 * 1024).read_to_end(&mut full)?;
                Self::parse_header_and_previews(&full, max_glyphs, key)
            }
            Err(e) => Err(e),
        }
    }

    fn parse_header_and_previews(
        data: &[u8],
        max_glyphs: usize,
        key: Option<&[u8; 16]>,
    ) -> Result<(Header, Vec<Glyph>), Error> {
        let mut r = Reader::new(data);
        let version = r.i32()?;
        if version == 0 {
            return parse_legacy_header_and_previews(data, max_glyphs, false);
        }
        if !(1..=5).contains(&version) {
            return Err(Error::UnsupportedVersion(version));
        }
        let standard = (|| -> Result<(Header, Vec<Glyph>), Error> {
            let header = if version >= 5 {
                let at_len = r.pos();
                let len = r.len()?;
                if len > MAX_HEADER_CIPHER_LEN {
                    return Err(Error::BadLength(at_len, i32::try_from(len).unwrap_or(i32::MAX)));
                }
                let cipher = r.bytes(len)?;
                let k = key.ok_or(Error::MissingKey)?;
                let plain = tea::decrypt(cipher, k).ok_or(Error::Decrypt)?;
                read_fields(&mut Reader::new(&plain), version)?
            } else {
                read_fields(&mut r, version)?
            };
            let count = (r.i32()?.max(0) as usize).min(max_glyphs);
            let mut previews = Vec::with_capacity(count.min(r.remaining() / 10));
            for _ in 0..count {
                previews.push(Glyph::read(&mut r)?);
            }
            Ok((header, previews))
        })();
        match standard {
            Ok(ok) => Ok(ok),
            Err(e) if version == 1 => match parse_legacy_header_and_previews(data, max_glyphs, true) {
                Ok(ok) => Ok(ok),
                Err(leg_err @ Error::Truncated(_)) => Err(leg_err),
                Err(_) => Err(e),
            },
            Err(e) => Err(e),
        }
    }

    /// 从字节缓冲解析 `.gfont`（若为加密 v5，则自动读取运行时密钥）。
    pub fn from_bytes(data: Vec<u8>) -> Result<GFont, Error> {
        let key = tea::load_runtime_key();
        Self::from_bytes_with_key(data, key.as_ref())
    }

    /// 使用指定可选密钥从字节缓冲解析 `.gfont`。
    pub fn from_bytes_with_key(data: Vec<u8>, key: Option<&[u8; 16]>) -> Result<GFont, Error> {
        let mut r = Reader::new(&data);
        let version = r.i32()?;
        if version == 0 {
            return from_legacy_bytes(data);
        }
        if !(1..=5).contains(&version) {
            return Err(Error::UnsupportedVersion(version));
        }
        let standard = (|| -> Result<GFont, Error> {
            let header = if version >= 5 {
                let at_len = r.pos();
                let len = r.len()?;
                if len > MAX_HEADER_CIPHER_LEN {
                    return Err(Error::BadLength(at_len, i32::try_from(len).unwrap_or(i32::MAX)));
                }
                let cipher = r.bytes(len)?;
                let k = key.ok_or(Error::MissingKey)?;
                let plain = tea::decrypt(cipher, k).ok_or(Error::Decrypt)?;
                read_fields(&mut Reader::new(&plain), version)?
            } else {
                read_fields(&mut r, version)?
            };

            let count = r.i32()?.max(0) as usize;
            let cap = count.min(r.remaining() / 10);
            let mut previews = HashMap::with_capacity(cap);
            let mut preview_order = Vec::with_capacity(cap);
            for _ in 0..count {
                let g = Glyph::read(&mut r)?;
                preview_order.push(g.ch);
                previews.insert(g.ch, g);
            }

            let (zip, entries) = if header.glyph_count != 0 {
                let start = r.pos();
                let mut z = zip::ZipArchive::new(Cursor::new(data[start..].to_vec()))?;
                let mut entries = Vec::with_capacity(z.len());
                for i in 0..z.len() {
                    let f = z.by_index_raw(i)?;
                    let name = String::from_utf8_lossy(f.name_raw()).into_owned();
                    let ch = if version < 3 {
                        name.encode_utf16().next().ok_or_else(|| Error::BadEntryName(name.clone()))?
                    } else {
                        name.trim().parse::<i32>().map_err(|_| Error::BadEntryName(name.clone()))? as u16
                    };
                    entries.push((i, ch));
                }
                (Some(z), entries)
            } else {
                (None, Vec::new())
            };
            let mut by_char = HashMap::with_capacity(entries.len());
            for &(i, ch) in &entries {
                by_char.entry(ch).or_insert(i);
            }
            Ok(GFont {
                header,
                previews,
                preview_order,
                zip,
                entries,
                by_char,
                real_cache: HashMap::new(),
                derived_cache: HashMap::new(),
            })
        })();
        match standard {
            Ok(gf) => Ok(gf),
            Err(e) if version == 1 => from_legacy_bytes(data).or(Err(e)),
            Err(e) => Err(e),
        }
    }

    /// 将当前打开的字体重新序列化为现代 `.gfont` 字节流（已配置运行时密钥时写加密 v5，否则写无加密 v4）。
    pub fn to_gfont_bytes(&mut self) -> Result<Vec<u8>, Error> {
        let glyphs = self.glyphs()?;
        let mut hdr = self.header.clone();
        if hdr.e.is_empty() {
            hdr.e = DEFAULT_MAKER.into();
        }
        hdr.glyph_count = glyphs.len() as i32;
        write_gfont(&hdr, &glyphs)
    }

    /// 将当前打开的字体序列化为使用指定密钥加密的 v5 `.gfont` 字节流。
    pub fn to_v5_bytes_with_key(&mut self, key: &[u8; 16]) -> Result<Vec<u8>, Error> {
        let glyphs = self.glyphs()?;
        let mut hdr = self.header.clone();
        hdr.version = 5;
        if hdr.e.is_empty() {
            hdr.e = DEFAULT_MAKER.into();
        }
        hdr.glyph_count = glyphs.len() as i32;
        write_v5_with_key(&hdr, &glyphs, key)
    }

    /// ZIP 中的字形数量。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 预览字形的字符列表，按文件内顺序返回。
    pub fn preview_chars(&self) -> &[u16] {
        &self.preview_order
    }

    /// 字库中是否包含该字符的原始字形。
    pub fn real_has(&self, ch: u16) -> bool {
        self.by_char.contains_key(&ch)
    }

    /// 能否利用字库已有字形派生出 `ch`。
    pub fn can_derive(&self, ch: u16) -> bool {
        derived::can(self, ch)
    }

    /// 字库是否支持该字符（原始字形或可派生）。
    pub fn has(&self, ch: u16) -> bool {
        self.real_has(ch) || self.can_derive(ch)
    }

    /// 迭代字库中的全部字符码元（按 ZIP 条目顺序）。
    pub fn chars(&self) -> impl Iterator<Item = u16> + '_ {
        self.entries.iter().map(|&(_, c)| c)
    }

    /// 只取字体文件中的原始字形，不触发派生。
    pub fn real_glyph(&mut self, ch: u16) -> Result<Option<Glyph>, Error> {
        let Some(&idx) = self.by_char.get(&ch) else {
            return Ok(None);
        };
        if let Some(g) = self.previews.get(&ch) {
            return Ok(Some(g.clone()));
        }
        if let Some(g) = self.real_cache.get(&ch) {
            return Ok(Some(g.clone()));
        }
        let g = self.read_entry(idx)?;
        self.real_cache.insert(ch, g.clone());
        Ok(Some(g))
    }

    /// 取字形：优先返回原始字形（预览区或 ZIP 条目），缺失时尝试规则派生。
    pub fn glyph(&mut self, ch: u16) -> Result<Option<Glyph>, Error> {
        if self.real_has(ch) {
            self.real_glyph(ch)
        } else {
            Ok(derived::glyph(self, ch))
        }
    }

    fn read_entry(&mut self, idx: usize) -> Result<Glyph, Error> {
        let z = self.zip.as_mut().expect("有条目就有 zip");
        let f = z.by_index(idx)?;
        let mut buf = Vec::with_capacity(f.size().min(64 * 1024) as usize);
        f.take(MAX_GLYPH_ENTRY_BYTES + 1).read_to_end(&mut buf)?;
        if buf.len() as u64 > MAX_GLYPH_ENTRY_BYTES {
            return Err(Error::BadLength(0, i32::MAX));
        }
        Glyph::read(&mut Reader::new(&buf))
    }

    /// 按 ZIP 条目顺序取出全部字形。
    pub fn glyphs(&mut self) -> Result<Vec<Glyph>, Error> {
        let order: Vec<(usize, u16)> = self.entries.clone();
        let mut out = Vec::with_capacity(order.len());
        for (idx, ch) in order {
            match self.previews.get(&ch) {
                Some(g) => out.push(g.clone()),
                None => out.push(self.read_entry(idx)?),
            }
        }
        Ok(out)
    }

    /// 计算全部字形的确定性校验和（用于回归验证）。
    pub fn glyph_checksum(&mut self) -> Result<(usize, i64), Error> {
        let glyphs = self.glyphs()?;
        let mut sum: i64 = 0;
        for g in &glyphs {
            sum = sum.wrapping_mul(31).wrapping_add(g.glyph_hash_term());
        }
        Ok((glyphs.len(), sum))
    }
}

fn read_fields(r: &mut Reader, version: i32) -> Result<Header, Error> {
    let e = r.utf()?;
    let kind = FontKind::from_ordinal(r.i32()?);
    let name = r.utf()?;
    let author = r.utf()?;
    let c = r.utf()?;
    let at_sz = r.pos();
    let size = r.i32()?;
    if size <= 0 {
        return Err(Error::BadLength(at_sz, size));
    }
    let glyph_count = r.i32()?;
    let n = if version >= 2 { r.utf()? } else { String::new() };
    let o = if version >= 4 { r.utf()? } else { String::new() };
    Ok(Header { version, e, kind, name, author, c, size, glyph_count, n, o })
}

fn write_fields(w: &mut Writer, header: &Header) -> Result<(), Error> {
    if header.size <= 0 {
        return Err(Error::InvalidFont(format!("字号框尺寸必须 > 0，当前为 {}", header.size)));
    }
    w.utf(&header.e)?;
    w.i32(header.kind.ordinal());
    w.utf(&header.name)?;
    w.utf(&header.author)?;
    w.utf(&header.c)?;
    w.i32(header.size);
    w.i32(header.glyph_count);
    w.utf(&header.n)?;
    w.utf(&header.o)?;
    Ok(())
}

/// 将 `Header` 与字形列表序列化为开放的无加密 v4 `.gfont` 字节流，开箱可读写，无需外部密钥。
pub fn write_v4(header: &Header, glyphs: &[Glyph]) -> Result<Vec<u8>, Error> {
    write_body(header, glyphs, None)
}

/// 将 `Header` 与字形列表使用指定 16 字节密钥序列化为加密 v5 `.gfont` 字节流。
pub fn write_v5_with_key(header: &Header, glyphs: &[Glyph], key: &[u8; 16]) -> Result<Vec<u8>, Error> {
    write_body(header, glyphs, Some(key))
}

/// 序列化 `.gfont` 字节流：若运行时配置了密钥则写出加密 v5，否则写出开放无加密 v4。
pub fn write_gfont(header: &Header, glyphs: &[Glyph]) -> Result<Vec<u8>, Error> {
    let key = tea::load_runtime_key();
    write_body(header, glyphs, key.as_ref())
}

fn write_body(
    header: &Header,
    glyphs: &[Glyph],
    encrypt_key: Option<&[u8; 16]>,
) -> Result<Vec<u8>, Error> {
    if header.size <= 0 {
        return Err(Error::InvalidFont(format!("字号框尺寸必须 > 0，当前为 {}", header.size)));
    }
    let mut unique_glyphs: Vec<&Glyph> = Vec::with_capacity(glyphs.len());
    let mut seen_ch: HashMap<u16, usize> = HashMap::with_capacity(glyphs.len());
    for g in glyphs {
        if let Some(&idx) = seen_ch.get(&g.ch) {
            unique_glyphs[idx] = g;
        } else {
            seen_ch.insert(g.ch, unique_glyphs.len());
            unique_glyphs.push(g);
        }
    }

    let mut hdr = header.clone();
    hdr.version = if encrypt_key.is_some() { 5 } else { 4 };
    if hdr.e.is_empty() {
        hdr.e = DEFAULT_MAKER.into();
    }
    hdr.glyph_count = i32::try_from(unique_glyphs.len()).map_err(|_| Error::BadLength(0, i32::MAX))?;

    let mut ranked: Vec<usize> = (0..unique_glyphs.len()).collect();
    ranked.sort_by(|&a, &b| {
        unique_glyphs[b]
            .byte_weight()
            .cmp(&unique_glyphs[a].byte_weight())
            .then_with(|| a.cmp(&b))
    });
    let previews: Vec<&Glyph> = ranked.iter().take(PREVIEWS).map(|&i| unique_glyphs[i]).collect();
    let mut zip = Vec::new();
    if !unique_glyphs.is_empty() {
        let mut zip_buf = Cursor::new(Vec::with_capacity(unique_glyphs.len() * 48));
        {
            let mut zw = zip::ZipWriter::new(&mut zip_buf);
            for g in &unique_glyphs {
                add_entry(&mut zw, g)?;
            }
            zw.finish()?;
        }
        zip = zip_buf.into_inner();
    }
    assemble(&hdr, &previews, &zip, encrypt_key)
}

/// 文件头后面放几个预览字形（体积最大的那些）。
const PREVIEWS: usize = 30;

/// 往 zip 里加一个字形，条目名是十进制码点。
fn add_entry(zw: &mut zip::ZipWriter<&mut Cursor<Vec<u8>>>, g: &Glyph) -> Result<(), Error> {
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    zw.start_file(g.ch.to_string(), opts)?;
    let mut gw = Writer::with_capacity(10 + g.coords.len() * 4 + g.types.len());
    g.write(&mut gw)?;
    zw.write_all(&gw.into_bytes())?;
    Ok(())
}

/// 拼成整个文件：版本号、文件头（有密钥时加密成 v5，否则是明文 v4）、预览字形、zip。
fn assemble(hdr: &Header, previews: &[&Glyph], zip: &[u8], key: Option<&[u8; 16]>) -> Result<Vec<u8>, Error> {
    let mut plain_w = Writer::with_capacity(128);
    write_fields(&mut plain_w, hdr)?;
    let plain = plain_w.into_bytes();
    let mut out = Writer::with_capacity(plain.len() + zip.len() + 16 * 1024);
    if let Some(key) = key {
        let cipher = tea::encrypt(&plain, key);
        out.i32(5);
        out.i32(i32::try_from(cipher.len()).map_err(|_| Error::BadLength(4, i32::MAX))?);
        out.bytes(&cipher);
    } else {
        out.i32(4);
        out.bytes(&plain);
    }
    out.i32(previews.len() as i32);
    for g in previews {
        g.write(&mut out)?;
    }
    out.bytes(zip);
    Ok(out.into_bytes())
}

/// 只换（`Some`）或删（`None`）一个字，别的字形的压缩数据原样搬过去：几千字的字库不用全部解开再压一遍。
/// 出来的文件和全部重写的一样（换掉的字排到最后）。返回新文件和字数。
///
/// `header` 按字数给出新文件头。原文件不是同样规格的（版本、作者、字号框不同，或有重复、坏的条目）返回
/// `None`，由调用方走全部重写。
pub fn replace_glyph(data: Vec<u8>, ch: u16, glyph: Option<&Glyph>, header: impl Fn(usize) -> Header) -> Result<Option<(Vec<u8>, usize)>, Error> {
    let key = tea::load_runtime_key();
    let version = if key.is_some() { 5 } else { 4 };
    let mut f = GFont::from_bytes_with_key(data, key.as_ref())?;
    let want = header(f.len());
    let same = (f.header.version, &f.header.author, f.header.size) == (version, &want.author, want.size);
    if !same || f.by_char.len() != f.entries.len() || f.by_char.contains_key(&0) || glyph.is_some_and(|g| g.ch != ch) {
        return Ok(None);
    }
    let keep: Vec<(usize, u16)> = f.entries.iter().copied().filter(|e| e.1 != ch).collect();
    // 每个字形多大（解开后的字节数，和 `byte_weight` 差一个固定数），挑预览用
    let mut sizes: Vec<(usize, u16)> = Vec::with_capacity(keep.len() + 1);
    let mut buf = Cursor::new(Vec::new());
    {
        let mut zw = zip::ZipWriter::new(&mut buf);
        if let Some(z) = f.zip.as_mut() {
            for &(i, c) in &keep {
                let e = z.by_index_raw(i)?;
                sizes.push((e.size() as usize, c));
                zw.raw_copy_file(e)?;
            }
        }
        if let Some(g) = glyph {
            sizes.push((g.byte_weight() + 10, ch));
            add_entry(&mut zw, g)?;
        }
        zw.finish()?;
    }
    let n = sizes.len();
    // 稳定排序：一样大的按文件里的先后
    sizes.sort_by_key(|s| std::cmp::Reverse(s.0));
    let mut previews = Vec::with_capacity(PREVIEWS);
    for &(_, c) in sizes.iter().take(PREVIEWS) {
        let g = if c == ch { glyph.cloned() } else { f.real_glyph(c)? };
        previews.extend(g);
    }
    let mut hdr = header(n);
    hdr.version = version;
    hdr.glyph_count = i32::try_from(n).map_err(|_| Error::BadLength(0, i32::MAX))?;
    let zip = if n == 0 { Vec::new() } else { buf.into_inner() };
    Ok(Some((assemble(&hdr, &previews.iter().collect::<Vec<_>>(), &zip, key.as_ref())?, n)))
}

fn read_legacy_fields(r: &mut Reader) -> Result<Header, Error> {
    let name = r.utf()?;
    let author = r.utf()?;
    let c = r.utf()?;
    let at_sz = r.pos();
    let size = r.i32()?;
    if !(1..=65536).contains(&size) {
        return Err(Error::BadLength(at_sz, size));
    }
    let at_gc = r.pos();
    let glyph_count = r.i32()?;
    if glyph_count < 0 {
        return Err(Error::BadLength(at_gc, glyph_count));
    }
    Ok(Header {
        version: 0,
        e: DEFAULT_MAKER.into(),
        kind: FontKind::Chinese2500,
        name,
        author,
        c,
        size,
        glyph_count,
        n: String::new(),
        o: String::new(),
    })
}

fn parse_legacy_header_and_previews(
    data: &[u8],
    max_glyphs: usize,
    require_zip_anchor: bool,
) -> Result<(Header, Vec<Glyph>), Error> {
    let mut r = Reader::new(data);
    let legacy_ver = r.i32()?;
    if !matches!(legacy_ver, 0 | 1) {
        return Err(Error::UnsupportedVersion(legacy_ver));
    }
    let header = read_legacy_fields(&mut r)?;
    let at_pc = r.pos();
    let raw_pc = r.i32()?;
    if !(0..=512).contains(&raw_pc) {
        return Err(Error::BadLength(at_pc, raw_pc));
    }
    let full_pc = raw_pc as usize;
    let mut previews = Vec::with_capacity(full_pc.min(max_glyphs));
    for idx in 0..full_pc {
        let g = Glyph::read(&mut r)?;
        if idx < max_glyphs {
            previews.push(g);
        }
    }
    if require_zip_anchor {
        if header.glyph_count == 0 {
            if r.remaining() != 0 {
                return Err(Error::BadLength(r.pos(), r.remaining() as i32));
            }
        } else if r.remaining() >= 4 {
            let tail = &data[r.pos()..r.pos() + 4];
            if tail != b"PK\x03\x04" && tail != b"PK\x05\x06" {
                return Err(Error::BadLength(r.pos(), 0));
            }
        }
    }
    Ok((header, previews))
}

fn from_legacy_bytes(data: Vec<u8>) -> Result<GFont, Error> {
    let mut r = Reader::new(&data);
    let legacy_ver = r.i32()?;
    if !matches!(legacy_ver, 0 | 1) {
        return Err(Error::UnsupportedVersion(legacy_ver));
    }
    let header = read_legacy_fields(&mut r)?;
    let at_pc = r.pos();
    let raw_pc = r.i32()?;
    if !(0..=512).contains(&raw_pc) {
        return Err(Error::BadLength(at_pc, raw_pc));
    }
    let count = raw_pc as usize;
    let mut previews = HashMap::with_capacity(count.min(64));
    let mut preview_order = Vec::with_capacity(count.min(64));
    for _ in 0..count {
        let g = Glyph::read(&mut r)?;
        preview_order.push(g.ch);
        previews.insert(g.ch, g);
    }

    let (zip, entries) = if header.glyph_count != 0 {
        let start = r.pos();
        if data.get(start..start + 2) != Some(b"PK") {
            return Err(Error::BadLength(start, 0));
        }
        let mut z = zip::ZipArchive::new(Cursor::new(data[start..].to_vec()))?;
        let mut entries = Vec::with_capacity(z.len());
        for i in 0..z.len() {
            let f = z.by_index_raw(i)?;
            let name = String::from_utf8_lossy(f.name_raw()).into_owned();
            let ch = name
                .encode_utf16()
                .next()
                .ok_or_else(|| Error::BadEntryName(name.clone()))?;
            entries.push((i, ch));
        }
        (Some(z), entries)
    } else {
        if r.remaining() != 0 {
            return Err(Error::BadLength(r.pos(), r.remaining() as i32));
        }
        (None, Vec::new())
    };
    let mut by_char = HashMap::with_capacity(entries.len());
    for &(i, ch) in &entries {
        by_char.entry(ch).or_insert(i);
    }
    Ok(GFont {
        header,
        previews,
        preview_order,
        zip,
        entries,
        by_char,
        real_cache: HashMap::new(),
        derived_cache: HashMap::new(),
    })
}

/// 将旧版第 0 代字体升级转换为现代 `.gfont` 字节流（配置了运行时密钥时输出 v5，否则输出无加密 v4）。
pub fn convert_legacy_to_v5(data: &[u8]) -> Result<Vec<u8>, Error> {
    let mut gf = from_legacy_bytes(data.to_vec())
        .or_else(|_| GFont::from_bytes(data.to_vec()))?;
    gf.header.e = DEFAULT_MAKER.into();
    gf.header.kind = FontKind::Chinese2500;
    gf.to_gfont_bytes()
}

/// 构造旧版第 0 代格式字节流（供旧版字体升级转换测试使用）。
pub fn write_legacy_v0(
    legacy_ver: i32,
    name: &str,
    author: &str,
    desc: &str,
    size: i32,
    glyphs: &[Glyph],
) -> Result<Vec<u8>, Error> {
    let mut out = Writer::new();
    out.i32(legacy_ver);
    out.utf(name)?;
    out.utf(author)?;
    out.utf(desc)?;
    out.i32(size);
    out.i32(glyphs.len() as i32);
    let preview_cnt = glyphs.len().min(30);
    out.i32(preview_cnt as i32);
    for g in &glyphs[..preview_cnt] {
        g.write(&mut out)?;
    }
    if !glyphs.is_empty() {
        let mut zip_buf = Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut zip_buf);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for g in glyphs {
                let entry_name = String::from_utf16_lossy(&[g.ch]);
                zw.start_file(entry_name, opts)?;
                let mut gw = Writer::new();
                g.write(&mut gw)?;
                zw.write_all(&gw.into_bytes())?;
            }
            zw.finish()?;
        }
        out.bytes(&zip_buf.into_inner());
    }
    Ok(out.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shp::{gfont_to_shp, inspect_shp, shp_to_gfont, ShpExportOptions, ShpImportOptions};

    const TEST_KEY: [u8; 16] = *b"BIHUI_TEST_KEY01";

    #[test]
    fn strokes_split_on_move() {
        let g = Glyph { ch: 'x' as u16, coords: vec![0.0, 0.0, 1.0, 1.0, 5.0, 5.0, 6.0, 6.0, 7.0, 7.0], types: vec![0, 1, 0, 1, 1] };
        assert_eq!(g.strokes(), vec![vec![(0.0, 0.0), (1.0, 1.0)], vec![(5.0, 5.0), (6.0, 6.0), (7.0, 7.0)]]);
    }

    #[test]
    fn tea_encrypt_decrypt_roundtrip() {
        for len in [0usize, 1, 5, 7, 8, 13, 32, 129, 512] {
            let plain: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            let cipher = tea::encrypt(&plain, &TEST_KEY);
            assert_eq!(cipher.len() % 8, 0);
            assert_eq!(tea::decrypt(&cipher, &TEST_KEY).as_deref(), Some(plain.as_slice()));
        }
    }

    #[test]
    fn v4_and_v5_write_and_read_roundtrip() {
        let hdr = Header {
            version: 4,
            e: DEFAULT_MAKER.into(),
            kind: FontKind::Chinese2500,
            name: "测试手写体".into(),
            author: "作者甲".into(),
            c: "备注说明".into(),
            size: 1000,
            glyph_count: 2,
            n: "extra_n".into(),
            o: "extra_o".into(),
        };
        let glyphs = vec![
            Glyph {
                ch: '十' as u16,
                coords: vec![-400.0, -300.0, 400.0, -300.0, 0.0, -700.0, 0.0, 100.0],
                types: vec![0, 1, 0, 1],
            },
            Glyph {
                ch: 'A' as u16,
                coords: vec![-250.0, 0.0, 0.0, -700.0, 250.0, 0.0, -120.0, -250.0, 120.0, -250.0],
                types: vec![0, 1, 1, 0, 1],
            },
        ];

        // 无加密 v4 往返
        let v4_bytes = write_v4(&hdr, &glyphs).unwrap();
        let mut loaded_v4 = GFont::from_bytes_with_key(v4_bytes, None).unwrap();
        assert_eq!(loaded_v4.header, hdr);
        assert!(loaded_v4.real_has('十' as u16));
        assert!(loaded_v4.real_has('A' as u16));
        assert_eq!(loaded_v4.glyphs().unwrap(), glyphs);

        // 加密 v5 往返 + 缺密钥报错检查
        let mut hdr_v5 = hdr.clone();
        hdr_v5.version = 5;
        let v5_bytes = write_v5_with_key(&hdr_v5, &glyphs, &TEST_KEY).unwrap();
        assert!(matches!(GFont::from_bytes_with_key(v5_bytes.clone(), None), Err(Error::MissingKey)));
        let mut loaded_v5 = GFont::from_bytes_with_key(v5_bytes, Some(&TEST_KEY)).unwrap();
        assert_eq!(loaded_v5.header, hdr_v5);
        assert_eq!(loaded_v5.glyphs().unwrap(), glyphs);
    }

    #[test]
    fn legacy_v0_read_and_upgrade_roundtrip() {
        let glyphs = vec![Glyph {
            ch: '永' as u16,
            coords: vec![-100.0, -200.0, 100.0, -200.0, 0.0, -200.0, 0.0, 150.0],
            types: vec![0, 1, 0, 1],
        }];
        for ver in [0, 1] {
            let legacy = write_legacy_v0(ver, "旧版楷体", "张三", "v0格式", 500, &glyphs).unwrap();
            let mut direct = GFont::from_bytes(legacy.clone()).unwrap();
            assert_eq!(direct.header.name, "旧版楷体");
            assert_eq!(direct.header.e, DEFAULT_MAKER);
            assert_eq!(direct.glyphs().unwrap(), glyphs);

            let upgraded = convert_legacy_to_v5(&legacy).unwrap();
            let mut modern = GFont::from_bytes(upgraded).unwrap();
            assert!(matches!(modern.header.version, 4 | 5));
            assert_eq!(modern.header.name, "旧版楷体");
            assert_eq!(modern.glyphs().unwrap(), glyphs);
        }
    }

    #[test]
    fn shp_and_gfont_bidirectional_roundtrip_preserves_axis_aligned_strokes() {
        let hdr = Header {
            version: 4,
            e: DEFAULT_MAKER.into(),
            kind: FontKind::None,
            name: "单线工程字".into(),
            author: "工程作者".into(),
            c: String::new(),
            size: 100,
            glyph_count: 2,
            n: String::new(),
            o: String::new(),
        };
        let glyphs = vec![
            Glyph {
                ch: '十' as u16,
                coords: vec![-40.0, -20.0, 40.0, -20.0, 0.0, -60.0, 0.0, 20.0],
                types: vec![0, 1, 0, 1],
            },
            Glyph {
                ch: '口' as u16,
                coords: vec![-30.0, -50.0, 30.0, -50.0, 30.0, 10.0, -30.0, 10.0, -30.0, -50.0],
                types: vec![0, 1, 1, 1, 1],
            },
        ];
        let v4 = write_v4(&hdr, &glyphs).unwrap();
        let mut gf = GFont::from_bytes(v4).unwrap();
        let shp_out = gfont_to_shp(
            &mut gf,
            &ShpExportOptions {
                target_size: 100,
                baseline_slider: 30,
            },
        )
        .unwrap();
        assert_eq!(shp_out.exported_count, 2);
        assert!(shp_out.skipped_non_gbk.is_empty());

        let meta = inspect_shp(&shp_out.shp_bytes).unwrap();
        assert!(meta.is_bigfont);
        assert_eq!(meta.block_count, 2);

        let imp = shp_to_gfont(
            &shp_out.shp_bytes,
            &ShpImportOptions {
                font_name: Some("回导字体".into()),
                baseline_slider: 30,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(imp.glyph_count, 2);
        let mut round = GFont::from_bytes(imp.gfont_bytes).unwrap();
        let shi = round.real_glyph('十' as u16).unwrap().unwrap();
        assert_eq!(shi.strokes().len(), 2, "横竖两笔均完整保留");
        let kou = round.real_glyph('口' as u16).unwrap().unwrap();
        assert_eq!(kou.strokes()[0].len(), 5, "四边闭合笔画完整保留");
    }

    #[test]
    fn shp_leading_zero_hex_headers_collinear_diagonals_and_dag_budget() {
        let shp_src = "\
*0,4,HEXTEST
100,0,0,100
*00041,7,A
2,8,(10,10),1,8,(40,80),0
*05341,7,SHI
2,8,(10,50),1,8,(80,0),0
*00042,10,DAG0
7,00043,7,00043,--9223372036854775808,0
*00043,9,DAG1
7,00044,7,00044,0
*00044,9,DAG2
7,00045,7,00045,0
*00045,7,DAGLEAF
1,8,(2,2),0
";
        let imp = shp_to_gfont(shp_src.as_bytes(), &ShpImportOptions::default()).unwrap();
        let gf = GFont::from_bytes(imp.gfont_bytes).unwrap();
        assert!(gf.real_has('A' as u16), "*00041 应解析为 'A' (0x41)");
        assert!(gf.real_has('十' as u16), "*05341 应解析为 '十' (0x5341)");
        assert!(gf.real_has('B' as u16), "DAG 子形状应在预算内安全求值");

        let hdr = Header {
            version: 4,
            e: DEFAULT_MAKER.into(),
            kind: FontKind::None,
            name: "长斜线测试".into(),
            author: "测试".into(),
            c: String::new(),
            size: 1000,
            glyph_count: 1,
            n: String::new(),
            o: String::new(),
        };
        let diag = Glyph {
            ch: '一' as u16,
            coords: vec![-400.0, -100.0, 400.0, 100.0],
            types: vec![0, 1],
        };
        let v4 = write_v4(&hdr, &[diag.clone(), diag]).unwrap();
        let mut diag_gf = GFont::from_bytes(v4).unwrap();
        assert_eq!(diag_gf.len(), 1);
        let shp_out = gfont_to_shp(
            &mut diag_gf,
            &ShpExportOptions {
                target_size: 1000,
                baseline_slider: 30,
            },
        )
        .unwrap();
        let shp_txt = String::from_utf8_lossy(&shp_out.shp_bytes);
        assert!(shp_txt.starts_with("*BIGFONT 1,1,081,0FE\n"), "头部范围必须是合法单字节 081..0FE: {shp_txt}");
        let round = shp_to_gfont(
            &shp_out.shp_bytes,
            &ShpImportOptions {
                baseline_slider: 30,
                ..Default::default()
            },
        )
        .unwrap();
        let mut round_gf = GFont::from_bytes(round.gfont_bytes).unwrap();
        let g = round_gf.real_glyph('一' as u16).unwrap().unwrap();
        let stroke = &g.strokes()[0];
        let (x0, y0) = stroke[0];
        let (x1, y1) = *stroke.last().unwrap();
        for &(px, py) in stroke {
            let cross = ((px - x0) * (y1 - y0) - (py - y0) * (x1 - x0)).abs();
            let len = ((x1 - x0).hypot(y1 - y0)).max(1.0);
            assert!(cross / len <= 1.5, "中间分段点 ({px}, {py}) 偏离直线过远: dist={}", cross / len);
        }
    }
}
