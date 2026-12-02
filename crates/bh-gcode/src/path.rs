//! 路径：点坐标 x,y 交替，每点一个类型（0 抬笔移动到，1 落笔画到）。

/// 点类型。
pub const MOVE: u8 = 0;
pub const LINE: u8 = 1;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Path {
    pub coords: Vec<f32>,
    pub types: Vec<u8>,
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
