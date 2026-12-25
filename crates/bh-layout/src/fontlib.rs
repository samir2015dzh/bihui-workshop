//! 字体库：`gcodeFonts` 目录下的 `.gfont`，按名字加载并缓存（/ ）。

use std::collections::{HashMap, HashSet};
use std::path::{Path as FsPath, PathBuf};

use bh_gcode::Path;
use bh_gfont::GFont;
use serde::{Deserialize, Serialize};

/// 缺字检测完整明细。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MissingCharsReport {
    /// 所选全部字体共同缺失的字符（非空时触发缺字提示框）。
    pub common_missing: String,
    /// 每款有缺字的字体各自的缺失明细：`(字体显示名, 缺失字符拼接)`。
    pub per_font: Vec<(String, String)>,
    /// 打开失败或损坏的字体文件名。
    pub broken_fonts: Vec<String>,
}

impl MissingCharsReport {
    /// 「复制详细信息」剪贴板格式：`<字体显示名>：\n<缺失字符>`，多款之间以 `\n` 分隔。
    pub fn clipboard_text(&self) -> String {
        self.per_font
            .iter()
            .map(|(disp, chars)| format!("{disp}：\n{chars}"))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// 已加载的字体。
pub struct Font {
    pub name: String,
    /// 设计字号，排版按 `字号mm / d` 缩放。
    pub size: i32,
    /// 文件头出品方标识 `e`（缺字体时优先挑选默认出品方的可用字体）。
    pub maker: String,
    gf: GFont,
    paths: HashMap<u16, Option<Path>>,
    cursive: Option<bool>,
}

impl Font {
    /// 字体头中的真实显示名称。
    pub fn display_name(&self) -> &str {
        &self.gf.header.name
    }
    pub fn has(&self, ch: u16) -> bool {
        self.gf.has(ch)
    }

    /// 字形路径（类型 0 移动、1 画线，连续移动只留最后一个），缓存后返回副本。
    pub fn glyph_path(&mut self, ch: u16) -> Option<Path> {
        if let Some(p) = self.paths.get(&ch) {
            return p.clone();
        }
        let p = match self.gf.glyph(ch) {
            Ok(Some(g)) => {
                let mut p = Path::new();
                for (i, &t) in g.types.iter().enumerate() {
                    let (Some(&x), Some(&y)) = (g.coords.get(2 * i), g.coords.get(2 * i + 1)) else { break };
                    match t {
                        0 => p.move_to(x, y),
                        1 => p.line_to(x, y),
                        _ => {}
                    }
                }
                Some(p)
            }
            _ => None,
        };
        self.paths.insert(ch, p.clone());
        p
    }

    /// 笔画是不是按写字顺序存的：看「三」「主」从上到下、「川」「州」从左到右。没有这些字时当作是。
    pub fn in_order(&mut self) -> bool {
        let (mut good, mut all) = (0, 0);
        for (set, x) in [("三二主言", 0), ("川州八", 1)] {
            for ch in set.encode_utf16() {
                let Some(p) = self.glyph_path(ch) else { continue };
                let s: Vec<f32> = p.iter().filter(|q| q.0 == 0).map(|q| if x == 1 { q.1 } else { q.2 }).collect();
                all += s.len().saturating_sub(1);
                good += s.windows(2).filter(|w| w[1] > w[0]).count();
            }
        }
        good * 10 >= all * 6
    }

    /// 字体自己是不是已经带连笔：常用字的笔数比该有的少一截就算。
    pub fn cursive(&mut self) -> bool {
        if let Some(c) = self.cursive {
            return c;
        }
        let (mut have, mut want) = (0, 0);
        for (n, set) in STROKES {
            for ch in set.encode_utf16() {
                if let Some(p) = self.glyph_path(ch).filter(|p| !p.is_empty()) {
                    have += p.types.iter().filter(|t| **t == 0).count();
                    want += n;
                }
            }
        }
        let c = want > 0 && (have as f32) < want as f32 * 0.72;
        self.cursive = Some(c);
        c
    }
}

/// 判断字体带不带连笔用的常用字，按笔数分组。
const STROKES: [(usize, &str); 6] = [(3, "三大小上工土"), (4, "不中心文王天"), (5, "生用四正立出"), (6, "在有年同自行"), (7, "我来里作但体"), (8, "的国和到明青")];

/// `gcodeFonts` 目录。字体按需加载，只读。
pub struct FontLib {
    files: Vec<PathBuf>,
    fonts: Vec<Font>,
    by_name: HashMap<String, Option<usize>>,
}

/// 先精确比，不等时去控制符、忽略大小写或取末尾文件名比。
pub fn same_font_name(file: &str, wanted: &str) -> bool {
    if file == wanted || file.eq_ignore_ascii_case(wanted) {
        return true;
    }
    let strip = |s: &str| s.chars().filter(|c| !c.is_control()).collect::<String>();
    let sf = strip(file);
    let sw = strip(wanted);
    if sf == sw || sf.eq_ignore_ascii_case(&sw) {
        return true;
    }
    let base_w = sw.rsplit(['/', '\\']).next().unwrap_or(&sw);
    !base_w.is_empty() && (sf == base_w || sf.eq_ignore_ascii_case(base_w))
}

impl FontLib {
    pub fn empty() -> FontLib {
        FontLib { files: Vec::new(), fonts: Vec::new(), by_name: HashMap::new() }
    }

    /// 广度优先列出目录（含子目录）下扩展名为 `gfont` 的文件，按不区分大小写的文件名稳定排序以保证跨平台一致。
    pub fn open(dir: impl AsRef<FsPath>) -> std::io::Result<FontLib> {
        let mut files = Vec::new();
        let root = dir.as_ref().to_path_buf();
        let mut queue = std::collections::VecDeque::from([(root.clone(), 0usize)]);
        while let Some((d, depth)) = queue.pop_front() {
            let rd = match std::fs::read_dir(&d) {
                Ok(it) => it,
                Err(e) if d == root => return Err(e),
                Err(_) => continue,
            };
            let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|x| x.path())).collect();
            entries.sort_by(|a, b| {
                let ka = a.file_name().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
                let kb = b.file_name().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
                ka.cmp(&kb)
            });
            for p in entries {
                let Ok(meta) = std::fs::symlink_metadata(&p) else { continue };
                if meta.file_type().is_symlink() {
                    continue;
                }
                if meta.is_dir() {
                    if depth < 8 {
                        queue.push_back((p, depth + 1));
                    }
                } else if p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("gfont")) {
                    files.push(p);
                }
            }
        }
        Ok(FontLib { files, fonts: Vec::new(), by_name: HashMap::new() })
    }

    pub fn file_names(&self) -> impl Iterator<Item = String> + '_ {
        self.files.iter().filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
    }

    pub fn file_paths(&self) -> &[PathBuf] {
        &self.files
    }

    /// 加载失败（找不到、坏文件）返回 `None`。
    pub fn load(&mut self, name: &str) -> Option<usize> {
        if let Some(&id) = self.by_name.get(name) {
            return id;
        }
        let exact = self.files.iter().find(|p| p.file_name().is_some_and(|n| n.to_string_lossy() == name));
        let path = exact.or_else(|| self.files.iter().find(|p| p.file_name().is_some_and(|n| same_font_name(&n.to_string_lossy(), name)))).cloned();
        // 字库头里的设计字号是排版的除数（字号mm / size）：0 或负数的坏字库排出来全是 inf/NaN，当打不开处理
        let id = path.and_then(|p| GFont::open(&p).ok()).filter(|gf| gf.header.size > 0).map(|gf| {
            self.fonts.push(Font { name: name.to_string(), size: gf.header.size, maker: gf.header.e.clone(), gf, paths: HashMap::new(), cursive: None });
            self.fonts.len() - 1
        });
        self.by_name.insert(name.to_string(), id);
        id
    }

    pub fn font(&mut self, id: usize) -> &mut Font {
        &mut self.fonts[id]
    }

    /// 将 `fontPath` 中缺失的字体替换为目录里首个可用字体（优先标准出品方标识）。
    /// 返回替换后的名字列表（全部存在时原样返回）。
    pub fn resolve_missing(&mut self, names: &[String]) -> Vec<String> {
        let missing: Vec<bool> = names.iter().map(|n| !self.file_names().any(|f| same_font_name(&f, n))).collect();
        if !missing.iter().any(|&m| m) {
            return names.to_vec();
        }
        let files: Vec<String> = self.file_names().collect();
        let repl = files
            .iter()
            .find(|f| self.load(f).is_some_and(|id| self.fonts[id].maker == bh_gfont::DEFAULT_MAKER))
            .or_else(|| files.iter().find(|f| self.load(f).is_some()))
            .cloned();
        match repl {
            None => names.to_vec(),
            Some(r) => names.iter().zip(&missing).map(|(n, &m)| if m { r.clone() } else { n.clone() }).collect(),
        }
    }

    /// 检查给定字体列表（含派生字形）是否支持 `chars` 中的每个字符。
    pub fn check_chars_writable(&mut self, font_names: &[String], chars: &[char]) -> Vec<bool> {
        if font_names.is_empty() {
            return vec![true; chars.len()];
        }
        let ids: Vec<Option<usize>> = font_names.iter().map(|n| self.load(n)).collect();
        chars
            .iter()
            .map(|&ch| {
                let Ok(u) = u16::try_from(ch as u32) else {
                    return false;
                };
                // 打不开的字库（找不到、坏文件）什么字都写不出来，不能算「能写」，否则面板上的符号不置灰、写出来是空的
                ids.iter().any(|&opt_id| match opt_id {
                    None => false,
                    Some(id) => self.fonts[id].has(u),
                })
            })
            .collect()
    }

    /// 找出 `text` 中在所选 `font_names` 全部字体里均缺失（且非空白控制符）的不重复字符列表（）。
    pub fn find_missing_chars(&mut self, font_names: &[String], text: &str) -> Vec<char> {
        if font_names.is_empty() {
            return Vec::new();
        }
        let ids: Vec<usize> = font_names.iter().filter_map(|n| self.load(n)).collect();
        if ids.is_empty() {
            return Vec::new();
        }
        let mut missing = Vec::new();
        let mut seen = HashSet::new();
        for ch in text.chars() {
            if ch.is_whitespace() || ch.is_control() || ch == '\u{3000}' || !seen.insert(ch) {
                continue;
            }
            let supported = u16::try_from(ch as u32)
                .ok()
                .is_some_and(|u| ids.iter().any(|&id| self.fonts[id].has(u)));
            if !supported {
                missing.push(ch);
            }
        }
        missing
    }

    /// 完整检查 `text` 在所选 `font_names` 中的缺字情况（返回全部字体共同缺字、每款字体各自缺字明细及损坏字体列表）。
    pub fn inspect_missing_chars(&mut self, font_names: &[String], text: &str) -> MissingCharsReport {
        if font_names.is_empty() {
            return MissingCharsReport::default();
        }
        let mut ids = Vec::with_capacity(font_names.len());
        let mut broken_fonts = Vec::new();
        for name in font_names {
            match self.load(name) {
                Some(id) => {
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                }
                None => {
                    if !broken_fonts.contains(name) {
                        broken_fonts.push(name.clone());
                    }
                }
            }
        }

        // 去重用集合：整篇长文（几万字）逐字 `Vec::contains` 是字数 × 不同字数，粘一大段要卡好几秒。顺序照出现先后
        let mut unique_chars = Vec::new();
        let mut seen = HashSet::new();
        for ch in text.chars() {
            if ch.is_whitespace() || ch.is_control() || ch == '\u{3000}' || ch == '\u{2002}' {
                continue;
            }
            if seen.insert(ch) {
                unique_chars.push(ch);
            }
        }

        if ids.is_empty() {
            return MissingCharsReport {
                common_missing: unique_chars.into_iter().collect(),
                per_font: Vec::new(),
                broken_fonts,
            };
        }

        let mut per_font = Vec::new();
        for &id in &ids {
            let disp = {
                let d = self.fonts[id].display_name();
                if d.is_empty() {
                    self.fonts[id].name.clone()
                } else {
                    d.to_string()
                }
            };
            let mut m_str = String::new();
            for &ch in &unique_chars {
                let ok = u16::try_from(ch as u32)
                    .ok()
                    .is_some_and(|u| self.fonts[id].has(u));
                if !ok {
                    m_str.push(ch);
                }
            }
            if !m_str.is_empty() {
                per_font.push((disp, m_str));
            }
        }

        let mut common_missing = String::new();
        for &ch in &unique_chars {
            let supported = u16::try_from(ch as u32)
                .ok()
                .is_some_and(|u| ids.iter().any(|&id| self.fonts[id].has(u)));
            if !supported {
                common_missing.push(ch);
            }
        }

        MissingCharsReport {
            common_missing,
            per_font,
            broken_fonts,
        }
    }
}
