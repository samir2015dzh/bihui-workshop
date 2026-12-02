//! Marlin SD 卡文件（标准「机器 → SD卡文件」对话框 及文件节点 、
//! 排序 ；「保存到SD卡」的上传在 [`crate::Machine::start_sd_upload`]）。
//!
//! 流程照
//! - 「读取SD卡」：清空文件树，发 `M20`；控制器在 `Begin file list` 与 `End file list` 之间把每一行作为
//!   [`crate::Event::FileListEntry`] 发出来，逐行交给 [`SdTree::on_file_list_line`]；
//! - 「初始化SD卡」：`M21`；
//! - 「打印选中文件」：`M23 <文件>`（不立即刷出）+ `M24`；
//! - 「删除文件」：`M30 <路径>`，固件回 `File deleted:<路径>` 时 [`SdTree::on_file_deleted`] 把节点摘掉。
//!
//! 和 标准 不一样的地方：
//! - 标准 找上级目录用的是**递归**按名字找（还会匹配到自己），`A/A/x.gco` 会被挂到 `A/x.gco` 下；
//!   这里只在直接子目录里找。
//! - 标准「打印选中文件」发的是 `M23 <文件名>`，子目录里的文件找不到；这里发完整路径。
//! - 文件行解析失败（没有空格或大小不是整数）时 标准 抛异常，这里跳过这一行。

/// 「读取SD卡」：`M20`。
pub const LIST: &str = "M20";
/// 「初始化SD卡」：`M21`。
pub const INIT: &str = "M21";
/// 开始打印已选文件：`M24`。
pub const START_PRINT: &str = "M24";

/// 选择文件：`M23 <路径>`。
pub fn select_file(path: &str) -> String {
    format!("M23 {path}")
}

/// 删除文件：`M30 <路径>`。
pub fn delete_file(path: &str) -> String {
    format!("M30 {path}")
}

/// 文件树的一项（列表显示用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SdEntry {
    /// 显示的名字（路径最后一段）。
    pub name: String,
    /// 是否是目录。
    pub is_dir: bool,
    /// 文件大小（字节，目录为 0）。
    pub size: u64,
    /// 文件的完整路径（固件 `M20` 报的那一段，`M23`/`M30` 用它）；目录为目录路径（`a/b`）。
    pub path: String,
}

#[derive(Debug, Clone)]
struct Node {
    entry: SdEntry,
    children: Vec<Node>,
}

impl Node {
    fn dir(name: &str, path: String) -> Self {
        Node { entry: SdEntry { name: name.to_string(), is_dir: true, size: 0, path }, children: Vec::new() }
    }

    fn sorted_entries(&self) -> Vec<SdEntry> {
        let mut v: Vec<SdEntry> = self.children.iter().map(|c| c.entry.clone()).collect();
        // 目录排在前面，同类条目按名称排序
        v.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
        v
    }

    fn remove_file(&mut self, path: &str) -> bool {
        if let Some(i) = self.children.iter().position(|c| !c.entry.is_dir && c.entry.path == path) {
            self.children.remove(i);
            return true;
        }
        self.children.iter_mut().any(|c| c.entry.is_dir && c.remove_file(path))
    }

    fn remove_file_named(&mut self, name: &str) -> bool {
        if let Some(i) = self.children.iter().position(|c| !c.entry.is_dir && c.entry.name == name) {
            self.children.remove(i);
            return true;
        }
        self.children.iter_mut().any(|c| c.entry.is_dir && c.remove_file_named(name))
    }

    fn file_count(&self) -> usize {
        self.children.iter().map(|c| if c.entry.is_dir { c.file_count() } else { 1 }).sum()
    }
}

/// SD 卡文件树。
#[derive(Debug, Clone)]
pub struct SdTree {
    root: Node,
}

impl Default for SdTree {
    fn default() -> Self {
        Self::new()
    }
}

impl SdTree {
    pub fn new() -> Self {
        SdTree { root: Node::dir("root", String::new()) }
    }

    /// 「读取SD卡」前清空（里 `new i("root", ...)`）。
    pub fn clear(&mut self) {
        self.root.children.clear();
    }

    /// 文件总数。
    pub fn file_count(&self) -> usize {
        self.root.file_count()
    }

    /// 文件列表里的一行：`<路径> <大小>`，路径用 `/` 分隔目录。返回是否加进了树。
    pub fn on_file_list_line(&mut self, line: &str) -> bool {
        let line = line.trim();
        let Some(sp) = line.rfind(' ') else { return false };
        let (path, size) = (line[..sp].trim_end(), &line[sp + 1..]);
        let Ok(size) = size.parse::<u64>() else { return false };
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let Some((file_name, dirs)) = parts.split_last() else { return false };

        let mut cur = &mut self.root;
        let mut dir_path = String::new();
        for d in dirs {
            if !dir_path.is_empty() {
                dir_path.push('/');
            }
            dir_path.push_str(d);
            let idx = match cur.children.iter().position(|c| c.entry.is_dir && c.entry.name == *d) {
                Some(i) => i,
                None => {
                    cur.children.push(Node::dir(d, dir_path.clone()));
                    cur.children.len() - 1
                }
            };
            cur = &mut cur.children[idx];
        }
        // 同一路径重复报告时更新大小，不重复添加
        if let Some(existing) = cur.children.iter_mut().find(|c| !c.entry.is_dir && c.entry.path == path) {
            existing.entry.size = size;
            return true;
        }
        cur.children.push(Node {
            entry: SdEntry { name: (*file_name).to_string(), is_dir: false, size, path: path.to_string() },
            children: Vec::new(),
        });
        true
    }

    /// 固件回 `File deleted:<路径>`（或只有文件名）：按完整路径找，找不到再按名字找。
    pub fn on_file_deleted(&mut self, line: &str) -> bool {
        let Some(colon) = line.find(':') else { return false };
        let target = line[colon + 1..].trim();
        if target.is_empty() {
            return false;
        }
        self.root.remove_file(target) || self.root.remove_file_named(target)
    }

    /// 列出某个目录（`""` 是根目录，`"a/b"` 是子目录）。目录不存在时返回 `None`。
    pub fn list(&self, dir: &str) -> Option<Vec<SdEntry>> {
        let mut cur = &self.root;
        for d in dir.split('/').filter(|p| !p.is_empty()) {
            cur = cur.children.iter().find(|c| c.entry.is_dir && c.entry.name == d)?;
        }
        Some(cur.sorted_entries())
    }
}

/// 「保存到SD卡」的文件名：标准 提示「不能为中文」。只留 ASCII 字母数字、`_`、`-`（不截断，长短由固件决定），
/// 去掉用户自己写的 `.gco` 后缀（上传时会加）；为空时返回 `None`。
pub fn sanitize_upload_name(name: &str) -> Option<String> {
    let s: String = name
        .trim()
        .trim_end_matches(".gco")
        .trim_end_matches(".GCO")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    (!s.is_empty()).then_some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[SdEntry]) -> Vec<&str> {
        v.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn builds_tree_sorted_dirs_first() {
        let mut t = SdTree::new();
        assert!(t.on_file_list_line("ZETA.GCO 120"));
        assert!(t.on_file_list_line("JOBS/B.GCO 5"));
        assert!(t.on_file_list_line("ALPHA.GCO 7"));
        assert!(t.on_file_list_line("/JOBS/A.GCO 9"));
        assert!(t.on_file_list_line("JOBS/OLD/X.GCO 1"));
        assert!(!t.on_file_list_line("garbage"));
        assert!(!t.on_file_list_line("NOSIZE.GCO abc"));
        assert_eq!(t.file_count(), 5);

        let root = t.list("").unwrap();
        assert_eq!(names(&root), ["JOBS", "ALPHA.GCO", "ZETA.GCO"]);
        assert!(root[0].is_dir);
        assert_eq!(root[1].size, 7);

        let jobs = t.list("JOBS").unwrap();
        assert_eq!(names(&jobs), ["OLD", "A.GCO", "B.GCO"]);
        assert_eq!(jobs[1].path, "/JOBS/A.GCO");
        assert_eq!(t.list("JOBS/OLD").unwrap()[0].path, "JOBS/OLD/X.GCO");
        assert!(t.list("NOPE").is_none());
    }

    #[test]
    fn same_named_nested_dirs_are_kept_apart() {
        // 标准 递归找目录会把 A/A/x.gco 挂到 A/x.gco
        let mut t = SdTree::new();
        t.on_file_list_line("A/A/X.GCO 1");
        assert_eq!(names(&t.list("A").unwrap()), ["A"]);
        assert_eq!(names(&t.list("A/A").unwrap()), ["X.GCO"]);
    }

    #[test]
    fn delete_by_path_then_by_name() {
        let mut t = SdTree::new();
        t.on_file_list_line("JOBS/A.GCO 9");
        t.on_file_list_line("B.GCO 3");
        t.on_file_list_line("B.GCO 4");
        assert_eq!(t.file_count(), 2, "重复报告只更新大小");
        assert_eq!(t.list("").unwrap()[1].size, 4);
        assert!(t.on_file_deleted("File deleted:JOBS/A.GCO"));
        assert!(t.list("JOBS").unwrap().is_empty());
        assert!(t.on_file_deleted("File deleted: B.GCO"));
        assert!(!t.on_file_deleted("File deleted:B.GCO"));
        assert!(!t.on_file_deleted("File deleted"));
        t.on_file_list_line("C.GCO 1");
        t.clear();
        assert_eq!(t.file_count(), 0);
    }

    #[test]
    fn commands_and_names() {
        assert_eq!(select_file("JOBS/A.GCO"), "M23 JOBS/A.GCO");
        assert_eq!(delete_file("A.GCO"), "M30 A.GCO");
        assert_eq!(sanitize_upload_name(" page_1 "), Some("page_1".into()));
        assert_eq!(sanitize_upload_name("作业ab.gco"), Some("ab".into()));
        assert_eq!(sanitize_upload_name("abcdefghijk"), Some("abcdefghijk".into()));
        assert_eq!(sanitize_upload_name("中文"), None);
    }
}
