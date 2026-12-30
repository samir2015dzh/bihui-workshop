//! 解析（`java.util.Properties.load(InputStream)` 的规则）。
//!
//! `load(InputStream)` 按 ISO-8859-1 读字节，所以这里也按 Latin-1 解，不按 UTF-8：
//! 文件里写了中文的值，标准 读到的就是乱码，Rust 读到同样的乱码，行为一致。

use std::collections::HashMap;
use std::path::Path;

/// 解析 properties 文本（已按 Latin-1 解成字符）。
pub fn parse(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut lines = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));
    while let Some(first) = lines.next() {
        let trimmed = first.trim_start_matches([' ', '\t', '\x0c']);
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('!') {
            continue;
        }
        // 续行：行尾奇数个反斜杠
        let mut logical = String::new();
        let mut cur = trimmed.to_string();
        loop {
            let trailing = cur.chars().rev().take_while(|&c| c == '\\').count();
            if trailing % 2 == 1 {
                cur.pop();
                logical.push_str(&cur);
                match lines.next() {
                    Some(next) => cur = next.trim_start_matches([' ', '\t', '\x0c']).to_string(),
                    None => break,
                }
            } else {
                logical.push_str(&cur);
                break;
            }
        }
        let (k, v) = split_key(&logical);
        out.insert(unescape(k), unescape(v));
    }
    out
}

/// 键在第一个未转义的 `=`、`:` 或空白处结束；值前面的空白和一个分隔符去掉。
fn split_key(line: &str) -> (&str, &str) {
    let bytes: Vec<char> = line.chars().collect();
    let mut i = 0;
    let mut escaped = false;
    let mut key_end = bytes.len();
    while i < bytes.len() {
        let c = bytes[i];
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '=' || c == ':' || c == ' ' || c == '\t' || c == '\x0c' {
            key_end = i;
            break;
        }
        i += 1;
    }
    let key_bytes: usize = bytes[..key_end].iter().map(|c| c.len_utf8()).sum();
    let key = &line[..key_bytes];
    let mut rest = &line[key_bytes..];
    rest = rest.trim_start_matches([' ', '\t', '\x0c']);
    if let Some(r) = rest.strip_prefix(['=', ':']) {
        rest = r.trim_start_matches([' ', '\t', '\x0c']);
    }
    (key, rest)
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('f') => out.push('\x0c'),
            Some('u') => {
                let hex: String = it.by_ref().take(4).collect();
                let code = u32::from_str_radix(&hex, 16).ok();
                // 表情、生僻字拆成两个 `\uXXXX` 存的：读到前一半就看后面是不是接着后一半
                let low = code.filter(|c| (0xD800..0xDC00).contains(c)).and_then(|_| {
                    let next: String = it.clone().take(6).collect();
                    u32::from_str_radix(next.strip_prefix("\\u")?, 16).ok().filter(|c| (0xDC00..0xE000).contains(c))
                });
                let ch = match (code, low) {
                    (Some(hi), Some(lo)) => {
                        it.by_ref().take(6).for_each(drop);
                        char::from_u32(0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00))
                    }
                    _ => code.and_then(char::from_u32),
                };
                match ch {
                    Some(ch) => out.push(ch),
                    None => out.push_str(&hex),
                }
            }
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

/// 读 `app\default.properties`，缺的键用调用处给的默认值。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DefaultConfig {
    map: HashMap<String, String>,
}

impl DefaultConfig {
    /// 文件不存在时和 标准 一样当作空配置。
    pub fn load(path: impl AsRef<Path>) -> std::io::Result<DefaultConfig> {
        match std::fs::read(path) {
            Ok(bytes) => Ok(DefaultConfig::from_latin1(&bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(DefaultConfig::default()),
            Err(e) => Err(e),
        }
    }

    pub fn from_latin1(bytes: &[u8]) -> DefaultConfig {
        let text: String = bytes.iter().map(|&b| b as char).collect();
        DefaultConfig { map: parse(&text) }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.map.get(key).map(String::as_str)
    }

    pub fn string(&self, key: &str, def: &str) -> String {
        self.get(key).unwrap_or(def).to_string()
    }

    /// `Integer.parseInt`：标准 解析失败会抛异常；这里退回默认值。
    pub fn int(&self, key: &str, def: i32) -> i32 {
        self.get(key).and_then(|v| v.parse().ok()).unwrap_or(def)
    }

    /// `Float.parseFloat`（会先去掉首尾空白）。
    pub fn float(&self, key: &str, def: f32) -> f32 {
        self.get(key).and_then(|v| v.trim().parse().ok()).unwrap_or(def)
    }

    /// `Boolean.parseBoolean`：只有忽略大小写等于 `true` 才是真（所以 `flase` 是假）。
    pub fn bool(&self, key: &str, def: bool) -> bool {
        match self.get(key) {
            Some(v) => v.eq_ignore_ascii_case("true"),
            None => def,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn java_properties_rules() {
        let p = parse("# 注释\n! 也是注释\na=1\nb : 2\nc 3\nd=x\\\n   y\ne=\\u0041\\tz\n  f = sp ace  \ng=\n");
        assert_eq!(p["a"], "1");
        assert_eq!(p["b"], "2");
        assert_eq!(p["c"], "3");
        assert_eq!(p["d"], "xy");
        assert_eq!(p["e"], "A\tz");
        assert_eq!(p["f"], "sp ace  ");
        assert_eq!(p["g"], "");
        // 拆成两半存的表情、生僻字拼回来；只有一半的照旧原样留着
        let p = parse("a=D:\\\\\\ud83d\\ude00图\nb=\\ud83d\\u0041\nc=\\ud842\\udfb7\nd=\\ud83d\n");
        assert_eq!(p["a"], "D:\\😀图");
        assert_eq!(p["b"], "d83dA");
        assert_eq!(p["c"], "𠮷");
        assert_eq!(p["d"], "d83d");
    }

    #[test]
    fn parse_boolean_like_java() {
        let d = DefaultConfig::from_latin1(b"x=flase\ny=TRUE\nn=12\nf= 2.5 \n");
        assert!(!d.bool("x", true));
        assert!(d.bool("y", false));
        assert!(d.bool("missing", true));
        assert_eq!(d.int("n", 0), 12);
        assert_eq!(d.float("f", 0.0), 2.5);
    }
}
