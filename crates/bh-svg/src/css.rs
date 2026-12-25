//! `<style>` 里最简单的那部分规则：`标签`、`.类名`、`#编号`、`*`，几样连写的（`rect.box`、`.a.b`），逗号隔开的几个选择器。
//! Illustrator、draw.io 导出的字号、对齐、隐藏图层就写在这里；带层级、伪类的选择器不认。

/// 一条规则：选择器和声明原文。
type Rule = (String, String);

/// 第二项：跳过的规则（带层级、伪类的，`@media` 里的）有没有提到 `fill`、`stroke`。
#[derive(Default, Debug)]
pub struct Css(Vec<Rule>, bool);

impl Css {
    pub fn parse(svg: &str) -> Css {
        let (mut out, mut unsure) = (Vec::new(), false);
        let mut rest = svg;
        while let Some(i) = rest.find("<style") {
            rest = &rest[i + 6..];
            let Some(open) = rest.find('>') else { break };
            if rest[..open].ends_with('/') {
                rest = &rest[open..];
                continue;
            }
            let end = rest[open..].find("</style").map_or(rest.len(), |e| e + open);
            rules(&rest[open + 1..end], &mut out, &mut unsure);
            rest = &rest[end..];
        }
        Css(out, unsure)
    }

    pub fn unsure(&self) -> bool {
        self.1
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// 对上这个元素的全部声明，管得宽的在前（`*`、标签、类、编号），后面的盖掉前面的。
    pub fn decls<'a>(&self, tag: &str, get: impl Fn(&str) -> Option<&'a str>) -> String {
        if self.0.is_empty() {
            return String::new();
        }
        let (class, id) = (get("class").unwrap_or(""), get("id").unwrap_or(""));
        // 编号、类、标签各写了几个：排先后用
        let rank = |sel: &str| {
            let mut n = [0u8; 3];
            let mut rest = sel;
            while !rest.is_empty() {
                let len = rest[1..].find(['.', '#']).map_or(rest.len(), |i| i + 1);
                let (one, more) = rest.split_at(len);
                let at = match one.split_at_checked(1) {
                    Some(("*", "")) => None,
                    Some((".", c)) if class.split_ascii_whitespace().any(|x| x == c) => Some(1),
                    Some(("#", i)) if !id.is_empty() && i == id => Some(0),
                    _ if one == tag => Some(2),
                    _ => return None,
                };
                if let Some(i) = at {
                    n[i] = n[i].saturating_add(1);
                }
                rest = more;
            }
            Some(n)
        };
        let mut hit: Vec<([u8; 3], &str)> = self.0.iter().filter_map(|(sel, body)| Some((rank(sel)?, body.as_str()))).collect();
        hit.sort_by_key(|h| h.0);
        hit.iter().map(|h| h.1).collect::<Vec<_>>().join(";")
    }

    /// 某个属性最后是什么：自己的 style 最优先，然后是样式表，最后是同名属性。
    pub fn value<'a>(&self, tag: &str, get: impl Fn(&str) -> Option<&'a str>, name: &str) -> Option<String> {
        let find = |s: &str| {
            s.split(';').rev().find_map(|d| {
                let (k, v) = d.split_once(':')?;
                let v = v.trim().trim_end_matches("!important").trim();
                (k.trim().eq_ignore_ascii_case(name) && !v.is_empty()).then(|| v.to_string())
            })
        };
        get("style").and_then(find).or_else(|| find(&self.decls(tag, &get))).or_else(|| get(name).map(|v| v.trim().to_string()))
    }
}

fn rules(css: &str, out: &mut Vec<Rule>, unsure: &mut bool) {
    let paint = |s: &str| s.contains("fill") || s.contains("stroke");
    let mut s = String::new();
    let mut rest = css;
    while let Some(i) = rest.find("/*") {
        s.push_str(&rest[..i]);
        rest = rest[i..].find("*/").map_or("", |e| &rest[i + e + 2..]);
    }
    s.push_str(rest);
    let s = s.replace("<![CDATA[", " ").replace("]]>", " ");
    let mut rest = s.as_str();
    while let Some(open) = rest.find('{') {
        // 有些工具在规则之间写 `@charset "…";` 这样的一句
        let sel = rest[..open].rsplit(';').next().unwrap_or("").trim();
        let Some(len) = rest[open..].find('}') else { break };
        if sel.starts_with('@') {
            // `@media { … }`、`@font-face`：整段跳过（认括号层数）
            let mut depth = 0;
            let end = rest[open..].char_indices().find_map(|(i, c)| {
                depth += i32::from(c == '{') - i32::from(c == '}');
                (depth == 0).then_some(open + i + 1)
            });
            let end = end.unwrap_or(rest.len());
            *unsure |= paint(&rest[open..end]);
            rest = &rest[end..];
            continue;
        }
        let body = rest[open + 1..open + len].trim().replace('"', "'");
        for one in sel.split(',') {
            // `svg text`、`g > .a`、`a:hover` 这些对不上就算了
            let one = one.trim();
            if !one.is_empty() && !one.contains([' ', '>', ':', '[', '+', '~']) {
                out.push((one.to_string(), body.clone()));
            } else {
                *unsure |= paint(&body);
            }
        }
        rest = &rest[open + len + 1..];
    }
}
