//! LaTeX 数学公式语法校验与扩展命令排版测试。

#[test]
fn errors() {
    for bad in ["\\frac{a}", "\\notacommand", "x^1^2", "{a", "\\left( a", ""] {
        assert!(bh_formula::outline_mm(bad, 8.0).is_err(), "{bad:?} 应该报错");
    }
    assert!(bh_formula::outline_mm("x", 0.0).is_err());
    assert!(bh_formula::outline_mm("x", f64::NAN).is_err());
}

#[test]
fn extended_commands_render() {
    if bh_formula::font::fonts().is_none() {
        eprintln!("跳过：系统未安装 Cambria Math 字体");
        return;
    }
    let formulas = [
        "\\binom{n}{k} = \\frac{n!}{k!(n-k)!}",
        "\\dbinom{2n}{n} + \\tbinom{m}{2} + {a+b \\choose a}",
        "x \\in \\mathbb{R}^n, z \\in \\mathbb{C}, q \\in \\mathbb{Q}, k \\in \\mathbb{Z}",
        "\\mathcal{L}\\{f(t)\\} = F(s), \\mathfrak{g} \\oplus \\mathsf{A} + \\mathtt{01}",
        "A \\xrightarrow[n \\to \\infty]{\\text{一致收敛}} B \\xleftarrow{f^{-1}} C \\xleftrightarrow{\\sim} D",
        "\\overbrace{1 + 2 + \\cdots + n}^{n\\text{ 项}} = \\underbrace{x + x + \\cdots + x}_{k\\text{ 个}}",
        "\\overrightarrow{AB} + \\overleftarrow{CD} = \\overset{\\text{def}}{=} \\underset{x\\in S}{\\min} f(x)",
        "\\sum_{\\substack{1 \\le i \\le n \\\\ \\gcd(i,n)=1}} i \\equiv 0 \\pmod{n}",
        "\\boxed{E = mc^2} + \\cancel{x_0} + \\xcancel{y_0} + \\Bigl( \\frac{1}{2} \\Bigr)",
    ];
    for latex in formulas {
        let f = bh_formula::outline_mm(latex, 8.0).unwrap_or_else(|e| panic!("{latex} 失败：{e}"));
        assert!(f.width > 5.0 && f.height > 4.0, "{latex}: 尺寸异常 ({}, {})", f.width, f.height);
        assert!(!f.paths.is_empty(), "{latex}: 路径为空");
        assert!(f.paths.iter().all(|p| p.len() >= 2), "{latex}: 存在少于 2 点的路径");
    }
}
