//! 各配置类，字段名和 JSON 键与原实现（Gson 序列化）一一对应，默认值等于 标准 字段初值。
//! 认不出的键放进 `extra`，写回时原样保留。

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::DefaultConfig;

macro_rules! enum_java {
    ($(#[$m:meta])* $name:ident { $($v:ident $(= $s:literal)?),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name { $($(#[serde(rename = $s)])? $v),+ }
        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$v),+];
            pub fn from_ordinal(i: i32) -> Option<$name> { Self::ALL.get(usize::try_from(i).ok()?).copied() }
        }
    };
}

enum_java!(
    DrawQuality { High, Medium, Low }
);
enum_java!(
    /// `coordinate.Position`：原点在哪个角
    Position { LeftUp, RightUp, LeftDown, RightDown }
);
enum_java!(
    LineAlign { Left = "LEFT", Right = "RIGHT", Center = "CENTER", Tab = "TAB" }
);
enum_java!(
    ContentAlign { Left, Center, Right }
);
enum_java!(
    MachineType { Ebb, Grbl, Marlin, KAt = "K_AT" }
);
enum_java!(
    GrblType { Servo, Stepper, Laser, ServoBachin = "Servo_bachin" }
);
enum_java!(
    MarlinType { Servo, Stepper, EStepper, Fan }
);

/// 认不出时 标准 抛异常，这里退回给定值。
fn enum_value<T: for<'de> Deserialize<'de>>(name: &str, fallback: T) -> T {
    serde_json::from_value(Value::String(name.to_string())).unwrap_or(fallback)
}

/// （`settings.json`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub dpi: i32,
    pub feed_rate: i32,
    pub tool_on_delay: f32,
    pub tool_off_delay: f32,
    pub max_image_size: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub firmware: Option<String>,
    pub near_dst: f32,
    pub jog_speed: i32,
    pub use_sys_dpi: bool,
    pub update_status: bool,
    pub single_step: bool,
    pub auto_set_zero: bool,
    pub offset_x: f32,
    pub offset_y: f32,
    pub rotate: f32,
    pub auto_connect: bool,
    pub sheet_auto_align_scale: i32,
    pub alert_file_complete: bool,
    pub draw_quality: DrawQuality,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Settings {
    pub fn defaults(d: &DefaultConfig) -> Settings {
        Settings {
            dpi: 96,
            feed_rate: d.int("feed_rate", 1500),
            tool_on_delay: d.float("tool_on_delay", 0.2),
            tool_off_delay: d.float("tool_off_delay", 0.2),
            max_image_size: 4000,
            firmware: None,
            near_dst: 0.3,
            jog_speed: d.int("jog_speed", 2500),
            use_sys_dpi: true,
            update_status: false,
            single_step: d.bool("single_step_command", false),
            auto_set_zero: d.bool("auto_set_zero", false),
            offset_x: d.float("offset_x", 0.0),
            offset_y: d.float("offset_y", 0.0),
            rotate: d.float("rotate", 0.0),
            auto_connect: d.bool("auto_connect", true),
            sheet_auto_align_scale: 60,
            alert_file_complete: true,
            draw_quality: DrawQuality::High,
            extra: Map::new(),
        }
    }
}

/// `data.AdvancedViewData`：点动步长、宏、起止 G-code。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdvancedViewData {
    pub z_jog_stepp: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub macro1: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub macro2: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub macro3: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_gcode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_gcode: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl AdvancedViewData {
    pub fn defaults(d: &DefaultConfig) -> Self {
        AdvancedViewData {
            z_jog_stepp: 1.0,
            macro1: None,
            macro2: None,
            macro3: None,
            start_gcode: Some(d.string("custom_start_gcode", "")),
            end_gcode: Some(d.string("custom_end_gcode", "")),
            extra: Map::new(),
        }
    }
}

/// 坐标系。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AxesData {
    pub revxy: bool,
    pub x_axe_rev: bool,
    pub y_axe_rev: bool,
    pub pos: Position,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl AxesData {
    pub fn defaults(d: &DefaultConfig) -> Self {
        AxesData {
            revxy: d.bool("axe_rev_xy", false),
            x_axe_rev: d.bool("axe_reverse_x", false),
            y_axe_rev: d.bool("axe_reverse_y", false),
            // Position.values()[getInteger("axe_pos", 0)]，越界会抛异常
            pos: Position::from_ordinal(d.int("axe_pos", 0)).unwrap_or(Position::LeftUp),
            extra: Map::new(),
        }
    }
}

/// 排版的字距、基线、随机抖动等。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FontsSetData {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chars: Option<String>,
    pub width_add: f32,
    pub simple: f32,
    pub tab_width_add: f32,
    pub base_line: f32,
    pub space_width_add: f32,
    pub random_y: f32,
    pub random_first_pos: f32,
    pub random_font_size: Option<Vec<f32>>,
    pub random_space: Option<Vec<f32>>,
    pub random_rotate: Option<Vec<f32>>,
    #[serde(rename = "randomXScale")]
    pub random_x_scale: Option<Vec<f32>>,
    #[serde(rename = "randomYScale")]
    pub random_y_scale: Option<Vec<f32>>,
    /// 新加的变形和连笔；没设置过就不写进文件。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub morph: Option<Morph>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl FontsSetData {
    pub fn defaults(_: &DefaultConfig) -> Self {
        FontsSetData {
            chars: Some("，,.。".into()),
            width_add: 0.0,
            simple: 0.0,
            tab_width_add: 0.0,
            base_line: 1.0,
            space_width_add: 0.0,
            random_y: 0.0,
            random_first_pos: 0.0,
            random_font_size: Some(vec![1.0, 1.0]),
            random_space: Some(vec![1.0, 1.0]),
            random_rotate: Some(vec![0.0, 0.0]),
            random_x_scale: Some(vec![1.0, 1.0]),
            random_y_scale: Some(vec![1.0, 1.0]),
            morph: None,
            extra: Map::new(),
        }
    }
}

/// 笔绘工坊自己加的变形，原实现没有。全是 0 时不起作用。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Morph {
    /// 左右倾斜的范围（度），正数向右倒。
    pub slant: [f32; 2],
    /// 整行上下起伏，0～100。
    pub wave: f32,
    /// 行距变化，0～100。
    pub lines: f32,
    /// 笔画弯曲，0～100。
    pub bend: f32,
    /// 起收点偏移，0～100。
    pub ends: f32,
    /// 连笔 0～5 档。
    pub link: u8,
    /// 折角变圆 0～8 档。
    pub corner: u8,
    /// 本来就带连笔的字体也处理。
    pub link_all: bool,
}

/// `data.FontsDialogData`：选中的字体和各自的出现比例。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FontsDialogData {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fonts_name: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chance: Option<Vec<i32>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl FontsDialogData {
    pub fn defaults(_: &DefaultConfig) -> Self {
        Self::default()
    }
}

/// `data.WordContentFormat`：段落格式。表格页模板里它是一段 JSON 字符串（`contentFormat`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WordContentFormat {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub charset: Option<String>,
    pub auto_gp: bool,
    pub gp_num: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_line_align: Option<LineAlign>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl WordContentFormat {
    pub fn defaults(_: &DefaultConfig) -> Self {
        WordContentFormat { charset: Some("GBK".into()), auto_gp: true, gp_num: 1, first_line_align: Some(LineAlign::Left), extra: Map::new() }
    }
}

/// 一页（或一个文字框）的排版参数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub page_width: f32,
    pub page_height: f32,
    pub left_gap: f32,
    pub right_gap: f32,
    pub top_gap: f32,
    pub bottom_gap: f32,
    /// 界面上叫「字体大小」（mm）。
    pub line_gap: f32,
    pub line_num: i32,
    pub font_size: f32,
    pub base_line: f32,
    pub is_default: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font_path: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font_chance: Option<Vec<i32>>,
    /// 界面上叫「文字间隔」。
    pub space: f32,
    /// 界面上叫「行间隔」。
    pub line_gap_offset: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_align: Option<ContentAlign>,
    pub align_offset_x: f32,
    pub align_offset_y: f32,
    pub align_offset_x_max: f32,
    pub align_offset_y_max: f32,
    pub rotation: f32,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl PageInfo {
    pub fn defaults(_: &DefaultConfig) -> Self {
        PageInfo {
            name: None,
            page_width: 0.0,
            page_height: 0.0,
            left_gap: 0.0,
            right_gap: 0.0,
            top_gap: 0.0,
            bottom_gap: 0.0,
            line_gap: 0.0,
            line_num: 0,
            font_size: 0.0,
            base_line: 0.0,
            is_default: false,
            font_path: None,
            font_chance: None,
            space: 1.0,
            line_gap_offset: 0.0,
            content_align: Some(ContentAlign::Center),
            align_offset_x: 0.0,
            align_offset_y: 0.0,
            align_offset_x_max: 0.0,
            align_offset_y_max: 0.0,
            rotation: 0.0,
            extra: Map::new(),
        }
    }

    /// 笔记页出厂默认纸张模板（`NoteTab.init()`，A4 210×297mm，左右 31.8mm，上下 25.4mm，30 行）。
    pub fn default_note_paper(d: &DefaultConfig) -> Self {
        let mut pi = Self::defaults(d);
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
        pi.is_default = false;
        pi
    }

    /// 文字页 12 个内置纸张预设（A4 / A3 / 16开 × 普通 / 窄 / 适中 / 宽边距）。
    pub fn default_word_papers(d: &DefaultConfig) -> Vec<Self> {
        let specs: &[(&str, f32, f32, f32, f32, f32, f32)] = &[
            ("A4普通边距", 209.0, 296.0, 31.8, 31.8, 25.4, 25.4),
            ("A4窄边距", 209.0, 296.0, 12.7, 12.7, 12.7, 12.7),
            ("A4适中边距", 209.0, 296.0, 19.1, 19.1, 25.4, 25.4),
            ("A4宽边距", 209.0, 296.0, 50.8, 50.8, 25.4, 25.4),
            ("A3普通边距", 296.0, 419.1, 31.8, 31.8, 25.4, 25.4),
            ("A3窄边距", 296.0, 419.1, 12.7, 12.7, 12.7, 12.7),
            ("A3适中边距", 296.0, 419.1, 19.1, 19.1, 25.4, 25.4),
            ("A3宽边距", 296.0, 419.1, 50.8, 50.8, 25.4, 25.4),
            ("16开普通边距", 183.0, 259.0, 31.8, 31.8, 25.4, 25.4),
            ("16开窄边距", 183.0, 259.0, 12.7, 12.7, 12.7, 12.7),
            ("16开适中边距", 183.0, 259.0, 19.1, 19.1, 25.4, 25.4),
            ("16开宽边距", 183.0, 259.0, 50.8, 50.8, 25.4, 25.4),
        ];
        specs
            .iter()
            .map(|&(name, pw, ph, lg, rg, tg, bg)| {
                let mut pi = Self::defaults(d);
                pi.name = Some(name.into());
                pi.page_width = pw;
                pi.page_height = ph;
                pi.left_gap = lg;
                pi.right_gap = rg;
                pi.top_gap = tg;
                pi.bottom_gap = bg;
                pi.line_num = 20;
                pi.font_size = 95.0;
                pi.space = 1.0;
                pi.is_default = true;
                pi
            })
            .collect()
    }
}

/// 文字页保存的各页参数。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WordData {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page_infos: Option<Vec<Value>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl WordData {
    pub fn defaults(_: &DefaultConfig) -> Self {
        Self::default()
    }

    /// 按 `PageInfo` 解开每一页。读不出来的那一条跳过，不连累别的纸张。
    pub fn pages(&self, d: &DefaultConfig) -> Result<Vec<PageInfo>, serde_json::Error> {
        Ok(self.page_infos.iter().flatten().filter_map(|v| crate::from_value_with(v.clone(), PageInfo::defaults(d)).ok()).collect())
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MainWindowData {
    pub state: i32,
    /// 标准 原字段名就拼成 ingore。
    pub ingore_old_grbl: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl MainWindowData {
    pub fn defaults(_: &DefaultConfig) -> Self {
        Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportSetData {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub save_path: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ExportSetData {
    pub fn defaults(_: &DefaultConfig) -> Self {
        Self::default()
    }
}

/// 一台机器（全局 `MachineData[].json` 里的数组元素）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineData {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<MachineType>,
    pub is_default: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl MachineData {
    pub fn defaults(_: &DefaultConfig) -> Self {
        MachineData { name: Some(String::new()), kind: None, is_default: false, extra: Map::new() }
    }
}

/// `data.MachineControllerData`：串口、波特率、点动距离。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineControllerData {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baud: Option<String>,
    pub jog_dist: f32,
    pub auto_sleep: bool,
    pub auto_shutdown: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl MachineControllerData {
    /// `autoSleep` 的初值要看当前机器是不是 EBB（`getBoolean("autoSleep", c.e.type == Ebb)`）。
    pub fn defaults(d: &DefaultConfig, machine: Option<MachineType>) -> Self {
        MachineControllerData {
            port: None,
            baud: Some("115200".into()),
            jog_dist: 1.0,
            auto_sleep: d.bool("autoSleep", machine == Some(MachineType::Ebb)),
            auto_shutdown: false,
            extra: Map::new(),
        }
    }
}

/// （机器目录下 `Grbl.json`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrblSettings {
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<GrblType>,
    pub eco_servo: bool,
    pub z_on: f32,
    pub z_off: f32,
    pub laser_s: i32,
    pub z_speed: i32,
    /// 从机器读回的 `$n=值`。
    #[serde(default)]
    pub kv: Map<String, Value>,
    pub pen_up_pos: i32,
    pub pen_down_pos: i32,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl GrblSettings {
    pub fn defaults(d: &DefaultConfig) -> Self {
        GrblSettings {
            kind: Some(enum_value(&d.string("grbl_type", "Servo"), GrblType::Servo)),
            eco_servo: false,
            z_on: d.float("zOn", 2.0),
            z_off: d.float("zOff", 0.0),
            laser_s: d.int("laser_power", 1000),
            z_speed: d.int("zSpeed", 3000),
            kv: Map::new(),
            pen_up_pos: 0,
            pen_down_pos: 0,
            extra: Map::new(),
        }
    }

    /// （没有 Grbl.json 时用）：抬笔位置 50、落笔 0，其余同 [`Self::defaults`]。
    pub fn reset_defaults(d: &DefaultConfig) -> Self {
        GrblSettings { pen_up_pos: 50, pen_down_pos: 0, ..Self::defaults(d) }
    }
}

/// （`KATSettings` 是它的子类，字段相同）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarlinSettings {
    pub steps_pre_unit_x: f32,
    pub steps_pre_unit_y: f32,
    pub steps_pre_unit_z: f32,
    pub steps_pre_unit_e: f32,
    pub velocity_x: f32,
    pub velocity_y: f32,
    pub velocity_z: f32,
    pub velocity_e: f32,
    pub acc_x: f32,
    pub acc_y: f32,
    pub acc_z: f32,
    pub acc_e: f32,
    #[serde(rename = "penDownMM")]
    pub pen_down_mm: f32,
    #[serde(rename = "penUpMM")]
    pub pen_up_mm: f32,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<MarlinType>,
    pub z_speed: i32,
    pub fan_speed: i32,
    pub pen_up_pos: i32,
    pub pen_down_pos: i32,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl MarlinSettings {
    pub fn defaults(d: &DefaultConfig) -> Self {
        MarlinSettings {
            steps_pre_unit_x: 0.0,
            steps_pre_unit_y: 0.0,
            steps_pre_unit_z: 0.0,
            steps_pre_unit_e: 0.0,
            velocity_x: 0.0,
            velocity_y: 0.0,
            velocity_z: 0.0,
            velocity_e: 0.0,
            acc_x: 0.0,
            acc_y: 0.0,
            acc_z: 0.0,
            acc_e: 0.0,
            pen_down_mm: d.float("marlin_pen_down_mm", 2.0),
            pen_up_mm: d.float("marlin_pen_up_mm", 0.0),
            kind: Some(enum_value(&d.string("marlin_type", "Servo"), MarlinType::Servo)),
            z_speed: d.int("marlin_z_speed", 3000),
            fan_speed: d.int("fan_speed", 255),
            pen_up_pos: d.int("marlin_pen_up", 50),
            pen_down_pos: d.int("marlin_pen_down", 0),
            extra: Map::new(),
        }
    }
}

/// （构造时调 `reset()`，所以抬落笔位置等也取出厂值）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EbbSettings {
    pub mm_to_steps: i32,
    pub pen_up_speed: i32,
    pub pen_down_speed: i32,
    pub pen_up_pos: i32,
    pub pen_down_pos: i32,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl EbbSettings {
    pub fn defaults(d: &DefaultConfig) -> Self {
        EbbSettings {
            mm_to_steps: d.int("mm_to_steps", 100),
            pen_up_speed: d.int("servo_speed", 750),
            pen_down_speed: d.int("servo_speed", 750),
            pen_up_pos: d.int("pen_up_pos", 12000),
            pen_down_pos: d.int("pen_down_pos", 18000),
            extra: Map::new(),
        }
    }
}

/// 格子页模板。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GridTemplate {
    /// 模板名称。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub a: Option<String>,
    /// 书写区域宽度（mm）。
    pub b: f32,
    /// 书写区域高度（mm）。
    pub c: f32,
    /// 行间隔（mm）。
    pub d: f32,
    /// 列间隔（mm）。
    pub e: f32,
    /// 格子列数。
    pub f: i32,
    /// 格子行数。
    pub g: i32,
    /// 字体与字号信息（`fontSize` 为百分比 `h%`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub h: Option<PageInfo>,
    /// 是否内置默认模板（不可删除）。
    pub i: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl GridTemplate {
    /// 字段初值。
    pub fn defaults(_: &DefaultConfig) -> Self {
        GridTemplate {
            a: None,
            b: 0.0,
            c: 0.0,
            d: 0.0,
            e: 0.0,
            f: 0,
            g: 0,
            h: None,
            i: false,
            extra: Map::new(),
        }
    }

    /// `GridTab.init()` 在没有存档时创建的默认方格模板（20×20，157×215mm，行距 2.9mm）。
    pub fn default_preset(d: &DefaultConfig) -> Self {
        let mut pi = PageInfo::defaults(d);
        pi.font_size = 100.0;
        GridTemplate {
            a: Some("默认".into()),
            b: 157.0,
            c: 215.0,
            d: 2.9,
            e: 0.0,
            f: 20,
            g: 20,
            h: Some(pi),
            i: true,
            extra: Map::new(),
        }
    }
}
