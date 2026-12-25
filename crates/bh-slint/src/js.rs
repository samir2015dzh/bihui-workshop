//! 读写 JSON 参数的小工具，取值规则照网页版 `numOr` / `intOr`。

use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};

/// 转成 JSON；先过一遍文本，避免 `f32` 2.9 变成 2.9000000953674316。
pub fn js<T: Serialize>(v: &T) -> Value {
    serde_json::to_string(v).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null)
}

pub fn from<T: DeserializeOwned>(v: Value) -> Result<T, String> {
    serde_json::from_value(v).map_err(|e| format!("参数格式不对：{e}"))
}

/// 整数值存成整数，和网页版的 JSON 一致（后端有些字段只收整数）。
pub fn num(x: f64) -> Value {
    if x.fract() == 0.0 && x.abs() < 9e15 {
        json!(x as i64)
    } else {
        json!(x)
    }
}

/// `parseFloat`：取开头能认出来的数。
pub fn parse_f(s: &str) -> Option<f64> {
    let t = s.trim();
    let mut end = 0;
    for (i, c) in t.char_indices() {
        if c.is_ascii_digit() || c == '.' || ((c == '-' || c == '+') && i == 0) {
            end = i + c.len_utf8();
        } else {
            break;
        }
    }
    let x: f64 = t.parse().ok().or_else(|| t[..end].parse().ok())?;
    x.is_finite().then_some(x)
}

pub fn num_or(s: &str, d: f64) -> f64 {
    parse_f(s).unwrap_or(d)
}

pub fn int_or(s: &str, d: i64) -> i64 {
    parse_f(s).map_or(d, |x| x.trunc() as i64)
}

/// 数字显示成文字，同 JS `String(x)`（最多留 6 位小数，去掉尾零）。
pub fn show(x: f64) -> String {
    let r = (x * 1e6).round() / 1e6;
    if r == 0.0 {
        "0".into()
    } else {
        format!("{r}")
    }
}

pub trait J {
    fn n(&self, k: &str, d: f64) -> f64;
    fn i(&self, k: &str, d: i64) -> i64 {
        self.n(k, d as f64).trunc() as i64
    }
    fn s(&self, k: &str) -> String;
    fn b(&self, k: &str) -> bool;
    fn list(&self, k: &str) -> Vec<Value>;
    fn strs(&self, k: &str) -> Vec<String> {
        self.list(k).iter().filter_map(|v| v.as_str().map(String::from)).collect()
    }
    fn nums(&self, k: &str) -> Vec<f64> {
        self.list(k).iter().map(|v| v.as_f64().unwrap_or(0.0)).collect()
    }
    fn put(&mut self, k: &str, v: impl Into<Value>);
    /// 把 `src` 的各项并进来（`Object.assign`）。
    fn merge(&mut self, src: Value);
}

impl J for Value {
    fn n(&self, k: &str, d: f64) -> f64 {
        match self.get(k) {
            Some(Value::Number(x)) => x.as_f64().unwrap_or(d),
            Some(Value::String(s)) => num_or(s, d),
            _ => d,
        }
    }
    fn s(&self, k: &str) -> String {
        match self.get(k) {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(x)) => x.to_string(),
            _ => String::new(),
        }
    }
    fn b(&self, k: &str) -> bool {
        match self.get(k) {
            Some(Value::Bool(b)) => *b,
            Some(Value::Number(x)) => x.as_f64() != Some(0.0),
            Some(Value::String(s)) => !s.is_empty(),
            Some(Value::Null) | None => false,
            _ => true,
        }
    }
    fn list(&self, k: &str) -> Vec<Value> {
        self.get(k).and_then(|v| v.as_array().cloned()).unwrap_or_default()
    }
    fn put(&mut self, k: &str, v: impl Into<Value>) {
        if !self.is_object() {
            *self = json!({});
        }
        self[k] = v.into();
    }
    fn merge(&mut self, src: Value) {
        if let Value::Object(m) = src {
            for (k, v) in m {
                self.put(&k, v);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_follow_web_rules() {
        assert_eq!(num_or(" 12.5mm", 0.0), 12.5);
        assert_eq!(num_or("abc", 7.0), 7.0);
        assert_eq!(int_or("-3.9", 0), -3);
        assert_eq!(num(30.0).to_string(), "30");
        assert_eq!(js(&2.9f32).to_string(), "2.9");
        assert_eq!(show(0.1 + 0.2), "0.3");
    }
}
