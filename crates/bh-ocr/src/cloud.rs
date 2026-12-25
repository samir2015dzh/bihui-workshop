//! 云端识别：通用的 OpenAI 兼容接口（`/chat/completions` 发图），不锁定一家。
//!
//! 不同模型的提示词和回答格式不一样：PaddleOCR-VL 只给文字；DeepSeek-OCR 能给 `<|det|>` 框；
//! Qwen 一类按要求回 JSON。三种都能解析，解析不了就按纯文本逐行处理。

use crate::net::{self, NetErr};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// 预设的模型：id、显示名、每百万 token 的输入 / 输出价格（元）、备注。
pub struct ModelInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub in_price: f64,
    pub out_price: f64,
    pub note: &'static str,
}

pub struct Service {
    pub name: &'static str,
    pub base_url: &'static str,
    pub models: &'static [ModelInfo],
}

/// 2026-12 查的价格；以服务商官网为准，设置里能改。
pub const SERVICES: &[Service] = &[Service {
    name: "硅基流动",
    base_url: "https://api.siliconflow.cn/v1",
    models: &[
        ModelInfo {
            id: "PaddlePaddle/PaddleOCR-VL-1.5",
            label: "PaddleOCR-VL 1.5（免费，只给文字）",
            in_price: 0.0,
            out_price: 0.0,
            note: "免费模型有固定限额，需要实名认证",
        },
        ModelInfo {
            id: "deepseek-ai/DeepSeek-OCR",
            label: "DeepSeek-OCR（带位置）",
            in_price: 0.0,
            out_price: 0.0,
            note: "第三方显示免费，以官网为准",
        },
        ModelInfo {
            id: "Qwen/Qwen3-VL-8B-Instruct",
            label: "Qwen3-VL 8B（带位置，收费）",
            in_price: 1.0,
            out_price: 4.0,
            note: "价格按偏高估，请对照官网改",
        },
    ],
}];

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct CloudCfg {
    pub base_url: String,
    pub model: String,
    /// 每百万输入 token 多少元。
    pub in_price: f64,
    pub out_price: f64,
    pub timeout_s: u32,
}

impl Default for CloudCfg {
    fn default() -> Self {
        let s = &SERVICES[0];
        let m = &s.models[0];
        CloudCfg {
            base_url: s.base_url.into(),
            model: m.id.into(),
            in_price: m.in_price,
            out_price: m.out_price,
            timeout_s: 90,
        }
    }
}

/// 模型给的坐标是什么样的。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Coords {
    /// 不给位置。
    None,
    /// 按图片宽高归一化到 0～n。
    Rel(f32),
    /// 发过去那张图的像素。
    Abs,
}

pub fn prompt_for(model: &str) -> (&'static str, Coords) {
    let m = model.to_lowercase();
    if m.contains("paddleocr") {
        ("OCR:", Coords::None)
    } else if m.contains("deepseek-ocr") {
        ("<|grounding|>OCR this image.", Coords::Rel(999.0))
    } else {
        let c = if m.contains("qwen2.5") || m.contains("qwen2-") {
            Coords::Abs
        } else {
            Coords::Rel(1000.0)
        };
        (
            "识别图中所有文字，按阅读顺序逐行输出 JSON 数组，每项 {\"text\": 这一行的文字, \"bbox_2d\": [x1, y1, x2, y2]}，坐标按图片宽高归一化到 0～1000。公式写成 LaTeX，夹在文字里的公式用 $…$ 包住。只输出 JSON，不要解释。",
            c,
        )
    }
}

/// 云端给的一行：文字，可能带位置（已换成原图像素）。
#[derive(Clone, Debug, PartialEq)]
pub struct Piece {
    pub text: String,
    pub bbox: Option<[f32; 4]>,
}

/// 用量。
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    /// 按设置里的价格估的花费（元）。
    pub yuan: f64,
}

const LABELS: &[&str] = &[
    "text",
    "title",
    "sub_title",
    "subtitle",
    "table",
    "image",
    "figure",
    "caption",
    "formula",
    "equation",
    "list",
    "header",
    "footer",
    "page_number",
    "footnote",
    "table_caption",
    "image_caption",
];

/// 解析模型的回答。`w`、`h` 原图大小，`sent` 发过去的图大小。
/// 另外返回有几项写坏了、没读出来。
pub fn parse_reply(text: &str, coords: Coords, w: u32, h: u32, sent: (u32, u32)) -> (Vec<Piece>, usize) {
    let map = |b: [f32; 4]| -> Option<[f32; 4]> {
        let (sx, sy) = match coords {
            Coords::None => return None,
            Coords::Rel(n) => (w as f32 / n, h as f32 / n),
            Coords::Abs => (
                w as f32 / sent.0.max(1) as f32,
                h as f32 / sent.1.max(1) as f32,
            ),
        };
        let r = [
            (b[0].min(b[2]) * sx).clamp(0.0, w as f32),
            (b[1].min(b[3]) * sy).clamp(0.0, h as f32),
            (b[0].max(b[2]) * sx).clamp(0.0, w as f32),
            (b[1].max(b[3]) * sy).clamp(0.0, h as f32),
        ];
        (r[2] - r[0] >= 1.0 && r[3] - r[1] >= 1.0).then_some(r)
    };
    if text.contains("<|ref|>") {
        return (parse_det(text, map), 0);
    }
    if let Some(v) = parse_json(text, map) {
        return v;
    }
    (parse_plain(text).into_iter().map(|t| Piece { text: t, bbox: None }).collect(), 0)
}

fn nums(s: &str) -> Vec<f32> {
    s.split(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
        .filter_map(|t| t.parse().ok())
        .collect()
}

fn parse_det(text: &str, map: impl Fn([f32; 4]) -> Option<[f32; 4]>) -> Vec<Piece> {
    let mut out = Vec::new();
    for part in text.split("<|ref|>").skip(1) {
        let (label, rest) = part.split_once("<|/ref|>").unwrap_or((part, ""));
        let (det, after) = match rest.split_once("<|det|>") {
            Some((_, r)) => r.split_once("<|/det|>").unwrap_or((r, "")),
            None => ("", rest),
        };
        let mut boxes: Vec<[f32; 4]> = nums(det)
            .as_chunks::<4>()
            .0
            .iter()
            .filter_map(|c| map([c[0], c[1], c[2], c[3]]))
            .collect();
        let lines: Vec<String> = if LABELS.contains(&label.trim().to_lowercase().as_str()) {
            parse_plain(after)
        } else {
            parse_plain(label)
        };
        if lines.is_empty() {
            continue;
        }
        // 一个框里好几行：框按行数竖着均分
        if boxes.len() == 1 && lines.len() > 1 {
            let b = boxes[0];
            let k = lines.len() as f32;
            boxes = (0..lines.len())
                .map(|i| {
                    [
                        b[0],
                        b[1] + (b[3] - b[1]) * i as f32 / k,
                        b[2],
                        b[1] + (b[3] - b[1]) * (i + 1) as f32 / k,
                    ]
                })
                .collect();
        }
        for (i, t) in lines.into_iter().enumerate() {
            out.push(Piece {
                text: t,
                bbox: boxes.get(i).copied(),
            });
        }
    }
    out
}

/// 模型常把公式里的反斜杠只写一个（`"$\frac{1}{2}$"`）：`\f`、`\t`、`\n`、`\r`、`\b` 会被当成控制字符悄悄吃掉，
/// `\alpha`、`\sqrt` 又是不合法的转义让整段读不出来。照 LaTeX 的意思补成两个反斜杠。
fn fix_escapes(s: &str) -> String {
    let c: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len() + 16);
    let mut i = 0;
    while i < c.len() {
        if c[i] != '\\' {
            out.push(c[i]);
            i += 1;
            continue;
        }
        let next = c.get(i + 1).copied();
        let after = c.get(i + 2).copied();
        let ok = match next {
            Some('"' | '\\' | '/') => true,
            Some('u') => c.len() >= i + 6 && c[i + 2..i + 6].iter().all(char::is_ascii_hexdigit),
            // `\n` 后面紧跟字母多半是 `\nabla`、`\neq`，不是换行
            Some('b' | 'f' | 'n' | 'r' | 't') => !after.is_some_and(|a| a.is_ascii_alphabetic()),
            _ => false,
        };
        if ok {
            out.push('\\');
            if let Some(n) = next {
                out.push(n);
            }
            i += 2;
        } else {
            out.push_str("\\\\");
            i += 1;
        }
    }
    out
}

fn parse_json(text: &str, map: impl Fn([f32; 4]) -> Option<[f32; 4]>) -> Option<(Vec<Piece>, usize)> {
    let text = &fix_escapes(text);
    let a = text.find('[')?;
    let whole = text.rfind(']').and_then(|b| text.get(a..=b)).and_then(|s| serde_json::from_str::<Value>(s).ok());
    // 页面字多、回答被截在半截时：从头一项一项读，读得完整的都留下（可能断在公式里，不能找最后一个 `}`）。
    // 中间哪一项写坏了（文字里的引号没转义）就跳到下一项接着读
    let mut bad = 0;
    let arr: Vec<Value> = match whole {
        Some(Value::Array(v)) => v,
        _ => {
            let mut rest = &text[a + 1..];
            let mut v = Vec::new();
            loop {
                rest = rest.trim_start_matches(|c: char| c == ',' || c.is_whitespace());
                if rest.is_empty() || rest.starts_with(']') {
                    break v;
                }
                let mut it = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
                if let Some(Ok(x)) = it.next() {
                    v.push(x);
                    rest = &rest[it.byte_offset()..];
                    continue;
                }
                // 公式里也有花括号，要后面跟着键名的才是下一项
                let item = |i: &usize| rest[i + 1..].trim_start().starts_with('"');
                match rest.match_indices('{').map(|m| m.0).filter(|i| *i > 0).find(item) {
                    Some(i) => {
                        bad += 1;
                        rest = &rest[i..];
                    }
                    None => {
                        // 回答写完了（有收尾的方括号）才算坏了一项，没写完的是截断，另外有提示
                        bad += usize::from(rest.contains('}') && rest.trim_end().trim_end_matches('`').trim_end().ends_with(']'));
                        break v;
                    }
                }
            }
        }
    };
    let mut out = Vec::new();
    for it in &arr {
        let (t, bx) = match it {
            Value::String(s) => (s.clone(), None),
            Value::Object(o) => {
                let t = ["text", "content", "line", "words"]
                    .iter()
                    .find_map(|k| o.get(*k).and_then(Value::as_str))
                    .unwrap_or("")
                    .to_string();
                let bx = ["bbox_2d", "bbox", "box", "position", "rect"]
                    .iter()
                    .find_map(|k| o.get(*k))
                    .and_then(|b| {
                        let n: Vec<f32> = match b {
                            Value::Array(a) => a
                                .iter()
                                .flat_map(|x| {
                                    x.as_array().cloned().unwrap_or_else(|| vec![x.clone()])
                                })
                                .filter_map(|x| x.as_f64().map(|f| f as f32))
                                .collect(),
                            _ => Vec::new(),
                        };
                        match n.len() {
                            4 => Some([n[0], n[1], n[2], n[3]]),
                            8 => {
                                let xs = [n[0], n[2], n[4], n[6]];
                                let ys = [n[1], n[3], n[5], n[7]];
                                Some([
                                    xs.iter().copied().fold(f32::MAX, f32::min),
                                    ys.iter().copied().fold(f32::MAX, f32::min),
                                    xs.iter().copied().fold(f32::MIN, f32::max),
                                    ys.iter().copied().fold(f32::MIN, f32::max),
                                ])
                            }
                            _ => None,
                        }
                    });
                (t, bx)
            }
            _ => continue,
        };
        let t = t.trim().to_string();
        if !t.is_empty() {
            out.push(Piece {
                text: t,
                bbox: bx.and_then(&map),
            });
        }
    }
    (!out.is_empty()).then_some((out, bad))
}

/// 纯文本 / Markdown 逐行：去掉标题井号、列表符号，表格行把格子用空格连起来。
pub fn parse_plain(text: &str) -> Vec<String> {
    let rule = |s: &str| s.contains('-') && s.starts_with('|') && s.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '));
    // 有 `|---|` 那一行的才是表格；`|x-1|=3` 是绝对值
    let table = text.lines().any(|l| rule(l.trim()));
    text.lines()
        .filter_map(|l| {
            let mut s = l.trim();
            if s.starts_with("```") || s.is_empty() {
                return None;
            }
            if s.starts_with('|') && s.ends_with('|') && (table || s.contains("| ")) {
                if rule(s) {
                    return None;
                }
                let cells: Vec<&str> = s
                    .trim_matches('|')
                    .split('|')
                    .map(str::trim)
                    .filter(|c| !c.is_empty())
                    .collect();
                return (!cells.is_empty()).then(|| cells.join("  "));
            }
            s = s.trim_start_matches('#').trim_start();
            for p in ["- ", "* ", "> ", "• "] {
                if let Some(r) = s.strip_prefix(p) {
                    s = r;
                }
            }
            let s = s.replace("**", "");
            let s = s.trim();
            (!s.is_empty()).then(|| s.to_string())
        })
        .collect()
}

/// 把图片缩到长边不超过 `max` 再编成 JPEG，返回 base64 和发出去的大小。
pub fn encode(rgba: &[u8], w: u32, h: u32, max: u32) -> Result<(String, (u32, u32)), String> {
    let img = image::RgbaImage::from_raw(w, h, rgba.to_vec()).ok_or("图片数据不对")?;
    let img = if w.max(h) > max {
        let f = max as f32 / w.max(h) as f32;
        image::imageops::resize(
            &img,
            ((w as f32 * f).round() as u32).max(1),
            ((h as f32 * f).round() as u32).max(1),
            image::imageops::FilterType::Triangle,
        )
    } else {
        img
    };
    let (sw, sh) = img.dimensions();
    let rgb = image::DynamicImage::ImageRgba8(img).to_rgb8();
    let mut buf = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 90)
        .encode_image(&rgb)
        .map_err(|e| format!("图片编码失败：{e}"))?;
    Ok((
        base64::engine::general_purpose::STANDARD.encode(buf),
        (sw, sh),
    ))
}

fn url(cfg: &CloudCfg, tail: &str) -> String {
    format!("{}/{tail}", cfg.base_url.trim().trim_end_matches('/'))
}

/// 把服务回的错误说成人话；响应里的说明附在后面（截短，不带密钥）。
pub fn http_error(status: u16, body: &[u8], key: &str) -> String {
    let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let detail = v
        .pointer("/error/message")
        .or_else(|| v.get("message"))
        .or_else(|| v.get("error"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| String::from_utf8_lossy(body).chars().take(200).collect());
    let detail: String = detail.replace(key, "***").chars().take(200).collect();
    let head = match status {
        400 => "请求被拒绝（可能是图片太大或这个模型不支持看图）",
        401 | 403 => "密钥不对或没有权限，请到设置里检查密钥",
        402 => "账户余额不足，请到服务商那里充值，或改用免费模型",
        404 => "找不到这个模型或接口，检查服务地址和模型名（设置里的「测试连接」能列出可用模型）",
        413 => "图片太大，服务不收",
        429 => "请求太频繁或免费额度用完了，稍后再试",
        500..=599 => "服务暂时出错，稍后再试",
        _ => "服务返回了错误",
    };
    if detail.trim().is_empty() {
        format!("{head}（{status}）")
    } else {
        format!("{head}（{status}：{}）", detail.trim())
    }
}

fn auth(key: &str) -> String {
    format!("Bearer {}", key.trim())
}

/// 模型的回答。
pub struct Answer {
    pub text: String,
    pub usage: Usage,
    /// 到了长度上限被截断，后面的没给全。
    pub cut: bool,
}

/// 发一张图过去，拿回答文字和用量。`stop` 返回真就不等了。
pub fn chat(
    cfg: &CloudCfg,
    key: &str,
    jpeg_b64: &str,
    prompt: &str,
    stop: &dyn Fn() -> bool,
) -> Result<Answer, String> {
    if key.trim().is_empty() {
        return Err(crate::NO_KEY.into());
    }
    let body = json!({
        "model": cfg.model.trim(),
        "messages": [{"role": "user", "content": [
            {"type": "image_url", "image_url": {"url": format!("data:image/jpeg;base64,{jpeg_b64}")}},
            {"type": "text", "text": prompt}
        ]}],
        "temperature": 0,
        "max_tokens": 4096,
        "stream": false
    });
    let a = auth(key);
    let r = net::request_until(
        "POST",
        &url(cfg, "chat/completions"),
        &[
            ("Content-Type", "application/json"),
            ("Authorization", &a),
            ("Accept", "application/json"),
        ],
        body.to_string().into_bytes(),
        (cfg.timeout_s.clamp(1, 600) * 1000) as i32,
        stop,
    )
    .map_err(|e: NetErr| if e == NetErr::Cancelled { crate::HALTED.to_string() } else { e.to_string() })?;
    if !(200..300).contains(&r.status) {
        return Err(http_error(r.status, &r.body, key));
    }
    let v: Value = serde_json::from_slice(&r.body)
        .map_err(|_| "服务回的内容看不懂（不是 JSON），检查服务地址".to_string())?;
    let text = v
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .ok_or_else(|| http_error(r.status, &r.body, key))?
        .to_string();
    let p = v
        .pointer("/usage/prompt_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let c = v
        .pointer("/usage/completion_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Ok(Answer {
        text,
        usage: Usage {
            prompt_tokens: p,
            completion_tokens: c,
            yuan: (p as f64 * cfg.in_price + c as f64 * cfg.out_price) / 1e6,
        },
        cut: v.pointer("/choices/0/finish_reason").and_then(Value::as_str) == Some("length"),
    })
}

/// 列出服务上的模型，顺便验证密钥和地址。
pub fn list_models(cfg: &CloudCfg, key: &str) -> Result<Vec<String>, String> {
    if key.trim().is_empty() {
        return Err(crate::NO_KEY.into());
    }
    let a = auth(key);
    let r = net::request(
        "GET",
        &url(cfg, "models"),
        &[("Authorization", &a), ("Accept", "application/json")],
        &[],
        20_000,
    )
    .map_err(|e| e.to_string())?;
    if !(200..300).contains(&r.status) {
        return Err(http_error(r.status, &r.body, key));
    }
    let v: Value = serde_json::from_slice(&r.body)
        .map_err(|_| "服务回的内容看不懂（不是 JSON），检查服务地址".to_string())?;
    let mut ids: Vec<String> = v
        .get("data")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|m| m.get("id").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    ids.sort();
    Ok(ids)
}

#[cfg(test)]
mod tests {

    #[test]
    fn latex_backslashes_and_cut_answers_are_read() {
        let id = |b: [f32; 4]| Some(b);
        // 只写了一个反斜杠的公式：\f \t 不能变成控制字符，\a 不能让整段读不出
        let p = parse_json(r#"[{"text": "$\frac{a}{b} \times \alpha$", "bbox_2d": [1,2,3,4]}]"#, id).unwrap().0;
        assert_eq!(p[0].text, r"$\frac{a}{b} \times \alpha$");
        // 正经转义的照旧
        let p = parse_json(r#"[{"text": "$\\frac{1}{2}$ \"x\"\t1"}]"#, id).unwrap().0;
        assert_eq!(p[0].text, "$\\frac{1}{2}$ \"x\"\t1");
        // 回答截在半截：前面完整的几项还在
        let p = parse_json(r#"[{"text": "一", "bbox_2d": [1,2,3,4]}, {"text": "二", "bbox_2d": [1,2,3,4]}, {"text": "三", "bbox_2d": [1,"#, id).unwrap();
        assert_eq!(p.1, 0, "截断的不算写坏");
        let p = p.0;
        assert_eq!(p.iter().map(|x| x.text.as_str()).collect::<Vec<_>>(), ["一", "二"]);
        // 断在公式里：最后一个 `}` 是公式的
        let p = parse_json(r#"[{"text": "一", "bbox_2d": [1,2,3,4]}, {"text": "$\frac{a}{b} + \sqrt{c"#, id).unwrap().0;
        assert_eq!(p.iter().map(|x| x.text.as_str()).collect::<Vec<_>>(), ["一"]);
        // 中间一项写坏了：前后的都在，数得出坏了几项
        let t = r#"[{"text": "一", "bbox_2d": [1,2,3,4]}, {"text": "他说"好"，$\frac{a}{b}$", "bbox_2d": [1,2,3,4]}, {"text": "三", "bbox_2d": [1,2,3,4]}]"#;
        let (p, bad) = parse_json(t, id).unwrap();
        assert_eq!((p.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(), bad), (vec!["一", "三"], 1));
        let (p, bad) = parse_json(r#"[{"text": "一"}, {"text": "他说"好""}]"#, id).unwrap();
        assert_eq!((p.len(), bad), (1, 1));
        assert!(parse_json("图里有 [1] 处字", id).is_none());
    }

    use super::*;

    #[test]
    fn parses_three_reply_styles() {
        // DeepSeek-OCR：框是 0～999
        let t = "<|ref|>床前明月光<|/ref|><|det|>[[100, 200, 500, 260]]<|/det|>\n<|ref|>text<|/ref|><|det|>[[100, 300, 900, 500]]<|/det|>\n疑是地上霜\n举头望明月";
        let v = parse_reply(t, Coords::Rel(999.0), 999, 999, (999, 999)).0;
        assert_eq!(v.len(), 3);
        assert_eq!(
            v[0],
            Piece {
                text: "床前明月光".into(),
                bbox: Some([100.0, 200.0, 500.0, 260.0])
            }
        );
        assert_eq!(v[2].text, "举头望明月");
        assert_eq!(v[2].bbox, Some([100.0, 400.0, 900.0, 500.0]));
        // Qwen：JSON，0～1000，外面包了代码块
        let t =
            "```json\n[{\"text\":\"第一行\",\"bbox_2d\":[0,0,500,100]},{\"text\":\"第二行\"}]\n```";
        let v = parse_reply(t, Coords::Rel(1000.0), 2000, 1000, (1600, 800)).0;
        assert_eq!(v[0].bbox, Some([0.0, 0.0, 1000.0, 100.0]));
        assert_eq!(
            v[1],
            Piece {
                text: "第二行".into(),
                bbox: None
            }
        );
        // 绝对坐标按发出去的图换算
        let v = parse_reply(
            "[{\"text\":\"a\",\"bbox\":[0,0,800,400]}]",
            Coords::Abs,
            2000,
            1000,
            (1600, 800),
        )
        .0;
        assert_eq!(v[0].bbox, Some([0.0, 0.0, 1000.0, 500.0]));
        // PaddleOCR-VL：Markdown 纯文本
        let v = parse_reply(
            "# 标题\n\n- 第一条 **重点**\n| 姓名 | 分数 |\n|---|---|\n| 张三 | 90 |\n```",
            Coords::None,
            10,
            10,
            (10, 10),
        )
        .0;
        let t: Vec<&str> = v.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(t, ["标题", "第一条 重点", "姓名  分数", "张三  90"]);
        assert!(v.iter().all(|p| p.bbox.is_none()));
    }

    #[test]
    fn errors_hide_the_key() {
        let e = http_error(
            401,
            br#"{"error":{"message":"invalid key sk-secret-123"}}"#,
            "sk-secret-123",
        );
        assert!(
            e.contains("密钥不对") && !e.contains("sk-secret-123"),
            "{e}"
        );
        assert!(http_error(429, b"", "k").contains("频繁"));
        assert!(
            http_error(404, br#"{"message":"Model does not exist"}"#, "k")
                .contains("Model does not exist")
        );
    }

    #[test]
    fn absolute_values_are_not_a_table() {
        let t = |s: &str| parse_plain(s);
        assert_eq!(t("|x-1|=3\n解：|a|"), ["|x-1|=3", "解：|a|"]);
        assert_eq!(t("|x-1|"), ["|x-1|"]);
        let table = t("| 姓名 | 分数 |\n|---|---|\n| 张三 | 90 |");
        assert!(table.concat().contains("张三") && !table.concat().contains('-'), "{table:?}");
    }
}
