//! 表格页模板 / 自动保存（和各元素的 `a(JSONObject)` / `b(JSONObject)`，org.json 格式）。
//!
//! 单位要注意：元素的 `x`、`y` 是 96 dpi 下的**像素**，`rotation` 是**弧度**；
//! 文字框的 `width`/`height` 也是像素，矢量图形的 `width`/`height`/`pts` 却是毫米。标准 读的时候都是
//! `(float) optDouble(...)`，这里存 `f64` 保证原样往返，用的时候再转 `f32`。

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::model::{PageInfo, WordContentFormat};
use crate::DefaultConfig;

/// 整页模板（`GET /elements` 返回的是其中的 `items` 数组）。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Template {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub orientation: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub axes_pos_x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub axes_pos_y: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bg_image: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bg_alpha: Option<f32>,
    #[serde(default)]
    pub items: Vec<Element>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Template {
    /// 剥离可选的 `data:image/...;base64,` 前缀，返回与 完全兼容的纯 Base64 字符串。
    pub fn clean_bg_base64(raw: &str) -> String {
        let trimmed = raw.trim();
        if let Some((_, b64)) = trimmed.split_once(";base64,") {
            b64.trim().to_string()
        } else {
            trimmed.to_string()
        }
    }

    /// 返回可直接赋给浏览器 `Image.src` 的 Data URL。
    pub fn bg_data_url(&self) -> Option<String> {
        let raw = self.bg_image.as_deref()?.trim();
        if raw.is_empty() {
            return None;
        }
        if raw.starts_with("data:") {
            Some(raw.to_string())
        } else {
            Some(format!("data:image/png;base64,{raw}"))
        }
    }
}

/// 元素种类（`type` 字段）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ElementKind {
    Text,
    Sheet,
    Formula,
    Vector,
    Flow,
    /// 标准 不认识的类型（读模板时会跳过）。
    Other(String),
}

/// 一个元素。公共字段单列，各类型特有的字段留在 `extra` 里，配合下面的访问方法用。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Element {
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub kind_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotation: Option<f64>,
    #[serde(rename = "pageInfo", default, skip_serializing_if = "Option::is_none")]
    pub page_info: Option<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Element {
    pub fn kind(&self) -> ElementKind {
        match self.kind_name.as_deref() {
            Some("text") => ElementKind::Text,
            Some("sheet") => ElementKind::Sheet,
            Some("formula") => ElementKind::Formula,
            Some("vector") => ElementKind::Vector,
            Some("flow") => ElementKind::Flow,
            Some(other) => ElementKind::Other(other.to_string()),
            None => ElementKind::Other(String::new()),
        }
    }

    fn num(&self, key: &str) -> Option<f64> {
        self.extra.get(key).and_then(Value::as_f64)
    }

    fn str(&self, key: &str) -> Option<&str> {
        self.extra.get(key).and_then(Value::as_str)
    }

    pub fn width(&self) -> Option<f64> {
        self.num("width")
    }

    pub fn height(&self) -> Option<f64> {
        self.num("height")
    }

    /// 文字框的文字。
    pub fn text(&self) -> Option<&str> {
        self.str("text")
    }

    /// 公式源码。
    pub fn latex(&self) -> Option<&str> {
        self.str("latex")
    }

    /// 公式字号（mm），标准 缺省 8，非法值也按 8。
    pub fn size_mm(&self) -> f64 {
        self.num("sizeMm").filter(|v| v.is_finite() && *v > 0.0).unwrap_or(8.0)
    }

    /// 流程图的 `Diagram` JSON（字符串套 JSON）。
    pub fn diagram(&self) -> Option<Result<Value, serde_json::Error>> {
        self.str("diagram").filter(|s| !s.is_empty()).map(serde_json::from_str)
    }

    /// 排版参数。
    pub fn page_info(&self, d: &DefaultConfig) -> Option<Result<PageInfo, serde_json::Error>> {
        self.page_info.clone().map(|v| crate::from_value_with(v, PageInfo::defaults(d)))
    }

    /// 文字框的段落格式：标准 存成 JSON 字符串（`contentFormat`）。
    pub fn content_format(&self, d: &DefaultConfig) -> Option<Result<WordContentFormat, serde_json::Error>> {
        self.str("contentFormat").map(|s| {
            let v: Value = serde_json::from_str(s)?;
            crate::from_value_with(v, WordContentFormat::defaults(d))
        })
    }
}
