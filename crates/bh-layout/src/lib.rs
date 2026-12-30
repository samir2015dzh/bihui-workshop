//! 排版引擎：表格页文字框 → 字形路径 → 交给 G-code 生成器的路径（毫米）。
//!
//! - [`rng`]：标准两个随机源，按位复现。
//! - [`fontlib`]：按名字加载 `.gfont`、缓存字形路径。
//! - [`geom`]：平移/缩放/旋转（走 `AffineTransform` 的移植）、包围盒、原生 RDP 简化。
//! - [`layout`]：排版核心：段落缩进、首行对齐、逐字选字体、换行规则、随机抖动。
//! - [`page`]：文字框、矢量图形、流程图、公式、Excel 表格、元素排序、画布与坐标系变换。
//! - [`flow`]、[`shapes`]、[`vector`]：流程图模型与路由、标准二维轮廓 形状展平（`FlatteningPathIterator`）、矢量图形折线。
//!

pub mod flow;
pub mod fontlib;
pub mod formula;
pub mod geom;
pub mod grid;
pub mod jchar;
pub mod layout;
pub mod morph;
pub mod note;
pub mod page;
pub mod rng;
pub mod shapes;
pub mod sheet;
#[cfg(test)]
mod testkit;
pub mod textbox;
pub mod vector;
pub mod word;

pub use fontlib::FontLib;
pub use page::{page_paths, Canvas, Error};
pub use rng::Rngs;

/// 0..n 每个算一次 `f`，分到各个核上，结果按顺序排好。一页页互不相干的活（换算坐标、出 G-code）用。
pub fn par_map<R: Send>(n: usize, f: impl Fn(usize) -> R + Sync) -> Vec<R> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let t = std::thread::available_parallelism().map_or(1, |x| x.get()).min(n);
    if t <= 1 {
        return (0..n).map(f).collect();
    }
    let next = AtomicUsize::new(0);
    let work = || std::iter::from_fn(|| Some(next.fetch_add(1, Ordering::Relaxed)).filter(|&i| i < n).map(|i| (i, f(i)))).collect::<Vec<_>>();
    let mut out: Vec<(usize, R)> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..t).map(|_| s.spawn(work)).collect();
        hs.into_iter().flat_map(|h| h.join().expect("分页计算出错")).collect()
    });
    out.sort_by_key(|x| x.0);
    out.into_iter().map(|x| x.1).collect()
}

/// 一大页的笔画切成小份分到各个核上，结果按原来的先后接好。`f` 对每一笔单独算，切在哪都一样。
pub fn par_parts<T: Sync, R: Send>(v: &[T], f: impl Fn(&[T]) -> Vec<R> + Sync) -> Vec<R> {
    const PART: usize = 2048;
    if v.len() <= PART {
        return f(v);
    }
    let parts: Vec<&[T]> = v.chunks(PART).collect();
    par_map(parts.len(), |i| f(parts[i])).into_iter().flatten().collect()
}
