//! 内置公式模板：数学、物理、化学，内容在 `library.txt`。

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Entry {
    pub subject: &'static str,
    pub group: &'static str,
    pub name: &'static str,
    pub latex: &'static str,
}

pub const SUBJECTS: [&str; 3] = ["数学", "物理", "化学"];

pub fn all() -> &'static [Entry] {
    static ALL: std::sync::OnceLock<Vec<Entry>> = std::sync::OnceLock::new();
    ALL.get_or_init(|| {
        let (mut subject, mut group) = ("", "");
        let mut v = Vec::new();
        for l in include_str!("library.txt").lines().map(str::trim) {
            if let Some(h) = l.strip_prefix('#') {
                (subject, group) = h.split_once('/').map(|(a, b)| (a.trim(), b.trim())).unwrap_or((h.trim(), ""));
            } else if let Some((n, t)) = l.split_once('|') {
                v.push(Entry { subject, group, name: n.trim(), latex: t.trim() });
            }
        }
        v
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hand::Hand;

    #[test]
    fn every_entry_lays_out() {
        let v = all();
        assert!(v.len() >= 150, "{}", v.len());
        assert!(v.iter().all(|e| SUBJECTS.contains(&e.subject) && !e.group.is_empty()));
        for (i, e) in v.iter().enumerate() {
            assert!(!v[..i].iter().any(|o| (o.subject, o.name) == (e.subject, e.name)), "重名 {}", e.name);
        }
        if crate::font::fonts().is_none() {
            return;
        }
        let bad: Vec<String> = v.iter().filter_map(|e| crate::outline_mm(e.latex, 8.0).err().map(|x| format!("{}：{x}", e.name))).collect();
        assert!(bad.is_empty(), "{bad:#?}");
        for e in v {
            let a = crate::outline_mm(e.latex, 8.0).unwrap();
            let mut miss = Vec::new();
            let mut g = |c: char| {
                // 只有字母、数字、汉字和少数标点该来问字体
                if !c.is_alphanumeric() && !",.;:!?%()'\"#&、（）".contains(c) {
                    miss.push(c);
                }
                Some(vec![vec![(0.0, 0.0), (1.0, 1.0)]])
            };
            let b = crate::hand_mm(e.latex, 8.0, Hand { glyph: &mut g, wobble: 50.0, seed: 1 }).unwrap();
            assert_eq!((a.width, a.height), (b.width, b.height), "{}", e.name);
            assert!(miss.is_empty(), "{} 缺单线笔画 {miss:?}", e.name);
            for p in b.paths.iter().flatten() {
                assert!(p[0] > -0.6 && p[1] > -0.6 && p[0] < b.width + 0.6 && p[1] < b.height + 0.6, "{} {p:?} {} {}", e.name, b.width, b.height);
            }
        }
    }
}
