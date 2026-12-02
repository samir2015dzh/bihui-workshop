//! BIFF8 记录流（`Workbook` 流）→ 工作簿模型。行为逐条照 POI 4.0 HSSF：
//! `RecordFactoryInputStream`（流的结束、RK/MULRK 转 NUMBER、丢 DBCELL）、`InternalWorkbook.createWorkbook`
//! （FONT/XF/FORMAT/PALETTE/DATEMODE/BOUNDSHEET/SST）、`HSSFWorkbook`（LABEL 转 LABELSST、按流里的顺序建表）、
//! `InternalSheet`（DEFCOLWIDTH/DEFAULTROWHEIGHT/COLINFO/MERGEDCELLS、嵌入图表子流整段跳过）、
//! `RowRecordsAggregate` / `ValueRecordsAggregate` / `FormulaRecordAggregate`（单元格、FORMULA 后面的 STRING）、
//! `HSSFSheet` / `HSSFRow` / `HSSFCell` / `HSSFCellStyle` / `HSSFDataFormat` / `HSSFPalette`（模型里各个值的口径）。

use std::collections::BTreeMap;

use crate::model::{Cell, Error, Kind, Range, Row, Sheet, Style, Value, Workbook, BUILTIN_FORMATS};

const BOF: u16 = 0x0809;
const EOF: u16 = 0x000A;
const CONTINUE: u16 = 0x003C;
const FILEPASS: u16 = 0x002F;
const DATEMODE: u16 = 0x0022;
const FONT: u16 = 0x0031;
const FORMAT: u16 = 0x041E;
const XF: u16 = 0x00E0;
const PALETTE: u16 = 0x0092;
const BOUNDSHEET: u16 = 0x0085;
const SST: u16 = 0x00FC;
const DEFCOLWIDTH: u16 = 0x0055;
const DEFAULTROWHEIGHT: u16 = 0x0225;
const COLINFO: u16 = 0x007D;
const MERGEDCELLS: u16 = 0x00E5;
const ROW: u16 = 0x0208;
const LABELSST: u16 = 0x00FD;
const LABEL: u16 = 0x0204;
const NUMBER: u16 = 0x0203;
const RK: u16 = 0x027E;
const MULRK: u16 = 0x00BD;
const BLANK: u16 = 0x0201;
const MULBLANK: u16 = 0x00BE;
const BOOLERR: u16 = 0x0205;
const FORMULA: u16 = 0x0006;
const STRING: u16 = 0x0207;
const SHRFMLA: u16 = 0x04BC;
const ARRAY: u16 = 0x0221;
const TABLE: u16 = 0x0236;

// ---------------------------------------------------------------- 记录

/// 一条记录：本体 + 紧跟着的 CONTINUE 记录（只有 SST、STRING 等真会跨块读）。
struct Rec<'a> {
    sid: u16,
    segs: Vec<&'a [u8]>,
}

impl<'a> Rec<'a> {
    fn data(&self) -> &'a [u8] {
        self.segs[0]
    }

    fn reader(&self) -> Reader<'a> {
        Reader {
            segs: self.segs.clone(),
            seg: 0,
            pos: 0,
        }
    }
}

/// 把流切成记录。照 `RecordFactoryInputStream.nextRecord`：最外层的 EOF 之后，下一条不是 BOF 就结束
/// （POI 写的文件在末尾补 0 凑够 4096 字节，靠的就是这条）。
fn records(stream: &[u8]) -> Vec<Rec<'_>> {
    let mut out: Vec<Rec> = Vec::new();
    let mut pos = 0;
    let mut depth = 0i32;
    let mut eof_level_zero = false;
    while pos + 4 <= stream.len() {
        let sid = u16::from_le_bytes([stream[pos], stream[pos + 1]]);
        let len = u16::from_le_bytes([stream[pos + 2], stream[pos + 3]]) as usize;
        if eof_level_zero && sid != BOF {
            break;
        }
        let start = pos + 4;
        let end = (start + len).min(stream.len());
        let data = &stream[start..end];
        pos = start + len;
        eof_level_zero = false;
        match sid {
            BOF => depth += 1,
            EOF => {
                depth -= 1;
                eof_level_zero = depth < 1;
            }
            _ => {}
        }
        if sid == CONTINUE {
            if let Some(last) = out.last_mut() {
                last.segs.push(data);
                continue;
            }
        }
        out.push(Rec {
            sid,
            segs: vec![data],
        });
    }
    out
}

/// 记录读取器：读完当前块会自动进到下一个 CONTINUE 块（同 `RecordInputStream`）。
struct Reader<'a> {
    segs: Vec<&'a [u8]>,
    seg: usize,
    pos: usize,
}

impl Reader<'_> {
    fn remaining_in_seg(&self) -> usize {
        self.segs
            .get(self.seg)
            .map_or(0, |s| s.len().saturating_sub(self.pos))
    }

    fn has_next_seg(&self) -> bool {
        self.seg + 1 < self.segs.len()
    }

    fn next_seg(&mut self) -> bool {
        if self.has_next_seg() {
            self.seg += 1;
            self.pos = 0;
            true
        } else {
            false
        }
    }

    fn at_end(&self) -> bool {
        self.remaining_in_seg() == 0 && !self.has_next_seg()
    }

    fn u8(&mut self) -> Result<u8, Error> {
        while self.remaining_in_seg() == 0 {
            if !self.next_seg() {
                return Err(Error::Format("记录数据不够".into()));
            }
        }
        let b = self.segs[self.seg][self.pos];
        self.pos += 1;
        Ok(b)
    }

    fn u16(&mut self) -> Result<u16, Error> {
        Ok(u16::from_le_bytes([self.u8()?, self.u8()?]))
    }

    fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes([
            self.u8()?,
            self.u8()?,
            self.u8()?,
            self.u8()?,
        ]))
    }

    fn skip(&mut self, mut n: usize) -> Result<(), Error> {
        while n > 0 {
            let r = self.remaining_in_seg();
            if r == 0 {
                if !self.next_seg() {
                    return Err(Error::Format("记录数据不够".into()));
                }
                continue;
            }
            let k = r.min(n);
            self.pos += k;
            n -= k;
        }
        Ok(())
    }

    /// `RecordInputStream.readStringCommon`：字符读到块尾时进下一个 CONTINUE 块，块首一个字节重新给出压缩标志。
    fn chars(&mut self, count: usize, mut compressed: bool) -> Result<String, Error> {
        let mut units: Vec<u16> = Vec::with_capacity(count);
        while units.len() < count {
            let avail = if compressed {
                self.remaining_in_seg()
            } else {
                self.remaining_in_seg() / 2
            };
            if avail == 0 {
                if !self.next_seg() {
                    return Err(Error::Format(format!(
                        "字符串读到一半没数据了（{} / {count}）",
                        units.len()
                    )));
                }
                compressed = self.u8()? & 1 == 0;
                continue;
            }
            for _ in 0..avail.min(count - units.len()) {
                let s = self.segs[self.seg];
                if compressed {
                    units.push(s[self.pos] as u16);
                    self.pos += 1;
                } else {
                    units.push(u16::from_le_bytes([s[self.pos], s[self.pos + 1]]));
                    self.pos += 2;
                }
            }
        }
        Ok(String::from_utf16_lossy(&units))
    }

    /// SST 里的 `UnicodeString`：字符数、选项（压缩 / 富文本 / 扩展），富文本格式串和扩展数据读过去不要。
    fn unicode_string(&mut self) -> Result<String, Error> {
        let cch = self.u16()? as usize;
        let flags = self.u8()?;
        let runs = if flags & 0x08 != 0 {
            self.u16()? as usize
        } else {
            0
        };
        let ext = if flags & 0x04 != 0 {
            self.u32()? as usize
        } else {
            0
        };
        let s = self.chars(cch, flags & 1 == 0)?;
        self.skip(4 * runs)?;
        self.skip(ext)?;
        Ok(s)
    }
}

fn le16(d: &[u8], off: usize) -> u16 {
    d.get(off..off + 2)
        .map_or(0, |s| u16::from_le_bytes([s[0], s[1]]))
}

fn le32(d: &[u8], off: usize) -> u32 {
    d.get(off..off + 4)
        .map_or(0, |s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn le64(d: &[u8], off: usize) -> u64 {
    d.get(off..off + 8)
        .map_or(0, |s| u64::from_le_bytes(s.try_into().unwrap()))
}

/// POI `RKUtil.decodeNumber`。
pub(crate) fn decode_rk(rk: u32) -> f64 {
    let v = if rk & 2 != 0 {
        ((rk as i32) >> 2) as f64
    } else {
        f64::from_bits(((rk & 0xFFFF_FFFC) as u64) << 32)
    };
    if rk & 1 != 0 {
        v / 100.0
    } else {
        v
    }
}

// ---------------------------------------------------------------- 工作簿全局

#[derive(Default)]
struct Globals {
    date1904: bool,
    /// FONT 记录的颜色序号（文件里的顺序；POI 的字体序号 4 不存在，见 `font_color`）。
    font_colors: Vec<u16>,
    xfs: Vec<XfRec>,
    /// FORMAT：序号 → 格式串（同一序号后面的覆盖前面的，同 `HSSFDataFormat` 构造）。
    formats: BTreeMap<u16, String>,
    palette: Option<Vec<[u8; 3]>>,
    sheet_names: Vec<String>,
    sst: Vec<String>,
}

#[derive(Clone, Copy)]
struct XfRec {
    font: u16,
    format: u16,
    top: u16,
    bottom: u16,
}

/// `PaletteRecord.createDefaultPalette()`：序号 8..=63。
const DEFAULT_PALETTE: [[u8; 3]; 56] = [
    [0, 0, 0],
    [255, 255, 255],
    [255, 0, 0],
    [0, 255, 0],
    [0, 0, 255],
    [255, 255, 0],
    [255, 0, 255],
    [0, 255, 255],
    [128, 0, 0],
    [0, 128, 0],
    [0, 0, 128],
    [128, 128, 0],
    [128, 0, 128],
    [0, 128, 128],
    [192, 192, 192],
    [128, 128, 128],
    [153, 153, 255],
    [153, 51, 102],
    [255, 255, 204],
    [204, 255, 255],
    [102, 0, 102],
    [255, 128, 128],
    [0, 102, 204],
    [204, 204, 255],
    [0, 0, 128],
    [255, 0, 255],
    [255, 255, 0],
    [0, 255, 255],
    [128, 0, 128],
    [128, 0, 0],
    [0, 128, 128],
    [0, 0, 255],
    [0, 204, 255],
    [204, 255, 255],
    [204, 255, 204],
    [255, 255, 153],
    [153, 204, 255],
    [255, 153, 204],
    [204, 153, 255],
    [255, 204, 153],
    [51, 102, 255],
    [51, 204, 204],
    [153, 204, 0],
    [255, 204, 0],
    [255, 153, 0],
    [255, 102, 0],
    [102, 102, 153],
    [150, 150, 150],
    [0, 51, 102],
    [51, 153, 102],
    [0, 51, 0],
    [51, 51, 0],
    [153, 51, 0],
    [153, 51, 102],
    [51, 51, 153],
    [51, 51, 51],
];

impl Globals {
    fn read(recs: &[Rec]) -> Result<Globals, Error> {
        let mut g = Globals::default();
        for r in recs {
            let d = r.data();
            match r.sid {
                FILEPASS => return Err(Error::Format("文件加密了（FILEPASS），读不了".into())),
                DATEMODE => g.date1904 = le16(d, 0) == 1,
                FONT => g.font_colors.push(le16(d, 4)),
                XF => {
                    let adtl = le32(d, 14);
                    g.xfs.push(XfRec {
                        font: le16(d, 0),
                        format: le16(d, 2),
                        top: (adtl & 0x7F) as u16,
                        bottom: ((adtl >> 7) & 0x7F) as u16,
                    });
                }
                FORMAT => {
                    let mut rd = r.reader();
                    let idx = rd.u16()?;
                    let len = rd.u16()? as usize;
                    let multi = rd.u8()? & 1 != 0;
                    g.formats.insert(idx, rd.chars(len, !multi)?);
                }
                PALETTE => {
                    let n = le16(d, 0) as usize;
                    g.palette = Some(
                        (0..n)
                            .map(|i| {
                                [
                                    d.get(2 + 4 * i).copied().unwrap_or(0),
                                    d.get(3 + 4 * i).copied().unwrap_or(0),
                                    d.get(4 + 4 * i).copied().unwrap_or(0),
                                ]
                            })
                            .collect(),
                    );
                }
                BOUNDSHEET => {
                    let mut rd = r.reader();
                    rd.skip(6)?;
                    let len = rd.u8()? as usize;
                    let multi = rd.u8()? & 1 != 0;
                    g.sheet_names.push(rd.chars(len, !multi)?);
                }
                SST => g.sst = read_sst(r)?,
                _ => {}
            }
        }
        Ok(g)
    }

    /// `HSSFDataFormat.getFormat(short)`（还没「挪过内置格式」的分支）。文件里没有、也不是内置的序号，POI 给 null，这里给空串。
    fn format_string(&self, idx: u16) -> String {
        let idx = idx as i16;
        if idx < 0 {
            return String::new();
        }
        if let Some(s) = self.formats.get(&(idx as u16)) {
            return s.clone();
        }
        BUILTIN_FORMATS
            .get(idx as usize)
            .map_or(String::new(), |s| s.to_string())
    }

    /// `HSSFWorkbook.getCustomPalette().getColor(font.getColor()).getTriplet()`。
    fn font_color(&self, font_index: u16) -> Option<[i32; 3]> {
        // InternalWorkbook.getFontRecordAt：序号 > 4 的减一（文件里没有 4 号字体）
        let pos = if font_index > 4 {
            font_index - 1
        } else {
            font_index
        } as usize;
        let color = *self.font_colors.get(pos)? as i16;
        if color == 64 {
            return Some([0, 0, 0]); // HSSFColorPredefined.AUTOMATIC
        }
        let i = color as i32 - 8;
        if i < 0 {
            return None;
        }
        let rgb = match &self.palette {
            Some(p) => *p.get(i as usize)?,
            None => *DEFAULT_PALETTE.get(i as usize)?,
        };
        Some([rgb[0] as i32, rgb[1] as i32, rgb[2] as i32])
    }

    fn style(&self, xf: u16) -> Style {
        match self.xfs.get(xf as usize) {
            Some(x) => Style {
                format_index: x.format as i16,
                format: self.format_string(x.format),
                top_border_color: x.top as i16,
                bottom_border_color: x.bottom as i16,
                font_rgb: self.font_color(x.font),
            },
            None => Style {
                format_index: 0,
                format: "General".into(),
                top_border_color: 0,
                bottom_border_color: 0,
                font_rgb: None,
            },
        }
    }
}

/// `SSTRecord` + `SSTDeserializer.manufactureStrings`：总数为 0 时不读；数据不够时剩下的给空串。
fn read_sst(r: &Rec) -> Result<Vec<String>, Error> {
    let mut rd = r.reader();
    let total = rd.u32()?;
    let unique = rd.u32()? as usize;
    let mut out = Vec::new();
    if total == 0 {
        return Ok(out);
    }
    let mut trailing_empty = 0usize;
    for _ in 0..unique {
        if rd.at_end() {
            trailing_empty += 1;
            if trailing_empty > 64 {
                break;
            }
            out.push(String::new());
        } else {
            out.push(rd.unicode_string()?);
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- 工作表

struct SheetBuilder {
    default_col_width: u16,
    default_row_height: i16,
    col_infos: Vec<(u16, u16, u16)>,
    last_was_colinfo: bool,
    row_heights: BTreeMap<u32, i16>,
    cells: BTreeMap<(u32, u32), (Value, u16)>,
    merges: Vec<Range>,
}

/// 等 STRING 记录的公式单元格。
struct PendingFormula {
    row: u32,
    col: u32,
    xf: u16,
    /// 缓存结果；`None` 表示要从 STRING 记录取（结果类型 0）。
    cached: Option<Value>,
}

impl SheetBuilder {
    fn new() -> SheetBuilder {
        SheetBuilder {
            default_col_width: 8,
            default_row_height: 255,
            col_infos: Vec::new(),
            last_was_colinfo: false,
            row_heights: BTreeMap::new(),
            cells: BTreeMap::new(),
            merges: Vec::new(),
        }
    }

    fn cell(&mut self, row: u32, col: u32, xf: u16, v: Value) {
        self.cells.insert((row, col), (v, xf));
    }

    fn finish_formula(&mut self, p: PendingFormula, string: Option<String>) {
        let cached = match p.cached {
            Some(v) => v,
            // POI：结果类型是字符串却没有 STRING 记录时打不开文件；这里当空串
            None => Value::Text(string.unwrap_or_default()),
        };
        self.cell(
            p.row,
            p.col,
            p.xf,
            Value::Formula {
                formula: String::new(),
                cached: Box::new(cached),
            },
        );
    }

    /// 处理一条工作表里的记录（嵌入子流已经在外面跳过）。
    fn record(
        &mut self,
        r: &Rec,
        g: &Globals,
        pending: &mut Option<PendingFormula>,
    ) -> Result<(), Error> {
        let d = r.data();
        // FORMULA 后面的 STRING（中间夹着的 SHRFMLA / ARRAY / TABLE 在 POI 里被挪走，不算）
        if pending.is_some() && !matches!(r.sid, SHRFMLA | ARRAY | TABLE | MERGEDCELLS) {
            let p = pending.take().unwrap();
            if r.sid == STRING {
                let s = if p.cached.is_none() {
                    let mut rd = r.reader();
                    let len = rd.u16()? as usize;
                    if len == 0 {
                        Some(String::new())
                    } else {
                        let wide = rd.u8()? & 1 != 0;
                        Some(rd.chars(len, !wide)?)
                    }
                } else {
                    None
                };
                self.finish_formula(p, s);
                return Ok(());
            }
            self.finish_formula(p, None);
        }
        let is_colinfo = r.sid == COLINFO;
        if is_colinfo && !self.last_was_colinfo {
            // InternalSheet 每遇到一组 COLINFO 就新建 ColumnInfoRecordsAggregate，前面那组作废
            self.col_infos.clear();
        }
        self.last_was_colinfo = is_colinfo;
        let row = le16(d, 0) as u32;
        let col = le16(d, 2) as u32;
        let xf = le16(d, 4);
        match r.sid {
            DEFCOLWIDTH => self.default_col_width = le16(d, 0),
            DEFAULTROWHEIGHT => self.default_row_height = le16(d, 2) as i16,
            COLINFO => self.col_infos.push((le16(d, 0), le16(d, 2), le16(d, 4))),
            MERGEDCELLS => {
                let n = le16(d, 0) as usize;
                for i in 0..n {
                    let o = 2 + 8 * i;
                    if o + 8 > d.len() {
                        break;
                    }
                    self.merges.push(Range {
                        first_row: le16(d, o) as i32,
                        last_row: le16(d, o + 2) as i32,
                        first_col: le16(d, o + 4) as i32,
                        last_col: le16(d, o + 6) as i32,
                    });
                }
            }
            ROW => {
                self.row_heights.insert(row, le16(d, 6) as i16);
            }
            LABELSST => {
                let idx = le32(d, 6) as usize;
                let s = g
                    .sst
                    .get(idx)
                    .ok_or_else(|| Error::Format(format!("LABELSST 引用的字符串 {idx} 不存在")))?;
                self.cell(row, col, xf, Value::Text(s.clone()));
            }
            LABEL => {
                let mut rd = r.reader();
                rd.skip(6)?;
                let len = rd.u16()? as i16;
                let flag = rd.u8()?;
                let s = if len > 0 {
                    rd.chars(len as usize, flag & 1 == 0)?
                } else {
                    String::new()
                };
                self.cell(row, col, xf, Value::Text(s));
            }
            NUMBER => self.cell(row, col, xf, Value::Number(f64::from_bits(le64(d, 6)))),
            RK => self.cell(row, col, xf, Value::Number(decode_rk(le32(d, 6)))),
            MULRK => {
                // 行、首列、(XF, RK) × n、末列；n 按记录长度算，同 MulRKRecord
                let n = d.len().saturating_sub(6) / 6;
                let last = le16(d, d.len().saturating_sub(2)) as u32;
                let count = (last + 1).saturating_sub(col).min(n as u32);
                for k in 0..count {
                    let o = 4 + 6 * k as usize;
                    self.cell(
                        row,
                        col + k,
                        le16(d, o),
                        Value::Number(decode_rk(le32(d, o + 2))),
                    );
                }
            }
            BLANK => self.cell(row, col, xf, Value::Blank),
            MULBLANK => {
                let n = d.len().saturating_sub(6) / 2;
                let last = le16(d, d.len().saturating_sub(2)) as u32;
                let count = (last + 1).saturating_sub(col).min(n as u32);
                for k in 0..count {
                    self.cell(row, col + k, le16(d, 4 + 2 * k as usize), Value::Blank);
                }
            }
            BOOLERR => {
                let v = d.get(6).copied().unwrap_or(0);
                let is_err = d.get(7).copied().unwrap_or(0) != 0;
                self.cell(
                    row,
                    col,
                    xf,
                    if is_err {
                        Value::Error(v)
                    } else {
                        Value::Bool(v != 0)
                    },
                );
            }
            FORMULA => {
                let bits = le64(d, 6);
                let cached = if bits & 0xFFFF_0000_0000_0000 != 0xFFFF_0000_0000_0000 {
                    Some(Value::Number(f64::from_bits(bits)))
                } else {
                    let data = d.get(8).copied().unwrap_or(0);
                    match d.get(6).copied().unwrap_or(0) {
                        0 => None,
                        1 => Some(Value::Bool(data != 0)),
                        2 => Some(Value::Error(data)),
                        3 => Some(Value::Text(String::new())),
                        // POI 遇到别的类型码直接报错；这里当没有缓存
                        _ => Some(Value::Blank),
                    }
                };
                *pending = Some(PendingFormula {
                    row,
                    col,
                    xf,
                    cached,
                });
            }
            _ => {}
        }
        Ok(())
    }

    fn build(mut self, name: String, g: &Globals, pending: Option<PendingFormula>) -> Sheet {
        if let Some(p) = pending {
            self.finish_formula(p, None);
        }
        let default_row_height_pt = self.default_row_height as f32 / 20.0;
        let mut rows: BTreeMap<u32, Row> = BTreeMap::new();
        for (&r, &h) in &self.row_heights {
            // HSSFRow.getHeight：第 15 位置位表示用工作表默认行高
            let h = if h as u16 & 0x8000 != 0 {
                self.default_row_height
            } else {
                h & 0x7FFF
            };
            rows.insert(
                r,
                Row {
                    height_pt: h as f32 / 20.0,
                    cells: BTreeMap::new(),
                },
            );
        }
        for ((r, c), (v, xf)) in self.cells {
            // 没有 ROW 记录的行：HSSFSheet 用 new RowRecord(r)，高度 0xFF（12.75 磅），不是工作表默认行高
            let row = rows.entry(r).or_insert_with(|| Row {
                height_pt: 255.0 / 20.0,
                cells: BTreeMap::new(),
            });
            row.cells.insert(
                c,
                Cell {
                    value: v,
                    style: g.style(xf),
                    num_text: None,
                    red_text: None,
                },
            );
        }
        // ColumnInfoRecordsAggregate：不是按首列排好的就稳定排序；findColumnInfo 取第一个包含该列的
        if self.col_infos.windows(2).any(|w| w[0].0 > w[1].0) {
            self.col_infos.sort_by_key(|c| c.0);
        }
        let def = self.default_col_width as i32 * 256;
        let px = |cw: i32| cw as f32 / if cw == def { 32.0 } else { 36.56 };
        let col_widths_px = (0..256u16)
            .map(|c| {
                let cw = self
                    .col_infos
                    .iter()
                    .find(|ci| ci.0 <= c && c <= ci.1)
                    .map_or(def, |ci| ci.2 as i32);
                px(cw)
            })
            .collect();
        Sheet {
            name,
            rows,
            merges: self.merges,
            default_row_height_pt,
            col_widths_px,
            default_col_width_px: px(def),
        }
    }
}

// ---------------------------------------------------------------- 入口

pub(crate) fn parse(stream: &[u8]) -> Result<Workbook, Error> {
    let recs = records(stream);
    let first = recs
        .first()
        .ok_or_else(|| Error::Format("Workbook 流是空的".into()))?;
    if first.sid != BOF {
        return Err(Error::Format("Workbook 流不是以 BOF 开头".into()));
    }
    let version = le16(first.data(), 0);
    if version != 0x0600 {
        return Err(Error::Format(format!(
            "不是 BIFF8（BOF 版本 0x{version:04X}），只支持 Excel 97-2003 格式"
        )));
    }
    let globals_end = recs
        .iter()
        .position(|r| r.sid == EOF)
        .map_or(recs.len(), |i| i + 1);
    let g = Globals::read(&recs[..globals_end])?;

    let mut sheets = Vec::new();
    let mut i = globals_end;
    while i < recs.len() {
        let r = &recs[i];
        i += 1;
        if r.sid != BOF {
            continue;
        }
        let typ = le16(r.data(), 2);
        if !matches!(typ, 0x10 | 0x20 | 0x40) {
            // InternalSheet.UnsupportedBOFType：跳到下一个 EOF，这一段不算工作表
            while i < recs.len() && recs[i].sid != EOF {
                i += 1;
            }
            i += 1;
            continue;
        }
        let mut sb = SheetBuilder::new();
        let mut pending = None;
        while i < recs.len() {
            let r = &recs[i];
            i += 1;
            match r.sid {
                EOF => break,
                BOF => {
                    // 嵌入的图表等子流：整段跳过（里面的 NUMBER、LABEL 不是单元格）
                    let mut depth = 1;
                    while i < recs.len() && depth > 0 {
                        match recs[i].sid {
                            BOF => depth += 1,
                            EOF => depth -= 1,
                            _ => {}
                        }
                        i += 1;
                    }
                }
                _ => sb.record(r, &g, &mut pending)?,
            }
        }
        let name = g.sheet_names.get(sheets.len()).cloned().unwrap_or_default();
        sheets.push(sb.build(name, &g, pending));
    }
    Ok(Workbook {
        kind: Kind::Xls,
        date1904: g.date1904,
        sheets,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(sid: u16, body: &[u8]) -> Vec<u8> {
        let mut v = sid.to_le_bytes().to_vec();
        v.extend((body.len() as u16).to_le_bytes());
        v.extend(body);
        v
    }

    #[test]
    fn rk_decoding() {
        assert_eq!(decode_rk((123 << 2) | 2), 123.0);
        assert_eq!(decode_rk(((-5i32 as u32) << 2) | 2), -5.0);
        assert_eq!(decode_rk((1234 << 2) | 3), 12.34);
        assert_eq!(decode_rk((1.5f64.to_bits() >> 32) as u32), 1.5);
        assert_eq!(decode_rk((1.5f64.to_bits() >> 32) as u32 | 1), 0.015);
    }

    /// SST 跨 CONTINUE：字符串在块边界断开、续块换成双字节；富文本格式串和扩展数据（音标）跨块。
    #[test]
    fn sst_with_continue_rich_and_ext() {
        let mut sst = Vec::new();
        sst.extend(5u32.to_le_bytes());
        sst.extend(4u32.to_le_bytes());
        // 1：压缩 "abc"
        sst.extend([3, 0, 0]);
        sst.extend(b"abc");
        // 2：富文本 + 扩展，"hello"（压缩），2 个格式串，扩展 6 字节
        sst.extend([5, 0, 0x0C, 2, 0]);
        sst.extend(6u32.to_le_bytes());
        sst.extend(b"he");
        let mut cont1 = vec![0x01]; // 续块：改成双字节
        for c in "llo".encode_utf16() {
            cont1.extend(c.to_le_bytes());
        }
        cont1.extend([0, 0, 1, 0, 3, 0]); // 格式串 1.5 个，后半在下一块
        let mut cont2 = vec![2, 0];
        cont2.extend([0xFF, 0xFF, 0, 0, 0, 0]); // 扩展数据
                                                // 3：双字节 "中文"
        cont2.extend([2, 0, 1]);
        for c in "中文".encode_utf16() {
            cont2.extend(c.to_le_bytes());
        }
        // 4：缺（数据不够 → 空串）
        let stream: Vec<u8> =
            [rec(SST, &sst), rec(CONTINUE, &cont1), rec(CONTINUE, &cont2)].concat();
        let recs = records(&stream);
        assert_eq!(recs.len(), 1);
        let v = read_sst(&recs[0]).unwrap();
        assert_eq!(v, ["abc", "hello", "中文", ""]);
    }

    #[test]
    fn stream_ends_after_level_zero_eof() {
        let bof = |t: u16| rec(BOF, &[0, 6, t as u8, (t >> 8) as u8, 0, 0, 0, 0]);
        let mut s = [
            bof(5),
            rec(EOF, &[]),
            bof(0x10),
            rec(NUMBER, &[1, 0, 2, 0, 15, 0, 0, 0, 0, 0, 0, 0, 0xF0, 0x3F]),
            rec(EOF, &[]),
        ]
        .concat();
        s.extend([0u8; 64]);
        s.extend(rec(NUMBER, &[0; 14]));
        let wb = parse(&s).unwrap();
        assert_eq!(wb.sheets.len(), 1);
        let row = &wb.sheets[0].rows[&1];
        assert_eq!(row.height_pt, 12.75);
        assert_eq!(row.cells[&2].value, Value::Number(1.0));
        assert_eq!(row.cells[&2].style.format, "General");
    }
}
