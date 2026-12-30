//! 造字：自己的字存成 `.gfont`、印模板纸拍照切字、整理笔画、写几百个字补全整套字库。
//!
//! - 字库就放在 `app/gcodeFonts/` 里，和别的字体一样，写完重新扫一遍字体就能排版、输出。
//! - 笔画统一用 0～1 的方格（y 朝下），转换见 [`bh_gfont::craft`]。
//! - 标准笔顺来自 `config/hanzi/medians.bin`（Make Me a Hanzi，Arphic Public License），没有它也能录字，只是不能自动排笔顺、补字。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

pub use bh_gfont::craft::{self as cr, Strokes, Style};
pub use bh_gfont::learn::Net;
pub use bh_gfont::order::Medians;
use bh_gfont::{FontKind, GFont, Header};
use bh_image::lineart::{convert, preset, LineArtOpts};
use bh_image::RasterCanvas;
use bh_ocr::OcrDoc;

use crate::aim::{apply, homography, Mat, Pt};
use crate::SharedState;

/// 自己造的字库在文件头里记的作者，用来认出哪些是你造的。
pub const AUTHOR: &str = "笔绘工坊造字";
/// 新字库的字号（设计单位）。
pub const SIZE: i32 = 600;

/// 先写这些：最常用的 300 来个字，偏旁部首也基本覆盖了，补字时能借到偏旁。
pub const COMMON: &str = "的一是在不了有和人这中大为上个国我以要他时来用们生到作地于出就分对成会可主发年动同工也能下过子说产种面而方后多定行学法所民得经十三之进着等部度家电力里如水化高自二理起小物现实加量都两体制机当使点从业本去把性好应开它合还因由其些然前外天政四日那社义事平形相全表间样与关各重新线内数正心反你明看原又么利比或但质气第向道命此变条只没结解问意建月公无系军很情者最立代想已通并提直题党程展五果料象员革位入常文总次品式活设及管特件长求老头基资边流路级少图山统接知较将组见计别她手角期根论运农指几九区强放决西被干做必战先回则任取据处府目斗海江河湖语话说请读树林村花草茶休信们伸住体位作你他她妈姐好如始打找把投抱拉推提换握扫情快怕恨想思意感忘忙念吃喝叫听唱吗吧呢和知短秋科秒程种积移";

/// 记在设置里的：正在录哪个字库、录哪些字、参照和框的选择。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Prefs {
    pub name: String,
    pub chars: String,
    /// 0 框内淡灰、1 不显示。
    pub refer: usize,
    /// 0 小、1 中、2 大。
    pub boxsize: usize,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs { name: "我的手写".into(), chars: COMMON.into(), refer: 0, boxsize: 1 }
    }
}

pub fn prefs(state: &SharedState) -> Prefs {
    state.inner.lock().ok().and_then(|i| i.profile.settings.extra.get("craft").cloned()).and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
}

pub fn set_prefs(state: &SharedState, p: &Prefs) -> Result<(), String> {
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    inner.profile.settings.extra.insert("craft".into(), serde_json::to_value(p).map_err(|e| e.to_string())?);
    Ok(())
}

static MED: OnceLock<Mutex<Option<Arc<Medians>>>> = OnceLock::new();

/// 标准笔顺数据（读一次就缓存）。
pub fn medians(state: &SharedState) -> Option<Arc<Medians>> {
    let slot = MED.get_or_init(|| Mutex::new(None));
    let mut g = slot.lock().ok()?;
    if g.is_none() {
        let app = state.inner.lock().ok()?.app_dir.clone()?;
        // 字体放在 `app/` 时，笔顺数据在旁边的 `config/` 里
        let dirs = [app.join("hanzi"), app.join("../config/hanzi")];
        *g = dirs.iter().find_map(|d| Medians::open(d).ok()).map(Arc::new);
    }
    g.clone()
}

/// 测试用：直接塞一份笔顺数据。
#[cfg(test)]
pub(crate) fn set_medians(m: Medians) {
    *MED.get_or_init(|| Mutex::new(None)).lock().unwrap() = Some(Arc::new(m));
}

/// GB2312 一级字（3755 个常用字），补全字库时默认补这些。
pub fn common_3755() -> Vec<char> {
    let mut out = Vec::with_capacity(3755);
    for hi in 0xB0u8..=0xD7 {
        for lo in 0xA1u8..=0xFE {
            if hi == 0xD7 && lo > 0xF9 {
                break;
            }
            let b = [hi, lo];
            let (s, _, bad) = encoding_rs::GBK.decode(&b);
            if !bad {
                if let Some(c) = s.chars().next() {
                    out.push(c);
                }
            }
        }
    }
    out
}

/// 去掉重复和非汉字以外的空白，保持顺序。字库只存得下基本平面的字（码位两个字节），扩展区的字、表情不收。
pub fn char_list(s: &str) -> Vec<char> {
    let mut seen = std::collections::HashSet::new();
    s.chars().filter(|c| !c.is_whitespace() && !c.is_control() && storable(*c) && seen.insert(*c)).collect()
}

/// 字库里存得下这个字（码位不超过 U+FFFF，也不是 0）。
pub fn storable(c: char) -> bool {
    (1..=0xFFFF).contains(&(c as u32))
}

/// 写进临时文件并刷到盘上（再换名时断电，换过去的也是完整内容）。
pub(crate) fn write_synced(p: &Path, b: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = std::fs::File::create(p)?;
    f.write_all(b)?;
    f.sync_all()
}

pub fn font_dir(state: &SharedState) -> Result<PathBuf, String> {
    let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    Ok(inner.app_dir.clone().ok_or("没找到字体目录 app/gcodeFonts")?.join("gcodeFonts"))
}

/// 字库名 → 文件名（去掉不能当文件名的字符）。
pub fn file_of(name: &str) -> String {
    let clean: String = name.trim().chars().map(|c| if "\\/:*?\"<>|".contains(c) || c.is_control() { '_' } else { c }).collect();
    format!("{}.gfont", if clean.is_empty() { "我的手写".into() } else { clean })
}

/// 读字库：名字和每个字的笔画。
pub fn read_font(path: &Path) -> Result<(String, Vec<(char, Strokes)>), String> {
    read_font_lossy(path).map(|x| (x.0, x.1))
}

/// 读出来准备整个重写：有字坏了读不出来，重写就彻底没了，先把原文件留一份。
fn read_to_rewrite(p: &Path) -> Result<Vec<(char, Strokes)>, String> {
    if !p.exists() {
        return Ok(Vec::new());
    }
    let (_, all, lost) = read_font_lossy(p)?;
    if lost > 0 {
        keep_old(p).map_err(|e| format!("字库里有 {lost} 个字坏了读不出来，要先备份：{e}"))?;
    }
    Ok(all)
}

/// 同 [`read_font`]，另外说有几个字坏了读不出来。
#[allow(clippy::type_complexity)]
fn read_font_lossy(path: &Path) -> Result<(String, Vec<(char, Strokes)>, usize), String> {
    let mut f = GFont::open(path).map_err(|e| format!("读不了字库：{e}"))?;
    let size = f.header.size.max(1);
    let name = f.header.name.clone();
    let chars: Vec<u16> = f.chars().collect();
    let mut out = Vec::with_capacity(chars.len());
    let mut lost = 0;
    for c in chars {
        // 0 号字是以前把扩展区的字存坏了留下的，不要
        let Some(ch) = char::from_u32(c as u32).filter(|&c| storable(c)) else { continue };
        match f.real_glyph(c) {
            Ok(Some(g)) => out.push((ch, cr::from_glyph(&g, size))),
            _ => lost += 1,
        }
    }
    Ok((name, out, lost))
}

/// 写字库（整个文件重写，先写临时文件再换名，写到一半断电也不会坏）。
pub fn write_font(path: &Path, name: &str, glyphs: &[(char, Strokes)]) -> Result<(), String> {
    let gl: Vec<bh_gfont::Glyph> = glyphs.iter().filter(|(c, s)| !s.is_empty() && storable(*c)).map(|(c, s)| cr::to_glyph(*c, s, SIZE)).collect();
    let bytes = bh_gfont::write_gfont(&header(name, gl.len()), &gl).map_err(|e| format!("写字库失败：{e}"))?;
    swap_file(path, &bytes)
}

/// 自己造的字库的文件头。
fn header(name: &str, count: usize) -> Header {
    let kind = if count >= 3000 { FontKind::Chinese3500 } else { FontKind::Chinese2500 };
    Header {
        version: 5,
        e: bh_gfont::DEFAULT_MAKER.into(),
        kind,
        name: name.into(),
        author: AUTHOR.into(),
        c: String::new(),
        size: SIZE,
        glyph_count: count as i32,
        n: String::new(),
        o: String::new(),
    }
}

/// 整个文件换掉：先写临时文件、刷到盘上，再换名。
fn swap_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("gfont.tmp");
    write_synced(&tmp, bytes).map_err(|e| format!("写字库失败：{e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("写字库失败：{e}"))
}

/// 某个自己的字库里现有的字（没有这个文件就是空的）。
pub fn glyphs(state: &SharedState, name: &str) -> Result<Vec<(char, Strokes)>, String> {
    let p = font_dir(state)?.join(file_of(name));
    if !p.exists() {
        return Ok(Vec::new());
    }
    read_font(&p).map(|x| x.1)
}

/// 要盖掉字体目录里已有的字体：先在旁边留一份（`….gfont.bak`，内容不同的依次是 `.bak2`、`.bak3`……），
/// 把后缀去掉就回来。文件不存在、已经留过一模一样的，不用再留。
pub fn keep_old(p: &Path) -> Result<(), String> {
    let Ok(old) = std::fs::read(p) else {
        return if p.exists() { Err("旧文件读不出来，没法先备份".into()) } else { Ok(()) };
    };
    let baks = std::iter::once("gfont.bak".to_string()).chain((2..).map(|n| format!("gfont.bak{n}")));
    for b in baks.map(|e| p.with_extension(e)) {
        match std::fs::read(&b) {
            Ok(x) if x == old => return Ok(()),
            Ok(_) => continue,
            Err(_) if b.exists() => continue,
            Err(_) => return write_synced(&b, &old).map_err(|e| format!("没备份成旧文件：{e}")),
        }
    }
    Ok(())
}

/// 往这个字库里写之前：不是你自己造的字库（别人的字体恰好同名）就先留一份原件。
fn keep_foreign(p: &Path) -> Result<(), String> {
    match GFont::read_header_and_previews(p, 0) {
        Ok((h, _)) if h.author == AUTHOR => Ok(()),
        _ => keep_old(p),
    }
}

/// 字体目录里已经有这个名字的字库。
pub fn exists(state: &SharedState, name: &str) -> bool {
    font_dir(state).is_ok_and(|d| d.join(file_of(name)).exists())
}

/// 存一个字（有就换掉）；`strokes` 为空就是删掉这个字。返回字库里现在有几个字。
pub fn put(state: &SharedState, name: &str, ch: char, strokes: Strokes) -> Result<usize, String> {
    if !storable(ch) {
        return Err(format!("「{ch}」是扩展区的字或表情，字库存不下"));
    }
    let p = font_dir(state)?.join(file_of(name));
    // 自己造的字库只换这一个字，别的字原样搬：几千字的字库全部解开再压一遍，每存一个字都要等
    if let Ok(old) = std::fs::read(&p) {
        let g = (!strokes.is_empty()).then(|| cr::to_glyph(ch, &strokes, SIZE));
        if let Ok(Some((bytes, n))) = bh_gfont::replace_glyph(old, ch as u16, g.as_ref(), |n| header(name, n)) {
            swap_file(&p, &bytes)?;
            return Ok(n);
        }
    }
    let mut all = read_to_rewrite(&p)?;
    keep_foreign(&p)?;
    all.retain(|(c, _)| *c != ch);
    if !strokes.is_empty() {
        all.push((ch, strokes));
    }
    write_font(&p, name, &all)?;
    Ok(all.len())
}

/// 一次存很多个字，有的就换掉。换掉别的字之前，原来的字库在旁边另存一份（`….gfont.bak`），后悔了把 `.bak` 去掉就回来。
pub fn put_many(state: &SharedState, name: &str, items: Vec<(char, Strokes)>) -> Result<usize, String> {
    let p = font_dir(state)?.join(file_of(name));
    let mut all = read_to_rewrite(&p)?;
    if items.iter().any(|(ch, _)| all.iter().any(|(c, _)| c == ch)) {
        keep_old(&p).map_err(|e| format!("换掉旧字之前要先备份字库：{e}"))?;
    } else {
        keep_foreign(&p)?;
    }
    for (ch, s) in items.into_iter().filter(|(c, _)| storable(*c)) {
        all.retain(|(c, _)| *c != ch);
        if !s.is_empty() {
            all.push((ch, s));
        }
    }
    write_font(&p, name, &all)?;
    Ok(all.len())
}

/// 你造过的字库（文件头作者是 [`AUTHOR`]）：名字和字数。
pub fn mine(state: &SharedState) -> Vec<(String, usize)> {
    let Ok(dir) = font_dir(state) else { return Vec::new() };
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<(String, usize)> = rd
        .flatten()
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("gfont"))
        .filter_map(|e| GFont::read_header_and_previews(e.path(), 0).ok())
        .filter(|(h, _)| h.author == AUTHOR)
        .map(|(h, _)| (h.name, h.glyph_count.max(0) as usize))
        .collect();
    v.sort();
    v
}

/// 一键整理一个字：有标准笔顺就删杂线、接断笔、排笔顺；没有就只删杂线。`photo` 为真时先在急拐处断开（拍照取的中线）。
pub fn tidy(state: &SharedState, ch: char, st: &Strokes, photo: bool) -> (Strokes, usize, usize) {
    let med = medians(state);
    cr::tidy(st, med.as_ref().and_then(|m| m.get(ch)), 0.03, photo)
}

/// 照片取出的中线 → 笔画：有标准笔画就照着描（笔顺最准），没有就删杂线了事。
pub fn from_photo(state: &SharedState, ch: char, skel: &Strokes) -> Strokes {
    match reference(state, ch) {
        Some(r) => cr::guided(skel, &r),
        None => tidy(state, ch, skel, true).0,
    }
}

pub fn reference(state: &SharedState, ch: char) -> Option<Strokes> {
    medians(state).and_then(|m| m.get(ch).cloned())
}

// ---------------- 模板纸 ----------------

/// 模板纸版面（A4，毫米）。
pub mod sheet {
    pub const W: f32 = 210.0;
    pub const H: f32 = 297.0;
    /// 四角黑方块：左上角位置和边长。
    pub const MARK: f32 = 8.0;
    pub const MARKS: [[f32; 2]; 4] = [[10.0, 10.0], [192.0, 10.0], [192.0, 279.0], [10.0, 279.0]];
    pub const CELL: f32 = 15.0;
    pub const PITCH_X: f32 = 17.0;
    pub const PITCH_Y: f32 = 21.0;
    pub const COLS: usize = 10;
    pub const ROWS: usize = 11;
    pub const LEFT: f32 = 21.0;
    pub const TOP: f32 = 30.0;
    pub const PER_PAGE: usize = COLS * ROWS;

    /// 第 k 个格子（这一页里）的写字框。
    pub fn cell(k: usize) -> [f32; 4] {
        let (r, c) = (k / COLS, k % COLS);
        let (x, y) = (LEFT + c as f32 * PITCH_X, TOP + r as f32 * PITCH_Y);
        [x, y, x + CELL, y + CELL]
    }

    pub fn mark_center(i: usize) -> [f32; 2] {
        [MARKS[i][0] + MARK / 2.0, MARKS[i][1] + MARK / 2.0]
    }
}

pub fn pages(n: usize) -> usize {
    n.div_ceil(sheet::PER_PAGE).max(1)
}

/// 3×5 的小数字，印页码用。
const DIGITS: [u16; 10] = [0x7B6F, 0x2492, 0x73E7, 0x73CF, 0x5BC9, 0x79CF, 0x79EF, 0x7249, 0x7BEF, 0x7BCF];

/// 印一页模板纸（PNG，150 dpi）：四角黑方块、每格上面印小字说明写什么。
/// 模板纸存成什么文件名：带上字库名，换个字库再印不会盖掉。
pub fn sheet_name(font: &str, page: usize) -> String {
    let f = file_of(font);
    format!("造字模板纸-{}-第{}页.png", f.trim_end_matches(".gfont"), page + 1)
}

pub fn sheet_png(state: &SharedState, chars: &[char], page: usize) -> Result<Vec<u8>, String> {
    let dpi = 150.0;
    let k = dpi / 25.4;
    let (w, h) = ((sheet::W * k) as u32, (sheet::H * k) as u32);
    let mut img = image::GrayImage::from_pixel(w, h, image::Luma([255]));
    let px = |v: f32| (v * k).round() as i64;
    let fill = |img: &mut image::GrayImage, x0: i64, y0: i64, x1: i64, y1: i64, v: u8| {
        for y in y0.max(0)..y1.min(h as i64) {
            for x in x0.max(0)..x1.min(w as i64) {
                img.put_pixel(x as u32, y as u32, image::Luma([v]));
            }
        }
    };
    for m in sheet::MARKS {
        fill(&mut img, px(m[0]), px(m[1]), px(m[0] + sheet::MARK), px(m[1] + sheet::MARK), 0);
    }
    // 页码：顶上居中
    let label = format!("{}", page + 1);
    let dot = px(1.0).max(2);
    let lx = (w as i64 - label.len() as i64 * 4 * dot) / 2;
    for (i, ch) in label.chars().enumerate() {
        let bits = DIGITS[ch.to_digit(10).unwrap_or(0) as usize];
        for r in 0..5 {
            for c in 0..3 {
                if bits >> (14 - (r * 3 + c)) & 1 != 0 {
                    let (x, y) = (lx + (i as i64 * 4 + c) * dot, px(14.0) + r * dot);
                    fill(&mut img, x, y, x + dot, y + dot, 60);
                }
            }
        }
    }
    let med = medians(state);
    let line = |img: &mut image::GrayImage, a: [f32; 2], b: [f32; 2], v: u8, r: f32| {
        let len = ((b[0] - a[0]).hypot(b[1] - a[1]) * k * 2.0).ceil().max(1.0) as usize;
        for s in 0..=len {
            let t = s as f32 / len as f32;
            let (x, y) = ((a[0] + (b[0] - a[0]) * t) * k, (a[1] + (b[1] - a[1]) * t) * k);
            let rr = (r * k).max(0.6);
            for yy in (y - rr).floor() as i64..=(y + rr).ceil() as i64 {
                for xx in (x - rr).floor() as i64..=(x + rr).ceil() as i64 {
                    if xx >= 0 && yy >= 0 && (xx as u32) < w && (yy as u32) < h && ((xx as f32 - x).hypot(yy as f32 - y)) <= rr {
                        let p = img.get_pixel_mut(xx as u32, yy as u32);
                        p.0[0] = p.0[0].min(v);
                    }
                }
            }
        }
    };
    let on_page: Vec<char> = chars.iter().skip(page * sheet::PER_PAGE).take(sheet::PER_PAGE).copied().collect();
    for (i, ch) in on_page.iter().enumerate() {
        let c = sheet::cell(i);
        // 浅灰细框，切字时往里收一点，不会切进来
        for (a, b) in [([c[0], c[1]], [c[2], c[1]]), ([c[2], c[1]], [c[2], c[3]]), ([c[2], c[3]], [c[0], c[3]]), ([c[0], c[3]], [c[0], c[1]])] {
            line(&mut img, a, b, 175, 0.12);
        }
        // 框上面印小字（用标准笔画画，不用装字体）
        if let Some(s) = med.as_ref().and_then(|m| m.get(*ch)) {
            let (sx, sy, sz) = (c[0], c[1] - 4.6, 4.2);
            for st in s {
                for w2 in st.windows(2) {
                    line(&mut img, [sx + w2[0][0] * sz, sy + w2[0][1] * sz], [sx + w2[1][0] * sz, sy + w2[1][1] * sz], 110, 0.18);
                }
            }
        }
    }
    let mut out = Vec::new();
    image::DynamicImage::ImageLuma8(img).write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).map_err(|e| e.to_string())?;
    Ok(out)
}

fn gray(rgba: &[u8]) -> Vec<u8> {
    rgba.chunks(4).map(|p| ((p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114) / 1000) as u8).collect()
}

/// 找模板纸四角的黑方块（照片像素，左上、右上、右下、左下）。
pub fn find_marks(rgba: &[u8], w: u32, h: u32) -> Result<[Pt; 4], String> {
    if w < 16 || h < 16 || rgba.len() < w as usize * h as usize * 4 {
        return Err("照片太小或不完整，找不到四角的黑方块".into());
    }
    let g = gray(rgba);
    let (w, h) = (w as usize, h as usize);
    let s = (w.max(h) as f32 / 800.0).max(1.0);
    let (sw, sh) = (((w as f32 / s) as usize).max(1), ((h as f32 / s) as usize).max(1));
    let mut small = vec![255u8; sw * sh];
    for y in 0..sh {
        for x in 0..sw {
            small[y * sw + x] = g[((y as f32 * s) as usize).min(h - 1) * w + ((x as f32 * s) as usize).min(w - 1)];
        }
    }
    let mut sorted = small.clone();
    sorted.sort_unstable();
    let paper = sorted[sorted.len() * 7 / 10] as i32;
    let thr = (paper / 2).clamp(40, 110) as u8;
    let mut seen = vec![false; sw * sh];
    let mut blobs: Vec<([f32; 2], [usize; 4], usize)> = Vec::new();
    for start in 0..sw * sh {
        if seen[start] || small[start] > thr {
            continue;
        }
        let mut st = vec![start];
        seen[start] = true;
        let (mut n, mut sx, mut sy) = (0usize, 0f32, 0f32);
        let mut bb = [usize::MAX, usize::MAX, 0, 0];
        while let Some(i) = st.pop() {
            let (x, y) = (i % sw, i / sw);
            n += 1;
            sx += x as f32;
            sy += y as f32;
            bb = [bb[0].min(x), bb[1].min(y), bb[2].max(x), bb[3].max(y)];
            for (dx, dy) in [(1i64, 0i64), (-1, 0), (0, 1), (0, -1)] {
                let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                if nx >= 0 && ny >= 0 && (nx as usize) < sw && (ny as usize) < sh {
                    let j = ny as usize * sw + nx as usize;
                    if !seen[j] && small[j] <= thr {
                        seen[j] = true;
                        st.push(j);
                    }
                }
            }
        }
        let (bw, bh) = ((bb[2] - bb[0] + 1) as f32, (bb[3] - bb[1] + 1) as f32);
        let side = bw.max(bh);
        let fill = n as f32 / (bw * bh);
        if fill > 0.7 && bw / bh > 0.6 && bw / bh < 1.6 && side > sw.min(sh) as f32 * 0.015 && side < sw.min(sh) as f32 * 0.12 {
            blobs.push(([sx / n as f32, sy / n as f32], bb, n));
        }
    }
    let corners = [[0.0, 0.0], [sw as f32, 0.0], [sw as f32, sh as f32], [0.0, sh as f32]];
    let mut out = [[0.0f32; 2]; 4];
    for (i, c) in corners.iter().enumerate() {
        let pick = blobs
            .iter()
            .filter(|b| {
                // 各在自己那个角的四分之一里
                let (l, t) = (b.0[0] < sw as f32 / 2.0, b.0[1] < sh as f32 / 2.0);
                matches!((i, l, t), (0, true, true) | (1, false, true) | (2, false, false) | (3, true, false))
            })
            .min_by(|a, b| (a.0[0] - c[0]).hypot(a.0[1] - c[1]).total_cmp(&(b.0[0] - c[0]).hypot(b.0[1] - c[1])))
            .ok_or("没找到模板纸四角的黑方块。请把整张纸拍进去，四个角的黑方块都要拍清楚")?;
        out[i] = [pick.0[0] * s, pick.0[1] * s];
    }
    Ok(out)
}

/// 照片上一块地方（毫米方框，经 `h` 换到照片像素）取成 `n`×`n` 的灰度小图，顺便把透视拉正。
fn sample(g: &[u8], w: usize, h: usize, m: &Mat, b: [f32; 4], n: usize) -> Vec<u8> {
    let mut out = vec![255u8; n * n];
    for y in 0..n {
        for x in 0..n {
            let mm = [b[0] + (b[2] - b[0]) * (x as f32 + 0.5) / n as f32, b[1] + (b[3] - b[1]) * (y as f32 + 0.5) / n as f32];
            let p = apply(m, mm);
            let (fx, fy) = (p[0] - 0.5, p[1] - 0.5);
            let (x0, y0) = (fx.floor(), fy.floor());
            if x0 < 0.0 || y0 < 0.0 || x0 as usize + 1 >= w || y0 as usize + 1 >= h {
                continue;
            }
            let (tx, ty) = (fx - x0, fy - y0);
            let at = |xx: usize, yy: usize| g[yy * w + xx] as f32;
            let (xi, yi) = (x0 as usize, y0 as usize);
            let v = at(xi, yi) * (1.0 - tx) * (1.0 - ty) + at(xi + 1, yi) * tx * (1.0 - ty) + at(xi, yi + 1) * (1.0 - tx) * ty + at(xi + 1, yi + 1) * tx * ty;
            out[y * n + x] = v as u8;
        }
    }
    out
}

/// 一格灰度小图里的字取中线成笔画（0～1 方格）。没有墨就是空的。
pub fn extract(cell: &[u8], n: usize) -> Strokes {
    let mut s = cell.to_vec();
    s.sort_unstable();
    let paper = s[s.len() * 3 / 4] as f32;
    let ink = s[s.len() / 100] as f32;
    // 没有明显比纸深的就是空格
    if paper - ink < 60.0 {
        return Vec::new();
    }
    // 底色校正到白，墨压到黑，免得拍照的阴影被当成笔画
    let g: Vec<u8> = cell
        .iter()
        .map(|&v| {
            let t = ((v as f32 - ink) / (paper - ink).max(1.0)).clamp(0.0, 1.0);
            if t > 0.55 {
                255
            } else {
                (t / 0.55 * 255.0) as u8
            }
        })
        .collect();
    let canvas = RasterCanvas { width: n, height: n, dot_gray: g.clone(), gray: g, downsample_scale: 1.0 };
    let opts = LineArtOpts { width_mm: 15.0, force_single: true, ..preset(1) };
    let polys = convert(&canvas, &opts, &[]).polys;
    let st: Strokes = polys.into_iter().map(|l| l.into_iter().map(|p| [p[0] / 15.0, p[1] / 15.0]).collect::<Vec<_>>()).filter(|l: &Vec<[f32; 2]>| l.len() >= 2).collect();
    st.into_iter().map(|l| cr::smooth(&l, 1)).collect()
}

/// 从照片切出来的一个字。
#[derive(Debug, Clone, PartialEq)]
pub struct Cut {
    pub ch: char,
    pub strokes: Strokes,
    /// 有把握：认字的把握够高，形状也和这个字的标准笔画对得上。
    pub sure: bool,
}

/// 和标准字差过这么多，多半不是这个字（写错格、认错字、糊了）。
const UNLIKE: f32 = 0.075;

/// 纸的毫米 → 照片像素。`turn` 是照片里的纸顺时针转了几个 90°。
fn sheet_map(marks: &[Pt; 4], turn: usize) -> Result<Mat, String> {
    let mm: Vec<Pt> = (0..4).map(sheet::mark_center).collect();
    let to: Vec<Pt> = (0..4).map(|i| marks[(i + turn) % 4]).collect();
    homography(&mm, &to).ok_or_else(|| "四角黑方块位置不对，算不出纸的位置".into())
}

fn cell_strokes(g: &[u8], w: u32, h: u32, m: &Mat, i: usize) -> Strokes {
    let c = sheet::cell(i);
    // 往里收 1 毫米，避开框线
    let n = 128;
    extract(&sample(g, w as usize, h as usize, m, [c[0] + 1.0, c[1] + 1.0, c[2] - 1.0, c[3] - 1.0], n), n)
}

/// 照片里是第几页模板纸、纸转了几个 90°。
#[derive(Debug, Clone, PartialEq)]
pub struct Guess {
    pub page: usize,
    pub turn: usize,
    /// 比第二像的明显更像；为假就该问人。
    pub sure: bool,
    /// 每一页最像的转向。
    turns: Vec<usize>,
}

impl Guess {
    /// 人说了是第几页：转向跟着这一页走。
    pub fn on_page(&self, page: usize) -> Guess {
        Guess { page, turn: self.turns.get(page).copied().unwrap_or(0), sure: true, turns: self.turns.clone() }
    }
}

/// 抽十几个写了字的格子，和每一页该写的字比一比，看是第几页、纸是不是横着倒着拍的。
/// 四个角的黑方块一模一样，光看它们分不出来，照错的切会把整页的字存到别的字名下。
pub fn find_sheet(state: &SharedState, rgba: &[u8], w: u32, h: u32, chars: &[char], stop: &dyn Fn() -> bool) -> Result<Guess, String> {
    let marks = find_marks(rgba, w, h)?;
    let Some(med) = medians(state) else { return Ok(Guess { page: 0, turn: 0, sure: false, turns: vec![0; pages(chars.len())] }) };
    guess(&med, &gray(rgba), w, h, &marks, chars, stop)
}

fn guess(med: &Medians, g: &[u8], w: u32, h: u32, marks: &[Pt; 4], chars: &[char], stop: &dyn Fn() -> bool) -> Result<Guess, String> {
    const TAKE: usize = 14;
    let np = pages(chars.len());
    // [页][转向] = 平均差多少
    let mut score = vec![[1.0f32; 4]; np];
    for turn in 0..4 {
        let m = sheet_map(marks, turn)?;
        let mut got = Vec::new();
        // 跳着抽，整张纸都抽得到
        for k in 0..sheet::PER_PAGE {
            if stop() {
                return Err(bh_ocr::HALTED.into());
            }
            let i = k * 37 % sheet::PER_PAGE;
            let st = cell_strokes(g, w, h, &m, i);
            if !st.is_empty() {
                got.push((i, st));
                if got.len() >= TAKE {
                    break;
                }
            }
        }
        if got.is_empty() {
            continue;
        }
        for (p, sc) in score.iter_mut().enumerate() {
            // 该是空白的格子里有字：不像这一页
            let one = |(i, st): &(usize, Strokes)| match chars.get(p * sheet::PER_PAGE + i) {
                Some(c) => med.get(*c).map(|r| cr::unlike(st, r).min(0.3)),
                None => Some(0.3),
            };
            let v: Vec<f32> = got.iter().filter_map(one).collect();
            if !v.is_empty() {
                sc[turn] = v.iter().sum::<f32>() / v.len() as f32;
            }
        }
    }
    let mut all: Vec<(f32, usize, usize)> = score.iter().enumerate().flat_map(|(p, s)| (0..4).map(move |t| (s[t], p, t))).collect();
    all.sort_by(|a, b| a.0.total_cmp(&b.0));
    let turns = score.iter().map(|s| (0..4).min_by(|&a, &b| s[a].total_cmp(&s[b])).unwrap_or(0)).collect();
    let (a, b) = (all[0], all[1]);
    Ok(Guess { page: a.1, turn: a.2, sure: a.0 < UNLIKE && a.0 < b.0 * 0.8, turns })
}

/// 拍的模板纸切成单字：按四角黑方块对位，每格取中线，再按标准笔顺整理。`at` 是第几页、纸怎么转的，见 [`find_sheet`]。
pub fn cut_sheet(state: &SharedState, rgba: &[u8], w: u32, h: u32, chars: &[char], at: &Guess, stop: &dyn Fn() -> bool) -> Result<Vec<Cut>, String> {
    let marks = find_marks(rgba, w, h)?;
    let m = sheet_map(&marks, at.turn)?;
    let page = at.page;
    let g = gray(rgba);
    let on_page: Vec<char> = chars.iter().skip(page * sheet::PER_PAGE).take(sheet::PER_PAGE).copied().collect();
    let mut out = Vec::new();
    for (i, ch) in on_page.iter().enumerate() {
        if stop() {
            return Err(bh_ocr::HALTED.into());
        }
        let st = cell_strokes(&g, w, h, &m, i);
        if st.is_empty() {
            continue;
        }
        // 收进来的 1 毫米补回去：方格还是整个框
        let k = (sheet::CELL - 2.0) / sheet::CELL;
        let o = 1.0 / sheet::CELL;
        let st: Strokes = st.into_iter().map(|l| l.into_iter().map(|p| [p[0] * k + o, p[1] * k + o]).collect()).collect();
        out.push(cut_one(state, *ch, &st, true));
    }
    Ok(out)
}

fn cut_one(state: &SharedState, ch: char, st: &Strokes, sure: bool) -> Cut {
    let sure = sure && reference(state, ch).is_none_or(|r| cr::unlike(st, &r) < UNLIKE);
    Cut { ch, strokes: from_photo(state, ch, st), sure }
}

/// 手稿、白纸：按识别出的每个字的框切出来（框放大成正方形），取中线再整理。斜着写的行先转正。同一个字写了好几遍，取最有把握的。
pub fn cut_ocr(state: &SharedState, rgba: &[u8], w: u32, h: u32, doc: &OcrDoc, stop: &dyn Fn() -> bool) -> Result<Vec<Cut>, String> {
    let g = gray(rgba);
    let ident: Mat = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
    let n = 128;
    let mut out: Vec<Cut> = Vec::new();
    for l in &doc.lines {
        for c in &l.chars {
            if stop() {
                return Err(bh_ocr::HALTED.into());
            }
            let Some(ch) = c.text.chars().next() else { continue };
            if ch.is_whitespace() || ch.is_ascii_punctuation() || !storable(ch) {
                continue;
            }
            let had = out.iter().position(|o| o.ch == ch);
            if had.is_some_and(|i| out[i].sure) {
                continue;
            }
            // 斜行：在转正后的坐标里切
            let (b, m) = match &l.slant {
                Some(s) => {
                    let (f, o) = (s.flatten(c.bbox), s.flat());
                    let (p, x, y) = (s.to_page([0.0, 0.0]), s.to_page([1.0, 0.0]), s.to_page([0.0, 1.0]));
                    ([f[0] - o[0], f[1] - o[1], f[2] - o[0], f[3] - o[1]], [x[0] - p[0], y[0] - p[0], p[0], x[1] - p[1], y[1] - p[1], p[1], 0.0, 0.0, 1.0].map(f64::from))
                }
                None => (c.bbox, ident),
            };
            let side = (b[2] - b[0]).max(b[3] - b[1]) * 1.2;
            if side < 8.0 {
                continue;
            }
            let (cx, cy) = ((b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0);
            let sq = [cx - side / 2.0, cy - side / 2.0, cx + side / 2.0, cy + side / 2.0];
            let img = sample(&g, w as usize, h as usize, &m, sq, n);
            let st = extract(&img, n);
            if !st.is_empty() {
                // 字在方格里留一圈边，和田字格里写的差不多大
                let st: Strokes = st.into_iter().map(|l| l.into_iter().map(|p| [0.08 + p[0] * 0.84, 0.08 + p[1] * 0.84]).collect()).collect();
                let cut = cut_one(state, ch, &st, c.conf >= 0.6);
                match had {
                    Some(i) if cut.sure => out[i] = cut,
                    Some(_) => {}
                    None => out.push(cut),
                }
            }
        }
    }
    Ok(out)
}

// ---------------- 补全字库 ----------------

/// 从自己的字学到的风格，和能用来学的字数。
pub fn style_of(state: &SharedState, mine: &[(char, Strokes)]) -> Style {
    let Some(med) = medians(state) else { return Style::default() };
    let pairs: Vec<(Strokes, Strokes)> = mine.iter().filter_map(|(c, s)| med.get(*c).map(|r| (cr::auto_order(s, r), r.clone()))).collect();
    cr::learn(&pairs)
}

/// 第二步：训练小网络学你每一笔的写法（几秒钟）。字太少不训练；训出来不比第一步强也照样返回，由 `useful()` 决定用不用。
pub fn train_net(state: &SharedState, mine: &[(char, Strokes)], style: &Style, stop: &dyn Fn() -> bool) -> Option<Net> {
    let med = medians(state)?;
    let pairs: Vec<(Strokes, Strokes)> = mine.iter().filter_map(|(c, s)| med.get(*c).map(|r| (cr::auto_order(s, r), r.clone()))).collect();
    bh_gfont::learn::train(&pairs, style, stop)
}

/// 补一个字看效果。
pub fn sample_glyph(state: &SharedState, ch: char, style: &Style, net: Option<&Net>, mine: &[(char, Strokes)]) -> Option<Strokes> {
    let med = medians(state)?;
    cr::generate_with(ch, &med, style, net, mine)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Done {
    /// 你写的、补出来的、没有标准笔画补不了的。
    pub written: usize,
    pub made: usize,
    pub missing: Vec<char>,
    pub file: String,
}

/// 补全整套字库：你写过的照用，其余按你的风格补，存成新字库。`progress` 收到已处理的字数；`stop` 返回真就停，什么都不存。
#[allow(clippy::too_many_arguments)]
pub fn complete(state: &SharedState, src: &str, out: &str, chars: &[char], style: &Style, net: Option<&Net>, stop: &dyn Fn() -> bool, progress: impl Fn(usize)) -> Result<Done, String> {
    let med = medians(state).ok_or("没有标准笔顺数据（config/hanzi/medians.bin），不能补字")?;
    // 名字不同、文件却是同一个（大小写不同、被换成 _ 的字符）：会把补出来的字写进原字库，混成「自己写的」，改不回来
    if file_of(src).to_lowercase() == file_of(out).to_lowercase() {
        return Err(format!("新字库「{out}」和原字库是同一个文件，换个名字"));
    }
    let mine = glyphs(state, src)?;
    if mine.is_empty() {
        return Err(format!("字库「{src}」里还没有字，先录几十个字"));
    }
    let have: std::collections::HashMap<char, &Strokes> = mine.iter().map(|(c, s)| (*c, s)).collect();
    let mut all: Vec<(char, Strokes)> = Vec::with_capacity(chars.len() + mine.len());
    let (mut written, mut made, mut missing) = (0, 0, Vec::new());
    for (i, &ch) in chars.iter().enumerate() {
        if stop() {
            return Err(bh_ocr::HALTED.into());
        }
        if let Some(s) = have.get(&ch) {
            all.push((ch, (*s).clone()));
            written += 1;
        } else if let Some(s) = cr::generate_with(ch, &med, style, net, &mine) {
            all.push((ch, s));
            made += 1;
        } else {
            missing.push(ch);
        }
        if i % 50 == 0 {
            progress(i);
        }
    }
    // 写过但不在字表里的（标点、英文……）也带上
    for (c, s) in &mine {
        if !chars.contains(c) {
            all.push((*c, s.clone()));
            written += 1;
        }
    }
    let file = file_of(out);
    let to = font_dir(state)?.join(&file);
    keep_old(&to)?;
    write_font(&to, out, &all)?;
    progress(chars.len());
    Ok(Done { written, made, missing, file })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::kit;
    use bh_config::model::MachineType;

    fn line(a: Pt, b: Pt) -> Vec<Pt> {
        (0..=8).map(|i| {
            let t = i as f32 / 8.0;
            [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
        }).collect()
    }

    fn with_app(name: &str) -> crate::testkit::Kit {
        let k = kit(name, MachineType::Grbl);
        let app = k.dir.join("app");
        std::fs::create_dir_all(app.join("gcodeFonts")).unwrap();
        k.state.inner.lock().unwrap().app_dir = Some(app);
        k
    }

    fn med() -> Medians {
        let mut m = Medians::default();
        m.insert('十', vec![line([0.15, 0.5], [0.85, 0.5]), line([0.5, 0.12], [0.5, 0.9])]);
        m.insert('一', vec![line([0.12, 0.5], [0.88, 0.5])]);
        m.insert('二', vec![line([0.25, 0.3], [0.75, 0.3]), line([0.15, 0.72], [0.85, 0.72])]);
        m.insert('土', vec![line([0.25, 0.4], [0.75, 0.4]), line([0.5, 0.15], [0.5, 0.82]), line([0.12, 0.82], [0.88, 0.82])]);
        m.insert('王', vec![line([0.2, 0.2], [0.8, 0.2]), line([0.25, 0.5], [0.75, 0.5]), line([0.5, 0.2], [0.5, 0.82]), line([0.12, 0.82], [0.88, 0.82])]);
        m
    }

    #[test]
    fn common_list_and_names() {
        let c = common_3755();
        assert_eq!(c.len(), 3755);
        assert_eq!((c[0], c[3754]), ('啊', '座'));
        assert_eq!(char_list("一二 二三\n一"), vec!['一', '二', '三']);
        assert_eq!(file_of("我/的:字"), "我_的_字.gfont");
        assert!(COMMON.chars().count() >= 300);
    }

    /// 录 20 个字：存盘、读回来、笔画顺序和写的时候一样，字体目录扫得到、能排版出刀路。
    #[test]
    fn twenty_written_chars_save_and_write() {
        let k = with_app("craft_save");
        let chars: Vec<char> = "一二三四五六七八九十的是在不了有和人这中".chars().collect();
        for (i, ch) in chars.iter().enumerate() {
            let st = vec![line([0.1, 0.2 + i as f32 * 0.01], [0.9, 0.3]), line([0.5, 0.1], [0.48, 0.9])];
            put(&k.state, "我的手写", *ch, st).unwrap();
        }
        let back = glyphs(&k.state, "我的手写").unwrap();
        assert_eq!(back.len(), 20);
        let (_, s) = back.iter().find(|(c, _)| *c == '五').unwrap();
        assert!((s[0][0][1] - 0.24).abs() < 0.01 && s[1][0][0] > 0.45, "第一笔还是第一笔：{s:?}");
        assert_eq!(mine(&k.state), vec![("我的手写".to_string(), 20)]);
        // 删一个字
        assert_eq!(put(&k.state, "我的手写", '中', Vec::new()).unwrap(), 19);
        // 扫字体、拿这款字排版
        let fonts = crate::commands_ext::reload_engine_fonts(&k.state).unwrap();
        assert!(fonts.iter().any(|f| f == "我的手写.gfont"), "{fonts:?}");
        let req: crate::UpsertTextReq = serde_json::from_value(serde_json::json!({
            "id":null,"name":"字","text":"一二三","xMm":20.0,"yMm":20.0,"widthMm":120.0,"sizeMm":8.0,"spaceMm":1.0,"lineGapOffsetMm":1.0,"rotationDeg":0.0,
            "fonts":["我的手写.gfont"],"chances":[100],"autoGp":false,"gpNum":0,"firstLineAlign":"LEFT"
        })).unwrap();
        crate::excel_upsert_text(&k.state, req).unwrap();
        let g = k.gcode(0).unwrap();
        assert!(g.lines().filter(|l| l.starts_with("G1") || l.starts_with("G01")).count() > 6, "排出刀路");
    }

    /// 只换一个字和全部重写出来的文件一模一样：新字、换字、删字、删光、从几十个字往上加。
    #[test]
    fn saving_one_char_matches_a_full_rewrite() {
        let k = with_app("craft_one");
        let p = font_dir(&k.state).unwrap().join(file_of("甲"));
        let full = p.with_file_name("全.gfont");
        let mut all: Vec<(char, Strokes)> = Vec::new();
        let st = |i: usize| -> Strokes { (0..1 + i % 7).map(|j| line([0.1, 0.05 * j as f32 + 0.001 * i as f32], [0.9, 0.4])).collect() };
        let chars: Vec<char> = common_3755().into_iter().take(60).collect();
        let steps = chars.iter().enumerate().map(|(i, c)| (*c, st(i))).chain([(chars[3], st(6)), (chars[59], st(2)), (chars[10], Vec::new()), ('没', Vec::new())]);
        for (c, s) in steps {
            all.retain(|x| x.0 != c);
            if !s.is_empty() {
                all.push((c, s.clone()));
            }
            assert_eq!(put(&k.state, "甲", c, s).unwrap(), all.len());
            write_font(&full, "甲", &all).unwrap();
            assert!(std::fs::read(&p).unwrap() == std::fs::read(&full).unwrap(), "存「{c}」后和全部重写的不一样");
        }
        assert!(!p.with_extension("gfont.bak").exists(), "自己的字库不用每次备份");
        for c in all.iter().map(|x| x.0).collect::<Vec<_>>() {
            put(&k.state, "甲", c, Vec::new()).unwrap();
        }
        assert_eq!(glyphs(&k.state, "甲").unwrap(), Vec::new());
        assert_eq!(put(&k.state, "甲", '回', st(1)).unwrap(), 1);
    }

    #[test]
    #[ignore = "量耗时"]
    fn time_saving_into_a_big_font() {
        let k = with_app("craft_time");
        let src = std::env::var("BH_FONT").unwrap();
        let all = read_font(Path::new(&src)).unwrap().1;
        let p = font_dir(&k.state).unwrap().join(file_of("大"));
        write_font(&p, "大", &all).unwrap();
        println!("{} 字，{} 字节", all.len(), std::fs::metadata(&p).unwrap().len());
        for (c, s) in all.iter().take(5) {
            let t = std::time::Instant::now();
            let mut v = read_font(&p).unwrap().1;
            let a = t.elapsed();
            v.retain(|x| x.0 != *c);
            v.push((*c, s.clone()));
            write_font(&p, "大", &v).unwrap();
            let b = t.elapsed();
            let t = std::time::Instant::now();
            put(&k.state, "大", *c, s.clone()).unwrap();
            println!("全部重写 {b:?}（其中读 {a:?}），只换一个 {:?}", t.elapsed());
        }
    }

    /// 验收：自己造的字整理以后，06 笔锋、08 连笔照常起作用。
    #[test]
    fn own_font_works_with_tips_and_linking() {
        let k = with_app("craft_tip");
        let m = med();
        for c in "十二土王一".chars() {
            put(&k.state, "手", c, m.get(c).unwrap().clone()).unwrap();
        }
        crate::commands_ext::reload_engine_fonts(&k.state).unwrap();
        let first = std::cell::Cell::new(true);
        let write = |link: u8| {
            k.state.doc.lock().unwrap().engine.as_mut().unwrap().fs.morph = Some(bh_config::model::Morph { link, ..Default::default() });
            let req: crate::UpsertTextReq = serde_json::from_value(serde_json::json!({
                "id":if first.replace(false) { serde_json::Value::Null } else { serde_json::json!(0) },"name":"字","text":"十二土王一十二土王","xMm":20.0,"yMm":20.0,"widthMm":150.0,"sizeMm":10.0,"spaceMm":1.0,"lineGapOffsetMm":1.0,"rotationDeg":0.0,
                "fonts":["手.gfont"],"chances":[100],"autoGp":false,"gpNum":0,"firstLineAlign":"LEFT"
            })).unwrap();
            crate::excel_upsert_text(&k.state, req).unwrap();
            k.gcode(0).unwrap()
        };
        let lifts = |g: &str| g.lines().filter(|l| l.starts_with("G0")).count();
        let (plain, linked) = (write(0), write(5));
        assert!(lifts(&linked) < lifts(&plain), "连笔以后抬笔少了：{} → {}", lifts(&plain), lifts(&linked));
        // 笔锋：落笔深浅跟着走
        {
            let mut i = k.state.inner.lock().unwrap();
            i.profile.grbl.kind = Some(bh_config::model::GrblType::Stepper);
            (i.profile.grbl.z_on, i.profile.grbl.z_off) = (5.0, 0.0);
            let (_, [start, mid, end]) = crate::tip::PRESETS[1];
            i.profile.settings.extra.insert("tip".into(), serde_json::to_value(crate::tip::TipSet { on: true, start, mid, end, ..Default::default() }).unwrap());
        }
        let g = write(0);
        let zs: std::collections::BTreeSet<i32> = g.lines().filter(|l| l.starts_with("G1") && l.contains('Z')).filter_map(|l| l.split('Z').nth(1)?.split(['F', ' ']).next()?.parse::<f32>().ok()).map(|z| (z * 10.0) as i32).collect();
        assert!(zs.len() >= 3, "笔锋有轻有重：{zs:?}");
    }

    /// 合成一张拍歪了的模板纸照片：四角找得到、每格切出来的笔画对得上。
    #[test]
    fn photographed_template_is_cut_into_right_cells() {
        let k = with_app("craft_sheet");
        set_medians(med());
        let chars: Vec<char> = "十一二土王".chars().collect();
        let png = sheet_png(&k.state, &chars, 0).unwrap();
        let page = image::load_from_memory(&png).unwrap().to_luma8();
        let (pw, ph) = page.dimensions();
        let kpx = pw as f32 / sheet::W;
        // 在格子里「写」字：照标准笔画画粗线
        let mut page = page;
        for (i, ch) in chars.iter().enumerate() {
            if *ch == '一' {
                continue;
            }
            let c = sheet::cell(i);
            for st in med().get(*ch).unwrap() {
                for w2 in st.windows(2) {
                    for s in 0..=60 {
                        let t = s as f32 / 60.0;
                        let p = [w2[0][0] + (w2[1][0] - w2[0][0]) * t, w2[0][1] + (w2[1][1] - w2[0][1]) * t];
                        let (x, y) = ((c[0] + p[0] * sheet::CELL) * kpx, (c[1] + p[1] * sheet::CELL) * kpx);
                        for dy in -3..=3 {
                            for dx in -3..=3 {
                                let (xx, yy) = (x as i64 + dx, y as i64 + dy);
                                if xx >= 0 && yy >= 0 && (xx as u32) < pw && (yy as u32) < ph {
                                    page.put_pixel(xx as u32, yy as u32, image::Luma([25]));
                                }
                            }
                        }
                    }
                }
            }
        }
        // 「拍照」：透视变换到 1000×1300，周围是灰桌面，纸偏灰
        let (w, h) = (1000u32, 1300u32);
        let dst = [[90.0, 60.0], [930.0, 110.0], [960.0, 1250.0], [40.0, 1210.0]];
        let src = [[0.0, 0.0], [pw as f32, 0.0], [pw as f32, ph as f32], [0.0, ph as f32]];
        let back = homography(&dst, &src).unwrap();
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let p = apply(&back, [x as f32, y as f32]);
                let v = if p[0] >= 0.0 && p[1] >= 0.0 && (p[0] as u32) < pw && (p[1] as u32) < ph { (page.get_pixel(p[0] as u32, p[1] as u32).0[0] as f32 * 0.85) as u8 } else { 70 };
                let i = ((y * w + x) * 4) as usize;
                rgba[i..i + 3].fill(v);
                rgba[i + 3] = 255;
            }
        }
        let at = Guess { page: 0, turn: 0, sure: true, turns: vec![0] };
        let got = cut_sheet(&k.state, &rgba, w, h, &chars, &at, &|| false).unwrap();
        assert!(got.iter().all(|c| c.sure), "照着标准写的都该有把握");
        assert_eq!(cut_sheet(&k.state, &rgba, w, h, &chars, &at, &|| true).unwrap_err(), bh_ocr::HALTED);
        let got: Vec<(char, Strokes)> = got.into_iter().map(|c| (c.ch, c.strokes)).collect();
        let names: String = got.iter().map(|g| g.0).collect();
        assert_eq!(names, "十二土王", "空格子「一」跳过");
        for (ch, st) in &got {
            let r = med().get(*ch).unwrap().clone();
            assert_eq!(st.len(), r.len(), "「{ch}」笔数：{st:?}");
            for (a, b) in st.iter().zip(&r) {
                assert!(cr::stroke_dist(a, b) < 0.08, "「{ch}」笔画偏了 {}", cr::stroke_dist(a, b));
            }
        }
    }

    /// 画一张「写好了」的模板纸照片：每格照标准笔画加倾斜、宽窄、抖动写一个字（笔宽约 0.6 毫米），再透视拍歪。
    /// 返回照片和每格应该取出来的笔画（方格坐标）。
    fn written_sheet(chars: &[char], med: &Medians, k: &crate::testkit::Kit, pw: u32, ph: u32) -> (Vec<u8>, Vec<Strokes>) {
        let png = sheet_png(&k.state, chars, 0).unwrap();
        let mut page = image::load_from_memory(&png).unwrap().to_luma8();
        let (w0, h0) = page.dimensions();
        let kpx = w0 as f32 / sheet::W;
        let mut seed = 7u32;
        let mut rnd = || {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            (seed >> 8) as f32 / 16777216.0
        };
        let mut want = Vec::new();
        for (i, ch) in chars.iter().enumerate() {
            let c = sheet::cell(i);
            let (sx, sy, sl) = (0.75 + rnd() * 0.15, 0.75 + rnd() * 0.15, (rnd() - 0.3) * 0.2);
            // 整个字倾斜、宽窄，每笔再各自挪一点、伸缩一点、抖一点（真手写每笔都不一样）
            let st: Strokes = med
                .get(*ch)
                .unwrap()
                .iter()
                .map(|s| {
                    let s = cr::resample(&cr::spline(s, 4), 24);
                    let (dx, dy, k2, ph) = ((rnd() - 0.5) * 0.08, (rnd() - 0.5) * 0.08, 0.88 + rnd() * 0.24, rnd() * 6.0);
                    let c = s.iter().fold([0.0, 0.0], |a, p| [a[0] + p[0] / s.len() as f32, a[1] + p[1] / s.len() as f32]);
                    s.iter()
                        .enumerate()
                        .map(|(i, p)| {
                            let w = 0.008 * (i as f32 * 0.5 + ph).sin();
                            let q = [c[0] + (p[0] - c[0]) * k2 + dx + w, c[1] + (p[1] - c[1]) * k2 + dy - w];
                            [0.5 + (q[0] - 0.5) * sx + (q[1] - 0.5) * sl, 0.5 + (q[1] - 0.5) * sy]
                        })
                        .collect()
                })
                .collect();
            for s in &st {
                for w2 in s.windows(2) {
                    for t in 0..=12 {
                        let t = t as f32 / 12.0;
                        let p = [w2[0][0] + (w2[1][0] - w2[0][0]) * t, w2[0][1] + (w2[1][1] - w2[0][1]) * t];
                        let (x, y) = ((c[0] + p[0] * sheet::CELL) * kpx, (c[1] + p[1] * sheet::CELL) * kpx);
                        let r = 0.3 * kpx;
                        for yy in (y - r) as i64..=(y + r) as i64 + 1 {
                            for xx in (x - r) as i64..=(x + r) as i64 + 1 {
                                if xx >= 0 && yy >= 0 && (xx as u32) < w0 && (yy as u32) < h0 && (xx as f32 - x).hypot(yy as f32 - y) <= r {
                                    page.put_pixel(xx as u32, yy as u32, image::Luma([30]));
                                }
                            }
                        }
                    }
                }
            }
            want.push(st);
        }
        let dst = [[pw as f32 * 0.08, ph as f32 * 0.04], [pw as f32 * 0.94, ph as f32 * 0.07], [pw as f32 * 0.97, ph as f32 * 0.97], [pw as f32 * 0.04, ph as f32 * 0.93]];
        let src = [[0.0, 0.0], [w0 as f32, 0.0], [w0 as f32, h0 as f32], [0.0, h0 as f32]];
        let back = homography(&dst, &src).unwrap();
        let mut rgba = vec![0u8; (pw * ph * 4) as usize];
        for y in 0..ph {
            for x in 0..pw {
                let p = apply(&back, [x as f32, y as f32]);
                let v = if p[0] >= 0.0 && p[1] >= 0.0 && (p[0] as u32) < w0 && (p[1] as u32) < h0 { (page.get_pixel(p[0] as u32, p[1] as u32).0[0] as f32 * 0.85 + 10.0) as u8 } else { 70 };
                let i = ((y * pw + x) * 4) as usize;
                rgba[i..i + 3].fill(v);
                rgba[i + 3] = 255;
            }
        }
        (rgba, want)
    }

    /// 倒着拍、横着拍、拍的是第二页：自己认得出来，不会把整页字存错名字。
    #[test]
    fn turned_or_later_sheet_is_recognised() {
        let dir = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/hanzi"));
        let med = Medians::open(dir).unwrap();
        let k = with_app("craft_turn");
        let chars: Vec<char> = char_list(COMMON).into_iter().filter(|c| med.has(*c)).collect();
        assert!(pages(chars.len()) >= 3);
        // 第二页只写了 30 个字
        let second: Vec<char> = chars[sheet::PER_PAGE..sheet::PER_PAGE + 30].to_vec();
        let (rgba, _) = written_sheet(&second, &med, &k, 1200, 1600);
        let mut f = crate::grab::Frame { w: 1200, h: 1600, rgba };
        for turn in 0..4 {
            let marks = find_marks(&f.rgba, f.w, f.h).unwrap();
            let g = guess(&med, &gray(&f.rgba), f.w, f.h, &marks, &chars, &|| false).unwrap();
            assert_eq!((g.page, g.turn, g.sure), (1, turn, true), "转 {turn} 次");
            assert_eq!(g.on_page(1), g);
            f = crate::grab::rotate(&f, 1);
        }
    }

    /// 表情占两个单元：删、点、选都是整个来；键盘走出这一页就翻页。
    #[test]
    fn emoji_stay_whole_and_the_keyboard_turns_pages() {
        use crate::commands_ext::{word_apply_action as act, WordEditAction as A};
        let k = kit("word_emoji", MachineType::Grbl);
        let go = |a: serde_json::Value| act(&k.state, serde_json::from_value::<A>(a).unwrap()).unwrap();
        let text = || k.state.inner.lock().unwrap().word_doc.as_ref().unwrap().plain_text();
        let ins = |t: &str| go(serde_json::json!({"op":"insertText","pos":0,"selStart":0,"selEnd":0,"text":t,"charSpaceMm":1.0,"textSizePct":100.0}));
        ins("一😀二");
        let r = go(serde_json::json!({"op":"selectOrMove","activePage":0,"cursor":2,"selStart":2,"selEnd":2}));
        assert_eq!(r.cursor, 1);
        go(serde_json::json!({"op":"backspace","cursor":3,"selStart":3,"selEnd":3}));
        assert_eq!(text(), "一二");
        go(serde_json::json!({"op":"deleteRange","start":0,"end":9}));
        ins("一😀二");
        go(serde_json::json!({"op":"deleteRange","start":1,"end":2,"next":true}));
        assert_eq!(text(), "一二");
        // Delete 删的字撤销回来：光标回原处，不选中它（不然接着打字又把它换掉）；选中一段删的，回来还选着
        let r = go(serde_json::json!({"op":"undo"}));
        assert_eq!((text().as_str(), r.cursor, r.sel_start, r.sel_end), ("一😀二", 1, 1, 1));
        go(serde_json::json!({"op":"deleteRange","start":1,"end":3}));
        let r = go(serde_json::json!({"op":"undo"}));
        assert_eq!((r.sel_start, r.sel_end), (1, 3));
        go(serde_json::json!({"op":"redo"}));
        ins(&"三".repeat(3000));
        let r = go(serde_json::json!({"op":"selectOrMove","activePage":0,"cursor":2500,"selStart":2500,"selEnd":2500,"follow":true}));
        assert!(r.active_page > 0 && r.cursor == 2500);
    }

    /// 光标挪动、翻页用上次算好的，和重算一模一样；改了字、换了画布就重算。
    #[test]
    fn moving_the_cursor_reuses_the_pages() {
        use crate::commands_ext::{word_apply_action as act, WordEditAction as A};
        let k = kit("word_same", MachineType::Grbl);
        let text = "一二三四五六七八九十。".repeat(400);
        let go = |a: serde_json::Value| act(&k.state, serde_json::from_value::<A>(a).unwrap()).unwrap();
        let ins = go(serde_json::json!({"op":"insertText","pos":0,"selStart":0,"selEnd":0,"text":text,"charSpaceMm":1.0,"textSizePct":100.0}));
        assert!(ins.preview.page_count > 2 && !ins.same);
        let mv = |c: usize, p: usize| serde_json::json!({"op":"selectOrMove","activePage":p,"cursor":c,"selStart":c,"selEnd":c});
        let machine = || format!("{:?}", k.state.inner.lock().unwrap().last_pages_machine);
        let before = machine();
        let r = go(mv(3, 0));
        assert!(r.same && r.preview.pages_polylines_mm == ins.preview.pages_polylines_mm && machine() == before);
        let r = go(mv(3, 2));
        assert!(r.same && r.active_page == 2 && r.cursor > 3, "翻页照样把光标带过去");
        // 清掉记号强制重算：结果一样
        k.state.inner.lock().unwrap().word_key = None;
        let r = go(mv(3, 0));
        assert!(!r.same && r.preview.pages_polylines_mm == ins.preview.pages_polylines_mm && machine() == before);
        // 改坐标轴以后刀路要重算
        k.state.doc.lock().unwrap().engine.as_mut().unwrap().canvas.axes.x_axe_rev ^= true;
        assert!(!go(mv(4, 0)).same && machine() != before);
        // 文章页的翻页快路只认自己的页签
        assert!(crate::flip_page(&k.state, 0, 1).unwrap().is_none());
        assert!(crate::flip_page(&k.state, 1, 1).unwrap().is_some() && crate::flip_page(&k.state, 1, 99).unwrap().is_none());
    }

    /// 画布只排一遍：预览和刀路用同一份，和单独排出来的刀路一样；撤销、重做也对得上。
    #[test]
    fn canvas_is_laid_out_once_with_the_same_paths() {
        for kind in [MachineType::Grbl, MachineType::Ebb] {
            let k = kit(&format!("once_{kind:?}"), kind);
            k.text(None, "三二一四", 60.0, 90.0);
            k.line(vec![[0.0, 0.0], [30.0, 10.0]], 20.0, 20.0);
            k.text(None, "五六七", 20.0, 40.0);
            let got = format!("{:?}", k.state.inner.lock().unwrap().last_pages_machine[0]);
            let want = {
                let mut i = k.state.inner.lock().unwrap();
                let seed = i.glyph_seed(2, false);
                let d = i.default_cfg.clone();
                let mut doc = k.state.doc.lock().unwrap();
                let items = doc.template.items.clone();
                let mut rng = bh_layout::Rngs::with_seed(seed);
                let off = crate::template_origin_offset_px(&doc.template);
                let e = doc.engine.as_mut().unwrap();
                let mut cv = e.canvas.clone();
                cv.origin_offset = off;
                format!("{:?}", bh_layout::page::page_paths_for(&items, &mut e.fonts, &mut rng, &e.fs, &cv, &d, kind == MachineType::Ebb).unwrap())
            };
            assert_eq!(got, want);
            let mut doc = k.state.doc.lock().unwrap();
            let three = doc.template.items.clone();
            assert!(doc.undo() && doc.undo());
            assert_eq!(doc.template.items[..], three[..1]);
            assert!(doc.redo() && doc.redo() && !doc.redo());
            assert_eq!(doc.template.items, three);
        }
    }

    /// 盖掉字体目录里已有的文件之前都留一份；别人的字体恰好同名，第一次往里存字时也留。
    #[test]
    fn overwriting_a_font_keeps_the_old_file() {
        let k = with_app("font_keep");
        set_medians(med());
        let dir = font_dir(&k.state).unwrap();
        let (a, b, c) = (dir.join("甲.gfont"), dir.join("甲.gfont.bak"), dir.join("甲.gfont.bak2"));
        // 别人的字体
        let foreign = std::fs::read(k.dir.join("t.gfont")).unwrap();
        std::fs::write(&a, &foreign).unwrap();
        assert!(exists(&k.state, "甲") && !exists(&k.state, "乙"));
        put(&k.state, "甲", '十', vec![line([0.1, 0.5], [0.9, 0.5])]).unwrap();
        assert_eq!(std::fs::read(&b).unwrap(), foreign);
        // 已经是自己的字库了：再存字不用每次都留
        put(&k.state, "甲", '一', vec![line([0.1, 0.5], [0.9, 0.5])]).unwrap();
        assert!(!c.exists());
        // 导入同名的盖掉：留的是第二份，第一份不动
        let mine = std::fs::read(&a).unwrap();
        let from = k.dir.join("in");
        std::fs::create_dir_all(&from).unwrap();
        std::fs::write(from.join("甲.gfont"), &foreign).unwrap();
        let p = vec![from.join("甲.gfont").display().to_string()];
        let imp = |over| crate::commands_ext::import_gfont_files(&k.state, p.clone(), over);
        assert_eq!(imp(false).unwrap().skipped_conflicts.len(), 1);
        imp(true).unwrap();
        assert_eq!((std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap(), std::fs::read(&c).unwrap()), (foreign.clone(), foreign.clone(), mine));
        // 补全整套存成已有的名字
        put(&k.state, "丙", '土', vec![line([0.1, 0.5], [0.9, 0.5])]).unwrap();
        complete(&k.state, "丙", "甲", &['土', '十'], &Style::default(), None, &|| false, |_| {}).unwrap();
        assert!(std::fs::read(&a).unwrap() != foreign && std::fs::read(&b).unwrap() == foreign);
    }

    /// 斜着写的一行也切得正；换掉写过的字之前留一份原来的字库。
    #[test]
    fn slanted_words_are_cut_upright_and_old_font_is_kept() {
        use bh_ocr::{lines::Slant, OcrChar, OcrLine};
        let k = with_app("craft_slant");
        let s = Slant { deg: 25.0, c: [300.0, 300.0], len: 300.0, h: 100.0 };
        let mut rgba = vec![255u8; 600 * 600 * 4];
        // 两个「十」
        for y in 0..600 {
            for x in 0..600 {
                let p = s.to_line([x as f32 + 0.5, y as f32 + 0.5]);
                let u = [p[0] % 150.0 - 75.0, p[1] - 50.0];
                if p[0] > 0.0 && p[0] < 300.0 && (u[0].abs() < 35.0 && u[1].abs() < 3.0 || u[1].abs() < 38.0 && u[0].abs() < 3.0) {
                    rgba[(y * 600 + x) * 4..(y * 600 + x) * 4 + 3].fill(20);
                }
            }
        }
        let c = |x: f32, conf: f32| OcrChar { text: "\u{3105}".into(), bbox: s.hull_of([x + 35.0, 7.0, x + 115.0, 93.0]), conf };
        let l = OcrLine { text: "\u{3105}\u{3105}".into(), bbox: s.hull(), conf: 0.9, chars: vec![c(0.0, 0.3), c(150.0, 0.9)], slant: Some(s), adrift: false };
        let d = OcrDoc { width: 600, height: 600, lines: vec![l], ..Default::default() };
        let got = cut_ocr(&k.state, &rgba, 600, 600, &d, &|| false).unwrap();
        assert_eq!(got.len(), 1, "同一个字只留一个");
        assert!(got[0].sure, "留有把握的那个");
        // 横是横、竖是竖
        let all = got[0].strokes.iter().flatten();
        assert!(all.clone().all(|p| (p[0] - 0.5).abs() < 0.05 || (p[1] - 0.5).abs() < 0.05), "转正了：{:?}", got[0].strokes);
        assert!(all.clone().any(|p| p[0] < 0.25) && all.clone().any(|p| p[1] < 0.25), "横竖都在");
        put(&k.state, "手", '一', vec![line([0.1, 0.5], [0.9, 0.5])]).unwrap();
        let bak = font_dir(&k.state).unwrap().join("手.gfont.bak");
        put_many(&k.state, "手", vec![('二', got[0].strokes.clone())]).unwrap();
        assert!(!bak.exists(), "没换掉别的字不用备份");
        put_many(&k.state, "手", vec![('一', got[0].strokes.clone())]).unwrap();
        assert_eq!(read_font(&bak).unwrap().1.len(), 2);
        assert_eq!(mine(&k.state), vec![("手".to_string(), 2)], "备份不当成一款字体");
    }

    /// 验收：模板纸 100 个字切字全对，笔画顺序全对的不少于九成。
    /// 要用真的标准笔顺数据：`BH_HANZI=medians.bin 所在目录 cargo test … -- --ignored`。
    #[test]
    #[ignore]
    fn hundred_char_template_with_real_stroke_data() {
        let Ok(dir) = std::env::var("BH_HANZI") else { return };
        let med = Medians::open(std::path::Path::new(&dir)).unwrap();
        let k = with_app("craft_100");
        let chars: Vec<char> = COMMON.chars().filter(|c| med.has(*c)).take(100).collect();
        set_medians(med.clone());
        let (rgba, want) = written_sheet(&chars, &med, &k, 2400, 3200);
        if let Ok(p) = std::env::var("BH_SHEET_PHOTO") {
            image::RgbaImage::from_raw(2400, 3200, rgba.clone()).unwrap().save(p).unwrap();
        }
        let at = find_sheet(&k.state, &rgba, 2400, 3200, &chars, &|| false).unwrap();
        assert_eq!((at.page, at.turn, at.sure), (0, 0, true));
        let got = cut_sheet(&k.state, &rgba, 2400, 3200, &chars, &at, &|| false).unwrap();
        eprintln!("没把握的 {} 个", got.iter().filter(|c| !c.sure).count());
        assert!(got.iter().filter(|c| !c.sure).count() <= 10);
        let got: Vec<(char, Strokes)> = got.into_iter().map(|c| (c.ch, c.strokes)).collect();
        let names: String = got.iter().map(|g| g.0).collect();
        assert_eq!(names, chars.iter().collect::<String>(), "100 个字都切出来、顺序对得上");
        let mut good = 0;
        let mut bad = String::new();
        let (mut so, mut sn) = (0, 0);
        // 第 i 笔离标准第 i 笔最近（方向也对）才算顺序对
        let right = |st: &Strokes, w: &Strokes, i: usize| {
            let a = &st[i];
            let ar: Vec<[f32; 2]> = a.iter().rev().copied().collect();
            let best = (0..w.len()).min_by(|&x, &y| cr::stroke_dist(a, &w[x]).total_cmp(&cr::stroke_dist(a, &w[y])));
            best == Some(i) && cr::stroke_dist(a, &w[i]) < cr::stroke_dist(&ar, &w[i])
        };
        for ((ch, st), w) in got.iter().zip(&want) {
            sn += w.len();
            so += (0..st.len().min(w.len())).filter(|&i| right(st, w, i)).count();
            if st.len() == w.len() && (0..st.len()).all(|i| right(st, w, i)) {
                good += 1;
            } else {
                bad.push(*ch);
                eprintln!("「{ch}」取出 {} 笔 / 标准 {} 笔", st.len(), w.len());
            }
        }
        eprintln!("笔画顺序全对 {good}/100，单笔 {so}/{sn}；不全对的：{bad}");
        assert!(good >= 90, "全对的只有 {good} 个：{bad}");
    }

    /// 验收：写 100 个字后补出 3755 个常用字，不缺笔、不出乱线；随机抽 50 个画成图给人看像不像。
    /// `BH_HANZI=… [BH_FILL_DUMP=图.png] cargo test … -- --ignored`。
    #[test]
    #[ignore]
    fn hundred_written_fill_3755() {
        let Ok(dir) = std::env::var("BH_HANZI") else { return };
        let med = Medians::open(std::path::Path::new(&dir)).unwrap();
        let k = with_app("craft_fill");
        set_medians(med.clone());
        // 「你写的」100 个字：右倾 10°、偏窄、每笔抖一抖
        let hand = |s: &Vec<Pt>, j: usize| -> Vec<Pt> { cr::resample(&cr::spline(s, 4), 20).iter().enumerate().map(|(i, p)| [0.5 + (p[0] - 0.5) * 0.86 + (p[1] - 0.5) * 0.17, 0.52 + (p[1] - 0.5) * 0.93 + 0.005 * ((i + j) as f32 * 0.7).sin()]).collect() };
        let mine: Vec<(char, Strokes)> = COMMON.chars().filter(|c| med.has(*c)).take(100).map(|c| (c, med.get(c).unwrap().iter().enumerate().map(|(j, s)| hand(s, j)).collect())).collect();
        put_many(&k.state, "手", mine.clone()).unwrap();
        let st = style_of(&k.state, &mine);
        assert!((st.slant_deg() - 10.4).abs() < 1.5 && (st.aspect() - 0.92).abs() < 0.05, "{st:?}");
        let all = common_3755();
        let d = complete(&k.state, "手", "手全", &all, &st, None, &|| false, |_| {}).unwrap();
        eprintln!("你写的 {}，补出 {}，补不了 {:?}", d.written, d.made, d.missing);
        assert!(d.missing.len() <= 5, "补不了的太多：{:?}", d.missing);
        let got = glyphs(&k.state, "手全").unwrap();
        assert!(got.len() >= 3750);
        let bytes = std::fs::metadata(font_dir(&k.state).unwrap().join(&d.file)).unwrap().len();
        let pts: usize = got.iter().flat_map(|g| g.1.iter()).map(|l| l.len()).sum();
        eprintln!("字库 {:.1} MB，平均每字 {} 个点", bytes as f64 / 1048576.0, pts / got.len());
        for (c, s) in &got {
            // 不缺笔：笔数和标准一样（没开连笔）；不乱线：都在字框里、没有特别长的一段
            let r = med.get(*c).unwrap();
            assert_eq!(s.len(), r.len(), "「{c}」笔数");
            for (l, q) in s.iter().zip(r) {
                assert!(l.iter().all(|p| (-0.1..=1.1).contains(&p[0]) && (-0.1..=1.1).contains(&p[1])), "「{c}」出框");
                let want: Vec<Pt> = q.iter().map(|p| st.map(*p)).collect();
                assert!(cr::stroke_dist(l, &want) < 0.06, "「{c}」乱线：{}", cr::stroke_dist(l, &want));
            }
        }
        // 第二步：训练小网络再补一遍，同样不缺笔、不出框、不乱线、没有算坏的点
        let net = train_net(&k.state, &mine, &st, &|| false).expect("100 个字该能训练");
        eprintln!("第二步：留出字误差 {:.4} → {:.4}，用不用 {}", net.base_err, net.net_err, net.useful());
        let d2 = complete(&k.state, "手", "手全二", &all, &st, Some(&net), &|| false, |_| {}).unwrap();
        assert_eq!((d2.made, d2.missing.len()), (d.made, d.missing.len()));
        for (c, s) in glyphs(&k.state, "手全二").unwrap() {
            let r = med.get(c).unwrap();
            assert_eq!(s.len(), r.len(), "「{c}」笔数");
            for (l, q) in s.iter().zip(r) {
                assert!(l.iter().all(|p| p[0].is_finite() && p[1].is_finite() && (-0.1..=1.1).contains(&p[0]) && (-0.1..=1.1).contains(&p[1])), "「{c}」出框");
                let want: Vec<Pt> = q.iter().map(|p| st.map(*p)).collect();
                assert!(cr::stroke_dist(l, &want) < 0.08, "「{c}」乱线：{}", cr::stroke_dist(l, &want));
            }
        }
        if let Ok(p) = std::env::var("BH_FILL_DUMP") {
            let cell = 110u32;
            let mut img = image::GrayImage::from_pixel(cell * 10, cell * 5, image::Luma([255]));
            let mut seed = 99u32;
            for n in 0..50u32 {
                seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
                let (c, s) = &got[(seed >> 8) as usize % got.len()];
                let _ = c;
                let (ox, oy) = ((n % 10) * cell, (n / 10) * cell);
                for l in s {
                    for w in l.windows(2) {
                        for t in 0..=30 {
                            let t = t as f32 / 30.0;
                            let x = ox as f32 + 5.0 + (w[0][0] + (w[1][0] - w[0][0]) * t) * (cell - 10) as f32;
                            let y = oy as f32 + 5.0 + (w[0][1] + (w[1][1] - w[0][1]) * t) * (cell - 10) as f32;
                            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                                let (xx, yy) = (x as u32 + dx, y as u32 + dy);
                                if xx < cell * 10 && yy < cell * 5 {
                                    img.put_pixel(xx, yy, image::Luma([20]));
                                }
                            }
                        }
                    }
                }
            }
            img.save(p).unwrap();
        }
    }

    #[test]
    fn complete_keeps_mine_and_fills_the_rest() {
        let k = with_app("craft_complete");
        set_medians(med());
        let lean = |s: &Strokes| s.iter().map(|l| l.iter().map(|p| [p[0] * 0.9 + p[1] * 0.12, p[1] * 0.95 + 0.03]).collect()).collect::<Strokes>();
        let m = med();
        put(&k.state, "手", '十', lean(m.get('十').unwrap())).unwrap();
        put(&k.state, "手", '二', lean(m.get('二').unwrap())).unwrap();
        let mine = glyphs(&k.state, "手").unwrap();
        let st = style_of(&k.state, &mine);
        assert!(st.slant_deg() > 4.0, "{st:?}");
        let n = std::sync::atomic::AtomicUsize::new(0);
        let d = complete(&k.state, "手", "手（补全）", &"十二土王一龘".chars().collect::<Vec<_>>(), &st, None, &|| false, |i| n.store(i, std::sync::atomic::Ordering::Relaxed)).unwrap();
        assert_eq!((d.written, d.made, d.missing.clone()), (2, 3, vec!['龘']));
        let all = glyphs(&k.state, "手（补全）").unwrap();
        assert_eq!(all.len(), 5);
        let wang = &all.iter().find(|g| g.0 == '王').unwrap().1;
        assert_eq!(wang.len(), 4);
        // 补出来的字也是右倾的：竖笔下端比上端靠左
        let v = &wang[2];
        assert!(v[0][0] > v[v.len() - 1][0] - 0.2 && v[v.len() - 1][1] > v[0][1]);
    }
}
