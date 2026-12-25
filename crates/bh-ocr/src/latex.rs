//! 公式识图：让云端把公式图片转成 LaTeX，再把回答清理成公式窗口能用的样子。

/// 不同模型的提示词。PaddleOCR-VL 有专门的公式任务词。
pub fn prompt_for(model: &str) -> &'static str {
    if model.to_lowercase().contains("paddleocr") {
        "Formula Recognition:"
    } else {
        "把图中的数学、物理或化学公式转成 LaTeX。只输出 LaTeX 本身：不要 $ 符号、不要代码块、不要解释。多行公式用 \\\\ 分行。化学式用 \\mathrm{} 写元素符号。"
    }
}

/// 把回答清理成纯 LaTeX：去掉代码块、`$$`、`\[ \]`、`\( \)`、`\begin{equation}` 外壳和解释性文字。
pub fn clean(reply: &str) -> String {
    let mut s = reply.trim().to_string();
    // 代码块
    if let Some(a) = s.find("```") {
        let rest = &s[a + 3..];
        let rest = rest.strip_prefix("latex").or_else(|| rest.strip_prefix("tex")).unwrap_or(rest);
        let body = rest.split("```").next().unwrap_or(rest);
        s = body.trim().to_string();
    }
    // 只取第一对 $$…$$ / \[…\] 里的内容
    for (l, r) in [("$$", "$$"), ("\\[", "\\]"), ("\\(", "\\)"), ("$", "$")] {
        if let Some(a) = s.find(l) {
            if let Some(b) = s[a + l.len()..].find(r) {
                s = s[a + l.len()..a + l.len() + b].trim().to_string();
                break;
            }
        }
    }
    for env in ["equation*", "equation", "displaymath", "align*", "align", "gather*", "gather"] {
        let (b, e) = (format!("\\begin{{{env}}}"), format!("\\end{{{env}}}"));
        if let (Some(i), Some(j)) = (s.find(&b), s.rfind(&e)) {
            if i < j {
                s = s[i + b.len()..j].trim().to_string();
            }
        }
    }
    // 开头的说明（「公式是：」）去掉
    for p in ["LaTeX:", "LaTeX：", "公式：", "公式:", "答："] {
        if let Some(r) = s.strip_prefix(p) {
            s = r.trim().to_string();
        }
    }
    // 矩阵、cases、aligned 里的 & 是分列用的，公式窗口认：去掉的话几列挤成一列
    if s.contains("\\begin{") {
        return s.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ");
    }
    // 对齐符号公式窗口不认，多行之间的 & 去掉
    let s = s.replace("&=", "=").replace(" & ", " ");
    s.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" \\\\ ").replace("\\\\ \\\\", "\\\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_common_reply_shapes() {
        assert_eq!(clean("```latex\nF = G\\frac{m_1 m_2}{r^2}\n```"), "F = G\\frac{m_1 m_2}{r^2}");
        assert_eq!(clean("公式是：$$E=mc^2$$，这是质能方程。"), "E=mc^2");
        assert_eq!(clean("\\[ a^2+b^2=c^2 \\]"), "a^2+b^2=c^2");
        assert_eq!(clean("\\begin{equation}x=\\frac{-b\\pm\\sqrt{b^2-4ac}}{2a}\\end{equation}"), "x=\\frac{-b\\pm\\sqrt{b^2-4ac}}{2a}");
        assert_eq!(clean("\\begin{align}\ny &= 2x \\\\\nz &= 3\n\\end{align}").matches("&").count(), 0);
        assert_eq!(clean("\\begin{aligned}\ny &= 2x \\\\\nz &= 3\n\\end{aligned}"), "\\begin{aligned} y &= 2x \\\\ z &= 3 \\end{aligned}");
        assert_eq!(clean("$$\\begin{pmatrix} 1 & 2 \\\\ 3 & 4 \\end{pmatrix}$$"), "\\begin{pmatrix} 1 & 2 \\\\ 3 & 4 \\end{pmatrix}");
        assert_eq!(clean("LaTeX: 2H_2+O_2=2H_2O"), "2H_2+O_2=2H_2O");
    }
}
