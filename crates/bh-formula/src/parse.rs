//! LaTeX 数学子集 → 节点树。覆盖中学、大学常用写法；认不出的命令报错。

/// TeX 原子类别（决定原子之间的间距）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Ord,
    Op,
    Bin,
    Rel,
    Open,
    Close,
    Punct,
    Inner,
}

/// 排版样式（D 陈列、T 正文、S 上下标、SS 二级上下标）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Style {
    D,
    T,
    S,
    SS,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Accent {
    /// 用字体里的重音字形（组合字符）。
    Glyph(char, bool),
    Overline,
    Underline,
    /// 可横向拉伸的上方箭头（`\overrightarrow` 等）。
    OverArrow(char),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelKind {
    Forward,
    Backward,
    Cross,
}

/// 各列怎么对齐，和表格线（装在 `Box` 里：`Node` 一大，嵌套很深的公式解析时就会爆栈）：`{cc|c}` 的竖线画在第几列前面，`\\hline` 画在第几行上面。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Columns {
    /// `aligned`、`gather`、`dcases` 这些：每格按展示样式排（求和号是大的、上下限在上下），行间多留一点。
    pub display: bool,
    /// `aligned` 这种两列一对、对齐在等号上的：一对里面不留空。
    pub pairs: bool,
    pub align: Vec<char>,
    pub cols: Vec<usize>,
    pub rows: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Char { c: char, class: Class },
    /// 正体文字（`\text`），用文字字体，空格算字宽。
    Text(String),
    Group(Vec<Node>),
    Frac { num: Vec<Node>, den: Vec<Node>, style: Option<Style> },
    /// 无分数线双层堆叠（`\binom`、`\dbinom`、`\tbinom`、`{n \choose k}`、`{a \atop b}`）。
    Binom {
        num: Vec<Node>,
        den: Vec<Node>,
        left: Option<char>,
        right: Option<char>,
        style: Option<Style>,
    },
    Sqrt { index: Option<Vec<Node>>, body: Vec<Node> },
    Scripts { base: Box<Node>, sup: Option<Vec<Node>>, sub: Option<Vec<Node>> },
    /// 大运算符（∑∫ 等）；`limits` 为真时上下限放在上下方（陈列样式下）。
    BigOp { c: char, limits: bool },
    /// 函数名（sin、lim 等，正体）。
    OpName { name: String, limits: bool },
    /// 空白：`em` 或 `mu`（1/18 em）。
    Space { amount: f64, mu: bool },
    LeftRight { left: Option<char>, body: Vec<Node>, right: Option<char> },
    /// 手动指定高度的定界符（`\big`、`\Big`、`\bigg`、`\Bigg` 等）。
    BigDelim { ch: char, em: f64, class: Class },
    Accent { kind: Accent, body: Vec<Node> },
    /// 可伸缩箭头（`\xrightarrow[sub]{sup}`、`\xleftarrow` 等）。
    XArrow { arrow: char, sub: Option<Vec<Node>>, sup: Vec<Node> },
    /// 上下水平花括号（`\overbrace`、`\underbrace`），后接上下标时默认居中上下方放置。
    OverUnderBrace { over: bool, body: Vec<Node> },
    /// 任意上下堆叠标注（`\overset`、`\underset`、`\stackrel`）。
    OverUnder { over: bool, label: Vec<Node>, base: Vec<Node>, class: Class },
    /// 多行下标堆叠（`\substack{a \\ b}`）。
    Substack(Vec<Vec<Node>>),
    /// 矩形边框（`\boxed{...}`）。
    Boxed(Vec<Node>),
    /// 删除线（`\cancel`、`\bcancel`、`\xcancel`）。
    Cancel { kind: CancelKind, body: Vec<Node> },
    /// 占位留空不画笔迹（`\phantom{...}`）。
    Phantom(Vec<Node>),
    /// `gaps[i]`：第 i 行后面 `\\[2mm]` 加的额外行距（em，可为负）；没写就是 0（或数组短于行数）。
    Matrix { rows: Vec<Vec<Vec<Node>>>, left: Option<char>, right: Option<char>, array: bool, gaps: Vec<f64>, cols: Box<Columns> },
    Style(Style),
}

/// 数学字体修饰还原为对应的 ASCII 原字符（方便嵌套字体切换）。
fn unstyled_ascii(c: char) -> char {
    match c {
        'ℎ' => 'h',
        '\u{1D434}'..='\u{1D44D}' => char::from_u32('A' as u32 + (c as u32 - 0x1D434)).unwrap(),
        '\u{1D44E}'..='\u{1D467}' => char::from_u32('a' as u32 + (c as u32 - 0x1D44E)).unwrap(),
        _ => c,
    }
}

/// ASCII 字母 → 数学斜体（Unicode 数学字母区，h 用 ℎ）。
fn italic(c: char) -> char {
    let c = unstyled_ascii(c);
    match c {
        'h' => 'ℎ',
        'a'..='z' => char::from_u32(0x1D44E + (c as u32 - 'a' as u32)).unwrap(),
        'A'..='Z' => char::from_u32(0x1D434 + (c as u32 - 'A' as u32)).unwrap(),
        _ => c,
    }
}

/// 正体（`\mathrm`）。
fn roman(c: char) -> char {
    unstyled_ascii(c)
}

/// 粗体正体（`\mathbf`）。
fn bold(c: char) -> char {
    let c = unstyled_ascii(c);
    match c {
        'a'..='z' => char::from_u32(0x1D41A + (c as u32 - 'a' as u32)).unwrap(),
        'A'..='Z' => char::from_u32(0x1D400 + (c as u32 - 'A' as u32)).unwrap(),
        '0'..='9' => char::from_u32(0x1D7CE + (c as u32 - '0' as u32)).unwrap(),
        _ => c,
    }
}

/// 黑板粗体（`\mathbb`）。
fn blackboard(c: char) -> char {
    let c = unstyled_ascii(c);
    match c {
        'C' => 'ℂ',
        'H' => 'ℍ',
        'N' => 'ℕ',
        'P' => 'ℙ',
        'Q' => 'ℚ',
        'R' => 'ℝ',
        'Z' => 'ℤ',
        'A'..='Z' => char::from_u32(0x1D538 + (c as u32 - 'A' as u32)).unwrap(),
        'a'..='z' => char::from_u32(0x1D552 + (c as u32 - 'a' as u32)).unwrap(),
        '0'..='9' => char::from_u32(0x1D7D8 + (c as u32 - '0' as u32)).unwrap(),
        _ => c,
    }
}

/// 花体（`\mathcal` / `\mathscr`）。
fn calligraphic(c: char) -> char {
    let c = unstyled_ascii(c);
    match c {
        'B' => 'ℬ',
        'E' => 'ℰ',
        'F' => 'ℱ',
        'H' => 'ℋ',
        'I' => 'ℐ',
        'L' => 'ℒ',
        'M' => 'ℳ',
        'R' => 'ℛ',
        'e' => 'ℯ',
        'g' => 'ℊ',
        'o' => 'ℴ',
        'A'..='Z' => char::from_u32(0x1D49C + (c as u32 - 'A' as u32)).unwrap(),
        'a'..='z' => char::from_u32(0x1D4B6 + (c as u32 - 'a' as u32)).unwrap(),
        _ => c,
    }
}

/// 哥特体（`\mathfrak`）。
fn fraktur(c: char) -> char {
    let c = unstyled_ascii(c);
    match c {
        'C' => 'ℭ',
        'H' => 'ℌ',
        'I' => 'ℑ',
        'R' => 'ℜ',
        'Z' => 'ℨ',
        'A'..='Z' => char::from_u32(0x1D504 + (c as u32 - 'A' as u32)).unwrap(),
        'a'..='z' => char::from_u32(0x1D51E + (c as u32 - 'a' as u32)).unwrap(),
        _ => c,
    }
}

/// 无衬线（`\mathsf`）。
fn sans_serif(c: char) -> char {
    let c = unstyled_ascii(c);
    match c {
        'A'..='Z' => char::from_u32(0x1D5A0 + (c as u32 - 'A' as u32)).unwrap(),
        'a'..='z' => char::from_u32(0x1D5BA + (c as u32 - 'a' as u32)).unwrap(),
        '0'..='9' => char::from_u32(0x1D7E2 + (c as u32 - '0' as u32)).unwrap(),
        _ => c,
    }
}

/// 等宽体（`\mathtt`）。
fn monospace(c: char) -> char {
    let c = unstyled_ascii(c);
    match c {
        'A'..='Z' => char::from_u32(0x1D670 + (c as u32 - 'A' as u32)).unwrap(),
        'a'..='z' => char::from_u32(0x1D68A + (c as u32 - 'a' as u32)).unwrap(),
        '0'..='9' => char::from_u32(0x1D7F6 + (c as u32 - '0' as u32)).unwrap(),
        _ => c,
    }
}

/// 递归转换节点树中的普通字母字形（保留上下标、括号等内部结构）。
/// 字体命令换字用的函数。
fn font_map(name: &str) -> fn(char) -> char {
    match name {
        "mathit" | "it" => italic,
        "mathbf" | "boldsymbol" | "bm" | "bf" => bold,
        "mathbb" | "Bbb" => blackboard,
        "mathcal" | "mathscr" => calligraphic,
        "mathfrak" => fraktur,
        "mathsf" => sans_serif,
        "mathtt" => monospace,
        _ => roman,
    }
}

/// 字体命令管到花括号里的全部：上下标、分子分母、根号里面都算。
fn map_font_nodes(mut nodes: Vec<Node>, map_fn: fn(char) -> char) -> Vec<Node> {
    nodes.iter_mut().for_each(|n| map_font(n, map_fn));
    nodes
}

fn map_font(n: &mut Node, f: fn(char) -> char) {
    let all = |v: &mut [Node]| v.iter_mut().for_each(|n| map_font(n, f));
    match n {
        Node::Char { c, .. } => *c = f(*c),
        Node::Group(v) | Node::Boxed(v) | Node::Phantom(v) => all(v),
        Node::LeftRight { body, .. } | Node::Accent { body, .. } | Node::OverUnderBrace { body, .. } | Node::Cancel { body, .. } => all(body),
        Node::Frac { num, den, .. } | Node::Binom { num, den, .. } => [num, den].into_iter().for_each(|v| all(v)),
        Node::OverUnder { label, base, .. } => [label, base].into_iter().for_each(|v| all(v)),
        Node::Sqrt { index, body } => index.iter_mut().chain([body]).for_each(|v| all(v)),
        Node::XArrow { sub, sup, .. } => sub.iter_mut().chain([sup]).for_each(|v| all(v)),
        Node::Substack(rows) => rows.iter_mut().for_each(|v| all(v)),
        Node::Matrix { rows, .. } => rows.iter_mut().flatten().for_each(|v| all(v)),
        Node::Scripts { base, sup, sub } => {
            sup.iter_mut().chain(sub).for_each(|v| all(v));
            map_font(base, f);
        }
        Node::Text(_) | Node::BigOp { .. } | Node::OpName { .. } | Node::Space { .. } | Node::BigDelim { .. } | Node::Style(_) => {}
    }
}

/// 小写希腊字母（斜体）。
fn greek_lower(name: &str) -> Option<char> {
    let up = match name {
        "alpha" => 'α',
        "beta" => 'β',
        "gamma" => 'γ',
        "delta" => 'δ',
        "varepsilon" => 'ε',
        "zeta" => 'ζ',
        "eta" => 'η',
        "theta" => 'θ',
        "iota" => 'ι',
        "kappa" => 'κ',
        "lambda" => 'λ',
        "mu" => 'μ',
        "nu" => 'ν',
        "xi" => 'ξ',
        "omicron" => 'ο',
        "pi" => 'π',
        "rho" => 'ρ',
        "varsigma" => 'ς',
        "sigma" => 'σ',
        "tau" => 'τ',
        "upsilon" => 'υ',
        "varphi" => 'φ',
        "chi" => 'χ',
        "psi" => 'ψ',
        "omega" => 'ω',
        // 变体：ϵ ϑ ϕ ϱ ϖ ϰ
        "epsilon" => return Some('\u{1D716}'),
        "vartheta" => return Some('\u{1D717}'),
        "varkappa" => return Some('\u{1D718}'),
        "phi" => return Some('\u{1D719}'),
        "varrho" => return Some('\u{1D71A}'),
        "varpi" => return Some('\u{1D71B}'),
        _ => return None,
    };
    char::from_u32(0x1D6FC + (up as u32 - 'α' as u32))
}

fn greek_upper(name: &str) -> Option<char> {
    Some(match name {
        "Gamma" => 'Γ',
        "Delta" => 'Δ',
        "Theta" => 'Θ',
        "Lambda" => 'Λ',
        "Xi" => 'Ξ',
        "Pi" => 'Π',
        "Sigma" => 'Σ',
        "Upsilon" => 'Υ',
        "Phi" => 'Φ',
        "Psi" => 'Ψ',
        "Omega" => 'Ω',
        _ => return None,
    })
}

/// 单字符命令：(字符, 类别)。
fn symbol(name: &str) -> Option<(char, Class)> {
    use Class::*;
    Some(match name {
        "infty" => ('∞', Ord),
        "partial" => ('\u{1D715}', Ord),
        "nabla" => ('∇', Ord),
        "angle" => ('∠', Ord),
        "measuredangle" => ('∡', Ord),
        "sphericalangle" => ('∢', Ord),
        "triangle" | "bigtriangleup" => ('△', Ord),
        "triangledown" | "bigtriangledown" => ('▽', Ord),
        "triangleleft" => ('◁', Bin),
        "triangleright" => ('▷', Bin),
        "square" | "Box" => ('□', Ord),
        "blacksquare" => ('■', Ord),
        "diamond" | "Diamond" => ('⋄', Bin),
        "lozenge" => ('◊', Ord),
        "prime" => ('′', Ord),
        "backprime" => ('‵', Ord),
        "ldots" | "dots" | "dotsc" => ('…', Inner),
        "cdots" | "dotsb" | "dotsm" | "dotsi" => ('⋯', Inner),
        "vdots" => ('⋮', Ord),
        "ddots" => ('⋱', Inner),
        "degree" => ('°', Ord),
        "forall" => ('∀', Ord),
        "exists" => ('∃', Ord),
        "nexists" => ('∄', Ord),
        "emptyset" | "varnothing" => ('∅', Ord),
        "hbar" => ('ℏ', Ord),
        "ell" => ('ℓ', Ord),
        "aleph" => ('ℵ', Ord),
        "beth" => ('ℶ', Ord),
        "wp" => ('℘', Ord),
        "Re" => ('ℜ', Ord),
        "Im" => ('ℑ', Ord),
        "top" => ('⊤', Ord),
        "bot" => ('⊥', Ord),
        "clubsuit" => ('♣', Ord),
        "diamondsuit" => ('♢', Ord),
        "heartsuit" => ('♡', Ord),
        "spadesuit" => ('♠', Ord),
        "%" => ('%', Ord),
        "$" => ('$', Ord),
        "#" => ('#', Ord),
        "&" => ('&', Ord),
        "_" => ('_', Ord),
        "{" | "lbrace" => ('{', Open),
        "}" | "rbrace" => ('}', Close),
        "|" | "Vert" | "lVert" | "rVert" => ('‖', Ord),
        "vert" | "lvert" | "rvert" => ('|', Ord),
        "langle" => ('⟨', Open),
        "rangle" => ('⟩', Close),
        "lfloor" => ('⌊', Open),
        "rfloor" => ('⌋', Close),
        "lceil" => ('⌈', Open),
        "rceil" => ('⌉', Close),
        "backslash" => ('\\', Ord),
        "colon" => (':', Punct),
        "pm" => ('±', Bin),
        "mp" => ('∓', Bin),
        "times" => ('×', Bin),
        "div" => ('÷', Bin),
        "cdot" => ('⋅', Bin),
        "ast" => ('∗', Bin),
        "star" => ('⋆', Bin),
        "circ" => ('∘', Bin),
        "bullet" => ('∙', Bin),
        "cup" => ('∪', Bin),
        "cap" => ('∩', Bin),
        "uplus" => ('⊎', Bin),
        "sqcap" => ('⊓', Bin),
        "sqcup" => ('⊔', Bin),
        "oplus" => ('⊕', Bin),
        "ominus" => ('⊖', Bin),
        "otimes" => ('⊗', Bin),
        "oslash" => ('⊘', Bin),
        "odot" => ('⊙', Bin),
        "setminus" => ('∖', Bin),
        "wedge" | "land" => ('∧', Bin),
        "vee" | "lor" => ('∨', Bin),
        "amalg" => ('⨿', Bin),
        "leq" | "le" => ('≤', Rel),
        "geq" | "ge" => ('≥', Rel),
        "leqslant" => ('⩽', Rel),
        "geqslant" => ('⩾', Rel),
        "neq" | "ne" => ('≠', Rel),
        "approx" => ('≈', Rel),
        "equiv" => ('≡', Rel),
        "sim" => ('∼', Rel),
        "simeq" => ('≃', Rel),
        "asymp" => ('≍', Rel),
        "cong" => ('≅', Rel),
        "doteq" => ('≐', Rel),
        "propto" => ('∝', Rel),
        "nless" => ('≮', Rel),
        "ngtr" => ('≯', Rel),
        "nleq" => ('≰', Rel),
        "ngeq" => ('≱', Rel),
        "to" | "rightarrow" => ('→', Rel),
        "leftarrow" | "gets" => ('←', Rel),
        "Rightarrow" => ('⇒', Rel),
        "Leftarrow" => ('⇐', Rel),
        "Leftrightarrow" | "iff" => ('⇔', Rel),
        "leftrightarrow" => ('↔', Rel),
        "longrightarrow" => ('⟶', Rel),
        "longleftarrow" => ('⟵', Rel),
        "Longrightarrow" => ('⟹', Rel),
        "Longleftarrow" => ('⟸', Rel),
        "Longleftrightarrow" => ('⟺', Rel),
        "longleftrightarrow" => ('⟷', Rel),
        "mapsto" => ('↦', Rel),
        "longmapsto" => ('⟼', Rel),
        "hookrightarrow" => ('↪', Rel),
        "hookleftarrow" => ('↩', Rel),
        "nearrow" => ('↗', Rel),
        "searrow" => ('↘', Rel),
        "swarrow" => ('↙', Rel),
        "nwarrow" => ('↖', Rel),
        "uparrow" => ('↑', Rel),
        "downarrow" => ('↓', Rel),
        "updownarrow" => ('↕', Rel),
        "Uparrow" => ('⇑', Rel),
        "Downarrow" => ('⇓', Rel),
        "Updownarrow" => ('⇕', Rel),
        "in" => ('∈', Rel),
        "notin" => ('∉', Rel),
        "ni" | "owns" => ('∋', Rel),
        "subset" => ('⊂', Rel),
        "supset" => ('⊃', Rel),
        "subseteq" => ('⊆', Rel),
        "supseteq" => ('⊇', Rel),
        "nsubseteq" => ('⊈', Rel),
        "nsupseteq" => ('⊉', Rel),
        "subsetneq" => ('⊊', Rel),
        "supsetneq" => ('⊋', Rel),
        "sqsubseteq" => ('⊑', Rel),
        "sqsupseteq" => ('⊒', Rel),
        "perp" => ('⊥', Rel),
        "parallel" => ('∥', Rel),
        "nparallel" => ('∦', Rel),
        "mid" => ('∣', Rel),
        "nmid" => ('∤', Rel),
        "vdash" => ('⊢', Rel),
        "dashv" => ('⊣', Rel),
        "models" => ('⊨', Rel),
        "ll" => ('≪', Rel),
        "gg" => ('≫', Rel),
        "prec" => ('≺', Rel),
        "succ" => ('≻', Rel),
        "preceq" => ('⪯', Rel),
        "succeq" => ('⪰', Rel),
        "rightleftharpoons" => ('⇌', Rel),
        "because" => ('∵', Rel),
        "therefore" => ('∴', Rel),
        "neg" | "lnot" => ('¬', Ord),
        _ => return None,
    })
}

fn big_op(name: &str) -> Option<(char, bool)> {
    Some(match name {
        "sum" => ('∑', true),
        "prod" => ('∏', true),
        "coprod" => ('∐', true),
        "bigcup" => ('⋃', true),
        "bigcap" => ('⋂', true),
        "bigsqcup" => ('⨆', true),
        "biguplus" => ('⨄', true),
        "bigvee" => ('⋁', true),
        "bigwedge" => ('⋀', true),
        "bigoplus" => ('⨁', true),
        "bigotimes" => ('⨂', true),
        "bigodot" => ('⨀', true),
        "int" => ('∫', false),
        "iint" => ('∬', false),
        "iiint" => ('∭', false),
        "oint" => ('∮', false),
        "oiint" => ('∯', false),
        _ => return None,
    })
}

fn op_name(name: &str) -> Option<bool> {
    Some(match name {
        "sin" | "cos" | "tan" | "cot" | "sec" | "csc" | "arcsin" | "arccos" | "arctan" | "sinh" | "cosh" | "tanh" | "coth" | "log" | "ln"
        | "lg" | "exp" | "deg" | "dim" | "ker" | "hom" | "arg" | "sgn" | "rank" | "tr" | "diag" | "span" => false,
        "lim" | "max" | "min" | "sup" | "inf" | "det" | "gcd" | "lcm" | "Pr" | "limsup" | "liminf" | "argmax" | "argmin" => true,
        _ => return None,
    })
}

fn accent(name: &str) -> Option<Accent> {
    Some(match name {
        "vec" => Accent::Glyph('\u{20D7}', false),
        "hat" => Accent::Glyph('\u{0302}', false),
        "widehat" => Accent::Glyph('\u{0302}', true),
        "bar" => Accent::Glyph('\u{0304}', false),
        "dot" => Accent::Glyph('\u{0307}', false),
        "ddot" => Accent::Glyph('\u{0308}', false),
        "tilde" => Accent::Glyph('\u{0303}', false),
        "widetilde" => Accent::Glyph('\u{0303}', true),
        "check" => Accent::Glyph('\u{030C}', false),
        "breve" => Accent::Glyph('\u{0306}', false),
        "acute" => Accent::Glyph('\u{0301}', false),
        "grave" => Accent::Glyph('\u{0300}', false),
        "mathring" => Accent::Glyph('\u{030A}', false),
        "overline" => Accent::Overline,
        "underline" => Accent::Underline,
        "overrightarrow" => Accent::OverArrow('→'),
        "overleftarrow" => Accent::OverArrow('←'),
        "overleftrightarrow" => Accent::OverArrow('↔'),
        _ => return None,
    })
}

fn xarrow_char(name: &str) -> Option<char> {
    Some(match name {
        "xrightarrow" => '→',
        "xleftarrow" => '←',
        "xleftrightarrow" => '↔',
        "xRightarrow" => '⇒',
        "xLeftarrow" => '⇐',
        "xLeftrightarrow" => '⇔',
        "xmapsto" => '↦',
        "xhookrightarrow" => '↪',
        "xhookleftarrow" => '↩',
        "xrightleftharpoons" => '⇌',
        "xlongequal" => '=',
        _ => return None,
    })
}

fn big_delim_spec(name: &str) -> Option<(f64, Class)> {
    use Class::*;
    Some(match name {
        "big" | "bigm" => (1.2, Ord),
        "bigl" => (1.2, Open),
        "bigr" => (1.2, Close),
        "Big" | "Bigm" => (1.8, Ord),
        "Bigl" => (1.8, Open),
        "Bigr" => (1.8, Close),
        "bigg" | "biggm" => (2.4, Ord),
        "biggl" => (2.4, Open),
        "biggr" => (2.4, Close),
        "Bigg" | "Biggm" => (3.0, Ord),
        "Biggl" => (3.0, Open),
        "Biggr" => (3.0, Close),
        _ => return None,
    })
}

/// 单个 ASCII / Unicode 字符在数学模式下的类别和字形。
fn plain_char(c: char) -> Node {
    use Class::*;
    let (ch, class) = match c {
        'a'..='z' | 'A'..='Z' => (italic(c), Ord),
        '0'..='9' | '.' | '/' | '?' | '@' | '"' => (c, Ord),
        '+' => ('+', Bin),
        '-' => ('−', Bin),
        '*' => ('∗', Bin),
        '=' | '<' | '>' | ':' => (c, Rel),
        '(' | '[' => (c, Open),
        ')' | ']' => (c, Close),
        '!' => ('!', Close),
        ',' | ';' => (c, Punct),
        '|' => ('|', Ord),
        '\'' => ('′', Ord),
        '×' | '÷' | '±' | '·' => (c, Bin),
        '≤' | '≥' | '≠' | '≈' | '→' | '∈' => (c, Rel),
        _ => (c, Ord),
    };
    Node::Char { c: ch, class }
}

/// 把字母换成某种字体的写法。
type Styler = fn(char) -> char;

const MAX_PARSE_DEPTH: usize = 128;

struct Parser {
    s: Vec<char>,
    i: usize,
    depth: usize,
}

pub type Result<T> = std::result::Result<T, String>;

impl Parser {
    fn peek(&self) -> Option<char> {
        self.s.get(self.i).copied()
    }

    /// 刚吃掉 `\\` 之后：跳过 `*` 和紧跟着的 `[2mm]` 行距参数，返回额外行距（em）。
    /// 方括号里认不出是长度时不动它（当普通文字），免得把 `a\\[b]` 里的内容吞掉。
    fn row_gap(&mut self) -> f64 {
        if self.peek() == Some('*') {
            self.i += 1;
        }
        if self.peek() != Some('[') {
            return 0.0;
        }
        let Some(close) = self.s[self.i..].iter().take(48).position(|&c| c == ']') else { return 0.0 };
        let inner: String = self.s[self.i + 1..self.i + close].iter().collect();
        match tex_length_em(&inner) {
            Some(em) => {
                self.i += close + 1;
                em
            }
            None => 0.0,
        }
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(c) if c.is_whitespace()) {
            self.i += 1;
        }
    }

    fn expect(&mut self, c: char) -> Result<()> {
        self.skip_ws();
        if self.peek() == Some(c) {
            self.i += 1;
            Ok(())
        } else {
            Err(format!("第 {} 个字符处缺 '{c}'", self.i + 1))
        }
    }

    /// 读命令名（`\` 之后）：字母串，或单个非字母字符。
    fn command_name(&mut self) -> Result<String> {
        let start = self.i;
        while matches!(self.peek(), Some(c) if c.is_ascii_alphabetic()) {
            self.i += 1;
        }
        if self.i == start {
            match self.peek() {
                Some(c) => {
                    self.i += 1;
                    Ok(c.to_string())
                }
                None => Err("公式以 '\\' 结尾".into()),
            }
        } else {
            Ok(self.s[start..self.i].iter().collect())
        }
    }

    /// `{...}` 里的原样文字（`\text`、`\begin{...}` 的参数等）。
    fn raw_group(&mut self) -> Result<String> {
        self.expect('{')?;
        let mut depth = 1;
        let mut out = String::new();
        while let Some(c) = self.peek() {
            self.i += 1;
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(out);
                    }
                }
                '\\' => {
                    if let Some(n) = self.peek() {
                        if !n.is_ascii_alphabetic() {
                            self.i += 1;
                            out.push(n);
                            continue;
                        }
                    }
                }
                _ => {}
            }
            out.push(c);
        }
        Err("花括号没有闭合".into())
    }

    /// 一个参数：`{...}`、单个字符或单个命令。
    fn arg(&mut self) -> Result<Vec<Node>> {
        self.skip_ws();
        match self.peek() {
            Some('{') => {
                self.i += 1;
                let v = self.expr(&['}'])?;
                self.expect('}')?;
                Ok(v)
            }
            Some(_) => Ok(vec![self.atom()?.ok_or("缺参数")?]),
            None => Err("缺参数".into()),
        }
    }

    /// 可选参数 `[...]`。
    fn opt_arg(&mut self) -> Result<Option<Vec<Node>>> {
        self.skip_ws();
        if self.peek() == Some('[') {
            self.i += 1;
            let v = self.expr(&[']'])?;
            self.expect(']')?;
            Ok(Some(v))
        } else {
            Ok(None)
        }
    }

    /// 定界符（`\left` / `\right` / `\big` 后面那个）。`.` 表示不画。
    fn delimiter(&mut self) -> Result<Option<char>> {
        self.skip_ws();
        let c = self.peek().ok_or("缺定界符")?;
        self.i += 1;
        if c == '.' {
            return Ok(None);
        }
        if c != '\\' {
            return Ok(Some(c));
        }
        let name = self.command_name()?;
        match symbol(&name) {
            Some((ch, _)) => Ok(Some(ch)),
            None => Err(format!("不认识的定界符 \\{name}")),
        }
    }

    /// 解析到 `stop` 里的任一字符或结尾为止，支持中缀 `\over` / `\choose` / `\atop`。
    fn expr(&mut self, stop: &[char]) -> Result<Vec<Node>> {
        self.depth += 1;
        if self.depth > MAX_PARSE_DEPTH {
            return Err("公式嵌套层数过多".into());
        }
        let res = self.expr_inner(stop);
        self.depth -= 1;
        res
    }

    fn expr_inner(&mut self, stop: &[char]) -> Result<Vec<Node>> {
        let mut out = Vec::new();
        let mut infix: Option<String> = None;
        // `\bf`、`\rm`、`\it` 这种旧写法管到这一组结束：从 `out` 的第几个开始是这种字体
        let mut font: Option<(usize, Styler)> = None;
        let styled = |out: &mut Vec<Node>, font: &mut Option<(usize, Styler)>| {
            if let Some((from, f)) = font {
                let tail = out.split_off(*from);
                out.extend(map_font_nodes(tail, *f));
                *from = out.len();
            }
        };
        let mut top_part: Vec<Node> = Vec::new();
        loop {
            self.skip_ws();
            match self.peek() {
                None => break,
                Some(c) if stop.contains(&c) => break,
                Some('^') | Some('_') => {
                    let base = out.pop().unwrap_or(Node::Group(vec![]));
                    out.push(self.scripts(base)?);
                }
                Some('\\') if self.at_command(&["right", "end", "\\"]) || (stop.contains(&'&') && self.at_command(&["\\"])) => break,
                Some('\\') if self.at_command(&["over", "choose", "atop"]) => {
                    if infix.is_some() {
                        return Err("同一组里不能连续使用两个中缀分式命令".into());
                    }
                    self.i += 1;
                    infix = Some(self.command_name()?);
                    styled(&mut out, &mut font);
                    top_part = std::mem::take(&mut out);
                    font = font.map(|(_, f)| (0, f));
                }
                Some('\\') if self.at_command(&["bf", "rm", "it"]) && !self.font_with_arg() => {
                    self.i += 1;
                    let f = font_map(&self.command_name()?);
                    styled(&mut out, &mut font);
                    font = Some((out.len(), f));
                }
                Some(_) => {
                    if let Some(a) = self.atom()? {
                        let a = self.scripts(a)?;
                        out.push(a);
                    }
                }
            }
        }
        styled(&mut out, &mut font);
        if let Some(cmd) = infix {
            let node = match cmd.as_str() {
                "over" => Node::Frac { num: top_part, den: out, style: None },
                "choose" => Node::Binom { num: top_part, den: out, left: Some('('), right: Some(')'), style: None },
                "atop" => Node::Binom { num: top_part, den: out, left: None, right: None, style: None },
                _ => unreachable!(),
            };
            Ok(vec![node])
        } else {
            Ok(out)
        }
    }

    /// `\rm{d}x`：很多人当成 `\mathrm{d}x` 写，只管花括号里面。
    fn font_with_arg(&self) -> bool {
        self.s[self.i + 3..].iter().find(|c| !c.is_whitespace()) == Some(&'{')
    }

    fn at_command(&self, names: &[&str]) -> bool {
        if self.peek() != Some('\\') {
            return false;
        }
        names.iter().any(|n| {
            let cs: Vec<char> = n.chars().collect();
            let end = self.i + 1 + cs.len();
            end <= self.s.len()
                && self.s[self.i + 1..end] == cs[..]
                && (n.chars().all(|c| !c.is_ascii_alphabetic()) || !matches!(self.s.get(end), Some(c) if c.is_ascii_alphabetic()))
        })
    }

    /// 读紧跟着的 `^`、`_`（最多各一个）。
    fn scripts(&mut self, mut base: Node) -> Result<Node> {
        let mut sup: Option<Vec<Node>> = None;
        let mut sub = None;
        // 到现在为止上标里只有撇号
        let mut only_primes = false;
        loop {
            self.skip_ws();
            match self.peek() {
                Some('^') => {
                    if sup.is_some() && !only_primes {
                        return Err("重复的上标".into());
                    }
                    self.i += 1;
                    // `y'^2`：平方接在撇号后面
                    let v = self.arg()?;
                    sup.get_or_insert_default().extend(v);
                    only_primes = false;
                }
                Some('_') => {
                    if sub.is_some() {
                        return Err("重复的下标".into());
                    }
                    self.i += 1;
                    sub = Some(self.arg()?);
                }
                Some('\'') => {
                    // f'(x)、f''(x) 导数撇号并入上标
                    let mut primes = Vec::new();
                    while self.peek() == Some('\'') {
                        self.i += 1;
                        primes.push(Node::Char { c: '′', class: Class::Ord });
                    }
                    if let Some(existing) = &mut sup {
                        existing.extend(primes);
                    } else {
                        sup = Some(primes);
                        only_primes = true;
                    }
                }
                Some('\\') if self.at_command(&["limits", "nolimits"]) => {
                    self.i += 1;
                    let n = self.command_name()?;
                    let want = n == "limits";
                    match &mut base {
                        Node::BigOp { limits, .. } | Node::OpName { limits, .. } => *limits = want,
                        Node::OverUnderBrace { .. } => {}
                        _ => return Err(format!("\\{n} 只能跟在运算符后面")),
                    }
                }
                _ => break,
            }
        }
        if sup.is_none() && sub.is_none() {
            return Ok(base);
        }
        Ok(Node::Scripts { base: Box::new(base), sup, sub })
    }

    fn parse_substack(&mut self) -> Result<Node> {
        self.expect('{')?;
        let mut rows = Vec::new();
        loop {
            let row = self.expr(&['}'])?;
            rows.push(row);
            self.skip_ws();
            if self.at_command(&["\\"]) {
                self.i += 2;
                // \substack 里的行距参数没地方用，跳过就行（原来会当成文字画出来）
                self.row_gap();
                continue;
            }
            self.expect('}')?;
            break;
        }
        if rows.len() > 1 && rows.last().is_some_and(Vec::is_empty) {
            rows.pop();
        }
        Ok(Node::Substack(rows))
    }

    fn atom(&mut self) -> Result<Option<Node>> {
        self.skip_ws();
        let Some(c) = self.peek() else { return Ok(None) };
        self.depth += 1;
        if self.depth > MAX_PARSE_DEPTH {
            self.depth -= 1;
            return Err("公式嵌套层数过多".into());
        }
        self.i += 1;
        let res = match c {
            '{' => {
                let v = self.expr(&['}'])?;
                self.expect('}')?;
                Ok(Some(Node::Group(v)))
            }
            '}' => Err("多了一个 '}'".into()),
            '^' | '_' => Err(format!("'{c}' 缺少前导原子或请用花括号分组")),
            '~' => Ok(Some(Node::Space { amount: 1.0 / 3.0, mu: false })),
            '&' => Err("'&' 只能用在矩阵里".into()),
            '\\' => self.command(),
            _ => Ok(Some(plain_char(c))),
        };
        self.depth -= 1;
        res
    }

    fn command(&mut self) -> Result<Option<Node>> {
        let name = self.command_name()?;
        let n = name.as_str();
        if let Some(c) = greek_lower(n) {
            return Ok(Some(Node::Char { c, class: Class::Ord }));
        }
        if let Some(c) = greek_upper(n) {
            return Ok(Some(Node::Char { c, class: Class::Ord }));
        }
        if let Some((c, class)) = symbol(n) {
            return Ok(Some(Node::Char { c, class }));
        }
        if let Some((c, limits)) = big_op(n) {
            return Ok(Some(Node::BigOp { c, limits }));
        }
        if let Some(limits) = op_name(n) {
            return Ok(Some(Node::OpName { name: name.clone(), limits }));
        }
        if let Some(kind) = accent(n) {
            let body = self.arg()?;
            return Ok(Some(Node::Accent { kind, body }));
        }
        if let Some(arrow) = xarrow_char(n) {
            let sub = self.opt_arg()?;
            let sup = self.arg()?;
            return Ok(Some(Node::XArrow { arrow, sub, sup }));
        }
        if let Some((em, class)) = big_delim_spec(n) {
            let ch = self.delimiter()?.unwrap_or(' ');
            if ch == ' ' {
                return Ok(Some(Node::Space { amount: 0.12, mu: false }));
            }
            return Ok(Some(Node::BigDelim { ch, em, class }));
        }
        let node = match n {
            "frac" | "dfrac" | "tfrac" | "cfrac" => {
                let num = self.arg()?;
                let den = self.arg()?;
                let style = match n {
                    "dfrac" | "cfrac" => Some(Style::D),
                    "tfrac" => Some(Style::T),
                    _ => None,
                };
                Node::Frac { num, den, style }
            }
            "binom" | "dbinom" | "tbinom" => {
                let num = self.arg()?;
                let den = self.arg()?;
                let style = match n {
                    "dbinom" => Some(Style::D),
                    "tbinom" => Some(Style::T),
                    _ => None,
                };
                Node::Binom { num, den, left: Some('('), right: Some(')'), style }
            }
            "sqrt" => {
                let index = self.opt_arg()?;
                let body = self.arg()?;
                Node::Sqrt { index, body }
            }
            "overbrace" => Node::OverUnderBrace { over: true, body: self.arg()? },
            "underbrace" => Node::OverUnderBrace { over: false, body: self.arg()? },
            "overset" | "stackrel" => {
                let label = self.arg()?;
                let base = self.arg()?;
                let class = if n == "stackrel" { Class::Rel } else { Class::Ord };
                Node::OverUnder { over: true, label, base, class }
            }
            "underset" => {
                let label = self.arg()?;
                let base = self.arg()?;
                Node::OverUnder { over: false, label, base, class: Class::Ord }
            }
            "substack" => self.parse_substack()?,
            "ce" => {
                let t = crate::chem::to_latex(&self.raw_group()?)?;
                let mut p = Parser { s: t.chars().collect(), i: 0, depth: self.depth + 1 };
                let v = p.expr(&[])?;
                if p.i < p.s.len() {
                    return Err("化学式写法有误".into());
                }
                Node::Group(v)
            }
            "boxed" => Node::Boxed(self.arg()?),
            "cancel" => Node::Cancel { kind: CancelKind::Forward, body: self.arg()? },
            "bcancel" => Node::Cancel { kind: CancelKind::Backward, body: self.arg()? },
            "xcancel" => Node::Cancel { kind: CancelKind::Cross, body: self.arg()? },
            "phantom" => Node::Phantom(self.arg()?),
            "pmod" => {
                let m = self.arg()?;
                let mut v = vec![
                    Node::Space { amount: 0.6, mu: false },
                    Node::Char { c: '(', class: Class::Open },
                    Node::OpName { name: "mod".into(), limits: false },
                    Node::Space { amount: 4.0, mu: true },
                ];
                v.extend(m);
                v.push(Node::Char { c: ')', class: Class::Close });
                Node::Group(v)
            }
            "pod" => {
                let m = self.arg()?;
                let mut v = vec![Node::Space { amount: 0.6, mu: false }, Node::Char { c: '(', class: Class::Open }];
                v.extend(m);
                v.push(Node::Char { c: ')', class: Class::Close });
                Node::Group(v)
            }
            "bmod" => Node::Group(vec![
                Node::Space { amount: 4.0, mu: true },
                Node::OpName { name: "mod".into(), limits: false },
                Node::Space { amount: 4.0, mu: true },
            ]),
            "mod" => Node::Group(vec![
                Node::Space { amount: 0.6, mu: false },
                Node::OpName { name: "mod".into(), limits: false },
                Node::Space { amount: 4.0, mu: true },
            ]),
            "left" => {
                let left = self.delimiter()?;
                let body = self.expr(&[])?;
                self.skip_ws();
                if !self.at_command(&["right"]) {
                    return Err("\\left 没有对应的 \\right".into());
                }
                self.i += 1;
                self.command_name()?;
                let right = self.delimiter()?;
                Node::LeftRight { left, body, right }
            }
            "middle" => {
                let ch = self.delimiter()?.unwrap_or('|');
                Node::BigDelim { ch, em: 1.8, class: Class::Rel }
            }
            "right" => return Err("\\right 没有对应的 \\left".into()),
            "text" | "textrm" | "mbox" | "textnormal" | "textbf" | "textit" => Node::Text(self.raw_group()?),
            "operatorname" => {
                let limits = if self.peek() == Some('*') {
                    self.i += 1;
                    true
                } else {
                    false
                };
                Node::OpName { name: self.raw_group()?, limits }
            }
            "mathrm" | "rm" | "mathit" | "it" | "mathbf" | "boldsymbol" | "bm" | "bf" | "mathbb" | "Bbb" | "mathcal" | "mathscr" | "mathfrak" | "mathsf" | "mathtt" => {
                let body = self.arg()?;
                Node::Group(map_font_nodes(body, font_map(n)))
            }
            "not" => {
                let next = self.atom()?.ok_or_else(|| "\\not 后面缺少被否定符号".to_string())?;
                match next {
                    Node::Char { c, class } => {
                        let negated = match c {
                            '=' => Some('≠'),
                            '∈' => Some('∉'),
                            '<' => Some('≮'),
                            '>' => Some('≯'),
                            '≤' => Some('≰'),
                            '≥' => Some('≱'),
                            '⊂' => Some('⊄'),
                            '⊆' => Some('⊈'),
                            '⊃' => Some('⊅'),
                            '⊇' => Some('⊉'),
                            '≡' => Some('≢'),
                            '≈' => Some('≉'),
                            '∼' | '~' => Some('≁'),
                            '≅' => Some('≇'),
                            '∥' => Some('∦'),
                            '∣' | '|' => Some('∤'),
                            '∃' => Some('∄'),
                            '≺' => Some('⊀'),
                            '≻' => Some('⊁'),
                            '≼' => Some('⋠'),
                            '≽' => Some('⋡'),
                            _ => None,
                        };
                        if let Some(nc) = negated {
                            Node::Char { c: nc, class }
                        } else {
                            Node::Cancel { kind: CancelKind::Forward, body: vec![Node::Char { c, class }] }
                        }
                    }
                    other => Node::Cancel { kind: CancelKind::Forward, body: vec![other] },
                }
            }
            "color" => {
                // 单色绘图仪忽略颜色声明，避免粘贴含 `\color{red}` 的公式报错
                let _ = self.raw_group()?;
                return Ok(None);
            }
            "textcolor" => {
                let _ = self.raw_group()?;
                Node::Group(self.arg()?)
            }
            "," | "thinspace" => Node::Space { amount: 3.0, mu: true },
            ":" | ">" | "medspace" => Node::Space { amount: 4.0, mu: true },
            ";" | "thickspace" => Node::Space { amount: 5.0, mu: true },
            "!" | "negthinspace" => Node::Space { amount: -3.0, mu: true },
            " " => Node::Space { amount: 1.0 / 3.0, mu: false },
            "quad" => Node::Space { amount: 1.0, mu: false },
            "qquad" => Node::Space { amount: 2.0, mu: false },
            "displaystyle" => Node::Style(Style::D),
            "textstyle" => Node::Style(Style::T),
            "scriptstyle" => Node::Style(Style::S),
            "scriptscriptstyle" => Node::Style(Style::SS),
            "limits" | "nolimits" => return Ok(None),
            "begin" => self.environment()?,
            _ => return Err(format!("不认识的命令 \\{name}")),
        };
        Ok(Some(node))
    }

    /// `{cc|c}`：每列怎么对齐、竖线在哪。单独一个函数，免得 `environment` 层层嵌套时占太多栈。
    #[inline(never)]
    fn columns(&mut self) -> Result<(Vec<char>, Columns)> {
        let mut align = Vec::new();
        let mut lines = Columns::default();
        for c in self.raw_group()?.chars() {
            match c {
                'l' | 'c' | 'r' => align.push(c),
                '|' => lines.cols.push(align.len()),
                _ => {}
            }
        }
        Ok((align, lines))
    }

    /// 行首的 `\hline`。
    #[inline(never)]
    fn hlines(&mut self, row: usize, lines: &mut Columns) {
        self.skip_ws();
        while self.at_command(&["hline"]) {
            self.i += 6;
            self.skip_ws();
            lines.rows.push(row);
        }
    }

    /// `\begin{array}{cc} ... \end{array}` 以及 matrix、pmatrix、bmatrix、vmatrix、Bmatrix、cases、aligned。
    fn environment(&mut self) -> Result<Node> {
        let env = self.raw_group()?;
        let (left, right, array) = match env.as_str() {
            "array" => (None, None, true),
            "matrix" | "smallmatrix" | "aligned" | "align" | "align*" | "eqnarray" | "eqnarray*" | "split" | "gather" | "gather*" | "gathered" => (None, None, false),
            "pmatrix" => (Some('('), Some(')'), false),
            "bmatrix" => (Some('['), Some(']'), false),
            "Bmatrix" => (Some('{'), Some('}'), false),
            "vmatrix" => (Some('|'), Some('|'), false),
            "Vmatrix" => (Some('‖'), Some('‖'), false),
            "cases" | "dcases" => (Some('{'), None, false),
            "rcases" => (None, Some('}'), false),
            other => return Err(format!("不认识的环境 {other}")),
        };
        let (mut align, mut lines) = if array { self.columns()? } else { Default::default() };
        if matches!(env.as_str(), "cases" | "dcases" | "rcases") {
            align = vec!['l', 'l'];
        } else if matches!(env.as_str(), "aligned" | "align" | "align*" | "split") {
            align = vec!['r', 'l', 'r', 'l', 'r', 'l'];
        } else if matches!(env.as_str(), "eqnarray" | "eqnarray*") {
            align = vec!['r', 'c', 'l'];
        }
        lines.pairs = matches!(env.as_str(), "aligned" | "align" | "align*" | "split");
        lines.display = lines.pairs || matches!(env.as_str(), "eqnarray" | "eqnarray*" | "gather" | "gather*" | "gathered" | "dcases");
        let mut rows: Vec<Vec<Vec<Node>>> = vec![vec![]];
        let mut gaps: Vec<f64> = Vec::new();
        loop {
            if rows.last().is_some_and(Vec::is_empty) {
                self.hlines(rows.len() - 1, &mut lines);
            }
            let mut cell = self.expr(&['&'])?;
            if lines.pairs && rows.last().is_some_and(|r| r.len() % 2 == 1) {
                // `a &= b`：等号前面要当成有东西，才留得出等号该有的空
                cell.insert(0, Node::Group(vec![]));
            }
            rows.last_mut().unwrap().push(cell);
            self.skip_ws();
            if self.peek() == Some('&') {
                self.i += 1;
                continue;
            }
            if self.at_command(&["\\"]) {
                self.i += 2;
                gaps.resize(rows.len(), 0.0);
                gaps[rows.len() - 1] = self.row_gap();
                rows.push(vec![]);
                continue;
            }
            if self.at_command(&["end"]) {
                self.i += 1;
                self.command_name()?;
                let e = self.raw_group()?;
                if e != env {
                    return Err(format!("\\begin{{{env}}} 和 \\end{{{e}}} 不配对"));
                }
                break;
            }
            return Err(format!("{env} 没有结束"));
        }
        // 末尾的空行（最后一行后面多写了 \\）去掉
        if rows.len() > 1 && rows.last().is_some_and(|r| r.len() == 1 && r[0].is_empty()) {
            rows.pop();
        }
        gaps.truncate(rows.len());
        lines.align = align;
        Ok(Node::Matrix { rows, left, right, array, gaps, cols: Box::new(lines) })
    }
}

/// TeX 长度换算成 em（按 10pt 字号：1em = 10pt，1ex ≈ 0.43em）。认不出返回 None。
fn tex_length_em(s: &str) -> Option<f64> {
    let t = s.trim();
    let num_end = t
        .char_indices()
        .find(|&(i, c)| !(c.is_ascii_digit() || c == '.' || ((c == '-' || c == '+') && i == 0)))
        .map_or(t.len(), |(i, _)| i);
    let (n, unit) = t.split_at(num_end);
    let unit = unit.trim();
    let k = match n {
        "" => 1.0,
        "-" => -1.0,
        "+" => 1.0,
        _ => n.parse::<f64>().ok()?,
    };
    let pt = 0.1;
    let per = match unit {
        "em" => 1.0,
        "ex" => 0.43,
        "pt" => pt,
        "bp" => pt * 72.27 / 72.0,
        "mm" => pt * 72.27 / 25.4,
        "cm" => pt * 72.27 / 2.54,
        "in" => pt * 72.27,
        "pc" => pt * 12.0,
        "dd" => pt * 1238.0 / 1157.0,
        "mu" => 1.0 / 18.0,
        "sp" => pt / 65536.0,
        "\\baselineskip" | "\\normalbaselineskip" => 1.2,
        "\\jot" => 0.3,
        _ => return None,
    };
    let em = k * per;
    em.is_finite().then_some(em.clamp(-10.0, 10.0))
}

/// 解析整条公式（支持顶层 `\\` 多行公式，自动按左对齐多行排版）。
pub fn parse(src: &str) -> Result<Vec<Node>> {
    let mut p = Parser { s: src.chars().collect(), i: 0, depth: 0 };
    let first = p.expr(&[])?;
    p.skip_ws();
    if p.at_command(&["\\"]) {
        let mut rows = vec![vec![first]];
        let mut gaps = Vec::new();
        while p.at_command(&["\\"]) {
            p.i += 2;
            gaps.push(p.row_gap());
            let row = p.expr(&[])?;
            rows.push(vec![row]);
            p.skip_ws();
        }
        if p.i < p.s.len() {
            let rest: String = p.s[p.i..].iter().take(10).collect();
            return Err(format!("多余的内容：{rest}"));
        }
        if rows.len() > 1 && rows.last().is_some_and(|r| r.len() == 1 && r[0].is_empty()) {
            rows.pop();
        }
        gaps.truncate(rows.len());
        return Ok(vec![Node::Matrix { rows, left: None, right: None, array: false, gaps, cols: Box::new(Columns { align: vec!['l'], display: true, ..Default::default() }) }]);
    }
    if p.i < p.s.len() {
        let rest: String = p.s[p.i..].iter().take(10).collect();
        return Err(format!("多余的内容：{rest}"));
    }
    Ok(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_spacing_argument_is_not_drawn() {
        // `\\[2mm]` 的 [2mm] 原来被当成文字画出来
        let top = parse("a\\\\[2mm]b").unwrap();
        let Node::Matrix { rows, gaps, .. } = &top[0] else { panic!("{top:?}") };
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1][0], parse("b").unwrap());
        assert!((gaps[0] - 0.569).abs() < 0.01, "{gaps:?}");
        let m = parse("\\begin{matrix}1\\\\[-1ex]2\\\\*[3pt]3\\end{matrix}").unwrap();
        let Node::Matrix { rows, gaps, .. } = &m[0] else { panic!("{m:?}") };
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1][0], parse("2").unwrap());
        assert_eq!(rows[2][0], parse("3").unwrap());
        assert!((gaps[0] + 0.43).abs() < 1e-9 && (gaps[1] - 0.3).abs() < 1e-9, "{gaps:?}");
        let sub = parse("\\sum_{\\substack{i\\\\[1pt]j}}x").unwrap();
        assert_eq!(sub, parse("\\sum_{\\substack{i\\\\j}}x").unwrap());
        // 方括号里不是长度：照常当文字
        let lit = parse("a\\\\[b]").unwrap();
        let Node::Matrix { rows, .. } = &lit[0] else { panic!() };
        assert_eq!(rows[1][0], parse("[b]").unwrap());
        // 额外行距真的拉开了两行
        let tight = crate::outline_mm("a\\\\b", 10.0).unwrap();
        let loose = crate::outline_mm("a\\\\[5mm]b", 10.0).unwrap();
        assert!(loose.height > tight.height + 1.0, "{} / {}", loose.height, tight.height);
    }

    #[test]
    fn superscript_after_primes() {
        let a = parse("y'^2").unwrap();
        assert_eq!(a, parse("y^{\\prime 2}").unwrap());
        assert!(parse("f'^{2}(x)+f''_1^2").is_ok());
        assert!(parse("x^2^3").is_err() && parse("x'^2^3").is_err());
    }

    /// 对齐在等号上的多行公式：和写成一行时的空一样宽；求和号是大的。
    #[test]
    fn aligned_rows_look_like_single_lines() {
        let size = |s: &str| crate::outline_mm(s, 10.0).map(|f| (f.width, f.height)).unwrap();
        let (one, _) = size("y = ax + b");
        for s in ["\\begin{aligned} y &= ax + b \\end{aligned}", "\\begin{split} y &= ax + b \\\\ y &= a \\end{split}"] {
            assert!((size(s).0 - one).abs() < 0.1, "{s} {} / {one}", size(s).0);
        }
        let (_, tall) = size("\\sum_{i=1}^{n} i");
        assert!((size("\\begin{gather}\\sum_{i=1}^{n} i\\end{gather}").1 - tall).abs() < 0.1);
        // 矩阵照旧：列间留一个字宽，格子里按正文样式
        assert!(size("\\begin{matrix}\\sum_{i=1}^{n} i\\end{matrix}").1 < tall - 1.0);
        assert!((size("\\begin{matrix}a&b\\end{matrix}").0 - size("ab").0 - 10.0).abs() < 1.0);
    }

    /// 旧写法的字体命令管到这一组结束。
    #[test]
    fn old_font_switches_cover_the_group() {
        let draw = |s: &str| format!("{:?}", crate::outline_mm(s, 10.0).unwrap());
        let same = |a: &str, b: &str| assert_eq!(draw(a), draw(b), "{a}");
        same("{\\bf AB}C", "\\mathbf{AB}C");
        same("\\mathrm{x_{max}}", "\\mathrm{x}_{\\mathrm{max}}");
        same("\\mathbf{\\frac{a}{\\sqrt{b}}}", "\\frac{\\mathbf{a}}{\\sqrt{\\mathbf{b}}}");
        same("x{\\rm ABC}_1", "x\\mathrm{ABC}_1");
        same("{\\bf A \\rm B}", "\\mathbf{A}\\mathrm{B}");
        same("{\\bf A \\over B}", "{\\mathbf{A} \\over \\mathbf{B}}");
        // 带花括号的照旧只管括号里
        same("\\bf{A}B", "\\mathbf{A}B");
        same("x_\\bf A", "x_{\\mathbf{A}}");
    }

    #[test]
    fn basics() {
        assert!(parse("\\frac{a+b}{c^2}=\\sqrt{x_1+x_2}").is_ok());
        assert!(parse("\\left(\\frac{a}{b}\\right)^2").is_ok());
        assert!(parse("\\begin{pmatrix}1&2\\\\3&4\\end{pmatrix}").is_ok());
        assert!(parse("\\sum_{i=1}^{n}i").is_ok());
        assert!(parse("\\binom{n}{k} + \\dbinom{2n}{n} + {m \\choose 2}").is_ok());
        assert!(parse("x \\in \\mathbb{R}^n, \\mathcal{L}, \\mathfrak{g}, \\mathbb Z").is_ok());
        assert!(parse("A \\xrightarrow[n\\to\\infty]{\\text{同构}} B \\xleftarrow{f} C").is_ok());
        assert!(parse("\\overbrace{a_1+\\cdots+a_n}^{n\\text{ 项}} = \\underbrace{x+\\cdots+x}_{k}").is_ok());
        assert!(parse("\\sum_{\\substack{1\\le i\\le n \\\\ i\\neq j}} \\overset{*}{=} a \\pmod{p}").is_ok());
        assert!(parse("\\boxed{\\cancel{x} + f'(x)}").is_ok());
        assert!(parse("\\fooo").is_err());
        assert!(parse("x^1^2").is_err());
        assert!(parse("{a").is_err());
    }

    #[test]
    fn multiline_and_deep_nesting_guard() {
        // 顶层 `\\` 多行公式正常排版出轮廓且不报错
        let multi = crate::outline_mm(r"a + b = c \\ x^2 + y^2 = r^2 \\ \overline{}", 8.0).expect("multiline formula");
        assert!(multi.width > 5.0 && multi.height > 8.0);
        assert!(!multi.paths.is_empty());

        // 超深花括号嵌套与无花括号单命令嵌套均优雅返回 Err 而非栈溢出崩溃
        let deep = format!("{}{}{}", "{".repeat(200), "x", "}".repeat(200));
        assert!(parse(&deep).is_err());
        let deep_unbraced = format!("{}x", "\\hat ".repeat(500));
        assert!(parse(&deep_unbraced).is_err());
        assert!(parse("x^^2").is_err());
        assert!(parse("x__2").is_err());
    }

    #[test]
    fn round5_extended_latex_commands_and_environments_render() {
        let cases = [
            r"\mathring{A} + \bm{x} + {\bf B} + {\rm d}x + {\it f}",
            r"a \not= b, x \not\in S, \not\subset, \not\alpha",
            r"\color{red} x + \textcolor{blue}{y^2}",
            r"\begin{smallmatrix} 1 & 2 \\ 3 & 4 \end{smallmatrix}",
            r"\begin{align*} a &= b + c \\ d &= e \end{align*}",
            r"\begin{rcases} x=1 \\ y=2 \end{rcases}",
            r"\begin{dcases} \frac{1}{2} & x>0 \\ 0 & x\le 0 \end{dcases}",
        ];
        for src in cases {
            let out = crate::outline_mm(src, 8.0).unwrap_or_else(|e| panic!("formula `{src}` failed: {e}"));
            assert!(out.width > 0.0 && out.height > 0.0 && !out.paths.is_empty(), "empty outline for `{src}`");
        }
    }
}
