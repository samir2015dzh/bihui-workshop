//! 桌面端移植补齐的独立纯算法与 CLI 批处理模块：
//! - 1-based 页码范围解析（`1~5、8、11-13`）；
//! - 实时书写进度上色轨迹提取与机器坐标 → 正向纸面毫米坐标逆映射；
//! - 递归扫描文件夹 `.gcode` 队列文件；
//! - 命令行隐藏工具分发（`shptool` / `gfonttool` / `oldtool` 无头批处理与 GUI 启动参数探测）。

use std::path::{Path, PathBuf};

use bh_config::model::{GrblType, MachineType, MarlinType, Position};
use bh_config::MachineProfileConfig;
use bh_gfont::shp::{gfont_to_shp, shp_to_gfont, ShpExportOptions, ShpImportOptions};
use serde::{Deserialize, Serialize};

use crate::lex_gcode_words;

/// 解析形如 `"1~5、8、11-13, 15"` 的 1-based 页码表达式，返回去重保序（或按段展开）的 0-based 页索引列表。
pub fn parse_page_ranges(spec: &str, page_count: usize) -> Result<Vec<usize>, String> {
    if page_count == 0 {
        return Err("当前文档总页数为 0".into());
    }
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err("请输入页码范围（例如：1~5、8）".into());
    }

    // 「1 - 5」「1 ~ 5」这种两边带空格的写法：先把连接符两边的空白去掉，免得被当成分隔符拆开
    let mut squeezed = String::with_capacity(trimmed.len());
    for c in trimmed.chars() {
        if matches!(c, '-' | '~' | '～' | '—' | '－') {
            while squeezed.ends_with(char::is_whitespace) {
                squeezed.pop();
            }
        } else if c.is_whitespace() && squeezed.ends_with(['-', '~', '～', '—', '－']) {
            continue;
        }
        squeezed.push(c);
    }
    let trimmed = squeezed.as_str();
    let mut out = Vec::new();
    for seg in trimmed
        .split(|c: char| matches!(c, ',' | '，' | '、' | ';' | '；') || c.is_whitespace())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        // 中文输入法打出来的横线也认
        let range_pair = ['~', '～', '-', '－', '—'].into_iter().find_map(|c| seg.split_once(c));
        // 中文输入法的破折号是连着两个「—」
        let range_pair = range_pair.map(|(a, b)| (a, b.trim_start_matches('—')));
        if let Some((a_str, b_str)) = range_pair {
            let a = a_str
                .trim()
                .parse::<usize>()
                .map_err(|_| format!("无效的起始页码：{a_str}"))?;
            let b = b_str
                .trim()
                .parse::<usize>()
                .map_err(|_| format!("无效的结束页码：{b_str}"))?;
            if a == 0 || b == 0 || a > b || b > page_count {
                return Err(format!("页码范围 {seg} 超出有效范围 (1..={page_count})"));
            }
            for p in a..=b {
                out.push(p - 1);
            }
        } else {
            let p = seg
                .parse::<usize>()
                .map_err(|_| format!("无效的页码：{seg}"))?;
            if p == 0 || p > page_count {
                return Err(format!("页码 {p} 超出有效范围 (1..={page_count})"));
            }
            out.push(p - 1);
        }
    }
    if out.is_empty() {
        return Err("未解析到任何有效页码".into());
    }
    // 去重保序：「1-3,2」以前第 2 页会加两遍，多写一张纸
    let mut seen = std::collections::HashSet::new();
    out.retain(|p| seen.insert(*p));
    Ok(out)
}

/// 递归收集指定目录及其子目录下的全部 `.gcode` 文件，按不区分大小写的路径自然序排列（）。
pub fn collect_gcode_files_recursive(root: &Path) -> Result<Vec<PathBuf>, String> {
    if !root.is_dir() {
        return Err(format!("目录不存在：{}", root.display()));
    }
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                if depth < 16 {
                    stack.push((p, depth + 1));
                }
            } else if p
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("gcode"))
            {
                out.push(p);
            }
        }
    }
    // 逐级按数字大小排：「导出全部页」的文件名不补零，按字母排会变成 1、10、11、2
    out.sort_by(|a, b| {
        let (mut x, mut y) = (a.components(), b.components());
        loop {
            let ord = match (x.next(), y.next()) {
                (Some(p), Some(q)) => bh_serial::transport::natural_cmp(&p.as_os_str().to_string_lossy(), &q.as_os_str().to_string_lossy()),
                (p, q) => return p.is_some().cmp(&q.is_some()),
            };
            if ord.is_ne() {
                return ord;
            }
        }
    });
    Ok(out)
}

/// 单条带 1-based 发送行号的纸面轨迹线段（供书写时画布实时跟随上色与「路径查看器」使用）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamTraceSeg {
    pub line_no: u32,
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub is_travel: bool,
    pub is_arc: bool,
}

/// 单次流式书写轨迹的纸面几何上下文（绑定在任务/队列项上，避免切换页签后轨迹逆映射错位）。
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamTraceContext {
    pub page_w_mm: f32,
    pub page_h_mm: f32,
    pub transform_w_mm: f32,
    pub transform_h_mm: f32,
    pub is_external: bool,
    pub ext_shift: (f32, f32),
    pub is_image_or_svg: bool,
    pub landscape: bool,
    pub canvas_angle_deg: f32,
    /// 表格页拖动的坐标原点偏移，逆映射时加回去。
    #[serde(default)]
    pub origin_offset_mm: (f32, f32),
}

impl Default for StreamTraceContext {
    fn default() -> Self {
        Self {
            page_w_mm: 210.0,
            page_h_mm: 297.0,
            transform_w_mm: 210.0,
            transform_h_mm: 297.0,
            is_external: false,
            ext_shift: (0.0, 0.0),
            is_image_or_svg: false,
            landscape: false,
            canvas_angle_deg: 0.0,
            origin_offset_mm: (0.0, 0.0),
        }
    }
}

/// 将机器坐标系下的 `(mx, my)` 逆变换回正向纸面毫米空间 `[0..page_w, 0..page_h]`。
#[cfg(test)]
pub fn machine_pt_to_screen_mm(
    mx: f32,
    my: f32,
    page_w_mm: f32,
    page_h_mm: f32,
    profile: &MachineProfileConfig,
    is_image_or_svg_tab: bool,
) -> (f32, f32) {
    let tc = StreamTraceContext {
        page_w_mm,
        page_h_mm,
        transform_w_mm: page_w_mm,
        transform_h_mm: page_h_mm,
        is_external: false,
        ext_shift: (0.0, 0.0),
        is_image_or_svg: is_image_or_svg_tab,
        landscape: false,
        canvas_angle_deg: 0.0,
        origin_offset_mm: (0.0, 0.0),
    };
    machine_pt_to_screen_mm_with_ctx(mx, my, profile, &tc)
}

/// 按完整 [`StreamTraceContext`] 精确逆变换机器坐标（`bh_gcode::generate` 仅在原点绕 `rotate` 旋转，偏移量由 `G10/G92` 承载，不叠加进变换）。
pub fn machine_pt_to_screen_mm_with_ctx(
    mx: f32,
    my: f32,
    profile: &MachineProfileConfig,
    tc: &StreamTraceContext,
) -> (f32, f32) {
    let mut x = mx;
    let mut y = my;
    if profile.settings.rotate.abs() > 1e-5 {
        let rad = (-profile.settings.rotate).to_radians();
        let (s, c) = rad.sin_cos();
        let rx = x * c - y * s;
        let ry = x * s + y * c;
        x = rx;
        y = ry;
    }

    let pw = tc.transform_w_mm;
    let ph = tc.transform_h_mm;

    if tc.is_image_or_svg {
        if profile.machine.kind == Some(MachineType::Ebb) {
            return (tc.page_w_mm - y, x);
        }
        let ax = &profile.axes;
        let mut ux = if ax.x_axe_rev { -x } else { x };
        let mut uy = if ax.y_axe_rev { -y } else { y };
        if ax.revxy {
            std::mem::swap(&mut ux, &mut uy);
        }
        return match ax.pos {
            Position::LeftUp => (ux, -uy),
            Position::RightUp => (ux + pw, -uy),
            Position::LeftDown => (ux, ph - uy),
            Position::RightDown => (ux + pw, ph - uy),
        };
    }

    let angle = tc.canvas_angle_deg.rem_euclid(360.0);
    let swapped_angle = (angle % 180.0).abs() >= 1e-4 && (180.0 - (angle % 180.0)).abs() >= 1e-4;
    let (qw, qh) = if swapped_angle { (ph, pw) } else { (pw, ph) };

    let (x1, y1) = if profile.machine.kind == Some(MachineType::Ebb) {
        if tc.landscape {
            (x, -y)
        } else {
            (qw - y, -x)
        }
    } else {
        let mut ax = profile.axes.clone();
        if tc.landscape {
            ax.pos = match profile.axes.pos {
                Position::LeftUp => Position::LeftDown,
                Position::RightUp => Position::LeftUp,
                Position::LeftDown => Position::RightDown,
                Position::RightDown => Position::RightUp,
            };
            if profile.axes.revxy {
                ax.revxy = false;
                ax.x_axe_rev = !profile.axes.x_axe_rev;
            } else {
                ax.revxy = true;
                ax.y_axe_rev = !profile.axes.y_axe_rev;
            }
        }
        let (ox, oy) = match ax.pos {
            Position::LeftUp => (0.0, 0.0),
            Position::RightUp => (qw, 0.0),
            Position::LeftDown => (0.0, -qh),
            Position::RightDown => (qw, -qh),
        };
        let mut u = if ax.x_axe_rev { -x } else { x };
        let mut v = if ax.y_axe_rev { -y } else { y };
        if ax.revxy {
            std::mem::swap(&mut u, &mut v);
        }
        (u + ox, v + oy)
    };

    // 正向是「旋转 → 平移 (d - 原点偏移) → 翻 y → 轴变换」，这里先把原点偏移加回去再去掉 d
    let mut rx = x1 + tc.origin_offset_mm.0;
    let mut ry = -y1 + tc.origin_offset_mm.1;
    if swapped_angle {
        let da = (ph - pw) * 0.5;
        rx -= da;
        ry += da;
    }
    if angle.abs() > 1e-4 {
        let rad = (-angle).to_radians();
        let (s, c) = rad.sin_cos();
        let cx = pw * 0.5;
        let cy = ph * 0.5;
        let dx = rx - cx;
        let dy = ry - cy;
        rx = cx + dx * c - dy * s;
        ry = cy + dx * s + dy * c;
    }
    (rx, ry)
}

/// 从即将发往 `Streamer` 的已清洗 G-code 文本中提取与 `Streamer` 行号 `1..=N` 严格一一对应的纸面轨迹线段。
#[cfg(test)]
pub fn build_stream_trace_segs(
    full_gcode: &str,
    profile: &MachineProfileConfig,
    page_w_mm: f32,
    page_h_mm: f32,
    is_external_gcode: bool,
    ext_shift: (f32, f32),
    is_image_or_svg_tab: bool,
) -> Vec<StreamTraceSeg> {
    let tc = StreamTraceContext {
        page_w_mm,
        page_h_mm,
        transform_w_mm: page_w_mm,
        transform_h_mm: page_h_mm,
        is_external: is_external_gcode,
        ext_shift,
        is_image_or_svg: is_image_or_svg_tab,
        landscape: false,
        canvas_angle_deg: 0.0,
        origin_offset_mm: (0.0, 0.0),
    };
    build_stream_trace_segs_with_ctx(full_gcode, profile, &tc)
}

pub fn build_stream_trace_segs_with_ctx(
    full_gcode: &str,
    profile: &MachineProfileConfig,
    tc: &StreamTraceContext,
) -> Vec<StreamTraceSeg> {
    let is_kat = profile.machine.kind == Some(MachineType::KAt);
    let ebb_steps = profile.ebb.mm_to_steps.max(1) as f32;
    let profile_grbl_kind = (profile.machine.kind.unwrap_or(MachineType::Grbl) == MachineType::Grbl)
        .then_some(profile.grbl.kind)
        .flatten();
    let mut z_up_ref: Option<f32> = match profile.machine.kind.unwrap_or(MachineType::Grbl) {
        MachineType::Grbl if profile.grbl.kind == Some(GrblType::Stepper) && (profile.grbl.z_on - profile.grbl.z_off).abs() > 1e-4 => {
            Some(profile.grbl.z_off)
        }
        MachineType::Marlin if profile.marlin.kind == Some(MarlinType::Stepper) && (profile.marlin.pen_down_mm - profile.marlin.pen_up_mm).abs() > 1e-4 => {
            Some(profile.marlin.pen_up_mm)
        }
        MachineType::KAt if profile.kat.kind == Some(MarlinType::Stepper) && (profile.kat.pen_down_mm - profile.kat.pen_up_mm).abs() > 1e-4 => {
            Some(profile.kat.pen_up_mm)
        }
        _ => None,
    };
    let mut s_up_ref: Option<f32> = if profile.machine.kind.unwrap_or(MachineType::Grbl) == MachineType::Grbl
        && profile.grbl.kind == Some(GrblType::ServoBachin)
        && profile.grbl.pen_up_pos != profile.grbl.pen_down_pos
    {
        Some(profile.grbl.pen_up_pos as f32)
    } else {
        None
    };

    let has_m5 = full_gcode.lines().any(|ln| {
        let stripped = bh_serial::gcode_line::strip_comments(ln);
        let clean = stripped.trim();
        !clean.is_empty()
            && lex_gcode_words(&clean.to_ascii_uppercase())
                .into_iter()
                .any(|(ch, v)| ch == 'M' && v.round() as i32 == 5)
    });
    let allow_bachin_infer = !has_m5 && !matches!(profile_grbl_kind, Some(GrblType::Laser | GrblType::Servo));

    let map_pt = |mx: f32, my: f32| -> (f32, f32) {
        if tc.is_external {
            (mx + tc.ext_shift.0, my + tc.ext_shift.1)
        } else {
            machine_pt_to_screen_mm_with_ctx(mx, my, profile, tc)
        }
    };

    let mut cur_x = 0.0f32;
    let mut cur_y = 0.0f32;
    let mut cur_z = 0.0f32;
    let mut cur_e = 0.0f32;
    let mut relative = false;
    let mut motion_mode = 0i32;
    let mut pen_down = false;
    let mut saw_explicit_pen_cmd = false;
    let mut saw_any_xy = false;
    let mut pending_s_val: Option<f32> = None;
    let mut laser_dwell_armed = false;

    // G20 的文件是英寸
    let mut unit = 1.0f32;
    let mut line_no: u32 = 0;
    let mut segs: Vec<StreamTraceSeg> = Vec::new();

    for raw_line in full_gcode.split('\n') {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if is_kat {
            // Streamer::load_numbered 会跳过纯注释行再递增行号
            let gcl = bh_serial::gcode_line::GcodeLine::new(trimmed, 1);
            if gcl.text.trim().is_empty() {
                continue;
            }
        }
        line_no += 1;

        let stripped = bh_serial::gcode_line::strip_comments(trimmed);
        let clean = stripped.trim();
        if clean.is_empty() {
            continue;
        }
        let upper = clean.to_ascii_uppercase();

        if let Some(rest) = upper.strip_prefix("SP,") {
            saw_explicit_pen_cmd = true;
            let state_num = rest.split(',').next().and_then(|s| s.trim().parse::<i32>().ok()).unwrap_or(1);
            pen_down = state_num == 0;
            continue;
        }
        if let Some(rest) = upper.strip_prefix("XM,") {
            let parts: Vec<f32> = rest.split(',').filter_map(|s| s.trim().parse().ok()).collect();
            if parts.len() >= 3 {
                saw_any_xy = true;
                let nx = cur_x + parts[1] / ebb_steps;
                let ny = cur_y + parts[2] / ebb_steps;
                let (sx0, sy0) = map_pt(cur_x, cur_y);
                let (sx1, sy1) = map_pt(nx, ny);
                segs.push(StreamTraceSeg {
                    line_no,
                    x0: sx0,
                    y0: sy0,
                    x1: sx1,
                    y1: sy1,
                    is_travel: !pen_down,
                    is_arc: false,
                });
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
                let (sx0, sy0) = map_pt(cur_x, cur_y);
                let (sx1, sy1) = map_pt(nx, ny);
                segs.push(StreamTraceSeg {
                    line_no,
                    x0: sx0,
                    y0: sy0,
                    x1: sx1,
                    y1: sy1,
                    is_travel: !pen_down,
                    is_arc: false,
                });
                cur_x = nx;
                cur_y = ny;
            }
            continue;
        }

        let words = lex_gcode_words(&upper);
        if words.is_empty() {
            continue;
        }
        let mut x_word = None;
        let mut y_word = None;
        let mut z_word = None;
        let mut e_word = None;
        let mut i_word = 0.0f32;
        let mut j_word = 0.0f32;
        let mut r_word = None;
        let mut s_word = None;
        let mut m_codes = Vec::new();
        let mut has_g4 = false;
        let mut has_g92 = false;
        let mut has_non_motion_g = false;

        for &(letter, val) in &words {
            match letter {
                'G' if val.fract() != 0.0 => {}
                'G' => match val.round() as i32 {
                    g @ 0..=3 => motion_mode = g,
                    4 => has_g4 = true,
                    10 | 28 | 53 => has_non_motion_g = true,
                    20 => unit = 25.4,
                    21 => unit = 1.0,
                    90 => relative = false,
                    91 => relative = true,
                    92 => has_g92 = true,
                    _ => {}
                },
                'M' => m_codes.push(val.round() as i32),
                'X' => x_word = Some(val),
                'Y' => y_word = Some(val),
                'Z' => z_word = Some(val),
                'E' => e_word = Some(val),
                'I' => i_word = val,
                'J' => j_word = val,
                'R' => r_word = Some(val),
                'S' => s_word = Some(val),
                _ => {}
            }
        }

        if unit != 1.0 {
            // G20：文件里的长度是英寸
            for w in [&mut x_word, &mut y_word, &mut z_word, &mut e_word, &mut r_word].into_iter().flatten() {
                *w *= unit;
            }
            i_word *= unit;
            j_word *= unit;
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
            continue;
        }
        if has_non_motion_g {
            continue;
        }
        if has_g4 {
            if laser_dwell_armed {
                let (sx0, sy0) = map_pt(cur_x, cur_y);
                segs.push(StreamTraceSeg {
                    line_no,
                    x0: sx0,
                    y0: sy0,
                    x1: sx0 + 0.15,
                    y1: sy0,
                    is_travel: false,
                    is_arc: false,
                });
                laser_dwell_armed = false;
                pending_s_val = None;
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
                }
                5 | 107 => {
                    saw_explicit_pen_cmd = true;
                    pen_down = false;
                    pending_s_val = None;
                    laser_dwell_armed = false;
                }
                106 => {
                    saw_explicit_pen_cmd = true;
                    pen_down = s_word.unwrap_or(255.0) > 0.0;
                }
                280 => {
                    saw_explicit_pen_cmd = true;
                    if let Some(s) = s_word {
                        let up_pos = match profile.machine.kind.unwrap_or(MachineType::Grbl) {
                            MachineType::Marlin => Some(profile.marlin.pen_up_pos as f32),
                            MachineType::KAt => Some(profile.kat.pen_up_pos as f32),
                            _ => None,
                        };
                        pen_down = match up_pos {
                            Some(up) => (s - up).abs() > 0.5,
                            None => s < 35.0,
                        };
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
        } else if x_word.is_none() && y_word.is_none() {
            if let Some(ev) = e_word {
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
            }
            continue;
        }

        if x_word.is_none() && y_word.is_none() {
            continue;
        }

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
        let is_travel = !drawing;
        if let Some(r) = r_word.filter(|_| motion_mode >= 2 && i_word == 0.0 && j_word == 0.0) {
            (i_word, j_word) = crate::arc_center(nx - cur_x, ny - cur_y, r, motion_mode == 2);
        }
        if (motion_mode == 2 || motion_mode == 3) && (i_word != 0.0 || j_word != 0.0) && drawing {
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
                let steps = ((sweep.abs() * r / 0.8).ceil() as usize).clamp(6, 72);
                let mut px = cur_x;
                let mut py = cur_y;
                for s in 1..=steps {
                    let (qx, qy) = if s == steps {
                        (nx, ny)
                    } else {
                        let ang = a0 + sweep * (s as f32 / steps as f32);
                        (cx + r * ang.cos(), cy + r * ang.sin())
                    };
                    let (sx0, sy0) = map_pt(px, py);
                    let (sx1, sy1) = map_pt(qx, qy);
                    segs.push(StreamTraceSeg {
                        line_no,
                        x0: sx0,
                        y0: sy0,
                        x1: sx1,
                        y1: sy1,
                        is_travel: false,
                        is_arc: true,
                    });
                    px = qx;
                    py = qy;
                }
            } else {
                let (sx0, sy0) = map_pt(cur_x, cur_y);
                let (sx1, sy1) = map_pt(nx, ny);
                segs.push(StreamTraceSeg {
                    line_no,
                    x0: sx0,
                    y0: sy0,
                    x1: sx1,
                    y1: sy1,
                    is_travel,
                    is_arc: true,
                });
            }
        } else {
            let (sx0, sy0) = map_pt(cur_x, cur_y);
            let (sx1, sy1) = map_pt(nx, ny);
            segs.push(StreamTraceSeg {
                line_no,
                x0: sx0,
                y0: sy0,
                x1: sx1,
                y1: sy1,
                is_travel,
                is_arc: false,
            });
        }

        cur_x = nx;
        cur_y = ny;
    }

    segs
}

/// 命令行启动模式：无头批处理直接退出 vs 打开对应 GUI 转换工具窗口 vs 正常启动主界面。
pub enum CliDispatch {
    NormalGui,
    OpenGuiTool(String),
    ExitCode(i32),
}

/// 检查 `std::env::args()` 是否触发 7.9 的 `shptool` / `gfonttool` / `oldtool`。
pub fn dispatch_cli_font_tools(args: &[String]) -> CliDispatch {
    let Some(first) = args.get(1).map(|s| s.trim()) else {
        return CliDispatch::NormalGui;
    };
    let tool = match first.trim_start_matches('-') {
        "shptool" => "shptool",
        "gfonttool" => "gfonttool",
        "oldtool" => "oldtool",
        _ => return CliDispatch::NormalGui,
    };
    if args.len() == 2 {
        return CliDispatch::OpenGuiTool(tool.to_string());
    }
    match run_headless_font_tool(tool, &args[2..]) {
        Ok(msg) => {
            eprintln!("{msg}");
            CliDispatch::ExitCode(0)
        }
        Err(err) => {
            eprintln!("错误：{err}");
            CliDispatch::ExitCode(1)
        }
    }
}

pub fn run_headless_font_tool(tool: &str, rest: &[String]) -> Result<String, String> {
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut name: Option<String> = None;
    let mut author: Option<String> = None;
    let mut desc = String::new();
    let mut baseline: i32 = 30;
    let mut size: i32 = 96;

    let mut i = 0usize;
    while i < rest.len() {
        match rest[i].as_str() {
            "-o" | "--output" if i + 1 < rest.len() => {
                output = Some(PathBuf::from(&rest[i + 1]));
                i += 2;
            }
            "--name" if i + 1 < rest.len() => {
                name = Some(rest[i + 1].clone());
                i += 2;
            }
            "--author" if i + 1 < rest.len() => {
                author = Some(rest[i + 1].clone());
                i += 2;
            }
            "--desc" if i + 1 < rest.len() => {
                desc = rest[i + 1].clone();
                i += 2;
            }
            "--baseline" if i + 1 < rest.len() => {
                baseline = rest[i + 1].parse().map_err(|_| "无效的 --baseline 整数")?;
                i += 2;
            }
            "--size" if i + 1 < rest.len() => {
                size = rest[i + 1].parse().map_err(|_| "无效的 --size 整数")?;
                i += 2;
            }
            arg if !arg.starts_with('-') && input.is_none() => {
                input = Some(PathBuf::from(arg));
                i += 1;
            }
            other => return Err(format!("未知参数：{other}")),
        }
    }

    let in_path = input.ok_or("缺少输入文件路径")?;
    let bytes = std::fs::read(&in_path).map_err(|e| format!("读取 {} 失败：{e}", in_path.display()))?;

    match tool {
        "shptool" => {
            let out_path = output.unwrap_or_else(|| in_path.with_extension("gfont"));
            let res = shp_to_gfont(
                &bytes,
                &ShpImportOptions {
                    font_name: name,
                    author,
                    description: desc,
                    baseline_slider: baseline,
                    maker: bh_gfont::DEFAULT_MAKER.into(),
                },
            )
            .map_err(|e| e.to_string())?;
            crate::write_file_atomic(&out_path, &res.gfont_bytes)
                .map_err(|e| format!("写出 {} 失败：{e}", out_path.display()))?;
            crate::commands_ext::write_missing(&out_path, &res.missing_chars);
            Ok(format!("已转换 {} 个字形至 {}", res.glyph_count, out_path.display()))
        }
        "gfonttool" => {
            let out_path = output.unwrap_or_else(|| in_path.with_extension("shp"));
            let mut gf = bh_gfont::GFont::from_bytes(bytes).map_err(|e| e.to_string())?;
            let res = gfont_to_shp(
                &mut gf,
                &ShpExportOptions {
                    target_size: size,
                    baseline_slider: baseline,
                },
            )
            .map_err(|e| e.to_string())?;
            crate::write_file_atomic(&out_path, &res.shp_bytes)
                .map_err(|e| format!("写出 {} 失败：{e}", out_path.display()))?;
            Ok(format!("已导出 {} 个字形至 {}", res.exported_count, out_path.display()))
        }
        "oldtool" => {
            let out_path = output.unwrap_or_else(|| {
                let mut os = in_path.as_os_str().to_os_string();
                os.push(".back");
                PathBuf::from(os)
            });
            let v5 = bh_gfont::convert_legacy_to_v5(&bytes).map_err(|e| e.to_string())?;
            crate::write_file_atomic(&out_path, &v5)
                .map_err(|e| format!("写出 {} 失败：{e}", out_path.display()))?;
            Ok(format!("旧版字体已升级至 {}", out_path.display()))
        }
        _ => Err(format!("不支持的工具：{tool}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bh_config::model::MachineData;
    use bh_config::DefaultConfig;
    use bh_gfont::{write_legacy_v0, write_v4, FontKind, GFont, Glyph, Header, DEFAULT_MAKER};

    #[test]
    fn parse_page_ranges_dedups_and_accepts_spaced_dashes() {
        assert_eq!(parse_page_ranges("1-3,2", 9).unwrap(), vec![0, 1, 2]);
        assert_eq!(parse_page_ranges("1 - 3  5 ~ 6", 9).unwrap(), vec![0, 1, 2, 4, 5]);
        for s in ["1－3", "1—3", "1——3", "1 — 3", "1～3"] {
            assert_eq!(parse_page_ranges(s, 9).unwrap(), vec![0, 1, 2], "{s}");
        }
        assert!(parse_page_ranges("1—3—5", 9).is_err());
    }

    /// 「导出全部页」的文件名不补零：按页码大小排，文件夹也一样。
    #[test]
    fn folder_files_come_in_page_order() {
        let d = std::env::temp_dir().join(format!("bh_collect_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for sub in ["第10章", "第2章"] {
            std::fs::create_dir_all(d.join(sub)).unwrap();
            std::fs::write(d.join(sub).join("a.gcode"), "").unwrap();
        }
        (1..=12).for_each(|i| std::fs::write(d.join(format!("作业_{i}.gcode")), "").unwrap());
        let got: Vec<String> = collect_gcode_files_recursive(&d).unwrap().iter().map(|p| p.strip_prefix(&d).unwrap().to_string_lossy().replace('\\', "/")).collect();
        let pages: Vec<&String> = got.iter().filter(|s| s.starts_with("作业")).collect();
        assert_eq!(pages, (1..=12).map(|i| format!("作业_{i}.gcode")).collect::<Vec<_>>().iter().collect::<Vec<_>>());
        let dirs: Vec<&String> = got.iter().filter(|s| s.starts_with("第")).collect();
        assert_eq!(dirs, ["第2章/a.gcode", "第10章/a.gcode"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn parse_page_ranges_handles_mixed_separators_and_bounds() {
        assert_eq!(
            parse_page_ranges("1~3、5, 7-8；10", 10).unwrap(),
            vec![0, 1, 2, 4, 6, 7, 9]
        );
        assert!(parse_page_ranges("", 10).is_err());
        assert!(parse_page_ranges("0~2", 10).is_err());
        assert!(parse_page_ranges("5~3", 10).is_err());
        assert!(parse_page_ranges("1~11", 10).is_err());
        assert!(parse_page_ranges("1", 0).is_err());
    }

    #[test]
    fn machine_pt_to_screen_mm_and_stream_trace_segs_roundtrip() {
        let d = DefaultConfig::default();
        let mut prof = MachineProfileConfig::defaults(
            &d,
            MachineData {
                name: Some("GrblTest".into()),
                kind: Some(MachineType::Grbl),
                is_default: true,
                extra: Default::default(),
            },
        );
        prof.axes.pos = Position::LeftDown;
        prof.settings.offset_x = 5.0;
        prof.settings.offset_y = 10.0;

        // LeftDown: 正向 (sx=30, sy=40) on 210x297 => ux=30, uy=257（G-code 运动坐标不含 offset，offset 由 G10/G92 承担）
        let (sx, sy) = machine_pt_to_screen_mm(30.0, 257.0, 210.0, 297.0, &prof, false);
        assert!((sx - 30.0).abs() < 1e-3 && (sy - 40.0).abs() < 1e-3, "got ({sx}, {sy})");

        let gcode = "G10 P0 L20 X5Y10Z0\nM3S0\nG0 X30 Y257\nM3S1000\nG1 X50 Y257 F1500\nM5\n";
        let segs = build_stream_trace_segs(gcode, &prof, 210.0, 297.0, false, (0.0, 0.0), false);
        assert_eq!(segs.len(), 2);
        assert!(segs[0].is_travel);
        assert_eq!(segs[0].line_no, 3);
        assert!(!segs[1].is_travel);
        assert_eq!(segs[1].line_no, 5);
        assert!((segs[1].x0 - 30.0).abs() < 1e-3 && (segs[1].x1 - 50.0).abs() < 1e-3);

        // 验证 Excel 横向纸张 (landscape=true) + 180° 翻转的逆映射与 Canvas::to_machine 逐点吻合
        let mut c = bh_layout::Canvas::a4(prof.axes.clone());
        c.landscape = true;
        c.angle = 180.0;
        let pw_px = (297.0_f32 * 0.039_370_08 * 96.0) as i32 as f32;
        let ph_px = (210.0_f32 * 0.039_370_08 * 96.0) as i32 as f32;
        let pw_mm = pw_px / 96.0 * 25.4;
        let ph_mm = ph_px / 96.0 * 25.4;
        let mut p = bh_gcode::Path::new();
        p.move_to(50.0 * 0.039_370_08 * 96.0, 80.0 * 0.039_370_08 * 96.0);
        p.line_to(120.0 * 0.039_370_08 * 96.0, 140.0 * 0.039_370_08 * 96.0);
        let mach = c.to_machine(vec![p]);
        let tc_land = StreamTraceContext {
            page_w_mm: pw_mm,
            page_h_mm: ph_mm,
            transform_w_mm: pw_mm,
            transform_h_mm: ph_mm,
            is_external: false,
            ext_shift: (0.0, 0.0),
            is_image_or_svg: false,
            landscape: true,
            canvas_angle_deg: 180.0,
            origin_offset_mm: (0.0, 0.0),
        };
        let (rx0, ry0) = machine_pt_to_screen_mm_with_ctx(mach[0].coords[0], mach[0].coords[1], &prof, &tc_land);
        assert!((rx0 - 50.0).abs() < 0.05 && (ry0 - 80.0).abs() < 0.05, "landscape+180 inverse got ({rx0}, {ry0})");

        // 笔记/文字/格子页（通用画布 to_machine_mm）底栏旋转 90°/180°/270° 后，逆映射仍回到未旋转的纸面坐标
        for ang in [90.0_f32, 180.0, 270.0] {
            let mut c2 = bh_layout::Canvas::a4(prof.axes.clone());
            c2.angle = ang;
            let mut p2 = bh_gcode::Path::new();
            p2.move_to(50.0 * 0.039_370_08 * 96.0, 80.0 * 0.039_370_08 * 96.0);
            p2.line_to(120.0 * 0.039_370_08 * 96.0, 140.0 * 0.039_370_08 * 96.0);
            let mach2 = c2.to_machine_mm(210.0, 297.0, vec![p2]);
            let tc_rot = StreamTraceContext {
                page_w_mm: 210.0,
                page_h_mm: 297.0,
                transform_w_mm: 210.0,
                transform_h_mm: 297.0,
                is_external: false,
                ext_shift: (0.0, 0.0),
                is_image_or_svg: false,
                landscape: false,
                canvas_angle_deg: ang,
                origin_offset_mm: (0.0, 0.0),
            };
            for (i, (ex, ey)) in [(50.0_f32, 80.0_f32), (120.0, 140.0)].into_iter().enumerate() {
                let (rx, ry) =
                    machine_pt_to_screen_mm_with_ctx(mach2[0].coords[i * 2], mach2[0].coords[i * 2 + 1], &prof, &tc_rot);
                assert!((rx - ex).abs() < 0.05 && (ry - ey).abs() < 0.05, "{ang}° 逆映射得到 ({rx}, {ry})，应为 ({ex}, {ey})");
            }
        }

        // 表格页拖动坐标原点后：机器坐标整体平移，逆映射仍回到原纸面位置；
        // 原点挪到纸面 (20, 30) mm 处时，该点的机器坐标应为 (0, 0)
        {
            let px = |mm: f32| mm * 0.039_370_08 * 96.0;
            let mut c3 = bh_layout::Canvas::a4(prof.axes.clone());
            c3.angle = 180.0;
            c3.origin_offset = [px(20.0), px(30.0)];
            let mut p3 = bh_gcode::Path::new();
            p3.move_to(px(50.0), px(80.0));
            p3.line_to(px(120.0), px(140.0));
            let mach3 = c3.to_machine(vec![p3]);
            let tc_off = StreamTraceContext {
                page_w_mm: 210.0,
                page_h_mm: 297.0,
                transform_w_mm: (210.0_f32 * 0.039_370_08 * 96.0) as i32 as f32 / 96.0 * 25.4,
                transform_h_mm: (297.0_f32 * 0.039_370_08 * 96.0) as i32 as f32 / 96.0 * 25.4,
                is_external: false,
                ext_shift: (0.0, 0.0),
                is_image_or_svg: false,
                landscape: false,
                canvas_angle_deg: 180.0,
                origin_offset_mm: (20.0, 30.0),
            };
            for (i, (ex, ey)) in [(50.0_f32, 80.0_f32), (120.0, 140.0)].into_iter().enumerate() {
                let (rx, ry) = machine_pt_to_screen_mm_with_ctx(mach3[0].coords[i * 2], mach3[0].coords[i * 2 + 1], &prof, &tc_off);
                assert!((rx - ex).abs() < 0.05 && (ry - ey).abs() < 0.05, "原点偏移逆映射得到 ({rx}, {ry})，应为 ({ex}, {ey})");
            }

            let mut c4 = bh_layout::Canvas::a4(prof.axes.clone());
            c4.origin_offset = [px(20.0), px(30.0)];
            let mut p4 = bh_gcode::Path::new();
            p4.move_to(px(20.0), px(30.0));
            p4.line_to(px(25.0), px(30.0));
            let mach4 = c4.to_machine(vec![p4]);
            let mut c0 = bh_layout::Canvas::a4(prof.axes.clone());
            c0.origin_offset = [0.0, 0.0];
            let mut p0 = bh_gcode::Path::new();
            p0.move_to(0.0, 0.0);
            p0.line_to(px(5.0), 0.0);
            let mach0 = c0.to_machine(vec![p0]);
            for k in 0..4 {
                assert!((mach4[0].coords[k] - mach0[0].coords[k]).abs() < 0.05, "原点挪到 (20,30) 后该点应等同未偏移时的纸面原点");
            }
        }

        // K_AT 跳过纯注释行的行号对齐
        let mut kat_prof = prof.clone();
        kat_prof.machine.kind = Some(MachineType::KAt);
        let kat_gc = "; comment skipped by load_numbered\nG92 X5 Y10 Z0\nG0 X30 Y257\nG1 X45 Y257 F1500\n";
        let kat_segs = build_stream_trace_segs(kat_gc, &kat_prof, 210.0, 297.0, false, (0.0, 0.0), false);
        assert_eq!(kat_segs[0].line_no, 2);
        assert_eq!(kat_segs[1].line_no, 3);
    }

    #[test]
    fn cli_font_tools_headless_and_gui_dispatch_roundtrip() {
        assert!(matches!(
            dispatch_cli_font_tools(&["bihui".into(), "shptool".into()]),
            CliDispatch::OpenGuiTool(ref t) if t == "shptool"
        ));
        assert!(matches!(
            dispatch_cli_font_tools(&["bihui".into()]),
            CliDispatch::NormalGui
        ));

        let tmp = std::env::temp_dir().join(format!("bh_cli_font_tools_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let hdr = Header {
            version: 4,
            e: DEFAULT_MAKER.into(),
            kind: FontKind::Chinese2500,
            name: "命令行测试字库".into(),
            author: "测试员".into(),
            c: String::new(),
            size: 100,
            glyph_count: 2,
            n: String::new(),
            o: String::new(),
        };
        let glyphs = vec![
            Glyph {
                ch: '十' as u16,
                coords: vec![-35.0, -25.0, 35.0, -25.0, 0.0, -60.0, 0.0, 15.0],
                types: vec![0, 1, 0, 1],
            },
            Glyph {
                ch: 'A' as u16,
                coords: vec![-25.0, 10.0, 0.0, -60.0, 25.0, 10.0],
                types: vec![0, 1, 1],
            },
        ];
        let v5_path = tmp.join("src.gfont");
        std::fs::write(&v5_path, write_v4(&hdr, &glyphs).unwrap()).unwrap();

        let shp_path = tmp.join("out.shp");
        let r1 = dispatch_cli_font_tools(&[
            "bihui".into(),
            "gfonttool".into(),
            v5_path.display().to_string(),
            "-o".into(),
            shp_path.display().to_string(),
            "--size".into(),
            "100".into(),
        ]);
        assert!(matches!(r1, CliDispatch::ExitCode(0)));
        assert!(shp_path.is_file());

        let round_gfont = tmp.join("round.gfont");
        let r2 = dispatch_cli_font_tools(&[
            "bihui".into(),
            "shptool".into(),
            shp_path.display().to_string(),
            "-o".into(),
            round_gfont.display().to_string(),
            "--name".into(),
            "回转字库".into(),
        ]);
        assert!(matches!(r2, CliDispatch::ExitCode(0)));
        let loaded_round = GFont::open(&round_gfont).unwrap();
        assert_eq!(loaded_round.header.name, "回转字库");
        assert!(loaded_round.real_has('十' as u16));

        let legacy_path = tmp.join("legacy.gfont");
        std::fs::write(&legacy_path, write_legacy_v0(0, "零代字库", "古人", "", 100, &glyphs).unwrap()).unwrap();
        let r3 = dispatch_cli_font_tools(&[
            "bihui".into(),
            "oldtool".into(),
            legacy_path.display().to_string(),
        ]);
        assert!(matches!(r3, CliDispatch::ExitCode(0)));
        let back_path = tmp.join("legacy.gfont.back");
        let upgraded = GFont::open(&back_path).unwrap();
        assert!(matches!(upgraded.header.version, 4 | 5));
        assert_eq!(upgraded.header.name, "零代字库");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn radius_arcs_know_their_centre() {
        // 从 (0,0) 到 (10,0)，半径 5：圆心在正中间
        let c = crate::arc_center(10.0, 0.0, 5.0, true);
        assert!((c.0 - 5.0).abs() < 1e-3 && c.1.abs() < 1e-3, "{c:?}");
        // 顺时针、逆时针圆心在两边；短的、长的也在两边
        let (a, b, l) = (crate::arc_center(10.0, 0.0, 8.0, true), crate::arc_center(10.0, 0.0, 8.0, false), crate::arc_center(10.0, 0.0, -8.0, true));
        assert!(a.1 < 0.0 && b.1 > 0.0 && l.1 > 0.0, "{a:?} {b:?} {l:?}");
        assert_eq!(crate::arc_center(0.0, 0.0, 5.0, true), (0.0, 0.0));
    }
}
