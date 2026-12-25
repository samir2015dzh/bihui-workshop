//! 画布上直接改表格：分割、合并、等距、增删行列、改字，不用打开表格窗口。每一步都能撤销。

use crate::*;
use serde::Deserialize;

/// 一块格子：首行、末行、首列、末列（都含）。
pub type Rect = [usize; 4];
const MIN: f32 = 8.0;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum SheetOp {
    /// 加一条横线，分成上下两格。
    SplitRow,
    /// 加一条竖线，分成左右两格。
    SplitCol,
    Merge,
    Unmerge,
    EvenRows,
    EvenCols,
    AddRow { after: bool },
    AddCol { after: bool },
    DelRows,
    DelCols,
    Text { text: String },
    Clear,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Grid {
    /// `data[行][列]`
    data: Vec<Vec<Value>>,
    /// 每格排版参数，也按 `[行][列]`；`Null` 用整表的。
    info: Vec<Vec<Value>>,
    cw: Vec<f32>,
    rh: Vec<f32>,
    merges: Vec<Rect>,
}

fn size_of(v: &[f32], a: usize, b: usize) -> f32 {
    v[a..=b].iter().sum()
}

fn inside(m: &Rect, s: &Rect) -> bool {
    m[0] >= s[0] && m[1] <= s[1] && m[2] >= s[2] && m[3] <= s[3]
}

impl Grid {
    fn rows(&self) -> usize {
        self.rh.len()
    }
    fn cols(&self) -> usize {
        self.cw.len()
    }

    /// 行列对调，竖着的操作借横着的做。
    fn flip(&mut self) {
        let (r, c) = (self.rows(), self.cols());
        let t = |v: &[Vec<Value>]| (0..c).map(|x| (0..r).map(|y| v[y][x].clone()).collect()).collect();
        self.data = t(&self.data);
        self.info = t(&self.info);
        std::mem::swap(&mut self.cw, &mut self.rh);
        self.merges.iter_mut().for_each(|m| *m = [m[2], m[3], m[0], m[1]]);
    }

    /// 这一格所在的整块（没合并过就是它自己）。
    fn block(&self, r: usize, c: usize) -> Rect {
        self.merges.iter().copied().find(|m| inside(&[r, r, c, c], m)).unwrap_or([r, r, c, c])
    }

    /// 扩到不切开任何合并格。
    fn grow(&self, mut s: Rect) -> Rect {
        loop {
            let old = s;
            for m in &self.merges {
                if m[0] <= s[1] && m[1] >= s[0] && m[2] <= s[3] && m[3] >= s[2] {
                    s = [s[0].min(m[0]), s[1].max(m[1]), s[2].min(m[2]), s[3].max(m[3])];
                }
            }
            if s == old {
                return s;
            }
        }
    }

    /// 选区里的每一块。
    fn blocks(&self, s: Rect) -> Vec<Rect> {
        let mut v = Vec::new();
        for r in s[0]..=s[1] {
            for c in s[2]..=s[3] {
                let b = self.block(r, c);
                if !v.contains(&b) {
                    v.push(b);
                }
            }
        }
        v
    }

    fn tidy(&mut self) {
        self.merges.retain(|m| m[1] > m[0] || m[3] > m[2]);
    }

    /// 在第 `at` 列前插一列；跨过这里的合并格跟着变宽。
    fn insert_col(&mut self, at: usize, like: usize, w: f32) {
        for m in &mut self.merges {
            if m[2] >= at {
                m[2] += 1;
            }
            if m[3] >= at {
                m[3] += 1;
            }
        }
        for (d, i) in self.data.iter_mut().zip(&mut self.info) {
            d.insert(at, Value::Null);
            let v = i[like].clone();
            i.insert(at, v);
        }
        self.cw.insert(at, w);
    }

    fn remove_cols(&mut self, a: usize, b: usize) {
        let n = b - a + 1;
        for m in self.merges.clone() {
            // 左上角的字在要删的列里、合并格还有剩：字挪到剩下的左上角
            if m[2] >= a && m[2] <= b && m[3] > b {
                let v = self.data[m[0]][m[2]].take();
                self.data[m[0]][b + 1] = v;
                self.info[m[0]][b + 1] = self.info[m[0]][m[2]].clone();
            }
        }
        self.merges.retain(|m| m[2] < a || m[3] > b);
        for m in &mut self.merges {
            let cut = |v: usize, first: bool| match v {
                v if v < a => v,
                v if v > b => v - n,
                _ if first => a,
                _ => a - 1,
            };
            (m[2], m[3]) = (cut(m[2], true), cut(m[3], false));
        }
        for v in self.data.iter_mut().chain(&mut self.info) {
            v.drain(a..=b);
        }
        self.cw.drain(a..=b);
        self.tidy();
    }

    /// 左右分：原来跨几列的从中间的列线分开，单列的加一列，别的行照旧连着。
    fn split_col(&mut self, r: usize, c: usize) -> Result<(), String> {
        let [r0, r1, c0, c1] = self.block(r, c);
        let total = size_of(&self.cw, c0, c1);
        let off = |k: usize| size_of(&self.cw, c0, k - 1) - total / 2.0;
        // 正中附近本来就有线就用它，否则在正中加一条
        let old = (c0 + 1..=c1).min_by(|a, b| off(*a).abs().total_cmp(&off(*b).abs())).filter(|k| off(*k).abs() <= total * 0.08);
        let k = if let Some(k) = old {
            k
        } else {
            // 正中落在哪一列、离这一列左边多远
            let at = (c0..c1).find(|c| off(c + 1) > 0.0).unwrap_or(c1);
            let left = if at > c0 { -off(at) } else { total / 2.0 };
            if total < MIN * 2.0 {
                return Err("这格太窄，分不开了".into());
            }
            for row in 0..self.rows() {
                if self.block(row, at) == [row, row, at, at] {
                    self.merges.push([row, row, at, at]);
                }
            }
            self.insert_col(at + 1, at, self.cw[at] - left);
            self.cw[at] = left;
            for m in &mut self.merges {
                if m[3] == at {
                    m[3] += 1;
                }
            }
            at + 1
        };
        let end = self.block(r0, c0)[3];
        self.merges.retain(|m| *m != [r0, r1, c0, end]);
        self.merges.extend([[r0, r1, c0, k - 1], [r0, r1, k, end]]);
        self.tidy();
        Ok(())
    }

    /// 没有哪一行看得见的列线去掉，免得留下看不见的拖动柄。
    fn compact_cols(&mut self) {
        let mut c = 1;
        while c < self.cols() {
            if (0..self.rows()).all(|r| self.block(r, c)[2] < c) {
                let w = self.cw[c];
                self.cw[c - 1] += w;
                self.remove_cols(c, c);
            } else {
                c += 1;
            }
        }
    }

    /// 按格子最多的那一行把宽度摊平；一格里藏着几列的按比例缩放。
    fn even_cols(&mut self, s: Rect) {
        let line = |r: usize| {
            let mut v: Vec<(usize, usize)> = Vec::new();
            let mut c = s[2];
            while c <= s[3] {
                let b = self.block(r, c);
                v.push((b[2].max(s[2]), b[3].min(s[3])));
                c = b[3] + 1;
            }
            v
        };
        let Some(cells) = (s[0]..=s[1]).map(line).rev().max_by_key(Vec::len) else { return };
        let w = size_of(&self.cw, s[2], s[3]) / cells.len() as f32;
        for (a, b) in cells {
            let k = w / size_of(&self.cw, a, b).max(0.1);
            self.cw[a..=b].iter_mut().for_each(|x| *x = (*x * k).max(MIN));
        }
    }

    /// 竖着的操作：行列对调后当横着的做。
    fn flipped(&mut self, s: Rect, op: &SheetOp) -> Result<Rect, String> {
        self.flip();
        let r = self.apply([s[2], s[3], s[0], s[1]], op);
        self.flip();
        r.map(|r| [r[2], r[3], r[0], r[1]])
    }

    /// 做一步，返回做完该选中的格子。
    fn apply(&mut self, s: Rect, op: &SheetOp) -> Result<Rect, String> {
        let (mr, mc) = (self.rows() - 1, self.cols() - 1);
        let s = self.grow([s[0].min(mr), s[1].min(mr), s[2].min(mc), s[3].min(mc)]);
        let one = self.blocks(s).len() == 1;
        let all = [0, mr, 0, mc];
        match op {
            SheetOp::SplitCol => {
                let mut b = self.blocks(s);
                // 从右往左分，左边的列号不会变
                b.sort_by_key(|b| (std::cmp::Reverse(b[2]), b[0]));
                let was = self.cols();
                for b in b {
                    self.split_col(b[0], b[2])?;
                }
                return Ok([s[0], s[1], s[2], s[3] + self.cols() - was]);
            }
            SheetOp::SplitRow => return self.flipped(s, &SheetOp::SplitCol),
            SheetOp::AddRow { after } => return self.flipped(s, &SheetOp::AddCol { after: *after }),
            SheetOp::DelRows => return self.flipped(s, &SheetOp::DelCols),
            SheetOp::EvenRows => return self.flipped(s, &SheetOp::EvenCols),
            SheetOp::Merge => {
                if one {
                    return Err("先选中要合并的几格：点一格，再按住 Shift 点另一格".into());
                }
                let mut texts = Vec::new();
                for v in self.data[s[0]..=s[1]].iter_mut().flat_map(|r| &mut r[s[2]..=s[3]]) {
                    if let Some(t) = v.take().as_str().filter(|t| !t.is_empty()) {
                        texts.push(t.to_string());
                    }
                }
                if !texts.is_empty() {
                    self.data[s[0]][s[2]] = json!(texts.join("\n"));
                }
                self.merges.retain(|m| !inside(m, &s));
                self.merges.push(s);
                self.compact_cols();
                self.flip();
                self.compact_cols();
                self.flip();
                // 去掉隐藏的线以后重新找这一块
                return Ok(self.block(s[0].min(self.rows() - 1), s[2].min(self.cols() - 1)));
            }
            SheetOp::Unmerge => {
                let n = self.merges.len();
                self.merges.retain(|m| !inside(m, &s));
                if self.merges.len() == n {
                    return Err("这格没有合并过；想分开请用「横向分割」或「纵向分割」".into());
                }
            }
            SheetOp::EvenCols => self.even_cols(if one { all } else { s }),
            SheetOp::AddCol { after } => {
                let (at, like) = if *after { (s[3] + 1, s[3]) } else { (s[2], s[2]) };
                self.insert_col(at, like, self.cw[like]);
                return Ok([s[0], s[1], at, at]);
            }
            SheetOp::DelCols => {
                if s[3] - s[2] + 1 >= self.cols() {
                    return Err("至少要留一行一列；要删整张表请用「删除元素」".into());
                }
                self.remove_cols(s[2], s[3]);
                let c = s[2].min(self.cols() - 1);
                return Ok(self.block(s[0], c));
            }
            SheetOp::Text { text } => {
                self.data[s[0]][s[2]] = if text.is_empty() { Value::Null } else { json!(text) };
            }
            SheetOp::Clear => {
                for b in self.blocks(s) {
                    self.data[b[0]][b[2]] = Value::Null;
                }
            }
        }
        Ok(s)
    }
}

// ==================== 元素 ↔ 格子 ====================

fn floats(el: &Element, k: &str) -> Vec<f32> {
    el.extra.get(k).and_then(Value::as_array).map(|a| a.iter().map(|v| v.as_f64().unwrap_or(0.0) as f32).collect()).unwrap_or_default()
}

/// 每页行数、当前页第一行。
fn paging(el: &Element, total: usize) -> (usize, usize) {
    let n = |k: &str| el.extra.get(k).and_then(Value::as_u64).unwrap_or(0) as usize;
    let per = n("pageLineNum");
    if per > 0 && per < total { (per, n("pageIndex") * per) } else { (0, 0) }
}

fn read(el: &Element) -> Option<Grid> {
    let list = |k: &str| el.extra.get(k).and_then(Value::as_array);
    let rows = list("allData").or_else(|| list("data"))?;
    let mut data: Vec<Vec<Value>> = rows.iter().map(|r| r.as_array().cloned().unwrap_or_default()).collect();
    let mut cw = floats(el, "cellWidth");
    let cols = data.iter().map(Vec::len).max().unwrap_or(0).max(cw.len());
    if data.is_empty() || cols == 0 {
        return None;
    }
    data.iter_mut().for_each(|r| r.resize(cols, Value::Null));
    cw.resize(cols, 90.0);
    let (_, off) = paging(el, data.len());
    let mut rh = floats(el, "allRowHeights");
    rh.resize(data.len(), 36.0);
    // 当前页的行高以画布上的为准
    for (i, h) in floats(el, "cellHeight").iter().enumerate() {
        if let Some(x) = rh.get_mut(off + i) {
            *x = *h;
        }
    }
    cw.iter_mut().chain(&mut rh).for_each(|v| *v = if v.is_finite() { v.max(MIN) } else { 36.0 });
    let (all, page) = (list("allInfos"), list("infos"));
    let at = |v: Option<&Vec<Value>>, c: usize, r: usize| v.and_then(|v| v.get(c)?.as_array()?.get(r).cloned());
    let info = (0..data.len())
        .map(|r| {
            let f = |c| r.checked_sub(off).and_then(|r| at(page, c, r)).or_else(|| at(all, c, r)).unwrap_or_default();
            (0..cols).map(f).collect()
        })
        .collect();
    let (mr, mc) = (data.len() - 1, cols - 1);
    let merges = list("allCellRange")
        .or_else(|| list("cellRange"))
        .into_iter()
        .flatten()
        .map(|m| ["firstRow", "lastRow", "firstCol", "lastCol"].map(|k| m.get(k).and_then(Value::as_u64).unwrap_or(0) as usize))
        .map(|m| [m[0].min(mr), m[1].min(mr), m[2].min(mc), m[3].min(mc)])
        .filter(|m| m[1] >= m[0] && m[3] >= m[2] && (m[1] > m[0] || m[3] > m[2]))
        .collect();
    Some(Grid { data, info, cw, rh, merges })
}

/// 写回元素：整表一份、当前页一份。
fn write(el: &mut Element, g: &Grid) {
    let (per, mut off) = paging(el, g.rows());
    if per > 0 && off >= g.rows() {
        off = (g.rows() - 1) / per * per;
    }
    let end = if per > 0 { (off + per).min(g.rows()) } else { g.rows() };
    let range = |m: Rect| json!({"firstRow": m[0], "lastRow": m[1], "firstCol": m[2], "lastCol": m[3]});
    let cut: Vec<Value> = g
        .merges
        .iter()
        .filter(|m| m[0] < end && m[1] >= off)
        .map(|m| [m[0].max(off) - off, m[1].min(end - 1) - off, m[2], m[3]])
        .filter(|m| m[1] > m[0] || m[3] > m[2])
        .map(range)
        .collect();
    let infos = |a: usize, b: usize| Value::Array((0..g.cols()).map(|c| Value::Array((a..b).map(|r| g.info[r][c].clone()).collect())).collect());
    // 没有单独格式的格子（其他页）用整表的格式
    let base = el.page_info.clone().unwrap_or_default();
    let fill = |v: Value| match v {
        Value::Array(cols) => Value::Array(
            cols.into_iter()
                .map(|c| match c {
                    Value::Array(v) => Value::Array(v.into_iter().map(|x| if x.is_object() { x } else { base.clone() }).collect()),
                    c => c,
                })
                .collect(),
        ),
        v => v,
    };
    let x = &mut el.extra;
    x.insert("col".into(), json!(g.cols()));
    x.insert("row".into(), json!(end - off));
    x.insert("cellWidth".into(), json!(g.cw));
    x.insert("cellHeight".into(), json!(g.rh[off..end]));
    x.insert("data".into(), json!(g.data[off..end]));
    x.insert("cellRange".into(), Value::Array(cut));
    x.insert("allData".into(), json!(g.data));
    x.insert("allRowHeights".into(), json!(g.rh));
    x.insert("allCellRange".into(), Value::Array(g.merges.iter().copied().map(range).collect()));
    x.insert("pageIndex".into(), json!(off.checked_div(per).unwrap_or(0)));
    x.insert("infos".into(), fill(infos(off, end)));
    if per > 0 || x.contains_key("allInfos") {
        x.insert("allInfos".into(), fill(infos(0, g.rows())));
    }
}

fn sheet_at(doc: &bh_api::Doc, id: usize) -> Result<Element, String> {
    let el = doc.template.items.get(id).filter(|e| e.kind() == ElementKind::Sheet).ok_or("选中的不是表格")?;
    if el.extra.get("locked").and_then(Value::as_bool) == Some(true) {
        return Err("该表格已锁定，请先右键解锁".into());
    }
    Ok(el.clone())
}

#[derive(Serialize)]
pub struct SheetOpResp {
    pub snap: ExcelCanvasSnapshot,
    /// 做完以后该选中的格子（当前页里的行列号）。
    pub sel: Rect,
}

/// 对表格 `id` 的选中格（当前页里的行列号）做一步操作。
pub fn excel_sheet_op(state: &SharedState, id: usize, sel: Rect, op: SheetOp) -> Result<SheetOpResp, String> {
    let sel = {
        let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        let mut el = sheet_at(&doc, id)?;
        let mut g = read(&el).ok_or("表格是空的")?;
        let (per, off) = paging(&el, g.rows());
        if per == 0 && el.extra.contains_key("pageLineNum") {
            // 原来一页就放得下、没有分页：加了行也接着放在这一页。不然每页行数还是老的行数，
            // 新加的那行被分到看不见的第 2 页
            el.extra.insert("pageLineNum".into(), json!(0));
        }
        let s = g.apply([sel[0] + off, sel[1] + off, sel[2], sel[3]], &op)?;
        write(&mut el, &g);
        let (_, off) = paging(&el, g.rows());
        let last = el.extra.get("row").and_then(Value::as_u64).unwrap_or(1).max(1) as usize - 1;
        let norm = doc.normalize_element(el)?;
        doc.push_undo();
        doc.put_item(id, norm);
        [s[0].saturating_sub(off).min(last), s[1].saturating_sub(off).min(last), s[2], s[3]]
    };
    Ok(SheetOpResp { snap: render_excel_snapshot_with_focus(state, Some(id))?, sel })
}

/// 拖线的时候照新尺寸重排一遍，只返回笔画（纸面毫米），不改文档。
pub fn excel_preview_sheet_sizes(state: &SharedState, id: usize, widths: Vec<f32>, heights: Vec<f32>) -> Result<Vec<Vec<[f32; 2]>>, String> {
    let (seed, d) = {
        let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
        (inner.glyph_seed(2, false), inner.default_cfg.clone())
    };
    let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
    let mut el = sheet_at(&doc, id)?;
    el.extra.insert("cellWidth".into(), json!(widths));
    el.extra.insert("cellHeight".into(), json!(heights));
    let eng = doc.engine.as_mut().ok_or("排版引擎还没准备好")?;
    let dpi = eng.canvas.dpi;
    let mut rng = Rngs::with_seed(seed);
    let mut ctx = Ctx { fonts: &mut eng.fonts, rng: &mut rng, fs: &eng.fs, dpi };
    let paths = load_sheet(&mut ctx, &el, &d).map_err(|e| e.to_string())?;
    let p = bh_layout::page::Placed { x: el.x as f32, y: el.y as f32, rotation: el.rotation.unwrap_or(0.0) as f32, paths };
    let mm = |v: Vec<[f32; 2]>| v.into_iter().map(|[x, y]| [px2mm(x, dpi), px2mm(y, dpi)]).collect();
    Ok(paths_to_polylines(&p.world_paths()).into_iter().map(mm).collect())
}

/// 底图上的长直线：竖线的 x、横线的 y（纸面毫米），拖表格线时吸附用。没有底图就是空的。
pub fn excel_bg_lines(state: &SharedState) -> Result<(Vec<f32>, Vec<f32>), String> {
    let (bytes, w, h) = {
        let doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        let Ok(b) = commands_ext::decode_current_bg_bytes(&doc) else { return Ok(Default::default()) };
        let (w, h, land) = doc.engine.as_ref().map_or((21.0, 29.7, false), |e| (e.canvas.width_cm, e.canvas.height_cm, e.canvas.landscape));
        let (w, h) = if land { (h, w) } else { (w, h) };
        (b, w * 10.0, h * 10.0)
    };
    let (xs, ys) = bh_image::table_detect::detect_lines_from_bytes(&bytes)?;
    Ok((xs.iter().map(|v| v * w).collect(), ys.iter().map(|v| v * h).collect()))
}

/// 把一张图（SVG 或图片）放进格子里：按格子大小缩放、居中。图片先描成单线。
pub fn excel_place_in_cell(state: &SharedState, id: usize, sel: Rect, path: String) -> Result<ExcelCanvasSnapshot, String> {
    const PAD: f32 = 1.5;
    let bytes = std::fs::read(&path).map_err(|e| format!("读取图片失败：{e}"))?;
    let svg = path.to_lowercase().ends_with(".svg");
    let paths = if svg {
        let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
        let opts = SvgOpts { reverse_y: false, ..SvgOpts::default() };
        bh_svg::svg_tab_paths(&encoding_rs_gbk_fallback(&bytes), &opts, &inner.ttf_fonts).map_err(|e| e.to_string())?
    } else {
        let img = bh_image::decode_raster_bytes(&bytes, 1200).map_err(|e| e.to_string())?;
        bh_image::thinning::thinning_paths(&img, &Default::default())
    };
    let lines = paths.into_iter().flat_map(|p| paths_to_polylines(&[GcodePath { coords: p.xy, types: p.kinds, ..Default::default() }]));
    let lines: Vec<Vec<[f32; 2]>> = lines.collect();
    let b = lines.iter().flatten().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, p| [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])]);
    if b[0] > b[2] {
        return Err("这张图里没有找到线条".into());
    }
    let (at, w, h, rot) = {
        let doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        let el = sheet_at(&doc, id)?;
        let dpi = doc.dpi();
        let (cw, rh) = (floats(&el, "cellWidth"), floats(&el, "cellHeight"));
        if cw.is_empty() || rh.is_empty() {
            return Err("表格是空的".into());
        }
        let s = [sel[0].min(rh.len() - 1), sel[1].min(rh.len() - 1), sel[2].min(cw.len() - 1), sel[3].min(cw.len() - 1)];
        let mm = |v: f32| px2mm(v, dpi);
        let (x, y) = (mm(cw[..s[2]].iter().sum()), mm(rh[..s[0]].iter().sum()));
        let rot = el.rotation.unwrap_or(0.0) as f32;
        ([mm(el.x as f32), mm(el.y as f32), x, y], mm(size_of(&cw, s[2], s[3])), mm(size_of(&rh, s[0], s[1])), rot)
    };
    let (gw, gh) = ((b[2] - b[0]).max(0.01), (b[3] - b[1]).max(0.01));
    let k = ((w - PAD * 2.0).max(1.0) / gw).min((h - PAD * 2.0).max(1.0) / gh);
    let (lx, ly) = (at[2] + (w - gw * k) / 2.0, at[3] + (h - gh * k) / 2.0);
    let (sin, cos) = rot.sin_cos();
    let (x, y) = (at[0] + lx * cos - ly * sin, at[1] + lx * sin + ly * cos);
    let polys = lines.into_iter().map(|l| l.into_iter().map(|p| [((p[0] - b[0]) * k) as f64, ((p[1] - b[1]) * k) as f64]).collect()).collect();
    let name = Path::new(&path).file_stem().map_or("图".into(), |s| s.to_string_lossy().to_string());
    excel_upsert_vector(state, None, name, "svg".into(), false, 0.4, Vec::new(), polys, x, y, rot.to_degrees())
}

// ==================== 现成表格 ====================

/// 一张现成表格：名称、列宽（毫米）、每行的行高和格子。格子写 `文字` 或 `文字|占几列`。
pub struct Preset {
    pub name: &'static str,
    pub note: &'static str,
    cols: &'static [f32],
    rows: &'static [(f32, &'static [&'static str])],
}

pub const PRESETS: [Preset; 5] = [
    Preset {
        name: "课时教案",
        note: "课题、目标、重难点、教学过程、板书、反思",
        cols: &[24.0, 36.0, 24.0, 36.0, 24.0, 30.0],
        rows: &[
            (11.0, &["课题", "|3", "课时", ""]),
            (11.0, &["授课班级", "", "授课日期", "", "课型", ""]),
            (24.0, &["教学目标", "|5"]),
            (14.0, &["教学重点", "|5"]),
            (14.0, &["教学难点", "|5"]),
            (11.0, &["教学准备", "|5"]),
            (11.0, &["环节", "教师活动|2", "学生活动|2", "设计意图"]),
            (22.0, &["导入", "|2", "|2", ""]),
            (42.0, &["新授", "|2", "|2", ""]),
            (24.0, &["练习", "|2", "|2", ""]),
            (18.0, &["小结", "|2", "|2", ""]),
            (24.0, &["板书设计", "|5"]),
            (20.0, &["教学反思", "|5"]),
        ],
    },
    Preset {
        name: "听课记录",
        note: "基本信息、过程与点评两栏、总评",
        cols: &[24.0, 40.0, 24.0, 40.0, 46.0],
        rows: &[
            (11.0, &["授课教师", "", "学科", "", "班级："]),
            (11.0, &["课题", "|3", "日期："]),
            (11.0, &["教学过程|4", "点评"]),
            (150.0, &["|4", ""]),
            (36.0, &["总评", "|4"]),
        ],
    },
    Preset {
        name: "周计划",
        note: "周一到周日，上午下午晚上",
        cols: &[22.0, 21.0, 21.0, 21.0, 21.0, 21.0, 21.0, 21.0],
        rows: &[
            (12.0, &["", "周一", "周二", "周三", "周四", "周五", "周六", "周日"]),
            (44.0, &["上午", "", "", "", "", "", "", ""]),
            (44.0, &["下午", "", "", "", "", "", "", ""]),
            (32.0, &["晚上", "", "", "", "", "", "", ""]),
            (28.0, &["本周小结", "|7"]),
        ],
    },
    Preset {
        name: "实验报告",
        note: "目的、器材、步骤、数据、结论",
        cols: &[26.0, 32.0, 26.0, 32.0, 26.0, 32.0],
        rows: &[
            (11.0, &["实验名称", "|3", "日期", ""]),
            (11.0, &["姓名", "", "班级", "", "学号", ""]),
            (20.0, &["实验目的", "|5"]),
            (20.0, &["实验器材", "|5"]),
            (56.0, &["实验步骤", "|5"]),
            (40.0, &["数据记录", "|5"]),
            (30.0, &["分析结论", "|5"]),
        ],
    },
    Preset {
        name: "成绩表",
        note: "姓名加四科、总分，八行",
        cols: &[18.0, 30.0, 25.0, 25.0, 25.0, 25.0, 26.0],
        rows: &[
            (11.0, &["序号", "姓名", "语文", "数学", "英语", "科学", "总分"]),
            (10.0, &["1", "", "", "", "", "", ""]),
            (10.0, &["2", "", "", "", "", "", ""]),
            (10.0, &["3", "", "", "", "", "", ""]),
            (10.0, &["4", "", "", "", "", "", ""]),
            (10.0, &["5", "", "", "", "", "", ""]),
            (10.0, &["6", "", "", "", "", "", ""]),
            (10.0, &["7", "", "", "", "", "", ""]),
            (10.0, &["8", "", "", "", "", "", ""]),
        ],
    },
];

/// 一张表的内容：文字、列宽行高（96dpi 像素）、合并格。
#[derive(Debug, Clone, Default)]
pub struct Plain {
    pub data: Vec<Vec<Option<String>>>,
    pub cw: Vec<f32>,
    pub rh: Vec<f32>,
    pub merges: Vec<Value>,
}

impl Preset {
    pub fn build(&self) -> Plain {
        let px = |mm: f32| mm * 96.0 / 25.4;
        let mut p = Plain { cw: self.cols.iter().map(|v| px(*v)).collect(), ..Default::default() };
        for (r, (h, cells)) in self.rows.iter().enumerate() {
            let mut row = vec![None; self.cols.len()];
            let mut c = 0;
            for t in *cells {
                let (text, n) = t.split_once('|').unwrap_or((t, "1"));
                let n: usize = n.parse().unwrap_or(1);
                if !text.is_empty() {
                    row[c] = Some(text.to_string());
                }
                if n > 1 {
                    p.merges.push(json!({"firstRow": r, "lastRow": r, "firstCol": c, "lastCol": c + n - 1}));
                }
                c += n;
            }
            p.data.push(row);
            p.rh.push(px(*h));
        }
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::kit;
    use bh_config::model::MachineType;

    fn grid(r: usize, c: usize) -> Grid {
        Grid {
            data: (0..r).map(|y| (0..c).map(|x| json!(format!("{y}{x}"))).collect()).collect(),
            info: vec![vec![json!({}); c]; r],
            cw: vec![40.0; c],
            rh: vec![30.0; r],
            merges: vec![],
        }
    }

    /// 尺寸对得上，合并格都在表内、互不重叠。
    fn check(g: &Grid) {
        assert!(g.data.len() == g.rows() && g.info.len() == g.rows());
        assert!(g.data.iter().chain(&g.info).all(|r| r.len() == g.cols()));
        for (i, a) in g.merges.iter().enumerate() {
            assert!(a[1] < g.rows() && a[3] < g.cols() && a[0] <= a[1] && a[2] <= a[3], "{a:?}");
            for b in &g.merges[i + 1..] {
                assert!(a[1] < b[0] || b[1] < a[0] || a[3] < b[2] || b[3] < a[2], "{a:?} 和 {b:?} 重叠");
            }
        }
    }

    #[test]
    fn split_of_uneven_merge_goes_through_the_middle() {
        let mut g = grid(2, 3);
        g.cw = vec![20.0, 100.0, 40.0];
        g.apply([1, 1, 0, 2], &SheetOp::Merge).unwrap();
        g.apply([1, 1, 0, 0], &SheetOp::SplitCol).unwrap();
        check(&g);
        assert_eq!(g.cw, [20.0, 60.0, 40.0, 40.0]);
        assert_eq!((g.block(1, 0), g.block(1, 2), g.block(0, 1)), ([1, 1, 0, 1], [1, 1, 2, 3], [0, 0, 1, 2]));
    }

    #[test]
    fn split_keeps_other_rows_whole_and_text_in_place() {
        let mut g = grid(3, 3);
        g.apply([1, 1, 1, 1], &SheetOp::SplitCol).unwrap();
        check(&g);
        assert_eq!(g.cw, [40.0, 20.0, 20.0, 40.0]);
        assert_eq!((g.block(0, 1), g.block(1, 1), g.block(1, 2), g.block(2, 2)), ([0, 0, 1, 2], [1, 1, 1, 1], [1, 1, 2, 2], [2, 2, 1, 2]));
        assert_eq!(g.data[1], [json!("10"), json!("11"), Value::Null, json!("12")]);
        // 合并回去，多出来的那条线也没了
        g.apply([1, 1, 1, 2], &SheetOp::Merge).unwrap();
        check(&g);
        assert_eq!(g, grid(3, 3));
        // 横着分同理
        g.apply([0, 0, 0, 0], &SheetOp::SplitRow).unwrap();
        check(&g);
        assert_eq!((g.rows(), g.block(0, 1), g.block(1, 0)), (4, [0, 1, 1, 1], [1, 1, 0, 0]));
    }

    #[test]
    fn split_several_cells_at_once() {
        let mut g = grid(3, 3);
        g.apply([0, 1, 0, 1], &SheetOp::SplitCol).unwrap();
        check(&g);
        assert_eq!(g.cols(), 5);
        assert_eq!((g.block(1, 3), g.block(2, 3), g.block(2, 0)), ([1, 1, 3, 3], [2, 2, 2, 3], [2, 2, 0, 1]));
        let mut narrow = grid(1, 1);
        narrow.cw[0] = 12.0;
        assert!(narrow.apply([0, 0, 0, 0], &SheetOp::SplitCol).is_err());
    }

    #[test]
    fn merge_unmerge_even_and_delete() {
        let mut g = grid(3, 4);
        let s = g.apply([0, 1, 1, 2], &SheetOp::Merge).unwrap();
        check(&g);
        assert_eq!((s, g.data[0][1].clone()), ([0, 1, 1, 2], json!("01\n02\n11\n12")));
        assert!(g.apply([2, 2, 0, 0], &SheetOp::Merge).is_err(), "只有一格");
        // 选区碰到合并格会自动扩大
        let mut h = g.clone();
        assert_eq!(h.apply([1, 2, 0, 1], &SheetOp::Clear).unwrap(), [0, 2, 0, 2]);
        // 删掉合并格的第一列，字留在剩下的那格
        let mut h = g.clone();
        h.apply([2, 2, 1, 1], &SheetOp::DelCols).unwrap();
        check(&h);
        assert_eq!((h.cols(), h.data[0][1].clone(), h.block(1, 1)), (3, json!("01\n02\n11\n12"), [0, 1, 1, 1]));
        g.apply([0, 0, 1, 1], &SheetOp::Unmerge).unwrap();
        assert!(g.merges.is_empty() && g.apply([0, 0, 1, 1], &SheetOp::Unmerge).is_err());
        g.cw = vec![10.0, 50.0, 60.0, 80.0];
        g.apply([0, 0, 0, 0], &SheetOp::EvenCols).unwrap();
        assert_eq!(g.cw, [50.0; 4], "只选一格就是整张表");
        g.rh = vec![20.0, 40.0, 99.0];
        g.apply([0, 1, 0, 0], &SheetOp::EvenRows).unwrap();
        assert_eq!(g.rh, [30.0, 30.0, 99.0], "选了几行就只动这几行");
        assert!(g.apply([0, 2, 0, 3], &SheetOp::DelRows).is_err());
    }

    #[test]
    fn add_rows_inside_a_merge_keeps_it_whole() {
        let mut g = grid(3, 2);
        g.apply([0, 1, 0, 0], &SheetOp::Merge).unwrap();
        let s = g.apply([0, 0, 1, 1], &SheetOp::AddRow { after: true }).unwrap();
        check(&g);
        assert_eq!((s, g.rows(), g.block(1, 0)), ([1, 1, 1, 1], 4, [0, 2, 0, 0]));
        assert!(g.data[1].iter().all(Value::is_null));
    }

    #[test]
    fn presets_fit_a4() {
        for p in &PRESETS {
            let t = p.build();
            assert!(p.cols.iter().sum::<f32>() <= 180.0, "{} 太宽", p.name);
            let h = p.rows.iter().map(|r| r.0).sum::<f32>();
            assert!(h <= 270.0, "{} 太高：{h}", p.name);
            for (_, cells) in p.rows {
                let n: usize = cells.iter().map(|t| t.split_once('|').map_or(1, |x| x.1.parse().unwrap())).sum();
                assert_eq!(n, p.cols.len(), "{}：{cells:?}", p.name);
            }
            assert_eq!(t.data.len(), p.rows.len());
        }
    }

    fn put(k: &crate::testkit::Kit, per: usize) -> ExcelCanvasSnapshot {
        let req = serde_json::from_value(json!({
            "name": "表", "xMm": 20.0, "yMm": 20.0, "rotationDeg": 0.0, "colWidthsPx": [120.0, 120.0],
            "rowHeightsPx": [60.0, 60.0, 60.0, 60.0], "allData": [["一", "二"], ["三", null], ["四", null], [null, "五"]],
            "merges": [], "outputBorder": true, "pageLineNum": per, "pageIndex": if per > 0 { 1 } else { 0 },
            "fontSizeMm": 6.0, "spaceMm": 1.0, "contentAlign": "Center", "fonts": ["t.gfont"]
        }))
        .unwrap();
        excel_upsert_sheet(&k.state, req).unwrap()
    }

    #[test]
    fn op_on_canvas_is_one_undo_step_and_repaints() {
        let k = kit("table", MachineType::Grbl);
        let first = put(&k, 0);
        let r = excel_sheet_op(&k.state, 0, [0, 0, 0, 0], SheetOp::SplitCol).unwrap();
        assert_eq!(r.snap.elements[0].raw.extra["cellWidth"], json!([60.0, 60.0, 120.0]));
        assert!(r.snap.elements[0].w_mm == first.elements[0].w_mm);
        let r = excel_sheet_op(&k.state, 0, [0, 0, 1, 1], SheetOp::Text { text: "六".into() }).unwrap();
        assert_eq!(r.snap.elements[0].raw.extra["data"][0], json!(["一", "六", "二"]));
        excel_undo(&k.state).unwrap();
        let back = excel_undo(&k.state).unwrap();
        assert_eq!(back.elements[0].raw.extra["cellWidth"], json!([120.0, 120.0]));
        assert!(back.elements[0].polylines_mm == first.elements[0].polylines_mm);
        // 拖线预览会重排，但不改文档
        let live = excel_preview_sheet_sizes(&k.state, 0, vec![80.0, 160.0], vec![60.0; 4]).unwrap();
        assert!(live != first.elements[0].polylines_mm);
        assert!(render_excel_snapshot_with_focus(&k.state, None).unwrap().elements[0].polylines_mm == first.elements[0].polylines_mm);
    }

    #[test]
    fn picture_fits_inside_its_cell() {
        let k = kit("table_pic", MachineType::Grbl);
        put(&k, 0);
        let svg = k.dir.join("a.svg");
        std::fs::write(&svg, r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 50"><path d="M0 0H200V50H0Z" fill="none" stroke="#000"/></svg>"##).unwrap();
        let mut img = image::RgbImage::from_pixel(300, 100, image::Rgb([255; 3]));
        (40..260).for_each(|x| (48..51).for_each(|y| img.put_pixel(x, y, image::Rgb([0; 3]))));
        let png = k.dir.join("b.png");
        img.save(&png).unwrap();
        for p in [svg, png] {
            let s = excel_place_in_cell(&k.state, 0, [1, 1, 1, 1], p.to_string_lossy().into()).unwrap();
            let v = s.elements.last().unwrap();
            // 第二行第二列：左 20+31.75，上 20+15.875
            let q = v.polylines_mm.iter().flatten().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, p| [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])]);
            assert!(q[0] >= 53.0 && q[2] <= 82.3 && q[1] >= 37.0 && q[3] <= 50.5, "{q:?}");
            assert!(q[2] - q[0] > 28.0, "按宽撑满：{q:?}");
        }
    }

    #[test]
    fn adding_a_row_to_an_unpaged_table_keeps_it_on_the_page() {
        let k = kit("table_grow", MachineType::Grbl);
        put(&k, 4);
        let r = excel_sheet_op(&k.state, 0, [1, 1, 0, 0], SheetOp::AddRow { after: true }).unwrap();
        let x = &r.snap.elements[0].raw.extra;
        assert_eq!((x["row"].as_u64(), x["data"].as_array().unwrap().len()), (Some(5), 5));
        assert_eq!(x["data"][4], json!([null, "五"]));
    }

    #[test]
    fn paged_table_edits_the_page_on_screen() {
        let k = kit("table_paged", MachineType::Grbl);
        put(&k, 2);
        let r = excel_sheet_op(&k.state, 0, [0, 0, 1, 1], SheetOp::Text { text: "九".into() }).unwrap();
        let x = &r.snap.elements[0].raw.extra;
        assert_eq!((&x["allData"][2][1], &x["data"][0][1], &x["allData"][0][1]), (&json!("九"), &json!("九"), &json!("二")));
        let r = excel_sheet_op(&k.state, 0, [0, 1, 0, 0], SheetOp::Merge).unwrap();
        let x = &r.snap.elements[0].raw.extra;
        assert_eq!(x["data"][0][0], json!("四"));
    }
}

// ==================== 扫描建表 ====================

/// 拍好（拉正）的表格照片设成页面底图，再从底图认出表格。底图铺满整页，所以拉正过的纸正好对上。
/// 认不出表格时放回原来的底图；`keep` 为真（接着扫下一页，沿用上一页的表格）时照片留着当底图。
pub fn scan_table(state: &SharedState, rgba: &[u8], w: u32, h: u32, keep: bool, stop: &dyn Fn() -> bool) -> Result<RecognizedSheetResp, String> {
    let img = image::RgbaImage::from_raw(w, h, rgba.to_vec()).ok_or("图片数据不完整")?;
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    let old = {
        let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        let old = doc.template.bg_image.replace(base64::engine::general_purpose::STANDARD.encode(&png));
        doc.bump_revision();
        old
    };
    let mut r = excel_recognize_sheet_from_bg(state);
    let off = stop();
    if off {
        r = Err(crate::ocr::HALTED.into());
    }
    if r.is_err() && (!keep || off) {
        let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        doc.template.bg_image = old;
        doc.bump_revision();
    } else {
        // 照片留下当底图了：记一步带着原来底图的，能撤回去
        let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        let now = std::mem::replace(&mut doc.template.bg_image, old);
        doc.push_undo_with_bg();
        doc.template.bg_image = now;
    }
    r
}

/// 一行字按各格里墨迹的宽窄分成几段，每格至少一段：能在空格处断就在空格处断，空格不够才拆字。
fn share_out(text: &str, widths: &[f32]) -> Vec<String> {
    // 空格、竖线隔开的一截；`$…$` 里的空格不算
    let mut toks: Vec<String> = vec![String::new()];
    let mut math = false;
    for c in text.chars() {
        math ^= c == '$';
        if !math && (c.is_whitespace() || c == '|' || c == '｜') {
            toks.push(String::new());
        } else if let Some(t) = toks.last_mut() {
            t.push(c);
        }
    }
    toks.retain(|t| !t.is_empty());
    let k = widths.len();
    let sep = if toks.len() >= k { " " } else { "" };
    if toks.len() < k {
        toks = toks.concat().chars().map(String::from).collect();
    }
    let n = toks.len();
    if n <= k {
        toks.resize(k, String::new());
        return toks;
    }
    let ws: Vec<f32> = toks.iter().map(|t| t.chars().map(bh_ocr::lines::weight).sum()).collect();
    let unit = widths.iter().sum::<f32>() / ws.iter().sum::<f32>().max(0.1);
    // best[j][i]：前 i 截放进前 j 格，宽度差的平方和最小是多少、第 j 格从第几截开始
    let mut best = vec![vec![(f32::MAX, 0usize); n + 1]; k + 1];
    best[0][0].0 = 0.0;
    for j in 1..=k {
        for i in j..=n {
            let mut w = 0.0;
            for from in (j - 1..i).rev() {
                w += ws[from] * unit;
                let c = best[j - 1][from].0 + (w - widths[j - 1]).powi(2);
                if c < best[j][i].0 {
                    best[j][i] = (c, from);
                }
            }
        }
    }
    let mut out = vec![String::new(); k];
    let mut to = n;
    for j in (0..k).rev() {
        let from = best[j + 1][to].1;
        out[j] = toks[from..to].join(sep);
        to = from;
    }
    out
}

/// 识别出的字按位置放进表格格子：`data[行][列]`。一般是字的中心落在哪格就归哪格，同一格的按先后接起来；
/// 云端有时一整行只给一条，横跨好几格：看图上哪几格里有墨（`rgba` 是认字用的那张图），把字分到各格。
/// 没对上位置的行不放，框是随便排的，放进去就填错格。
pub fn cell_texts(state: &SharedState, r: &RecognizedSheetResp, doc: &crate::ocr::OcrDoc, rgba: &[u8]) -> Vec<Vec<Option<String>>> {
    let (dpi, pw, ph) = {
        let Ok(d) = state.doc.lock() else { return Vec::new() };
        let p = crate::rewrite::page_mm(&d);
        (d.dpi(), p[0], p[1])
    };
    let (sx, sy) = (pw / doc.width.max(1) as f32, ph / doc.height.max(1) as f32);
    let edges = |o: f32, sizes: &[f32]| {
        let mut v = vec![o];
        for s in sizes {
            v.push(v[v.len() - 1] + px2mm(*s, dpi));
        }
        v
    };
    let xs = edges(r.x_mm, &r.col_widths_px);
    let ys = edges(r.y_mm, &r.row_heights_px);
    let mut out = vec![vec![None::<String>; r.cols]; r.rows];
    let gray = bh_ocr::lines::gray_of(rgba);
    let whole = gray.len() == doc.width as usize * doc.height as usize;
    // 合并格只写左上角那一格的字
    let corner = |rw: usize, c: usize| {
        let m = r.merges.iter().find(|m| (m.first_row..=m.last_row).contains(&rw) && (m.first_col..=m.last_col).contains(&c));
        m.map_or((rw, c, rw, c), |m| (m.first_row, m.first_col, m.last_row.min(r.rows - 1), m.last_col.min(r.cols - 1)))
    };
    // 这一行字在每一格里的墨有多宽（像素），没有墨的格子不算
    let inked = |b: [f32; 4], rw: usize| {
        let mut v: Vec<((usize, usize), f32)> = Vec::new();
        let mut seen = None;
        let lim = |v: f32, hi: u32| v.clamp(0.0, hi as f32) as usize;
        let px = |x: usize, y: usize| gray[y * doc.width as usize + x];
        // 多黑算墨：看整行最亮最暗的
        let (mut lo, mut hi) = (255u8, 0u8);
        for y in lim(b[1], doc.height)..lim(b[3], doc.height) {
            for x in lim(b[0], doc.width)..lim(b[2], doc.width) {
                (lo, hi) = (lo.min(px(x, y)), hi.max(px(x, y)));
            }
        }
        if hi.saturating_sub(lo) <= 40 {
            return v;
        }
        for c in 0..r.cols {
            let (r0, c0, r1, c1) = corner(rw, c);
            if seen.replace((r0, c0)) == Some((r0, c0)) {
                continue;
            }
            // 往里缩一点，别把格线当成字
            let pad = ((ys[rw + 1] - ys[rw]) / sy * 0.1).max(3.0);
            let (x0, x1) = (lim((xs[c0] / sx + pad).max(b[0]), doc.width), lim((xs[c1 + 1] / sx - pad).min(b[2]), doc.width));
            let (y0, y1) = (lim((ys[r0] / sy + pad).max(b[1]), doc.height), lim((ys[r1 + 1] / sy - pad).min(b[3]), doc.height));
            let dark = |x: &usize| (y0..y1).any(|y| px(*x, y) < lo + (hi - lo) / 2);
            if let (Some(a), Some(z)) = ((x0..x1).find(dark), (x0..x1).rev().find(dark)) {
                // 隔壁格的笔画伸过来一点：很窄，而且贴着两格之间的线。单独的「1」也窄，但不贴边
                let w = z - a + 1;
                let left = c0 > 0 && a <= x0 + 1 && xs[c0] / sx + pad > b[0];
                let right = z + 2 >= x1 && xs[c1 + 1] / sx - pad < b[2];
                let stray = (left || right) && (w as f32) < (ys[rw + 1] - ys[rw]) / sy * 0.25;
                if w > 2 && !stray {
                    v.push(((r0, c0), w as f32));
                }
            }
        }
        v
    };
    for l in doc.lines.iter().filter(|l| !l.adrift) {
        let t = l.text.trim();
        if t.is_empty() {
            continue;
        }
        let (cx, cy) = ((l.bbox[0] + l.bbox[2]) / 2.0 * sx, (l.bbox[1] + l.bbox[3]) / 2.0 * sy);
        let mut put = |(rw, c): (usize, usize), t: &str| {
            let cell = &mut out[rw][c];
            *cell = Some(format!("{}{t}", cell.take().unwrap_or_default())).filter(|s| !s.is_empty());
        };
        let Some(rw) = ys.windows(2).position(|p| cy >= p[0] && cy < p[1]) else { continue };
        let hits = if whole { inked(l.bbox, rw) } else { Vec::new() };
        if let [(cell, _)] = hits[..] {
            put(cell, t);
            continue;
        }
        if hits.len() > 1 {
            let widths: Vec<f32> = hits.iter().map(|h| h.1).collect();
            for (h, t) in hits.iter().zip(share_out(t, &widths)) {
                put(h.0, &t);
            }
            continue;
        }
        let Some(c) = xs.windows(2).position(|p| cx >= p[0] && cx < p[1]) else { continue };
        let (r0, c0, ..) = corner(rw, c);
        put((r0, c0), t);
    }
    out
}

#[cfg(test)]
mod scan_tests {
    use super::*;
    use crate::ocr::{OcrDoc, OcrLine};
    use crate::testkit::kit;
    use bh_config::model::MachineType;

    #[test]
    fn photo_becomes_background_grid_and_texts_land_in_cells() {
        let k = kit("scan_table", MachineType::Grbl);
        // A4 比例的白纸，画一张 3 行 × 2 列的表
        let (w, h) = (840u32, 1188u32);
        let mut px = vec![255u8; (w * h * 4) as usize];
        let mut dark = |x: u32, y: u32| {
            let i = ((y * w + x) * 4) as usize;
            px[i..i + 3].fill(0);
        };
        let (xs, ys) = ([100u32, 400, 740], [200u32, 300, 400, 500]);
        for &x in &xs {
            for y in ys[0]..=ys[3] {
                for t in 0..3 {
                    dark(x + t, y);
                }
            }
        }
        for &y in &ys {
            for x in xs[0]..=xs[2] + 2 {
                for t in 0..3 {
                    dark(x, y + t);
                }
            }
        }
        let r = scan_table(&k.state, &px, w, h, false, &|| false).unwrap();
        // 换一张没有表格的：认不出就把原来的底图放回去；接着扫下一页时才留下新照片
        let bg = k.state.doc.lock().unwrap().template.bg_image.clone();
        assert!(scan_table(&k.state, &vec![255u8; (w * h * 4) as usize], w, h, false, &|| false).is_err());
        assert_eq!(k.state.doc.lock().unwrap().template.bg_image, bg);
        assert!(scan_table(&k.state, &vec![255u8; (w * h * 4) as usize], w, h, true, &|| false).is_err());
        assert_ne!(k.state.doc.lock().unwrap().template.bg_image, bg);
        k.state.doc.lock().unwrap().template.bg_image = bg;
        assert_eq!((r.rows, r.cols), (3, 2), "{:?}", (r.col_widths_px.len(), r.row_heights_px.len()));
        // 页面 A4：每像素 0.25 毫米，表左上角约在 (25, 50) 毫米
        assert!((r.x_mm - 25.0).abs() < 2.0 && (r.y_mm - 50.0).abs() < 2.0, "{} {}", r.x_mm, r.y_mm);
        assert!(k.state.doc.lock().unwrap().template.bg_image.is_some());
        let line = |t: &str, b: [f32; 4]| OcrLine { text: t.into(), bbox: b, conf: 0.9, ..Default::default() };
        let d = OcrDoc { width: w, height: h, lines: vec![line("姓名", [150.0, 230.0, 250.0, 270.0]), line("成绩", [450.0, 230.0, 550.0, 270.0]), line("张", [150.0, 430.0, 200.0, 470.0]), line("三", [210.0, 430.0, 260.0, 470.0])], ..Default::default() };
        let cells = cell_texts(&k.state, &r, &d, &[]);
        assert_eq!(cells[0], [Some("姓名".to_string()), Some("成绩".to_string())]);
        assert_eq!(cells[1], [None, None]);
        assert_eq!(cells[2][0].as_deref(), Some("张三"));

        // 云端一整行只给一条：按图上哪几格有墨分开
        let mut blob = |x0: u32, x1: u32, y0: u32, y1: u32| {
            for y in y0..y1 {
                for x in x0..x1 {
                    let i = ((y * w + x) * 4) as usize;
                    px[i..i + 3].fill(0);
                }
            }
        };
        // 第 1 行「张三　90」，第 2 行只有右边一格「优秀」，第 3 行「李四」紧挨着「88」
        blob(150, 230, 230, 270);
        blob(600, 640, 230, 270);
        blob(450, 530, 330, 370);
        blob(310, 390, 430, 470);
        blob(410, 450, 430, 470);
        let row = |t: &str, x0: f32, x1: f32, y: f32| line(t, [x0, y, x1, y + 40.0]);
        let mut lost = line("没对上的", [150.0, 330.0, 250.0, 370.0]);
        lost.adrift = true;
        let d = OcrDoc { lines: vec![row("张三  90", 150.0, 640.0, 230.0), row("优秀", 150.0, 530.0, 330.0), row("李四88", 310.0, 450.0, 430.0), lost], ..d };
        let cells = cell_texts(&k.state, &r, &d, &px);
        let some = |t: &str| Some(t.to_string());
        assert_eq!(cells, [[some("张三"), some("90")], [None, some("优秀")], [some("李四"), some("88")]]);
        // 笔画出格一点（右边格里只有十来个像素，贴着线）：整行还是归左边那格；不贴边的「1」照样分开
        let mut blank = vec![255u8; px.len()];
        let mut blob = |x0: u32, x1: u32, y0: u32, y1: u32| {
            for y in y0..y1 {
                for x in x0..x1 {
                    let i = ((y * w + x) * 4) as usize;
                    blank[i..i + 3].fill(0);
                }
            }
        };
        blob(330, 424, 230, 270);
        blob(386, 470, 330, 370);
        blob(150, 230, 430, 470);
        blob(440, 448, 430, 470);
        let d = OcrDoc { lines: vec![row("张三", 330.0, 424.0, 230.0), row("王五", 376.0, 470.0, 330.0), row("赵六 1", 150.0, 448.0, 430.0)], ..d };
        let cells = cell_texts(&k.state, &r, &d, &blank);
        assert_eq!(cells, [[some("张三"), None], [None, some("王五")], [some("赵六"), some("1")]]);
    }

    #[test]
    fn a_row_is_shared_out_by_ink() {
        assert_eq!(share_out("Zhang San 90 优", &[180.0, 40.0, 40.0]), ["Zhang San", "90", "优"]);
        assert_eq!(share_out("张三|90", &[80.0, 40.0]), ["张三", "90"]);
        assert_eq!(share_out("设 $a + b$ 9", &[40.0, 90.0, 20.0]), ["设", "$a + b$", "9"]);
        assert_eq!(share_out("甲", &[40.0, 40.0]), ["甲", ""]);
    }

    #[test]
    fn text_in_a_merged_cell_goes_to_its_corner() {
        let k = kit("merged_cell", MachineType::Grbl);
        // A4 上 2 × 2 的表，每格 40 × 20 毫米，第一行合成一格
        let dpi = k.state.doc.lock().unwrap().dpi();
        let px = |mm: f32| crate::mm2px(mm, dpi);
        let r = RecognizedSheetResp {
            rows: 2,
            cols: 2,
            x_mm: 20.0,
            y_mm: 20.0,
            col_widths_px: vec![px(40.0); 2],
            row_heights_px: vec![px(20.0); 2],
            merges: vec![bh_image::table_detect::CellMergeRange { first_row: 0, last_row: 0, first_col: 0, last_col: 1 }],
        };
        // 1 像素 = 0.25 毫米；字在合并格的右半边
        let line = OcrLine { text: "标题".into(), bbox: [250.0, 100.0, 350.0, 140.0], conf: 0.9, ..Default::default() };
        let d = OcrDoc { width: 840, height: 1188, lines: vec![line], ..Default::default() };
        assert_eq!(cell_texts(&k.state, &r, &d, &[])[0], [Some("标题".to_string()), None]);
    }
}
