#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autosave;
mod commands_ext;
mod errlog;
mod porting_ext;
mod serial_mgr;

pub(crate) use commands_ext::*;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use bh_config::model::{
    GrblType, GridTemplate, LineAlign, MachineData, MachineType, MarlinType, PageInfo, Position,
    WordContentFormat,
};
use bh_config::template::{Element, ElementKind, Template};
use bh_config::{ConfigDir, DefaultConfig, MachineProfileConfig};
use bh_dxf::{dxf_tab_paths, svg_paths_to_gcode, DxfEncoding, Options as DxfOpts};
use bh_excel::import::{import_sheet_with_options, ImportedSheet};
use bh_excel::model::Range as ExcelRange;
use bh_gcode::{generate, Dialect as GcodeDialect, GenSettings, Options as GcodeOpts, Path as GcodePath, LINE, MOVE};
use bh_gfont::derived::ALL_DERIVED_CHARS;
use bh_image::dot::{dot_machine_points_mm, generate_dot_gcode_for_dialect};
use bh_image::pdf::render_pdf_page;
use bh_image::{
    decode_raster_bytes, screen_paths_to_ebb,
    ImageModeConfig, RasterCanvas, TransformOpts,
};
use bh_layout::flow::Diagram;
use bh_layout::grid::{layout_grid_all_with_row_offsets, prepare_grid_content};
use bh_layout::layout::Ctx;
use bh_layout::note::{default_note_page_info, layout_note_all};
use bh_layout::page::{load_flow, load_formula, load_text, load_vector, page_paths, page_paths_ebb, Canvas};
use bh_layout::sheet::{batch_export_sheets, import_sizes, load_sheet};
use bh_layout::textbox::TextBox;
use bh_layout::word::{ParagraphIndent, WordDoc, WordLineAlign};
use bh_layout::{FontLib, Rngs};
use bh_serial::{EbbSettings, GrblPenType, GrblSettings, MarlinPenType, MarlinSettings};
use bh_svg::{to_generator_paths, Axes as SvgAxes, FontLibrary, Options as SvgOpts, Origin as SvgOrigin};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use serial_mgr::{now_ms, FwParamsSnapshot, SdSnapshot, SerialManager, TelemetrySnapshot, MOCK_PORT_LABEL};
use tauri::State;

pub(crate) fn px2mm(px: f32, dpi: i32) -> f32 {
    px / dpi.max(1) as f32 * 25.4
}

pub(crate) fn mm2px(mm: f32, dpi: i32) -> f32 {
    mm * 0.039_370_08 * dpi.max(1) as f32
}

fn locate_app_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(env_dir) = std::env::var("BIHUI_APP_DIR") {
        let p = PathBuf::from(env_dir.trim());
        if !p.as_os_str().is_empty() {
            candidates.push(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(p) = exe.parent() {
            candidates.push(p.join("app"));
            candidates.push(p.join("config"));
            candidates.push(p.to_path_buf());
            if let Some(p2) = p.parent().and_then(Path::parent).and_then(Path::parent) {
                candidates.push(p2.join("app"));
                candidates.push(p2.join("config"));
            }
        }
    }
    for rel in ["app", "../app", "../../app", "config", "../config", "../../config"] {
        candidates.push(PathBuf::from(rel));
    }
    candidates
        .iter()
        .find(|p| p.join("gcodeFonts").is_dir())
        .or_else(|| candidates.iter().find(|p| p.join("default.properties").is_file()))
        .cloned()
}

fn system_font_library() -> FontLibrary {
    let win_fonts = PathBuf::from(r"C:\Windows\Fonts");
    if win_fonts.is_dir() {
        FontLibrary::new(&[win_fonts])
    } else {
        FontLibrary::new(&[])
    }
}

fn axes_to_svg(ax: &bh_config::model::AxesData) -> SvgAxes {
    SvgAxes {
        origin: match ax.pos {
            Position::LeftUp => SvgOrigin::LeftUp,
            Position::RightUp => SvgOrigin::RightUp,
            Position::LeftDown => SvgOrigin::LeftDown,
            Position::RightDown => SvgOrigin::RightDown,
        },
        swap_xy: ax.revxy,
        x_rev: ax.x_axe_rev,
        y_rev: ax.y_axe_rev,
    }
}

/// 将 `bh_gcode::Path` 转为前端 Canvas 易画的折线列表 `Vec<Vec<[f32; 2]>>`。
pub(crate) fn paths_to_polylines(paths: &[GcodePath]) -> Vec<Vec<[f32; 2]>> {
    let mut out = Vec::new();
    let mut cur: Vec<[f32; 2]> = Vec::new();
    for p in paths {
        for (i, &ty) in p.types.iter().enumerate() {
            let pt = [p.coords[2 * i], p.coords[2 * i + 1]];
            if ty == MOVE {
                if cur.len() >= 2 {
                    out.push(std::mem::take(&mut cur));
                } else {
                    cur.clear();
                }
                cur.push(pt);
            } else if ty == LINE {
                cur.push(pt);
            }
        }
        if cur.len() >= 2 {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.clear();
        }
    }
    out
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PathStats {
    pub path_count: usize,
    pub point_count: usize,
    pub draw_length_mm: f64,
    pub travel_length_mm: f64,
    pub bbox_mm: [f32; 4],
    pub est_seconds: i64,
}

pub(crate) fn compute_stats(paths: &[GcodePath], feed_rate: i32, jog_speed: i32) -> PathStats {
    if paths.is_empty() {
        return PathStats {
            path_count: 0,
            point_count: 0,
            draw_length_mm: 0.0,
            travel_length_mm: 0.0,
            bbox_mm: [0.0, 0.0, 0.0, 0.0],
            est_seconds: 0,
        };
    }
    let mut pts = 0usize;
    let mut draw_len = 0.0_f64;
    let mut travel_len = 0.0_f64;
    let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    let mut last: Option<[f32; 2]> = None;
    for p in paths {
        pts += p.types.len();
        for (i, &ty) in p.types.iter().enumerate() {
            let cur = [p.coords[2 * i], p.coords[2 * i + 1]];
            if cur[0].is_finite() && cur[1].is_finite() {
                b[0] = b[0].min(cur[0]);
                b[1] = b[1].min(cur[1]);
                b[2] = b[2].max(cur[0]);
                b[3] = b[3].max(cur[1]);
            }
            if let Some(prev) = last {
                let d = ((cur[0] - prev[0]) as f64).hypot((cur[1] - prev[1]) as f64);
                if ty == LINE {
                    draw_len += d;
                } else {
                    travel_len += d;
                }
            }
            last = Some(cur);
        }
    }
    if b[0] == f32::MAX {
        b = [0.0; 4];
    }
    let fr = (feed_rate.max(60) as f64) / 60.0;
    let jr = (jog_speed.max(60) as f64) / 60.0;
    let est = (draw_len / fr + travel_len / jr + paths.len() as f64 * 0.12).round() as i64;
    PathStats {
        path_count: paths.len(),
        point_count: pts,
        draw_length_mm: (draw_len * 100.0).round() / 100.0,
        travel_length_mm: (travel_len * 100.0).round() / 100.0,
        bbox_mm: b,
        est_seconds: est,
    }
}

pub(crate) fn build_gcode_params(profile: &MachineProfileConfig) -> (GenSettings, GcodeDialect) {
    // 构造时把抬落笔延时强制清零，K_AT 的 G-code 永远没有 G4（界面也隐藏了这两项）
    let is_kat = profile.machine.kind == Some(MachineType::KAt);
    let gs = GenSettings {
        feed_rate: profile.settings.feed_rate,
        jog_speed: profile.settings.jog_speed,
        tool_on_delay: if is_kat { 0.0 } else { profile.settings.tool_on_delay },
        tool_off_delay: if is_kat { 0.0 } else { profile.settings.tool_off_delay },
        rotate: profile.settings.rotate,
        offset_x: profile.settings.offset_x,
        offset_y: profile.settings.offset_y,
        start_gcode: profile.advanced.start_gcode.clone().unwrap_or_default(),
        end_gcode: profile.advanced.end_gcode.clone().unwrap_or_default(),
    };
    let map_marlin = |m: &bh_config::model::MarlinSettings| MarlinSettings {
        pen_type: match m.kind.unwrap_or(MarlinType::Servo) {
            MarlinType::Servo => MarlinPenType::Servo,
            MarlinType::Stepper => MarlinPenType::Stepper,
            MarlinType::EStepper => MarlinPenType::EStepper,
            MarlinType::Fan => MarlinPenType::Fan,
        },
        pen_up_pos: m.pen_up_pos,
        pen_down_pos: m.pen_down_pos,
        pen_up_mm: m.pen_up_mm,
        pen_down_mm: m.pen_down_mm,
        z_speed: m.z_speed,
        fan_speed: m.fan_speed,
        ..MarlinSettings::default()
    };
    let dialect = match profile.machine.kind.unwrap_or(MachineType::Grbl) {
        MachineType::Grbl => GcodeDialect::Grbl(GrblSettings {
            pen_type: match profile.grbl.kind.unwrap_or(GrblType::Servo) {
                GrblType::Servo => GrblPenType::Servo,
                GrblType::Stepper => GrblPenType::Stepper,
                GrblType::Laser => GrblPenType::Laser,
                GrblType::ServoBachin => GrblPenType::ServoBachin,
            },
            eco_servo: profile.grbl.eco_servo,
            z_on: profile.grbl.z_on,
            z_off: profile.grbl.z_off,
            laser_s: profile.grbl.laser_s,
            z_speed: profile.grbl.z_speed,
            pen_up_pos: profile.grbl.pen_up_pos,
            pen_down_pos: profile.grbl.pen_down_pos,
            kv: Default::default(),
        }),
        MachineType::Marlin => GcodeDialect::Marlin(map_marlin(&profile.marlin)),
        MachineType::KAt => GcodeDialect::Kat(map_marlin(&profile.kat)),
        MachineType::Ebb => GcodeDialect::Ebb(EbbSettings {
            mm_to_steps: profile.ebb.mm_to_steps,
            pen_up_speed: profile.ebb.pen_up_speed,
            pen_down_speed: profile.ebb.pen_down_speed,
            pen_up_pos: profile.ebb.pen_up_pos,
            pen_down_pos: profile.ebb.pen_down_pos,
        }),
    };
    (gs, dialect)
}

pub(crate) struct MediaSlot {
    pub(crate) path: String,
    pub(crate) is_pdf: bool,
    pub(crate) pdf_page_count: usize,
    pub(crate) pdf_page_index: usize,
    pub(crate) pdf_dpi: f32,
    pub(crate) canvas: RasterCanvas,
    pub(crate) internal_scale: f32,
    pub(crate) preview_data_url: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ApiOpenSyncEvent {
    pub(crate) tab_index: usize,
    pub(crate) path: String,
    pub(crate) process: bool,
    pub(crate) text_content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) media_info: Option<MediaInfoResp>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExportProgressSnapshot {
    pub(crate) running: bool,
    pub(crate) done: usize,
    pub(crate) total: usize,
    pub(crate) status_text: String,
    pub(crate) cancelled: bool,
    pub(crate) written_files: Vec<String>,
    pub(crate) error: Option<String>,
}

pub(crate) struct AppInner {
    pub(crate) app_dir: Option<PathBuf>,
    pub(crate) default_cfg: DefaultConfig,
    pub(crate) config_dir: Option<ConfigDir>,
    pub(crate) autosave: Option<autosave::Autosave>,
    pub(crate) machines: Vec<MachineData>,
    pub(crate) profile: MachineProfileConfig,
    pub(crate) gfont_list: Vec<String>,
    pub(crate) ttf_fonts: FontLibrary,
    pub(crate) api_bound: bool,
    pub(crate) media: Option<MediaSlot>,
    pub(crate) last_pages_machine: Vec<Vec<GcodePath>>,
    pub(crate) last_pages_preview_mm: Vec<Vec<Vec<[f32; 2]>>>,
    pub(crate) last_guide_polylines_mm: Vec<Vec<[f32; 2]>>,
    pub(crate) last_page_size_mm: (f32, f32),
    pub(crate) last_transform_size_mm: (f32, f32),
    pub(crate) last_canvas_landscape: bool,
    pub(crate) last_canvas_angle_deg: f32,
    /// 表格页最近一次出图用的原点偏移（毫米），供书写轨迹逆映射。
    pub(crate) last_origin_offset_mm: (f32, f32),
    pub(crate) last_ext_shift: (f32, f32),
    pub(crate) last_active_frontend_mode: usize,
    pub(crate) last_excel_revision: u64,
    pub(crate) last_sort_paths: bool,
    pub(crate) last_dot_points: Option<(Vec<[f32; 2]>, f32)>,
    pub(crate) external_gcode: Option<(String, String)>,
    pub(crate) font_catalog_cache: Option<Vec<FontCatalogItem>>,
    pub(crate) word_doc: Option<WordDoc>,
    pub(crate) last_note_req: Option<NoteRenderReq>,
    pub(crate) last_grid_req: Option<GridRenderReq>,
    pub(crate) startup_tool: Option<String>,
    /// 启动时决定是否弹出「机器选择」（`default.properties` 的 `fixed_machine_type`
    /// 为空或不是合法机型名时弹 ）；只在第一次取初始化状态时为真。
    pub(crate) startup_machine_pick: bool,
    pub(crate) pending_api_open: Option<ApiOpenSyncEvent>,
    /// 底栏「旋转90°/180°」累计的输出角度，按前端模式分开记（0 笔记、1 文字、3 格子、10 SVG、11 CAD）。
    /// 表格页（2）的角度在 `eng.canvas.angle`，图像页签（4..=9）直接旋转源图，都不在这里。
    pub(crate) output_angles: HashMap<usize, f32>,
}

impl AppInner {
    /// 某个前端模式当前的输出旋转角（0/90/180/270）。
    pub(crate) fn output_angle(&self, mode: usize) -> f32 {
        self.output_angles.get(&mode).copied().unwrap_or(0.0)
    }
}

pub(crate) fn current_stream_trace_ctx(inner: &AppInner) -> porting_ext::StreamTraceContext {
    porting_ext::StreamTraceContext {
        page_w_mm: inner.last_page_size_mm.0,
        page_h_mm: inner.last_page_size_mm.1,
        transform_w_mm: inner.last_transform_size_mm.0,
        transform_h_mm: inner.last_transform_size_mm.1,
        is_external: inner.external_gcode.is_some(),
        ext_shift: inner.last_ext_shift,
        is_image_or_svg: inner.last_active_frontend_mode >= 4,
        landscape: inner.last_active_frontend_mode == 2 && inner.last_canvas_landscape,
        canvas_angle_deg: match inner.last_active_frontend_mode {
            2 => inner.last_canvas_angle_deg,
            m @ (0 | 1 | 3) => inner.output_angle(m),
            _ => 0.0,
        },
        origin_offset_mm: if inner.last_active_frontend_mode == 2 { inner.last_origin_offset_mm } else { (0.0, 0.0) },
    }
}

fn default_autosave_dir() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        let home = std::env::var_os("HOME").map(PathBuf::from)?;
        return Some(home.join("Library").join("Preferences").join("bihui-workshop"));
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)?;
    Some(home.join(".bihui-workshop"))
}

fn current_hh_mm() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    // 按东八区偏移显示本地时分（Windows/跨平台无额外依赖）
    let local_secs = secs + 8 * 3600;
    let hh = (local_secs / 3600) % 24;
    let mm = (local_secs / 60) % 60;
    format!("{hh:02}:{mm:02}")
}

#[derive(Clone)]
pub(crate) struct SharedState {
    pub(crate) doc: Arc<Mutex<bh_api::Doc>>,
    pub(crate) inner: Arc<Mutex<AppInner>>,
    pub(crate) serial: Arc<Mutex<SerialManager>>,
    pub(crate) export_cancel: Arc<AtomicBool>,
    pub(crate) export_progress: Arc<Mutex<ExportProgressSnapshot>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InitStateResp {
    pub(crate) app_dir: Option<String>,
    pub(crate) fonts: Vec<String>,
    pub(crate) derived_chars: Vec<String>,
    pub(crate) machines: Vec<MachineData>,
    pub(crate) profile: MachineProfileConfig,
    pub(crate) api_port: u16,
    pub(crate) api_bound: bool,
    pub(crate) ports: Vec<String>,
    pub(crate) tab_states: Map<String, Value>,
    pub(crate) word_papers: Vec<PageInfo>,
    pub(crate) startup_tool: Option<String>,
    pub(crate) startup_machine_pick: bool,
    /// EBB 抬落笔位置 / 速度的上限（读 `default.properties` 的 `max_pen_value`、`max_pen_speed`，
    /// 兜底 32767 / 3000），设置弹窗百分比滑块按它折算。
    pub(crate) ebb_max_pen_value: i32,
    pub(crate) ebb_max_pen_speed: i32,
}

pub(crate) fn merged_word_papers(profile: &MachineProfileConfig, d: &DefaultConfig) -> Vec<PageInfo> {
    let mut list = profile.word_data.pages(d).unwrap_or_default();
    for p in &mut list {
        p.is_default = false;
    }
    let custom_names: std::collections::HashSet<String> = list
        .iter()
        .filter_map(|p| p.name.as_deref().map(|s| s.trim().to_string()))
        .collect();
    for def in PageInfo::default_word_papers(d) {
        let nm = def.name.as_deref().map(str::trim).unwrap_or("");
        if !custom_names.contains(nm) {
            list.push(def);
        }
    }
    list
}

pub(crate) fn build_init_state_resp(inner: &mut AppInner) -> InitStateResp {
    let mut ports = vec![MOCK_PORT_LABEL.to_string()];
    if let Ok(real) = bh_serial::list_ports() {
        ports.extend(real);
    }
    let m_name = inner
        .profile
        .machine
        .name
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("默认Grbl机器");
    let tab_states = inner
        .config_dir
        .as_ref()
        .map(|dir| dir.load_tab_states(m_name))
        .unwrap_or_default();
    let word_papers = merged_word_papers(&inner.profile, &inner.default_cfg);
    InitStateResp {
        app_dir: inner.app_dir.as_ref().map(|p| p.display().to_string()),
        fonts: inner.gfont_list.clone(),
        derived_chars: ALL_DERIVED_CHARS.iter().map(|c| c.to_string()).collect(),
        machines: inner.machines.clone(),
        profile: inner.profile.clone(),
        api_port: bh_api::DEFAULT_PORT,
        api_bound: inner.api_bound,
        ports,
        tab_states,
        word_papers,
        startup_tool: inner.startup_tool.take(),
        startup_machine_pick: std::mem::take(&mut inner.startup_machine_pick),
        ebb_max_pen_value: inner.default_cfg.int("max_pen_value", 32767).max(1),
        ebb_max_pen_speed: inner.default_cfg.int("max_pen_speed", 3000).max(1),
    }
}

#[tauri::command]
fn get_init_state(state: State<'_, SharedState>) -> Result<InitStateResp, String> {
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    Ok(build_init_state_resp(&mut inner))
}

#[tauri::command]
fn list_serial_ports() -> Vec<String> {
    let mut ports = vec![MOCK_PORT_LABEL.to_string()];
    if let Ok(real) = bh_serial::list_ports() {
        ports.extend(real);
    }
    ports
}

fn resolve_file_dialog_purpose(purpose: Option<String>, extensions: &[String], title: &str) -> String {
    if let Some(p) = purpose.filter(|s| !s.trim().is_empty()) {
        return p.trim().to_string();
    }
    let joined = extensions.join(",").to_ascii_lowercase();
    if joined.contains("gfont") || joined.contains("shp") {
        "fonts".into()
    } else if joined.contains("xlsx") || joined.contains("xls") {
        "excel".into()
    } else if joined.contains("word") {
        "word".into()
    } else if joined.contains("svg") {
        "svg".into()
    } else if joined.contains("dxf") {
        "dxf".into()
    } else if joined.contains("gcode") || joined.contains("nc") || joined.contains("gco") {
        "gcode".into()
    } else if joined.contains("zip") {
        "export_settings".into()
    } else if joined.contains("png") || joined.contains("jpg") || joined.contains("pdf") {
        "media".into()
    } else if joined.contains("json") {
        "template".into()
    } else if joined.contains("txt") || joined.contains("docx") || joined.contains("doc") {
        "text".into()
    } else if title.contains("导出") {
        "export".into()
    } else {
        "default".into()
    }
}

fn saved_dialog_dir(state: &SharedState, key: &str) -> Option<PathBuf> {
    let inner = state.inner.lock().ok()?;
    let dir = inner.config_dir.as_ref()?;
    let map = dir.load_file_paths();
    let p = map.get(key).or_else(|| map.get("default"))?;
    let pb = PathBuf::from(p);
    pb.is_dir().then_some(pb)
}

fn remember_dialog_dir(state: &SharedState, key: &str, picked: &Path, is_dir: bool) {
    let dir_pb = if is_dir {
        picked.to_path_buf()
    } else {
        match picked.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => return,
        }
    };
    if let Ok(inner) = state.inner.lock() {
        if let Some(cdir) = &inner.config_dir {
            let _ = cdir.save_file_path(key, &dir_pb.to_string_lossy());
        }
    }
}

#[tauri::command]
fn pick_open_file(
    state: State<'_, SharedState>,
    title: String,
    extensions: Vec<String>,
    purpose: Option<String>,
) -> Option<String> {
    let key = resolve_file_dialog_purpose(purpose, &extensions, &title);
    let mut dlg = rfd::FileDialog::new().set_title(&title);
    if let Some(dir) = saved_dialog_dir(&state, &key) {
        dlg = dlg.set_directory(dir);
    }
    if !extensions.is_empty() {
        let refs: Vec<&str> = extensions.iter().map(String::as_str).collect();
        dlg = dlg.add_filter(&title, &refs);
    }
    let picked = dlg.pick_file()?;
    remember_dialog_dir(&state, &key, &picked, false);
    Some(picked.display().to_string())
}

#[tauri::command]
fn pick_open_files(
    state: State<'_, SharedState>,
    title: String,
    extensions: Vec<String>,
    purpose: Option<String>,
) -> Vec<String> {
    let key = resolve_file_dialog_purpose(purpose, &extensions, &title);
    let mut dlg = rfd::FileDialog::new().set_title(&title);
    if let Some(dir) = saved_dialog_dir(&state, &key) {
        dlg = dlg.set_directory(dir);
    }
    if !extensions.is_empty() {
        let refs: Vec<&str> = extensions.iter().map(String::as_str).collect();
        dlg = dlg.add_filter(&title, &refs);
    }
    let picked = dlg.pick_files().unwrap_or_default();
    if let Some(first) = picked.first() {
        remember_dialog_dir(&state, &key, first, false);
    }
    picked.into_iter().map(|p| p.display().to_string()).collect()
}

#[tauri::command]
fn pick_save_file(
    state: State<'_, SharedState>,
    title: String,
    default_name: String,
    extension: String,
    purpose: Option<String>,
) -> Option<String> {
    let exts = if extension.is_empty() { Vec::new() } else { vec![extension.clone()] };
    let key = resolve_file_dialog_purpose(purpose, &exts, &title);
    let mut dlg = rfd::FileDialog::new().set_title(&title).set_file_name(&default_name);
    if let Some(dir) = saved_dialog_dir(&state, &key) {
        dlg = dlg.set_directory(dir);
    }
    if !extension.is_empty() {
        dlg = dlg.add_filter(&extension, &[extension.as_str()]);
    }
    let picked = dlg.save_file()?;
    remember_dialog_dir(&state, &key, &picked, false);
    Some(picked.display().to_string())
}

#[tauri::command]
fn pick_directory(
    state: State<'_, SharedState>,
    title: String,
    purpose: Option<String>,
) -> Option<String> {
    let key = resolve_file_dialog_purpose(purpose, &[], &title);
    let mut dlg = rfd::FileDialog::new().set_title(&title);
    if let Some(dir) = saved_dialog_dir(&state, &key) {
        dlg = dlg.set_directory(dir);
    }
    let picked = dlg.pick_folder()?;
    remember_dialog_dir(&state, &key, &picked, true);
    Some(picked.display().to_string())
}

#[tauri::command]
fn save_profile_config(
    state: State<'_, SharedState>,
    profile: MachineProfileConfig,
    persist_to_disk: bool,
    only_section: Option<String>,
) -> Result<MachineProfileConfig, String> {
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    inner.profile = profile.clone();
    if let Some(m) = inner.machines.iter_mut().find(|m| m.name == profile.machine.name) {
        *m = profile.machine.clone();
    }
    // 同步更新 Doc.engine 里的排版参数与坐标系（画布几何恒定使用 96 DPI 基准像素以保持 .json 模板与 .xlsx 列宽跨屏一致；settings.dpi 专用于图像/PDF/JPG 光栅采样）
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
    if persist_to_disk {
        if let Some(dir) = &inner.config_dir {
            let mname = profile.machine.name.as_deref().unwrap_or("");
            match only_section.as_deref() {
                Some("controller") => {
                    dir.save_machine_file(mname, "MachineControllerData.json", &profile.controller)
                        .map_err(|e| e.to_string())?;
                }
                Some("advanced") => {
                    dir.save_machine_file(mname, "AdvancedViewData.json", &profile.advanced)
                        .map_err(|e| e.to_string())?;
                }
                Some("settings") => {
                    dir.save_machine_file(mname, "settings.json", &profile.settings)
                        .map_err(|e| e.to_string())?;
                }
                _ => {
                    dir.save_machines(&inner.machines).map_err(|e| e.to_string())?;
                    dir.save_machine(&profile).map_err(|e| e.to_string())?;
                }
            }
        }
    }
    Ok(inner.profile.clone())
}

/// 书写中不能换机器 / 导入设置：换机型会断开串口把书写腰斩（也不抬笔），同机型则会中途换掉参数。
/// 标准 运行中没有这些入口（机器只在启动时选，导入设置后直接重启）。
pub(crate) fn ensure_machine_idle(state: &SharedState, action: &str) -> Result<(), String> {
    let ser = state.serial.lock().map_err(|_| "串口状态锁异常")?;
    match ser.busy_reason() {
        Some(why) => Err(format!("{why}，不能{action}，请先停止或等待完成")),
        None => Ok(()),
    }
}

#[tauri::command]
fn switch_or_create_machine(
    state: State<'_, SharedState>,
    name: String,
    kind: Option<MachineType>,
    persist_to_disk: bool,
    create: Option<bool>,
) -> Result<(Vec<MachineData>, MachineProfileConfig), String> {
    ensure_machine_idle(&state, "切换机器")?;
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let trimmed = name.trim();
    let exists = inner.machines.iter().any(|m| m.name.as_deref() == Some(trimmed));
    if create.unwrap_or(false) {
        // 新建：空名与重名都拒绝，不覆盖已有机器
        if trimmed.is_empty() {
            return Err("请为你的机器取个名字".into());
        }
        if exists {
            return Err("此机器名字已存在！".into());
        }
        inner.machines.push(MachineData {
            name: Some(trimmed.to_string()),
            kind: Some(kind.unwrap_or(MachineType::Grbl)),
            is_default: false,
            extra: Map::new(),
        });
    } else if trimmed.is_empty() || !exists {
        return Err("请选择机器，或者添加一个机器。".into());
    }
    // 切换已有机器只改「默认」标记，不改它的机型
    for m in &mut inner.machines {
        m.is_default = m.name.as_deref() == Some(trimmed);
    }
    let picked = inner.machines.iter().find(|m| m.name.as_deref() == Some(trimmed)).cloned().unwrap();
    let d = inner.default_cfg.clone();
    let profile = match &inner.config_dir {
        Some(dir) => dir.load_machine(&d, picked.clone()).unwrap_or_else(|_| MachineProfileConfig::defaults(&d, picked)),
        None => MachineProfileConfig::defaults(&d, picked),
    };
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
    if persist_to_disk {
        if let Some(dir) = &inner.config_dir {
            dir.save_machines(&inner.machines).map_err(|e| e.to_string())?;
            dir.save_machine(&profile).map_err(|e| e.to_string())?;
        }
    }
    Ok((inner.machines.clone(), profile))
}

/// 删除机器档案：从列表移除并删掉它的配置目录里的文件。
/// 删的是当前机器时切换到剩下的第一台；至少保留一台。
#[tauri::command]
fn delete_machine(
    state: State<'_, SharedState>,
    name: String,
) -> Result<(Vec<MachineData>, MachineProfileConfig), String> {
    ensure_machine_idle(&state, "删除机器")?;
    let next_name = {
        let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
        let target = name.trim().to_string();
        let idx = inner
            .machines
            .iter()
            .position(|m| m.name.as_deref() == Some(target.as_str()))
            .ok_or("没有这台机器")?;
        if inner.machines.len() <= 1 {
            return Err("至少要保留一台机器".into());
        }
        let removed = inner.machines.remove(idx);
        let was_current = inner.profile.machine.name.as_deref() == Some(target.as_str());
        if removed.is_default && !was_current {
            let cur = inner.profile.machine.name.clone();
            for m in &mut inner.machines {
                m.is_default = m.name == cur;
            }
        }
        if let Some(dir) = &inner.config_dir {
            let mdir = dir.machine_dir(&target);
            // 目录名会清洗（如 `a/b` 与 `a_b` 落到同一目录）：还有别的机器用这个目录时不删
            let shared = inner
                .machines
                .iter()
                .any(|m| dir.machine_dir(m.name.as_deref().unwrap_or("")) == mdir);
            if !shared {
                remove_machine_dir_files(&mdir);
            }
            // 删的是当前机器时，下面切换会把新机器设为默认并保存
            if !was_current {
                dir.save_machines(&inner.machines).map_err(|e| e.to_string())?;
            }
        }
        if was_current {
            inner.machines.first().and_then(|m| m.name.clone())
        } else {
            None
        }
    };
    match next_name {
        Some(n) => switch_or_create_machine(state, n, None, true, None),
        None => {
            let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
            Ok((inner.machines.clone(), inner.profile.clone()))
        }
    }
}

/// 删掉机器目录里的文件，再删空目录；子目录与删不掉的文件留着。
fn remove_machine_dir_files(dir: &Path) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            if e.file_type().map(|t| t.is_file()).unwrap_or(false) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let _ = std::fs::remove_dir(dir);
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExcelElementView {
    id: usize,
    kind: String,
    name: String,
    x_mm: f32,
    y_mm: f32,
    w_mm: f32,
    h_mm: f32,
    rotation_deg: f32,
    locked: bool,
    polylines_mm: Vec<Vec<[f32; 2]>>,
    raw: Element,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExcelCanvasSnapshot {
    /// 打开模板时找不到的字体；其余场景为空。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) missing_fonts: Vec<String>,
    pub(crate) page_width_mm: f32,
    pub(crate) page_height_mm: f32,
    pub(crate) width_cm: f32,
    pub(crate) height_cm: f32,
    pub(crate) landscape: bool,
    pub(crate) angle_deg: f32,
    /// 坐标原点偏移（毫米，模板 `axesPosX/axesPosY` 换算），画布据此画原点手柄。
    pub(crate) origin_offset_mm: [f32; 2],
    pub(crate) bg_image: Option<String>,
    pub(crate) bg_alpha: f32,
    pub(crate) can_undo: bool,
    pub(crate) can_redo: bool,
    pub(crate) revision: u64,
    pub(crate) focus_id: Option<usize>,
    pub(crate) elements: Vec<ExcelElementView>,
    pub(crate) stats: PathStats,
}

pub(crate) fn render_excel_snapshot(state: &SharedState) -> Result<ExcelCanvasSnapshot, String> {
    render_excel_snapshot_with_focus(state, None)
}

/// 模板 `axesPosX/axesPosY`（页面像素）→ 画布原点偏移；非有限值按 0。
pub(crate) fn template_origin_offset_px(tpl: &Template) -> [f32; 2] {
    let f = |v: Option<f64>| v.filter(|x| x.is_finite()).unwrap_or(0.0) as f32;
    [f(tpl.axes_pos_x), f(tpl.axes_pos_y)]
}

/// 表格页拖动坐标原点手柄，偏移以毫米传入，存进模板 `axesPosX/axesPosY`（页面像素）。
#[tauri::command]
fn excel_set_origin_offset(state: State<'_, SharedState>, x_mm: f32, y_mm: f32) -> Result<ExcelCanvasSnapshot, String> {
    {
        let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        let dpi = doc.engine.as_ref().map_or(96, |e| e.canvas.dpi);
        let clean = |v: f32| if v.is_finite() { v.clamp(-2000.0, 2000.0) } else { 0.0 };
        doc.template.axes_pos_x = Some(f64::from(mm2px(clean(x_mm), dpi)));
        doc.template.axes_pos_y = Some(f64::from(mm2px(clean(y_mm), dpi)));
        doc.bump_revision();
    }
    render_excel_snapshot(&state)
}

pub(crate) fn render_excel_snapshot_with_focus(state: &SharedState, focus_id: Option<usize>) -> Result<ExcelCanvasSnapshot, String> {
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
    doc.active_tab = 2;

    let d = inner.default_cfg.clone();
    let profile = inner.profile.clone();
    let dpi = doc.engine.as_ref().map_or(96, |e| e.canvas.dpi);
    let (width_cm, height_cm, landscape, angle_deg, mut canvas) = match &doc.engine {
        Some(e) => (e.canvas.width_cm, e.canvas.height_cm, e.canvas.landscape, e.canvas.angle, e.canvas.clone()),
        None => {
            let c = Canvas::a4(profile.axes.clone());
            (c.width_cm, c.height_cm, c.landscape, c.angle, c)
        }
    };
    // 模板里的原点偏移（页面像素）作用到出图
    canvas.origin_offset = template_origin_offset_px(&doc.template);
    let origin_offset_mm = [px2mm(canvas.origin_offset[0], dpi), px2mm(canvas.origin_offset[1], dpi)];
    let (pw_cm, ph_cm) = if landscape { (height_cm, width_cm) } else { (width_cm, height_cm) };
    let page_w_px = (mm2px(pw_cm * 10.0, dpi) as i32) as f32;
    let page_h_px = (mm2px(ph_cm * 10.0, dpi) as i32) as f32;
    let page_w_mm = px2mm(page_w_px, dpi);
    let page_h_mm = px2mm(page_h_px, dpi);

    let items = doc.template.items.clone();
    let bg_image = doc.template.bg_data_url();
    let bg_alpha = doc.template.bg_alpha.unwrap_or(0.45).clamp(0.0, 1.0);
    let can_undo = doc.can_undo();
    let can_redo = doc.can_redo();
    let revision = doc.revision;

    let mut views = Vec::with_capacity(items.len());
    let mut machine_paths = Vec::new();

    if let Some(eng) = &mut doc.engine {
        // 固定使用稳定预览种子渲染画布，使得拖动其他元素时文字抖动外观保持稳定不闪烁
        let mut preview_rng = Rngs::with_seed(20261130);
        for (id, el) in items.iter().enumerate() {
            let mut ctx = Ctx {
                fonts: &mut eng.fonts,
                rng: &mut preview_rng,
                fs: &eng.fs,
                dpi,
            };
            let placed = match el.kind() {
                ElementKind::Text => load_text(&mut ctx, el, &d).ok(),
                ElementKind::Vector => Some(load_vector(&ctx, el)),
                ElementKind::Flow => Some(load_flow(&mut ctx, el)),
                ElementKind::Formula => Some(load_formula(&ctx, el)),
                ElementKind::Sheet => load_sheet(&mut ctx, el, &d).ok().map(|paths| bh_layout::page::Placed {
                    x: el.x as f32,
                    y: el.y as f32,
                    rotation: el.rotation.unwrap_or(0.0) as f32,
                    paths,
                }),
                ElementKind::Other(_) => None,
            };
            let world_px = placed.map(|p| p.world_paths()).unwrap_or_default();
            let polylines_mm: Vec<Vec<[f32; 2]>> = paths_to_polylines(&world_px)
                .into_iter()
                .map(|seg| seg.into_iter().map(|[px, py]| [px2mm(px, dpi), px2mm(py, dpi)]).collect())
                .collect();

            let (w_px, h_px) = match (el.width(), el.height()) {
                (Some(w), Some(h)) => (w as f32, h as f32),
                _ if el.kind() == ElementKind::Sheet => {
                    let sum_arr = |k: &str| -> f32 {
                        el.extra
                            .get(k)
                            .and_then(Value::as_array)
                            .map(|a| a.iter().fold(0.0_f32, |acc, v| acc + v.as_f64().unwrap_or(0.0) as f32))
                            .unwrap_or(0.0)
                    };
                    (sum_arr("cellWidth"), sum_arr("cellHeight"))
                }
                _ => (40.0, 20.0),
            };
            let locked = el.extra.get("locked").and_then(Value::as_bool).unwrap_or(false);
            views.push(ExcelElementView {
                id,
                kind: el.kind_name.clone().unwrap_or_default(),
                name: el.name.clone().unwrap_or_default(),
                x_mm: px2mm(el.x as f32, dpi),
                y_mm: px2mm(el.y as f32, dpi),
                w_mm: px2mm(w_px, dpi).max(1.0),
                h_mm: px2mm(h_px, dpi).max(1.0),
                rotation_deg: (el.rotation.unwrap_or(0.0) as f32).to_degrees(),
                locked,
                polylines_mm,
                raw: el.clone(),
            });
        }
        let mut gen_rng = Rngs::with_seed(20261130);
        let mp_res = if profile.machine.kind == Some(MachineType::Ebb) {
            page_paths_ebb(&items, &mut eng.fonts, &mut gen_rng, &eng.fs, &canvas, &d)
        } else {
            page_paths(&items, &mut eng.fonts, &mut gen_rng, &eng.fs, &canvas, &d)
        };
        if let Ok(mp) = mp_res {
            machine_paths = mp;
        }
    }

    let stats = compute_stats(&machine_paths, profile.settings.feed_rate, profile.settings.jog_speed);
    let page_preview_mm: Vec<Vec<[f32; 2]>> = views.iter().flat_map(|v| v.polylines_mm.iter().cloned()).collect();
    inner.last_pages_machine = vec![machine_paths];
    inner.last_pages_preview_mm = vec![page_preview_mm];
    inner.last_guide_polylines_mm.clear();
    inner.last_page_size_mm = (page_w_mm, page_h_mm);
    inner.last_transform_size_mm = (page_w_mm, page_h_mm);
    inner.last_canvas_landscape = landscape;
    inner.last_canvas_angle_deg = angle_deg;
    inner.last_origin_offset_mm = (origin_offset_mm[0], origin_offset_mm[1]);
    inner.last_ext_shift = (0.0, 0.0);
    inner.last_active_frontend_mode = 2;
    inner.last_excel_revision = revision;
    inner.last_sort_paths = false;
    inner.last_dot_points = None;
    inner.external_gcode = None;

    Ok(ExcelCanvasSnapshot {
        missing_fonts: Vec::new(),
        page_width_mm: page_w_mm,
        page_height_mm: page_h_mm,
        width_cm,
        height_cm,
        landscape,
        angle_deg,
        origin_offset_mm,
        bg_image,
        bg_alpha,
        can_undo,
        can_redo,
        revision,
        focus_id,
        elements: views,
        stats,
    })
}

#[tauri::command]
fn get_excel_canvas(state: State<'_, SharedState>) -> Result<ExcelCanvasSnapshot, String> {
    render_excel_snapshot(&state)
}

#[tauri::command]
fn excel_set_paper(
    state: State<'_, SharedState>,
    width_cm: f32,
    height_cm: f32,
    landscape: bool,
    angle_deg: f32,
) -> Result<ExcelCanvasSnapshot, String> {
    if let Ok(mut doc) = state.doc.lock() {
        if let Some(eng) = &mut doc.engine {
            eng.canvas.width_cm = width_cm.clamp(3.0, 200.0);
            eng.canvas.height_cm = height_cm.clamp(3.0, 200.0);
            eng.canvas.landscape = landscape;
            eng.canvas.angle = angle_deg.rem_euclid(360.0);
        }
        doc.bump_revision();
    }
    render_excel_snapshot(&state)
}

#[tauri::command]
fn excel_set_bg_alpha(state: State<'_, SharedState>, alpha: f32) -> Result<u64, String> {
    let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
    doc.template.bg_alpha = Some(alpha.clamp(0.0, 1.0));
    doc.bump_revision();
    Ok(doc.revision)
}

#[tauri::command]
fn excel_load_bg_image(
    state: State<'_, SharedState>,
    path: String,
    pdf_page: Option<usize>,
    pdf_dpi: Option<f32>,
) -> Result<ExcelCanvasSnapshot, String> {
    let bytes = std::fs::read(&path).map_err(|e| format!("读取背景文件失败：{e}"))?;
    let (sdpi, max_sz) = state
        .inner
        .lock()
        .map(|i| (i.profile.settings.dpi.max(1), i.profile.settings.max_image_size.max(512) as u32))
        .unwrap_or((96, 4000));
    let png_bytes = if bytes.starts_with(b"%PDF-") {
        let rendered = render_pdf_page(&bytes, pdf_page.unwrap_or(0), pdf_dpi.unwrap_or(200.0), sdpi, max_sz)
            .map_err(|e| e.to_string())?;
        rendered.png_bytes
    } else {
        let dyn_img = image::load_from_memory(&bytes).map_err(|e| format!("解码图片失败：{e}"))?;
        let mut buf = std::io::Cursor::new(Vec::new());
        dyn_img.write_to(&mut buf, image::ImageFormat::Png).map_err(|e| e.to_string())?;
        buf.into_inner()
    };
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png_bytes);
    if let Ok(mut doc) = state.doc.lock() {
        // 存储纯 Base64 字符串以双向保持格式兼容模板 `bgImage` 字段
        doc.template.bg_image = Some(b64);
        doc.bump_revision();
    }
    render_excel_snapshot(&state)
}

#[tauri::command]
fn excel_clear_bg_image(state: State<'_, SharedState>) -> Result<ExcelCanvasSnapshot, String> {
    if let Ok(mut doc) = state.doc.lock() {
        doc.template.bg_image = None;
        doc.bump_revision();
    }
    render_excel_snapshot(&state)
}

fn build_template_for_save(doc: &bh_api::Doc) -> Template {
    let mut tpl = doc.template.clone();
    if let Some(eng) = &doc.engine {
        tpl.width = Some(eng.canvas.width_cm as f64);
        tpl.height = Some(eng.canvas.height_cm as f64);
        tpl.orientation = Some(i32::from(eng.canvas.landscape));
    }
    if tpl.axes_pos_x.is_none() {
        tpl.axes_pos_x = Some(0.0);
    }
    if tpl.axes_pos_y.is_none() {
        tpl.axes_pos_y = Some(0.0);
    }
    if let Some(raw_bg) = tpl.bg_image.take() {
        let clean = Template::clean_bg_base64(&raw_bg);
        if !clean.is_empty() {
            tpl.bg_image = Some(clean);
        }
    }
    tpl
}

/// 收集 JSON 里所有 `fontPath` 数组中的字体名（模板元素的 `pageInfo` 与表格每格 `infos` 都在里面）。
fn collect_font_paths(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(m) => {
            for (k, val) in m {
                if k == "fontPath" {
                    if let Some(arr) = val.as_array() {
                        out.extend(arr.iter().filter_map(Value::as_str).map(str::to_string));
                    }
                } else if k == "pageInfo" {
                    // 有的模板把 pageInfo 存成 JSON 字符串
                    match val {
                        Value::String(s) => {
                            if let Ok(inner) = serde_json::from_str::<Value>(s) {
                                collect_font_paths(&inner, out);
                            }
                        }
                        other => collect_font_paths(other, out),
                    }
                } else {
                    collect_font_paths(val, out);
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|x| collect_font_paths(x, out)),
        _ => {}
    }
}

/// 字体目录里找不到的字体名（去重、保持出现顺序）。
fn missing_font_names(fonts: &mut FontLib, names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    names
        .into_iter()
        .filter(|n| !n.is_empty() && seen.insert(n.clone()))
        .filter(|n| fonts.load(n).is_none())
        .collect()
}

pub(crate) fn load_template_from_str(state: &SharedState, text: &str) -> Result<ExcelCanvasSnapshot, String> {
    load_template_from_str_with(state, text, false)
}

/// `merge = true`：不清空当前画布，把模板里的元素追加进来。
pub(crate) fn load_template_from_str_with(state: &SharedState, text: &str, merge: bool) -> Result<ExcelCanvasSnapshot, String> {
    let mut v: Value = serde_json::from_str(text).map_err(|e| format!("解析模板 JSON 失败：{e}"))?;
    if merge {
        let doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        let current = serde_json::to_value(&doc.template.items).map_err(|e| e.to_string())?;
        let prepend = |arr: &mut Vec<Value>| {
            if let Value::Array(cur) = &current {
                let mut all = cur.clone();
                all.append(arr);
                *arr = all;
            }
        };
        match &mut v {
            Value::Array(arr) => prepend(arr),
            Value::Object(obj) => {
                if let Some(Value::Array(arr)) = obj.get_mut("items") {
                    prepend(arr);
                }
            }
            _ => {}
        }
    }
    let text = &serde_json::to_string(&v).map_err(|e| e.to_string())?;
    let missing_fonts = {
        let mut names = Vec::new();
        collect_font_paths(&v, &mut names);
        let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        match doc.engine.as_mut() {
            Some(eng) => missing_font_names(&mut eng.fonts, names),
            None => Vec::new(),
        }
    };
    let mut snap = load_template_from_str_inner(state, &v, text, merge)?;
    snap.missing_fonts = missing_fonts;
    Ok(snap)
}

fn load_template_from_str_inner(state: &SharedState, v: &Value, text: &str, merge: bool) -> Result<ExcelCanvasSnapshot, String> {
    {
        let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        let prev_tab = doc.active_tab;
        doc.active_tab = 2;
        if v.is_array() {
            let r = doc.handle("POST", "/elements", text);
            if r.status != 200 {
                doc.active_tab = prev_tab;
                return Err(r.body.to_string());
            }
            if !merge {
                if let Some(eng) = &mut doc.engine {
                    eng.canvas.angle = 0.0;
                }
                doc.template.bg_image = None;
                doc.template.bg_alpha = None;
            }
        } else {
            let tpl: Template = serde_json::from_value(v.clone()).map_err(|e| format!("模板格式不对：{e}"))?;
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
                if !merge {
                    eng.canvas.angle = 0.0;
                }
            }
            let items_str = serde_json::to_string(&tpl.items).map_err(|e| e.to_string())?;
            let r = doc.handle("POST", "/elements", &items_str);
            if r.status != 200 {
                doc.active_tab = prev_tab;
                return Err(r.body.to_string());
            }
            let next_bg = tpl
                .bg_image
                .as_deref()
                .map(Template::clean_bg_base64)
                .filter(|s| !s.is_empty());
            if !merge || tpl.axes_pos_x.is_some() || tpl.axes_pos_y.is_some() {
                doc.template.axes_pos_x = tpl.axes_pos_x;
                doc.template.axes_pos_y = tpl.axes_pos_y;
            }
            if !merge || next_bg.is_some() {
                doc.template.bg_image = next_bg;
                doc.template.bg_alpha = tpl.bg_alpha;
            }
            if !merge || !tpl.extra.is_empty() {
                doc.template.extra = tpl.extra;
            }
            doc.bump_revision();
        }
    }
    render_excel_snapshot(state)
}

#[tauri::command]
fn excel_save_template(state: State<'_, SharedState>, path: String) -> Result<(), String> {
    let tpl = {
        let doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        build_template_for_save(&doc)
    };
    let json_text = serde_json::to_string_pretty(&tpl).map_err(|e| e.to_string())?;
    std::fs::write(&path, json_text).map_err(|e| format!("保存模板失败：{e}"))?;
    // 已经正式存过盘，自己槽位的自动保存副本不再需要，删掉免得下次误提示恢复
    if let Ok(inner) = state.inner.lock() {
        if let Some(a) = &inner.autosave {
            a.remove_own();
        }
    }
    Ok(())
}

#[tauri::command]
fn excel_load_template(state: State<'_, SharedState>, path: String, merge: Option<bool>) -> Result<ExcelCanvasSnapshot, String> {
    let text = std::fs::read_to_string(&path).map_err(|e| format!("读取模板失败：{e}"))?;
    load_template_from_str_with(&state, &text, merge.unwrap_or(false))
}

#[tauri::command]
fn excel_autosave_tick(state: State<'_, SharedState>) -> Result<Option<String>, String> {
    let tpl = {
        let doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        // 空白页不写也不删：不能拿空页把崩溃前留下的备份冲掉
        if doc.template.items.is_empty() && doc.template.bg_image.is_none() {
            return Ok(None);
        }
        build_template_for_save(&doc)
    };
    let json_text = serde_json::to_string(&tpl).map_err(|e| e.to_string())?;
    let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    // 启动时的恢复提示还没答复前不写，免得覆盖还没决定是否恢复的内容
    let Some(a) = inner.autosave.as_ref().filter(|a| a.armed) else {
        return Ok(None);
    };
    a.write(&json_text).map_err(|e| format!("自动保存失败：{e}"))?;
    Ok(Some(current_hh_mm()))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AutosavePending {
    /// 元素个数（只有底图或页面设置时为 0）。
    count: usize,
    /// 文件修改时间 `MM-dd HH:mm`。
    stamp: String,
    /// 是别的已退出实例留下的（不是本实例槽位里的）。
    from_other_instance: bool,
}

/// 启动时检查有没有未保存的表格内容：本槽位文件与已退出实例留下的文件里取最新一份。
/// 没有可恢复的就直接开始自动保存；有则等前端答复（恢复或另存为备份）后再开始。
#[tauri::command]
fn excel_check_autosave(state: State<'_, SharedState>) -> Result<Option<AutosavePending>, String> {
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let Some(a) = inner.autosave.as_mut() else {
        return Ok(None);
    };
    let found = a.find_candidate(None).and_then(|c| {
        let tpl = serde_json::from_str::<Template>(&c.text).ok()?;
        if tpl.items.is_empty() && tpl.bg_image.is_none() {
            return None;
        }
        Some((c, tpl.items.len()))
    });
    let Some((c, count)) = found else {
        a.pending = None;
        a.armed = true;
        return Ok(None);
    };
    let resp = AutosavePending {
        count,
        stamp: autosave::format_local(c.modified, autosave::Stamp::Prompt),
        from_other_instance: c.path != a.own_file(),
    };
    a.pending = Some(c.path);
    a.armed = false;
    Ok(Some(resp))
}

/// 恢复到画布。别的实例留下的文件先收进本实例槽位（原有的改名备份），之后由本实例接着自动保存。
#[tauri::command]
fn excel_restore_autosave(state: State<'_, SharedState>) -> Result<ExcelCanvasSnapshot, String> {
    let text = {
        let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
        let a = inner.autosave.as_mut().ok_or("未配置自动保存目录")?;
        // 无论成败都开始自动保存，否则本次运行一直不备份
        a.armed = true;
        let src = a.pending.take().ok_or("没有待恢复的自动保存")?;
        let text = match std::fs::read_to_string(&src) {
            Ok(t) => t,
            Err(e) => {
                // 读不出来也不能让之后的自动保存把它冲掉：先改名留作备份
                let _ = a.move_to_backup(&src);
                return Err(format!("读取自动备份失败：{e}"));
            }
        };
        // 收进槽位失败不影响恢复：内容已读出，之后照常写本槽位
        let _ = a.adopt(&src);
        text
    };
    load_template_from_str(&state, &text)
}

/// 不恢复：把那份文件改名成带时间的备份，不删除。返回备份文件名。
#[tauri::command]
fn excel_backup_autosave(state: State<'_, SharedState>) -> Result<Option<String>, String> {
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let Some(a) = inner.autosave.as_mut() else {
        return Ok(None);
    };
    a.armed = true;
    let Some(src) = a.pending.take() else {
        return Ok(None);
    };
    let backup = a.move_to_backup(&src).map_err(|e| format!("另存为备份失败：{e}"))?;
    Ok(backup.file_name().map(|n| n.to_string_lossy().into_owned()))
}

#[tauri::command]
fn check_symbol_support(
    state: State<'_, SharedState>,
    fonts: Vec<String>,
    chars: String,
) -> Result<Vec<bool>, String> {
    let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
    let char_vec: Vec<char> = chars.chars().collect();
    let Some(eng) = doc.engine.as_mut() else {
        return Ok(vec![true; char_vec.len()]);
    };
    Ok(eng.fonts.check_chars_writable(&fonts, &char_vec))
}

#[tauri::command]
fn check_missing_text_chars(
    state: State<'_, SharedState>,
    fonts: Vec<String>,
    text: String,
) -> Result<Vec<String>, String> {
    let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
    let Some(eng) = doc.engine.as_mut() else {
        return Ok(Vec::new());
    };
    Ok(eng.fonts.find_missing_chars(&fonts, &text).into_iter().map(|c| c.to_string()).collect())
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FontCatalogItem {
    pub(crate) file_name: String,
    pub(crate) display_name: String,
    pub(crate) author: String,
    pub(crate) version: String,
    pub(crate) description: String,
    pub(crate) maker: String,
    pub(crate) kind_label: String,
    pub(crate) glyph_count: i32,
    pub(crate) sample_width: f32,
    pub(crate) sample_height: f32,
    pub(crate) sample_polylines: Vec<Vec<[f32; 2]>>,
}

#[tauri::command]
fn list_font_catalog(state: State<'_, SharedState>) -> Result<Vec<FontCatalogItem>, String> {
    {
        let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
        if let Some(cached) = &inner.font_catalog_cache {
            return Ok(cached.clone());
        }
    }
    let paths: Vec<PathBuf> = {
        let doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        doc.engine
            .as_ref()
            .map(|e| e.fonts.file_paths().to_vec())
            .unwrap_or_default()
    };
    let mut catalog = Vec::with_capacity(paths.len());
    for p in &paths {
        let Some(fname) = p.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        let stem = fname.strip_suffix(".gfont").unwrap_or(&fname).to_string();
        match bh_gfont::GFont::read_header_and_previews(p, 8) {
            Ok((hdr, glyphs)) => {
                let sc = 10.0 / (hdr.size.max(1) as f32);
                let mut polys: Vec<Vec<[f32; 2]>> = Vec::new();
                let mut slot = 0usize;
                for g in &glyphs {
                    if slot >= 6 {
                        break;
                    }
                    let strokes = g.strokes();
                    let valid: Vec<Vec<[f32; 2]>> = strokes
                        .into_iter()
                        .filter(|s| s.len() >= 2)
                        .map(|s| {
                            s.into_iter()
                                .map(|(x, y)| [slot as f32 * 10.8 + x * sc, y * sc])
                                .collect()
                        })
                        .collect();
                    if !valid.is_empty() {
                        polys.extend(valid);
                        slot += 1;
                    }
                }
                let kind_label = match hdr.kind {
                    bh_gfont::FontKind::Chinese2500 => "2500字",
                    bh_gfont::FontKind::English => "英文",
                    bh_gfont::FontKind::Chinese3500 => "3500字",
                    bh_gfont::FontKind::None => "未分类",
                    bh_gfont::FontKind::Other => "6900字",
                }
                .to_string();
                let display_name = if hdr.name.trim().is_empty() { stem } else { hdr.name.trim().to_string() };
                catalog.push(FontCatalogItem {
                    file_name: fname,
                    display_name,
                    author: hdr.author.trim().to_string(),
                    version: format!("V{}", hdr.version),
                    description: hdr.c.trim().to_string(),
                    maker: hdr.e.trim().to_string(),
                    kind_label,
                    glyph_count: hdr.glyph_count,
                    sample_width: (slot.max(1) as f32) * 10.8,
                    sample_height: 11.5,
                    sample_polylines: polys,
                });
            }
            Err(_) => {
                // 跳过损坏或不可解析的 .gfont，不再伪造 0 字形有效字体
                continue;
            }
        }
    }
    if let Ok(mut inner) = state.inner.lock() {
        inner.font_catalog_cache = Some(catalog.clone());
    }
    Ok(catalog)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FontTextPreviewResp {
    width_mm: f32,
    height_mm: f32,
    polylines_mm: Vec<Vec<[f32; 2]>>,
}

#[tauri::command]
fn preview_font_text(
    state: State<'_, SharedState>,
    fonts: Vec<String>,
    chances: Vec<i32>,
    text: String,
) -> Result<FontTextPreviewResp, String> {
    let sample = if text.trim().is_empty() { "笔绘工坊 春风十里 123".to_string() } else { text };
    let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
    let Some(eng) = doc.engine.as_mut() else {
        return Ok(FontTextPreviewResp { width_mm: 80.0, height_mm: 16.0, polylines_mm: Vec::new() });
    };
    let dpi = eng.canvas.dpi;
    let d = eng.d.clone();
    let mut pi = PageInfo::defaults(&d);
    pi.line_gap = 8.0;
    pi.space = 0.6;
    pi.line_gap_offset = 1.5;
    pi.line_num = 0;
    pi.font_size = 100.0;
    pi.page_width = 150.0;
    pi.page_height = 60.0;
    let resolved = if fonts.is_empty() {
        eng.fonts.file_names().next().into_iter().collect()
    } else {
        eng.fonts.resolve_missing(&fonts)
    };
    let weights = if chances.len() == resolved.len() {
        chances.iter().map(|&c| c.max(0)).collect()
    } else {
        vec![20; resolved.len().max(1)]
    };
    pi.font_path = Some(resolved);
    pi.font_chance = Some(weights);
    let fmt = WordContentFormat::defaults(&d);
    let mut rng = Rngs::with_seed(20261130);
    let el = {
        let mut ctx = Ctx { fonts: &mut eng.fonts, rng: &mut rng, fs: &eng.fs, dpi };
        let Some(tb) = TextBox::create(&mut ctx, pi, &sample, fmt) else {
            return Ok(FontTextPreviewResp { width_mm: 80.0, height_mm: 16.0, polylines_mm: Vec::new() });
        };
        tb.to_element("preview", 0.0, 0.0, 0.0)
    };
    let mut rng2 = Rngs::with_seed(20261130);
    let mut ctx2 = Ctx { fonts: &mut eng.fonts, rng: &mut rng2, fs: &eng.fs, dpi };
    let placed = load_text(&mut ctx2, &el, &d).map_err(|e| e.to_string())?;
    let world_px = placed.world_paths();
    let polys: Vec<Vec<[f32; 2]>> = paths_to_polylines(&world_px)
        .into_iter()
        .map(|seg| seg.into_iter().map(|[px, py]| [px2mm(px, dpi), px2mm(py, dpi)]).collect())
        .collect();
    let w_mm = px2mm(el.width().unwrap_or(240.0) as f32, dpi).max(12.0);
    let h_mm = px2mm(el.height().unwrap_or(48.0) as f32, dpi).max(10.0);
    Ok(FontTextPreviewResp { width_mm: w_mm, height_mm: h_mm, polylines_mm: polys })
}

#[tauri::command]
fn import_document_text(path: String, encoding: Option<String>) -> Result<String, String> {
    let bytes = std::fs::read(&path).map_err(|e| format!("读取文档失败：{e}"))?;
    bh_excel::extract_document_text(&bytes, encoding.as_deref()).map_err(|e| e.to_string())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpsertTextReq {
    id: Option<usize>,
    name: String,
    text: String,
    x_mm: f32,
    y_mm: f32,
    width_mm: f32,
    size_mm: f32,
    space_mm: f32,
    line_gap_offset_mm: f32,
    rotation_deg: f32,
    fonts: Vec<String>,
    chances: Vec<i32>,
    auto_gp: bool,
    gp_num: i32,
    first_line_align: LineAlign,
    #[serde(default)]
    charset: Option<String>,
}

#[tauri::command]
fn excel_upsert_text(state: State<'_, SharedState>, req: UpsertTextReq) -> Result<ExcelCanvasSnapshot, String> {
    if req.text.trim().is_empty() {
        return Err("文字内容不能为空".into());
    }
    let profile_charset = state
        .inner
        .lock()
        .ok()
        .and_then(|i| i.profile.word_format.charset.clone());
    {
        let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        let existing_el = req.id.and_then(|idx| doc.template.items.get(idx).cloned());
        if existing_el
            .as_ref()
            .and_then(|b| b.extra.get("locked"))
            .and_then(Value::as_bool)
            == Some(true)
        {
            return Err("该元素已锁定，请先右键解锁后再编辑".into());
        }
        let Some(eng) = doc.engine.as_mut() else {
            return Err("未找到 gcodeFonts 字体目录，无法排版文字框".into());
        };
        let dpi = eng.canvas.dpi;
        let d = eng.d.clone();
        let mut pi = existing_el
            .as_ref()
            .and_then(|b| b.page_info(&d))
            .and_then(Result::ok)
            .unwrap_or_else(|| PageInfo::defaults(&d));
        pi.name = Some(req.name.clone());
        pi.line_gap = req.size_mm.max(0.1);
        pi.space = req.space_mm;
        pi.line_gap_offset = req.line_gap_offset_mm;
        pi.line_num = 0;
        pi.font_size = 100.0;
        pi.page_width = req.width_mm.max(5.0);
        pi.page_height = 500.0;
        let fonts = if req.fonts.is_empty() {
            eng.fonts.file_names().next().into_iter().collect()
        } else {
            eng.fonts.resolve_missing(&req.fonts)
        };
        let chances = if req.chances.len() == fonts.len() {
            req.chances.iter().map(|&c| c.max(0)).collect()
        } else {
            vec![20; fonts.len().max(1)]
        };
        pi.font_path = Some(fonts);
        pi.font_chance = Some(chances);
        let existing_fmt = existing_el
            .as_ref()
            .and_then(|b| b.content_format(&d))
            .and_then(Result::ok);
        let resolved_charset = req
            .charset
            .filter(|s| !s.trim().is_empty())
            .or_else(|| existing_fmt.as_ref().and_then(|f| f.charset.clone()))
            .or(profile_charset)
            .or_else(|| Some("GBK".into()));
        let base_extra = existing_fmt.map(|f| f.extra).unwrap_or_default();
        let fmt = WordContentFormat {
            charset: resolved_charset,
            auto_gp: req.auto_gp,
            gp_num: req.gp_num.max(0),
            first_line_align: Some(req.first_line_align),
            extra: base_extra,
        };
        let mut el = {
            let mut ctx = Ctx { fonts: &mut eng.fonts, rng: &mut eng.rng, fs: &eng.fs, dpi };
            let mut tb = TextBox::create(&mut ctx, pi, &req.text, fmt).ok_or("所选字体无法排印这些字符")?;
            let limit = mm2px(req.width_mm.max(5.0), dpi) - 1.0;
            if tb.width() > limit {
                let dx = limit - tb.width();
                tb.resize(&mut ctx, dx, 0.0);
            }
            tb.to_element(&req.name, mm2px(req.x_mm, dpi), mm2px(req.y_mm, dpi), req.rotation_deg.to_radians())
        };
        el.extra.insert("maxWidthMm".into(), json!(req.width_mm.max(5.0)));
        if existing_el.as_ref().and_then(|b| b.extra.get("locked")).and_then(Value::as_bool) == Some(true) {
            el.extra.insert("locked".into(), json!(true));
        }
        let norm = doc.normalize_element(el)?;
        doc.push_undo();
        let focus_idx = match req.id {
            Some(idx) if idx < doc.template.items.len() => {
                doc.template.items[idx] = norm;
                idx
            }
            _ => {
                doc.template.items.push(norm);
                doc.template.items.len() - 1
            }
        };
        drop(doc);
        render_excel_snapshot_with_focus(&state, Some(focus_idx))
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FormulaPreviewResp {
    width_mm: f64,
    height_mm: f64,
    paths: Vec<Vec<[f64; 2]>>,
}

#[tauri::command]
fn excel_preview_formula(latex: String, size_mm: f64) -> Result<FormulaPreviewResp, String> {
    let f = bh_formula::outline_mm(&latex, size_mm)?;
    Ok(FormulaPreviewResp { width_mm: f.width, height_mm: f.height, paths: f.paths })
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
fn excel_upsert_formula(
    state: State<'_, SharedState>,
    id: Option<usize>,
    name: String,
    latex: String,
    size_mm: f64,
    x_mm: f32,
    y_mm: f32,
    rotation_deg: f32,
) -> Result<ExcelCanvasSnapshot, String> {
    let f = bh_formula::outline_mm(&latex, size_mm)?;
    {
        let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        let was_locked = id
            .and_then(|idx| doc.template.items.get(idx))
            .and_then(|b| b.extra.get("locked"))
            .and_then(Value::as_bool)
            == Some(true);
        if was_locked {
            return Err("该元素已锁定，请先右键解锁后再编辑".into());
        }
        let dpi = doc.engine.as_ref().map_or(96, |e| e.canvas.dpi);
        let mut extra = Map::new();
        extra.insert("latex".into(), json!(latex));
        extra.insert("sizeMm".into(), json!(size_mm));
        extra.insert("width".into(), json!(mm2px(f.width as f32, dpi) as f64));
        extra.insert("height".into(), json!(mm2px(f.height as f32, dpi) as f64));
        let el = Element {
            kind_name: Some("formula".into()),
            name: Some(if name.is_empty() { "公式".into() } else { name }),
            x: mm2px(x_mm, dpi) as f64,
            y: mm2px(y_mm, dpi) as f64,
            rotation: Some(rotation_deg.to_radians() as f64),
            page_info: None,
            extra,
        };
        let norm = doc.normalize_element(el)?;
        doc.push_undo();
        let focus_idx = match id {
            Some(idx) if idx < doc.template.items.len() => {
                doc.template.items[idx] = norm;
                idx
            }
            _ => {
                doc.template.items.push(norm);
                doc.template.items.len() - 1
            }
        };
        drop(doc);
        render_excel_snapshot_with_focus(&state, Some(focus_idx))
    }
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
fn excel_upsert_vector(
    state: State<'_, SharedState>,
    id: Option<usize>,
    name: String,
    shape: String,
    closed: bool,
    line_width: f64,
    pts: Vec<[f64; 2]>,
    polys: Vec<Vec<[f64; 2]>>,
    x_mm: f32,
    y_mm: f32,
    rotation_deg: f32,
) -> Result<ExcelCanvasSnapshot, String> {
    {
        let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        let was_locked = id
            .and_then(|idx| doc.template.items.get(idx))
            .and_then(|b| b.extra.get("locked"))
            .and_then(Value::as_bool)
            == Some(true);
        if was_locked {
            return Err("该元素已锁定，请先右键解锁后再编辑".into());
        }
        let dpi = doc.engine.as_ref().map_or(96, |e| e.canvas.dpi);
        let mut extra = Map::new();
        extra.insert("shape".into(), json!(shape));
        extra.insert("closed".into(), json!(closed));
        extra.insert("lineWidth".into(), json!(line_width));
        if !pts.is_empty() {
            extra.insert("pts".into(), json!(pts));
        }
        if !polys.is_empty() {
            extra.insert("polys".into(), json!(polys));
        }
        let el = Element {
            kind_name: Some("vector".into()),
            name: Some(if name.is_empty() { "矢量图形".into() } else { name }),
            x: mm2px(x_mm, dpi) as f64,
            y: mm2px(y_mm, dpi) as f64,
            rotation: Some(rotation_deg.to_radians() as f64),
            page_info: None,
            extra,
        };
        let norm = doc.normalize_element(el)?;
        doc.push_undo();
        let focus_idx = match id {
            Some(idx) if idx < doc.template.items.len() => {
                doc.template.items[idx] = norm;
                idx
            }
            _ => {
                doc.template.items.push(norm);
                doc.template.items.len() - 1
            }
        };
        drop(doc);
        render_excel_snapshot_with_focus(&state, Some(focus_idx))
    }
}

#[tauri::command]
fn excel_import_svg_element(
    state: State<'_, SharedState>,
    path: String,
    x_mm: Option<f32>,
    y_mm: Option<f32>,
    target_width_mm: Option<f32>,
) -> Result<ExcelCanvasSnapshot, String> {
    let bytes = std::fs::read(&path).map_err(|e| format!("读取 SVG 失败：{e}"))?;
    let decoded = encoding_rs_gbk_fallback(&bytes);
    let mut svg_paths = {
        let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
        bh_svg::svg_tab_paths(&decoded, &SvgOpts { reverse_y: false, ..SvgOpts::default() }, &inner.ttf_fonts)
            .map_err(|e| e.to_string())?
    };
    if svg_paths.is_empty() {
        return Err("SVG 内没有可提取的图形路径".into());
    }
    let q = bh_svg::jpath::bounds_of(&svg_paths);
    let w0 = (q[2] - q[0]).max(0.01);
    let h0 = (q[3] - q[1]).max(0.01);
    for p in &mut svg_paths {
        p.translate(-q[0], -q[1]);
    }
    // 未指定尺寸时按当前纸张宽高的 80% 等比适配并水平垂直居中
    let (page_w_mm, page_h_mm) = {
        let doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        match &doc.engine {
            Some(eng) => {
                let (pw_cm, ph_cm) = if eng.canvas.landscape {
                    (eng.canvas.height_cm, eng.canvas.width_cm)
                } else {
                    (eng.canvas.width_cm, eng.canvas.height_cm)
                };
                ((pw_cm * 10.0).max(20.0), (ph_cm * 10.0).max(20.0))
            }
            None => (210.0, 297.0),
        }
    };
    let s = if let Some(tw) = target_width_mm.filter(|&v| v > 1.0) {
        tw / w0
    } else {
        let sx = (page_w_mm * 0.8) / w0;
        let sy = (page_h_mm * 0.8) / h0;
        sx.min(sy).clamp(0.001, 1000.0)
    };
    for p in &mut svg_paths {
        p.scale(s, s);
    }
    let final_w = w0 * s;
    let final_h = h0 * s;
    let place_x = x_mm.unwrap_or_else(|| ((page_w_mm - final_w) * 0.5).max(0.0));
    let place_y = y_mm.unwrap_or_else(|| ((page_h_mm - final_h) * 0.5).max(0.0));
    let mut polys: Vec<Vec<[f64; 2]>> = Vec::new();
    for p in &svg_paths {
        let gp = GcodePath { coords: p.xy.clone(), types: p.kinds.clone() };
        for seg in paths_to_polylines(&[gp]) {
            polys.push(seg.into_iter().map(|[x, y]| [x as f64, y as f64]).collect());
        }
    }
    let stem = Path::new(&path).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "SVG".into());
    excel_upsert_vector(state, None, stem, "svg".into(), false, 0.4, Vec::new(), polys, place_x, place_y, 0.0)
}

#[tauri::command]
fn excel_preview_flow(
    state: State<'_, SharedState>,
    diagram_json: String,
    write_text: Option<bool>,
) -> Result<FormulaPreviewResp, String> {
    let diag = Diagram::from_json(&diagram_json);
    let [w, h] = diag.tight_bounds();
    let paths = if write_text.unwrap_or(true) {
        if let Ok(mut doc) = state.doc.lock() {
            if let Some(eng) = doc.engine.as_mut() {
                let mut rng = Rngs::with_seed(20261130);
                let mut ctx = Ctx { fonts: &mut eng.fonts, rng: &mut rng, fs: &eng.fs, dpi: eng.canvas.dpi };
                diag.to_rich_paths(&mut ctx)
            } else {
                diag.to_paths()
            }
        } else {
            diag.to_paths()
        }
    } else {
        diag.to_paths()
    };
    Ok(FormulaPreviewResp { width_mm: w, height_mm: h, paths })
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
fn excel_upsert_flow(
    state: State<'_, SharedState>,
    id: Option<usize>,
    name: String,
    diagram_json: String,
    scale: f64,
    x_mm: f32,
    y_mm: f32,
    rotation_deg: f32,
    write_text: Option<bool>,
) -> Result<ExcelCanvasSnapshot, String> {
    let diag = Diagram::from_json(&diagram_json);
    let [bw, bh] = diag.tight_bounds();
    {
        let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        let was_locked = id
            .and_then(|idx| doc.template.items.get(idx))
            .and_then(|b| b.extra.get("locked"))
            .and_then(Value::as_bool)
            == Some(true);
        if was_locked {
            return Err("该元素已锁定，请先右键解锁后再编辑".into());
        }
        let dpi = doc.engine.as_ref().map_or(96, |e| e.canvas.dpi);
        let sc = scale.clamp(0.1, 10.0);
        let mut extra = Map::new();
        extra.insert("diagram".into(), json!(diag.to_json()));
        extra.insert("scale".into(), json!(sc));
        extra.insert("width".into(), json!(mm2px((bw * sc) as f32, dpi) as f64));
        extra.insert("height".into(), json!(mm2px((bh * sc) as f32, dpi) as f64));
        if write_text.unwrap_or(true) {
            extra.insert("writeText".into(), json!(true));
        }
        let el = Element {
            kind_name: Some("flow".into()),
            name: Some(if name.is_empty() { "流程图".into() } else { name }),
            x: mm2px(x_mm, dpi) as f64,
            y: mm2px(y_mm, dpi) as f64,
            rotation: Some(rotation_deg.to_radians() as f64),
            page_info: None,
            extra,
        };
        let norm = doc.normalize_element(el)?;
        doc.push_undo();
        let focus_idx = match id {
            Some(idx) if idx < doc.template.items.len() => {
                doc.template.items[idx] = norm;
                idx
            }
            _ => {
                doc.template.items.push(norm);
                doc.template.items.len() - 1
            }
        };
        drop(doc);
        render_excel_snapshot_with_focus(&state, Some(focus_idx))
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ParsedSheetResp {
    sheet_names: Vec<String>,
    selected_index: usize,
    cols: usize,
    rows: usize,
    data: Vec<Vec<Option<String>>>,
    col_widths_px: Vec<f32>,
    row_heights_px: Vec<f32>,
    merges: Vec<Value>,
}

#[tauri::command]
fn excel_parse_table_file(
    path: String,
    sheet_index: usize,
    red_only: bool,
    auto_gp: bool,
    gp_num: usize,
) -> Result<ParsedSheetResp, String> {
    let wb = bh_excel::open(&path).map_err(|e| e.to_string())?;
    let sheet_names: Vec<String> = wb.sheets.iter().map(|s| s.name.clone()).collect();
    if wb.sheets.is_empty() {
        return Err("文件中没有找到工作表或 Word 表格".into());
    }
    let idx = sheet_index.min(wb.sheets.len() - 1);
    let mut imported = import_sheet_with_options(&wb, idx, 96, red_only)
        .map_err(|e| e.to_string())?
        .filter(|imp| !imp.data.is_empty() && (!red_only || imp.has_any_text()))
        .ok_or("所选表格没有可导入内容（若勾选了“只导入红字”，请确认单元格内含红色文字，或取消勾选导入全部文字）")?;
    if auto_gp {
        imported.apply_auto_paragraph(gp_num as i32);
    }
    let merges: Vec<Value> = imported
        .merges
        .iter()
        .map(|m| json!({ "firstRow": m.first_row, "lastRow": m.last_row, "firstCol": m.first_col, "lastCol": m.last_col }))
        .collect();
    Ok(ParsedSheetResp {
        sheet_names,
        selected_index: idx,
        cols: imported.widths.len(),
        rows: imported.heights.len(),
        data: imported.data,
        col_widths_px: imported.widths,
        row_heights_px: imported.heights,
        merges,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpsertSheetReq {
    id: Option<usize>,
    name: String,
    x_mm: f32,
    y_mm: f32,
    rotation_deg: f32,
    col_widths_px: Vec<f32>,
    row_heights_px: Vec<f32>,
    all_data: Vec<Vec<Option<String>>>,
    merges: Vec<Value>,
    output_border: bool,
    page_line_num: usize,
    page_index: usize,
    font_size_mm: f32,
    space_mm: f32,
    line_gap_offset_mm: Option<f32>,
    #[serde(default)]
    cell_rotation_deg: f32,
    #[serde(default)]
    align_offset_x: f32,
    #[serde(default)]
    align_offset_x_max: f32,
    #[serde(default)]
    align_offset_y: f32,
    #[serde(default)]
    align_offset_y_max: f32,
    content_align: String,
    fonts: Vec<String>,
    #[serde(default)]
    chances: Vec<i32>,
    red_only: Option<bool>,
    /// 标准 表格弹窗「格式化更新」：全部格子统一成弹窗里的整表格式。默认（「更新表格」）保留单独设置过格式的格子。
    format_all: Option<bool>,
    /// 「自动段落」：添加 / 更新时对全部格子（含手动输入的）每段缩进 `gp_num` 个制表符。
    #[serde(default)]
    auto_gp: bool,
    #[serde(default)]
    gp_num: usize,
}

/// 「更新表格」时的每格格式 `infos[列][行]`。
///
/// - 和旧的整表格式相同的格子（比较时忽略 `name`、`pageWidth`、`pageHeight`，这三项由整表与格子尺寸决定）
///   跟着新的整表格式 `new_base` 走；
/// - 单独设置过格式的格子按 `[列][行]` 位置原样保留；超出旧表范围的新格子用 `new_base`。
///
/// 和 标准差异：标准「更新」连没单独设置过的格子也保持旧格式，改了字号要点「格式化更新」才生效；
/// 这里只保留真正单独设置过的格子，整表参数照常生效。旧表没有 `infos`、或没有任何单独设置的格子时返回
/// `None`（由 `normalize_element` 按整表格式补齐）。
#[cfg(test)]
pub(crate) fn merged_cell_infos(existing: &Element, new_base: &PageInfo, d: &DefaultConfig, cols: usize, rows: usize) -> Option<Value> {
    let old_infos = existing.extra.get("infos")?.as_array()?;
    let old_base = existing.page_info(d).and_then(Result::ok)?;
    let strip = |p: &PageInfo| {
        let mut q = p.clone();
        q.name = None;
        q.page_width = 0.0;
        q.page_height = 0.0;
        q
    };
    let old_key = strip(&old_base);
    let new_json = serde_json::to_value(new_base).ok()?;
    let mut customized = false;
    let grid: Vec<Value> = (0..cols)
        .map(|c| {
            Value::Array(
                (0..rows)
                    .map(|r| {
                        let cell = old_infos.get(c).and_then(|col| col.get(r));
                        match cell.and_then(|v| bh_config::from_value_with(v.clone(), PageInfo::defaults(d)).ok()) {
                            Some(p) if strip(&p) != old_key => {
                                customized = true;
                                serde_json::to_value(&p).unwrap_or_else(|_| new_json.clone())
                            }
                            _ => new_json.clone(),
                        }
                    })
                    .collect(),
            )
        })
        .collect();
    customized.then_some(Value::Array(grid))
}

/// 分页与整表通用的每格定制格式合并：同时维护全表 `allInfos[cols][total_rows]` 与当前页 `infos[cols][page_rows]`，
/// 使分页表格切换 `pageIndex` 或更新整表参数时不丢失其他分页的单格定制格式。
pub(crate) fn merged_sheet_infos_for_page(
    existing: &Element,
    new_base: &PageInfo,
    d: &DefaultConfig,
    cols: usize,
    total_rows: usize,
    row_offset: usize,
    page_rows: usize,
) -> Option<(Value, Value)> {
    let old_all = existing.extra.get("allInfos").and_then(Value::as_array);
    let old_page = existing.extra.get("infos").and_then(Value::as_array);
    if old_all.is_none() && old_page.is_none() {
        return None;
    }
    let old_base = existing.page_info(d).and_then(Result::ok)?;
    let old_pln = existing.extra.get("pageLineNum").and_then(Value::as_u64).unwrap_or(0) as usize;
    let old_pidx = existing.extra.get("pageIndex").and_then(Value::as_u64).unwrap_or(0) as usize;
    let old_row_off = if old_pln > 0 { old_pidx * old_pln } else { 0 };

    let strip = |p: &PageInfo| {
        let mut q = p.clone();
        q.name = None;
        q.page_width = 0.0;
        q.page_height = 0.0;
        q
    };
    let old_key = strip(&old_base);
    let new_json = serde_json::to_value(new_base).ok()?;
    let mut customized = false;

    let all_grid: Vec<Vec<Value>> = (0..cols)
        .map(|c| {
            (0..total_rows)
                .map(|gr| {
                    let from_page = gr
                        .checked_sub(old_row_off)
                        .and_then(|pr| old_page.and_then(|arr| arr.get(c)).and_then(|col| col.get(pr)));
                    let from_all = old_all.and_then(|arr| arr.get(c)).and_then(|col| col.get(gr));
                    let cell = from_page.or(from_all);
                    match cell.and_then(|v| bh_config::from_value_with(v.clone(), PageInfo::defaults(d)).ok()) {
                        Some(p) if strip(&p) != old_key => {
                            customized = true;
                            serde_json::to_value(&p).unwrap_or_else(|_| new_json.clone())
                        }
                        _ => new_json.clone(),
                    }
                })
                .collect()
        })
        .collect();

    if !customized {
        return None;
    }

    let page_grid: Vec<Value> = (0..cols)
        .map(|c| {
            Value::Array(
                (0..page_rows)
                    .map(|pr| {
                        all_grid
                            .get(c)
                            .and_then(|col| col.get(row_offset + pr))
                            .cloned()
                            .unwrap_or_else(|| new_json.clone())
                    })
                    .collect(),
            )
        })
        .collect();
    let all_val = Value::Array(all_grid.into_iter().map(Value::Array).collect());
    Some((all_val, Value::Array(page_grid)))
}

#[tauri::command]
fn excel_upsert_sheet(state: State<'_, SharedState>, req: UpsertSheetReq) -> Result<ExcelCanvasSnapshot, String> {
    let total_rows = req.all_data.len();
    let max_row_cols = req.all_data.iter().map(Vec::len).max().unwrap_or(0);
    let cols = req.col_widths_px.len().max(max_row_cols);
    if total_rows == 0 || cols == 0 {
        return Err("表格行列数不能为 0".into());
    }
    let mut all_data_norm = req.all_data;
    for row in &mut all_data_norm {
        row.resize(cols, None);
        if req.auto_gp {
            for cell in row.iter_mut().flatten() {
                *cell = ImportedSheet::auto_paragraph_text(cell, req.gp_num.clamp(1, 5));
            }
        }
    }
    let mut col_widths = req.col_widths_px.clone();
    col_widths.resize(cols, 90.0);
    for w in &mut col_widths {
        if !w.is_finite() || *w <= 0.0 {
            *w = 90.0;
        }
    }
    let mut full_heights = req.row_heights_px.clone();
    full_heights.resize(total_rows, 0.0);
    let max_r = (total_rows as i32) - 1;
    let max_c = (cols as i32) - 1;
    let all_ranges: Vec<ExcelRange> = req
        .merges
        .iter()
        .filter_map(|r| {
            let gi = |k: &str| r.get(k).and_then(Value::as_i64).unwrap_or(0).max(0) as i32;
            let fr = gi("firstRow");
            let fc = gi("firstCol");
            if fr > max_r || fc > max_c {
                return None;
            }
            let lr = gi("lastRow").min(max_r).max(fr);
            let lc = gi("lastCol").min(max_c).max(fc);
            if lr == fr && lc == fc {
                return None;
            }
            Some(ExcelRange {
                first_row: fr,
                last_row: lr,
                first_col: fc,
                last_col: lc,
            })
        })
        .collect();
    let norm_merges_json: Vec<Value> = all_ranges
        .iter()
        .map(|m| json!({ "firstRow": m.first_row, "lastRow": m.last_row, "firstCol": m.first_col, "lastCol": m.last_col }))
        .collect();

    {
        let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        let existing_el = req.id.and_then(|idx| doc.template.items.get(idx).cloned());
        if existing_el
            .as_ref()
            .and_then(|b| b.extra.get("locked"))
            .and_then(Value::as_bool)
            == Some(true)
        {
            return Err("该元素已锁定，请先右键解锁后再编辑".into());
        }
        let dpi = doc.engine.as_ref().map_or(96, |e| e.canvas.dpi);
        let d = doc.engine.as_ref().map(|e| e.d.clone()).unwrap_or_default();
        let mut pi = existing_el
            .as_ref()
            .and_then(|b| b.page_info(&d))
            .and_then(Result::ok)
            .unwrap_or_else(|| PageInfo::defaults(&d));
        let next_line_gap = req.font_size_mm.max(0.1);
        pi.name = Some(req.name.clone());
        pi.line_gap = next_line_gap;
        pi.space = req.space_mm;
        pi.line_gap_offset = req.line_gap_offset_mm.unwrap_or(1.0);
        pi.rotation = req.cell_rotation_deg;
        pi.align_offset_x = req.align_offset_x;
        pi.align_offset_x_max = req.align_offset_x_max;
        pi.align_offset_y = req.align_offset_y;
        pi.align_offset_y_max = req.align_offset_y_max;
        pi.font_size = 100.0;
        pi.content_align = serde_json::from_value(Value::String(req.content_align)).ok();
        let fonts = if req.fonts.is_empty() {
            doc.engine.as_ref().and_then(|e| e.fonts.file_names().next()).into_iter().collect()
        } else {
            doc.engine.as_mut().map_or_else(|| req.fonts.clone(), |e| e.fonts.resolve_missing(&req.fonts))
        };
        let chances = if req.chances.len() == fonts.len() {
            req.chances.iter().map(|&c| c.max(0)).collect()
        } else {
            vec![20; fonts.len().max(1)]
        };
        pi.font_chance = Some(chances);
        pi.font_path = Some(fonts);

        // 当存在自动行高（`<= 0`，如 `.docx` 默认无 trHeight 的表格）时，按实际排印字高自动测算行高
        if full_heights.iter().any(|&h| h <= 0.0) {
            if let Some(eng) = doc.engine.as_mut() {
                let mut rng = Rngs::with_seed(20261130);
                let mut ctx = Ctx { fonts: &mut eng.fonts, rng: &mut rng, fs: &eng.fs, dpi };
                let (measured_w, measured_h) = import_sizes(&mut ctx, &all_data_norm, &pi, Some(&full_heights), Some(&col_widths));
                col_widths = measured_w;
                full_heights = measured_h;
            }
            for h in &mut full_heights {
                if !h.is_finite() || *h <= 0.0 {
                    *h = 34.0;
                }
            }
        }

        let full_sheet = ImportedSheet {
            data: all_data_norm.clone(),
            merges: all_ranges,
            heights: full_heights.clone(),
            widths: col_widths.clone(),
        };
        let (sliced, actual_page_index) = if req.page_line_num > 0 && req.page_line_num < total_rows {
            let pages = full_sheet.page_count(req.page_line_num);
            let clamped_idx = req.page_index.min(pages.saturating_sub(1));
            (full_sheet.page_slice(req.page_line_num, clamped_idx), clamped_idx)
        } else {
            (full_sheet, 0)
        };
        let page_rows = sliced.data.len();
        let page_merges_json: Vec<Value> = sliced
            .merges
            .iter()
            .map(|m| json!({ "firstRow": m.first_row, "lastRow": m.last_row, "firstCol": m.first_col, "lastCol": m.last_col }))
            .collect();

        let mut extra = Map::new();
        extra.insert("col".into(), json!(cols));
        extra.insert("row".into(), json!(page_rows));
        extra.insert("cellWidth".into(), json!(sliced.widths));
        extra.insert("cellHeight".into(), json!(sliced.heights));
        extra.insert("data".into(), json!(sliced.data));
        extra.insert("allData".into(), json!(all_data_norm));
        extra.insert("allRowHeights".into(), json!(full_heights));
        extra.insert("allCellRange".into(), Value::Array(norm_merges_json));
        extra.insert("cellRange".into(), Value::Array(page_merges_json));
        let row_offset = if req.page_line_num > 0 && req.page_line_num < total_rows {
            actual_page_index * req.page_line_num
        } else {
            0
        };
        extra.insert("outputBorder".into(), json!(req.output_border));
        extra.insert("pageLineNum".into(), json!(req.page_line_num));
        extra.insert("pageIndex".into(), json!(actual_page_index));
        if !req.format_all.unwrap_or(false) {
            if let Some((all_infos, page_infos)) = existing_el.as_ref().and_then(|old| {
                merged_sheet_infos_for_page(old, &pi, &d, cols, total_rows, row_offset, page_rows)
            }) {
                extra.insert("allInfos".into(), all_infos);
                extra.insert("infos".into(), page_infos);
            }
        }
        if let Some(ro) = req.red_only {
            extra.insert("redOnly".into(), json!(ro));
        }
        if existing_el.as_ref().and_then(|b| b.extra.get("locked")).and_then(Value::as_bool) == Some(true) {
            extra.insert("locked".into(), json!(true));
        }

        let el = Element {
            kind_name: Some("sheet".into()),
            name: Some(if req.name.is_empty() { "表格".into() } else { req.name }),
            x: mm2px(req.x_mm, dpi) as f64,
            y: mm2px(req.y_mm, dpi) as f64,
            rotation: Some(req.rotation_deg.to_radians() as f64),
            page_info: serde_json::to_value(&pi).ok(),
            extra,
        };
        let norm = doc.normalize_element(el)?;
        doc.push_undo();
        let focus_idx = match req.id {
            Some(idx) if idx < doc.template.items.len() => {
                doc.template.items[idx] = norm;
                idx
            }
            _ => {
                doc.template.items.push(norm);
                doc.template.items.len() - 1
            }
        };
        drop(doc);
        render_excel_snapshot_with_focus(&state, Some(focus_idx))
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BatchSheetExportResp {
    written_files: Vec<String>,
    skipped_sheets: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BatchWorkbookInspectResp {
    sheet_count: usize,
    sheet_names: Vec<String>,
    matching_count: usize,
    default_prefix: String,
}

#[tauri::command]
fn excel_inspect_batch_workbook(
    state: State<'_, SharedState>,
    workbook_path: String,
    sheet_element_id: usize,
    red_only: bool,
) -> Result<BatchWorkbookInspectResp, String> {
    let wb = bh_excel::open(&workbook_path).map_err(|e| e.to_string())?;
    let want_rc = {
        let doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        doc.template.items.get(sheet_element_id).map(|el| {
            let page_r = el.extra.get("row").and_then(Value::as_u64).unwrap_or(0) as usize;
            let full_r = el
                .extra
                .get("allData")
                .and_then(Value::as_array)
                .map(Vec::len)
                .filter(|&n| n > 0)
                .unwrap_or(page_r);
            (full_r, el.extra.get("col").and_then(Value::as_u64).unwrap_or(0) as usize)
        })
    };
    let mut matching_count = 0usize;
    let mut sheet_names = Vec::with_capacity(wb.sheets.len());
    for (si, sh) in wb.sheets.iter().enumerate() {
        sheet_names.push(sh.name.clone());
        if let Ok(Some(imp)) = import_sheet_with_options(&wb, si, 96, red_only) {
            if !imp.data.is_empty() && (!red_only || imp.has_any_text()) {
                let cmax = imp.data.iter().map(Vec::len).max().unwrap_or(0);
                if want_rc.is_none_or(|(wr, wc)| wr == 0 || wc == 0 || (imp.data.len() == wr && cmax == wc)) {
                    matching_count += 1;
                }
            }
        }
    }
    let default_prefix = Path::new(&workbook_path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "batch".into());
    Ok(BatchWorkbookInspectResp {
        sheet_count: wb.sheets.len(),
        sheet_names,
        matching_count,
        default_prefix,
    })
}

#[tauri::command]
fn excel_toggle_sheet_border(state: State<'_, SharedState>, id: usize) -> Result<ExcelCanvasSnapshot, String> {
    {
        let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        let Some(el) = doc.template.items.get(id) else {
            return Err("未找到指定表格元素".into());
        };
        if el.extra.get("locked").and_then(Value::as_bool) == Some(true) {
            return Err("该表格已锁定，请先解锁后再修改".into());
        }
        let next = !el.extra.get("outputBorder").and_then(Value::as_bool).unwrap_or(false);
        doc.push_undo();
        if let Some(el_mut) = doc.template.items.get_mut(id) {
            el_mut.extra.insert("outputBorder".into(), json!(next));
        }
        doc.bump_revision();
    }
    render_excel_snapshot_with_focus(&state, Some(id))
}

#[tauri::command]
fn excel_batch_export_sheets(
    state: State<'_, SharedState>,
    workbook_path: String,
    output_dir: String,
    sheet_element_id: usize,
    red_only: bool,
    prefix: Option<String>,
) -> Result<BatchSheetExportResp, String> {
    let wb = bh_excel::open(&workbook_path).map_err(|e| e.to_string())?;
    let mut candidate_names = Vec::with_capacity(wb.sheets.len());
    let mut sheets_data = Vec::with_capacity(wb.sheets.len());
    for (si, sh) in wb.sheets.iter().enumerate() {
        candidate_names.push(sh.name.clone());
        match import_sheet_with_options(&wb, si, 96, red_only) {
            Ok(Some(imp)) if !imp.data.is_empty() && (!red_only || imp.has_any_text()) => {
                sheets_data.push(imp.data);
            }
            _ => {
                // 空表或“仅导入红色文字”下无红字的工作表以空数组占位，保持 1-based 工作表序号对齐并计入 skipped_sheets
                sheets_data.push(Vec::new());
            }
        }
    }
    let (profile, d) = {
        let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
        (inner.profile.clone(), inner.default_cfg.clone())
    };
    let (gs, dialect) = build_gcode_params(&profile);
    let gopt = GcodeOpts { near_dst: profile.settings.near_dst, sort: false };
    let raw_stem = prefix
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            Path::new(&workbook_path)
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "batch".into())
        });
    let stem: String = raw_stem
        .chars()
        .map(|c| if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') { '_' } else { c })
        .collect();
    let stem = if stem.trim().is_empty() { "batch".to_string() } else { stem };
    let (res, skipped_sheets) = {
        let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        let items = doc.template.items.clone();
        let origin_offset_px = template_origin_offset_px(&doc.template);
        let want_rc = items.get(sheet_element_id).map(|el| {
            let page_r = el.extra.get("row").and_then(Value::as_u64).unwrap_or(0) as usize;
            let full_r = el
                .extra
                .get("allData")
                .and_then(Value::as_array)
                .map(Vec::len)
                .filter(|&n| n > 0)
                .unwrap_or(page_r);
            (
                full_r,
                el.extra.get("col").and_then(Value::as_u64).unwrap_or(0) as usize,
            )
        });
        let skipped: Vec<String> = match want_rc {
            Some((wr, wc)) if wr > 0 && wc > 0 => sheets_data
                .iter()
                .zip(candidate_names.iter())
                .filter(|(td, _)| td.len() != wr || td.iter().map(Vec::len).max().unwrap_or(0) != wc)
                .map(|(_, nm)| nm.clone())
                .collect(),
            _ => candidate_names,
        };
        let Some(eng) = doc.engine.as_mut() else {
            return Err("未加载字体目录，无法批量导出".into());
        };
        let mut batch_canvas = eng.canvas.clone();
        batch_canvas.origin_offset = origin_offset_px;
        let mut rng = Rngs::with_seed(now_ms());
        let batch = batch_export_sheets(
            &items,
            sheet_element_id,
            &sheets_data,
            &mut eng.fonts,
            &mut rng,
            &eng.fs,
            &batch_canvas,
            &d,
            gopt,
            &gs,
            &dialect,
            &stem,
        )
        .map_err(|e| e.to_string())?;
        (batch, skipped)
    };
    let out_root = Path::new(&output_dir);
    std::fs::create_dir_all(out_root).map_err(|e| e.to_string())?;
    let mut written_files = Vec::new();
    for item in &res.items {
        let fp = out_root.join(&item.file_name);
        std::fs::write(&fp, &item.gcode).map_err(|e| e.to_string())?;
        written_files.push(fp.display().to_string());
    }
    Ok(BatchSheetExportResp { written_files, skipped_sheets })
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
enum BoxTransformOp {
    Move { x_mm: f32, y_mm: f32 },
    Rotate {
        rotation_deg: f32,
        #[serde(default)]
        x_mm: Option<f32>,
        #[serde(default)]
        y_mm: Option<f32>,
    },
    Resize {
        new_w_mm: f32,
        new_h_mm: f32,
        #[serde(default)]
        auto_height: bool,
    },
    SetSheetPage { page_index: usize },
    Rename { name: String },
    ToggleLock,
    Delete,
    Duplicate,
    BringToFront,
    SendToBack,
    BringForward,
    SendBackward,
    Paste { element: Element },
}

fn switch_sheet_element_page(el: &Element, target_page_index: usize, d: &DefaultConfig) -> Option<Element> {
    if el.kind() != ElementKind::Sheet {
        return None;
    }
    let page_line_num = el.extra.get("pageLineNum").and_then(Value::as_u64).unwrap_or(0) as usize;
    let all_data: Vec<Vec<Option<String>>> = el
        .extra
        .get("allData")
        .or_else(|| el.extra.get("data"))
        .and_then(|v| serde_json::from_value(v.clone()).ok())?;
    let total_rows = all_data.len();
    if page_line_num == 0 || total_rows <= page_line_num {
        return None;
    }
    let cols = el
        .extra
        .get("col")
        .and_then(Value::as_u64)
        .map(|v| v as usize)
        .unwrap_or_else(|| all_data.iter().map(Vec::len).max().unwrap_or(1))
        .max(1);
    let widths: Vec<f32> = el
        .extra
        .get("cellWidth")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_else(|| vec![90.0; cols]);
    let mut full_heights: Vec<f32> = el
        .extra
        .get("allRowHeights")
        .or_else(|| el.extra.get("cellHeight"))
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_else(|| vec![36.0; total_rows]);
    while full_heights.len() < total_rows {
        full_heights.push(36.0);
    }
    full_heights.truncate(total_rows);
    let merges_raw: Vec<Value> = el
        .extra
        .get("allCellRange")
        .or_else(|| el.extra.get("cellRange"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let merges: Vec<ExcelRange> = merges_raw
        .iter()
        .filter_map(|m| {
            Some(ExcelRange {
                first_row: m.get("firstRow")?.as_i64()? as i32,
                last_row: m.get("lastRow")?.as_i64()? as i32,
                first_col: m.get("firstCol")?.as_i64()? as i32,
                last_col: m.get("lastCol")?.as_i64()? as i32,
            })
        })
        .collect();
    let full_sheet = ImportedSheet {
        data: all_data,
        merges,
        heights: full_heights,
        widths,
    };
    let pages = full_sheet.page_count(page_line_num);
    let actual_page_index = target_page_index.min(pages.saturating_sub(1));
    let sliced = full_sheet.page_slice(page_line_num, actual_page_index);
    let page_rows = sliced.data.len();
    let row_offset = actual_page_index * page_line_num;
    let page_merges_json: Vec<Value> = sliced
        .merges
        .iter()
        .map(|m| json!({ "firstRow": m.first_row, "lastRow": m.last_row, "firstCol": m.first_col, "lastCol": m.last_col }))
        .collect();

    let base_pi = el
        .page_info(d)
        .and_then(Result::ok)
        .unwrap_or_else(|| PageInfo::defaults(d));
    let mut updated = el.clone();
    updated.extra.insert("row".into(), json!(page_rows));
    updated.extra.insert("cellHeight".into(), json!(sliced.heights));
    updated.extra.insert("data".into(), json!(sliced.data));
    updated.extra.insert("cellRange".into(), Value::Array(page_merges_json));
    updated.extra.insert("pageIndex".into(), json!(actual_page_index));
    if let Some((all_infos, page_infos)) =
        merged_sheet_infos_for_page(el, &base_pi, d, cols, total_rows, row_offset, page_rows)
    {
        updated.extra.insert("allInfos".into(), all_infos);
        updated.extra.insert("infos".into(), page_infos);
    } else {
        updated.extra.remove("infos");
    }
    Some(updated)
}

#[tauri::command]
fn excel_transform_box(
    state: State<'_, SharedState>,
    id: usize,
    op: BoxTransformOp,
) -> Result<ExcelCanvasSnapshot, String> {
    let mut focus_id: Option<usize> = None;
    {
        let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        let dpi = doc.engine.as_ref().map_or(96, |e| e.canvas.dpi);
        if let BoxTransformOp::Paste { mut element } = op {
            element.x += mm2px(8.0, dpi) as f64;
            element.y += mm2px(8.0, dpi) as f64;
            element.extra.remove("locked");
            let norm = doc.normalize_element(element)?;
            doc.push_undo();
            doc.template.items.push(norm);
            let new_id = doc.template.items.len() - 1;
            drop(doc);
            return render_excel_snapshot_with_focus(&state, Some(new_id));
        }
        if id >= doc.template.items.len() {
            return Err("元素不存在".into());
        }
        let is_locked = doc.template.items[id].extra.get("locked").and_then(Value::as_bool).unwrap_or(false);
        if is_locked
            && !matches!(
                op,
                BoxTransformOp::ToggleLock
                    | BoxTransformOp::SetSheetPage { .. }
                    | BoxTransformOp::Duplicate
                    | BoxTransformOp::BringToFront
                    | BoxTransformOp::SendToBack
                    | BoxTransformOp::BringForward
                    | BoxTransformOp::SendBackward
            )
        {
            return Err("该元素已锁定，右键或点工具栏解锁后再移动/编辑".into());
        }
        match op {
            BoxTransformOp::Move { x_mm, y_mm } => {
                doc.push_undo();
                doc.template.items[id].x = mm2px(x_mm, dpi) as f64;
                doc.template.items[id].y = mm2px(y_mm, dpi) as f64;
                focus_id = Some(id);
            }
            BoxTransformOp::SetSheetPage { page_index } => {
                let d = doc.engine.as_ref().map(|e| e.d.clone()).unwrap_or_default();
                let target = doc.template.items[id].clone();
                if let Some(updated) = switch_sheet_element_page(&target, page_index, &d) {
                    let norm = doc.normalize_element(updated)?;
                    doc.push_undo();
                    doc.template.items[id] = norm;
                }
                focus_id = Some(id);
            }
            BoxTransformOp::Rotate { rotation_deg, x_mm, y_mm } => {
                doc.push_undo();
                if let Some(xm) = x_mm.filter(|v| v.is_finite()) {
                    doc.template.items[id].x = mm2px(xm, dpi) as f64;
                }
                if let Some(ym) = y_mm.filter(|v| v.is_finite()) {
                    doc.template.items[id].y = mm2px(ym, dpi) as f64;
                }
                doc.template.items[id].rotation = Some(rotation_deg.to_radians() as f64);
                focus_id = Some(id);
            }
            BoxTransformOp::Rename { name } => {
                doc.push_undo();
                doc.template.items[id].name = Some(name);
                focus_id = Some(id);
            }
            BoxTransformOp::ToggleLock => {
                doc.push_undo();
                if is_locked {
                    doc.template.items[id].extra.remove("locked");
                } else {
                    doc.template.items[id].extra.insert("locked".into(), json!(true));
                }
                focus_id = Some(id);
            }
            BoxTransformOp::Delete => {
                doc.push_undo();
                doc.template.items.remove(id);
            }
            BoxTransformOp::Duplicate => {
                doc.push_undo();
                let mut copy = doc.template.items[id].clone();
                copy.x += mm2px(8.0, dpi) as f64;
                copy.y += mm2px(8.0, dpi) as f64;
                copy.name = Some(format!("{}副本", copy.name.as_deref().unwrap_or("元素")));
                copy.extra.remove("locked");
                doc.template.items.push(copy);
                focus_id = Some(doc.template.items.len() - 1);
            }
            BoxTransformOp::BringToFront => {
                let last = doc.template.items.len().saturating_sub(1);
                if id < last {
                    doc.push_undo();
                    let el = doc.template.items.remove(id);
                    doc.template.items.push(el);
                }
                focus_id = Some(last);
            }
            BoxTransformOp::SendToBack => {
                if id > 0 {
                    doc.push_undo();
                    let el = doc.template.items.remove(id);
                    doc.template.items.insert(0, el);
                }
                focus_id = Some(0);
            }
            BoxTransformOp::BringForward => {
                let last = doc.template.items.len().saturating_sub(1);
                let target_idx = (id + 1).min(last);
                if target_idx != id {
                    doc.push_undo();
                    doc.template.items.swap(id, target_idx);
                }
                focus_id = Some(target_idx);
            }
            BoxTransformOp::SendBackward => {
                let target_idx = id.saturating_sub(1);
                if target_idx != id {
                    doc.push_undo();
                    doc.template.items.swap(id, target_idx);
                }
                focus_id = Some(target_idx);
            }
            BoxTransformOp::Paste { .. } => unreachable!(),
            BoxTransformOp::Resize { new_w_mm, new_h_mm, auto_height } => {
                focus_id = Some(id);
                let target = doc.template.items[id].clone();
                match target.kind() {
                    ElementKind::Text => {
                        if let Some(eng) = doc.engine.as_mut() {
                            let d = eng.d.clone();
                            let mut pi: PageInfo = target.page_info(&d).and_then(Result::ok).unwrap_or_else(|| PageInfo::defaults(&d));
                            if let Some(fp) = &pi.font_path {
                                pi.font_path = Some(eng.fonts.resolve_missing(fp));
                            }
                            let fmt = target.content_format(&d).and_then(Result::ok).unwrap_or_else(|| WordContentFormat::defaults(&d));
                            let text = target.text().unwrap_or("").to_string();
                            pi.page_width = new_w_mm.max(5.0);
                            pi.page_height = if auto_height { 500.0 } else { new_h_mm.max(8.0) };
                            pi.line_num = 0;
                            let mut ctx = Ctx { fonts: &mut eng.fonts, rng: &mut eng.rng, fs: &eng.fs, dpi };
                            if let Some(mut tb) = TextBox::create(&mut ctx, pi, &text, fmt) {
                                let dw = mm2px(new_w_mm.max(5.0), dpi) - tb.width();
                                let dh = if auto_height { 0.0 } else { mm2px(new_h_mm.max(8.0), dpi) - tb.height() };
                                tb.resize(&mut ctx, dw, dh);
                                let mut nu = tb.to_element(
                                    target.name.as_deref().unwrap_or("文字"),
                                    target.x as f32,
                                    target.y as f32,
                                    target.rotation.unwrap_or(0.0) as f32,
                                );
                                nu.extra.insert("maxWidthMm".into(), json!(new_w_mm.max(5.0)));
                                if target.extra.get("locked").and_then(Value::as_bool) == Some(true) {
                                    nu.extra.insert("locked".into(), json!(true));
                                }
                                let norm = doc.normalize_element(nu)?;
                                doc.push_undo();
                                doc.template.items[id] = norm;
                            }
                        }
                    }
                    ElementKind::Vector => {
                        let old_w = px2mm(target.width().unwrap_or(37.8) as f32, dpi).max(0.5);
                        let old_h = px2mm(target.height().unwrap_or(37.8) as f32, dpi).max(0.5);
                        let sx = (new_w_mm.max(1.0) / old_w) as f64;
                        let sy = (new_h_mm.max(1.0) / old_h) as f64;
                        let mut updated = target;
                        let mut min_x = f64::MAX;
                        let mut min_y = f64::MAX;
                        for v in updated.extra.get("pts").into_iter().flat_map(|x| x.as_array()).flatten() {
                            if let Some(a) = v.as_array() {
                                if a.len() >= 2 {
                                    min_x = min_x.min(a[0].as_f64().unwrap_or(0.0));
                                    min_y = min_y.min(a[1].as_f64().unwrap_or(0.0));
                                }
                            }
                        }
                        for seg in updated.extra.get("polys").into_iter().flat_map(|x| x.as_array()).flatten() {
                            for v in seg.as_array().into_iter().flatten() {
                                if let Some(a) = v.as_array() {
                                    if a.len() >= 2 {
                                        min_x = min_x.min(a[0].as_f64().unwrap_or(0.0));
                                        min_y = min_y.min(a[1].as_f64().unwrap_or(0.0));
                                    }
                                }
                            }
                        }
                        if min_x == f64::MAX {
                            min_x = 0.0;
                            min_y = 0.0;
                        }
                        if let Some(Value::Array(pts)) = updated.extra.get_mut("pts") {
                            for pt in pts {
                                if let Some(a) = pt.as_array_mut() {
                                    if a.len() >= 2 {
                                        a[0] = json!((a[0].as_f64().unwrap_or(0.0) - min_x) * sx);
                                        a[1] = json!((a[1].as_f64().unwrap_or(0.0) - min_y) * sy);
                                    }
                                }
                            }
                        }
                        if let Some(Value::Array(polys)) = updated.extra.get_mut("polys") {
                            for seg in polys {
                                if let Some(pts) = seg.as_array_mut() {
                                    for pt in pts {
                                        if let Some(a) = pt.as_array_mut() {
                                            if a.len() >= 2 {
                                                a[0] = json!((a[0].as_f64().unwrap_or(0.0) - min_x) * sx);
                                                a[1] = json!((a[1].as_f64().unwrap_or(0.0) - min_y) * sy);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        let norm = doc.normalize_element(updated)?;
                        doc.push_undo();
                        doc.template.items[id] = norm;
                    }
                    ElementKind::Flow => {
                        let old_w = px2mm(target.width().unwrap_or(37.8) as f32, dpi).max(1.0);
                        let old_h = px2mm(target.height().unwrap_or(37.8) as f32, dpi).max(1.0);
                        let rw = (new_w_mm.max(5.0) / old_w) as f64;
                        let rh = (new_h_mm.max(5.0) / old_h) as f64;
                        let ratio = if (new_w_mm - old_w).abs() >= (new_h_mm - old_h).abs() { rw } else { rh };
                        let cur_scale = target.extra.get("scale").and_then(Value::as_f64).unwrap_or(1.0);
                        let new_scale = (cur_scale * ratio).clamp(0.1, 15.0);
                        let mut updated = target;
                        updated.extra.insert("scale".into(), json!(new_scale));
                        updated.extra.insert("width".into(), json!(mm2px(old_w * (new_scale / cur_scale.max(0.01)) as f32, dpi) as f64));
                        updated.extra.insert("height".into(), json!(mm2px(old_h * (new_scale / cur_scale.max(0.01)) as f32, dpi) as f64));
                        let norm = doc.normalize_element(updated)?;
                        doc.push_undo();
                        doc.template.items[id] = norm;
                    }
                    ElementKind::Formula => {
                        let old_w = px2mm(target.width().unwrap_or(30.0) as f32, dpi).max(1.0);
                        let old_h = px2mm(target.height().unwrap_or(15.0) as f32, dpi).max(1.0);
                        let rw = (new_w_mm.max(3.0) / old_w) as f64;
                        let rh = (new_h_mm.max(3.0) / old_h) as f64;
                        let ratio = if (new_w_mm - old_w).abs() >= (new_h_mm - old_h).abs() { rw } else { rh };
                        let new_size = (target.size_mm() * ratio).clamp(2.0, 80.0);
                        let mut updated = target;
                        updated.extra.insert("sizeMm".into(), json!(new_size));
                        updated.extra.insert("width".into(), json!(0.0));
                        updated.extra.insert("height".into(), json!(0.0));
                        let norm = doc.normalize_element(updated)?;
                        doc.push_undo();
                        doc.template.items[id] = norm;
                    }
                    ElementKind::Sheet => {
                        let sum_arr = |el: &Element, k: &str| -> f32 {
                            el.extra
                                .get(k)
                                .and_then(Value::as_array)
                                .map(|a| a.iter().fold(0.0_f32, |acc, v| acc + v.as_f64().unwrap_or(0.0) as f32))
                                .unwrap_or(0.0)
                        };
                        let old_w_px = sum_arr(&target, "cellWidth").max(10.0);
                        let old_h_px = sum_arr(&target, "cellHeight").max(10.0);
                        let sx = (mm2px(new_w_mm.max(10.0), dpi) / old_w_px).clamp(0.1, 10.0);
                        let sy = (mm2px(new_h_mm.max(10.0), dpi) / old_h_px).clamp(0.1, 10.0);
                        let mut updated = target;
                        if let Some(Value::Array(cw)) = updated.extra.get_mut("cellWidth") {
                            for v in cw {
                                let cur = v.as_f64().unwrap_or(50.0) as f32;
                                *v = json!((cur * sx).max(8.0));
                            }
                        }
                        for key in ["cellHeight", "allRowHeights"] {
                            if let Some(Value::Array(ch)) = updated.extra.get_mut(key) {
                                for v in ch {
                                    let cur = v.as_f64().unwrap_or(30.0) as f32;
                                    *v = json!((cur * sy).max(8.0));
                                }
                            }
                        }
                        let norm = doc.normalize_element(updated)?;
                        doc.push_undo();
                        doc.template.items[id] = norm;
                    }
                    _ => {}
                }
            }
        }
    }
    render_excel_snapshot_with_focus(&state, focus_id)
}

#[tauri::command]
fn excel_undo(state: State<'_, SharedState>) -> Result<ExcelCanvasSnapshot, String> {
    if let Ok(mut doc) = state.doc.lock() {
        doc.undo();
    }
    render_excel_snapshot(&state)
}

#[tauri::command]
fn excel_redo(state: State<'_, SharedState>) -> Result<ExcelCanvasSnapshot, String> {
    if let Ok(mut doc) = state.doc.lock() {
        doc.redo();
    }
    render_excel_snapshot(&state)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MultiPagePreviewResp {
    pub(crate) page_width_mm: f32,
    pub(crate) page_height_mm: f32,
    pub(crate) page_count: usize,
    pub(crate) pages_polylines_mm: Vec<Vec<Vec<[f32; 2]>>>,
    pub(crate) guide_polylines_mm: Vec<Vec<[f32; 2]>>,
    pub(crate) stats: PathStats,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) grid_line_infos: Option<Vec<bh_layout::grid::GridLineInfo>>,
}

#[derive(Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NoteRenderReq {
    pub(crate) page_width_mm: f32,
    pub(crate) page_height_mm: f32,
    pub(crate) left_gap_mm: f32,
    pub(crate) right_gap_mm: f32,
    pub(crate) top_gap_mm: f32,
    pub(crate) bottom_gap_mm: f32,
    pub(crate) line_num: i32,
    pub(crate) font_size_pct: f32,
    pub(crate) space_mm: f32,
    pub(crate) auto_gp: bool,
    pub(crate) gp_num: i32,
    pub(crate) first_line_align: LineAlign,
    pub(crate) fonts: Vec<String>,
    pub(crate) chances: Vec<i32>,
    pub(crate) show_guides: bool,
    pub(crate) text: String,
    pub(crate) active_page: usize,
    #[serde(default)]
    pub(crate) reroll: bool,
}

#[tauri::command]
fn render_note_tab(state: State<'_, SharedState>, req: NoteRenderReq) -> Result<MultiPagePreviewResp, String> {
    if req.line_num <= 0 {
        return Err("行间距/行数必须大于0".into());
    }
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
    doc.active_tab = 0;
    let d = inner.default_cfg.clone();
    let profile = inner.profile.clone();
    let Some(eng) = doc.engine.as_mut() else {
        return Err("未找到 gcodeFonts 字体目录".into());
    };
    let dpi = eng.canvas.dpi;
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
    // / ：所选字体不存在就提示并停止，不悄悄换成别的字体
    ensure_fonts_exist(&mut eng.fonts, &req.fonts, |names| format!("字体{names}不存在，请重新选择。"))?;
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
        charset: profile.word_format.charset.clone().or_else(|| Some("GBK".into())),
        auto_gp: req.auto_gp,
        gp_num: req.gp_num.max(0),
        first_line_align: Some(req.first_line_align),
        extra: Map::new(),
    };
    let mut rng = if req.reroll { Rngs::with_seed(now_ms()) } else { Rngs::with_seed(20261130) };
    let pages = {
        let mut ctx = Ctx { fonts: &mut eng.fonts, rng: &mut rng, fs: &eng.fs, dpi };
        layout_note_all(&mut ctx, &req.text, &pi, &fmt)
    };
    // 边距太大、一行都排不下时提示，而不是静默给空页
    if pages.page_count() == 0 && !req.text.trim().is_empty() {
        return Err("行数为0，请检查设置。".into());
    }
    let mut canvas = eng.canvas.clone();
    canvas.angle = inner.output_angle(0);
    let is_ebb = profile.machine.kind == Some(MachineType::Ebb);
    let all_machine = if pages.page_count() == 0 {
        vec![Vec::new()]
    } else {
        pages.all_machine_paths_for(&pi, &canvas, is_ebb)
    };
    let pages_polylines_mm: Vec<Vec<Vec<[f32; 2]>>> = if pages.pages_px.is_empty() {
        vec![Vec::new()]
    } else {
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
    };
    let mut guides = Vec::new();
    if req.show_guides {
        let usable_h = (pi.page_height - pi.top_gap - pi.bottom_gap).max(1.0);
        let lh = usable_h / pi.line_num as f32;
        for row in 0..=pi.line_num {
            let y = pi.top_gap + row as f32 * lh;
            guides.push(vec![[pi.left_gap, y], [pi.page_width - pi.right_gap, y]]);
        }
    }
    let pg = req.active_page.min(all_machine.len().saturating_sub(1));
    let stats = compute_stats(&all_machine[pg], profile.settings.feed_rate, profile.settings.jog_speed);
    inner.last_pages_machine = all_machine;
    inner.last_pages_preview_mm = pages_polylines_mm.clone();
    inner.last_guide_polylines_mm = guides.clone();
    inner.last_page_size_mm = (pi.page_width, pi.page_height);
    inner.last_transform_size_mm = (pi.page_width, pi.page_height);
    inner.last_ext_shift = (0.0, 0.0);
    inner.last_active_frontend_mode = 0;
    inner.last_note_req = Some(req);
    inner.last_sort_paths = false;
    inner.last_dot_points = None;
    inner.external_gcode = None;

    Ok(MultiPagePreviewResp {
        page_width_mm: pi.page_width,
        page_height_mm: pi.page_height,
        page_count: pages_polylines_mm.len(),
        pages_polylines_mm,
        guide_polylines_mm: guides,
        stats,
        grid_line_infos: None,
    })
}

#[derive(Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WordRenderReq {
    pub(crate) page_width_mm: f32,
    pub(crate) page_height_mm: f32,
    pub(crate) left_gap_mm: f32,
    pub(crate) right_gap_mm: f32,
    pub(crate) top_gap_mm: f32,
    pub(crate) bottom_gap_mm: f32,
    pub(crate) line_num: i32,
    pub(crate) char_space_mm: f32,
    pub(crate) text_size_pct: f32,
    pub(crate) align: WordLineAlign,
    pub(crate) spe_type: i32,
    pub(crate) spe_value_mm: f32,
    pub(crate) left_indent_mm: f32,
    pub(crate) right_indent_mm: f32,
    pub(crate) fonts: Vec<String>,
    #[serde(default)]
    pub(crate) chances: Vec<i32>,
    pub(crate) text: String,
    pub(crate) active_page: usize,
    #[serde(default)]
    pub(crate) reroll: bool,
}

/// 所选字体里有字体目录找不到的就报错。空列表表示用默认字体，不检查。
fn ensure_fonts_exist(fonts: &mut FontLib, names: &[String], msg: impl Fn(&str) -> String) -> Result<(), String> {
    let missing = missing_font_names(fonts, names.iter().cloned());
    if missing.is_empty() {
        Ok(())
    } else {
        Err(msg(&missing.join("、")))
    }
}

pub(crate) fn build_word_doc(ctx: &mut Ctx, req: &WordRenderReq, d: &DefaultConfig) -> WordDoc {
    let mut pi = PageInfo::defaults(d);
    pi.page_width = req.page_width_mm.max(30.0);
    pi.page_height = req.page_height_mm.max(30.0);
    pi.left_gap = req.left_gap_mm.max(0.0);
    pi.right_gap = req.right_gap_mm.max(0.0);
    pi.top_gap = req.top_gap_mm.max(0.0);
    pi.bottom_gap = req.bottom_gap_mm.max(0.0);
    pi.line_num = req.line_num.max(1);
    // `pi.space` 保持纸张默认基准（1.0）用于随机字距，`req.char_space_mm` 仅作用于每字的 `char_space_px`，避免双倍叠加
    pi.space = 1.0;
    pi.font_size = 100.0;
    let fonts = if req.fonts.is_empty() {
        ctx.fonts.file_names().next().into_iter().collect()
    } else {
        ctx.fonts.resolve_missing(&req.fonts)
    };
    pi.font_chance = Some(if req.chances.len() == fonts.len() {
        req.chances.iter().map(|&c| c.clamp(0, 1000)).collect()
    } else {
        vec![20; fonts.len().max(1)]
    });
    pi.font_path = Some(fonts);

    let indent = ParagraphIndent {
        spe_type: req.spe_type,
        spe_value: req.spe_value_mm,
        left_value: req.left_indent_mm,
        right_value: req.right_indent_mm,
    };
    let mut wdoc = WordDoc::new(ctx, pi);
    wdoc.current_indent = indent;
    if !req.text.is_empty() {
        let u16_len = req.text.replace('\r', "").encode_utf16().count();
        let aligns = vec![req.align; u16_len];
        wdoc.insert_text(ctx, 0, &req.text, req.char_space_mm, (req.text_size_pct / 100.0).clamp(0.05, 5.0), Some(&aligns));
    }
    wdoc.set_all_paragraphs_indent(ctx, indent);
    wdoc
}

#[tauri::command]
fn render_word_tab(state: State<'_, SharedState>, req: WordRenderReq) -> Result<MultiPagePreviewResp, String> {
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
    doc.active_tab = 1;
    let d = inner.default_cfg.clone();
    let profile = inner.profile.clone();
    let Some(eng) = doc.engine.as_mut() else {
        return Err("未找到 gcodeFonts 字体目录".into());
    };
    let dpi = eng.canvas.dpi;
    ensure_fonts_exist(&mut eng.fonts, &req.fonts, |_| "字体不存在，请在纸张-》编辑-》字体，选择字体。".to_string())?;
    let mut rng = if req.reroll { Rngs::with_seed(now_ms()) } else { Rngs::with_seed(20261130) };
    let wdoc = {
        let mut ctx = Ctx { fonts: &mut eng.fonts, rng: &mut rng, fs: &eng.fs, dpi };
        build_word_doc(&mut ctx, &req, &d)
    };
    let n_pages = wdoc.page_count().max(1);
    let mut out_canvas = eng.canvas.clone();
    out_canvas.angle = inner.output_angle(1);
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
    let pg = req.active_page.min(all_machine.len().saturating_sub(1));
    let stats = compute_stats(all_machine.get(pg).map_or(&[], Vec::as_slice), profile.settings.feed_rate, profile.settings.jog_speed);
    let pw = wdoc.page_info.page_width;
    let ph = wdoc.page_info.page_height;
    inner.last_pages_machine = if all_machine.is_empty() { vec![Vec::new()] } else { all_machine };
    inner.last_pages_preview_mm = pages_polylines_mm.clone();
    inner.last_guide_polylines_mm.clear();
    inner.last_page_size_mm = (pw, ph);
    inner.last_transform_size_mm = (pw, ph);
    inner.last_ext_shift = (0.0, 0.0);
    inner.last_active_frontend_mode = 1;
    inner.word_doc = Some(wdoc);
    inner.last_sort_paths = false;
    inner.last_dot_points = None;
    inner.external_gcode = None;

    Ok(MultiPagePreviewResp {
        page_width_mm: pw,
        page_height_mm: ph,
        page_count: pages_polylines_mm.len(),
        pages_polylines_mm,
        guide_polylines_mm: Vec::new(),
        stats,
        grid_line_infos: None,
    })
}

#[tauri::command]
fn save_word_file(state: State<'_, SharedState>, path: String, req: Option<WordRenderReq>) -> Result<(), String> {
    let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let d = inner.default_cfg.clone();
    let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
    let Some(eng) = doc.engine.as_mut() else {
        return Err("未找到 gcodeFonts 字体目录".into());
    };
    let dpi = eng.canvas.dpi;
    let json_text = if let Some(ref wdoc) = inner.word_doc {
        wdoc.to_word_json(dpi)
    } else if let Some(r) = req {
        let mut rng = Rngs::with_seed(20261130);
        let mut ctx = Ctx { fonts: &mut eng.fonts, rng: &mut rng, fs: &eng.fs, dpi };
        build_word_doc(&mut ctx, &r, &d).to_word_json(dpi)
    } else {
        return Err("当前文字页尚无文档内容".into());
    };
    std::fs::write(&path, json_text).map_err(|e| format!("保存 .word 失败：{e}"))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LoadedWordResp {
    /// 文档里用到、字体目录里找不到的字体（已用其他字体替换），。
    missing_fonts: Vec<String>,
    text: String,
    page_width_mm: f32,
    page_height_mm: f32,
    left_gap_mm: f32,
    right_gap_mm: f32,
    top_gap_mm: f32,
    bottom_gap_mm: f32,
    line_num: i32,
    char_space_mm: f32,
    text_size_pct: f32,
    spe_type: i32,
    spe_value_mm: f32,
    left_indent_mm: f32,
    right_indent_mm: f32,
    font_name: Option<String>,
    fonts: Vec<String>,
    chances: Vec<i32>,
    align: WordLineAlign,
}

#[tauri::command]
fn load_word_file(state: State<'_, SharedState>, path: String) -> Result<LoadedWordResp, String> {
    let text_raw = std::fs::read_to_string(&path).map_err(|e| format!("读取 .word 文件失败：{e}"))?;
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let d = inner.default_cfg.clone();
    let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
    let Some(eng) = doc.engine.as_mut() else {
        return Err("未找到 gcodeFonts 字体目录".into());
    };
    let dpi = eng.canvas.dpi;
    let missing_fonts = {
        let names = serde_json::from_str::<Value>(&text_raw)
            .ok()
            .and_then(|root| root.get("items").and_then(Value::as_array).cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|it| it.get("font").and_then(Value::as_str).map(str::to_string))
            .collect::<Vec<_>>();
        missing_font_names(&mut eng.fonts, names)
    };
    let mut rng = Rngs::with_seed(20261130);
    let wdoc = {
        let mut ctx = Ctx { fonts: &mut eng.fonts, rng: &mut rng, fs: &eng.fs, dpi };
        WordDoc::from_word_json(&mut ctx, &text_raw, &d)?
    };
    let content = wdoc.plain_text();
    let first_font = wdoc.chars.first().map(|c| c.font_name.clone()).or_else(|| {
        wdoc.page_info.font_path.as_ref().and_then(|v| v.first().cloned())
    });
    let fonts_list = wdoc
        .page_info
        .font_path
        .clone()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| first_font.iter().cloned().collect());
    let chances_list = wdoc
        .page_info
        .font_chance
        .clone()
        .filter(|v| v.len() == fonts_list.len())
        .unwrap_or_else(|| vec![20; fonts_list.len()]);
    let first_align = wdoc.chars.first().map_or(WordLineAlign::Left, |c| c.align);
    let char_space_mm = wdoc.chars.first().map_or(0.0, |c| px2mm(c.char_space_px, dpi));
    let text_size_pct = wdoc.chars.first().map_or(100.0, |c| (c.text_size * 100.0).round());
    let first_indent = wdoc.paragraphs.first().map_or(wdoc.current_indent, |p| p.indent);
    let resp = LoadedWordResp {
        missing_fonts,
        text: content,
        page_width_mm: wdoc.page_info.page_width,
        page_height_mm: wdoc.page_info.page_height,
        left_gap_mm: wdoc.page_info.left_gap,
        right_gap_mm: wdoc.page_info.right_gap,
        top_gap_mm: wdoc.page_info.top_gap,
        bottom_gap_mm: wdoc.page_info.bottom_gap,
        line_num: wdoc.page_info.line_num.max(1),
        char_space_mm,
        text_size_pct,
        spe_type: first_indent.spe_type,
        spe_value_mm: first_indent.spe_value,
        left_indent_mm: first_indent.left_value,
        right_indent_mm: first_indent.right_value,
        font_name: first_font,
        fonts: fonts_list,
        chances: chances_list,
        align: first_align,
    };
    inner.word_doc = Some(wdoc);
    Ok(resp)
}

#[derive(Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GridRenderReq {
    pub(crate) width_mm: f32,
    pub(crate) height_mm: f32,
    pub(crate) row_gap_mm: f32,
    pub(crate) col_gap_mm: f32,
    pub(crate) cols: i32,
    pub(crate) rows: i32,
    pub(crate) font_size_pct: f32,
    pub(crate) auto_gp: bool,
    pub(crate) gp_num: i32,
    pub(crate) first_line_align: LineAlign,
    pub(crate) fonts: Vec<String>,
    pub(crate) chances: Vec<i32>,
    pub(crate) show_guides: bool,
    pub(crate) text: String,
    pub(crate) active_page: usize,
    #[serde(default)]
    pub(crate) custom_line_offsets: HashMap<i32, i32>,
    /// / `e/d.b`：以行首字符偏移 `startOffset` 为键的行缩进映射。
    #[serde(default)]
    pub(crate) custom_start_offsets: HashMap<i32, i32>,
    #[serde(default)]
    pub(crate) reroll: bool,
}

#[tauri::command]
fn render_grid_tab(state: State<'_, SharedState>, req: GridRenderReq) -> Result<MultiPagePreviewResp, String> {
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
    doc.active_tab = 3;
    let d = inner.default_cfg.clone();
    let profile = inner.profile.clone();
    let Some(eng) = doc.engine.as_mut() else {
        return Err("未找到 gcodeFonts 字体目录".into());
    };
    let dpi = eng.canvas.dpi;
    let mut pi = PageInfo::defaults(&d);
    pi.font_size = req.font_size_pct.clamp(5.0, 500.0);
    // / ：所选字体不存在就提示并停止，不悄悄换成别的字体
    ensure_fonts_exist(&mut eng.fonts, &req.fonts, |names| format!("字体{names}不存在，请重新选择。"))?;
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
        charset: profile.word_format.charset.clone().or_else(|| Some("GBK".into())),
        auto_gp: req.auto_gp,
        gp_num: req.gp_num.max(0),
        first_line_align: Some(req.first_line_align),
        extra: Map::new(),
    };
    let cleaned_input = if req.auto_gp {
        req.text
            .replace('\r', "")
            .split('\n')
            .map(|l| l.trim_start_matches(|c: char| (c as u32) <= (' ' as u32) || c == '\u{3000}'))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        req.text.replace('\r', "")
    };
    let (prepared, mut line_offset) = prepare_grid_content(&cleaned_input, &fmt, tpl.f);
    for (&start_off, &val) in &req.custom_start_offsets {
        line_offset.insert(start_off, val);
    }
    let mut rng = if req.reroll { Rngs::with_seed(now_ms()) } else { Rngs::with_seed(20261130) };
    let gpages = {
        let mut ctx = Ctx { fonts: &mut eng.fonts, rng: &mut rng, fs: &eng.fs, dpi };
        layout_grid_all_with_row_offsets(&mut ctx, &prepared, &tpl, &line_offset, &req.custom_line_offsets, &d)
    };
    let mut line_infos_vec: Vec<bh_layout::grid::GridLineInfo> = gpages.line_infos.values().copied().collect();
    line_infos_vec.sort_by_key(|li| li.line_index);
    let mut out_canvas = eng.canvas.clone();
    out_canvas.angle = inner.output_angle(3);
    let is_ebb = profile.machine.kind == Some(MachineType::Ebb);
    let all_machine = if gpages.page_count() == 0 {
        vec![Vec::new()]
    } else {
        gpages.all_machine_paths_for(&tpl, &out_canvas, is_ebb)
    };
    let pages_polylines_mm: Vec<Vec<Vec<[f32; 2]>>> = if gpages.pages_px.is_empty() {
        vec![Vec::new()]
    } else {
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
    };

    let mut guides = Vec::new();
    if req.show_guides {
        let cw = (tpl.b - (tpl.f - 1).max(0) as f32 * tpl.e) / tpl.f as f32;
        let ch = (tpl.c - (tpl.g - 1).max(0) as f32 * tpl.d) / tpl.g as f32;
        for r in 0..tpl.g {
            let y0 = r as f32 * (ch + tpl.d);
            for c in 0..tpl.f {
                let x0 = c as f32 * (cw + tpl.e);
                guides.push(vec![[x0, y0], [x0 + cw, y0], [x0 + cw, y0 + ch], [x0, y0 + ch], [x0, y0]]);
            }
        }
    }

    let pg = req.active_page.min(all_machine.len().saturating_sub(1));
    let stats = compute_stats(&all_machine[pg], profile.settings.feed_rate, profile.settings.jog_speed);
    inner.last_pages_machine = all_machine;
    inner.last_pages_preview_mm = pages_polylines_mm.clone();
    inner.last_guide_polylines_mm = guides.clone();
    inner.last_page_size_mm = (tpl.b, tpl.c);
    inner.last_transform_size_mm = (tpl.b, tpl.c);
    inner.last_ext_shift = (0.0, 0.0);
    inner.last_active_frontend_mode = 3;
    inner.last_grid_req = Some(req);
    inner.last_sort_paths = false;
    inner.last_dot_points = None;
    inner.external_gcode = None;

    Ok(MultiPagePreviewResp {
        page_width_mm: tpl.b,
        page_height_mm: tpl.c,
        page_count: pages_polylines_mm.len(),
        pages_polylines_mm,
        guide_polylines_mm: guides,
        stats,
        grid_line_infos: Some(line_infos_vec),
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MediaInfoResp {
    pub(crate) path: String,
    pub(crate) is_pdf: bool,
    pub(crate) pdf_page_count: usize,
    pub(crate) pdf_page_index: usize,
    pub(crate) pdf_dpi: f32,
    pub(crate) width_px: usize,
    pub(crate) height_px: usize,
    pub(crate) width_mm: f32,
    pub(crate) height_mm: f32,
    pub(crate) preview_data_url: String,
}

pub(crate) fn png_bytes_to_thumb_data_url(png_or_img_bytes: &[u8]) -> Result<String, String> {
    let dyn_img = image::load_from_memory(png_or_img_bytes).map_err(|e| e.to_string())?;
    let thumb = if dyn_img.width() > 900 || dyn_img.height() > 900 {
        dyn_img.thumbnail(900, 900)
    } else {
        dyn_img
    };
    let mut png_buf = std::io::Cursor::new(Vec::new());
    thumb.write_to(&mut png_buf, image::ImageFormat::Png).map_err(|e| e.to_string())?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(png_buf.into_inner());
    Ok(format!("data:image/png;base64,{b64}"))
}

#[tauri::command]
fn load_media_for_image_tab(
    state: State<'_, SharedState>,
    path: String,
    pdf_page: Option<usize>,
    pdf_dpi: Option<f32>,
) -> Result<MediaInfoResp, String> {
    let bytes = std::fs::read(&path).map_err(|e| format!("读取文件失败：{e}"))?;
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let sdpi = inner.profile.settings.dpi.max(1);
    let max_sz = inner.profile.settings.max_image_size.max(512) as u32;

    let slot = if bytes.starts_with(b"%PDF-") {
        let p_idx = pdf_page.unwrap_or(0);
        let r_dpi = pdf_dpi.unwrap_or(200.0);
        let rendered = render_pdf_page(&bytes, p_idx, r_dpi, sdpi, max_sz).map_err(|e| e.to_string())?;
        let preview_data_url = png_bytes_to_thumb_data_url(&rendered.png_bytes)
            .unwrap_or_else(|_| format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(&rendered.png_bytes)));
        MediaSlot {
            path: path.clone(),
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
            path: path.clone(),
            is_pdf: false,
            pdf_page_count: 1,
            pdf_page_index: 0,
            pdf_dpi: 200.0,
            canvas,
            internal_scale: iscale,
            preview_data_url,
        }
    };

    let resp = MediaInfoResp {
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
    Ok(resp)
}

/// 底栏「旋转90°/180°」：记下某个前端模式的累计输出角度（0 笔记、1 文字、3 格子、10 SVG、11 CAD），
/// 返回新角度。前端随后重新渲染，该角度作用到预览与实际出图（/ ）。
#[tauri::command]
fn set_output_angle(state: State<'_, SharedState>, mode: usize, angle_deg: f32) -> Result<f32, String> {
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let a = normalize_quarter_angle(angle_deg);
    if a == 0.0 {
        inner.output_angles.remove(&mode);
    } else {
        inner.output_angles.insert(mode, a);
    }
    Ok(a)
}

/// 取最近的 90° 整数倍并归一到 0/90/180/270。
fn normalize_quarter_angle(deg: f32) -> f32 {
    if !deg.is_finite() {
        return 0.0;
    }
    ((deg / 90.0).round() as i64).rem_euclid(4) as f32 * 90.0
}

fn rotate_data_url_cw(url: &str, q: u32) -> Option<String> {
    let q = q % 4;
    if q == 0 {
        return None;
    }
    let b64 = url.split_once("base64,").map(|(_, s)| s)?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    let img = image::load_from_memory(&bytes).ok()?;
    let rot = match q {
        1 => img.rotate90(),
        2 => img.rotate180(),
        3 => img.rotate270(),
        _ => img,
    };
    let mut buf = std::io::Cursor::new(Vec::new());
    rot.write_to(&mut buf, image::ImageFormat::Png).ok()?;
    let out_b64 = base64::engine::general_purpose::STANDARD.encode(buf.into_inner());
    Some(format!("data:image/png;base64,{out_b64}"))
}

/// 图像页签「旋转90°/180°」：直接旋转已载入的源图，之后预览、出图、
/// 点阵、书写轨迹都按旋转后的图走。返回新的图像信息。
#[tauri::command]
fn rotate_image_media(state: State<'_, SharedState>, angle_deg: f32) -> Result<MediaInfoResp, String> {
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let sdpi = inner.profile.settings.dpi.max(1);
    let slot = inner.media.as_mut().ok_or("请先打开图片或 PDF")?;
    let q = (normalize_quarter_angle(angle_deg) / 90.0) as u32;
    slot.canvas = slot.canvas.rotated_cw(q);
    if let Some(rot_url) = rotate_data_url_cw(&slot.preview_data_url, q) {
        slot.preview_data_url = rot_url;
    }
    Ok(MediaInfoResp {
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
    })
}

/// SVG/CAD 页签按屏幕方向顺时针旋转原始路径（原始坐标 y 向上，故在原始坐标里是 `(x, y) -> (y, -x)`），
/// 旋转后平移回原来的左下角，让后续预览与机器坐标变换照常处理。
fn rotate_raw_svg_paths_cw(paths: &mut [bh_svg::Path], angle_deg: f32) {
    let q = (normalize_quarter_angle(angle_deg) / 90.0) as u32;
    if q == 0 {
        return;
    }
    let bounds = |paths: &[bh_svg::Path]| {
        let mut b = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
        for p in paths {
            for c in p.xy.as_chunks::<2>().0 {
                b[0] = b[0].min(c[0]);
                b[1] = b[1].min(c[1]);
                b[2] = b[2].max(c[0]);
                b[3] = b[3].max(c[1]);
            }
        }
        b
    };
    let before = bounds(paths);
    if !before[0].is_finite() {
        return;
    }
    for p in paths.iter_mut() {
        for c in p.xy.as_chunks_mut::<2>().0 {
            let (x, y) = (c[0], c[1]);
            let (nx, ny) = match q {
                1 => (y, -x),
                2 => (-x, -y),
                _ => (-y, x),
            };
            c[0] = nx;
            c[1] = ny;
        }
    }
    let after = bounds(paths);
    let (dx, dy) = (before[0] - after[0], before[1] - after[1]);
    for p in paths.iter_mut() {
        for c in p.xy.as_chunks_mut::<2>().0 {
            c[0] += dx;
            c[1] += dy;
        }
    }
}

#[tauri::command]
fn render_image_tab(
    state: State<'_, SharedState>,
    tab_index: usize,
    mode: ImageModeConfig,
    scale: f32,
) -> Result<MultiPagePreviewResp, String> {
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    // 前端模式 4..=7 对应 TAB_NAMES[4..=7]，8="dot" -> 10("点阵图")，9="sketch" -> 11("素描图")
    let api_tab = match tab_index {
        8 => 10,
        9 => 11,
        other => other.min(11),
    };
    if let Ok(mut doc) = state.doc.lock() {
        doc.active_tab = api_tab;
    }
    let Some(slot) = inner.media.as_ref() else {
        return Err("请先点击「打开图片 / PDF」选择一份图像或 PDF 文件".into());
    };
    let sdpi = inner.profile.settings.dpi.max(1);
    let sc = scale.clamp(0.05, 20.0);
    let axes = axes_to_svg(&inner.profile.axes);
    let is_ebb = inner.profile.machine.kind == Some(MachineType::Ebb);
    let tr = TransformOpts {
        dpi: sdpi,
        scale: sc,
        internal_scale: slot.internal_scale,
        axes,
    };

    // 预览折线始终在屏幕正向纸面坐标 [0..pw, 0..ph] 中生成，与机器轴向/原点解耦
    let preview_paths = bh_image::try_process_image_preview_paths(&slot.canvas, &mode, sdpi, sc, slot.internal_scale)
        .map_err(|e| e.to_string())?;
    let w_mm = px2mm(slot.canvas.width as f32 * slot.internal_scale * sc, sdpi);
    let h_mm = px2mm(slot.canvas.height as f32 * slot.internal_scale * sc, sdpi);
    let (raw_w, raw_h) = if matches!(mode, ImageModeConfig::Edge(_)) {
        let st = compute_stats(&preview_paths, inner.profile.settings.feed_rate, inner.profile.settings.jog_speed);
        ((st.bbox_mm[2] - st.bbox_mm[0]).max(0.1), (st.bbox_mm[3] - st.bbox_mm[1]).max(0.1))
    } else {
        (w_mm.max(0.1), h_mm.max(0.1))
    };
    let pw = raw_w.max(10.0);
    let ph = raw_h.max(10.0);

    // EBB 坐标变换始终使用真实未夹紧宽度 `raw_w`，避免 `<10mm` 小图发生坐标偏移
    let machine_paths = if is_ebb {
        screen_paths_to_ebb(&preview_paths, raw_w)
    } else {
        bh_image::try_process_image_mode(&slot.canvas, &mode, &tr).map_err(|e| e.to_string())?
    };
    let sort_paths = matches!(
        mode,
        // 波浪页用 `c.c(list)` 单参构造（排序开、nearDst 内相邻笔画连成一笔）
        ImageModeConfig::Squiggle(_)
            | ImageModeConfig::Thinning(_)
            | ImageModeConfig::Edge(_)
            | ImageModeConfig::Lines(_)
            | ImageModeConfig::Sketch(_)
    );
    let dot_pts = match &mode {
        ImageModeConfig::Dot(d_opts) => {
            let mut o = d_opts.clone();
            o.dpi = sdpi;
            o.scale = sc;
            o.internal_scale = slot.internal_scale;
            Some((dot_machine_points_mm(&slot.canvas, &o, &axes, is_ebb), o.dwell_sec))
        }
        _ => None,
    };

    let polylines = paths_to_polylines(&preview_paths);
    let mut stats = compute_stats(&machine_paths, inner.profile.settings.feed_rate, inner.profile.settings.jog_speed);
    if let Some((ref pts, dwell)) = dot_pts {
        let per_dot = (dwell.max(0.0)
            + inner.profile.settings.tool_on_delay.max(0.0)
            + inner.profile.settings.tool_off_delay.max(0.0)) as f64;
        // compute_stats 默认已按每条短线加 0.12s，补足真实驻留与抬落笔延时差额
        let extra = ((per_dot - 0.12).max(0.0) * pts.len() as f64).round() as i64;
        stats.est_seconds += extra;
    }
    inner.last_pages_machine = vec![machine_paths];
    inner.last_pages_preview_mm = vec![polylines.clone()];
    inner.last_guide_polylines_mm.clear();
    inner.last_page_size_mm = (pw, ph);
    // 边缘图按轮廓自身包围盒平移，其余图像按栅格真实宽高平移，统一使用 `(raw_w, raw_h)` 保证逆映射零偏移
    inner.last_transform_size_mm = (raw_w, raw_h);
    inner.last_ext_shift = (0.0, 0.0);
    inner.last_active_frontend_mode = tab_index;
    inner.last_sort_paths = sort_paths;
    inner.last_dot_points = dot_pts;
    inner.external_gcode = None;

    Ok(MultiPagePreviewResp {
        page_width_mm: pw,
        page_height_mm: ph,
        page_count: 1,
        pages_polylines_mm: vec![polylines],
        guide_polylines_mm: Vec::new(),
        stats,
        grid_line_infos: None,
    })
}

#[tauri::command]
fn render_vector_file_tab(
    state: State<'_, SharedState>,
    kind: String,
    path: String,
    simplify_slider: i32,
    scale: f32,
    encoding: String,
) -> Result<MultiPagePreviewResp, String> {
    let bytes = std::fs::read(&path).map_err(|e| format!("读取矢量文件失败：{e}"))?;
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let sdpi = inner.profile.settings.dpi.max(1);
    let axes = axes_to_svg(&inner.profile.axes);
    let is_ebb = inner.profile.machine.kind == Some(MachineType::Ebb);
    let screen_axes = SvgAxes {
        origin: SvgOrigin::LeftUp,
        swap_xy: false,
        x_rev: false,
        y_rev: true,
    };
    let sc = scale.clamp(0.05, 50.0);

    let raw_svg_paths: Vec<bh_svg::Path> = if kind == "dxf" {
        if let Ok(mut doc) = state.doc.lock() {
            doc.active_tab = 9;
        }
        let enc = match encoding.as_str() {
            "UTF-8" => DxfEncoding::Utf8,
            "GBK" => DxfEncoding::Gbk,
            _ => DxfEncoding::Auto,
        };
        dxf_tab_paths(
            &bytes,
            &DxfOpts {
                dpi: sdpi,
                simplify_slider: simplify_slider.clamp(0, 100),
                scale: sc,
                internal_scale: 1.0,
                reverse_y: true,
                encoding: enc,
            },
            &inner.ttf_fonts,
        )
        .map_err(|e| e.to_string())?
    } else {
        if let Ok(mut doc) = state.doc.lock() {
            doc.active_tab = 8;
        }
        // 默认 Auto 与 GBK 均做 UTF-8 合法性检测并自动回退 GBK，防止 GBK 编码 SVG 中文 `<text>` 变乱码
        let decoded = if encoding == "UTF-8" {
            bytes
        } else {
            encoding_rs_gbk_fallback(&bytes)
        };
        bh_svg::svg_tab_paths(
            &decoded,
            &SvgOpts {
                dpi: sdpi,
                simplify_slider: simplify_slider.clamp(0, 100),
                scale: sc,
                internal_scale: 1.0,
                reverse_y: true,
            },
            &inner.ttf_fonts,
        )
        .map_err(|e| e.to_string())?
    };
    let mut raw_svg_paths = raw_svg_paths;
    rotate_raw_svg_paths_cw(&mut raw_svg_paths, inner.output_angle(if kind == "dxf" { 11 } else { 10 }));

    let preview_paths = svg_paths_to_gcode(&to_generator_paths(raw_svg_paths.clone(), &screen_axes));
    let preview_stats = compute_stats(&preview_paths, inner.profile.settings.feed_rate, inner.profile.settings.jog_speed);
    let raw_w = (preview_stats.bbox_mm[2] - preview_stats.bbox_mm[0]).max(0.1);
    let raw_h = (preview_stats.bbox_mm[3] - preview_stats.bbox_mm[1]).max(0.1);
    let pw = raw_w.max(20.0);
    let ph = raw_h.max(20.0);

    // EBB 使用真实未夹紧宽度 `raw_w`，避免 `<20mm` 矢量图形坐标偏移
    let machine_paths = if is_ebb {
        screen_paths_to_ebb(&preview_paths, raw_w)
    } else {
        svg_paths_to_gcode(&to_generator_paths(raw_svg_paths, &axes))
    };

    let stats = compute_stats(&machine_paths, inner.profile.settings.feed_rate, inner.profile.settings.jog_speed);
    let polylines = paths_to_polylines(&preview_paths);
    inner.last_pages_machine = vec![machine_paths];
    inner.last_pages_preview_mm = vec![polylines.clone()];
    inner.last_guide_polylines_mm.clear();
    inner.last_page_size_mm = (pw, ph);
    inner.last_transform_size_mm = (raw_w, raw_h);
    inner.last_ext_shift = (0.0, 0.0);
    inner.last_active_frontend_mode = if kind == "dxf" { 11 } else { 10 };
    inner.last_sort_paths = true;
    inner.last_dot_points = None;
    inner.external_gcode = None;

    Ok(MultiPagePreviewResp {
        page_width_mm: pw,
        page_height_mm: ph,
        page_count: 1,
        pages_polylines_mm: vec![polylines],
        guide_polylines_mm: Vec::new(),
        stats,
        grid_line_infos: None,
    })
}

fn encoding_rs_gbk_fallback(bytes: &[u8]) -> Vec<u8> {
    match std::str::from_utf8(bytes) {
        Ok(_) => bytes.to_vec(),
        Err(_) => encoding_rs::GBK.decode(bytes).0.into_owned().into_bytes(),
    }
}

/// 若当前处于「表格」页且外部 `:8899` 接口在最近一次画布快照后修改过元素，则在导出/开始书写前先同步重排刀路。
pub(crate) fn ensure_latest_machine_paths(state: &SharedState) {
    let needs_refresh = {
        let Ok(inner) = state.inner.lock() else { return };
        let Ok(doc) = state.doc.lock() else { return };
        inner.external_gcode.is_none() && doc.active_tab == 2 && doc.revision != inner.last_excel_revision
    };
    if needs_refresh {
        let _ = render_excel_snapshot(state);
    }
}

pub(crate) fn build_active_page_gcode(inner: &AppInner, page_index: usize) -> Result<String, String> {
    if let Some((_, gcode)) = &inner.external_gcode {
        return Ok(gcode.clone());
    }
    let (gs, dialect) = build_gcode_params(&inner.profile);
    if let Some((pts, dwell)) = &inner.last_dot_points {
        return Ok(generate_dot_gcode_for_dialect(pts, *dwell, &gs, &dialect));
    }
    if inner.last_pages_machine.is_empty() {
        return Err("当前画布还没有生成任何刀路".into());
    }
    let idx = page_index.min(inner.last_pages_machine.len() - 1);
    let paths = &inner.last_pages_machine[idx];
    if paths.is_empty() {
        return Err("当前页没有任何可书写的路径".into());
    }
    Ok(generate(
        paths,
        GcodeOpts { near_dst: inner.profile.settings.near_dst, sort: inner.last_sort_paths },
        &gs,
        &dialect,
    ))
}

#[tauri::command]
fn activate_empty_mode(state: State<'_, SharedState>, frontend_mode: usize) -> Result<u64, String> {
    let api_tab = match frontend_mode {
        8 => 10,  // 点阵图
        9 => 11,  // 素描图
        10 => 8,  // SVG矢量图
        11 => 9,  // CAD图纸
        m => m.min(11),
    };
    {
        let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
        inner.last_pages_machine = vec![Vec::new()];
        inner.last_dot_points = None;
        inner.external_gcode = None;
    }
    let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
    if doc.active_tab != api_tab {
        doc.active_tab = api_tab;
        doc.bump_revision();
    }
    Ok(doc.revision)
}

#[tauri::command]
fn export_gcode(state: State<'_, SharedState>, path: String, all_pages: bool, active_page: usize) -> Result<Vec<String>, String> {
    ensure_latest_machine_paths(&state);
    let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let mut written = Vec::new();
    if all_pages && inner.last_pages_machine.len() > 1 && inner.external_gcode.is_none() && inner.last_dot_points.is_none() {
        let p = Path::new(&path);
        let parent = p.parent().unwrap_or_else(|| Path::new("."));
        let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "page".into());
        let (gs, dialect) = build_gcode_params(&inner.profile);
        for (i, paths) in inner.last_pages_machine.iter().enumerate() {
            if paths.is_empty() {
                continue;
            }
            let gc = generate(paths, GcodeOpts { near_dst: inner.profile.settings.near_dst, sort: inner.last_sort_paths }, &gs, &dialect);
            let fp = parent.join(format!("{stem}_{}.gcode", i + 1));
            std::fs::write(&fp, gc).map_err(|e| format!("写出 G-code 失败：{e}"))?;
            written.push(fp.display().to_string());
        }
        if written.is_empty() {
            return Err("当前多页文档没有任何可书写的路径".into());
        }
    } else {
        let gc = build_active_page_gcode(&inner, active_page)?;
        std::fs::write(&path, gc).map_err(|e| format!("写出 G-code 失败：{e}"))?;
        written.push(path);
    }
    Ok(written)
}

pub(crate) fn lex_gcode_words(line: &str) -> Vec<(char, f32)> {
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphabetic() {
            let letter = (b as char).to_ascii_uppercase();
            i += 1;
            while i < bytes.len() && bytes[i] == b' ' {
                i += 1;
            }
            let start = i;
            if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
                i += 1;
            }
            let mut has_digit = false;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                has_digit = true;
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'.' {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    has_digit = true;
                    i += 1;
                }
            }
            // 注意：G-code 中紧凑写法如 `G1 X10Y20E5` 的 `E` 是挤出机轴字而非科学计数法指数
            if has_digit {
                if let Ok(val) = line[start..i].parse::<f32>() {
                    if val.is_finite() {
                        out.push((letter, val));
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    out
}

#[cfg(test)]
fn parse_external_gcode_str(raw: &str) -> Vec<GcodePath> {
    parse_external_gcode_with_profile(raw, None)
}

pub(crate) fn parse_external_gcode_with_profile(raw: &str, profile: Option<&MachineProfileConfig>) -> Vec<GcodePath> {
    let ebb_steps = profile.map_or(80.0, |p| p.ebb.mm_to_steps.max(1) as f32);
    let profile_grbl_kind = profile.and_then(|p| {
        (p.machine.kind.unwrap_or(MachineType::Grbl) == MachineType::Grbl).then_some(p.grbl.kind).flatten()
    });
    let mut z_up_ref: Option<f32> = profile.and_then(|p| match p.machine.kind.unwrap_or(MachineType::Grbl) {
        MachineType::Grbl if p.grbl.kind == Some(GrblType::Stepper) && (p.grbl.z_on - p.grbl.z_off).abs() > 1e-4 => {
            Some(p.grbl.z_off)
        }
        MachineType::Marlin if p.marlin.kind == Some(MarlinType::Stepper) && (p.marlin.pen_down_mm - p.marlin.pen_up_mm).abs() > 1e-4 => {
            Some(p.marlin.pen_up_mm)
        }
        MachineType::KAt if p.kat.kind == Some(MarlinType::Stepper) && (p.kat.pen_down_mm - p.kat.pen_up_mm).abs() > 1e-4 => {
            Some(p.kat.pen_up_mm)
        }
        _ => None,
    });
    let mut s_up_ref: Option<f32> = profile.and_then(|p| {
        if p.machine.kind.unwrap_or(MachineType::Grbl) == MachineType::Grbl
            && p.grbl.kind == Some(GrblType::ServoBachin)
            && p.grbl.pen_up_pos != p.grbl.pen_down_pos
        {
            Some(p.grbl.pen_up_pos as f32)
        } else {
            None
        }
    });

    // 预扫描是否含 M5 关激光/抬笔指令：凡出现 M5 的文件均为标准激光/主轴/Servo 方言，绝不触发 Bachin 反相舵机猜值
    let has_m5 = raw.lines().any(|ln| {
        let stripped = bh_serial::gcode_line::strip_comments(ln);
        let clean = stripped.trim();
        !clean.is_empty()
            && lex_gcode_words(&clean.to_ascii_uppercase())
                .into_iter()
                .any(|(ch, v)| ch == 'M' && v.round() as i32 == 5)
    });
    let allow_bachin_infer = !has_m5 && !matches!(profile_grbl_kind, Some(GrblType::Laser | GrblType::Servo));

    let mut cur_x = 0.0_f32;
    let mut cur_y = 0.0_f32;
    let mut cur_z = 0.0_f32;
    let mut cur_e = 0.0_f32;
    let mut relative = false;
    let mut motion_mode: i32 = 0; // 0=G0, 1=G1, 2=G2(CW), 3=G3(CCW)
    let mut pen_down = false;
    let mut saw_explicit_pen_cmd = false;
    let mut saw_any_xy = false;
    let mut pending_s_val: Option<f32> = None;
    let mut laser_dwell_armed = false;
    let mut gpath = GcodePath::new();
    let mut started_seg = false;

    for raw_line in raw.lines() {
        let stripped = bh_serial::gcode_line::strip_comments(raw_line);
        let clean = stripped.trim();
        if clean.is_empty() {
            continue;
        }
        let upper = clean.to_ascii_uppercase();

        // 兼容 EBB (EiBotBoard) 指令文件：`SP,0` 落笔、`SP,1` 抬笔、`SM,dur,s1,s2` / `XM,dur,dx,dy` 步进移动
        if let Some(rest) = upper.strip_prefix("SP,") {
            saw_explicit_pen_cmd = true;
            let state_num = rest.split(',').next().and_then(|s| s.trim().parse::<i32>().ok()).unwrap_or(1);
            pen_down = state_num == 0;
            started_seg = false;
            continue;
        }
        if let Some(rest) = upper.strip_prefix("XM,") {
            let parts: Vec<f32> = rest.split(',').filter_map(|s| s.trim().parse().ok()).collect();
            if parts.len() >= 3 {
                saw_any_xy = true;
                let nx = cur_x + parts[1] / ebb_steps;
                let ny = cur_y + parts[2] / ebb_steps;
                if pen_down {
                    if !started_seg {
                        gpath.move_to(cur_x, cur_y);
                        started_seg = true;
                    }
                    gpath.line_to(nx, ny);
                }
                cur_x = nx;
                cur_y = ny;
            }
            continue;
        }
        if let Some(rest) = upper.strip_prefix("SM,") {
            let parts: Vec<f32> = rest.split(',').filter_map(|s| s.trim().parse().ok()).collect();
            if parts.len() >= 3 {
                saw_any_xy = true;
                let dx = (parts[1] + parts[2]) * 0.5 / ebb_steps;
                let dy = (parts[1] - parts[2]) * 0.5 / ebb_steps;
                let nx = cur_x + dx;
                let ny = cur_y + dy;
                if pen_down {
                    if !started_seg {
                        gpath.move_to(cur_x, cur_y);
                        started_seg = true;
                    }
                    gpath.line_to(nx, ny);
                }
                cur_x = nx;
                cur_y = ny;
            }
            continue;
        }

        let words = lex_gcode_words(&upper);
        if words.is_empty() {
            continue;
        }

        let mut x_word: Option<f32> = None;
        let mut y_word: Option<f32> = None;
        let mut z_word: Option<f32> = None;
        let mut e_word: Option<f32> = None;
        let mut i_word: f32 = 0.0;
        let mut j_word: f32 = 0.0;
        let mut s_word: Option<f32> = None;
        let mut m_codes: Vec<i32> = Vec::new();
        let mut has_g4 = false;
        let mut has_g92 = false;
        let mut has_non_motion_g = false;

        for &(letter, val) in &words {
            match letter {
                'G' => {
                    let g = val.round() as i32;
                    match g {
                        0..=3 => motion_mode = g,
                        4 => has_g4 = true,
                        10 | 28 | 53 => has_non_motion_g = true,
                        90 => relative = false,
                        91 => relative = true,
                        92 => has_g92 = true,
                        _ => {}
                    }
                }
                'M' => m_codes.push(val.round() as i32),
                'X' => x_word = Some(val),
                'Y' => y_word = Some(val),
                'Z' => z_word = Some(val),
                'E' => e_word = Some(val),
                'I' => i_word = val,
                'J' => j_word = val,
                'S' => s_word = Some(val),
                _ => {}
            }
        }

        if has_g92 {
            if let Some(x) = x_word {
                cur_x = x;
            }
            if let Some(y) = y_word {
                cur_y = y;
            }
            if let Some(z) = z_word {
                cur_z = z;
            }
            if let Some(e) = e_word {
                cur_e = e;
            }
            started_seg = false;
            continue;
        }
        if has_non_motion_g {
            started_seg = false;
            continue;
        }
        if has_g4 {
            if laser_dwell_armed {
                gpath.move_to(cur_x, cur_y);
                gpath.line_to(cur_x + 0.12, cur_y);
                laser_dwell_armed = false;
                pending_s_val = None;
                started_seg = false;
            }
            continue;
        }

        let eval_spindle_pen = |s: f32, s_up: Option<f32>| -> bool {
            if let Some(up) = s_up {
                (s - up).abs() > 0.5
            } else {
                s > 0.0
            }
        };

        let mut dynamic_laser_m4 = false;
        for &m in &m_codes {
            match m {
                3 | 4 => {
                    saw_explicit_pen_cmd = true;
                    let s = s_word.unwrap_or(1000.0);
                    pen_down = eval_spindle_pen(s, s_up_ref);
                    if m == 4 {
                        dynamic_laser_m4 = true;
                    }
                    if pen_down {
                        if allow_bachin_infer && m == 3 && s_word.is_some() && s > 0.0 && s <= 255.0 {
                            pending_s_val = Some(s);
                        } else {
                            pending_s_val = None;
                        }
                        laser_dwell_armed = !dynamic_laser_m4 && x_word.is_none() && y_word.is_none();
                    } else {
                        pending_s_val = None;
                        laser_dwell_armed = false;
                    }
                    started_seg = false;
                }
                5 | 107 => {
                    saw_explicit_pen_cmd = true;
                    pen_down = false;
                    pending_s_val = None;
                    laser_dwell_armed = false;
                    started_seg = false;
                }
                106 => {
                    saw_explicit_pen_cmd = true;
                    pen_down = s_word.unwrap_or(255.0) > 0.0;
                    started_seg = false;
                }
                280 => {
                    saw_explicit_pen_cmd = true;
                    if let Some(s) = s_word {
                        let up_pos = profile.and_then(|p| match p.machine.kind.unwrap_or(MachineType::Grbl) {
                            MachineType::Marlin => Some(p.marlin.pen_up_pos as f32),
                            MachineType::KAt => Some(p.kat.pen_up_pos as f32),
                            _ => None,
                        });
                        pen_down = match up_pos {
                            Some(up) => (s - up).abs() > 0.5,
                            None => s < 35.0,
                        };
                        started_seg = false;
                    }
                }
                _ => {}
            }
        }
        if x_word.is_none() && y_word.is_none() && z_word.is_none() && e_word.is_none() {
            if m_codes.is_empty() {
                if let Some(s) = s_word {
                    saw_explicit_pen_cmd = true;
                    pen_down = eval_spindle_pen(s, s_up_ref);
                    pending_s_val = None;
                    laser_dwell_armed = pen_down;
                    started_seg = false;
                }
            }
            continue;
        }

        if let Some(zv) = z_word {
            saw_explicit_pen_cmd = true;
            cur_z = if relative { cur_z + zv } else { zv };
            let z = cur_z;
            if x_word.is_none() && y_word.is_none() {
                if motion_mode == 0 || (!saw_any_xy && z_up_ref.is_none() && z > 0.0) {
                    z_up_ref = Some(z);
                    pen_down = false;
                } else if let Some(z_up) = z_up_ref {
                    pen_down = (z - z_up).abs() > 0.02;
                } else {
                    pen_down = if z < 0.0 { true } else { z > 0.05 && motion_mode == 1 };
                }
            } else if let Some(z_up) = z_up_ref {
                pen_down = (z - z_up).abs() > 0.02;
            } else {
                pen_down = if z < 0.0 { true } else { z > 0.05 && motion_mode == 1 };
            }
            started_seg = false;
        } else if x_word.is_none() && y_word.is_none() {
            if let Some(ev) = e_word {
                // Marlin E_Stepper 独立抬落笔行
                saw_explicit_pen_cmd = true;
                cur_e = if relative { cur_e + ev } else { ev };
                let e = cur_e;
                if motion_mode == 0 || (!saw_any_xy && z_up_ref.is_none() && e > 0.0) {
                    z_up_ref = Some(e);
                    pen_down = false;
                } else if let Some(e_up) = z_up_ref {
                    pen_down = (e - e_up).abs() > 0.02;
                } else {
                    pen_down = e > 0.05 && motion_mode == 1;
                }
                started_seg = false;
            }
            continue;
        }

        if x_word.is_none() && y_word.is_none() {
            continue;
        }

        // 若无 M5 的 Bachin 文件头发送了 `M3 S50`（反相舵机抬笔）紧接着立刻执行 `G0` 空移，自动锁定 `S50` 为抬笔脉宽
        if motion_mode == 0 && pen_down {
            if let Some(sv) = pending_s_val.take() {
                if s_up_ref.is_none() {
                    s_up_ref = Some(sv);
                    pen_down = false;
                }
            }
        }
        laser_dwell_armed = false;
        saw_any_xy = true;

        let nx = match x_word {
            Some(v) => if relative { cur_x + v } else { v },
            None => cur_x,
        };
        let ny = match y_word {
            Some(v) => if relative { cur_y + v } else { v },
            None => cur_y,
        };
        if let Some(s) = s_word {
            if m_codes.is_empty() {
                saw_explicit_pen_cmd = true;
                pen_down = eval_spindle_pen(s, s_up_ref);
            }
        }

        let drawing = motion_mode >= 1 && (pen_down || !saw_explicit_pen_cmd);
        if drawing {
            pending_s_val = None;
            if !started_seg {
                gpath.move_to(cur_x, cur_y);
                started_seg = true;
            }
            if (motion_mode == 2 || motion_mode == 3) && (i_word != 0.0 || j_word != 0.0) {
                let cx = cur_x + i_word;
                let cy = cur_y + j_word;
                let r = (cur_x - cx).hypot(cur_y - cy);
                if r > 1e-4 {
                    let a0 = (cur_y - cy).atan2(cur_x - cx);
                    let sweep = if (nx - cur_x).hypot(ny - cur_y) <= 1e-4 {
                        if motion_mode == 2 {
                            -std::f32::consts::TAU
                        } else {
                            std::f32::consts::TAU
                        }
                    } else {
                        let a1 = (ny - cy).atan2(nx - cx);
                        let mut sw = a1 - a0;
                        if motion_mode == 2 {
                            if sw >= -1e-5 {
                                sw -= std::f32::consts::TAU;
                            }
                        } else if sw <= 1e-5 {
                            sw += std::f32::consts::TAU;
                        }
                        sw
                    };
                    let steps = ((sweep.abs() * r / 0.5).ceil() as usize).clamp(6, 128);
                    for s in 1..steps {
                        let ang = a0 + sweep * (s as f32 / steps as f32);
                        gpath.line_to(cx + r * ang.cos(), cy + r * ang.sin());
                    }
                }
                gpath.line_to(nx, ny);
            } else {
                gpath.line_to(nx, ny);
            }
        } else {
            started_seg = false;
        }

        cur_x = nx;
        cur_y = ny;
    }

    if gpath.types.is_empty() { Vec::new() } else { vec![gpath] }
}

#[tauri::command]
fn load_external_gcode(state: State<'_, SharedState>, path: String) -> Result<MultiPagePreviewResp, String> {
    let raw = std::fs::read_to_string(&path).map_err(|e| format!("读取 G-code 失败：{e}"))?;
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let paths = parse_external_gcode_with_profile(&raw, Some(&inner.profile));
    let stats = compute_stats(&paths, inner.profile.settings.feed_rate, inner.profile.settings.jog_speed);
    // 若外部 G-code 含负向坐标（如中心原点或右下原点反转），将预览折线平移到纸面可视区，不影响原始发送文本
    let shift_x = if stats.bbox_mm[0] < 0.0 { -stats.bbox_mm[0] + 5.0 } else { 0.0 };
    let shift_y = if stats.bbox_mm[1] < 0.0 { -stats.bbox_mm[1] + 5.0 } else { 0.0 };
    let pw = (stats.bbox_mm[2] + shift_x).max(210.0);
    let ph = (stats.bbox_mm[3] + shift_y).max(297.0);
    let polylines: Vec<Vec<[f32; 2]>> = paths_to_polylines(&paths)
        .into_iter()
        .map(|seg| seg.into_iter().map(|[x, y]| [x + shift_x, y + shift_y]).collect())
        .collect();
    inner.external_gcode = Some((path, raw));
    inner.last_dot_points = None;
    inner.last_pages_machine = vec![paths];
    inner.last_pages_preview_mm = vec![polylines.clone()];
    inner.last_page_size_mm = (pw, ph);
    inner.last_transform_size_mm = (pw, ph);
    inner.last_ext_shift = (shift_x, shift_y);

    Ok(MultiPagePreviewResp {
        page_width_mm: pw,
        page_height_mm: ph,
        page_count: 1,
        pages_polylines_mm: vec![polylines],
        guide_polylines_mm: Vec::new(),
        stats,
        grid_line_infos: None,
    })
}

#[tauri::command]
fn clear_external_gcode(state: State<'_, SharedState>) -> Result<(), String> {
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    inner.external_gcode = None;
    Ok(())
}

#[tauri::command]
fn serial_connect(state: State<'_, SharedState>, port: String, baud: u32) -> Result<TelemetrySnapshot, String> {
    let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
    ser.connect(&port, baud)?;
    Ok(ser.snapshot())
}

#[tauri::command]
fn serial_disconnect(state: State<'_, SharedState>) -> Result<TelemetrySnapshot, String> {
    let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
    ser.disconnect();
    Ok(ser.snapshot())
}

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "camelCase")]
enum SerialActionCmd {
    Jog { dx: f32, dy: f32, dz: f32 },
    PenUp,
    PenDown,
    GoHome,
    SetZero,
    Sleep,
    Homing,
    Unlock,
    Reset,
    Macro { index: u8 },
    Raw { line: String },
}

#[tauri::command]
fn serial_action(state: State<'_, SharedState>, action: SerialActionCmd) -> Result<TelemetrySnapshot, String> {
    let (jog_speed, m1, m2, m3) = {
        let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
        (
            inner.profile.settings.jog_speed as f32,
            inner.profile.advanced.macro1.clone().unwrap_or_default(),
            inner.profile.advanced.macro2.clone().unwrap_or_default(),
            inner.profile.advanced.macro3.clone().unwrap_or_default(),
        )
    };
    let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
    if !ser.machine.port.is_open() {
        return Err("尚未连接写字机".into());
    }
    if ser.sd_uploading() {
        if matches!(action, SerialActionCmd::Reset) {
            ser.sd_cancel_upload();
        } else {
            return Err("正在保存文件到 SD 卡，手动控制的指令会被写进文件，请等保存完成或先取消".into());
        }
    }
    if ser.machine.params_writing() && !matches!(action, SerialActionCmd::Reset) {
        return Err("正在写入固件参数，请稍候".into());
    }
    if ser.machine.streamer.is_running() || ser.pending_kat_streaming() || ser.waiting_paper_change {
        if matches!(action, SerialActionCmd::Reset) {
            ser.stop_stream();
        } else if matches!(action, SerialActionCmd::Raw { .. }) && (ser.machine.streamer.is_paused() || ser.waiting_paper_change) {
            // 暂停或等待换纸时允许串口控制台发送 Raw 指令便于查询/排障
        } else {
            return Err("正在流式书写或队列换纸等待中，请先暂停或终止当前任务再执行手动控制".into());
        }
    }
    match action {
        SerialActionCmd::Jog { dx, dy, dz } => {
            ser.machine.jog(dx, dy, dz, jog_speed).map_err(|e| e.to_string())?;
        }
        SerialActionCmd::PenUp => ser.machine.pen(true),
        SerialActionCmd::PenDown => ser.machine.pen(false),
        SerialActionCmd::GoHome => ser.machine.go_home(),
        SerialActionCmd::SetZero => ser.machine.set_zero(),
        SerialActionCmd::Sleep => ser.machine.sleep(),
        SerialActionCmd::Homing => ser.machine.homing_cycle(),
        SerialActionCmd::Unlock => ser.machine.unlock(),
        SerialActionCmd::Reset => ser.machine.reset(),
        SerialActionCmd::Macro { index } => {
            let text = match index {
                1 => m1,
                2 => m2,
                _ => m3,
            };
            for ln in text.lines().map(str::trim).filter(|s| !s.is_empty()) {
                ser.machine.send(ln, true);
            }
        }
        SerialActionCmd::Raw { line } => {
            if !line.trim().is_empty() {
                ser.machine.send(line.trim(), true);
            }
        }
    }
    ser.drain_after_action();
    Ok(ser.snapshot())
}

#[tauri::command]
fn stream_start(state: State<'_, SharedState>, active_page: usize) -> Result<TelemetrySnapshot, String> {
    ensure_latest_machine_paths(&state);
    let (gcode, tc) = {
        let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
        (build_active_page_gcode(&inner, active_page)?, current_stream_trace_ctx(&inner))
    };
    let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
    ser.start_stream_with_ctx(&gcode, tc)?;
    Ok(ser.snapshot())
}

#[tauri::command]
fn stream_pause_resume(state: State<'_, SharedState>) -> Result<TelemetrySnapshot, String> {
    let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
    ser.toggle_pause();
    Ok(ser.snapshot())
}

#[tauri::command]
fn stream_stop(state: State<'_, SharedState>) -> Result<TelemetrySnapshot, String> {
    let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
    ser.stop_stream();
    Ok(ser.snapshot())
}

// ==================== 读写机器固件参数 ====================

#[tauri::command]
fn fw_state(state: State<'_, SharedState>) -> Result<FwParamsSnapshot, String> {
    let ser = state.serial.lock().map_err(|_| "串口锁异常")?;
    Ok(ser.fw_snapshot())
}

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "camelCase")]
enum FwActionCmd {
    /// 读回参数（Grbl `$$` / Marlin `M501`）。
    Read,
    /// Grbl「应用」：`[[N, 值], ...]`，只写变化的项。
    WriteGrbl { values: Vec<(i32, f32)> },
    /// Marlin「保存」：`[[步数XYZE], [最大速度XYZE], [加速度XYZE]]`。
    WriteMarlin { params: [[f32; 4]; 3] },
    /// Marlin「恢复出厂设置」。
    FactoryReset,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FwActionResp {
    state: FwParamsSnapshot,
    /// 写入时实际下发的行数。
    written: usize,
}

#[tauri::command]
fn fw_action(state: State<'_, SharedState>, action: FwActionCmd) -> Result<FwActionResp, String> {
    let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
    let written = match action {
        FwActionCmd::Read => {
            ser.fw_read()?;
            0
        }
        FwActionCmd::WriteGrbl { values } => ser.fw_write_grbl(&values)?,
        FwActionCmd::WriteMarlin { params } => ser.fw_write_marlin(params)?,
        FwActionCmd::FactoryReset => {
            ser.fw_factory_reset()?;
            0
        }
    };
    Ok(FwActionResp { state: ser.fw_snapshot(), written })
}

/// Grbl「导出参数」：格式，键是 `N`、值是 `Float.toString`（这里按 N 排序）。
#[tauri::command]
fn fw_export_grbl(path: String, values: Vec<(i32, f32)>) -> Result<String, String> {
    if values.is_empty() {
        return Err("还没有读到固件参数，请先连接写字机并读取".into());
    }
    let mut sorted = values;
    sorted.sort_by_key(|(id, _)| *id);
    let mut text = String::from("#Grbl firmware settings\n");
    for (id, v) in sorted {
        if !v.is_finite() {
            return Err(format!("${id} 的值不是数字"));
        }
        text.push_str(&format!("{id}={}\n", bh_serial::javafmt::java_float(v)));
    }
    let mut p = PathBuf::from(&path);
    if p.extension().is_none() {
        p.set_extension("properties");
    }
    std::fs::write(&p, text).map_err(|e| format!("导出失败：{e}"))?;
    Ok(p.display().to_string())
}

/// Grbl「导入参数」：读 properties（键 `N` 或 `$N`），只返回能解析成数字的项，由界面填进表格（不直接下发）。
#[tauri::command]
fn fw_import_grbl(path: String) -> Result<Vec<(i32, f32)>, String> {
    let bytes = std::fs::read(&path).map_err(|e| format!("导入失败：{e}"))?;
    // Properties 是 ISO-8859-1；参数文件只有 ASCII
    let text: String = bytes.iter().map(|&b| b as char).collect();
    let mut out: Vec<(i32, f32)> = bh_config::properties::parse(&text)
        .into_iter()
        .filter_map(|(k, v)| {
            let id = k.trim().trim_start_matches('$').parse::<i32>().ok()?;
            let val = v.trim().parse::<f32>().ok().filter(|x| x.is_finite())?;
            Some((id, val))
        })
        .collect();
    out.sort_by_key(|(id, _)| *id);
    if out.is_empty() {
        return Err("文件里没有可用的 Grbl 参数（每行应为 N=数值）".into());
    }
    Ok(out)
}

// ==================== SD 卡文件 ====================

#[tauri::command]
fn sd_state(state: State<'_, SharedState>, dir: String) -> Result<SdSnapshot, String> {
    let ser = state.serial.lock().map_err(|_| "串口锁异常")?;
    Ok(ser.sd_snapshot(&dir))
}

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "camelCase")]
enum SdActionCmd {
    Refresh,
    Init,
    Print { path: String },
    Delete { path: String },
    CancelUpload,
}

#[tauri::command]
fn sd_action(state: State<'_, SharedState>, action: SdActionCmd, dir: String) -> Result<SdSnapshot, String> {
    let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
    match action {
        SdActionCmd::Refresh => ser.sd_refresh()?,
        SdActionCmd::Init => ser.sd_init()?,
        SdActionCmd::Print { path } => ser.sd_print(&path)?,
        SdActionCmd::Delete { path } => ser.sd_delete(&path)?,
        SdActionCmd::CancelUpload => ser.sd_cancel_upload(),
    }
    Ok(ser.sd_snapshot(&dir))
}

/// 「保存到SD卡」：当前页存成 `<名字>.gco`；「保存全部页面」：每页存成 `<名字>_<页码>.gco`。
#[tauri::command]
fn sd_upload(
    state: State<'_, SharedState>,
    name: String,
    all_pages: bool,
    active_page: usize,
) -> Result<SdSnapshot, String> {
    let base = bh_serial::sd::sanitize_upload_name(&name)
        .ok_or("文件名不能为空，只能用英文字母、数字、下划线或短横线（不能为中文）")?;
    ensure_latest_machine_paths(&state);
    let jobs: Vec<(String, String)> = {
        let inner = state.inner.lock().map_err(|_| "状态锁异常")?;
        if all_pages && inner.external_gcode.is_none() && inner.last_dot_points.is_none() {
            let (gs, dialect) = build_gcode_params(&inner.profile);
            let opts = GcodeOpts { near_dst: inner.profile.settings.near_dst, sort: inner.last_sort_paths };
            inner
                .last_pages_machine
                .iter()
                .enumerate()
                .filter(|(_, paths)| !paths.is_empty())
                .map(|(i, paths)| (format!("{base}_{}", i + 1), generate(paths, opts, &gs, &dialect)))
                .collect()
        } else {
            vec![(base, build_active_page_gcode(&inner, active_page)?)]
        }
    };
    let mut ser = state.serial.lock().map_err(|_| "串口锁异常")?;
    ser.sd_upload(jobs)?;
    Ok(ser.sd_snapshot(""))
}

// ==================== 表格编辑器「导出Excel」（） ====================

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportSheetXlsxReq {
    path: String,
    all_data: Vec<Vec<Option<String>>>,
    merges: Vec<Value>,
    col_widths_px: Vec<f32>,
    row_heights_px: Vec<f32>,
}

#[tauri::command]
fn excel_export_xlsx(req: ExportSheetXlsxReq) -> Result<String, String> {
    let merges: Vec<ExcelRange> = req
        .merges
        .iter()
        .map(|r| {
            let gi = |k: &str| r.get(k).and_then(Value::as_i64).unwrap_or(0).clamp(0, i32::MAX as i64) as i32;
            ExcelRange { first_row: gi("firstRow"), last_row: gi("lastRow"), first_col: gi("firstCol"), last_col: gi("lastCol") }
        })
        .collect();
    let table = bh_excel::export::ExportTable {
        data: &req.all_data,
        merges: &merges,
        col_widths_px: &req.col_widths_px,
        row_heights_px: &req.row_heights_px,
        dpi: 96,
    };
    let mut path = PathBuf::from(&req.path);
    if path.extension().is_none_or(|e| !e.eq_ignore_ascii_case("xlsx")) {
        path.set_extension("xlsx");
    }
    bh_excel::export::save_xlsx(&table, &path).map_err(|e| match e {
        bh_excel::Error::Io(io) if io.kind() == std::io::ErrorKind::PermissionDenied => {
            "请先关闭已打开的Excel（文件被占用，无法写入）".to_string()
        }
        other => other.to_string(),
    })?;
    Ok(path.display().to_string())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HeartbeatResp {
    telemetry: TelemetrySnapshot,
    api_active_tab: usize,
    api_element_count: usize,
    api_revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    api_open_event: Option<ApiOpenSyncEvent>,
}

#[tauri::command]
fn get_telemetry(state: State<'_, SharedState>) -> Result<HeartbeatResp, String> {
    let telemetry = state.serial.lock().map_err(|_| "串口锁异常")?.snapshot();
    let (api_active_tab, api_element_count, api_revision) = state
        .doc
        .lock()
        .map(|d| (d.active_tab, d.template.items.len(), d.revision))
        .unwrap_or((2, 0, 0));
    let api_open_event = state.inner.lock().ok().and_then(|mut i| {
        if telemetry.grbl_locked_bachin {
            i.profile.grbl.kind = Some(GrblType::ServoBachin);
        }
        // 所有 Grbl 机型读回 `$$` 的 `$30/$31/$6` 均同步到当前配置视图
        if let Some(up) = telemetry.grbl_pen_up_pos {
            i.profile.grbl.pen_up_pos = up;
        }
        if let Some(dn) = telemetry.grbl_pen_down_pos {
            i.profile.grbl.pen_down_pos = dn;
        }
        if let Some(eco) = telemetry.grbl_eco_servo {
            i.profile.grbl.eco_servo = eco;
        }
        i.pending_api_open.take()
    });
    Ok(HeartbeatResp {
        telemetry,
        api_active_tab,
        api_element_count,
        api_revision,
        api_open_event,
    })
}

/// 启动时按上次退出时记下的状态恢复窗口（`MainWindowData.state`，6 = 最大化）。
fn restore_window_state(app: &tauri::AppHandle) {
    use tauri::Manager;
    let state = app.state::<SharedState>();
    let maximized = state.inner.lock().map(|i| i.profile.main_window.state & 6 == 6).unwrap_or(false);
    if maximized {
        if let Some(w) = app.get_webview_window("main") {
            let _ = w.maximize();
        }
    }
}

/// 退出前把窗口是否最大化写回当前机器的 `MainWindowData.json`。只写这一个文件，
/// 不连带保存「仅本次会话」改过但没存盘的其他设置。
pub(crate) fn save_window_state(app: &tauri::AppHandle) {
    use tauri::Manager;
    let Some(w) = app.get_webview_window("main") else { return };
    let maximized = w.is_maximized().unwrap_or(false);
    let state = app.state::<SharedState>();
    let Ok(mut inner) = state.inner.lock() else { return };
    inner.profile.main_window.state = if maximized { 6 } else { 0 };
    if let Some(dir) = &inner.config_dir {
        let name = inner.profile.machine.name.as_deref().filter(|s| !s.is_empty()).unwrap_or("默认Grbl机器");
        let path = dir.machine_dir(name).join("MainWindowData.json");
        if let Err(e) = bh_config::save_file(&path, &inner.profile.main_window) {
            errlog::log("退出", &format!("保存窗口状态失败：{e}"));
        }
    }
}

/// 解析 `default.properties` 中的 `fixed_machine_type`（区分大小写，
/// 合法值为 `Ebb` / `Grbl` / `Marlin` / `K_AT`）；为空或无法识别时返回 `None`，启动时弹出机型选择。
pub(crate) fn fixed_machine_type(d: &DefaultConfig) -> Option<MachineType> {
    let raw = d.get("fixed_machine_type")?;
    if raw.trim().is_empty() {
        return None;
    }
    serde_json::from_value(Value::String(raw.to_string())).ok()
}

fn kind_label(kind: MachineType) -> &'static str {
    match kind {
        MachineType::Ebb => "EBB",
        MachineType::Grbl => "Grbl",
        MachineType::Marlin => "Marlin",
        MachineType::KAt => "K_AT",
    }
}

/// 启动时「机器选择」窗口点 × 等同退出程序，这里仍先确认。
#[tauri::command]
fn request_exit(app: tauri::AppHandle) {
    confirm_exit(app);
}

/// 点窗口 × 时确认退出；正在书写时多提醒一句。
fn confirm_exit(app: tauri::AppHandle) {
    use std::sync::atomic::Ordering;
    use tauri::Manager;
    static ASKING: AtomicBool = AtomicBool::new(false);
    if ASKING.swap(true, Ordering::SeqCst) {
        return;
    }
    let streaming = app
        .state::<SharedState>()
        .serial
        .lock()
        .map(|s| s.snapshot_is_streaming())
        .unwrap_or(false);
    // 系统对话框会阻塞，放到单独线程，不卡界面消息循环
    std::thread::spawn(move || {
        let mut desc = String::from("你是否想要退出该程序吗？");
        if streaming {
            desc.push_str("\n\n正在书写，退出会中断书写。");
        }
        let yes = rfd::MessageDialog::new()
            .set_title("确认退出")
            .set_description(desc)
            .set_buttons(rfd::MessageButtons::YesNo)
            .set_level(if streaming { rfd::MessageLevel::Warning } else { rfd::MessageLevel::Info })
            .show()
            == rfd::MessageDialogResult::Yes;
        ASKING.store(false, Ordering::SeqCst);
        if yes {
            save_window_state(&app);
            app.exit(0);
        }
    });
}

fn main() {
    let raw_args: Vec<String> = std::env::args().collect();
    let startup_tool = match porting_ext::dispatch_cli_font_tools(&raw_args) {
        porting_ext::CliDispatch::ExitCode(code) => std::process::exit(code),
        porting_ext::CliDispatch::OpenGuiTool(tool) => Some(tool),
        porting_ext::CliDispatch::NormalGui => None,
    };

    let app_dir = locate_app_dir();
    errlog::install(app_dir.as_deref(), default_autosave_dir().as_deref());
    let default_cfg = app_dir
        .as_ref()
        .and_then(|p| DefaultConfig::load(p.join("default.properties")).ok())
        .unwrap_or_default();
    let config_dir = ConfigDir::user_default();
    let autosave = default_autosave_dir().map(autosave::Autosave::claim);
    let mut machines = config_dir
        .as_ref()
        .and_then(|dir| dir.machines(&default_cfg).ok())
        .unwrap_or_default();
    let mut profile = config_dir
        .as_ref()
        .and_then(|dir| dir.load_active(&default_cfg, None).ok())
        .unwrap_or_else(|| {
            let def_m = MachineData {
                name: Some("默认Grbl机器".into()),
                kind: Some(MachineType::Grbl),
                is_default: true,
                extra: Map::new(),
            };
            MachineProfileConfig::defaults(&default_cfg, def_m)
        });
    // `fixed_machine_type` 定死机型时不弹机器选择（标准 此时用一台空名、该机型的机器，配置落在根目录；
    // Rust 仍按机器分目录：优先用默认机器，其次列表里第一台同机型的，都没有就用一台只在内存里的「默认X机器」）
    let fixed_kind = fixed_machine_type(&default_cfg);
    if let Some(kind) = fixed_kind {
        if profile.machine.kind != Some(kind) {
            let picked = machines
                .iter()
                .find(|m| m.kind == Some(kind))
                .cloned()
                .unwrap_or_else(|| MachineData {
                    name: Some(format!("默认{}机器", kind_label(kind))),
                    kind: Some(kind),
                    is_default: false,
                    extra: Map::new(),
                });
            if !machines.iter().any(|m| m.name == picked.name) {
                machines.push(picked.clone());
            }
            profile = config_dir
                .as_ref()
                .and_then(|dir| dir.load_machine(&default_cfg, picked.clone()).ok())
                .unwrap_or_else(|| MachineProfileConfig::defaults(&default_cfg, picked));
        }
    }
    // 命令行直达字体转换工具时不弹机器选择
    let startup_machine_pick = fixed_kind.is_none() && startup_tool.is_none();
    // 启动时默认将自动关机复位为 false（会话级单次有效，防止上次遗留勾选在测试短任务后意外关机）
    profile.controller.auto_shutdown = false;
    if machines.is_empty() {
        machines.push(profile.machine.clone());
    }

    let mut gfont_list = Vec::new();
    let doc = match app_dir.as_ref().map(|a| FontLib::open(a.join("gcodeFonts"))) {
        Some(Ok(fonts)) => {
            // 保持 FontLib::open 的跨平台稳定字典序
            gfont_list = fonts.file_names().collect();
            let mut canvas = Canvas::a4(profile.axes.clone());
            canvas.dpi = 96;
            bh_api::Doc::with_engine(bh_api::Engine {
                fonts,
                rng: Rngs::with_seed(now_ms()),
                fs: profile.fonts_set.clone(),
                d: default_cfg.clone(),
                canvas,
            })
        }
        _ => bh_api::Doc::default(),
    };

    let shared_doc = Arc::new(Mutex::new(doc));

    // 串口轮询线程（仅在用户手动点击「连接」打开端口后才做非阻塞读写，绝不主动枚举或打开任何串口）
    let mut init_serial = SerialManager::new(&profile);
    if let Some(ref cdir) = config_dir {
        init_serial.bind_queue_cache(cdir.root.join("KAT_files_chache.json"));
    }
    let serial = Arc::new(Mutex::new(init_serial));
    {
        let ser_bg = Arc::clone(&serial);
        // 连着机器时 2ms 一轮（读串口已不阻塞，空转很轻），应答一到就发下一行；没连接时 40ms 一轮
        std::thread::spawn(move || {
            let mut open = false;
            loop {
                std::thread::sleep(Duration::from_millis(if open { 2 } else { 40 }));
                if let Ok(mut s) = ser_bg.lock() {
                    s.tick();
                    open = s.machine.port.is_open();
                }
            }
        });
    }

    let listener_opt = std::net::TcpListener::bind(("127.0.0.1", bh_api::DEFAULT_PORT)).ok();
    let api_bound = listener_opt.is_some();

    let shared = SharedState {
        doc: Arc::clone(&shared_doc),
        inner: Arc::new(Mutex::new(AppInner {
            app_dir,
            default_cfg,
            config_dir,
            autosave,
            machines,
            profile,
            gfont_list,
            ttf_fonts: system_font_library(),
            api_bound,
            media: None,
            last_pages_machine: vec![Vec::new()],
            last_pages_preview_mm: vec![Vec::new()],
            last_guide_polylines_mm: Vec::new(),
            last_page_size_mm: (210.0, 297.0),
            last_transform_size_mm: (210.0, 297.0),
            last_canvas_landscape: false,
            last_canvas_angle_deg: 0.0,
            last_origin_offset_mm: (0.0, 0.0),
            last_ext_shift: (0.0, 0.0),
            last_active_frontend_mode: 2,
            last_excel_revision: 0,
            last_sort_paths: false,
            last_dot_points: None,
            external_gcode: None,
            font_catalog_cache: None,
            word_doc: None,
            last_note_req: None,
            last_grid_req: None,
            startup_tool,
            startup_machine_pick,
            pending_api_open: None,
            output_angles: HashMap::new(),
        })),
        serial,
        export_cancel: Arc::new(AtomicBool::new(false)),
        export_progress: Arc::new(Mutex::new(ExportProgressSnapshot::default())),
    };

    // 启动本地 HTTP 接口 127.0.0.1:8899（`/open` 在不持 `doc` 锁的情况下调用外部回调，按 `inner -> doc` 规范锁序彻底消除死锁）
    if let Some(listener) = listener_opt {
        let doc_for_http = Arc::clone(&shared_doc);
        let ext_open = build_api_external_open_handler(&shared);
        std::thread::spawn(move || {
            let _ = bh_api::serve_listener_with_open(listener, doc_for_http, Some(ext_open));
        });
    }

    tauri::Builder::default()
        .manage(shared)
        .setup(|app| {
            setup_system_tray(app);
            restore_window_state(app.handle());
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == "main" {
                    api.prevent_close();
                    confirm_exit(tauri::Manager::app_handle(window).clone());
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_init_state,
            list_serial_ports,
            pick_open_file,
            pick_open_files,
            pick_save_file,
            pick_directory,
            save_profile_config,
            switch_or_create_machine,
            delete_machine,
            request_exit,
            get_excel_canvas,
            excel_set_paper,
            excel_set_bg_alpha,
            excel_load_bg_image,
            excel_clear_bg_image,
            excel_new_template,
            excel_save_template,
            excel_load_template,
            excel_autosave_tick,
            excel_check_autosave,
            excel_restore_autosave,
            excel_backup_autosave,
            excel_set_origin_offset,
            errlog::log_frontend_error,
            set_output_angle,
            rotate_image_media,
            inspect_pdf_file,
            check_symbol_support,
            check_missing_text_chars,
            inspect_missing_text_chars,
            list_font_catalog,
            import_gfont_files,
            delete_gfont_file,
            save_fonts_dialog_data,
            preview_font_text,
            import_document_text,
            excel_upsert_text,
            excel_preview_formula,
            excel_upsert_formula,
            excel_upsert_vector,
            excel_import_svg_element,
            excel_preview_flow,
            excel_upsert_flow,
            flow_save_file,
            flow_open_file,
            excel_parse_table_file,
            excel_upsert_sheet,
            excel_update_sheet_cell,
            excel_recognize_sheet_from_bg,
            excel_auto_align_sheet,
            excel_set_element_fonts,
            excel_toggle_sheet_border,
            excel_inspect_batch_workbook,
            excel_batch_export_sheets,
            excel_export_xlsx,
            excel_transform_box,
            excel_undo,
            excel_redo,
            render_note_tab,
            note_manage_template,
            render_word_tab,
            word_apply_action,
            word_manage_paper,
            save_word_file,
            load_word_file,
            render_grid_tab,
            grid_manage_template,
            save_word_content_format,
            load_media_for_image_tab,
            image_auto_threshold,
            render_image_tab,
            render_vector_file_tab,
            activate_empty_mode,
            export_gcode,
            export_document,
            get_export_progress,
            cancel_export,
            load_external_gcode,
            clear_external_gcode,
            serial_connect,
            serial_disconnect,
            serial_action,
            serial_clear_console,
            stream_start,
            stream_pause_resume,
            stream_stop,
            get_active_stream_trace,
            queue_action,
            execute_system_shutdown,
            cancel_system_shutdown,
            sd_state,
            sd_action,
            sd_upload,
            fw_state,
            fw_action,
            fw_export_grbl,
            fw_import_grbl,
            export_settings_zip,
            import_settings_zip,
            save_tab_state,
            hide_to_tray,
            font_tool_inspect_shp,
            font_tool_shp_to_gfont,
            font_tool_gfont_to_shp,
            font_tool_upgrade_old,
            get_telemetry,
        ])
        .run(tauri::generate_context!())
        .expect("启动笔绘工坊桌面端失败");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_machine_type_parses_strict_enum_names() {
        let parse = |s: &str| fixed_machine_type(&DefaultConfig::from_latin1(s.as_bytes()));
        assert_eq!(parse("fixed_machine_type=Grbl"), Some(MachineType::Grbl));
        assert_eq!(parse("fixed_machine_type=K_AT"), Some(MachineType::KAt));
        assert_eq!(parse("fixed_machine_type=Ebb"), Some(MachineType::Ebb));
        assert_eq!(parse("fixed_machine_type=Marlin"), Some(MachineType::Marlin));
        assert_eq!(parse("fixed_machine_type=grb1"), None);
        assert_eq!(parse("fixed_machine_type=grbl"), None);
        assert_eq!(parse("fixed_machine_type=EBB"), None);
        assert_eq!(parse("fixed_machine_type="), None);
        assert_eq!(parse("fixed_machine_type=  "), None);
        assert_eq!(parse("machine=bihui"), None);
    }

    /// 模板里元素 `pageInfo`（对象或 JSON 字符串）与表格每格 `infos` 的 `fontPath` 都要收集到。
    #[test]
    fn collect_font_paths_walks_elements_and_cell_infos() {
        let v = json!({
            "items": [
                { "pageInfo": { "fontPath": ["甲.gfont", "乙.gfont"] } },
                { "pageInfo": "{\"fontPath\":[\"丙.gfont\"]}" },
                { "infos": [[{ "fontPath": ["丁.gfont"] }, { "fontPath": ["甲.gfont"] }]] }
            ]
        });
        let mut out = Vec::new();
        collect_font_paths(&v, &mut out);
        assert_eq!(out, vec!["甲.gfont", "乙.gfont", "丙.gfont", "丁.gfont", "甲.gfont"]);
    }

    #[test]
    fn quarter_angle_normalizes() {
        assert_eq!(normalize_quarter_angle(0.0), 0.0);
        assert_eq!(normalize_quarter_angle(450.0), 90.0);
        assert_eq!(normalize_quarter_angle(-90.0), 270.0);
        assert_eq!(normalize_quarter_angle(179.0), 180.0);
        assert_eq!(normalize_quarter_angle(f32::NAN), 0.0);
    }

    /// 原始路径旋转 90° 后，屏幕预览里向右的线段应变成向下（顺时针），且包围盒左上角不动。
    fn screen_preview(raw: Vec<bh_svg::Path>) -> Vec<Vec<[f32; 2]>> {
        let screen_axes = SvgAxes { origin: SvgOrigin::LeftUp, swap_xy: false, x_rev: false, y_rev: true };
        paths_to_polylines(&svg_paths_to_gcode(&to_generator_paths(raw, &screen_axes)))
    }

    #[test]
    fn vector_rotation_is_clockwise_on_screen() {
        // 原始坐标 y 向上：从 (0,0) 向右到 (10,0)，再向上到 (10,4)
        let raw = vec![bh_svg::Path { xy: vec![0.0, 0.0, 10.0, 0.0, 10.0, 4.0], kinds: vec![0, 1, 1] }];
        let before = screen_preview(raw.clone());
        let mut rotated = raw.clone();
        rotate_raw_svg_paths_cw(&mut rotated, 90.0);
        let after = screen_preview(rotated);
        let seg = |pl: &Vec<Vec<[f32; 2]>>| {
            let p = &pl[0];
            (p[1][0] - p[0][0], p[1][1] - p[0][1])
        };
        let (bx, by) = seg(&before);
        assert!(bx > 9.0 && by.abs() < 1e-3, "旋转前第一段在屏幕上向右：{before:?}");
        let (ax, ay) = seg(&after);
        assert!(ax.abs() < 1e-3 && ay > 9.0, "顺时针 90° 后第一段应向下：{after:?}");
        let mut r4 = raw.clone();
        for _ in 0..4 {
            rotate_raw_svg_paths_cw(&mut r4, 90.0);
        }
        for (a, b) in r4[0].xy.iter().zip(&raw[0].xy) {
            assert!((a - b).abs() < 1e-4);
        }
    }

    /// 2 列 × 2 行的表格元素：整表 `base`，`infos` 里格子 (列 1, 行 0) 单独设了字号与对齐，
    /// 其余格子是整表格式（只是 `pageWidth/pageHeight` 按格子尺寸不同，模拟 `normalize_element` 的结果）。
    fn sheet_with_custom_cell(d: &DefaultConfig) -> (Element, PageInfo) {
        let mut base = PageInfo::defaults(d);
        base.name = Some("表格".into());
        base.line_gap = 5.5;
        let mut sized = base.clone();
        sized.page_width = 25.0;
        sized.page_height = 10.0;
        let mut custom = sized.clone();
        custom.line_gap = 9.0;
        custom.content_align = serde_json::from_value(json!("Right")).ok();
        let infos = json!([[sized, sized], [custom, sized]]);
        let mut extra = Map::new();
        extra.insert("infos".into(), infos);
        let el = Element {
            kind_name: Some("sheet".into()),
            name: Some("表格".into()),
            x: 0.0,
            y: 0.0,
            rotation: Some(0.0),
            page_info: serde_json::to_value(&base).ok(),
            extra,
        };
        (el, base)
    }

    #[test]
    fn update_sheet_keeps_individually_formatted_cells() {
        let d = DefaultConfig::default();
        let (el, base) = sheet_with_custom_cell(&d);
        // 整表字号改成 7，表格扩成 3 列 × 3 行
        let mut new_base = base.clone();
        new_base.line_gap = 7.0;
        let merged = merged_cell_infos(&el, &new_base, &d, 3, 3).expect("有单独设置的格子");
        let grid: Vec<Vec<PageInfo>> = serde_json::from_value(merged).unwrap();
        assert_eq!(grid.len(), 3);
        assert!(grid.iter().all(|col| col.len() == 3));
        // 单独设置过的格子原样保留
        assert_eq!(grid[1][0].line_gap, 9.0);
        assert_eq!(grid[1][0].content_align, serde_json::from_value(json!("Right")).ok());
        // 其余格子（含新增的行列）跟着新的整表格式
        for (c, r) in [(0, 0), (0, 1), (1, 1), (2, 0), (2, 2), (0, 2)] {
            assert_eq!(grid[c][r].line_gap, 7.0, "格子 ({c},{r})");
        }
    }

    #[test]
    fn merged_cell_infos_survive_normalize_element() {
        let d = DefaultConfig::default();
        let (old, base) = sheet_with_custom_cell(&d);
        let mut new_base = base.clone();
        new_base.line_gap = 7.0;
        let infos = merged_cell_infos(&old, &new_base, &d, 3, 3).unwrap();
        let mut extra = Map::new();
        extra.insert("col".into(), json!(3));
        extra.insert("row".into(), json!(3));
        extra.insert("cellWidth".into(), json!([95.0, 95.0, 95.0]));
        extra.insert("cellHeight".into(), json!([38.0, 38.0, 38.0]));
        extra.insert("data".into(), json!([["a", "b", null], [null, "c", null], [null, null, "d"]]));
        extra.insert("infos".into(), infos);
        let el = Element {
            kind_name: Some("sheet".into()),
            name: Some("表格".into()),
            x: 0.0,
            y: 0.0,
            rotation: Some(0.0),
            page_info: serde_json::to_value(&new_base).ok(),
            extra,
        };
        let mut doc = bh_api::Doc::default();
        let norm = doc.normalize_element(el).expect("normalize");
        let grid: Vec<Vec<PageInfo>> = serde_json::from_value(norm.extra["infos"].clone()).unwrap();
        assert_eq!(grid[1][0].line_gap, 9.0, "单独设置的格子经过 normalize 仍保留");
        assert_eq!(grid[1][0].content_align, serde_json::from_value(json!("Right")).ok());
        assert_eq!(grid[0][0].line_gap, 7.0);
        assert_eq!(grid[2][2].line_gap, 7.0);
    }

    #[test]
    fn update_sheet_without_custom_cells_uses_uniform_format() {
        let d = DefaultConfig::default();
        let (mut el, base) = sheet_with_custom_cell(&d);
        // 没有单独设置的格子：交给 normalize_element 统一补齐
        let uniform = json!([[base, base], [base, base]]);
        el.extra.insert("infos".into(), uniform);
        assert!(merged_cell_infos(&el, &base, &d, 2, 2).is_none());
        // 没有 infos（新建或旧版元素）
        el.extra.remove("infos");
        assert!(merged_cell_infos(&el, &base, &d, 2, 2).is_none());
    }

    #[test]
    fn paginated_sheet_infos_roundtrip_across_page_switches() {
        let d = DefaultConfig::default();
        let mut base = PageInfo::defaults(&d);
        base.line_gap = 5.0;
        let mut custom_p0 = base.clone();
        custom_p0.line_gap = 9.5;
        custom_p0.content_align = serde_json::from_value(json!("Right")).ok();

        // 2 列 × 4 行，每页 2 行（第 0 页含定制格 (col=1, row=0)）
        let all_infos_init = json!([
            [base, base, base, base],
            [custom_p0, base, base, base]
        ]);
        let page0_infos = json!([[base, base], [custom_p0, base]]);
        let mut extra = Map::new();
        extra.insert("pageLineNum".into(), json!(2));
        extra.insert("pageIndex".into(), json!(0));
        extra.insert("allInfos".into(), all_infos_init);
        extra.insert("infos".into(), page0_infos);
        let el_p0 = Element {
            kind_name: Some("sheet".into()),
            name: Some("分页表".into()),
            x: 0.0,
            y: 0.0,
            rotation: Some(0.0),
            page_info: serde_json::to_value(&base).ok(),
            extra,
        };

        // 切到第 1 页（row_offset = 2, page_rows = 2），并将整表默认字号改为 6.5
        let mut next_base = base.clone();
        next_base.line_gap = 6.5;
        let (all_p1, page_p1) = merged_sheet_infos_for_page(&el_p0, &next_base, &d, 2, 4, 2, 2)
            .expect("第 0 页存在定制格，切到第 1 页时仍应保留 allInfos");
        let p1_grid: Vec<Vec<PageInfo>> = serde_json::from_value(page_p1.clone()).unwrap();
        assert_eq!(p1_grid[1][0].line_gap, 6.5, "第 1 页未定制格跟新字号");

        // 再从第 1 页切回第 0 页（row_offset = 0, page_rows = 2），验证第 0 页定制格完好无损
        let mut extra_p1 = Map::new();
        extra_p1.insert("pageLineNum".into(), json!(2));
        extra_p1.insert("pageIndex".into(), json!(1));
        extra_p1.insert("allInfos".into(), all_p1);
        extra_p1.insert("infos".into(), page_p1);
        let el_p1 = Element {
            kind_name: Some("sheet".into()),
            name: Some("分页表".into()),
            x: 0.0,
            y: 0.0,
            rotation: Some(0.0),
            page_info: serde_json::to_value(&next_base).ok(),
            extra: extra_p1,
        };
        let (_, page_back_0) = merged_sheet_infos_for_page(&el_p1, &next_base, &d, 2, 4, 0, 2)
            .expect("切回第 0 页应恢复定制格");
        let p0_grid: Vec<Vec<PageInfo>> = serde_json::from_value(page_back_0).unwrap();
        assert_eq!(p0_grid[1][0].line_gap, 9.5);
        assert_eq!(p0_grid[0][0].line_gap, 6.5);
    }

    #[test]
    fn parse_external_gcode_and_compute_stats_work() {
        let gcode = "\
; header comment
M3S0
G0 X10 Y20
M3 S1000
G1 X40 Y20 F1500
G1 X40 Y60 F1500
M5
G0 X0 Y0
";
        let paths = parse_external_gcode_str(gcode);
        assert_eq!(paths.len(), 1);
        let polys = paths_to_polylines(&paths);
        assert_eq!(polys.len(), 1);
        assert_eq!(polys[0], vec![[10.0, 20.0], [40.0, 20.0], [40.0, 60.0]]);

        let st = compute_stats(&paths, 1500, 3000);
        assert_eq!(st.path_count, 1);
        assert_eq!(st.point_count, 3);
        assert!((st.draw_length_mm - 70.0).abs() < 0.05);
        assert_eq!(st.bbox_mm, [10.0, 20.0, 40.0, 60.0]);
        assert!(st.est_seconds >= 2);
    }

    #[test]
    fn parse_compact_bh_gcode_modal_coords_arcs_and_ebb() {
        // 1) bh-gcode 自身生成的无空格紧凑格式 `G0 X12.345Y67.89F3000` / `G1G90 Z2F2000` / 模态单轴省写
        let compact = "\
M3S0
G0 X12.5Y20.0F3000
G1G90 Z2.0F2000
G1 X32.5Y20.0F1500
Y45.0
G2 X42.5Y35.0I0.0J-10.0
G0G90 Z0.0F2000
";
        let paths = parse_external_gcode_str(compact);
        let polys = paths_to_polylines(&paths);
        assert_eq!(polys.len(), 1);
        assert_eq!(polys[0][0], [12.5, 20.0]);
        assert_eq!(polys[0][1], [32.5, 20.0]);
        assert_eq!(polys[0][2], [32.5, 45.0]);
        assert!(polys[0].len() > 6, "G2 arc should interpolate into curve points");
        assert_eq!(*polys[0].last().unwrap(), [42.5, 35.0]);

        // 2) EBB 步进文件 `SP,0` + `XM`
        let ebb = "SP,1,100\nXM,50,800,400\nSP,0,100\nXM,50,1600,0\nSP,1,100\n";
        let ebb_polys = paths_to_polylines(&parse_external_gcode_str(ebb));
        assert_eq!(ebb_polys, vec![vec![[10.0, 5.0], [30.0, 5.0]]]);
    }

    #[test]
    fn build_gcode_params_supports_all_four_dialects() {
        let d = DefaultConfig::default();
        for kind in [MachineType::Grbl, MachineType::Marlin, MachineType::KAt, MachineType::Ebb] {
            let m = MachineData {
                name: Some(format!("M_{kind:?}")),
                kind: Some(kind),
                is_default: true,
                extra: Map::new(),
            };
            let mut prof = MachineProfileConfig::defaults(&d, m);
            prof.settings.tool_on_delay = 0.1;
            prof.settings.tool_off_delay = 0.2;
            let (gs, dialect) = build_gcode_params(&prof);
            let mut p = GcodePath::new();
            p.move_to(5.0, 5.0);
            p.line_to(15.0, 10.0);
            let out = generate(&[p], GcodeOpts { near_dst: 0.3, sort: false }, &gs, &dialect);
            assert!(!out.trim().is_empty(), "{kind:?} generated empty gcode");
            if kind == MachineType::KAt {
                // 构造时把延时清零：K_AT 不应出现 G4
                assert_eq!((gs.tool_on_delay, gs.tool_off_delay), (0.0, 0.0));
                assert!(!out.contains("G4"), "K_AT 不应有 G4：{out}");
            }
        }
    }

    #[test]
    fn gbk_svg_fallback_decodes_chinese_bytes() {
        let (gbk_bytes, _, _) = encoding_rs::GBK.encode("<svg><text>笔绘工坊</text></svg>");
        let utf8_bytes = encoding_rs_gbk_fallback(&gbk_bytes);
        let s = std::str::from_utf8(&utf8_bytes).expect("valid utf8");
        assert!(s.contains("笔绘工坊"));
    }

    #[test]
    fn font_header_preview_fast_path_reads_gfonts() {
        use bh_gfont::{write_v4, FontKind, Glyph, Header, DEFAULT_MAKER};

        let tmp = std::env::temp_dir().join(format!("bh_app_preview_fast_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let glyphs = vec![Glyph {
            ch: '笔' as u16,
            coords: vec![-25.0, -30.0, 25.0, -30.0, 0.0, -50.0, 0.0, 20.0],
            types: vec![0, 1, 0, 1],
        }];
        let hdr = Header {
            version: 4,
            e: DEFAULT_MAKER.into(),
            kind: FontKind::Chinese2500,
            name: "预览测试体".into(),
            author: "test".into(),
            c: String::new(),
            size: 100,
            glyph_count: 1,
            n: String::new(),
            o: String::new(),
        };
        std::fs::write(tmp.join("preview.gfont"), write_v4(&hdr, &glyphs).unwrap()).unwrap();

        let fl = FontLib::open(&tmp).expect("open gfont dir");
        assert_eq!(fl.file_paths().len(), 1);
        let (got_hdr, previews) =
            bh_gfont::GFont::read_header_and_previews(&fl.file_paths()[0], 6).expect("read header & previews");
        assert!(got_hdr.size > 0);
        assert_eq!(got_hdr.name, "预览测试体");
        assert!(!previews.is_empty());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn box_transform_op_deserializes_camel_case_fields() {
        let mv: BoxTransformOp = serde_json::from_str(r#"{"op":"move","xMm":12.5,"yMm":34.0}"#).expect("move camelCase");
        assert!(matches!(mv, BoxTransformOp::Move { x_mm, y_mm } if (x_mm - 12.5).abs() < 1e-4 && (y_mm - 34.0).abs() < 1e-4));

        let rs: BoxTransformOp = serde_json::from_str(r#"{"op":"resize","newWMm":80.0,"newHMm":40.0}"#).expect("resize camelCase");
        assert!(matches!(rs, BoxTransformOp::Resize { new_w_mm, new_h_mm, auto_height: false } if (new_w_mm - 80.0).abs() < 1e-4 && (new_h_mm - 40.0).abs() < 1e-4));

        let rs_auto: BoxTransformOp = serde_json::from_str(r#"{"op":"resize","newWMm":80.0,"newHMm":40.0,"autoHeight":true}"#).expect("resize autoHeight");
        assert!(matches!(rs_auto, BoxTransformOp::Resize { auto_height: true, .. }));

        let rt: BoxTransformOp = serde_json::from_str(r#"{"op":"rotate","rotationDeg":45.0,"xMm":10.0,"yMm":20.0}"#).expect("rotate camelCase");
        assert!(matches!(rt, BoxTransformOp::Rotate { rotation_deg, x_mm: Some(x), y_mm: Some(y) } if (rotation_deg - 45.0).abs() < 1e-4 && (x - 10.0).abs() < 1e-4 && (y - 20.0).abs() < 1e-4));

        let btf: BoxTransformOp = serde_json::from_str(r#"{"op":"bringToFront"}"#).expect("bringToFront");
        assert!(matches!(btf, BoxTransformOp::BringToFront));

        let ssp: BoxTransformOp = serde_json::from_str(r#"{"op":"setSheetPage","pageIndex":2}"#).expect("setSheetPage");
        assert!(matches!(ssp, BoxTransformOp::SetSheetPage { page_index: 2 }));
    }

    #[test]
    fn switch_sheet_element_page_preserves_custom_infos_merges_and_lock() {
        let d = DefaultConfig::default();
        let mut base = PageInfo::defaults(&d);
        base.line_gap = 6.0;
        let mut custom_r0c1 = base.clone();
        custom_r0c1.line_gap = 10.5;
        let mut custom_r3c0 = base.clone();
        custom_r3c0.line_gap = 8.5;

        let all_infos = json!([
            [base, base, base, custom_r3c0],
            [custom_r0c1, base, base, base]
        ]);
        let page0_infos = json!([
            [base, base],
            [custom_r0c1, base]
        ]);
        let mut extra = Map::new();
        extra.insert("col".into(), json!(2));
        extra.insert("row".into(), json!(2));
        extra.insert("cellWidth".into(), json!([80.0, 100.0]));
        extra.insert("cellHeight".into(), json!([32.0, 34.0]));
        extra.insert("allRowHeights".into(), json!([32.0, 34.0, 40.0, 44.0]));
        extra.insert("data".into(), json!([["A1", "B1"], ["A2", "B2"]]));
        extra.insert(
            "allData".into(),
            json!([["A1", "B1"], ["A2", "B2"], ["A3", "B3"], ["A4", "B4"]]),
        );
        extra.insert(
            "allCellRange".into(),
            json!([{"firstRow": 2, "lastRow": 3, "firstCol": 0, "lastCol": 1}]),
        );
        extra.insert("cellRange".into(), json!([]));
        extra.insert("pageLineNum".into(), json!(2));
        extra.insert("pageIndex".into(), json!(0));
        extra.insert("allInfos".into(), all_infos);
        extra.insert("infos".into(), page0_infos);
        extra.insert("locked".into(), json!(true));

        let el_p0 = Element {
            kind_name: Some("sheet".into()),
            name: Some("多页成绩单".into()),
            x: 10.0,
            y: 12.0,
            rotation: Some(0.0),
            page_info: serde_json::to_value(&base).ok(),
            extra,
        };

        let mut doc = bh_api::Doc::default();
        let el_p1 = doc
            .normalize_element(switch_sheet_element_page(&el_p0, 1, &d).expect("切到第 2 页"))
            .expect("normalize p1");
        assert_eq!(el_p1.extra["pageIndex"], json!(1));
        assert_eq!(el_p1.extra["data"], json!([["A3", "B3"], ["A4", "B4"]]));
        assert_eq!(el_p1.extra["cellHeight"], json!([40.0, 44.0]));
        assert_eq!(
            el_p1.extra["cellRange"],
            json!([{"firstRow": 0, "lastRow": 1, "firstCol": 0, "lastCol": 1}])
        );
        assert_eq!(el_p1.extra["locked"], json!(true));
        let p1_infos: Vec<Vec<PageInfo>> = serde_json::from_value(el_p1.extra["infos"].clone()).unwrap();
        assert_eq!(p1_infos[0][1].line_gap, 8.5, "第 2 页第 2 行（总第 4 行）定制字号保留");

        // 切回第 1 页（pageIndex=0），第 1 页定制格与全表属性完好恢复
        let el_back = doc
            .normalize_element(switch_sheet_element_page(&el_p1, 0, &d).expect("切回第 1 页"))
            .expect("normalize p0");
        assert_eq!(el_back.extra["pageIndex"], json!(0));
        let p0_infos: Vec<Vec<PageInfo>> = serde_json::from_value(el_back.extra["infos"].clone()).unwrap();
        assert_eq!(p0_infos[1][0].line_gap, 10.5, "第 1 页定制字号完好无损");
    }

    #[test]
    fn word_doc_rebind_fonts_survives_deleted_gfont_without_panic() {
        use bh_gfont::{write_v4, FontKind, Glyph, Header, DEFAULT_MAKER};

        let tmp = std::env::temp_dir().join(format!("bh_app_rebind_fonts_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let gl = vec![Glyph {
            ch: '甲' as u16,
            coords: vec![-20.0, -20.0, 20.0, 20.0],
            types: vec![0, 1],
        }];
        for (fname, disp) in [("a_keep.gfont", "保留体"), ("z_del.gfont", "待删体")] {
            let hdr = Header {
                version: 4,
                e: DEFAULT_MAKER.into(),
                kind: FontKind::Chinese2500,
                name: disp.into(),
                author: "test".into(),
                c: String::new(),
                size: 100,
                glyph_count: 1,
                n: String::new(),
                o: String::new(),
            };
            std::fs::write(tmp.join(fname), write_v4(&hdr, &gl).unwrap()).unwrap();
        }

        let d = DefaultConfig::default();
        let fs = bh_config::model::FontsSetData::defaults(&d);
        let mut rng = Rngs::with_seed(77);
        let mut fonts = FontLib::open(&tmp).unwrap();
        assert_eq!(fonts.file_paths().len(), 2);

        let mut pi = PageInfo::default_word_papers(&d).into_iter().next().unwrap();
        pi.font_path = Some(vec!["z_del.gfont".into()]);
        pi.font_chance = Some(vec![20]);

        let mut wdoc = {
            let mut ctx = Ctx { fonts: &mut fonts, rng: &mut rng, fs: &fs, dpi: 96 };
            let mut doc = bh_layout::word::WordDoc::new(&mut ctx, pi);
            doc.insert_text(&mut ctx, 0, "甲甲", 1.0, 1.0, None);
            doc.set_range_font(&mut ctx, 0, 1, "z_del.gfont");
            doc
        };
        assert_eq!(wdoc.chars[0].font_name, "z_del.gfont");

        // 删除第二款字体并重载 FontLib（此时 FontLib 长度缩为 1，旧 font_id=1 若不重绑将越界 panic）
        std::fs::remove_file(tmp.join("z_del.gfont")).unwrap();
        let mut reloaded = FontLib::open(&tmp).unwrap();
        assert_eq!(reloaded.file_paths().len(), 1);
        {
            let mut ctx = Ctx { fonts: &mut reloaded, rng: &mut rng, fs: &fs, dpi: 96 };
            wdoc.rebind_fonts(&mut ctx);
            wdoc.insert_text(&mut ctx, 2, "甲", 1.0, 1.0, None);
            wdoc.process(&mut ctx);
        }
        assert_eq!(wdoc.plain_text(), "甲甲甲");
        assert!(wdoc.chars.iter().all(|c| c.font_name == "a_keep.gfont" && c.font_id == 0));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parse_external_gcode_handles_laser_dots_bachin_g92_estepper_and_ebb_steps() {
        // 1) 激光原地驻留打点（G0 -> S1000 -> G4 P0.2 -> S0）
        let dot_gc = "M3 S0\nG0 X10 Y15\nS1000\nG4 P0.2\nS0\nG0 X20 Y25\nS1000\nG4 P0.2\nS0\nM5\n";
        let dot_polys = paths_to_polylines(&parse_external_gcode_str(dot_gc));
        assert_eq!(dot_polys.len(), 2);
        assert_eq!(dot_polys[0][0], [10.0, 15.0]);
        assert_eq!(dot_polys[1][0], [20.0, 25.0]);

        // 2) Bachin 反相舵机（M3S50 抬笔空移 -> M3S0 落笔书写）
        let bachin_gc = "M3S50\nG0 X5 Y8\nM3S0\nG1 X25 Y8 F1500\nM3S50\nG0 X0 Y0\n";
        let bachin_polys = paths_to_polylines(&parse_external_gcode_str(bachin_gc));
        assert_eq!(bachin_polys, vec![vec![[5.0, 8.0], [25.0, 8.0]]]);

        // 3) G92 设零 + zOff > zOn（抬笔 Z4、落笔 Z0）+ 紧凑 E 轴不被误解析为科学计数法
        let z0_gc = "G92X0.0Y0.0Z0\nG1G90 Z4F3000\nG0 X10Y20F3000\nG1G90 Z0F3000\nG1 X30Y20E5F1500\nG1G90 Z4F3000\n";
        let z0_polys = paths_to_polylines(&parse_external_gcode_str(z0_gc));
        assert_eq!(z0_polys, vec![vec![[10.0, 20.0], [30.0, 20.0]]]);

        // 4) EBB 自定义 mm_to_steps = 100
        let d = DefaultConfig::default();
        let mut prof = MachineProfileConfig::defaults(
            &d,
            MachineData { name: Some("EBB".into()), kind: Some(MachineType::Ebb), is_default: true, extra: Map::new() },
        );
        prof.ebb.mm_to_steps = 100;
        let ebb_gc = "SP,1,100\nXM,50,1000,500\nSP,0,100\nXM,50,2000,0\nSP,1,100\n";
        let ebb_polys = paths_to_polylines(&parse_external_gcode_with_profile(ebb_gc, Some(&prof)));
        assert_eq!(ebb_polys, vec![vec![[10.0, 5.0], [30.0, 5.0]]]);

        // 5) 标准 LaserGRBL / LightBurn 动态激光（M3 无 S 或 M4 S1000 + G0 空移 + M5 关光）绝不误触发 Bachin 反相抬笔锁死
        let bare_m3 = "M3\nG0 X10 Y10\nG1 X50 Y50 F1200\nM5\n";
        assert_eq!(
            paths_to_polylines(&parse_external_gcode_str(bare_m3)),
            vec![vec![[10.0, 10.0], [50.0, 50.0]]]
        );
        let dyn_m4 = "M4 S1000\nG0 X10 Y10\nG1 X50 Y50 S1000 F1200\nG1 X60 Y50 S0\nG1 X70 Y50 S800\nM5\n";
        assert_eq!(
            paths_to_polylines(&parse_external_gcode_str(dyn_m4)),
            vec![vec![[10.0, 10.0], [50.0, 50.0]], vec![[60.0, 50.0], [70.0, 50.0]]]
        );

        // 6) G91 相对 Z 抬落笔 + 跨越 -X 轴的整圆 G2 插补不因 ±0.0 符号翻转退化
        let rel_z_circle = "G91\nG0 Z5\nG0 X10 Y0\nG1 Z-5 F500\nG90\nG2 X-10.0 Y-0.0 I10.0 J0.0\n";
        let _ = parse_external_gcode_str(rel_z_circle);
        let full_circle = "G0 X-10.0 Y0.0\nM3 S1000\nG2 X-10.0 Y-0.0 I10.0 J0.0\nM5\n";
        let circle_polys = paths_to_polylines(&parse_external_gcode_str(full_circle));
        assert_eq!(circle_polys.len(), 1);
        assert!(circle_polys[0].len() >= 10, "full circle across -X should interpolate full 2π arc");
    }

    #[test]
    fn round5_merged_word_papers_dedup_and_merge_template_preserves_bg_origin() {
        let d = DefaultConfig::default();
        let mut prof = MachineProfileConfig::defaults(
            &d,
            MachineData { name: Some("M".into()), kind: Some(MachineType::Grbl), is_default: true, extra: Map::new() },
        );
        let builtin = PageInfo::default_word_papers(&d);
        let builtin_name = builtin[0].name.clone().unwrap();
        let mut override_paper = builtin[0].clone();
        override_paper.line_num = 42;
        override_paper.is_default = false;
        prof.word_data.page_infos = Some(vec![serde_json::to_value(&override_paper).unwrap()]);
        let merged = merged_word_papers(&prof, &d);
        let same_name: Vec<_> = merged.iter().filter(|p| p.name.as_deref() == Some(builtin_name.as_str())).collect();
        assert_eq!(same_name.len(), 1, "同名自定义纸张应覆盖内置纸张而非出现重复项");
        assert_eq!(same_name[0].line_num, 42);

        // 合并模板时若新模板未含底图与原点偏移，应保留画布原有 bg_image/bg_alpha/axes_pos_x/y 及已有元素
        let mut doc = bh_api::Doc::default();
        doc.handle("POST", "/elements", r#"[{"type":"vector","name":"旧线","x":5,"y":5,"shape":"line","pts":[[0,0],[10,0]]}]"#);
        doc.template.bg_image = Some("BASE64_BG".into());
        doc.template.bg_alpha = Some(0.35);
        doc.template.axes_pos_x = Some(12.0);
        doc.template.axes_pos_y = Some(18.0);
        let shared = SharedState {
            doc: Arc::new(Mutex::new(doc)),
            inner: Arc::new(Mutex::new(AppInner {
                app_dir: None,
                default_cfg: d.clone(),
                config_dir: None,
                autosave: None,
                machines: Vec::new(),
                profile: prof.clone(),
                gfont_list: Vec::new(),
                ttf_fonts: FontLibrary::new(&[]),
                api_bound: false,
                media: None,
                last_pages_machine: vec![Vec::new()],
                last_pages_preview_mm: vec![Vec::new()],
                last_guide_polylines_mm: Vec::new(),
                last_page_size_mm: (210.0, 297.0),
                last_transform_size_mm: (210.0, 297.0),
                last_canvas_landscape: false,
                last_canvas_angle_deg: 0.0,
                last_origin_offset_mm: (0.0, 0.0),
                last_ext_shift: (0.0, 0.0),
                last_active_frontend_mode: 2,
                last_excel_revision: 0,
                last_sort_paths: false,
                last_dot_points: None,
                external_gcode: None,
                font_catalog_cache: None,
                word_doc: None,
                last_note_req: None,
                last_grid_req: None,
                startup_tool: None,
                startup_machine_pick: false,
                pending_api_open: None,
                output_angles: HashMap::new(),
            })),
            serial: Arc::new(Mutex::new(SerialManager::new(&prof))),
            export_cancel: Arc::new(AtomicBool::new(false)),
            export_progress: Arc::new(Mutex::new(ExportProgressSnapshot::default())),
        };
        let incoming = r#"{"items":[{"type":"vector","name":"新线","x":10,"y":10,"shape":"line","pts":[[0,0],[20,0]]}]}"#;
        load_template_from_str_with(&shared, incoming, true).unwrap();
        let doc_guard = shared.doc.lock().unwrap();
        assert_eq!(doc_guard.template.bg_image.as_deref(), Some("BASE64_BG"));
        assert_eq!(doc_guard.template.bg_alpha, Some(0.35));
        assert_eq!(doc_guard.template.axes_pos_x, Some(12.0));
        assert_eq!(doc_guard.template.axes_pos_y, Some(18.0));
        assert_eq!(doc_guard.template.items.len(), 2, "合并模板应保留原有元素并追加新元素");
    }

    mod gcode_proptest {
        use super::*;
        use proptest::prelude::*;

        fn fuzz_config() -> ProptestConfig {
            let cases = std::env::var("PROPTEST_CASES")
                .ok()
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(256);
            ProptestConfig {
                cases,
                failure_persistence: None,
                ..ProptestConfig::default()
            }
        }

        proptest! {
            #![proptest_config(fuzz_config())]

            #[test]
            fn fuzz_external_gcode_parser_and_stats_never_panic_or_emit_nan(
                lines in prop::collection::vec(
                    prop_oneof![
                        "[G012349012M34510678XYZESIJFP.,;()\\-+0-9a-zA-Z ]{0,48}",
                        "SP,[01],[0-9]{0,5}",
                        "XM,[0-9]{1,4},[-0-9]{1,6},[-0-9]{1,6}",
                        "SM,[0-9]{1,4},[-0-9]{1,6},[-0-9]{1,6}",
                    ],
                    0..32
                ),
            ) {
                let raw = lines.join("\n");
                let paths = parse_external_gcode_str(&raw);
                for p in &paths {
                    for &c in &p.coords {
                        prop_assert!(c.is_finite(), "non-finite G-code coord: {c}");
                    }
                }
                let stats = compute_stats(&paths, 1500, 3000);
                prop_assert!(stats.draw_length_mm.is_finite() && stats.travel_length_mm.is_finite() && stats.est_seconds >= 0);
                for poly in paths_to_polylines(&paths) {
                    for [x, y] in poly {
                        prop_assert!(x.is_finite() && y.is_finite());
                    }
                }
            }
        }
    }
}
