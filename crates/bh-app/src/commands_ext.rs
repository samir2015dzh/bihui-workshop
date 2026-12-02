//! 第七节全部待做功能的桌面端 Tauri 命令与宿主桥接实现（按职责聚合并与 `main.rs` 共享 `SharedState`）。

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
use bh_image::{decode_raster_bytes, otsu_threshold_slider};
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
use tauri::{Manager, State};

use crate::porting_ext::{
    build_stream_trace_segs_with_ctx, collect_gcode_files_recursive, parse_page_ranges,
    StreamTraceContext, StreamTraceSeg,
};
use crate::serial_mgr::{now_ms, TelemetrySnapshot};
use crate::{
    build_active_page_gcode, build_gcode_params, build_init_state_resp, compute_stats,
    current_stream_trace_ctx, ensure_latest_machine_paths, merged_word_papers, mm2px,
    paths_to_polylines, png_bytes_to_thumb_data_url, px2mm, render_excel_snapshot,
    render_excel_snapshot_with_focus, ApiOpenSyncEvent, ExcelCanvasSnapshot,
    ExportProgressSnapshot, InitStateResp, MediaInfoResp, MediaSlot, MultiPagePreviewResp,
    SharedState,
};

// ==================== 7.7 隐藏为系统托盘 ====================

pub(crate) fn setup_system_tray(app: &tauri::App) {
    use tauri::menu::{Menu, MenuItem};
    use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    let Ok(show_item) = MenuItem::with_id(app, "tray_show", "显示主窗口", true, None::<&str>) else {
        return;
    };
    let Ok(quit_item) = MenuItem::with_id(app, "tray_quit", "退出笔绘工坊", true, None::<&str>) else {
        return;
    };
    let Ok(menu) = Menu::with_items(app, &[&show_item, &quit_item]) else {
        return;
    };

    let mut builder = TrayIconBuilder::with_id("main_tray")
        .tooltip("笔绘工坊")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app_handle, ev| match ev.id().as_ref() {
            "tray_show" => {
                if let Some(win) = app_handle.get_webview_window("main") {
                    let _ = win.show();
                    let _ = win.unminimize();
                    let _ = win.set_focus();
                }
            }
            "tray_quit" => {
                crate::save_window_state(app_handle);
                app_handle.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, ev| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
            | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } = ev
            {
                if let Some(win) = tray.app_handle().get_webview_window("main") {
                    let _ = win.show();
                    let _ = win.unminimize();
                    let _ = win.set_focus();
                }
            }
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }
    let _ = builder.build(app);
}

#[tauri::command]
pub(crate) fn hide_to_tray(app: tauri::AppHandle) -> Result<(), String> {
    let win = app
        .get_webview_window("main")
        .ok_or("未找到主窗口")?;
    win.hide().map_err(|e| format!("隐藏至托盘失败：{e}"))
}

// ==================== 7.7 本地接口 `/open` 桌面全页签宿主桥接 ====================

pub(crate) fn build_api_external_open_handler(shared: &SharedState) -> bh_api::ExternalOpenHandler {
    let inner_arc = shared.inner.clone();
    let doc_arc = shared.doc.clone();
    std::sync::Arc::new(move |req| {
        let path = Path::new(&req.path);
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        // 严格遵循全局规范锁序：`state.inner` -> `state.doc`，彻底杜绝与 Tauri 命令线程的 AB-BA 死锁
        let mut inner = inner_arc.lock().map_err(|_| "状态锁异常".to_string())?;
        let mut doc = doc_arc.lock().map_err(|_| "文档锁异常".to_string())?;
        let sdpi = inner.profile.settings.dpi.max(1);
        let max_sz = inner.profile.settings.max_image_size.max(512) as u32;

        // 外部 G-code 文件在任意页签均可打开预览
        if matches!(ext.as_str(), "gcode" | "gco" | "nc" | "tap") {
            let raw = std::fs::read_to_string(path).map_err(|e| format!("读取 G-code 失败：{e}"))?;
            let paths = crate::parse_external_gcode_with_profile(&raw, Some(&inner.profile));
            let stats = compute_stats(&paths, inner.profile.settings.feed_rate, inner.profile.settings.jog_speed);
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
            inner.last_pages_machine = vec![paths];
            inner.last_pages_preview_mm = vec![polylines];
            inner.last_page_size_mm = (pw, ph);
            inner.last_transform_size_mm = (pw, ph);
            inner.last_ext_shift = (shift_x, shift_y);
            doc.active_tab = req.active_tab;
            doc.bump_revision();
            inner.pending_api_open = Some(ApiOpenSyncEvent {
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
                    let raw_json = std::fs::read_to_string(path).map_err(|e| format!("读取 .word 失败：{e}"))?;
                    let d = inner.default_cfg.clone();
                    let Some(eng) = doc.engine.as_mut() else {
                        return Err("未加载字体目录".into());
                    };
                    let dpi = eng.canvas.dpi;
                    let mut rng = Rngs::with_seed(20261130);
                    let mut ctx = Ctx { fonts: &mut eng.fonts, rng: &mut rng, fs: &eng.fs, dpi };
                    let mut wdoc = WordDoc::from_word_json(&mut ctx, &raw_json, &d)?;
                    if req.process {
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
                    inner.word_doc = Some(wdoc);
                    doc.active_tab = 1;
                    doc.bump_revision();
                    inner.pending_api_open = Some(ApiOpenSyncEvent {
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
                if ext == "json" {
                    let text = std::fs::read_to_string(path).map_err(|e| format!("读取模板失败：{e}"))?;
                    let tpl: Template = serde_json::from_str(&text).map_err(|e| format!("模板 JSON 错误：{e}"))?;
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
                    let mut norm = Vec::with_capacity(tpl.items.len());
                    for el in tpl.items {
                        norm.push(doc.normalize_element(el)?);
                    }
                    doc.push_undo();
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
                        .map_err(|e| e.to_string())?
                        .png_bytes
                    } else {
                        let dyn_img = image::load_from_memory(&bytes).map_err(|e| format!("解码图片失败：{e}"))?;
                        let mut buf = std::io::Cursor::new(Vec::new());
                        dyn_img.write_to(&mut buf, image::ImageFormat::Png).map_err(|e| e.to_string())?;
                        buf.into_inner()
                    };
                    doc.template.bg_image = Some(base64::engine::general_purpose::STANDARD.encode(&png_bytes));
                }
                doc.active_tab = 2;
                doc.bump_revision();
                inner.pending_api_open = Some(ApiOpenSyncEvent {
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
                let bytes = std::fs::read(path).map_err(|e| format!("读取图像文件失败：{e}"))?;
                let slot = if bytes.starts_with(b"%PDF-") {
                    let p_idx = req.page.unwrap_or(0);
                    let r_dpi = req.dpi.unwrap_or(200.0);
                    let rendered = render_pdf_page(&bytes, p_idx, r_dpi, sdpi, max_sz).map_err(|e| e.to_string())?;
                    let preview_data_url = png_bytes_to_thumb_data_url(&rendered.png_bytes).unwrap_or_else(|_| {
                        format!(
                            "data:image/png;base64,{}",
                            base64::engine::general_purpose::STANDARD.encode(&rendered.png_bytes)
                        )
                    });
                    MediaSlot {
                        path: req.path.clone(),
                        is_pdf: true,
                        pdf_page_count: rendered.page_count,
                        pdf_page_index: rendered.page_index,
                        pdf_dpi: rendered.render_dpi,
                        canvas: rendered.canvas,
                        internal_scale: rendered.internal_scale,
                        preview_data_url,
                    }
                } else {
                    let mut canvas = decode_raster_bytes(&bytes, max_sz).map_err(|e| e.to_string())?;
                    let iscale = canvas.downsample_scale;
                    canvas.downsample_scale = 1.0;
                    let preview_data_url = png_bytes_to_thumb_data_url(&bytes)?;
                    MediaSlot {
                        path: req.path.clone(),
                        is_pdf: false,
                        pdf_page_count: 1,
                        pdf_page_index: 0,
                        pdf_dpi: 200.0,
                        canvas,
                        internal_scale: iscale,
                        preview_data_url,
                    }
                };
                let media_resp = MediaInfoResp {
                    path: slot.path.clone(),
                    is_pdf: slot.is_pdf,
                    pdf_page_count: slot.pdf_page_count,
                    pdf_page_index: slot.pdf_page_index,
                    pdf_dpi: slot.pdf_dpi,
                    width_px: slot.canvas.width,
                    height_px: slot.canvas.height,
                    width_mm: px2mm(slot.canvas.width as f32 * slot.internal_scale, sdpi),
                    height_mm: px2mm(slot.canvas.height as f32 * slot.internal_scale, sdpi),
                    preview_data_url: slot.preview_data_url.clone(),
                };
                inner.media = Some(slot);
                doc.active_tab = req.active_tab;
                doc.bump_revision();
                inner.pending_api_open = Some(ApiOpenSyncEvent {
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

#[tauri::command]
pub(crate) fn excel_new_template(state: State<'_, SharedState>) -> Result<ExcelCanvasSnapshot, String> {
    {
        let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        if !doc.template.items.is_empty() {
            doc.push_undo();
        }
        doc.template.items.clear();
        doc.template.bg_image = None;
        doc.template.bg_alpha = None;
        doc.bump_revision();
    }
    // 不删自动保存副本：误点新建时还能从备份找回；空白页也不会覆盖它
    render_excel_snapshot(&state)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PdfInspectResp {
    pub(crate) path: String,
    pub(crate) page_count: usize,
    pub(crate) page_index: usize,
    pub(crate) dpi: f32,
    pub(crate) width_px: usize,
    pub(crate) height_px: usize,
    pub(crate) preview_data_url: String,
}

#[tauri::command]
pub(crate) fn inspect_pdf_file(
    state: State<'_, SharedState>,
    path: String,
    pdf_page: Option<usize>,
    pdf_dpi: Option<f32>,
) -> Result<PdfInspectResp, String> {
    let bytes = std::fs::read(&path).map_err(|e| format!("读取 PDF 失败：{e}"))?;
    let (sdpi, max_sz) = state
        .inner
        .lock()
        .map(|i| (i.profile.settings.dpi.max(1), i.profile.settings.max_image_size.max(512) as u32))
        .unwrap_or((96, 4000));
    let rendered = render_pdf_page(
        &bytes,
        pdf_page.unwrap_or(0),
        pdf_dpi.unwrap_or(200.0),
        sdpi,
        max_sz,
    )
    .map_err(|e| e.to_string())?;
    let preview_data_url = png_bytes_to_thumb_data_url(&rendered.png_bytes).unwrap_or_else(|_| {
        format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&rendered.png_bytes)
        )
    });
    Ok(PdfInspectResp {
        path,
        page_count: rendered.page_count,
        page_index: rendered.page_index,
        dpi: rendered.render_dpi,
        width_px: rendered.canvas.width,
        height_px: rendered.canvas.height,
        preview_data_url,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpdateSheetCellReq {
    pub(crate) id: usize,
    pub(crate) col: usize,
    pub(crate) row: usize,
    pub(crate) text: String,
    pub(crate) font_size_mm: f32,
    pub(crate) space_mm: f32,
    pub(crate) line_gap_offset_mm: f32,
    pub(crate) rotation_deg: f32,
    pub(crate) content_align: String,
    pub(crate) align_offset_x: f32,
    pub(crate) align_offset_x_max: f32,
    pub(crate) align_offset_y: f32,
    pub(crate) align_offset_y_max: f32,
    pub(crate) fonts: Vec<String>,
    pub(crate) chances: Vec<i32>,
    pub(crate) apply_to_col: bool,
    pub(crate) apply_to_row: bool,
}

/// 「编辑当前格」：
/// - 文字只修改 `(row, col)` 一格（若启用了分页 `allData`，同步写回对应全局行）；
/// - 勾选 `apply_to_col` / `apply_to_row` 时，仅将单格 `PageInfo` 格式克隆到整列 / 整行，绝不覆盖其他格文字。
#[tauri::command]
pub(crate) fn excel_update_sheet_cell(
    state: State<'_, SharedState>,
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
    render_excel_snapshot_with_focus(&state, Some(req.id))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecognizedSheetResp {
    pub(crate) x_mm: f32,
    pub(crate) y_mm: f32,
    pub(crate) cols: usize,
    pub(crate) rows: usize,
    pub(crate) col_widths_px: Vec<f32>,
    pub(crate) row_heights_px: Vec<f32>,
    pub(crate) merges: Vec<CellMergeRange>,
}

fn decode_current_bg_bytes(doc: &bh_api::Doc) -> Result<Vec<u8>, String> {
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

#[tauri::command]
pub(crate) fn excel_recognize_sheet_from_bg(
    state: State<'_, SharedState>,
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
#[tauri::command]
pub(crate) fn excel_auto_align_sheet(
    state: State<'_, SharedState>,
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
        doc.template.items[id] = norm;
    }
    render_excel_snapshot_with_focus(&state, Some(id))
}

/// 右侧属性检查器直接修改文字框或表格元素的字体与多字体权重。
#[tauri::command]
pub(crate) fn excel_set_element_fonts(
    state: State<'_, SharedState>,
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
                doc.template.items[id] = norm;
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
                doc.template.items[id] = norm;
            }
            _ => return Err("当前元素不支持直接切换手写字体".into()),
        }
    }
    render_excel_snapshot_with_focus(&state, Some(id))
}

// ==================== 7.6 字体导入删除、全局选择持久化与缺字明细 ====================

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MissingCharsResp {
    pub(crate) common_missing: String,
    pub(crate) per_font: Vec<(String, String)>,
    pub(crate) broken_fonts: Vec<String>,
    pub(crate) clipboard_text: String,
}

#[tauri::command]
pub(crate) fn inspect_missing_text_chars(
    state: State<'_, SharedState>,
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
pub(crate) struct FontManageResp {
    pub(crate) fonts: Vec<String>,
    pub(crate) imported: usize,
    pub(crate) skipped_conflicts: Vec<String>,
}

pub(crate) fn reload_engine_fonts(state: &SharedState) -> Result<Vec<String>, String> {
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

#[tauri::command]
pub(crate) fn import_gfont_files(
    state: State<'_, SharedState>,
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
    for raw in &paths {
        let src = Path::new(raw);
        let Some(fname) = src.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !fname.to_ascii_lowercase().ends_with(".gfont") {
            return Err(format!("文件 {fname} 不是 .gfont 字体格式"));
        }
        // 校验字体头可正常解密/读取，防止拷入损坏文件
        bh_gfont::GFont::read_header_and_previews(src, 1)
            .map_err(|e| format!("字体文件“{fname}”已损坏或格式不支持：{e}"))?;
        let dst = dest_dir.join(fname);
        if dst.exists() && !overwrite {
            skipped_conflicts.push(fname.to_string());
            continue;
        }
        if src != dst {
            std::fs::copy(src, &dst).map_err(|e| format!("复制 {fname} 失败：{e}"))?;
        }
        imported += 1;
    }
    let fonts = reload_engine_fonts(&state)?;
    Ok(FontManageResp {
        fonts,
        imported,
        skipped_conflicts,
    })
}

#[tauri::command]
pub(crate) fn delete_gfont_file(
    state: State<'_, SharedState>,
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
        eng.fonts
            .file_paths()
            .iter()
            .find(|p| p.file_name().and_then(|n| n.to_str()) == Some(clean_name.as_str()))
            .cloned()
            .ok_or_else(|| format!("未找到字体文件：{clean_name}"))?
    };
    std::fs::remove_file(&target_path).map_err(|e| format!("删除字体文件失败：{e}"))?;
    let fonts = reload_engine_fonts(&state)?;
    Ok(FontManageResp {
        fonts,
        imported: 0,
        skipped_conflicts: Vec::new(),
    })
}

#[tauri::command]
pub(crate) fn save_fonts_dialog_data(
    state: State<'_, SharedState>,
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
pub(crate) enum WordEditAction {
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
    },
    RerollRandom {
        active_page: usize,
        cursor: usize,
        sel_start: usize,
        sel_end: usize,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WordCanvasResp {
    pub(crate) preview: MultiPagePreviewResp,
    pub(crate) page_geom: Option<WordPageGeomMm>,
    pub(crate) selection_style: WordSelectionStyle,
    pub(crate) plain_text: String,
    pub(crate) active_page: usize,
    pub(crate) cursor: usize,
    pub(crate) sel_start: usize,
    pub(crate) sel_end: usize,
}

#[tauri::command]
pub(crate) fn word_apply_action(
    state: State<'_, SharedState>,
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

    let mut rng = Rngs::with_seed(20261130);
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
    let wdoc = inner.word_doc.as_mut().unwrap();

    let (mut active_page, cursor, sel_start, sel_end);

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
            let mut ins_at = pos.min(wdoc.chars.len());
            if ss < se {
                let s = ss.min(wdoc.chars.len());
                let e = se.min(wdoc.chars.len());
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
            let mut ins_at = pos.min(wdoc.chars.len());
            if ss < se {
                let s = ss.min(wdoc.chars.len());
                let e = se.min(wdoc.chars.len());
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
                let s = ss.min(wdoc.chars.len());
                let e = se.min(wdoc.chars.len());
                wdoc.delete_range(&mut ctx, s, e);
                cursor = s;
            } else if cur > 0 && !wdoc.chars.is_empty() {
                let del_idx = (cur - 1).min(wdoc.chars.len() - 1);
                wdoc.delete_range(&mut ctx, del_idx, del_idx + 1);
                cursor = del_idx;
            } else {
                cursor = 0;
            }
            sel_start = cursor;
            sel_end = cursor;
            active_page = wdoc.page_of_char(cursor.saturating_sub(1));
        }
        WordEditAction::DeleteRange { start, end } => {
            let s = start.min(wdoc.chars.len());
            let e = end.min(wdoc.chars.len());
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
        } => {
            active_page = ap;
            let len = wdoc.chars.len();
            let c0 = cur.min(len);
            // 翻页后光标不在这一页：照 移到该页第一个字，免得打字插到别的页。
            // 光标槽位在某页的字前或页末最后一个字后，都算在这一页
            let n_pages = wdoc.page_count().max(1);
            let on_page = |c: usize| {
                (c < len && wdoc.page_of_char(c) == ap) || (c > 0 && wdoc.page_of_char((c - 1).min(len - 1)) == ap)
            };
            if len > 0 && ap < n_pages && !on_page(c0) {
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
    }

    let n_pages = wdoc.page_count().max(1);
    active_page = active_page.min(n_pages - 1);
    let mut out_canvas = eng.canvas.clone();
    out_canvas.angle = out_angle;
    let is_ebb = profile.machine.kind == Some(MachineType::Ebb);
    let all_machine = wdoc.all_machine_paths_for(&out_canvas, is_ebb);
    let pages_polylines_mm: Vec<Vec<Vec<[f32; 2]>>> = (0..n_pages)
        .map(|i| {
            paths_to_polylines(&wdoc.page_paths_px(i))
                .into_iter()
                .map(|seg| seg.into_iter().map(|[x, y]| [px2mm(x, dpi), px2mm(y, dpi)]).collect())
                .collect()
        })
        .collect();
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
    let stats = compute_stats(
        all_machine.get(active_page).map_or(&[], Vec::as_slice),
        profile.settings.feed_rate,
        profile.settings.jog_speed,
    );

    inner.last_pages_machine = if all_machine.is_empty() {
        vec![Vec::new()]
    } else {
        all_machine
    };
    inner.last_pages_preview_mm = pages_polylines_mm.clone();
    inner.last_page_size_mm = (pw, ph);
    inner.last_transform_size_mm = (pw, ph);
    inner.last_ext_shift = (0.0, 0.0);
    inner.last_active_frontend_mode = 1;
    inner.last_sort_paths = false;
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
    })
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub(crate) enum WordPaperOp {
    List,
    Upsert { paper: PageInfo },
    Delete { name: String },
}

#[tauri::command]
pub(crate) fn word_manage_paper(
    state: State<'_, SharedState>,
    op: WordPaperOp,
) -> Result<Vec<PageInfo>, String> {
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let d = inner.default_cfg.clone();
    let mut custom = inner.profile.word_data.pages(&d).unwrap_or_default();
    match op {
        WordPaperOp::List => {}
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
pub(crate) enum NoteTemplateOp {
    List,
    Upsert { template: PageInfo },
    Delete { name: String },
}

#[tauri::command]
pub(crate) fn note_manage_template(
    state: State<'_, SharedState>,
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
pub(crate) enum GridTemplateOp {
    List,
    Upsert { template: Box<GridTemplate> },
    Delete { name: String },
}

#[tauri::command]
pub(crate) fn grid_manage_template(
    state: State<'_, SharedState>,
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

#[tauri::command]
pub(crate) fn save_word_content_format(
    state: State<'_, SharedState>,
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

#[tauri::command]
pub(crate) fn image_auto_threshold(state: State<'_, SharedState>) -> Result<i32, String> {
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
pub(crate) struct ExportDocReq {
    /// `"gcode"` 或 `"jpg"`。
    pub(crate) format: String,
    /// `"current"` / `"all"` / `"custom"`。
    pub(crate) page_mode: String,
    pub(crate) range_spec: String,
    pub(crate) active_page: usize,
    pub(crate) save_dir: String,
    pub(crate) file_name: String,
    pub(crate) copies: usize,
}

type RerolledPages = (Vec<Vec<GcodePath>>, Vec<Vec<Vec<[f32; 2]>>>);

fn reroll_copy_pages(
    state: &SharedState,
    seed: i64,
    is_jpg: bool,
) -> Result<RerolledPages, String> {
    let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let mode = inner.last_active_frontend_mode;
    let profile = inner.profile.clone();
    let d = inner.default_cfg.clone();
    let note_req = inner.last_note_req.clone();
    let grid_req = inner.last_grid_req.clone();
    let wdoc_copy = if mode == 1 { inner.word_doc.clone() } else { None };
    let base_machine = inner.last_pages_machine.clone();
    let base_preview = inner.last_pages_preview_mm.clone();
    let out_angle = inner.output_angle(mode);
    drop(inner);

    let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
    let template_items = if mode == 2 {
        doc.template.items.clone()
    } else {
        Vec::new()
    };
    let template_origin = crate::template_origin_offset_px(&doc.template);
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
            pi.font_size = req.font_size_pct.clamp(20.0, 200.0);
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
                charset: Some("GBK".into()),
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
                        ElementKind::Formula => Some(bh_layout::page::load_formula(&ctx, el)),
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
            pi.font_size = req.font_size_pct.clamp(20.0, 200.0);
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
                charset: Some("GBK".into()),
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
            let (prepared, lo) = prepare_grid_content(&cleaned, &fmt, tpl.f);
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

fn run_export_document_blocking(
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
                inner.last_pages_machine.clone(),
                inner.last_pages_preview_mm.clone(),
                inner.last_guide_polylines_mm.clone(),
                inner.last_page_size_mm,
                inner.last_sort_paths,
                inner.last_dot_points.clone(),
                inner.external_gcode.clone(),
            )
        };

        let selected_pages: Vec<usize> = match req.page_mode.as_str() {
            "all" => (0..total_pages).collect(),
            "custom" => parse_page_ranges(&req.range_spec, total_pages)?,
            _ => vec![req.active_page.min(total_pages - 1)],
        };

        let total_tasks = req.copies * selected_pages.len();
        cancel_flag.store(false, Ordering::SeqCst);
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

        for copy_idx in 0..req.copies {
            if cancel_flag.load(Ordering::SeqCst) {
                cancelled = true;
                break;
            }
            let (cur_machine, cur_preview) = if copy_idx == 0 {
                (base_machine.clone(), base_preview.clone())
            } else {
                let seed = now_ms() ^ ((copy_idx as i64 + 1).wrapping_mul(0x517C_C1B7_2722_0A95));
                reroll_copy_pages(state, seed, is_jpg)?
            };

            let target_dir = if use_subdir {
                let sub = root_dir.join(format!("{clean_name}{}", copy_idx + 1));
                std::fs::create_dir_all(&sub).map_err(|e| format!("创建子文件夹失败：{e}"))?;
                sub
            } else {
                root_dir.clone()
            };

            for (pi_in_copy, &page_idx) in selected_pages.iter().enumerate() {
                if cancel_flag.load(Ordering::SeqCst) {
                    cancelled = true;
                    break;
                }
                // 文件名始终是「文件名 + 页号」，只有放根目录还是子目录看总数
                let out_file = target_dir.join(format!("{clean_name}{}.{ext}", page_idx + 1));

                if is_jpg {
                    let polys = cur_preview.get(page_idx).map(Vec::as_slice).unwrap_or(&[]);
                    let jpg_bytes = bh_image::render_polylines_with_guides_to_jpeg(
                        polys,
                        &base_guides,
                        page_size_mm.0,
                        page_size_mm.1,
                        dpi,
                        [0, 0, 0],
                        [196, 202, 212],
                        92,
                    )
                    .map_err(|e| format!("渲染导出图片失败：{e}"))?;
                    std::fs::write(&out_file, jpg_bytes)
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
                    std::fs::write(&out_file, gc)
                        .map_err(|e| format!("写入 G-code {} 失败：{e}", out_file.display()))?;
                }

                written.push(out_file.display().to_string());
                done += 1;
                if let Ok(mut pg) = prog_arc.lock() {
                    pg.done = done;
                    pg.status_text = format!(
                        "正在导出……{}/{}份，{}/{}页",
                        copy_idx + 1,
                        req.copies,
                        pi_in_copy + 1,
                        selected_pages.len()
                    );
                    pg.written_files = written.clone();
                }
            }
        }

        let final_snap = ExportProgressSnapshot {
            running: false,
            done,
            total: total_tasks,
            status_text: if cancelled {
                format!("已取消导出（已完成 {done} 个文件）")
            } else {
                format!("导出完成，共生成 {} 个文件", written.len())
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

#[tauri::command]
pub(crate) async fn export_document(
    state: State<'_, SharedState>,
    req: ExportDocReq,
) -> Result<ExportProgressSnapshot, String> {
    {
        let pg = state.export_progress.lock().map_err(|_| "进度锁异常")?;
        if pg.running {
            return Err("当前已有导出任务正在进行，请等待完成或先点击取消".into());
        }
    }
    let shared = (*state).clone();
    tauri::async_runtime::spawn_blocking(move || run_export_document_blocking(&shared, req))
        .await
        .map_err(|e| format!("导出任务执行异常：{e}"))?
}

#[tauri::command]
pub(crate) fn get_export_progress(state: State<'_, SharedState>) -> Result<ExportProgressSnapshot, String> {
    let snap = state.export_progress.lock().map_err(|_| "进度锁异常")?.clone();
    Ok(snap)
}

#[tauri::command]
pub(crate) fn cancel_export(state: State<'_, SharedState>) -> Result<(), String> {
    state.export_cancel.store(true, Ordering::SeqCst);
    Ok(())
}

// ==================== 7.5 实时书写画布上色、路径查看器、写字队列与计划关机 ====================

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ActiveStreamTraceResp {
    pub(crate) run_id: u64,
    pub(crate) is_preview: bool,
    pub(crate) page_width_mm: f32,
    pub(crate) page_height_mm: f32,
    pub(crate) max_x_mm: f32,
    pub(crate) max_y_mm: f32,
    pub(crate) node_count: usize,
    pub(crate) segs: Vec<StreamTraceSeg>,
}

#[tauri::command]
pub(crate) fn get_active_stream_trace(
    state: State<'_, SharedState>,
    preview_page: Option<usize>,
) -> Result<ActiveStreamTraceResp, String> {
    let (mut run_id, mut gcode, active_tc) = {
        let ser = state.serial.lock().map_err(|_| "串口锁异常")?;
        (ser.stream_run_id, ser.active_stream_gcode.clone(), ser.active_trace_ctx)
    };
    let mut is_preview = false;
    if gcode.is_empty() {
        if let Some(pg_req) = preview_page {
            // 未开始书写时亦可在路径查看器离线预览当前页或外部 G-code 刀路
            ensure_latest_machine_paths(&state);
            let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
            let (gs, dialect) = build_gcode_params(&inner.profile);
            if let Some((_, ref raw_gc)) = inner.external_gcode {
                gcode = raw_gc.clone();
            } else if let Some((ref pts, dwell)) = inner.last_dot_points {
                gcode = bh_image::dot::generate_dot_gcode_for_dialect(pts, dwell, &gs, &dialect);
            } else if !inner.last_pages_machine.is_empty() {
                let pg = pg_req.min(inner.last_pages_machine.len().saturating_sub(1));
                let paths = &inner.last_pages_machine[pg];
                if !paths.is_empty() {
                    gcode = generate(
                        paths,
                        GcodeOpts { near_dst: inner.profile.settings.near_dst, sort: inner.last_sort_paths },
                        &gs,
                        &dialect,
                    );
                }
            }
            if !gcode.is_empty() {
                is_preview = true;
                run_id = 0;
            }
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
pub(crate) enum QueueActionCmd {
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

#[tauri::command]
pub(crate) fn queue_action(
    state: State<'_, SharedState>,
    action: QueueActionCmd,
) -> Result<TelemetrySnapshot, String> {
    match action {
        QueueActionCmd::AddCurrent { active_page, copies } => {
            ensure_latest_machine_paths(&state);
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
            ensure_latest_machine_paths(&state);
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
            ensure_latest_machine_paths(&state);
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
            for fp in files {
                if let Ok(raw) = std::fs::read_to_string(&fp) {
                    if !raw.trim().is_empty() {
                        let label = fp
                            .file_name()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_else(|| fp.display().to_string());
                        let paths = crate::parse_external_gcode_with_profile(&raw, Some(&profile));
                        let st = compute_stats(&paths, profile.settings.feed_rate, profile.settings.jog_speed);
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
            let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
            ser.queue_add_items_with_ctx(items);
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
            let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
            ser.queue_start()?;
            Ok(ser.snapshot())
        }
        QueueActionCmd::ContinueAfterPaperChange => {
            let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
            ser.queue_continue_after_paper_change()?;
            Ok(ser.snapshot())
        }
    }
}

#[tauri::command]
pub(crate) fn serial_clear_console(state: State<'_, SharedState>) -> Result<TelemetrySnapshot, String> {
    let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
    ser.clear_console();
    Ok(ser.snapshot())
}

/// 计划任务「执行完成后关闭电脑」：`shutdown -s -f -t 10`（测试编译期禁用）。
#[tauri::command]
pub(crate) fn execute_system_shutdown() -> Result<(), String> {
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

#[tauri::command]
pub(crate) fn cancel_system_shutdown() -> Result<(), String> {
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

#[tauri::command]
pub(crate) fn export_settings_zip(
    state: State<'_, SharedState>,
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

#[tauri::command]
pub(crate) fn import_settings_zip(
    state: State<'_, SharedState>,
    path: String,
) -> Result<InitStateResp, String> {
    crate::ensure_machine_idle(&state, "导入软件设置")?;
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let cdir = inner
        .config_dir
        .clone()
        .ok_or("未找到用户配置目录 ~/.bihui-workshop")?;
    cdir.import_zip(Path::new(&path)).map_err(|e| e.to_string())?;
    let d = inner.default_cfg.clone();
    let mut machines = cdir.machines(&d).unwrap_or_default();
    let mut profile = cdir
        .load_active(&d, None)
        .unwrap_or_else(|_| MachineProfileConfig::defaults(&d, inner.profile.machine.clone()));
    profile.controller.auto_shutdown = false;
    if machines.is_empty() {
        machines.push(profile.machine.clone());
    }
    inner.machines = machines;
    inner.profile = profile.clone();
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
    Ok(build_init_state_resp(&mut inner))
}

#[tauri::command]
pub(crate) fn save_tab_state(
    state: State<'_, SharedState>,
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
pub(crate) struct ShpMetaResp {
    pub(crate) is_bigfont: bool,
    pub(crate) default_name: String,
    pub(crate) default_author: String,
    pub(crate) width_metric: i32,
    pub(crate) height_metric: i32,
    pub(crate) block_count: usize,
}

#[tauri::command]
pub(crate) fn font_tool_inspect_shp(path: String) -> Result<ShpMetaResp, String> {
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
pub(crate) struct GuiShpImportReq {
    pub(crate) shp_path: String,
    pub(crate) output_path: Option<String>,
    pub(crate) font_name: String,
    pub(crate) author: String,
    pub(crate) description: String,
    pub(crate) baseline_slider: i32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GuiShpImportResp {
    pub(crate) output_path: String,
    pub(crate) glyph_count: usize,
    pub(crate) missing_count: usize,
}

#[tauri::command]
pub(crate) fn font_tool_shp_to_gfont(req: GuiShpImportReq) -> Result<GuiShpImportResp, String> {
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
    std::fs::write(&out_path, &res.gfont_bytes).map_err(|e| format!("写出 .gfont 失败：{e}"))?;
    if !res.missing_chars.is_empty() {
        if let Some(parent) = out_path.parent() {
            let miss: String = res.missing_chars.iter().collect();
            let _ = std::fs::write(parent.join("缺失的字.txt"), miss);
        }
    }
    Ok(GuiShpImportResp {
        output_path: out_path.display().to_string(),
        glyph_count: res.glyph_count,
        missing_count: res.missing_chars.len(),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GuiShpExportReq {
    pub(crate) gfont_path: String,
    pub(crate) output_path: Option<String>,
    pub(crate) target_size: i32,
    pub(crate) baseline_slider: i32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GuiShpExportResp {
    pub(crate) output_path: String,
    pub(crate) exported_count: usize,
    pub(crate) skipped_count: usize,
}

#[tauri::command]
pub(crate) fn font_tool_gfont_to_shp(req: GuiShpExportReq) -> Result<GuiShpExportResp, String> {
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
    std::fs::write(&out_path, &res.shp_bytes).map_err(|e| format!("写出 .shp 失败：{e}"))?;
    Ok(GuiShpExportResp {
        output_path: out_path.display().to_string(),
        exported_count: res.exported_count,
        skipped_count: res.skipped_non_gbk.len(),
    })
}

#[tauri::command]
pub(crate) fn font_tool_upgrade_old(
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
    std::fs::write(&out_path, &v5).map_err(|e| format!("写出升级字体失败：{e}"))?;
    Ok(out_path.display().to_string())
}

// ==================== 流程图编辑器：保存/打开 JSON、导出 SVG/PNG ====================

/// 三种落盘格式：扩展名 + 文件过滤说明（与 `FileNameExtensionFilter` 文案一致）。
fn flow_file_format(kind: &str) -> Option<(&'static str, &'static str)> {
    match kind {
        "json" => Some(("json", "流程图 JSON (*.json)")),
        "svg" => Some(("svg", "SVG 图形 (*.svg)")),
        "png" => Some(("png", "PNG 图片 (*.png)")),
        _ => None,
    }
}

/// 保存时文件名不以 `.ext` 结尾（不分大小写）就补上，`a.JSON` 原样保留。
fn flow_with_ext(path: PathBuf, ext: &str) -> PathBuf {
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
fn flow_parse_json(text: &str) -> Result<bh_layout::flow::Diagram, String> {
    let t = text.trim_start_matches('\u{feff}');
    let v: Value = serde_json::from_str(t).map_err(|e| format!("不是有效的 JSON：{e}"))?;
    if !(v.is_object() || v.is_null()) {
        return Err("不是流程图 JSON（顶层应为含 nodes/links 的对象）".into());
    }
    Ok(bh_layout::flow::Diagram::from_json(t))
}

/// 前端给的内容 → 要写盘的字节：JSON 先清洗再按标准Gson 同款缩进格式化，SVG 原样 UTF-8，
/// PNG 是 `canvas.toDataURL("image/png")` 的 base64（可带 `data:` 前缀），解码后校验 PNG 文件头。
fn flow_file_bytes(kind: &str, content: &str) -> Result<Vec<u8>, String> {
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
#[tauri::command]
pub(crate) fn flow_save_file(kind: String, content: String) -> Result<Option<String>, String> {
    let (ext, desc) = flow_file_format(&kind).ok_or_else(|| format!("不支持的流程图文件格式：{kind}"))?;
    // 先把内容转好再弹窗：内容有问题时不让用户白选一次路径
    let bytes = flow_file_bytes(&kind, &content)?;
    let Some(picked) = rfd::FileDialog::new()
        .set_title("导出 / 保存为")
        .set_file_name(format!("diagram.{ext}"))
        .add_filter(desc, &[ext])
        .save_file()
    else {
        return Ok(None);
    };
    let path = flow_with_ext(picked, ext);
    std::fs::write(&path, bytes).map_err(|e| format!("写入文件失败：{e}"))?;
    Ok(Some(path.display().to_string()))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FlowOpenResp {
    path: String,
    /// 清洗后的流程图 JSON（与 `Diagram::to_json` 同格式）
    diagram_json: String,
    node_count: usize,
}

/// 弹「打开流程图」对话框读 JSON。取消返回 `None`。
#[tauri::command]
pub(crate) fn flow_open_file() -> Result<Option<FlowOpenResp>, String> {
    let Some(picked) = rfd::FileDialog::new()
        .set_title("打开流程图")
        .add_filter("流程图 JSON (*.json)", &["json"])
        .pick_file()
    else {
        return Ok(None);
    };
    let bytes = std::fs::read(&picked).map_err(|e| format!("读取文件失败：{e}"))?;
    let diag = flow_parse_json(&String::from_utf8_lossy(&bytes))?;
    Ok(Some(FlowOpenResp {
        path: picked.display().to_string(),
        node_count: diag.nodes.len(),
        diagram_json: diag.to_json(),
    }))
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
