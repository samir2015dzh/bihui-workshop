//! 笔记页排版：（`cacluteAllPaths`、`getGcodeGenerator`、`getExportGcodeGenerator`）+ 。
//!
//! 笔记页按 `PageInfo`（纸宽、纸高、四周边距、行数、字间距、`fontSize` 百分比）把长文本自动分成多页横排。

use bh_config::model::{PageInfo, WordContentFormat};
use bh_gcode::Path;

use crate::layout::{first_line_offset, indent_paragraphs, Ctx};
use crate::page::Canvas;

/// 笔记页排版结果（可能包含多页）。
#[derive(Debug, Clone)]
pub struct NotePages {
    /// 每页在画布像素坐标系下的路径列表（对应 `NoteTab.pageDatas` 里的字形路径）。
    pub pages_px: Vec<Vec<Path>>,
}

impl NotePages {
    pub fn page_count(&self) -> usize {
        self.pages_px.len()
    }

    /// 第 `page` 页交给 G-code 生成器的路径（毫米）。
    pub fn machine_paths(&self, page: usize, pi: &PageInfo, canvas: &Canvas) -> Vec<Path> {
        self.machine_paths_for(page, pi, canvas, false)
    }

    pub fn machine_paths_for(&self, page: usize, pi: &PageInfo, canvas: &Canvas, ebb: bool) -> Vec<Path> {
        let Some(p) = self.pages_px.get(page) else {
            return Vec::new();
        };
        if ebb {
            canvas.to_machine_mm_ebb(pi.page_width, pi.page_height, p.clone())
        } else {
            canvas.to_machine_mm(pi.page_width, pi.page_height, p.clone())
        }
    }

    /// 全部页交给 G-code 生成器的路径（对应 `NoteTab.getExportGcodeGenerator`）。
    pub fn all_machine_paths(&self, pi: &PageInfo, canvas: &Canvas) -> Vec<Vec<Path>> {
        self.all_machine_paths_for(pi, canvas, false)
    }

    pub fn all_machine_paths_for(&self, pi: &PageInfo, canvas: &Canvas, ebb: bool) -> Vec<Vec<Path>> {
        (0..self.pages_px.len()).map(|i| self.machine_paths_for(i, pi, canvas, ebb)).collect()
    }
}

/// `NoteTab` 没有 `page_settings.json` 时的默认模板（A4，左右边距 31.8mm，上下边距 25.4mm，30 行，95% 字高）。
pub fn default_note_page_info(d: &bh_config::DefaultConfig) -> PageInfo {
    let mut pi = PageInfo::defaults(d);
    pi.name = Some("默认".into());
    pi.page_width = 210.0;
    pi.page_height = 297.0;
    pi.left_gap = 31.8;
    pi.right_gap = 31.8;
    pi.top_gap = 25.4;
    pi.bottom_gap = 25.4;
    pi.line_num = 30;
    pi.font_size = 95.0;
    pi.space = 1.0;
    pi
}

/// 对应 `NoteTab.cacluteAllPaths()`：先算首行偏移，再按页循环调用 `layout` 直到排完全文。
pub fn layout_note_all(ctx: &mut Ctx, content: &str, pi: &PageInfo, fmt: &WordContentFormat) -> NotePages {
    let mut pages_px = Vec::new();
    if content.is_empty() || pi.line_num <= 0 {
        return NotePages { pages_px };
    }
    let mut first_off = first_line_offset(ctx, pi, content, fmt);
    let full = if fmt.auto_gp { indent_paragraphs(content, fmt.gp_num, false) } else { content.to_string() };
    let units: Vec<u16> = full.encode_utf16().collect();

    let mut pos = 0usize;
    while pos < units.len() {
        let mut page_paths = Vec::new();
        let mut used = crate::layout::layout_utf16(ctx, &units[pos..], pi, &mut page_paths, first_off);
        if used == 0 && first_off != 0.0 {
            page_paths.clear();
            used = crate::layout::layout_utf16(ctx, &units[pos..], pi, &mut page_paths, 0.0);
        }
        if used == 0 && pi.line_num == 1 {
            // 单行每页且首字宽大于行宽：临时放宽单字以防返回 0 页（完整保留 UTF-16 代理对）
            let mut pi_wide = pi.clone();
            pi_wide.page_width = pi.page_width.max(pi.left_gap + pi.right_gap + 200.0);
            let unit_len = if (0xD800..=0xDBFF).contains(&units[pos])
                && units.get(pos + 1).is_some_and(|u| (0xDC00..=0xDFFF).contains(u))
            {
                2
            } else {
                1
            };
            page_paths.clear();
            used = crate::layout::layout_utf16(ctx, &units[pos..pos + unit_len], &pi_wide, &mut page_paths, 0.0);
        }
        if used <= 0 {
            break;
        }
        pos += used as usize;
        pages_px.push(page_paths);
        first_off = 0.0;
    }

    NotePages { pages_px }
}
