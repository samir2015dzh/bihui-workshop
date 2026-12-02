//! 矢量图形：画板画的单条折线（`pts`）或 SVG 导入的一组折线（`polys`），点是毫米。

use serde_json::Value;

/// 每个点是至少两个数的数组，取前两个（不是数时 `optDouble` 给 NaN）。
fn read_seg(v: Option<&Value>) -> Vec<[f64; 2]> {
    let mut out = Vec::new();
    for p in v.and_then(Value::as_array).into_iter().flatten() {
        if let Some(a) = p.as_array().filter(|a| a.len() >= 2) {
            let n = |i: usize| a[i].as_f64().unwrap_or(f64::NAN);
            out.push([n(0), n(1)]);
        }
    }
    out
}

/// `polys`（非空的）在前，`pts` 也算一条。
pub fn segs(el: &serde_json::Map<String, Value>) -> Vec<Vec<[f64; 2]>> {
    let mut out: Vec<Vec<[f64; 2]>> = Vec::new();
    for p in el.get("polys").and_then(Value::as_array).into_iter().flatten() {
        let s = read_seg(Some(p));
        if !s.is_empty() {
            out.push(s);
        }
    }
    let pts = read_seg(el.get("pts"));
    if !pts.is_empty() {
        out.push(pts);
    }
    out
}

/// `closed`（）。
pub fn closed(el: &serde_json::Map<String, Value>) -> bool {
    el.get("closed").and_then(Value::as_bool).unwrap_or(false)
}
