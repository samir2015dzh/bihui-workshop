//! 路径：点坐标 x,y 交替，每点一个类型（0 抬笔移动到，1 落笔画到）。

/// 点类型。
pub const MOVE: u8 = 0;
pub const LINE: u8 = 1;

/// 一条路径是什么。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SrcKind {
    /// 没有来源信息（外部 G-code、图片、SVG 等）。
    #[default]
    Unknown,
    /// 文字。
    Text,
    /// 标点和符号。
    Punct,
    /// 画板图形、流程图。
    Graphic,
    Formula,
    /// 表格边框。
    Border,
}

/// 路径的来源：哪个元素、哪个格子、第几个字。只随路径一起带着走，不影响坐标和输出。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Src {
    /// 画布元素下标；不是画布页时为 [`Src::NONE`]。
    pub el: u32,
    /// 表格里的格子号（行 × 列数 + 列）；不是表格为 0。
    pub cell: u32,
    /// 元素（或格子）文字里的第几个字符（UTF-16 下标）；不是文字时是第几条线。
    pub ch: u32,
    pub kind: SrcKind,
}

impl Src {
    pub const NONE: u32 = u32::MAX;

    pub fn new(kind: SrcKind, ch: usize) -> Src {
        Src { el: Src::NONE, cell: 0, ch: ch as u32, kind }
    }
}

impl Default for Src {
    fn default() -> Self {
        Src { el: Src::NONE, cell: 0, ch: Src::NONE, kind: SrcKind::Unknown }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Path {
    pub coords: Vec<f32>,
    pub types: Vec<u8>,
    /// 来源信息（比较两条路径是否相同时不看它）。
    pub src: Src,
    /// 连笔连出来的点的下标，预览时标红用。
    pub joins: Vec<u32>,
}

impl PartialEq for Path {
    fn eq(&self, o: &Path) -> bool {
        self.coords == o.coords && self.types == o.types
    }
}

impl Path {
    pub fn new() -> Path {
        Path::default()
    }

    /// 上一个点也是移动时，直接改写那个点，不新增。
    pub fn move_to(&mut self, x: f32, y: f32) {
        if self.types.last() == Some(&MOVE) {
            let n = self.coords.len();
            self.coords[n - 2] = x;
            self.coords[n - 1] = y;
        } else {
            self.types.push(MOVE);
            self.coords.push(x);
            self.coords.push(y);
        }
    }

    /// 追加落笔画线顶点。
    pub fn line_to(&mut self, x: f32, y: f32) {
        self.types.push(LINE);
        self.coords.push(x);
        self.coords.push(y);
    }

    pub fn len(&self) -> usize {
        self.types.len()
    }

    pub fn is_empty(&self) -> bool {
        self.types.is_empty()
    }

    pub fn point(&self, i: usize) -> (f32, f32) {
        let base = 2 * i;
        if base + 1 < self.coords.len() {
            (self.coords[base], self.coords[base + 1])
        } else {
            (0.0, 0.0)
        }
    }

    pub fn first(&self) -> (f32, f32) {
        self.point(0)
    }

    pub fn last(&self) -> (f32, f32) {
        let n = self.coords.len() / 2;
        if n == 0 {
            (0.0, 0.0)
        } else {
            self.point(n - 1)
        }
    }

    /// 点的顺序倒过来，类型不动。
    pub fn reverse(&mut self) {
        let n = self.coords.len() / 2;
        for i in 0..n / 2 {
            let j = n - 1 - i;
            self.coords.swap(2 * i, 2 * j);
            self.coords.swap(2 * i + 1, 2 * j + 1);
        }
    }

    /// 把另一条接在后面，接上的第一个点改成落笔。
    pub fn append(&mut self, other: &Path) {
        let at = self.types.len();
        self.coords.extend_from_slice(&other.coords);
        self.types.extend_from_slice(&other.types);
        if at < self.types.len() {
            self.types[at] = LINE;
        }
    }

    /// 用同样的来源开一条空路径（逐点重建时用）。
    pub fn like(&self) -> Path {
        Path { src: self.src, coords: Vec::with_capacity(self.coords.len()), types: Vec::with_capacity(self.types.len()), ..Path::default() }
    }

    /// 遍历点：(类型, x, y)。
    pub fn iter(&self) -> impl Iterator<Item = (u8, f32, f32)> + '_ {
        self.types.iter().zip(self.coords.as_chunks::<2>().0).map(|(&t, &[x, y])| (t, x, y))
    }
}

/// 读对照集 `paths.txt`。
pub fn parse_paths_txt(text: &str) -> Result<Vec<Path>, String> {
    let mut out: Vec<Path> = Vec::new();
    for (no, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut it = line.split_whitespace();
        let tag = it.next().unwrap_or("");
        let bad = || format!("第 {} 行格式不对：{line}", no + 1);
        match tag {
            "P" => out.push(Path::new()),
            "M" | "L" => {
                let x: f32 = it.next().and_then(|s| s.parse().ok()).ok_or_else(bad)?;
                let y: f32 = it.next().and_then(|s| s.parse().ok()).ok_or_else(bad)?;
                let p = out.last_mut().ok_or_else(bad)?;
                p.types.push(if tag == "M" { MOVE } else { LINE });
                p.coords.push(x);
                p.coords.push(y);
            }
            _ => return Err(bad()),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reverse_and_append_like_java() {
        let mut a = Path::new();
        a.move_to(0.0, 0.0);
        a.line_to(1.0, 0.0);
        a.line_to(2.0, 0.0);
        a.reverse();
        assert_eq!(a.coords, vec![2.0, 0.0, 1.0, 0.0, 0.0, 0.0]);
        assert_eq!(a.types, vec![MOVE, LINE, LINE]);
        let mut b = Path::new();
        b.move_to(5.0, 5.0);
        b.move_to(6.0, 6.0); // 连续移动只留最后一个
        b.line_to(7.0, 7.0);
        assert_eq!(b.len(), 2);
        a.append(&b);
        assert_eq!(a.types, vec![MOVE, LINE, LINE, LINE, LINE]);
        assert_eq!(a.last(), (7.0, 7.0));
    }
}
