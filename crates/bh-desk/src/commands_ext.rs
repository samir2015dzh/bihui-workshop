//! 第七节全部待做功能的桌面端业务实现（按职责聚合，界面经 `SharedState` 调用）。

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use base64::Engine as _;
use bh_config::model::{
    ContentAlign, GridTemplate, MachineType, PageInfo, WordContentFormat,
};
use bh_config::template::{ElementKind, Template};
use bh_config::{from_value_with, MachineProfileConfig};
use bh_gcode::{generate, Options as GcodeOpts, Path as GcodePath};
use bh_gfont::shp::{gfont_to_shp, inspect_shp, shp_to_gfont, ShpExportOptions, ShpImportOptions};
use bh_image::pdf::render_pdf_page;
use bh_image::table_detect::{detect_table_from_bytes, CellMergeRange};
use bh_image::otsu_threshold_slider;
use bh_layout::grid::{layout_grid_all_with_row_offsets, prepare_grid_content};
use bh_layout::layout::Ctx;
use bh_layout::note::{default_note_page_info, layout_note_all};
use bh_layout::page::{page_paths, page_paths_ebb};
use bh_layout::textbox::TextBox;
use bh_layout::word::{
    ParagraphIndent, WordDoc, WordLineAlign, WordPageGeomMm, WordSelectionStyle,
};
use bh_layout::{FontLib, Rngs};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::porting_ext::{
    build_stream_trace_segs_with_ctx, collect_gcode_files_recursive, parse_page_ranges,
    StreamTraceContext, StreamTraceSeg,
};
use crate::serial_mgr::{now_ms, TelemetrySnapshot};
use crate::{
    build_active_page_gcode, build_gcode_params, build_init_state_resp,
    current_stream_trace_ctx, ensure_latest_machine_paths, merged_word_papers, mm2px,
    paths_to_polylines, px2mm, render_excel_snapshot,
    render_excel_snapshot_with_focus, ApiOpenSyncEvent, ExcelCanvasSnapshot,
    ExportProgressSnapshot, InitStateResp, MediaInfoResp, MultiPagePreviewResp,
    SharedState,
};

// ==================== 7.7 本地接口 `/open` 桌面全页签宿主桥接 ====================

/// 双击文件、拖进窗口打开时按扩展名挑页签（本地接口 `/open` 是打开到当前页签，这里没有页签可指定）。
/// 返回接口里的页签号（8 = SVG、9 = CAD、10/11 = 点阵/素描）。当前页签本来就收这种文件就留在当前页签。
pub fn tab_for_file(path: &str, current: usize) -> Result<usize, String> {
    let ext = Path::new(path).extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
    let image_tab = |t: usize| matches!(t, 4..=7 | 10 | 11);
    Ok(match ext.as_str() {
        "gcode" | "gco" | "nc" | "tap" => current,
        "json" => 2,
        "word" => 1,
        "docx" | "doc" | "txt" => {
            if matches!(current, 0 | 1 | 3) {
                current
            } else {
                1
            }
        }
        "svg" => 8,
        "dxf" => 9,
        "pdf" | "png" | "jpg" | "jpeg" | "bmp" | "gif" | "webp" | "tif" | "tiff" => {
            if current == 2 || image_tab(current) {
                current
            } else {
                2
            }
        }
        "xlsx" | "xls" | "et" | "csv" => return Err("表格文件请在画布页用「导入表格」打开".into()),
        "" => return Err("这个文件没有扩展名，认不出是什么".into()),
        e => return Err(format!("笔绘工坊打不开 .{e} 文件")),
    })
}

/// 打开一个文件（双击文件、把文件拖到程序图标或窗口上）：按扩展名挑页签，再走和本地接口 `/open` 同一套打开逻辑，
/// 界面下一次心跳收到打开事件后切页签、载入。
pub fn open_path(state: &SharedState, path: &str) -> Result<(), String> {
    if !Path::new(path).is_file() {
        return Err(format!("找不到文件：{path}"));
    }
    let current = state.doc.lock().map(|d| d.active_tab).unwrap_or(2);
    let active_tab = tab_for_file(path, current)?;
    // process：打开后马上算出路径显示出来（本地接口默认只载入不算）。.word 例外：它的 process 是「刷新」，
    // 会把存好的字形整篇重新随机，打开文档不该变样
    let is_word = Path::new(path).extension().is_some_and(|e| e.eq_ignore_ascii_case("word"));
    let req = bh_api::OpenRequest { path: path.to_string(), process: !is_word, page: None, dpi: None, active_tab };
    build_api_external_open_handler(state)(&req)?;
    if let Ok(mut d) = state.doc.lock() {
        d.bump_revision();
    }
    Ok(())
}

pub fn build_api_external_open_handler(shared: &SharedState) -> bh_api::ExternalOpenHandler {
    let inner_arc = shared.inner.clone();
    let doc_arc = shared.doc.clone();
    std::sync::Arc::new(move |req| {
        let path = Path::new(&req.path);
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        // 严格遵循全局规范锁序：`state.inner` -> `state.doc`，彻底杜绝与界面后台线程的 AB-BA 死锁
        // （上一次打开文件出错把锁弄中毒了的话先解开）
        inner_arc.clear_poison();
        doc_arc.clear_poison();
        let mut inner = inner_arc.lock().map_err(|_| "状态锁异常".to_string())?;
        let mut doc = doc_arc.lock().map_err(|_| "文档锁异常".to_string())?;
        let sdpi = inner.profile.settings.dpi.max(1);
        let max_sz = inner.profile.settings.max_image_size.clamp(512, 8000) as u32;

        // 外部 G-code 文件在任意页签均可打开预览
        if matches!(ext.as_str(), "gcode" | "gco" | "nc" | "tap") {
            let raw = crate::read_text_lossless(path).map_err(|e| format!("读取 G-code 失败：{e}"))?;
            let paths = crate::parse_external_gcode_with_profile(&raw, Some(&inner.profile));
            let stats = crate::tempo::stats(&paths, &inner.profile);
            let shift_x = if stats.bbox_mm[0] < 0.0 { -stats.bbox_mm[0] + 5.0 } else { 0.0 };
            let shift_y = if stats.bbox_mm[1] < 0.0 { -stats.bbox_mm[1] + 5.0 } else { 0.0 };
            let pw = (stats.bbox_mm[2] + shift_x).max(210.0);
            let ph = (stats.bbox_mm[3] + shift_y).max(297.0);
            let polylines: Vec<Vec<[f32; 2]>> = paths_to_polylines(&paths)
                .into_iter()
                .map(|seg| seg.into_iter().map(|[x, y]| [x + shift_x, y + shift_y]).collect())
                .collect();
            inner.external_gcode = Some((req.path.clone(), raw));
            inner.last_dot_points = None;
            inner.last_guide_polylines_mm.clear();
            inner.last_sort_paths = false;
            inner.last_pages_machine = vec![paths];
            inner.last_pages_preview_mm = vec![polylines];
            inner.last_page_size_mm = (pw, ph);
            inner.last_transform_size_mm = (pw, ph);
            inner.last_ext_shift = (shift_x, shift_y);
            doc.active_tab = req.active_tab;
            doc.bump_revision();
            inner.pending_api_open = Some(ApiOpenSyncEvent {
                word: None,
                skipped_types: Vec::new(),
                missing_fonts: Vec::new(),
                tab_index: req.active_tab,
                path: req.path.clone(),
                process: req.process,
                text_content: None,
                media_info: None,
            });
            return Ok(());
        }

        match req.active_tab {
            // 0: 笔记页；3: 格子页
            0 | 3 => {
                let bytes = std::fs::read(path).map_err(|e| format!("读取文档失败：{e}"))?;
                let txt = bh_excel::extract_document_text(&bytes, None).map_err(|e| e.to_string())?;
                doc.active_tab = req.active_tab;
                doc.bump_revision();
                inner.pending_api_open = Some(ApiOpenSyncEvent {
                    word: None,
                    skipped_types: Vec::new(),
                    missing_fonts: Vec::new(),
                    tab_index: req.active_tab,
                    path: req.path.clone(),
                    process: req.process,
                    text_content: Some(txt),
                    media_info: None,
                });
                Ok(())
            }
            // 1: 文字页
            1 => {
                if ext == "word" {
                    let raw_json = crate::read_any_text(path).map_err(|e| format!("读取 .word 失败：{e}"))?;
                    // 和「打开」走同一个入口：字体池、段落格式、缺的字体都一起带给界面
                    let word = crate::take_word_str(&mut inner, &mut doc, &raw_json)?;
                    let (Some(eng), Some(mut wdoc)) = (doc.engine.as_mut(), inner.word_doc.take()) else {
                        return Err("未加载字体目录".into());
                    };
                    let dpi = eng.canvas.dpi;
                    if req.process {
                        let mut rng = Rngs::with_seed(20261130);
                        let mut ctx = Ctx { fonts: &mut eng.fonts, rng: &mut rng, fs: &eng.fs, dpi };
                        wdoc.process(&mut ctx);
                    }
                    let txt = wdoc.plain_text();
                    let mut out_canvas = eng.canvas.clone();
                    out_canvas.angle = inner.output_angle(1);
                    let is_ebb = inner.profile.machine.kind == Some(MachineType::Ebb);
                    let all_machine = wdoc.all_machine_paths_for(&out_canvas, is_ebb);
                    let n_pages = wdoc.page_count().max(1);
                    let pages_preview_mm: Vec<Vec<Vec<[f32; 2]>>> = (0..n_pages)
                        .map(|i| {
                            paths_to_polylines(&wdoc.page_paths_px(i))
                                .into_iter()
                                .map(|seg| seg.into_iter().map(|[x, y]| [px2mm(x, dpi), px2mm(y, dpi)]).collect())
                                .collect()
                        })
                        .collect();
                    let pw = wdoc.page_info.page_width;
                    let ph = wdoc.page_info.page_height;
                    inner.last_pages_machine = if all_machine.is_empty() { vec![Vec::new()] } else { all_machine };
                    inner.last_pages_preview_mm = pages_preview_mm;
                    inner.last_page_size_mm = (pw, ph);
                    inner.last_transform_size_mm = (pw, ph);
                    inner.last_ext_shift = (0.0, 0.0);
                    inner.last_active_frontend_mode = 1;
                    inner.external_gcode = None;
                    inner.last_dot_points = None;
                    inner.last_guide_polylines_mm.clear();
                    inner.last_sort_paths = false;
                    inner.word_doc = Some(wdoc);
                    inner.word_key = None;
                    doc.active_tab = 1;
                    doc.bump_revision();
                    inner.pending_api_open = Some(ApiOpenSyncEvent {
                        word: Some(Box::new(word)),
                        skipped_types: Vec::new(),
                        missing_fonts: Vec::new(),
                        tab_index: 1,
                        path: req.path.clone(),
                        process: req.process,
                        text_content: Some(txt),
                        media_info: None,
                    });
                    Ok(())
                } else {
                    let bytes = std::fs::read(path).map_err(|e| format!("读取文档失败：{e}"))?;
                    let txt = bh_excel::extract_document_text(&bytes, None).map_err(|e| e.to_string())?;
                    doc.active_tab = 1;
                    doc.bump_revision();
                    inner.pending_api_open = Some(ApiOpenSyncEvent {
                        word: None,
                        skipped_types: Vec::new(),
                        missing_fonts: Vec::new(),
                        tab_index: 1,
                        path: req.path.clone(),
                        process: req.process,
                        text_content: Some(txt),
                        media_info: None,
                    });
                    Ok(())
                }
            }
            // 2: 表格自由排版页
            2 => {
                let (mut skipped, mut missing_fonts): (Vec<String>, Vec<String>) = Default::default();
                if ext == "json" {
                    // 去 BOM、GBK 存的老模板也认（记事本另存过的常见）
                    let bytes = std::fs::read(path).map_err(|e| format!("读取模板失败：{e}"))?;
                    let text = bh_config::decode_text(&bytes).ok_or("读取模板失败：文件编码认不出")?;
                    let v: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| format!("模板 JSON 错误：{e}"))?;
                    if !v.is_object() {
                        return Err("这个 JSON 文件不是排版模板，没有打开，画布没动".into());
                    }
                    crate::not_a_template(&v)?;
                    let mut names = Vec::new();
                    crate::collect_font_paths(&v, &mut names);
                    if let Some(eng) = doc.engine.as_mut() {
                        missing_fonts = crate::missing_font_names(&mut eng.fonts, names);
                    }
                    let tpl: Template = serde_json::from_value(v).map_err(|e| format!("模板 JSON 错误：{e}"))?;
                    // 先把元素都检查完再改纸张：以前先改了纸宽纸高，某个元素不认识就返回错误，画布却已经变了
                    let mut norm = Vec::with_capacity(tpl.items.len());
                    for el in tpl.items {
                        // 不认识的元素类型跳过，其余照常打开，记下来让界面提示
                        if let bh_config::template::ElementKind::Other(t) = el.kind() {
                            let t = t.to_string();
                            if !skipped.contains(&t) {
                                skipped.push(t);
                            }
                            continue;
                        }
                        norm.push(doc.normalize_element(el)?);
                    }
                    if let Some(eng) = &mut doc.engine {
                        if let Some(w) = tpl.width.filter(|&w| w > 1.0 && w < 200.0) {
                            eng.canvas.width_cm = w as f32;
                        }
                        if let Some(h) = tpl.height.filter(|&h| h > 1.0 && h < 200.0) {
                            eng.canvas.height_cm = h as f32;
                        }
                        if let Some(ori) = tpl.orientation {
                            eng.canvas.landscape = ori != 0;
                        }
                        eng.canvas.angle = 0.0;
                    }
                    // 打开的是另一份模板：纸张、底图都换了，撤销回旧元素会和新纸张混在一起，从这里重新记
                    doc.clear_history();
                    doc.template.items = norm;
                    doc.template.axes_pos_x = tpl.axes_pos_x;
                    doc.template.axes_pos_y = tpl.axes_pos_y;
                    doc.template.bg_image = tpl.bg_image.as_deref().map(Template::clean_bg_base64).filter(|s| !s.is_empty());
                    doc.template.bg_alpha = tpl.bg_alpha;
                    doc.template.extra = tpl.extra;
                } else {
                    let bytes = std::fs::read(path).map_err(|e| format!("读取底图失败：{e}"))?;
                    let png_bytes = if bytes.starts_with(b"%PDF-") {
                        render_pdf_page(
                            &bytes,
                            req.page.unwrap_or(0),
                            req.dpi.unwrap_or(200.0),
                            sdpi,
                            max_sz,
                        )
                        .and_then(|r| r.png())
                        .map_err(|e| e.to_string())?
                    } else {
                        crate::bg_png_from_image_bytes(&bytes, max_sz)?
                    };
                    // 拖张图进来就换了底图：记一步连底图的，Ctrl+Z 能换回来
                    doc.push_undo_with_bg();
                    doc.template.bg_image = Some(base64::engine::general_purpose::STANDARD.encode(&png_bytes));
                }
                doc.active_tab = 2;
                doc.bump_revision();
                inner.pending_api_open = Some(ApiOpenSyncEvent {
                    word: None,
                    skipped_types: skipped,
                    missing_fonts,
                    tab_index: 2,
                    path: req.path.clone(),
                    process: req.process,
                    text_content: None,
                    media_info: None,
                });
                Ok(())
            }
            // 4..=7, 10, 11: 图像页签（保留 `/open` 请求传入的 PDF `page` 与 `dpi`，前端直接使用 `media_info` 避免被重置为第 0 页）
            4..=7 | 10 | 11 => {
                let slot = crate::read_media(&req.path, req.page, req.dpi, sdpi, max_sz)?;
                let media_resp = MediaInfoResp::new(&slot, sdpi);
                inner.media = Some(slot);
                doc.active_tab = req.active_tab;
                doc.bump_revision();
                inner.pending_api_open = Some(ApiOpenSyncEvent {
                    word: None,
                    skipped_types: Vec::new(),
                    missing_fonts: Vec::new(),
                    tab_index: req.active_tab,
                    path: req.path.clone(),
                    process: req.process,
                    text_content: None,
                    media_info: Some(media_resp),
                });
                Ok(())
            }
            // 8: SVG, 9: DXF
            8 | 9 => {
                doc.active_tab = req.active_tab;
                doc.bump_revision();
                inner.pending_api_open = Some(ApiOpenSyncEvent {
                    word: None,
                    skipped_types: Vec::new(),
                    missing_fonts: Vec::new(),
                    tab_index: req.active_tab,
                    path: req.path.clone(),
                    process: req.process,
                    text_content: None,
                    media_info: None,
                });
                Ok(())
            }
            _ => Err("未知页签状态".into()),
        }
    })
}

// ==================== 7.2 表格新增能力（新建画布、PDF底图选页、编辑当前格、识别底图、自动对齐、检查器换字体） ====================

pub fn excel_new_template(state: &SharedState) -> Result<ExcelCanvasSnapshot, String> {
    {
        let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        if !doc.template.items.is_empty() || doc.template.bg_image.is_some() {
            doc.push_undo_with_bg();
        }
        doc.template.items.clear();
        doc.template.bg_image = None;
        doc.template.bg_alpha = None;
        // 上一份的原点偏移、旋转和其他页面属性不带过来，不然新画布写出来整体偏
        doc.template.axes_pos_x = None;
        doc.template.axes_pos_y = None;
        doc.template.extra = Default::default();
        if let Some(eng) = &mut doc.engine {
            eng.canvas.angle = 0.0;
        }
        doc.bump_revision();
    }
    // 不删自动保存副本：误点新建时还能从备份找回；空白页也不会覆盖它
    render_excel_snapshot(state)
}

pub struct PdfInspectResp {
    pub path: String,
    pub page_count: usize,
    pub page_index: usize,
    pub dpi: f32,
    pub width_px: usize,
    pub height_px: usize,
    /// 给窗口看的，长边最多 900。
    pub preview: image::RgbImage,
}

pub fn inspect_pdf_file(
    state: &SharedState,
    path: String,
    pdf_page: Option<usize>,
    pdf_dpi: Option<f32>,
) -> Result<PdfInspectResp, String> {
    let bytes = std::fs::read(&path).map_err(|e| format!("读取 PDF 失败：{e}"))?;
    let (sdpi, max_sz) = state
        .inner
        .lock()
        .map(|i| (i.profile.settings.dpi.max(1), i.profile.settings.max_image_size.clamp(512, 8000) as u32))
        .unwrap_or((96, 4000));
    let rendered = render_pdf_page(
        &bytes,
        pdf_page.unwrap_or(0),
        pdf_dpi.unwrap_or(200.0),
        sdpi,
        max_sz,
    )
    .map_err(|e| e.to_string())?;
    Ok(PdfInspectResp {
        path,
        page_count: rendered.page_count,
        page_index: rendered.page_index,
        dpi: rendered.render_dpi,
        width_px: rendered.canvas.width,
        height_px: rendered.canvas.height,
        preview: rendered.thumbnail(900),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSheetCellReq {
    pub id: usize,
    pub col: usize,
    pub row: usize,
    pub text: String,
    pub font_size_mm: f32,
    pub space_mm: f32,
    pub line_gap_offset_mm: f32,
    pub rotation_deg: f32,
    pub content_align: String,
    pub align_offset_x: f32,
    pub align_offset_x_max: f32,
    pub align_offset_y: f32,
    pub align_offset_y_max: f32,
    pub fonts: Vec<String>,
    pub chances: Vec<i32>,
    pub apply_to_col: bool,
    pub apply_to_row: bool,
}

/// 「编辑当前格」：
/// - 文字只修改 `(row, col)` 一格（若启用了分页 `allData`，同步写回对应全局行）；
/// - 勾选 `apply_to_col` / `apply_to_row` 时，仅将单格 `PageInfo` 格式克隆到整列 / 整行，绝不覆盖其他格文字。
pub fn excel_update_sheet_cell(
    state: &SharedState,
    req: UpdateSheetCellReq,
) -> Result<ExcelCanvasSnapshot, String> {
    {
        let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        if req.id >= doc.template.items.len() {
            return Err("表格元素不存在".into());
        }
        if doc.template.items[req.id].kind() != ElementKind::Sheet {
            return Err("目标元素不是表格".into());
        }
        if doc.template.items[req.id]
            .extra
            .get("locked")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Err("该表格已锁定，请先解锁".into());
        }
        let d = doc.engine.as_ref().map(|e| e.d.clone()).unwrap_or_default();
        let mut el = doc.template.items[req.id].clone();
        let cols = el.extra.get("col").and_then(Value::as_u64).unwrap_or(0) as usize;
        let rows = el.extra.get("row").and_then(Value::as_u64).unwrap_or(0) as usize;
        if req.col >= cols || req.row >= rows {
            return Err(format!("单元格下标 ({}, {}) 越界", req.col, req.row));
        }

        // 若点击的是合并单元格的非左上角子格，自动收敛到合并区域锚点 `(ac, ar)`，与 `bh-layout::sheet` 渲染读取位置完全一致
        let mut ac = req.col;
        let mut ar = req.row;
        if let Some(Value::Array(ranges)) = el.extra.get("cellRange") {
            for r_val in ranges {
                let gi = |k: &str| r_val.get(k).and_then(Value::as_i64).unwrap_or(-1);
                let fr = gi("firstRow");
                let lr = gi("lastRow");
                let fc = gi("firstCol");
                let lc = gi("lastCol");
                if fr >= 0
                    && fc >= 0
                    && (req.row as i64) >= fr
                    && (req.row as i64) <= lr
                    && (req.col as i64) >= fc
                    && (req.col as i64) <= lc
                {
                    ar = (fr as usize).min(rows - 1);
                    ac = (fc as usize).min(cols - 1);
                    break;
                }
            }
        }

        let base_pi = el
            .page_info(&d)
            .and_then(Result::ok)
            .unwrap_or_else(|| PageInfo::defaults(&d));

        let mut infos_grid: Vec<Vec<PageInfo>> = (0..cols)
            .map(|c| {
                (0..rows)
                    .map(|r| {
                        el.extra
                            .get("infos")
                            .and_then(Value::as_array)
                            .and_then(|arr| arr.get(c))
                            .and_then(Value::as_array)
                            .and_then(|col_arr| col_arr.get(r))
                            .and_then(|v| from_value_with(v.clone(), base_pi.clone()).ok())
                            .unwrap_or_else(|| base_pi.clone())
                    })
                    .collect()
            })
            .collect();

        let resolved_fonts = if req.fonts.is_empty() {
            base_pi
                .font_path
                .clone()
                .or_else(|| doc.engine.as_ref().and_then(|e| e.fonts.file_names().next()).map(|f| vec![f]))
                .unwrap_or_default()
        } else if let Some(eng) = doc.engine.as_mut() {
            eng.fonts.resolve_missing(&req.fonts)
        } else {
            req.fonts.clone()
        };
        let resolved_chances = if req.chances.len() == resolved_fonts.len() {
            req.chances.iter().map(|&c| c.max(0)).collect()
        } else {
            vec![20; resolved_fonts.len().max(1)]
        };

        let mut cell_pi = infos_grid[ac][ar].clone();
        cell_pi.line_gap = req.font_size_mm.max(0.1);
        cell_pi.space = req.space_mm;
        cell_pi.line_gap_offset = req.line_gap_offset_mm;
        cell_pi.rotation = req.rotation_deg;
        cell_pi.content_align = serde_json::from_value::<ContentAlign>(Value::String(req.content_align))
            .ok()
            .or(Some(ContentAlign::Center));
        cell_pi.align_offset_x = req.align_offset_x;
        cell_pi.align_offset_x_max = req.align_offset_x_max;
        cell_pi.align_offset_y = req.align_offset_y;
        cell_pi.align_offset_y_max = req.align_offset_y_max;
        cell_pi.font_path = Some(resolved_fonts);
        cell_pi.font_chance = Some(resolved_chances);

        infos_grid[ac][ar] = cell_pi.clone();
        if req.apply_to_col {
            for slot in infos_grid[ac].iter_mut().take(rows) {
                *slot = cell_pi.clone();
            }
        }
        if req.apply_to_row {
            for col_arr in infos_grid.iter_mut().take(cols) {
                col_arr[ar] = cell_pi.clone();
            }
        }

        let page_line_num = el.extra.get("pageLineNum").and_then(Value::as_u64).unwrap_or(0) as usize;
        let page_index = el.extra.get("pageIndex").and_then(Value::as_u64).unwrap_or(0) as usize;
        let row_offset = if page_line_num > 0 { page_index * page_line_num } else { 0 };
        let global_ar = row_offset + ar;

        let new_val = if req.text.is_empty() {
            Value::Null
        } else {
            Value::String(req.text.clone())
        };
        if !matches!(el.extra.get("data"), Some(Value::Array(_))) {
            el.extra.insert("data".into(), Value::Array(Vec::new()));
        }
        if let Some(Value::Array(data_rows)) = el.extra.get_mut("data") {
            while data_rows.len() <= ar {
                data_rows.push(Value::Array(vec![Value::Null; cols]));
            }
            if !matches!(&data_rows[ar], Value::Array(_)) {
                data_rows[ar] = Value::Array(vec![Value::Null; cols]);
            }
            if let Value::Array(r_arr) = &mut data_rows[ar] {
                while r_arr.len() <= ac {
                    r_arr.push(Value::Null);
                }
                r_arr[ac] = new_val.clone();
            }
        }
        let mut total_rows = row_offset + rows;
        if let Some(Value::Array(all_rows)) = el.extra.get_mut("allData") {
            while all_rows.len() <= global_ar {
                all_rows.push(Value::Array(vec![Value::Null; cols]));
            }
            if !matches!(&all_rows[global_ar], Value::Array(_)) {
                all_rows[global_ar] = Value::Array(vec![Value::Null; cols]);
            }
            if let Value::Array(r_arr) = &mut all_rows[global_ar] {
                while r_arr.len() <= ac {
                    r_arr.push(Value::Null);
                }
                r_arr[ac] = new_val;
            }
            total_rows = total_rows.max(all_rows.len());
        }

        // 同步更新全表 `allInfos[cols][total_rows]`，确保分页表格切换页码后单格/整列/整行定制格式不丢失
        let mut all_infos_grid: Vec<Vec<PageInfo>> = (0..cols)
            .map(|c| {
                (0..total_rows)
                    .map(|gr| {
                        el.extra
                            .get("allInfos")
                            .and_then(Value::as_array)
                            .and_then(|arr| arr.get(c))
                            .and_then(Value::as_array)
                            .and_then(|col_arr| col_arr.get(gr))
                            .and_then(|v| from_value_with(v.clone(), base_pi.clone()).ok())
                            .or_else(|| {
                                gr.checked_sub(row_offset)
                                    .filter(|&pr| pr < rows)
                                    .map(|pr| infos_grid[c][pr].clone())
                            })
                            .unwrap_or_else(|| base_pi.clone())
                    })
                    .collect()
            })
            .collect();
        all_infos_grid[ac][global_ar] = cell_pi.clone();
        if req.apply_to_col {
            for slot in all_infos_grid[ac].iter_mut().take(total_rows) {
                *slot = cell_pi.clone();
            }
        }
        if req.apply_to_row {
            for col_arr in all_infos_grid.iter_mut().take(cols) {
                col_arr[global_ar] = cell_pi.clone();
            }
        }

        el.extra.insert(
            "infos".into(),
            serde_json::to_value(&infos_grid).map_err(|e| e.to_string())?,
        );
        el.extra.insert(
            "allInfos".into(),
            serde_json::to_value(&all_infos_grid).map_err(|e| e.to_string())?,
        );
        let norm = doc.normalize_element(el)?;
        doc.push_undo();
        doc.template.items[req.id] = norm;
    }
    render_excel_snapshot_with_focus(state, Some(req.id))
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct RecognizedSheetResp {
    pub x_mm: f32,
    pub y_mm: f32,
    pub cols: usize,
    pub rows: usize,
    pub col_widths_px: Vec<f32>,
    pub row_heights_px: Vec<f32>,
    pub merges: Vec<CellMergeRange>,
}

pub fn decode_current_bg_bytes(doc: &bh_api::Doc) -> Result<Vec<u8>, String> {
    let raw = doc
        .template
        .bg_image
        .as_deref()
        .map(Template::clean_bg_base64)
        .filter(|s| !s.is_empty())
        .ok_or("请先点击「文件 → 导入表格背景底图」加载一张表格图片或 PDF")?;
    base64::engine::general_purpose::STANDARD
        .decode(raw)
        .map_err(|e| format!("解码背景底图 Base64 失败：{e}"))
}

pub fn excel_recognize_sheet_from_bg(
    state: &SharedState,
) -> Result<RecognizedSheetResp, String> {
    let scale = state
        .inner
        .lock()
        .map(|i| i.profile.settings.sheet_auto_align_scale.max(1))
        .unwrap_or(60);
    let (bg_bytes, dpi, page_w_px, page_h_px) = {
        let doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        let bg = decode_current_bg_bytes(&doc)?;
        let dpi = doc.dpi();
        let (pw, ph) = match &doc.engine {
            Some(e) => {
                let (w_cm, h_cm) = if e.canvas.landscape {
                    (e.canvas.height_cm, e.canvas.width_cm)
                } else {
                    (e.canvas.width_cm, e.canvas.height_cm)
                };
                (mm2px(w_cm * 10.0, dpi), mm2px(h_cm * 10.0, dpi))
            }
            None => (793.0, 1122.0),
        };
        (bg, dpi, pw, ph)
    };
    let det = detect_table_from_bytes(&bg_bytes, scale)?;
    let sx = page_w_px / det.image_width.max(1) as f32;
    let sy = page_h_px / det.image_height.max(1) as f32;
    let col_widths_px: Vec<f32> = det.col_widths_px.iter().map(|&w| (w * sx).max(8.0)).collect();
    let row_heights_px: Vec<f32> = det.row_heights_px.iter().map(|&h| (h * sy).max(8.0)).collect();
    Ok(RecognizedSheetResp {
        x_mm: px2mm(det.origin_x_px * sx, dpi),
        y_mm: px2mm(det.origin_y_px * sy, dpi),
        cols: col_widths_px.len(),
        rows: row_heights_px.len(),
        col_widths_px,
        row_heights_px,
        merges: det.merges,
    })
}

/// 右键「自动对齐」：只更新表格左上角 `(x, y)` 与重叠范围的列宽/行高，完整保留原文字、合并格与每格定制格式。
pub fn excel_auto_align_sheet(
    state: &SharedState,
    id: usize,
) -> Result<ExcelCanvasSnapshot, String> {
    let scale = state
        .inner
        .lock()
        .map(|i| i.profile.settings.sheet_auto_align_scale.max(1))
        .unwrap_or(60);
    {
        let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        if id >= doc.template.items.len() {
            return Err("表格元素不存在".into());
        }
        if doc.template.items[id].kind() != ElementKind::Sheet {
            return Err("选中的元素不是表格".into());
        }
        if doc.template.items[id]
            .extra
            .get("locked")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Err("该表格已锁定，请先解锁后再自动对齐".into());
        }
        let bg_bytes = decode_current_bg_bytes(&doc)?;
        let det = detect_table_from_bytes(&bg_bytes, scale)
            .map_err(|e| format!("自动对齐失败：{e}"))?;
        let dpi = doc.dpi();
        let (page_w_px, page_h_px) = match &doc.engine {
            Some(e) => {
                let (w_cm, h_cm) = if e.canvas.landscape {
                    (e.canvas.height_cm, e.canvas.width_cm)
                } else {
                    (e.canvas.width_cm, e.canvas.height_cm)
                };
                (mm2px(w_cm * 10.0, dpi), mm2px(h_cm * 10.0, dpi))
            }
            None => (793.0, 1122.0),
        };
        let sx = page_w_px / det.image_width.max(1) as f32;
        let sy = page_h_px / det.image_height.max(1) as f32;

        let mut el = doc.template.items[id].clone();
        el.x = (det.align_x_px as f32 * sx) as f64;
        el.y = (det.align_y_px as f32 * sy) as f64;

        let avail_cols = det.col_widths_px.len().saturating_sub(det.start_col);
        if let Some(Value::Array(cw_arr)) = el.extra.get_mut("cellWidth") {
            let n = cw_arr.len().min(avail_cols);
            for c in 0..n {
                cw_arr[c] = json!((det.col_widths_px[det.start_col + c] * sx).max(8.0));
            }
        }
        let avail_rows = det.row_heights_px.len().saturating_sub(det.start_row);
        let page_line_num = el.extra.get("pageLineNum").and_then(Value::as_u64).unwrap_or(0) as usize;
        let page_index = el.extra.get("pageIndex").and_then(Value::as_u64).unwrap_or(0) as usize;
        let row_base = if page_line_num > 0 { page_index * page_line_num } else { 0 };
        if let Some(Value::Array(ch_arr)) = el.extra.get_mut("cellHeight") {
            let n = ch_arr.len().min(avail_rows);
            for r in 0..n {
                let h_px = (det.row_heights_px[det.start_row + r] * sy).max(8.0);
                ch_arr[r] = json!(h_px);
            }
        }
        if el.extra.get("allData").is_some() && el.extra.get("allRowHeights").is_none() && page_line_num == 0 {
            if let Some(ch_clone) = el.extra.get("cellHeight").cloned() {
                el.extra.insert("allRowHeights".into(), ch_clone);
            }
        }
        if let Some(Value::Array(all_h)) = el.extra.get_mut("allRowHeights") {
            let n = avail_rows.min(all_h.len().saturating_sub(row_base));
            for r in 0..n {
                all_h[row_base + r] = json!((det.row_heights_px[det.start_row + r] * sy).max(8.0));
            }
        }

        let norm = doc.normalize_element(el)?;
        doc.push_undo();
        doc.put_item(id, norm);
    }
    render_excel_snapshot_with_focus(state, Some(id))
}

/// 右侧属性检查器直接修改文字框或表格元素的字体与多字体权重。
pub fn excel_set_element_fonts(
    state: &SharedState,
    id: usize,
    fonts: Vec<String>,
    chances: Vec<i32>,
) -> Result<ExcelCanvasSnapshot, String> {
    if fonts.is_empty() {
        return Err("请至少选择一款字体".into());
    }
    {
        let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        if id >= doc.template.items.len() {
            return Err("元素不存在".into());
        }
        let target = doc.template.items[id].clone();
        if target.extra.get("locked").and_then(Value::as_bool).unwrap_or(false) {
            return Err("该元素已锁定，请先解锁".into());
        }
        let dpi = doc.dpi();
        let Some(eng) = doc.engine.as_mut() else {
            return Err("未找到字体目录".into());
        };
        let d = eng.d.clone();
        let resolved = eng.fonts.resolve_missing(&fonts);
        let weights: Vec<i32> = if chances.len() == resolved.len() {
            chances.iter().map(|&c| c.max(0)).collect()
        } else {
            vec![20; resolved.len()]
        };

        match target.kind() {
            ElementKind::Text => {
                let mut pi = target
                    .page_info(&d)
                    .and_then(Result::ok)
                    .unwrap_or_else(|| PageInfo::defaults(&d));
                let w_mm = target
                    .extra
                    .get("maxWidthMm")
                    .and_then(Value::as_f64)
                    .map(|v| v as f32)
                    .unwrap_or_else(|| px2mm(target.width().unwrap_or(200.0) as f32, dpi));
                pi.font_path = Some(resolved);
                pi.font_chance = Some(weights);
                pi.line_num = 0;
                pi.page_width = w_mm.max(5.0);
                pi.page_height = 500.0;
                let fmt = target
                    .content_format(&d)
                    .and_then(Result::ok)
                    .unwrap_or_else(|| WordContentFormat::defaults(&d));
                let orig_h_px = target.height().unwrap_or(0.0) as f32;
                let text = target.text().unwrap_or("").to_string();
                let nu = {
                    let mut ctx = Ctx { fonts: &mut eng.fonts, rng: &mut eng.rng, fs: &eng.fs, dpi };
                    let mut tb = TextBox::create(&mut ctx, pi, &text, fmt).ok_or("所选字体无法排印该文字框")?;
                    let limit = mm2px(w_mm.max(5.0), dpi) - 1.0;
                    if tb.width() > limit {
                        let dx = limit - tb.width();
                        tb.resize(&mut ctx, dx, 0.0);
                    }
                    if orig_h_px > tb.height() + 0.5 {
                        let dy = orig_h_px - tb.height();
                        tb.resize(&mut ctx, 0.0, dy);
                    }
                    let mut el = tb.to_element(
                        target.name.as_deref().unwrap_or("文字"),
                        target.x as f32,
                        target.y as f32,
                        target.rotation.unwrap_or(0.0) as f32,
                    );
                    el.extra.insert("maxWidthMm".into(), json!(w_mm.max(5.0)));
                    el
                };
                let norm = doc.normalize_element(nu)?;
                doc.push_undo();
                doc.put_item(id, norm);
            }
            ElementKind::Sheet => {
                let mut el = target.clone();
                let mut pi = el
                    .page_info(&d)
                    .and_then(Result::ok)
                    .unwrap_or_else(|| PageInfo::defaults(&d));
                let old_pi = pi.clone();
                pi.font_path = Some(resolved.clone());
                pi.font_chance = Some(weights.clone());
                el.page_info = serde_json::to_value(&pi).ok();

                let patch_grid_fonts = |val: &Value| -> Option<Value> {
                    let cols_arr = val.as_array()?;
                    let updated: Vec<Value> = cols_arr
                        .iter()
                        .map(|col_v| {
                            let Some(r_arr) = col_v.as_array() else {
                                return col_v.clone();
                            };
                            Value::Array(
                                r_arr
                                    .iter()
                                    .map(|cell_v| {
                                        let Ok(mut cp) = from_value_with(cell_v.clone(), old_pi.clone()) else {
                                            return cell_v.clone();
                                        };
                                        if cp.font_path == old_pi.font_path || cp.font_path.is_none() {
                                            cp.font_path = Some(resolved.clone());
                                            cp.font_chance = Some(weights.clone());
                                        }
                                        serde_json::to_value(&cp).unwrap_or_else(|_| cell_v.clone())
                                    })
                                    .collect(),
                            )
                        })
                        .collect();
                    Some(Value::Array(updated))
                };
                if let Some(patched) = target.extra.get("infos").and_then(patch_grid_fonts) {
                    el.extra.insert("infos".into(), patched);
                }
                if let Some(patched_all) = target.extra.get("allInfos").and_then(patch_grid_fonts) {
                    el.extra.insert("allInfos".into(), patched_all);
                }
                let norm = doc.normalize_element(el)?;
                doc.push_undo();
                doc.put_item(id, norm);
            }
            _ => return Err("当前元素不支持直接切换手写字体".into()),
        }
    }
    render_excel_snapshot_with_focus(state, Some(id))
}

// ==================== 7.6 字体导入删除、全局选择持久化与缺字明细 ====================

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MissingCharsResp {
    pub common_missing: String,
    pub per_font: Vec<(String, String)>,
    pub broken_fonts: Vec<String>,
    pub clipboard_text: String,
}

pub fn inspect_missing_text_chars(
    state: &SharedState,
    fonts: Vec<String>,
    text: String,
) -> Result<MissingCharsResp, String> {
    let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
    let Some(eng) = doc.engine.as_mut() else {
        return Ok(MissingCharsResp {
            common_missing: String::new(),
            per_font: Vec::new(),
            broken_fonts: Vec::new(),
            clipboard_text: String::new(),
        });
    };
    let report = eng.fonts.inspect_missing_chars(&fonts, &text);
    let clipboard_text = report.clipboard_text();
    Ok(MissingCharsResp {
        common_missing: report.common_missing,
        per_font: report.per_font,
        broken_fonts: report.broken_fonts,
        clipboard_text,
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FontManageResp {
    pub fonts: Vec<String>,
    pub imported: usize,
    pub skipped_conflicts: Vec<String>,
}

pub fn reload_engine_fonts(state: &SharedState) -> Result<Vec<String>, String> {
    let gcode_fonts_dir = {
        let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
        let app_dir = inner
            .app_dir
            .clone()
            .ok_or("未定位到 app/gcodeFonts 字体目录")?;
        app_dir.join("gcodeFonts")
    };
    let new_lib = FontLib::open(&gcode_fonts_dir).map_err(|e| format!("重新扫描字体目录失败：{e}"))?;
    let list: Vec<String> = new_lib.file_names().collect();

    // 严格遵守 `inner -> doc` 全局锁序，同步清理已删除字体的残留引用并重绑 `word_doc` 的 `font_id`
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;

    if let Some(eng) = doc.engine.as_mut() {
        eng.fonts = new_lib;
        if let Some(wdoc) = inner.word_doc.as_mut() {
            let mut ctx = Ctx {
                fonts: &mut eng.fonts,
                rng: &mut eng.rng,
                fs: &eng.fs,
                dpi: eng.canvas.dpi,
            };
            wdoc.rebind_fonts(&mut ctx);
        }
        inner.word_key = None;
    }
    doc.bump_revision();
    drop(doc);

    inner.gfont_list = list.clone();
    inner.font_catalog_cache = None;

    // 若默认混排字体池引用了已被删除的字库，自动剔除并回退，防止后续检查缺字误报“损坏字体”
    let old_names = inner.profile.fonts_dialog.fonts_name.clone().unwrap_or_default();
    let old_chances = inner.profile.fonts_dialog.chance.clone().unwrap_or_default();
    let mut kept_names = Vec::new();
    let mut kept_chances = Vec::new();
    for (i, nm) in old_names.iter().enumerate() {
        if let Some(matched) = list
            .iter()
            .find(|cand| bh_layout::fontlib::same_font_name(cand, nm))
        {
            kept_names.push(matched.clone());
            kept_chances.push(old_chances.get(i).copied().unwrap_or(20).max(0));
        }
    }
    if kept_names.is_empty() {
        if let Some(first) = list.first() {
            kept_names.push(first.clone());
            kept_chances.push(20);
        }
    }
    if inner.profile.fonts_dialog.fonts_name.as_ref() != Some(&kept_names) {
        inner.profile.fonts_dialog.fonts_name = Some(kept_names);
        inner.profile.fonts_dialog.chance = Some(kept_chances);
        if let Some(dir) = &inner.config_dir {
            let mname = inner.profile.machine.name.as_deref().unwrap_or("");
            let _ = dir.save_machine_file(mname, "FontsDialogData.json", &inner.profile.fonts_dialog);
        }
    }

    Ok(list)
}

pub fn import_gfont_files(
    state: &SharedState,
    paths: Vec<String>,
    overwrite: bool,
) -> Result<FontManageResp, String> {
    let dest_dir = {
        let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
        let app_dir = inner
            .app_dir
            .clone()
            .ok_or("未找到 app/gcodeFonts 目录，无法导入字体")?;
        app_dir.join("gcodeFonts")
    };
    std::fs::create_dir_all(&dest_dir).map_err(|e| format!("创建字体目录失败：{e}"))?;

    let mut imported = 0usize;
    let mut skipped_conflicts = Vec::new();
    let mut failed: Option<String> = None;
    for raw in &paths {
        let src = Path::new(raw);
        let Some(fname) = src.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !fname.to_ascii_lowercase().ends_with(".gfont") {
            failed = Some(format!("文件 {fname} 不是 .gfont 字体格式"));
            break;
        }
        // 校验字体头可正常解密/读取，防止拷入损坏文件
        if let Err(e) = bh_gfont::GFont::read_header_and_previews(src, 1) {
            failed = Some(format!("字体文件“{fname}”已损坏或格式不支持：{e}"));
            break;
        }
        let dst = dest_dir.join(fname);
        if dst.exists() && !overwrite {
            skipped_conflicts.push(fname.to_string());
            continue;
        }
        // 同一个文件（大小写、写法不同）不用拷；要盖掉的那份先留个备份，拷的时候先拷成临时文件，
        // 拷到一半断电、磁盘满都不会把原来的字体弄坏
        if std::fs::canonicalize(src).ok() != std::fs::canonicalize(&dst).ok() || !dst.exists() {
            let tmp = dst.with_extension("gfont.tmp");
            let r = crate::craft::keep_old(&dst).and_then(|()| {
                std::fs::copy(src, &tmp).and_then(|_| std::fs::rename(&tmp, &dst)).map_err(|e| {
                    let _ = std::fs::remove_file(&tmp);
                    e.to_string()
                })
            });
            if let Err(e) = r {
                failed = Some(format!("复制 {fname} 失败：{e}"));
                break;
            }
        }
        imported += 1;
    }
    // 中途出错也先把已经拷进去的字体刷新到列表里，免得磁盘上有了、界面和内存里却没有
    let fonts = reload_engine_fonts(state)?;
    if let Some(e) = failed {
        return Err(if imported > 0 { format!("{e}（前面 {imported} 个已经导入）") } else { e });
    }
    Ok(FontManageResp {
        fonts,
        imported,
        skipped_conflicts,
    })
}

pub fn delete_gfont_file(
    state: &SharedState,
    file_name: String,
) -> Result<FontManageResp, String> {
    let clean_name = Path::new(&file_name)
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("非法字体文件名")?
        .to_string();
    let target_path = {
        let doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        let Some(eng) = doc.engine.as_ref() else {
            return Err("字体引擎未初始化".into());
        };
        if eng.fonts.file_paths().len() <= 1 {
            return Err("至少需保留 1 款基础字体，不能删除最后一款字体".into());
        }
        let hits: Vec<&PathBuf> = eng
            .fonts
            .file_paths()
            .iter()
            .filter(|p| p.file_name().and_then(|n| n.to_str()) == Some(clean_name.as_str()))
            .collect();
        // 子文件夹里也有同名字体时，不知道用户点的是哪一个：不猜，让用户自己去删
        if hits.len() > 1 {
            let list: Vec<String> = hits.iter().map(|p| p.display().to_string()).collect();
            return Err(format!("有 {} 个同名字体文件，分不清要删哪个，请到文件夹里手动删除：\n{}", hits.len(), list.join("\n")));
        }
        hits.first().map(|p| (*p).clone()).ok_or_else(|| format!("未找到字体文件：{clean_name}"))?
    };
    std::fs::remove_file(&target_path).map_err(|e| format!("删除字体文件失败：{e}"))?;
    let fonts = reload_engine_fonts(state)?;
    Ok(FontManageResp {
        fonts,
        imported: 0,
        skipped_conflicts: Vec::new(),
    })
}

pub fn save_fonts_dialog_data(
    state: &SharedState,
    fonts: Vec<String>,
    chances: Vec<i32>,
) -> Result<(), String> {
    if fonts.is_empty() {
        return Err("请至少选择 1 款字体".into());
    }
    if fonts.len() > 5 {
        return Err("最多选择5个字体".into());
    }
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let norm_chances: Vec<i32> = (0..fonts.len())
        .map(|i| chances.get(i).copied().unwrap_or(20).max(0))
        .collect();
    inner.profile.fonts_dialog.fonts_name = Some(fonts);
    inner.profile.fonts_dialog.chance = Some(norm_chances);
    if let Some(dir) = &inner.config_dir {
        let mname = inner.profile.machine.name.as_deref().unwrap_or("");
        dir.save_machine_file(mname, "FontsDialogData.json", &inner.profile.fonts_dialog)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

// ==================== 7.3 文字页所见即所得直接编辑、选区格式与纸张管理 ====================

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum WordEditAction {
    SyncPaper {
        page_info: PageInfo,
        refresh_fonts: bool,
        active_page: usize,
        cursor: usize,
        sel_start: usize,
        sel_end: usize,
    },
    InsertText {
        pos: usize,
        sel_start: usize,
        sel_end: usize,
        text: String,
        char_space_mm: f32,
        text_size_pct: f32,
    },
    InsertFormatted {
        pos: usize,
        sel_start: usize,
        sel_end: usize,
        text: String,
        fmt: WordContentFormat,
        char_space_mm: f32,
        text_size_pct: f32,
    },
    Backspace {
        cursor: usize,
        sel_start: usize,
        sel_end: usize,
    },
    DeleteRange {
        start: usize,
        end: usize,
    },
    SetRangeFont {
        start: usize,
        end: usize,
        cursor: usize,
        font: String,
    },
    SetRangeSize {
        start: usize,
        end: usize,
        cursor: usize,
        text_size_pct: f32,
    },
    SetRangeCharSpace {
        start: usize,
        end: usize,
        cursor: usize,
        char_space_mm: f32,
    },
    SetLineAlign {
        start: usize,
        end: usize,
        cursor: usize,
        align: WordLineAlign,
    },
    SetParagraphIndent {
        start: usize,
        end: usize,
        cursor: usize,
        indent: ParagraphIndent,
    },
    SelectOrMove {
        active_page: usize,
        cursor: usize,
        sel_start: usize,
        sel_end: usize,
        /// 键盘移动：光标走出这一页就翻过去，不拉回来。
        #[serde(default)]
        follow: bool,
    },
    RerollRandom {
        active_page: usize,
        cursor: usize,
        sel_start: usize,
        sel_end: usize,
    },
    /// 退回上一步、重做一步：打字、删字、粘贴、改选中文字的格式各算一步，改纸张、重摇笔迹不算。
    Undo,
    Redo,
}

/// 文字页的撤销记录；和字一起换回去的是（光标，选区起，选区止）。
pub type WordHistory = crate::history::History<bh_layout::word::WordMark, (usize, usize, usize)>;

/// 换行、分页符后面打的字另算一步。
fn word_break(m: &bh_layout::word::WordMark) -> bool {
    m.ch == '\n' as u16 || m.ch == '\x0C' as u16
}

/// 整篇换成了别处来的字（拖进来一份 TXT）：也算一步，能撤回来。
pub(crate) fn word_replaced(inner: &mut crate::AppInner, old: &[bh_layout::word::WordMark]) {
    let Some(d) = &inner.word_doc else { return };
    let (n, m) = (old.len(), d.chars.len());
    inner.word_hist.record(old, &d.marks(), (n, n, n), (m, m, m), now_ms(), word_break);
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WordCanvasResp {
    pub preview: MultiPagePreviewResp,
    pub page_geom: Option<WordPageGeomMm>,
    pub selection_style: WordSelectionStyle,
    pub plain_text: String,
    pub active_page: usize,
    pub cursor: usize,
    pub sel_start: usize,
    pub sel_end: usize,
    /// 只挪了光标或翻了页，每一页的内容都和上次一样。
    pub same: bool,
}

pub fn word_apply_action(
    state: &SharedState,
    action: WordEditAction,
) -> Result<WordCanvasResp, String> {
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
    doc.active_tab = 1;
    let d = inner.default_cfg.clone();
    let profile = inner.profile.clone();
    let out_angle = inner.output_angle(1);
    let Some(eng) = doc.engine.as_mut() else {
        return Err("未找到 gcodeFonts 字体目录".into());
    };
    let dpi = eng.canvas.dpi;

    // 抖动起点和抽字体都由文档自己记着（新建文档时取这里的状态当抖动起点），编辑不会让整篇跳、也不会每个字抽到同一款字体
    let seed = inner.glyph_seed(1, false);
    let mut rng = Rngs::with_seed(seed);
    let mut ctx = Ctx {
        fonts: &mut eng.fonts,
        rng: &mut rng,
        fs: &eng.fs,
        dpi,
    };

    if inner.word_doc.is_none() {
        let def_pi = merged_word_papers(&profile, &d)
            .into_iter()
            .next()
            .unwrap_or_else(|| PageInfo::defaults(&d));
        inner.word_doc = Some(WordDoc::new(&mut ctx, def_pi));
    }
    let inner = &mut *inner;
    let wdoc = inner.word_doc.as_mut().unwrap();

    let (mut active_page, cursor, sel_start, sel_end);
    // 表情、生僻字占两个单元：落在中间的边界往前（`false`）或往后挪到整对的外面
    let whole = |d: &WordDoc, i: usize, up: bool| {
        let i = i.min(d.chars.len());
        let split = i > 0 && i < d.chars.len() && (0xDC00..0xE000).contains(&d.chars[i].ch) && (0xD800..0xDC00).contains(&d.chars[i - 1].ch);
        if !split {
            i
        } else if up {
            i + 1
        } else {
            i - 1
        }
    };
    let only_move = matches!(action, WordEditAction::SelectOrMove { .. });
    // 改字、改格式的动作：先记下原来的字和光标，改完比出是哪一段变了
    let was = match &action {
        WordEditAction::InsertText { pos, sel_start, sel_end, .. } | WordEditAction::InsertFormatted { pos, sel_start, sel_end, .. } => Some((*pos, *sel_start, *sel_end)),
        WordEditAction::Backspace { cursor, sel_start, sel_end } => Some((*cursor, *sel_start, *sel_end)),
        WordEditAction::DeleteRange { start, end } => Some((*end, *start, *end)),
        WordEditAction::SetRangeFont { start, end, cursor, .. }
        | WordEditAction::SetRangeSize { start, end, cursor, .. }
        | WordEditAction::SetRangeCharSpace { start, end, cursor, .. }
        | WordEditAction::SetLineAlign { start, end, cursor, .. }
        | WordEditAction::SetParagraphIndent { start, end, cursor, .. } => Some((*cursor, *start, *end)),
        WordEditAction::SyncPaper { .. } | WordEditAction::SelectOrMove { .. } | WordEditAction::RerollRandom { .. } | WordEditAction::Undo | WordEditAction::Redo => None,
    }
    .map(|at| (wdoc.marks(), at));

    match action {
        WordEditAction::SyncPaper {
            page_info,
            refresh_fonts,
            active_page: ap,
            cursor: cur,
            sel_start: ss,
            sel_end: se,
        } => {
            wdoc.update_page_info(&mut ctx, page_info, refresh_fonts);
            active_page = ap;
            cursor = cur.min(wdoc.chars.len());
            sel_start = ss.min(wdoc.chars.len());
            sel_end = se.min(wdoc.chars.len());
        }
        WordEditAction::InsertText {
            pos,
            sel_start: ss,
            sel_end: se,
            text,
            char_space_mm,
            text_size_pct,
        } => {
            let mut ins_at = whole(wdoc, pos, true);
            if ss < se {
                let s = whole(wdoc, ss, false);
                let e = whole(wdoc, se, true);
                wdoc.delete_range(&mut ctx, s, e);
                ins_at = s;
            }
            let before = wdoc.chars.len();
            wdoc.insert_text(
                &mut ctx,
                ins_at,
                &text,
                char_space_mm,
                (text_size_pct / 100.0).clamp(0.05, 5.0),
                None,
            );
            let added = wdoc.chars.len().saturating_sub(before);
            cursor = ins_at + added;
            sel_start = cursor;
            sel_end = cursor;
            active_page = wdoc.page_of_char(cursor.saturating_sub(1));
        }
        WordEditAction::InsertFormatted {
            pos,
            sel_start: ss,
            sel_end: se,
            text,
            fmt,
            char_space_mm,
            text_size_pct,
        } => {
            let mut ins_at = whole(wdoc, pos, true);
            if ss < se {
                let s = whole(wdoc, ss, false);
                let e = whole(wdoc, se, true);
                wdoc.delete_range(&mut ctx, s, e);
                ins_at = s;
            }
            cursor = wdoc.insert_formatted_text(
                &mut ctx,
                ins_at,
                &text,
                &fmt,
                char_space_mm,
                (text_size_pct / 100.0).clamp(0.05, 5.0),
            );
            sel_start = cursor;
            sel_end = cursor;
            active_page = wdoc.page_of_char(cursor.saturating_sub(1));
        }
        WordEditAction::Backspace {
            cursor: cur,
            sel_start: ss,
            sel_end: se,
        } => {
            if ss < se {
                let s = whole(wdoc, ss, false);
                let e = whole(wdoc, se, true);
                wdoc.delete_range(&mut ctx, s, e);
                cursor = s;
            } else if cur > 0 && !wdoc.chars.is_empty() {
                let end = whole(wdoc, cur, true);
                let del_idx = whole(wdoc, end - 1, false);
                wdoc.delete_range(&mut ctx, del_idx, end);
                cursor = del_idx;
            } else {
                cursor = 0;
            }
            sel_start = cursor;
            sel_end = cursor;
            active_page = wdoc.page_of_char(cursor.saturating_sub(1));
        }
        WordEditAction::DeleteRange { start, end } => {
            let s = whole(wdoc, start, false);
            let e = whole(wdoc, end, true);
            wdoc.delete_range(&mut ctx, s, e);
            cursor = s.min(wdoc.chars.len());
            sel_start = cursor;
            sel_end = cursor;
            active_page = wdoc.page_of_char(cursor.saturating_sub(1));
        }
        WordEditAction::SetRangeFont {
            start,
            end,
            cursor: cur,
            font,
        } => {
            wdoc.set_range_font(&mut ctx, start, end, &font);
            cursor = cur.min(wdoc.chars.len());
            sel_start = start.min(wdoc.chars.len());
            sel_end = end.min(wdoc.chars.len());
            active_page = wdoc.page_of_char(sel_start.min(cursor));
        }
        WordEditAction::SetRangeSize {
            start,
            end,
            cursor: cur,
            text_size_pct,
        } => {
            wdoc.set_range_text_size(&mut ctx, start, end, (text_size_pct / 100.0).clamp(0.05, 5.0));
            cursor = cur.min(wdoc.chars.len());
            sel_start = start.min(wdoc.chars.len());
            sel_end = end.min(wdoc.chars.len());
            active_page = wdoc.page_of_char(sel_start.min(cursor));
        }
        WordEditAction::SetRangeCharSpace {
            start,
            end,
            cursor: cur,
            char_space_mm,
        } => {
            wdoc.set_range_char_space(&mut ctx, start, end, char_space_mm);
            cursor = cur.min(wdoc.chars.len());
            sel_start = start.min(wdoc.chars.len());
            sel_end = end.min(wdoc.chars.len());
            active_page = wdoc.page_of_char(sel_start.min(cursor));
        }
        WordEditAction::SetLineAlign {
            start,
            end,
            cursor: cur,
            align,
        } => {
            wdoc.set_selection_line_align(&mut ctx, start, end, cur, align);
            cursor = cur.min(wdoc.chars.len());
            sel_start = start.min(wdoc.chars.len());
            sel_end = end.min(wdoc.chars.len());
            active_page = wdoc.page_of_char(sel_start.min(cursor));
        }
        WordEditAction::SetParagraphIndent {
            start,
            end,
            cursor: cur,
            indent,
        } => {
            wdoc.set_selection_paragraphs_indent(&mut ctx, start, end, cur, indent);
            cursor = cur.min(wdoc.chars.len());
            sel_start = start.min(wdoc.chars.len());
            sel_end = end.min(wdoc.chars.len());
            active_page = wdoc.page_of_char(sel_start.min(cursor));
        }
        WordEditAction::SelectOrMove {
            active_page: ap,
            cursor: cur,
            sel_start: ss,
            sel_end: se,
            follow,
        } => {
            active_page = ap;
            let len = wdoc.chars.len();
            let c0 = whole(wdoc, cur, false);
            let (ss, se) = (whole(wdoc, ss, false), whole(wdoc, se, ss < se));
            // 翻页后光标不在这一页：移到该页第一个字，免得打字插到别的页。
            // 光标槽位在某页的字前或页末最后一个字后，都算在这一页
            let n_pages = wdoc.page_count().max(1);
            let on_page = |c: usize| {
                (c < len && wdoc.page_of_char(c) == ap) || (c > 0 && wdoc.page_of_char((c - 1).min(len - 1)) == ap)
            };
            if follow && len > 0 && !on_page(c0) {
                active_page = wdoc.page_of_char(c0.min(len - 1));
                (cursor, sel_start, sel_end) = (c0, ss, se);
            } else if len > 0 && ap < n_pages && !on_page(c0) {
                let first = wdoc.page_first_cursor(ap);
                cursor = first;
                sel_start = first;
                sel_end = first;
            } else {
                cursor = c0;
                sel_start = ss.min(len);
                sel_end = se.min(len);
            }
        }
        WordEditAction::RerollRandom {
            active_page: ap,
            cursor: cur,
            sel_start: ss,
            sel_end: se,
        } => {
            let mut fresh_rng = Rngs::with_seed(now_ms());
            let mut rctx = Ctx {
                fonts: &mut eng.fonts,
                rng: &mut fresh_rng,
                fs: &eng.fs,
                dpi,
            };
            wdoc.process(&mut rctx);
            active_page = ap;
            cursor = cur.min(wdoc.chars.len());
            sel_start = ss.min(wdoc.chars.len());
            sel_end = se.min(wdoc.chars.len());
        }
        WordEditAction::Undo | WordEditAction::Redo => {
            let undo = matches!(action, WordEditAction::Undo);
            let step = if undo { inner.word_hist.undo() } else { inner.word_hist.redo() };
            let Some(s) = step else {
                return Err(if undo { "没有可撤销的操作" } else { "没有可重做的操作" }.into());
            };
            let (gone, back, at) = if undo { (&s.new, &s.old, s.before) } else { (&s.old, &s.new, s.after) };
            wdoc.put_marks(&mut ctx, s.at, gone.len(), back);
            let len = wdoc.chars.len();
            (cursor, sel_start, sel_end) = (at.0.min(len), at.1.min(len), at.2.min(len));
            // 翻到改动的地方
            active_page = wdoc.page_of_char(if len == 0 { 0 } else { s.at.min(len - 1) });
        }
    }
    if let Some((old, at)) = was {
        inner.word_hist.record(&old, &wdoc.marks(), at, (cursor, sel_start, sel_end), now_ms(), word_break);
    }

    let n_pages = wdoc.page_count().max(1);
    active_page = active_page.min(n_pages - 1);
    let mut out_canvas = eng.canvas.clone();
    out_canvas.angle = out_angle;
    let is_ebb = profile.machine.kind == Some(MachineType::Ebb);
    let key = format!("{out_canvas:?} {is_ebb}");
    let same = only_move
        && inner.word_key.as_ref() == Some(&key)
        && inner.last_active_frontend_mode == 1
        && inner.external_gcode.is_none()
        && inner.last_pages_preview_mm.len() == n_pages;
    let (all_machine, pages_polylines_mm) = if same {
        (std::mem::take(&mut inner.last_pages_machine), inner.last_pages_preview_mm.clone())
    } else {
        let polys: Vec<Vec<Vec<[f32; 2]>>> = (0..n_pages)
            .map(|i| {
                paths_to_polylines(&wdoc.page_paths_px(i))
                    .into_iter()
                    .map(|seg| seg.into_iter().map(|[x, y]| [px2mm(x, dpi), px2mm(y, dpi)]).collect())
                    .collect()
            })
            .collect();
        (wdoc.all_machine_paths_for(&out_canvas, is_ebb), polys)
    };
    let pw = wdoc.page_info.page_width;
    let ph = wdoc.page_info.page_height;
    let lg = wdoc.page_info.left_gap;
    let rg = wdoc.page_info.right_gap;
    let tg = wdoc.page_info.top_gap;
    let bg = wdoc.page_info.bottom_gap;
    let lnum = wdoc.page_info.line_num.max(1);

    let mut guides = Vec::new();
    let usable_h = (ph - tg - bg).max(1.0);
    let lh = usable_h / lnum as f32;
    for row in 0..=lnum {
        let y = tg + row as f32 * lh;
        guides.push(vec![[lg, y], [pw - rg, y]]);
    }

    let page_geom = wdoc.page_geom_mm(active_page, dpi);
    let selection_style = wdoc.selection_style(sel_start, sel_end, cursor, dpi);
    let plain_text = wdoc.plain_text();
    let stats = crate::tempo::stats(all_machine.get(active_page).map_or(&[], Vec::as_slice), &profile);

    inner.last_pages_machine = if all_machine.is_empty() {
        vec![Vec::new()]
    } else {
        all_machine
    };
    if !same {
        inner.last_pages_preview_mm = pages_polylines_mm.clone();
    }
    inner.word_key = Some(key);
    inner.last_page_size_mm = (pw, ph);
    inner.last_transform_size_mm = (pw, ph);
    inner.last_ext_shift = (0.0, 0.0);
    inner.last_active_frontend_mode = 1;
    inner.last_sort_paths = false;
    inner.last_guide_polylines_mm.clear();
    inner.last_dot_points = None;
    inner.external_gcode = None;

    Ok(WordCanvasResp {
        preview: MultiPagePreviewResp {
            page_width_mm: pw,
            page_height_mm: ph,
            page_count: pages_polylines_mm.len(),
            pages_polylines_mm,
            guide_polylines_mm: guides,
            stats,
            grid_line_infos: None,
        },
        page_geom,
        selection_style,
        plain_text,
        active_page,
        cursor,
        sel_start,
        sel_end,
        same,
    })
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum WordPaperOp {
    Upsert { paper: PageInfo },
    Delete { name: String },
}

pub fn word_manage_paper(
    state: &SharedState,
    op: WordPaperOp,
) -> Result<Vec<PageInfo>, String> {
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let d = inner.default_cfg.clone();
    // 逐条解：有一条读不出来（字段类型不对）就整体当空，下次保存会把别的自定义纸张全清掉；
    // 读不出来的原样留着，写回时带上
    let mut custom: Vec<PageInfo> = Vec::new();
    let mut unreadable: Vec<Value> = Vec::new();
    for v in inner.profile.word_data.page_infos.iter().flatten() {
        match bh_config::from_value_with(v.clone(), PageInfo::defaults(&d)) {
            Ok(p) => custom.push(p),
            Err(_) => unreadable.push(v.clone()),
        }
    }
    match op {
        WordPaperOp::Upsert { mut paper } => {
            let nm = paper
                .name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("纸张名称不能为空")?
                .to_string();
            if paper.page_width <= paper.left_gap + paper.right_gap + 5.0
                || paper.page_height <= paper.top_gap + paper.bottom_gap + 5.0
            {
                return Err("页边距之和不能超过纸张宽高".into());
            }
            paper.name = Some(nm.clone());
            paper.is_default = false;
            paper.line_num = paper.line_num.clamp(1, 1000);
            if let Some(slot) = custom.iter_mut().find(|p| p.name.as_deref() == Some(nm.as_str())) {
                *slot = paper;
            } else {
                custom.push(paper);
            }
            let vals: Vec<Value> = custom
                .iter()
                .filter_map(|p| serde_json::to_value(p).ok())
                .chain(unreadable.iter().cloned())
                .collect();
            inner.profile.word_data.page_infos = Some(vals);
            if let Some(dir) = &inner.config_dir {
                let mname = inner.profile.machine.name.as_deref().unwrap_or("");
                dir.save_machine_file(mname, "WordData.json", &inner.profile.word_data)
                    .map_err(|e| e.to_string())?;
            }
        }
        WordPaperOp::Delete { name } => {
            let trimmed = name.trim();
            if PageInfo::default_word_papers(&d)
                .iter()
                .any(|p| p.name.as_deref() == Some(trimmed))
                && !custom.iter().any(|p| p.name.as_deref() == Some(trimmed))
            {
                return Err("内置纸张预设不能删除".into());
            }
            custom.retain(|p| p.name.as_deref() != Some(trimmed));
            let vals: Vec<Value> = custom
                .iter()
                .filter_map(|p| serde_json::to_value(p).ok())
                .chain(unreadable.iter().cloned())
                .collect();
            inner.profile.word_data.page_infos = Some(vals);
            if let Some(dir) = &inner.config_dir {
                let mname = inner.profile.machine.name.as_deref().unwrap_or("");
                dir.save_machine_file(mname, "WordData.json", &inner.profile.word_data)
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(merged_word_papers(&inner.profile, &d))
}

// ==================== 7.4 笔记页模板、格子页模板与段落格式持久化 ====================

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum NoteTemplateOp {
    List,
    Upsert { template: PageInfo },
    Delete { name: String },
}

pub fn note_manage_template(
    state: &SharedState,
    op: NoteTemplateOp,
) -> Result<Vec<PageInfo>, String> {
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let d = inner.default_cfg.clone();
    match op {
        NoteTemplateOp::List => {}
        NoteTemplateOp::Upsert { mut template } => {
            let nm = template
                .name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("模板名称不能为空")?
                .to_string();
            template.name = Some(nm.clone());
            if let Some(slot) = inner
                .profile
                .note_templates
                .iter_mut()
                .find(|t| t.name.as_deref() == Some(nm.as_str()))
            {
                *slot = template;
            } else {
                inner.profile.note_templates.push(template);
            }
            if let Some(dir) = &inner.config_dir {
                let mname = inner.profile.machine.name.as_deref().unwrap_or("");
                dir.save_machine_file(mname, "page_settings.json", &inner.profile.note_templates)
                    .map_err(|e| e.to_string())?;
            }
        }
        NoteTemplateOp::Delete { name } => {
            let trimmed = name.trim();
            inner
                .profile
                .note_templates
                .retain(|t| t.name.as_deref() != Some(trimmed));
            if inner.profile.note_templates.is_empty() {
                inner
                    .profile
                    .note_templates
                    .push(PageInfo::default_note_paper(&d));
            }
            if let Some(dir) = &inner.config_dir {
                let mname = inner.profile.machine.name.as_deref().unwrap_or("");
                dir.save_machine_file(mname, "page_settings.json", &inner.profile.note_templates)
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(inner.profile.note_templates.clone())
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum GridTemplateOp {
    List,
    Upsert { template: Box<GridTemplate> },
    Delete { name: String },
}

pub fn grid_manage_template(
    state: &SharedState,
    op: GridTemplateOp,
) -> Result<Vec<GridTemplate>, String> {
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let d = inner.default_cfg.clone();
    match op {
        GridTemplateOp::List => {}
        GridTemplateOp::Upsert { template } => {
            let mut template = *template;
            let nm = template
                .a
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("方格模板名称不能为空")?
                .to_string();
            template.a = Some(nm.clone());
            // 若与内置模板同名则原地覆盖（保持内置不重复出现），否则覆盖同名自定义项或插入首位
            if let Some(slot) = inner
                .profile
                .grid_templates
                .iter_mut()
                .find(|t| t.a.as_deref() == Some(nm.as_str()))
            {
                let keep_builtin = slot.i;
                template.i = keep_builtin;
                *slot = template;
            } else {
                template.i = false;
                inner.profile.grid_templates.insert(0, template);
            }
            if let Some(dir) = &inner.config_dir {
                let mname = inner.profile.machine.name.as_deref().unwrap_or("");
                dir.save_machine_file(mname, "a[].json", &inner.profile.grid_templates)
                    .map_err(|e| e.to_string())?;
            }
        }
        GridTemplateOp::Delete { name } => {
            let trimmed = name.trim();
            if inner
                .profile
                .grid_templates
                .iter()
                .any(|t| t.i && t.a.as_deref() == Some(trimmed))
                && !inner
                    .profile
                    .grid_templates
                    .iter()
                    .any(|t| !t.i && t.a.as_deref() == Some(trimmed))
            {
                return Err("内置默认方格模板不能删除".into());
            }
            inner
                .profile
                .grid_templates
                .retain(|t| t.i || t.a.as_deref() != Some(trimmed));
            if inner.profile.grid_templates.is_empty() {
                inner
                    .profile
                    .grid_templates
                    .push(GridTemplate::default_preset(&d));
            }
            if let Some(dir) = &inner.config_dir {
                let mname = inner.profile.machine.name.as_deref().unwrap_or("");
                dir.save_machine_file(mname, "a[].json", &inner.profile.grid_templates)
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(inner.profile.grid_templates.clone())
}

pub fn save_word_content_format(
    state: &SharedState,
    fmt: WordContentFormat,
) -> Result<WordContentFormat, String> {
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    inner.profile.word_format = fmt.clone();
    if let Some(dir) = &inner.config_dir {
        let mname = inner.profile.machine.name.as_deref().unwrap_or("");
        dir.save_machine_file(mname, "WordContentFormat.json", &inner.profile.word_format)
            .map_err(|e| e.to_string())?;
    }
    Ok(fmt)
}

pub fn image_auto_threshold(state: &SharedState) -> Result<i32, String> {
    let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let slot = inner
        .media
        .as_ref()
        .ok_or("请先加载一张图片或 PDF 文档")?;
    Ok(otsu_threshold_slider(&slot.canvas.gray))
}

// ==================== 7.5 导出窗口（G-code / JPG、页码范围、多份重随机子目录、记住路径与取消） ====================

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportDocReq {
    /// `"gcode"` 或 `"jpg"`。
    pub format: String,
    /// `"current"` / `"all"` / `"custom"`。
    pub page_mode: String,
    pub range_spec: String,
    pub active_page: usize,
    pub save_dir: String,
    pub file_name: String,
    pub copies: usize,
}

pub type RerolledPages = (Vec<Vec<GcodePath>>, Vec<Vec<Vec<[f32; 2]>>>);

/// 导出多份时重新随机要用的内容：开始导出时拍一次，后面每一份都照它排。
/// （以前每一份都现读：导出在后台跑，中途切页签、改文字，第 2 份起就成了别的内容。）
pub struct RerollSrc {
    mode: usize,
    profile: MachineProfileConfig,
    d: bh_config::DefaultConfig,
    note_req: Option<crate::NoteRenderReq>,
    grid_req: Option<crate::GridRenderReq>,
    wdoc_copy: Option<bh_layout::word::WordDoc>,
    base_machine: Vec<Vec<GcodePath>>,
    base_preview: Vec<Vec<Vec<[f32; 2]>>>,
    out_angle: f32,
    template_items: Vec<bh_config::template::Element>,
    template_origin: [f32; 2],
}

pub fn reroll_source(state: &SharedState) -> Result<RerollSrc, String> {
    let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let doc = state.doc.lock().map_err(|_| "文档锁异常")?;
    // 开着外部 G-code：每一份都是它，不能拿之前那个页签的内容去重排
    let mode = if inner.external_gcode.is_some() { usize::MAX } else { inner.last_active_frontend_mode };
    Ok(RerollSrc {
        mode,
        profile: inner.profile.clone(),
        d: inner.default_cfg.clone(),
        note_req: inner.last_note_req.clone(),
        grid_req: inner.last_grid_req.clone(),
        wdoc_copy: if mode == 1 { inner.word_doc.clone() } else { None },
        base_machine: inner.last_pages_machine.clone(),
        base_preview: inner.last_pages_preview_mm.clone(),
        out_angle: inner.output_angle(mode),
        template_items: if mode == 2 { doc.template.items.clone() } else { Vec::new() },
        template_origin: crate::template_origin_offset_px(&doc.template),
    })
}

pub fn reroll_copy_pages(
    state: &SharedState,
    src: &RerollSrc,
    seed: i64,
    is_jpg: bool,
) -> Result<RerolledPages, String> {
    let RerollSrc { mode, ref profile, ref d, ref note_req, ref grid_req, ref wdoc_copy, ref base_machine, ref base_preview, out_angle, ref template_items, template_origin } = *src;
    let (profile, d) = (profile.clone(), d.clone());
    let (note_req, grid_req, wdoc_copy) = (note_req.clone(), grid_req.clone(), wdoc_copy.clone());
    let (base_machine, base_preview) = (base_machine.clone(), base_preview.clone());
    let template_items = template_items.clone();

    let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
    let Some(eng) = doc.engine.as_mut() else {
        return Ok((base_machine, base_preview));
    };
    let dpi = eng.canvas.dpi;
    let is_ebb = profile.machine.kind == Some(MachineType::Ebb);
    // 表格页（2）用自己的 eng.canvas 角度；笔记/文字/格子用底栏旋转记下的输出角度
    let mut canvas = eng.canvas.clone();
    canvas.angle = out_angle;

    match mode {
        0 if note_req.is_some() => {
            let req = note_req.unwrap();
            let mut pi = default_note_page_info(&d);
            pi.page_width = req.page_width_mm.max(30.0);
            pi.page_height = req.page_height_mm.max(30.0);
            pi.left_gap = req.left_gap_mm.max(0.0);
            pi.right_gap = req.right_gap_mm.max(0.0);
            pi.top_gap = req.top_gap_mm.max(0.0);
            pi.bottom_gap = req.bottom_gap_mm.max(0.0);
            pi.line_num = req.line_num.max(1);
            pi.font_size = req.font_size_pct.clamp(5.0, 500.0);
            pi.space = req.space_mm;
            let fonts = if req.fonts.is_empty() {
                eng.fonts.file_names().next().into_iter().collect()
            } else {
                eng.fonts.resolve_missing(&req.fonts)
            };
            pi.font_chance = Some(if req.chances.len() == fonts.len() {
                req.chances.iter().map(|&c| c.clamp(0, 1000)).collect()
            } else {
                vec![20; fonts.len().max(1)]
            });
            pi.font_path = Some(fonts);
            let fmt = WordContentFormat {
                // 和第 1 份（render_note_tab / render_grid_tab）同样的参数，只有随机种子不同
                charset: profile.word_format.charset.clone().or_else(|| Some("GBK".into())),
                auto_gp: req.auto_gp,
                gp_num: req.gp_num.max(0),
                first_line_align: Some(req.first_line_align),
                extra: Map::new(),
            };
            let mut rng = Rngs::with_seed(seed);
            let pages = {
                let mut ctx = Ctx { fonts: &mut eng.fonts, rng: &mut rng, fs: &eng.fs, dpi };
                layout_note_all(&mut ctx, &req.text, &pi, &fmt)
            };
            let mp = if pages.page_count() == 0 {
                vec![Vec::new()]
            } else {
                pages.all_machine_paths_for(&pi, &canvas, is_ebb)
            };
            let prev = if is_jpg {
                pages
                    .pages_px
                    .iter()
                    .map(|p| {
                        paths_to_polylines(p)
                            .into_iter()
                            .map(|seg| seg.into_iter().map(|[x, y]| [px2mm(x, dpi), px2mm(y, dpi)]).collect())
                            .collect()
                    })
                    .collect()
            } else {
                Vec::new()
            };
            Ok((mp, prev))
        }
        1 if wdoc_copy.is_some() => {
            // 对克隆副本执行重摇排版，绝不污染用户正在编辑的 `inner.word_doc`
            let mut wdoc = wdoc_copy.unwrap();
            let mut rng = Rngs::with_seed(seed);
            {
                let mut ctx = Ctx { fonts: &mut eng.fonts, rng: &mut rng, fs: &eng.fs, dpi };
                wdoc.process(&mut ctx);
            }
            let mp = wdoc.all_machine_paths_for(&canvas, is_ebb);
            let n_pages = wdoc.page_count().max(1);
            let prev = if is_jpg {
                (0..n_pages)
                    .map(|i| {
                        paths_to_polylines(&wdoc.page_paths_px(i))
                            .into_iter()
                            .map(|seg| seg.into_iter().map(|[x, y]| [px2mm(x, dpi), px2mm(y, dpi)]).collect())
                            .collect()
                    })
                    .collect()
            } else {
                Vec::new()
            };
            Ok((mp, prev))
        }
        2 => {
            let items = template_items;
            let mut c_full = eng.canvas.clone();
            c_full.origin_offset = template_origin;
            let mut rng = Rngs::with_seed(seed);
            let mp = if is_ebb {
                page_paths_ebb(&items, &mut eng.fonts, &mut rng, &eng.fs, &c_full, &d).unwrap_or_default()
            } else {
                page_paths(&items, &mut eng.fonts, &mut rng, &eng.fs, &c_full, &d).unwrap_or_default()
            };
            let prev = if is_jpg {
                let mut rng2 = Rngs::with_seed(seed);
                let mut polys = Vec::new();
                for el in &items {
                    let mut ctx = Ctx { fonts: &mut eng.fonts, rng: &mut rng2, fs: &eng.fs, dpi };
                    let placed = match el.kind() {
                        ElementKind::Text => bh_layout::page::load_text(&mut ctx, el, &d).ok(),
                        ElementKind::Vector => Some(bh_layout::page::load_vector(&ctx, el)),
                        ElementKind::Flow => Some(bh_layout::page::load_flow(&mut ctx, el)),
                        ElementKind::Formula => Some(bh_layout::page::load_formula(&mut ctx, el)),
                        ElementKind::Sheet => bh_layout::sheet::load_sheet(&mut ctx, el, &d).ok().map(|paths| bh_layout::page::Placed {
                            x: el.x as f32,
                            y: el.y as f32,
                            rotation: el.rotation.unwrap_or(0.0) as f32,
                            paths,
                        }),
                        ElementKind::Other(_) => None,
                    };
                    if let Some(p) = placed {
                        for seg in paths_to_polylines(&p.world_paths()) {
                            polys.push(seg.into_iter().map(|[x, y]| [px2mm(x, dpi), px2mm(y, dpi)]).collect());
                        }
                    }
                }
                vec![polys]
            } else {
                Vec::new()
            };
            Ok((vec![mp], prev))
        }
        3 if grid_req.is_some() => {
            let req = grid_req.unwrap();
            let mut pi = PageInfo::defaults(&d);
            pi.font_size = req.font_size_pct.clamp(5.0, 500.0);
            let fonts = if req.fonts.is_empty() {
                eng.fonts.file_names().next().into_iter().collect()
            } else {
                eng.fonts.resolve_missing(&req.fonts)
            };
            pi.font_chance = Some(if req.chances.len() == fonts.len() {
                req.chances.iter().map(|&c| c.clamp(0, 1000)).collect()
            } else {
                vec![20; fonts.len().max(1)]
            });
            pi.font_path = Some(fonts);
            let tpl = GridTemplate {
                a: Some("当前方格".into()),
                b: req.width_mm.max(20.0),
                c: req.height_mm.max(20.0),
                d: req.row_gap_mm.max(0.0),
                e: req.col_gap_mm.max(0.0),
                f: req.cols.max(1),
                g: req.rows.max(1),
                h: Some(pi),
                i: false,
                extra: Map::new(),
            };
            let fmt = WordContentFormat {
                // 和第 1 份（render_note_tab / render_grid_tab）同样的参数，只有随机种子不同
                charset: profile.word_format.charset.clone().or_else(|| Some("GBK".into())),
                auto_gp: req.auto_gp,
                gp_num: req.gp_num.max(0),
                first_line_align: Some(req.first_line_align),
                extra: Map::new(),
            };
            let cleaned = if req.auto_gp {
                req.text
                    .replace('\r', "")
                    .split('\n')
                    .map(|l| l.trim_start_matches(|c: char| (c as u32) <= (' ' as u32) || c == '\u{3000}'))
                    .collect::<Vec<_>>()
                    .join("\n")
            } else {
                req.text.replace('\r', "")
            };
            let (prepared, mut lo) = prepare_grid_content(&cleaned, &fmt, tpl.f);
            for (&start_off, &val) in &req.custom_start_offsets {
                lo.insert(start_off, val);
            }
            let mut rng = Rngs::with_seed(seed);
            let gpages = {
                let mut ctx = Ctx { fonts: &mut eng.fonts, rng: &mut rng, fs: &eng.fs, dpi };
                layout_grid_all_with_row_offsets(&mut ctx, &prepared, &tpl, &lo, &req.custom_line_offsets, &d)
            };
            let mp = if gpages.page_count() == 0 {
                vec![Vec::new()]
            } else {
                gpages.all_machine_paths_for(&tpl, &canvas, is_ebb)
            };
            let prev = if is_jpg {
                gpages
                    .pages_px
                    .iter()
                    .map(|p| {
                        paths_to_polylines(p)
                            .into_iter()
                            .map(|seg| seg.into_iter().map(|[x, y]| [px2mm(x, dpi), px2mm(y, dpi)]).collect())
                            .collect()
                    })
                    .collect()
            } else {
                Vec::new()
            };
            Ok((mp, prev))
        }
        _ => Ok((base_machine, base_preview)),
    }
}

pub fn run_export_document_blocking(
    state: &SharedState,
    req: ExportDocReq,
) -> Result<ExportProgressSnapshot, String> {
    let cancel_flag = state.export_cancel.clone();
    let prog_arc = state.export_progress.clone();

    let result: Result<ExportProgressSnapshot, String> = (|| {
        let clean_name: String = req
            .file_name
            .trim()
            .chars()
            .filter(|&c| !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
            .collect();
        if clean_name.is_empty() {
            return Err("请输入合法的保存文件名".into());
        }
        if req.save_dir.trim().is_empty() {
            return Err("请选择保存目录".into());
        }
        if !(1..=100).contains(&req.copies) {
            return Err("份数需在 1 ~ 100 之间".into());
        }

        ensure_latest_machine_paths(state);
        let is_jpg = req.format.eq_ignore_ascii_case("jpg") || req.format.eq_ignore_ascii_case("image");
        let reroll_src = if req.copies > 1 { Some(reroll_source(state)?) } else { None };

        let (
            profile,
            total_pages,
            base_machine,
            base_preview,
            base_guides,
            page_size_mm,
            sort_paths,
            dot_pts,
            ext_gc,
            picks,
        ) = {
            let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
            inner.profile.export_set.save_path = Some(req.save_dir.trim().to_string());
            if let Some(dir) = &inner.config_dir {
                let mname = inner.profile.machine.name.as_deref().unwrap_or("");
                let _ = dir.save_machine_file(mname, "ExportSetData.json", &inner.profile.export_set);
            }
            let n = inner.last_pages_machine.len().max(inner.last_pages_preview_mm.len()).max(1);
            (
                inner.profile.clone(),
                n,
                (0..inner.last_pages_machine.len()).map(|i| inner.paths_to_write(i)).collect::<Vec<_>>(),
                inner.last_pages_preview_mm.clone(),
                inner.last_guide_polylines_mm.clone(),
                inner.last_page_size_mm,
                inner.last_sort_paths,
                inner.last_dot_points.as_ref().map(|(p, d)| (inner.dots_to_write(p), *d)),
                inner.external_gcode.clone(),
                inner.active_picks().cloned().map(|p| (p, current_stream_trace_ctx(&inner))),
            )
        };

        let selected_pages: Vec<usize> = match req.page_mode.as_str() {
            "all" => (0..total_pages).collect(),
            "custom" => parse_page_ranges(&req.range_spec, total_pages)?,
            _ => vec![req.active_page.min(total_pages - 1)],
        };

        let mut total_tasks = req.copies * selected_pages.len();
        // （取消标志在 export_document 占位时已经清过：这里再清，刚开始那一下点的「取消」就丢了）
        {
            let mut pg = prog_arc.lock().map_err(|_| "进度锁异常")?;
            *pg = ExportProgressSnapshot {
                running: true,
                done: 0,
                total: total_tasks,
                status_text: format!("正在导出……1/{}份，0/{}页", req.copies, selected_pages.len()),
                cancelled: false,
                written_files: Vec::new(),
                error: None,
            };
        }

        let root_dir = PathBuf::from(req.save_dir.trim());
        std::fs::create_dir_all(&root_dir).map_err(|e| format!("创建导出目录失败：{e}"))?;
        let use_subdir = total_tasks > 1;
        let ext = if is_jpg { "jpg" } else { "gcode" };
        let (gs, dialect) = build_gcode_params(&profile);
        let dpi = profile.settings.dpi.max(72);

        let mut written = Vec::new();
        let mut done = 0usize;
        let mut cancelled = false;
        let mut empty_pages: Vec<String> = Vec::new();

        for copy_idx in 0..req.copies {
            if cancel_flag.load(Ordering::SeqCst) {
                cancelled = true;
                break;
            }
            let (cur_machine, cur_preview) = if copy_idx == 0 {
                (base_machine.clone(), base_preview.clone())
            } else {
                let seed = now_ms() ^ ((copy_idx as i64 + 1).wrapping_mul(0x517C_C1B7_2722_0A95));
                let Some(src) = &reroll_src else { break };
                let (m, v) = reroll_copy_pages(state, src, seed, is_jpg)?;
                let m = match &picks {
                    Some((p, tc)) => m.iter().enumerate().map(|(i, x)| p.filter(i, x, &profile, tc)).collect(),
                    None => m,
                };
                (m, v)
            };

            let target_dir = if use_subdir {
                let sub = root_dir.join(format!("{clean_name}{}", copy_idx + 1));
                std::fs::create_dir_all(&sub).map_err(|e| format!("创建子文件夹失败：{e}"))?;
                sub
            } else {
                root_dir.clone()
            };

            // 每份重新随机，页数可能和第 1 份不一样：选「全部」就按这一份自己的页数导
            let own_pages: Vec<usize> = if copy_idx > 0 && req.page_mode == "all" {
                (0..if is_jpg { cur_preview.len() } else { cur_machine.len() }.max(1)).collect()
            } else {
                selected_pages.clone()
            };
            total_tasks = total_tasks + own_pages.len() - selected_pages.len();
            for (pi_in_copy, &page_idx) in own_pages.iter().enumerate() {
                if cancel_flag.load(Ordering::SeqCst) {
                    cancelled = true;
                    break;
                }
                // 文件名始终是「文件名 + 页号」，只有放根目录还是子目录看总数
                let out_file = target_dir.join(format!("{clean_name}{}.{ext}", page_idx + 1));

                if is_jpg {
                    let whole = cur_preview.get(page_idx).map(Vec::as_slice).unwrap_or(&[]);
                    // 框了选区：图片和 G-code 一样只要选中的
                    let polys = match &picks {
                        Some((p, _)) if dot_pts.is_some() => p.dots_on_paper(whole).into(),
                        Some((_, tc)) => crate::pick::Picks::on_paper(cur_machine.get(page_idx).map(Vec::as_slice).unwrap_or(&[]), &profile, tc).into(),
                        None => std::borrow::Cow::Borrowed(whole),
                    };
                    if picks.is_some() && polys.is_empty() {
                        if total_tasks == 1 {
                            return Err("当前页面没有任何可导出的路径".into());
                        }
                        empty_pages.push(format!("{}份第{}页", copy_idx + 1, page_idx + 1));
                        done += 1;
                        continue;
                    }
                    let jpg_bytes = bh_image::render_polylines_with_guides_to_jpeg(
                        &polys,
                        &base_guides,
                        page_size_mm.0,
                        page_size_mm.1,
                        dpi,
                        [0, 0, 0],
                        [196, 202, 212],
                        92,
                    )
                    .map_err(|e| format!("渲染导出图片失败：{e}"))?;
                    crate::write_file_atomic(&out_file, jpg_bytes)
                        .map_err(|e| format!("写入图片 {} 失败：{e}", out_file.display()))?;
                } else {
                    let gc = if let Some((_, ref raw_gc)) = ext_gc {
                        raw_gc.clone()
                    } else if let Some((ref pts, dwell)) = dot_pts {
                        bh_image::dot::generate_dot_gcode_for_dialect(pts, dwell, &gs, &dialect)
                    } else {
                        let paths = cur_machine.get(page_idx).map(Vec::as_slice).unwrap_or(&[]);
                        if paths.is_empty() && total_tasks == 1 {
                            return Err("当前页面没有任何可导出的路径".into());
                        }
                        if paths.is_empty() {
                            // 重新随机以后这一份页数变少了、或这一页没有选中的内容：不写只有文件头的空文件
                            empty_pages.push(format!("{}份第{}页", copy_idx + 1, page_idx + 1));
                            done += 1;
                            continue;
                        }
                        generate(
                            paths,
                            GcodeOpts {
                                near_dst: profile.settings.near_dst,
                                sort: sort_paths,
                            },
                            &gs,
                            &dialect,
                        )
                    };
                    crate::write_file_atomic(&out_file, gc)
                        .map_err(|e| format!("写入 G-code {} 失败：{e}", out_file.display()))?;
                }

                written.push(out_file.display().to_string());
                done += 1;
                if let Ok(mut pg) = prog_arc.lock() {
                    pg.done = done;
                    pg.total = total_tasks;
                    pg.status_text = format!(
                        "正在导出……{}/{}份，{}/{}页",
                        copy_idx + 1,
                        req.copies,
                        pi_in_copy + 1,
                        own_pages.len()
                    );
                }
            }
        }

        let final_snap = ExportProgressSnapshot {
            running: false,
            done,
            total: total_tasks,
            status_text: if cancelled {
                format!("已取消导出（已完成 {done} 个文件）")
            } else if empty_pages.is_empty() {
                format!("导出完成，共生成 {} 个文件", written.len())
            } else {
                format!("导出完成，共生成 {} 个文件；{} 是空的，没有写出", written.len(), empty_pages.join("、"))
            },
            cancelled,
            written_files: written,
            error: None,
        };
        if let Ok(mut pg) = prog_arc.lock() {
            *pg = final_snap.clone();
        }
        Ok(final_snap)
    })();

    if let Err(ref err_msg) = result {
        if let Ok(mut pg) = prog_arc.lock() {
            pg.running = false;
            pg.error = Some(err_msg.clone());
            pg.status_text = format!("导出失败：{err_msg}");
        }
    }
    result
}

pub fn export_document(
    state: &SharedState,
    req: ExportDocReq,
) -> Result<ExportProgressSnapshot, String> {
    {
        // 查和占同一次拿锁里做完：以前查完到真正标「在跑」之间还要排刀路，快速连点会两个导出一起写同一批文件
        let mut pg = state.export_progress.lock().map_err(|_| "进度锁异常")?;
        if pg.running {
            return Err("当前已有导出任务正在进行，请等待完成或先点击取消".into());
        }
        pg.running = true;
        pg.error = None;
        state.export_cancel.store(false, Ordering::SeqCst);
    }
    // 中途 panic 也要把「正在导出」放掉：不然之后每次导出都说「已有导出任务正在进行」，只能重启
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_export_document_blocking(state, req)));
    match r {
        Ok(r) => r,
        Err(_) => {
            state.export_progress.clear_poison();
            if let Ok(mut pg) = state.export_progress.lock() {
                pg.running = false;
                pg.error = Some("导出时程序出错".into());
                pg.status_text = "导出失败：程序出错，已记进错误日志".into();
            }
            Err("导出时程序出错，已记进错误日志".into())
        }
    }
}

pub fn get_export_progress(state: &SharedState) -> Result<ExportProgressSnapshot, String> {
    let snap = state.export_progress.lock().map_err(|_| "进度锁异常")?.clone();
    Ok(snap)
}

pub fn cancel_export(state: &SharedState) -> Result<(), String> {
    state.export_cancel.store(true, Ordering::SeqCst);
    Ok(())
}

// ==================== 7.5 实时书写画布上色、路径查看器、写字队列与计划关机 ====================

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveStreamTraceResp {
    pub run_id: u64,
    pub is_preview: bool,
    pub page_width_mm: f32,
    pub page_height_mm: f32,
    pub max_x_mm: f32,
    pub max_y_mm: f32,
    pub node_count: usize,
    pub segs: Vec<StreamTraceSeg>,
}

pub fn get_active_stream_trace(
    state: &SharedState,
    preview_page: Option<usize>,
) -> Result<ActiveStreamTraceResp, String> {
    let (mut run_id, mut gcode, active_tc) = {
        let ser = state.serial.lock().map_err(|_| "串口锁异常")?;
        (ser.stream_run_id, ser.active_stream_gcode.clone(), ser.active_trace_ctx)
    };
    let mut is_preview = false;
    {
        // 界面不在书写时才给页号：上次写完的那页还留着，不能拿它当现在这一页
        if let Some(pg_req) = preview_page {
            // 未开始书写时亦可在路径查看器离线预览当前页或外部 G-code 刀路
            ensure_latest_machine_paths(state);
            let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
            gcode = crate::build_active_page_gcode(&inner, pg_req).unwrap_or_default();
            is_preview = true;
            run_id = 0;
        }
    }
    let (profile, fallback_tc) = {
        let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
        (inner.profile.clone(), current_stream_trace_ctx(&inner))
    };
    let tc = if !is_preview && run_id > 0 && active_tc.page_w_mm > 0.0 && active_tc.page_h_mm > 0.0 {
        active_tc
    } else {
        fallback_tc
    };
    let segs = if gcode.is_empty() {
        Vec::new()
    } else {
        build_stream_trace_segs_with_ctx(&gcode, &profile, &tc)
    };
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    let mut nodes = 0usize;
    for s in &segs {
        if !s.is_travel {
            nodes += 1;
            min_x = min_x.min(s.x0).min(s.x1);
            min_y = min_y.min(s.y0).min(s.y1);
            max_x = max_x.max(s.x0).max(s.x1);
            max_y = max_y.max(s.y0).max(s.y1);
        }
    }
    let (span_x, span_y) = if nodes > 0 && min_x.is_finite() && max_x.is_finite() {
        ((max_x - min_x).max(0.0), (max_y - min_y).max(0.0))
    } else {
        (0.0, 0.0)
    };
    Ok(ActiveStreamTraceResp {
        run_id,
        is_preview,
        page_width_mm: tc.page_w_mm,
        page_height_mm: tc.page_h_mm,
        max_x_mm: (span_x * 100.0).round() / 100.0,
        max_y_mm: (span_y * 100.0).round() / 100.0,
        node_count: nodes,
        segs,
    })
}

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum QueueActionCmd {
    AddCurrent { active_page: usize, copies: Option<u32> },
    AddAll { copies: Option<u32> },
    AddRange { range_spec: String, copies: Option<u32> },
    ImportFolder { dir_path: String, copies: Option<u32> },
    SetCopies { ids: Vec<u64>, copies: u32 },
    Remove { ids: Vec<u64> },
    Clear,
    Start,
    ContinueAfterPaperChange,
}

pub fn queue_action(
    state: &SharedState,
    action: QueueActionCmd,
) -> Result<TelemetrySnapshot, String> {
    match action {
        QueueActionCmd::AddCurrent { active_page, copies } => {
            ensure_latest_machine_paths(state);
            let (gc, tc) = {
                let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
                (build_active_page_gcode(&inner, active_page)?, current_stream_trace_ctx(&inner))
            };
            let label = format!("当前页面 (第{}页)", active_page + 1);
            let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
            ser.queue_add_items_with_ctx(vec![(label, None, gc, copies.unwrap_or(1), Some(tc))]);
            Ok(ser.snapshot())
        }
        QueueActionCmd::AddAll { copies } => {
            ensure_latest_machine_paths(state);
            let items = {
                let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
                let total = inner.last_pages_machine.len().max(1);
                let tc = current_stream_trace_ctx(&inner);
                let mut v = Vec::new();
                for p in 0..total {
                    if let Ok(gc) = build_active_page_gcode(&inner, p) {
                        v.push((format!("页面_{}", p + 1), None, gc, copies.unwrap_or(1), Some(tc)));
                    }
                }
                v
            };
            if items.is_empty() {
                return Err("当前文档没有可加入队列的有效页面路径".into());
            }
            let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
            ser.queue_add_items_with_ctx(items);
            Ok(ser.snapshot())
        }
        QueueActionCmd::AddRange { range_spec, copies } => {
            ensure_latest_machine_paths(state);
            let items = {
                let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
                let total = inner.last_pages_machine.len().max(1);
                let tc = current_stream_trace_ctx(&inner);
                let indices = parse_page_ranges(&range_spec, total)?;
                let mut v = Vec::new();
                for p in indices {
                    if let Ok(gc) = build_active_page_gcode(&inner, p) {
                        v.push((format!("页面_{}", p + 1), None, gc, copies.unwrap_or(1), Some(tc)));
                    }
                }
                v
            };
            if items.is_empty() {
                return Err("指定页码范围内没有可加入队列的路径".into());
            }
            let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
            ser.queue_add_items_with_ctx(items);
            Ok(ser.snapshot())
        }
        QueueActionCmd::ImportFolder { dir_path, copies } => {
            let files = collect_gcode_files_recursive(Path::new(&dir_path))?;
            if files.is_empty() {
                return Err("所选文件夹及其子文件夹内没有找到 .gcode 文件".into());
            }
            let profile = {
                let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
                inner.profile.clone()
            };
            let mut items = Vec::with_capacity(files.len());
            let mut unreadable: Vec<String> = Vec::new();
            for fp in files {
                // 带 GBK 中文注释的也认；读不了的记下来告诉用户，不悄悄跳过
                let Ok(raw) = crate::read_text_lossless(&fp) else {
                    unreadable.push(fp.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default());
                    continue;
                };
                {
                    if !raw.trim().is_empty() {
                        let label = fp
                            .file_name()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_else(|| fp.display().to_string());
                        let paths = crate::parse_external_gcode_with_profile(&raw, Some(&profile));
                        let st = crate::tempo::stats(&paths, &profile);
                        let sx = if st.bbox_mm[0] < 0.0 { -st.bbox_mm[0] + 5.0 } else { 0.0 };
                        let sy = if st.bbox_mm[1] < 0.0 { -st.bbox_mm[1] + 5.0 } else { 0.0 };
                        let pw = (st.bbox_mm[2] + sx).max(210.0);
                        let ph = (st.bbox_mm[3] + sy).max(297.0);
                        let tc = StreamTraceContext {
                            page_w_mm: pw,
                            page_h_mm: ph,
                            transform_w_mm: pw,
                            transform_h_mm: ph,
                            is_external: true,
                            ext_shift: (sx, sy),
                            is_image_or_svg: false,
                            landscape: false,
                            canvas_angle_deg: 0.0,
                            origin_offset_mm: (0.0, 0.0),
                        };
                        items.push((label, Some(fp.display().to_string()), raw, copies.unwrap_or(1), Some(tc)));
                    }
                }
            }
            if items.is_empty() {
                return Err(if unreadable.is_empty() {
                    "文件夹里的 .gcode 文件都是空的".into()
                } else {
                    format!("文件夹里的 .gcode 文件都读不出来：{}", unreadable.join("、"))
                });
            }
            let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
            ser.queue_add_items_with_ctx(items);
            if !unreadable.is_empty() {
                ser.push_log_line(format!("[队列] 这些文件读不出来，没有加入：{}", unreadable.join("、")));
            }
            Ok(ser.snapshot())
        }
        QueueActionCmd::SetCopies { ids, copies } => {
            let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
            ser.queue_set_copies(&ids, copies);
            Ok(ser.snapshot())
        }
        QueueActionCmd::Remove { ids } => {
            let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
            ser.queue_remove_items(&ids)?;
            Ok(ser.snapshot())
        }
        QueueActionCmd::Clear => {
            let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
            ser.queue_clear()?;
            Ok(ser.snapshot())
        }
        QueueActionCmd::Start => {
            crate::serial_mgr::wait_jog(&state.serial)?;
            let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
            ser.queue_start()?;
            Ok(ser.snapshot())
        }
        QueueActionCmd::ContinueAfterPaperChange => {
            crate::serial_mgr::wait_jog(&state.serial)?;
            let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
            ser.queue_continue_after_paper_change()?;
            Ok(ser.snapshot())
        }
    }
}

pub fn serial_clear_console(state: &SharedState) -> Result<TelemetrySnapshot, String> {
    let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
    ser.clear_console();
    Ok(ser.snapshot())
}

/// 计划任务「执行完成后关闭电脑」：`shutdown -s -f -t 10`（测试编译期禁用）。
pub fn execute_system_shutdown() -> Result<(), String> {
    #[cfg(all(target_os = "windows", not(test)))]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("shutdown")
            .args(["-s", "-f", "-t", "10"])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("触发系统关机命令失败：{e}"))?;
    }
    Ok(())
}

pub fn cancel_system_shutdown() -> Result<(), String> {
    #[cfg(all(target_os = "windows", not(test)))]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("shutdown")
            .arg("-a")
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    Ok(())
}

// ==================== 7.7 软件设置 ZIP 导出导入与各页签参数持久化 ====================

pub fn export_settings_zip(
    state: &SharedState,
    path: String,
) -> Result<usize, String> {
    let cdir = {
        let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
        inner
            .config_dir
            .clone()
            .ok_or("未找到用户配置目录 ~/.bihui-workshop")?
    };
    let mut dst = PathBuf::from(&path);
    if dst.extension().is_none() {
        dst.set_extension("zip");
    }
    cdir.export_zip(&dst).map_err(|e| e.to_string())
}

pub fn import_settings_zip(
    state: &SharedState,
    path: String,
) -> Result<InitStateResp, String> {
    crate::ensure_machine_idle(state, "导入软件设置")?;
    crate::ocr::pin_consent(state)?;
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let cdir = inner
        .config_dir
        .clone()
        .ok_or("未找到用户配置目录 ~/.bihui-workshop")?;
    // 导入会盖掉现在的设置：先存一份，导错了能再导回来
    let backup = {
        let dir = cdir.root.join(bh_config::SETTINGS_BACKUP_DIR);
        let stamp = crate::autosave::format_local(std::time::SystemTime::now(), crate::autosave::Stamp::Backup);
        let p = dir.join(format!("导入前的设置-{stamp}.zip"));
        cdir.export_zip(&p).map_err(|e| format!("导入前要先备份现在的设置，没备份成，没有导入：{e}"))?;
        p
    };
    let report = cdir.import_zip_report(Path::new(&path)).map_err(|e| e.to_string())?;
    let mut notices: Vec<String> = report.skipped.iter().map(|(n, why)| format!("没导入 {n}：{why}")).collect();
    notices.extend(report.warnings.iter().cloned());
    let d = inner.default_cfg.clone();
    let mut machines = cdir.machines(&d).unwrap_or_default();
    let mut profile = cdir
        .load_active(&d, None)
        .unwrap_or_else(|_| MachineProfileConfig::defaults(&d, inner.profile.machine.clone()));
    profile.controller.auto_shutdown = false;
    // 本月用量是这台电脑花的钱，不能被包里的盖掉
    match inner.profile.settings.extra.get("ocrUsage").cloned() {
        Some(u) => profile.settings.extra.insert("ocrUsage".into(), u),
        None => profile.settings.extra.remove("ocrUsage"),
    };
    if machines.is_empty() {
        machines.push(profile.machine.clone());
    }
    inner.machines = machines;
    inner.profile = profile.clone();
    if let Err(e) = crate::common::adopt_old_package(&inner, &report.names) {
        notices.push(format!("包里的文字识别设置、线稿预设没导进来：{e}"));
    }
    if let Ok(mut doc) = state.doc.lock() {
        if let Some(eng) = &mut doc.engine {
            eng.fs = profile.fonts_set.clone();
            eng.canvas.axes = profile.axes.clone();
            eng.canvas.dpi = 96;
        }
        doc.bump_revision();
    }
    if let Ok(mut ser) = state.serial.lock() {
        ser.reconfigure(&profile);
    }
    let mut resp = build_init_state_resp(&mut inner);
    resp.notices = notices;
    resp.settings_backup = Some(backup.display().to_string());
    Ok(resp)
}

pub fn save_tab_state(
    state: &SharedState,
    tab: String,
    data: Value,
) -> Result<(), String> {
    let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let Some(dir) = &inner.config_dir else {
        return Ok(());
    };
    let m_name = inner
        .profile
        .machine
        .name
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("默认Grbl机器");
    dir.save_tab_state(m_name, &tab, &data)
        .map_err(|e| e.to_string())
}

// ==================== 7.9 字体转换工具 GUI 命令（`shptool` / `gfonttool` / `oldtool`） ====================

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShpMetaResp {
    pub is_bigfont: bool,
    pub default_name: String,
    pub default_author: String,
    pub width_metric: i32,
    pub height_metric: i32,
    pub block_count: usize,
}

pub fn font_tool_inspect_shp(path: String) -> Result<ShpMetaResp, String> {
    let bytes = std::fs::read(&path).map_err(|e| format!("读取 SHP 文件失败：{e}"))?;
    let meta = inspect_shp(&bytes).map_err(|e| e.to_string())?;
    Ok(ShpMetaResp {
        is_bigfont: meta.is_bigfont,
        default_name: meta.default_name,
        default_author: meta.default_author,
        width_metric: meta.width_metric,
        height_metric: meta.height_metric,
        block_count: meta.block_count,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiShpImportReq {
    pub shp_path: String,
    pub output_path: Option<String>,
    pub font_name: String,
    pub author: String,
    pub description: String,
    pub baseline_slider: i32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiShpImportResp {
    pub output_path: String,
    pub glyph_count: usize,
    pub missing_count: usize,
    /// 缺字清单的文件名。
    pub missing_file: Option<String>,
}

/// 把缺的字写成「字体名-缺失的字.txt」，放在字体旁边：同一个文件夹转几个字体，清单各是各的。返回文件名。
pub fn write_missing(font: &Path, missing: &[char]) -> Option<String> {
    if missing.is_empty() {
        return None;
    }
    let name = format!("{}-缺失的字.txt", font.file_stem()?.to_string_lossy());
    crate::write_file_atomic(font.with_file_name(&name), missing.iter().collect::<String>()).ok()?;
    Some(name)
}

pub fn font_tool_shp_to_gfont(req: GuiShpImportReq) -> Result<GuiShpImportResp, String> {
    let in_path = Path::new(&req.shp_path);
    let bytes = std::fs::read(in_path).map_err(|e| format!("读取 SHP 失败：{e}"))?;
    let out_path = req
        .output_path
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| in_path.with_extension("gfont"));
    let res = shp_to_gfont(
        &bytes,
        &ShpImportOptions {
            font_name: Some(req.font_name).filter(|s| !s.trim().is_empty()),
            author: Some(req.author).filter(|s| !s.trim().is_empty()),
            description: req.description,
            baseline_slider: req.baseline_slider,
            maker: bh_gfont::DEFAULT_MAKER.into(),
        },
    )
    .map_err(|e| e.to_string())?;
    crate::write_file_atomic(&out_path, &res.gfont_bytes).map_err(|e| format!("写出 .gfont 失败：{e}"))?;
    let missing_file = write_missing(&out_path, &res.missing_chars);
    Ok(GuiShpImportResp {
        output_path: out_path.display().to_string(),
        glyph_count: res.glyph_count,
        missing_count: res.missing_chars.len(),
        missing_file,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiShpExportReq {
    pub gfont_path: String,
    pub output_path: Option<String>,
    pub target_size: i32,
    pub baseline_slider: i32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiShpExportResp {
    pub output_path: String,
    pub exported_count: usize,
    pub skipped_count: usize,
}

pub fn font_tool_gfont_to_shp(req: GuiShpExportReq) -> Result<GuiShpExportResp, String> {
    let in_path = Path::new(&req.gfont_path);
    let bytes = std::fs::read(in_path).map_err(|e| format!("读取 .gfont 失败：{e}"))?;
    let mut gf = bh_gfont::GFont::from_bytes(bytes).map_err(|e| e.to_string())?;
    let out_path = req
        .output_path
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| in_path.with_extension("shp"));
    let res = gfont_to_shp(
        &mut gf,
        &ShpExportOptions {
            target_size: req.target_size,
            baseline_slider: req.baseline_slider,
        },
    )
    .map_err(|e| e.to_string())?;
    crate::write_file_atomic(&out_path, &res.shp_bytes).map_err(|e| format!("写出 .shp 失败：{e}"))?;
    Ok(GuiShpExportResp {
        output_path: out_path.display().to_string(),
        exported_count: res.exported_count,
        skipped_count: res.skipped_non_gbk.len(),
    })
}

pub fn font_tool_upgrade_old(
    input_path: String,
    output_path: Option<String>,
) -> Result<String, String> {
    let in_path = Path::new(&input_path);
    let bytes = std::fs::read(in_path).map_err(|e| format!("读取旧版字体失败：{e}"))?;
    let out_path = output_path
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let mut os = in_path.as_os_str().to_os_string();
            os.push(".back");
            PathBuf::from(os)
        });
    let v5 = bh_gfont::convert_legacy_to_v5(&bytes).map_err(|e| e.to_string())?;
    crate::write_file_atomic(&out_path, &v5).map_err(|e| format!("写出升级字体失败：{e}"))?;
    Ok(out_path.display().to_string())
}

// ==================== 流程图编辑器：保存/打开 JSON、导出 SVG/PNG ====================

/// 三种落盘格式：扩展名 + 文件过滤说明（与原实现 `choose(...)` 的 `FileNameExtensionFilter` 文案一致）。
pub fn flow_file_format(kind: &str) -> Option<(&'static str, &'static str)> {
    match kind {
        "json" => Some(("json", "流程图 JSON (*.json)")),
        "svg" => Some(("svg", "SVG 图形 (*.svg)")),
        "png" => Some(("png", "PNG 图片 (*.png)")),
        _ => None,
    }
}

/// 原实现：保存时文件名不以 `.ext` 结尾（不分大小写）就补上，`a.JSON` 原样保留。
pub fn flow_with_ext(path: PathBuf, ext: &str) -> PathBuf {
    let name = path.file_name().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    if name.ends_with(&format!(".{ext}")) {
        return path;
    }
    let mut os = path.into_os_string();
    os.push(format!(".{ext}"));
    PathBuf::from(os)
}

/// 读入流程图 JSON：去 BOM，必须是合法 JSON 对象（Gson 遇坏 JSON 抛异常），
/// 再按 `Diagram::from_json` 清洗（坏节点、悬空连线、坏拐点都丢掉）。
pub fn flow_parse_json(text: &str) -> Result<bh_layout::flow::Diagram, String> {
    let t = text.trim_start_matches('\u{feff}');
    let v: Value = serde_json::from_str(t).map_err(|e| format!("不是有效的 JSON：{e}"))?;
    if !(v.is_object() || v.is_null()) {
        return Err("不是流程图 JSON（顶层应为含 nodes/links 的对象）".into());
    }
    Ok(bh_layout::flow::Diagram::from_json(t))
}

/// 前端给的内容 → 要写盘的字节：JSON 先清洗再按标准Gson 同款缩进格式化，SVG 原样 UTF-8，
/// PNG 是 `canvas.toDataURL("image/png")` 的 base64（可带 `data:` 前缀），解码后校验 PNG 文件头。
pub fn flow_file_bytes(kind: &str, content: &str) -> Result<Vec<u8>, String> {
    match kind {
        "json" => Ok(flow_parse_json(content)?.to_json().into_bytes()),
        "svg" => {
            let s = content.trim_start();
            if !(s.starts_with("<?xml") || s.starts_with("<svg")) {
                return Err("SVG 内容为空或格式不对".into());
            }
            Ok(content.as_bytes().to_vec())
        }
        "png" => {
            let b64 = content.find("base64,").map_or(content, |i| &content[i + 7..]).trim();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| format!("PNG 数据解码失败：{e}"))?;
            if !bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
                return Err("PNG 数据不是有效的 PNG 图片".into());
            }
            Ok(bytes)
        }
        _ => Err(format!("不支持的流程图文件格式：{kind}")),
    }
}

/// 弹「导出 / 保存为」对话框并写盘：`kind` = json / svg / png。取消返回 `None`，成功返回完整路径。
pub fn flow_save_file(kind: String, content: String) -> Result<Option<String>, String> {
    let (ext, desc) = flow_file_format(&kind).ok_or_else(|| format!("不支持的流程图文件格式：{kind}"))?;
    // 先把内容转好再弹窗：内容有问题时不让用户白选一次路径
    let bytes = flow_file_bytes(&kind, &content)?;
    let Some(picked) = crate::file_dialog()
        .set_title("导出 / 保存为")
        .set_file_name(format!("diagram.{ext}"))
        .add_filter(desc, &[ext])
        .save_file()
    else {
        return Ok(None);
    };
    let path = flow_with_ext(picked, ext);
    crate::write_file_atomic(&path, bytes).map_err(|e| format!("写入文件失败：{e}"))?;
    Ok(Some(path.display().to_string()))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowOpenResp {
    pub path: String,
    /// 清洗后的流程图 JSON（与 `Diagram::to_json` 同格式）
    pub diagram_json: String,
    pub node_count: usize,
}

/// 读流程图文件：原实现在中文 Windows 上可能存成 GBK；别的 JSON（排版模板之类）不当成一张空图打开。
pub fn flow_from_file(bytes: &[u8]) -> Result<bh_layout::flow::Diagram, String> {
    let text = bh_config::decode_text(bytes).ok_or("文件编码认不出")?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("不是有效的 JSON：{e}"))?;
    if !v.get("nodes").is_some_and(Value::is_array) {
        return Err("这个 JSON 文件不是流程图，没有打开".into());
    }
    flow_parse_json(&text)
}

/// 读选好的流程图 JSON。
pub fn flow_open_file(path: &str) -> Result<FlowOpenResp, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("读取文件失败：{e}"))?;
    let diag = flow_from_file(&bytes)?;
    Ok(FlowOpenResp { path: path.into(), node_count: diag.nodes.len(), diagram_json: diag.to_json() })
}

#[cfg(test)]
mod export_tests {
    use super::*;
    use crate::pick::{set_pick, Pick};
    use crate::testkit::{kit, Kit};
    use bh_config::model::MachineType;

    fn export(k: &Kit, format: &str, copies: usize) -> Result<ExportProgressSnapshot, String> {
        let dir = k.dir.join("out");
        let _ = std::fs::remove_dir_all(&dir);
        export_document(
            &k.state,
            ExportDocReq { format: format.into(), page_mode: "all".into(), range_spec: String::new(), active_page: 0, save_dir: dir.display().to_string(), file_name: "稿".into(), copies },
        )
    }

    fn note(k: &Kit, lines: usize) -> usize {
        let req: crate::NoteRenderReq = serde_json::from_value(json!({
            "pageWidthMm":100.0,"pageHeightMm":100.0,"leftGapMm":10.0,"rightGapMm":10.0,"topGapMm":10.0,"bottomGapMm":10.0,"lineNum":8,
            "fontSizePct":80.0,"spaceMm":1.0,"autoGp":false,"gpNum":0,"firstLineAlign":"LEFT","fonts":["t.gfont"],"chances":[20],
            "showGuides":false,"text":vec!["一二三"; lines].join("\n"),"activePage":0
        }))
        .unwrap();
        crate::render_note_tab(&k.state, req).unwrap();
        k.state.inner.lock().unwrap().last_pages_machine.len()
    }

    /// 图里有墨的横向范围（占图宽的几分之几）；没有墨就是 `None`。
    fn ink(path: &str) -> Option<(f32, f32)> {
        let im = image::open(path).unwrap().to_luma8();
        let xs = im.enumerate_pixels().filter(|p| p.2 .0[0] < 100).map(|p| p.0);
        let (a, b) = xs.fold((u32::MAX, 0), |(a, b), x| (a.min(x), b.max(x)));
        (a <= b).then(|| (a as f32 / im.width() as f32, b as f32 / im.width() as f32))
    }

    #[test]
    fn every_copy_exports_all_of_its_own_pages() {
        let k = kit("export_own_pages", MachineType::Grbl);
        let n = note(&k, 20);
        assert!(n >= 2, "{n}");
        // 第 1 份碰巧少排一页，后面几份有 n 页：一页都不能少
        {
            let mut i = k.state.inner.lock().unwrap();
            i.last_pages_machine.truncate(n - 1);
            i.last_pages_preview_mm.truncate(n - 1);
        }
        for f in ["gcode", "jpg"] {
            let r = export(&k, f, 3).unwrap();
            assert_eq!((r.done, r.total, r.written_files.len()), (3 * n - 1, 3 * n - 1, 3 * n - 1), "{f}");
        }
        // 反过来，第 1 份多一页：后面几份不报「是空的」
        note(&k, 20);
        {
            let mut i = k.state.inner.lock().unwrap();
            let (m, v) = (i.last_pages_machine[0].clone(), i.last_pages_preview_mm[0].clone());
            i.last_pages_machine.push(m);
            i.last_pages_preview_mm.push(v);
        }
        let r = export(&k, "gcode", 2).unwrap();
        assert_eq!(r.written_files.len(), 2 * n + 1);
        assert!(!r.status_text.contains("是空的"), "{}", r.status_text);
    }

    #[test]
    fn picked_part_is_what_the_picture_shows() {
        let k = kit("export_pick", MachineType::Grbl);
        k.line(vec![[0.0, 0.0], [30.0, 0.0]], 20.0, 50.0);
        k.line(vec![[0.0, 0.0], [30.0, 0.0]], 150.0, 50.0);
        let whole = export(&k, "jpg", 1).unwrap();
        let (a, b) = ink(&whole.written_files[0]).unwrap();
        assert!(a < 0.12 && b > 0.8, "{a} {b}");
        let w = k.state.inner.lock().unwrap().last_page_size_mm.0;
        let r = [w * 0.5, 0.0, w, 290.0];
        set_pick(&k.state, 0, Pick { rects: vec![r], els: vec![] }).unwrap();
        for copies in [1, 2] {
            let part = export(&k, "jpg", copies).unwrap();
            assert_eq!(part.written_files.len(), copies);
            for f in &part.written_files {
                let (a, b) = ink(f).unwrap();
                assert!(a > 0.6 && b > 0.8, "左边那条没框住，不该出现：{a} {b}");
            }
        }
        // 框在空白处：说没有内容，不存一张白图
        set_pick(&k.state, 0, Pick { rects: vec![[0.0, 200.0, 50.0, 250.0]], els: vec![] }).unwrap();
        assert!(export(&k, "jpg", 1).is_err());
    }

    #[test]
    fn copies_of_a_gcode_file_are_all_that_file() {
        let k = kit("export_ext", MachineType::Grbl);
        note(&k, 20);
        let f = k.dir.join("a.gcode");
        let raw = "G0 X10 Y10\nG1 X60 Y10\nG1 X60 Y40\n";
        std::fs::write(&f, raw).unwrap();
        crate::load_external_gcode(&k.state, f.display().to_string()).unwrap();
        let g = export(&k, "gcode", 3).unwrap();
        assert_eq!(g.written_files.len(), 3);
        for p in &g.written_files {
            assert_eq!(std::fs::read_to_string(p).unwrap(), raw);
        }
        let j = export(&k, "jpg", 3).unwrap();
        assert_eq!(j.written_files.len(), 3);
        let one = std::fs::read(&j.written_files[0]).unwrap();
        assert!(j.written_files.iter().all(|p| std::fs::read(p).unwrap() == one));
    }
}

#[cfg(test)]
mod bg_undo_tests {
    use crate::testkit::kit;
    use bh_config::model::MachineType;

    #[test]
    fn changing_or_clearing_the_background_can_be_undone() {
        let k = kit("bg_undo", MachineType::Grbl);
        k.line(vec![[0.0, 0.0], [30.0, 10.0]], 20.0, 20.0);
        let save = |name: &str, v: u8| {
            let p = k.dir.join(name);
            image::RgbImage::from_pixel(40, 60, image::Rgb([v; 3])).save(&p).unwrap();
            p.display().to_string()
        };
        let (a, b) = (save("a.png", 10), save("b.png", 200));
        let bg = || k.state.doc.lock().unwrap().template.bg_image.clone();
        let undo = || {
            crate::excel_undo(&k.state).unwrap();
        };
        crate::excel_load_bg_image(&k.state, a, None, None).unwrap();
        let first = bg();
        crate::excel_load_bg_image(&k.state, b, None, None).unwrap();
        assert_ne!(bg(), first);
        undo();
        assert_eq!(bg(), first, "换掉的那张回来");
        crate::excel_clear_bg_image(&k.state).unwrap();
        assert_eq!(bg(), None);
        undo();
        assert_eq!(bg(), first, "清掉的那张回来");
        assert_eq!(k.state.doc.lock().unwrap().template.items.len(), 1, "画布上的东西一直在");
    }

    /// 撤销里存着的旧底图加起来最多 100 兆：再多就丢最早的几步，最近的照样能撤。
    #[test]
    fn old_backgrounds_do_not_pile_up_without_limit() {
        let k = kit("bg_undo_cap", MachineType::Grbl);
        let mut doc = k.state.doc.lock().unwrap();
        for c in ["a", "b", "c", "d"] {
            doc.template.bg_image = Some(c.repeat(40 << 20));
            doc.push_undo_with_bg();
        }
        doc.template.bg_image = None;
        let mut back = Vec::new();
        while doc.undo() {
            back.extend(doc.template.bg_image.as_ref().map(|b| b[..1].to_string()));
        }
        assert_eq!(back, ["d", "c"]);
    }
}

#[cfg(test)]
mod font_tool_tests {
    #[test]
    fn each_font_keeps_its_own_list_of_missing_chars() {
        let dir = std::env::temp_dir().join(format!("bh_missing_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (font, miss) in [("甲.gfont", "一二"), ("乙.gfont", "三")] {
            let name = super::write_missing(&dir.join(font), &miss.chars().collect::<Vec<_>>()).unwrap();
            assert_eq!(name, format!("{}-缺失的字.txt", &font[..3]));
        }
        assert_eq!(std::fs::read_to_string(dir.join("甲-缺失的字.txt")).unwrap(), "一二");
        assert_eq!(std::fs::read_to_string(dir.join("乙-缺失的字.txt")).unwrap(), "三");
        assert_eq!(super::write_missing(&dir.join("丙.gfont"), &[]), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod open_file_tests {
    use super::{flow_from_file, tab_for_file};

    #[test]
    fn only_flow_files_open_as_flows() {
        assert!(flow_from_file(br#"{"items":[]}"#).is_err());
        assert!(flow_from_file(b"null").is_err());
        assert!(flow_from_file(br#"{"nodes":[],"links":[]}"#).is_ok());
        // GBK 存的「甲」
        let d = flow_from_file(b"{\"nodes\":[{\"id\":\"n1\",\"text\":\"\xBC\xD7\"}]}").unwrap();
        assert_eq!(d.nodes[0].text, "甲");
    }

    #[test]
    fn files_go_to_the_tab_that_reads_them() {
        assert_eq!(tab_for_file(r"D:\a\模板.JSON", 0), Ok(2));
        assert_eq!(tab_for_file("a.word", 5), Ok(1));
        assert_eq!(tab_for_file("a.svg", 2), Ok(8));
        assert_eq!(tab_for_file("a.dxf", 2), Ok(9));
        // 文字：笔记、方格页收文字就留在原页，别的页去文字页
        assert_eq!(tab_for_file("a.txt", 0), Ok(0));
        assert_eq!(tab_for_file("a.docx", 3), Ok(3));
        assert_eq!(tab_for_file("a.txt", 2), Ok(1));
        // 图片、PDF：画布页当底图、图像页就地处理，别的页去画布当底图
        assert_eq!(tab_for_file("a.png", 2), Ok(2));
        assert_eq!(tab_for_file("a.jpg", 10), Ok(10));
        assert_eq!(tab_for_file("a.pdf", 1), Ok(2));
        // G-code 哪页都能看
        assert_eq!(tab_for_file("a.nc", 7), Ok(7));
        assert!(tab_for_file("a.xlsx", 2).is_err());
        assert!(tab_for_file("a.exe", 2).is_err());
        assert!(tab_for_file("没有扩展名", 2).is_err());
    }
}

#[cfg(test)]
mod flow_file_tests {
    use super::*;

    #[test]
    fn with_ext_appends_only_when_missing() {
        assert_eq!(flow_with_ext(PathBuf::from("d/a"), "json"), PathBuf::from("d/a.json"));
        assert_eq!(flow_with_ext(PathBuf::from("d/a.JSON"), "json"), PathBuf::from("d/a.JSON"));
        assert_eq!(flow_with_ext(PathBuf::from("d/a.svg"), "png"), PathBuf::from("d/a.svg.png"));
        assert_eq!(flow_with_ext(PathBuf::from("d/流程.png"), "png"), PathBuf::from("d/流程.png"));
    }

    #[test]
    fn formats_match_java_filters() {
        assert_eq!(flow_file_format("json"), Some(("json", "流程图 JSON (*.json)")));
        assert_eq!(flow_file_format("svg").map(|f| f.0), Some("svg"));
        assert_eq!(flow_file_format("png").map(|f| f.0), Some("png"));
        assert!(flow_file_format("exe").is_none());
        assert!(flow_file_bytes("exe", "x").is_err());
    }

    /// 标准 Gson 存的文件（含 BOM、拐点、缺省字段、悬空连线）能读进来并清洗；保存结果再读回不变。
    #[test]
    fn json_roundtrip_is_java_compatible() {
        let java = "\u{feff}{\n  \"nodes\": [\n    {\"id\": \"n1\", \"shape\": \"round\", \"x\": 10.0, \"y\": 8.0, \"w\": 40.0, \"h\": 14.0, \"text\": \"开始\", \"right\": \"\", \"align\": 1},\n    {\"id\": \"n2\", \"shape\": \"diamond\", \"x\": 12.5, \"y\": 40.0, \"w\": 34.0, \"h\": 18.0}\n  ],\n  \"links\": [\n    {\"from\": \"n1\", \"to\": \"n2\", \"fromSide\": \"S\", \"toSide\": \"N\", \"label\": \"\", \"bends\": [[30.0, 30.0], [31.0, 33.0]]},\n    {\"from\": \"n1\", \"to\": \"n9\", \"fromSide\": \"S\", \"toSide\": \"N\"}\n  ]\n}";
        let saved = String::from_utf8(flow_file_bytes("json", java).unwrap()).unwrap();
        let d = flow_parse_json(&saved).unwrap();
        assert_eq!(d.nodes.len(), 2);
        assert_eq!(d.nodes[1].text, "");
        assert_eq!(d.nodes[1].align, 1);
        assert_eq!(d.links.len(), 1, "终点不存在的连线要丢掉");
        assert_eq!(d.links[0].bends, vec![[30.0, 30.0], [31.0, 33.0]]);
        // 字段名保持格式兼容（fromSide/toSide/bends），并且二次保存逐字节稳定
        assert!(saved.contains("\"fromSide\": \"S\"") && saved.contains("\"bends\""));
        assert_eq!(String::from_utf8(flow_file_bytes("json", &saved).unwrap()).unwrap(), saved);
    }

    #[test]
    fn bad_json_is_rejected() {
        assert!(flow_parse_json("{nodes:").is_err());
        assert!(flow_parse_json("[1,2]").is_err());
        assert!(flow_parse_json("{}").unwrap().nodes.is_empty());
    }

    #[test]
    fn png_data_url_is_decoded_and_checked() {
        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3];
        let b64 = base64::engine::general_purpose::STANDARD.encode(png);
        assert_eq!(flow_file_bytes("png", &format!("data:image/png;base64,{b64}")).unwrap(), png);
        assert_eq!(flow_file_bytes("png", &b64).unwrap(), png);
        let not_png = base64::engine::general_purpose::STANDARD.encode(b"hello");
        assert!(flow_file_bytes("png", &not_png).is_err());
        assert!(flow_file_bytes("png", "data:image/png;base64,@@@").is_err());
    }

    #[test]
    fn svg_must_look_like_svg() {
        let svg = "<?xml version=\"1.0\"?>\n<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>\n";
        assert_eq!(flow_file_bytes("svg", svg).unwrap(), svg.as_bytes());
        assert!(flow_file_bytes("svg", "").is_err());
        assert!(flow_file_bytes("svg", "hello").is_err());
    }
}
