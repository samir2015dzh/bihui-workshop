//! 排版引擎：表格页文字框 → 字形路径 → 交给 G-code 生成器的路径（毫米）。
//!
//! - [`rng`]：标准两个随机源，按位复现。
//! - [`fontlib`]：按名字加载 `.gfont`、缓存字形路径。
//! - [`geom`]：平移/缩放/旋转（走 `AffineTransform` 的移植）、包围盒、原生 RDP 简化。
//! - [`layout`]：排版核心：段落缩进、首行对齐、逐字选字体、换行规则、随机抖动。
//! - [`page`]：文字框、矢量图形、流程图、公式、Excel 表格、元素排序、画布与坐标系变换。
//! - [`flow`]、[`shapes`]、[`vector`]：流程图模型与路由、标准二维轮廓 形状展平（`FlatteningPathIterator`）、矢量图形折线。
//!
//! 对照：`golden\data\text-*`、`page`/`vector` 等用例的 `paths.txt`（`tests\golden.rs`）。

pub mod flow;
pub mod fontlib;
pub mod geom;
pub mod grid;
pub mod jchar;
pub mod layout;
pub mod note;
pub mod page;
pub mod rng;
pub mod shapes;
pub mod sheet;
pub mod textbox;
pub mod vector;
pub mod word;

pub use fontlib::FontLib;
pub use page::{page_paths, Canvas, Error};
pub use rng::Rngs;
