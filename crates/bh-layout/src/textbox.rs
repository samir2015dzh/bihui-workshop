//! 新建 / 改尺寸的文字框（`a(PageInfo, String, WordContentFormat, true)` 和 `c(float, float)`）。
//! 从模板载入走的是 [`crate::page::load_text`]；这里是按参数现排、框随字形收缩的那条路（文字窗口「添加」、本地接口新建文字框）。
//!
//! 标准步骤（随机数消耗顺序也照这个）：
//! 1. 段落缩进（`autoGp` 时）→ 按给定的排版参数排一遍（先算首行缩进再排全文）；
//! 2. 包围盒 = 字形包围盒，右边加 20、下边加 10 像素，再平移到左上角 (0, 0)；
//! 3. `c(0, 0)`：页宽页高改成「框宽高 + 1 像素」换算的毫米，按新页宽页高重排一遍；
//! 4. 之后每次 `c(dx, dy)`：框右下角挪 (dx, dy)，同样改页宽页高并重排（新建时元素还没旋转，坐标不用逆变换）。

use bh_config::model::{PageInfo, WordContentFormat};
use bh_config::template::Element;
use bh_gcode::Path;
use serde_json::{Map, Value};

use crate::geom::{self, Rect};
use crate::layout::{first_line_offset, indent_paragraphs, layout_checked, Ctx};

/// 一个排好的文字框（局部像素坐标，左上角 0,0）。
#[derive(Debug, Clone)]
pub struct TextBox {
    pub text: String,
    pub fmt: WordContentFormat,
    pub pi: PageInfo,
    /// 包围盒。
    pub b: Rect,
    pub paths: Vec<Path>,
    /// 排版用的文字。
    laid: String,
    /// 最近一次排版框里装不下、后面有字没排出来（见 [`TextBox::truncated`]）。
    truncated: bool,
}

impl TextBox {
    /// 字形为空（全是排不出来的字）时返回 None。
    pub fn create(ctx: &mut Ctx, pi: PageInfo, text: &str, fmt: WordContentFormat) -> Option<TextBox> {
        if !pi.line_gap.is_finite()
            || !pi.space.is_finite()
            || !pi.line_gap_offset.is_finite()
            || !pi.font_size.is_finite()
            || !pi.page_width.is_finite()
            || !pi.page_height.is_finite()
        {
            return None;
        }
        let laid = if fmt.auto_gp { indent_paragraphs(text, fmt.gp_num, false) } else { text.to_string() };
        let mut t = TextBox { text: text.to_string(), fmt, pi, b: Rect::NAN, paths: Vec::new(), laid, truncated: false };
        t.relayout(ctx);
        let mut b = geom::bounds_all(&t.paths);
        if b.a.is_nan() || b.c.is_nan() {
            return None;
        }
        b.d += 10.0;
        let min_one_line_px = (ctx.mm2px(t.pi.line_gap + t.pi.line_gap_offset) * 0.51 - 1.0).ceil().max(0.0);
        if (b.d - b.b) < min_one_line_px {
            b.d = b.b + min_one_line_px;
        }
        b.c += 20.0;
        let dx = -b.a;
        let dy = -b.b;
        b.a += dx;
        b.b += dy;
        b.c += dx;
        b.d += dy;
        t.b = b;
        t.resize(ctx, 0.0, 0.0);
        Some(t)
    }

    /// （元素未旋转时）：右下角挪 (dx, dy)，页宽页高 = 框宽高 + 1 像素，重排。
    pub fn resize(&mut self, ctx: &mut Ctx, dx: f32, dy: f32) {
        self.b.c += dx;
        self.b.d += dy;
        self.pi.page_width = ctx.px2mm(self.width() + 1.0);
        self.pi.page_height = ctx.px2mm(self.height() + 1.0);
        self.relayout(ctx);
    }

    /// 先算首行缩进，再排全文。
    fn relayout(&mut self, ctx: &mut Ctx) {
        let off = first_line_offset(ctx, &self.pi, &self.laid, &self.fmt);
        let mut paths = Vec::new();
        let (_, truncated) = layout_checked(ctx, &self.laid, &self.pi, &mut paths, off);
        self.paths = paths;
        self.truncated = truncated;
    }

    /// 框太小、后面的字没排进去。界面可以据此提示「文字没显示完，请拉大文字框」。
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// 框宽（像素，）。
    pub fn width(&self) -> f32 {
        self.b.c - self.b.a
    }

    /// 框高（像素，）。
    pub fn height(&self) -> f32 {
        self.b.d - self.b.b
    }

    /// 存成模板元素（）：位置像素、旋转弧度。
    pub fn to_element(&self, name: &str, x: f32, y: f32, rotation: f32) -> Element {
        let mut extra = Map::new();
        let w = if self.width().is_finite() { self.width() as f64 } else { 0.0 };
        let h = if self.height().is_finite() { self.height() as f64 } else { 0.0 };
        extra.insert("width".into(), Value::from(w));
        extra.insert("height".into(), Value::from(h));
        extra.insert("text".into(), Value::from(self.text.clone()));
        extra.insert("contentFormat".into(), Value::from(serde_json::to_string(&self.fmt).unwrap_or_else(|_| "{}".into())));
        Element {
            kind_name: Some("text".into()),
            name: Some(name.into()),
            x: if x.is_finite() { x as f64 } else { 0.0 },
            y: if y.is_finite() { y as f64 } else { 0.0 },
            rotation: Some(if rotation.is_finite() { rotation as f64 } else { 0.0 }),
            page_info: serde_json::to_value(&self.pi).ok(),
            extra,
        }
    }
}
