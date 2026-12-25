//! `roxmltree` 每深一层就多递归一次：几千层的标签（几十 KB 的文件）能把栈撑爆，整个程序直接退出，
//! 来不及报错也来不及自动备份。这里在解析之前先扫一遍标签数层数，太深的直接报错。

/// 最多嵌套多少层。正常的 SVG、Word、Excel 只有几层到几十层。
pub const MAX_DEPTH: usize = 512;

/// 和 `roxmltree::Document::parse_with_options`（允许 DTD）一样，只是嵌套太深时报错而不是撑爆栈。
pub fn parse(src: &str) -> Result<roxmltree::Document<'_>, Error> {
    if too_deep(src) {
        return Err(Error::TooDeep);
    }
    let opts = roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() };
    roxmltree::Document::parse_with_options(src, opts).map_err(Error::Xml)
}

#[derive(Debug)]
pub enum Error {
    TooDeep,
    Xml(roxmltree::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Error::TooDeep => write!(f, "标签嵌套超过 {MAX_DEPTH} 层"),
            Error::Xml(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

/// 标签有没有套到 [`MAX_DEPTH`] 层以上。
fn too_deep(src: &str) -> bool {
    let b = src.as_bytes();
    let (mut i, mut depth) = (0, 0usize);
    // 跳到 `end` 后面；没有结尾就到头
    let skip = |from: usize, end: &str| src[from..].find(end).map_or(b.len(), |e| from + e + end.len());
    while let Some(p) = src[i..].find('<') {
        i += p;
        let rest = &b[i..];
        if rest.starts_with(b"<!--") {
            i = skip(i + 4, "-->");
        } else if rest.starts_with(b"<![CDATA[") {
            i = skip(i + 9, "]]>");
        } else if rest.starts_with(b"<?") {
            i = skip(i + 2, "?>");
        } else if rest.starts_with(b"</") {
            depth = depth.saturating_sub(1);
            i += 2;
        } else if rest.starts_with(b"<!") {
            // DTD 里的实体可以带标签，用到的地方会展开；一层层往里引用时深度相加，所以这里的标签只加不减
            i += 2;
            let mut quote = 0u8;
            let mut open = 0i32;
            while i < b.len() {
                match b[i] {
                    c if quote != 0 => {
                        if c == quote {
                            quote = 0;
                        } else if c == b'<' && b.get(i + 1).is_some_and(|c| *c != b'/' && *c != b'!' && *c != b'?') {
                            depth += 1;
                        }
                    }
                    b'<' if b[i..].starts_with(b"<!--") => {
                        i = skip(i + 4, "-->");
                        continue;
                    }
                    b'<' => open += 1,
                    c @ (b'"' | b'\'') => quote = c,
                    b'>' if open == 0 => break,
                    b'>' => open -= 1,
                    _ => {}
                }
                i += 1;
            }
            i = (i + 1).min(b.len());
        } else {
            // 开始标签：找到引号外面的 `>`，前面是 `/` 就是自己收尾的
            let mut quote = 0u8;
            i += 1;
            while i < b.len() {
                match b[i] {
                    c if quote != 0 => {
                        if c == quote {
                            quote = 0
                        }
                    }
                    c @ (b'"' | b'\'') => quote = c,
                    b'>' => break,
                    _ => {}
                }
                i += 1;
            }
            if i < b.len() && b[i - 1] != b'/' {
                depth += 1;
            }
            i = (i + 1).min(b.len());
        }
        if depth > MAX_DEPTH {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nest(n: usize) -> String {
        format!("{}{}", "<g>".repeat(n), "</g>".repeat(n))
    }

    #[test]
    fn deep_nesting_is_an_error_not_a_crash() {
        assert!(parse(&nest(200)).is_ok());
        assert!(matches!(parse(&nest(100_000)), Err(Error::TooDeep)));
        // 没有收尾的也一样
        assert!(matches!(parse(&"<g>".repeat(100_000)), Err(Error::TooDeep)));
        // 藏在实体里的
        let e = format!("<!DOCTYPE g [<!ENTITY a \"{}\"><!ENTITY b '{}'>]><g>&b;</g>", nest(300), "<g>".repeat(300) + "&a;" + &"</g>".repeat(300));
        assert!(matches!(parse(&e), Err(Error::TooDeep)));
    }

    #[test]
    fn ordinary_documents_are_not_miscounted() {
        // 自己收尾的、注释、CDATA、处理指令、属性里的尖括号都不算层数
        let mut s = String::from("<?xml version=\"1.0\"?><!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \"a.dtd\" [<!ENTITY ns \"http://x\"><!-- it's > -->]>\n<svg>");
        for _ in 0..2000 {
            s.push_str("<a t='>'/><b x=\"/\"></b><!-- <c> --><![CDATA[<d>]]><?p <e> ?>");
        }
        s.push_str("</svg>");
        let d = parse(&s).unwrap();
        assert_eq!(d.root_element().children().filter(|n| n.is_element()).count(), 4000);
    }
}
