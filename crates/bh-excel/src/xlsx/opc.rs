//! OPC 包：zip 里的部件和关系（`_rels/*.rels`）。

use super::xml;
use crate::model::Error;
use std::collections::HashMap;
use std::io::{Cursor, Read};

pub struct Package<'d> {
    zip: zip::ZipArchive<Cursor<&'d [u8]>>,
    /// 规范化后的部件名（不带开头的 `/`）→ zip 条目序号；另存一份小写的，部件名按 OPC 不分大小写。
    names: HashMap<String, usize>,
    lower: HashMap<String, usize>,
    /// 已经解压出来的字节数（所有部件累计），防 zip 炸弹：单个部件不大、但部件很多或反复读
    total: u64,
}

/// 单个部件解压后的上限。正常表格的 sheet XML 远小于这个数（导入网格本身也只有一万行）。
const MAX_PART_BYTES: u64 = 64 * 1024 * 1024;
/// 整个包累计解压的上限。
const MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024;

pub struct Relationship {
    pub id: String,
    pub kind: String,
    /// 解析后的目标部件名；外部链接为 `None`。
    pub target: Option<String>,
}

impl<'d> Package<'d> {
    pub fn open(data: &'d [u8]) -> Result<Self, Error> {
        let zip = zip::ZipArchive::new(Cursor::new(data)).map_err(|e| Error::Format(format!("不是 zip 文件：{e}")))?;
        let mut names = HashMap::new();
        let mut lower = HashMap::new();
        for i in 0..zip.len() {
            if let Some(n) = zip.name_for_index(i) {
                let n = normalize(&percent_decode(n.trim_start_matches('/')));
                lower.entry(n.to_lowercase()).or_insert(i);
                names.entry(n).or_insert(i);
            }
        }
        Ok(Package { zip, names, lower, total: 0 })
    }

    fn index(&self, part: &str) -> Option<usize> {
        self.names.get(part).or_else(|| self.lower.get(&part.to_lowercase())).copied()
    }

    pub fn has(&self, part: &str) -> bool {
        self.index(part).is_some()
    }

    /// 读部件的字节；没有这个部件时 `None`。
    pub fn read(&mut self, part: &str) -> Result<Option<Vec<u8>>, Error> {
        let Some(i) = self.index(part) else { return Ok(None) };
        let f = self.zip.by_index(i).map_err(|e| Error::Format(format!("读 {part} 失败：{e}")))?;
        let budget = MAX_PART_BYTES.min(MAX_TOTAL_BYTES.saturating_sub(self.total));
        let mut buf = Vec::with_capacity(f.size().min(budget).min(1 << 24) as usize);
        f.take(budget + 1).read_to_end(&mut buf)?;
        if buf.len() as u64 > MAX_PART_BYTES {
            return Err(Error::Format(format!("部件 {part} 解压体积超出上限")));
        }
        if buf.len() as u64 > budget {
            return Err(Error::Format("压缩包解压总体积超出上限".into()));
        }
        self.total += buf.len() as u64;
        Ok(Some(buf))
    }

    /// 读部件并解成字符串。
    pub fn read_text(&mut self, part: &str) -> Result<Option<String>, Error> {
        Ok(self.read(part)?.map(|b| xml::decode(&b)))
    }

    /// 部件的关系（`dir/_rels/name.rels`）；没有关系文件时为空。
    pub fn relationships(&mut self, part: &str) -> Result<Vec<Relationship>, Error> {
        let (dir, name) = match part.rfind('/') {
            Some(i) => (&part[..i + 1], &part[i + 1..]),
            None => ("", part),
        };
        let rels_name = format!("{dir}_rels/{name}.rels");
        let Some(text) = self.read_text(&rels_name)? else { return Ok(Vec::new()) };
        let doc = xml::parse(&text, &rels_name)?;
        let mut out = Vec::new();
        for r in xml::children(doc.root_element(), &xml::NS_PKG_REL, "Relationship") {
            let (Some(id), Some(kind), Some(target)) = (xml::attr(r, "Id"), xml::attr(r, "Type"), xml::attr(r, "Target")) else {
                continue;
            };
            let external = xml::attr(r, "TargetMode").is_some_and(|m| m.trim() == "External");
            let target = (!external).then(|| resolve(dir, target));
            out.push(Relationship { id: id.trim().to_string(), kind: kind.trim().to_string(), target });
        }
        Ok(out)
    }
}

/// 关系类型的末段（`.../relationships/worksheet` → `worksheet`），过渡版和严格版的前缀都认。
pub fn rel_kind(kind: &str) -> &str {
    const PREFIXES: [&str; 2] = [
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/",
        "http://purl.oclc.org/ooxml/officeDocument/relationships/",
    ];
    PREFIXES.iter().find_map(|p| kind.strip_prefix(p)).unwrap_or("")
}

/// 把关系里的 Target 解析成部件名（相对源部件所在目录；`/` 开头的是包内绝对路径）。
fn resolve(dir: &str, target: &str) -> String {
    let target = target.split(['#', '?']).next().unwrap_or("");
    let target = percent_decode(target.trim());
    let joined = match target.strip_prefix('/') {
        Some(abs) => abs.to_string(),
        None => format!("{dir}{target}"),
    };
    normalize(&joined)
}

fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in path.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

fn percent_decode(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = s.get(i + 1..i + 3).filter(|h| h.bytes().all(|c| c.is_ascii_hexdigit()));
            if let Some(v) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert_eq!(resolve("xl/", "worksheets/sheet1.xml"), "xl/worksheets/sheet1.xml");
        assert_eq!(resolve("xl/", "/xl/worksheets/sheet1.xml"), "xl/worksheets/sheet1.xml");
        assert_eq!(resolve("xl/worksheets/", "../theme/theme1.xml"), "xl/theme/theme1.xml");
        assert_eq!(resolve("", "xl/workbook.xml"), "xl/workbook.xml");
        assert_eq!(resolve("xl/", "a%20b.xml"), "xl/a b.xml");
        assert_eq!(percent_decode("%4"), "%4");
    }
}
