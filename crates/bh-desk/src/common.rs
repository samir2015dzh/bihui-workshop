//! 几台机器共用的设置：文字识别（`ocr`）和线稿预设（`lineart`），存在配置目录的 `CommonData.json`。
//!
//! 这两样和用哪台写字机没关系。以前跟着机器存在各自的 `settings.json` 里，换台机器就要重填；
//! 头一次读的时候从那里搬过来：文字识别用当前机器的，线稿预设把各台机器的并在一起。旧的那份留着不动。

use crate::{AppInner, SharedState};
use bh_config::COMMON_FILE;
use serde_json::{json, Map, Value};
use std::path::PathBuf;

pub const OCR: &str = "ocr";
pub const LINEART: &str = "lineart";

fn path(i: &AppInner) -> Option<PathBuf> {
    Some(i.config_dir.as_ref()?.root.join(COMMON_FILE))
}

/// 文件坏了会先留一份 `.bad`，当作没有；被占着读不出来是错误，不能当成空的再写回去。
fn read(p: &std::path::Path) -> Result<Map<String, Value>, String> {
    use bh_config::Error;
    match bh_config::load_file_or_backup::<Value>(p, json!({})) {
        Ok(Some(Value::Object(m))) => Ok(m),
        Err(e @ Error::Io { .. }) if !matches!(&e, Error::Io { source, .. } if source.kind() == std::io::ErrorKind::InvalidData) => {
            Err(format!("共用设置读不出来：{e}"))
        }
        _ => Ok(Map::new()),
    }
}

/// 各台机器 `settings.json` 里的 `key` 这一项：（机器名，内容），当前机器排第一个。
pub(crate) fn from_machines(i: &AppInner, key: &str) -> Vec<(String, Value)> {
    let cur = i.profile.machine.name.clone().unwrap_or_default();
    let mut out: Vec<_> = i.profile.settings.extra.get(key).map(|v| (cur.clone(), v.clone())).into_iter().collect();
    for n in i.machines.iter().filter_map(|m| m.name.as_deref()).filter(|n| *n != cur) {
        let Some(dir) = i.config_dir.as_ref().map(|c| c.machine_dir(n)) else { continue };
        let v = std::fs::read(dir.join("settings.json")).ok().and_then(|b| serde_json::from_slice::<Value>(b.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&b)).ok());
        if let Some(v) = v.as_ref().and_then(|v| v.get(key)) {
            out.push((n.to_string(), v.clone()));
        }
    }
    out.retain(|x| !x.1.is_null());
    out
}

/// 把 `more` 里的线稿预设并进 `to`：一样的不重复加；重名但参数不同的，名字后面注明是哪台机器的。
fn merge_presets(to: &mut Value, more: &Value, from: &str) {
    if !to.is_object() {
        *to = json!({});
    }
    let list = to.as_object_mut().unwrap().entry("presets").or_insert_with(|| json!([]));
    let Some(list) = list.as_array_mut() else { return };
    for p in more["presets"].as_array().into_iter().flatten() {
        let Some(name) = p[0].as_str() else { continue };
        if list.iter().any(|x| x[1] == p[1] && x[0].as_str().is_some_and(|n| n.starts_with(name))) {
            continue;
        }
        let used = |n: &str| list.iter().any(|x| x[0] == n);
        let mut n = name.to_string();
        let mut k = 1;
        while used(&n) {
            n = if k == 1 { format!("{name}（{from}）") } else { format!("{name}（{from} {k}）") };
            k += 1;
        }
        list.push(json!([n, p[1]]));
    }
}

fn gather(i: &AppInner, key: &str) -> Value {
    let mut l = from_machines(i, key).into_iter();
    let Some((_, mut v)) = l.next() else { return Value::Null };
    if key == LINEART {
        l.for_each(|(name, x)| merge_presets(&mut v, &x, &name));
    }
    v
}

/// 读一项；还没有过是 `None`。没有配置目录时（测试）放在当前机器的设置里。
pub fn get(state: &SharedState, key: &str) -> Result<Option<Value>, String> {
    let i = state.inner.lock().map_err(|_| "状态锁异常")?;
    let Some(p) = path(&i) else { return Ok(i.profile.settings.extra.get(key).cloned()) };
    let mut all = read(&p)?;
    if !all.contains_key(key) {
        // 哪台机器都没有也记一个空的，下次不用再翻一遍
        all.insert(key.into(), gather(&i, key));
        let _ = bh_config::save_file(&p, &all);
    }
    Ok(all.remove(key).filter(|v| !v.is_null()))
}

/// 改一项，马上写盘。
pub fn put(state: &SharedState, key: &str, v: Value) -> Result<(), String> {
    let mut i = state.inner.lock().map_err(|_| "状态锁异常")?;
    let Some(p) = path(&i) else {
        i.profile.settings.extra.insert(key.into(), v);
        return Ok(());
    };
    let mut all = read(&p)?;
    all.insert(key.into(), v);
    bh_config::save_file(&p, &all).map_err(|e| e.to_string())
}

/// 导入了老版本导出的设置包（里面没有 [`COMMON_FILE`]，这两项还在当前机器的 `settings.json` 里）：
/// 文字识别换成包里的，线稿预设并进来。`i.profile` 已经是导入以后的。
pub(crate) fn adopt_old_package(i: &AppInner, names: &[String]) -> Result<(), String> {
    let Some((cd, p)) = i.config_dir.as_ref().zip(path(i)) else { return Ok(()) };
    let mine = cd.machine_dir(i.profile.machine.name.as_deref().unwrap_or("")).file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let has = |f: &str| names.iter().any(|n| n.eq_ignore_ascii_case(f));
    if has(COMMON_FILE) || !names.iter().any(|n| n.to_lowercase() == format!("{mine}/settings.json")) {
        return Ok(());
    }
    let mut all = read(&p)?;
    let extra = &i.profile.settings.extra;
    if let Some(v) = extra.get(OCR).filter(|v| !v.is_null()) {
        all.insert(OCR.into(), v.clone());
    }
    if let Some(v) = extra.get(LINEART).filter(|v| !v.is_null()) {
        merge_presets(all.entry(LINEART).or_insert(Value::Null), v, "导入");
    }
    if all.is_empty() {
        return Ok(());
    }
    bh_config::save_file(&p, &all).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{kit, Kit};
    use bh_config::model::{MachineData, MachineType};
    use bh_config::ConfigDir;

    /// 两台机器，各有各的设置；`cur` 是当前机器内存里的那份。
    fn two(tag: &str, cur: Value, other: Value) -> (Kit, PathBuf) {
        let k = kit(tag, MachineType::Grbl);
        let root = k.dir.join("cfg");
        let cd = ConfigDir { root: root.clone() };
        {
            let mut i = k.state.inner.lock().unwrap();
            let b = MachineData { name: Some("乙".into()), ..i.profile.machine.clone() };
            i.machines = vec![i.profile.machine.clone(), b];
            std::fs::create_dir_all(cd.machine_dir("乙")).unwrap();
            std::fs::write(cd.machine_dir("乙").join("settings.json"), other.to_string()).unwrap();
            for (k, v) in cur.as_object().unwrap() {
                i.profile.settings.extra.insert(k.clone(), v.clone());
            }
            i.config_dir = Some(cd);
        }
        (k, root)
    }

    #[test]
    fn moved_from_machines_once_then_shared() {
        let cur = json!({"ocr": {"budgetYuan": 5}, "lineart": {"presets": [["人像", {"a": 1}], ["建筑", {"a": 2}]]}});
        let other = json!({"ocr": {"budgetYuan": 9}, "lineart": {"presets": [["人像", {"a": 7}], ["建筑", {"a": 2}], ["猫", {"a": 3}]]}});
        let (k, root) = two("common_move", cur, other);
        assert_eq!(get(&k.state, OCR).unwrap().unwrap()["budgetYuan"], 5);
        let v = get(&k.state, LINEART).unwrap().unwrap();
        assert_eq!(v["presets"], json!([["人像", {"a": 1}], ["建筑", {"a": 2}], ["人像（乙）", {"a": 7}], ["猫", {"a": 3}]]));
        // 改了以后换到乙：还是共用的这份，不再看乙自己的
        put(&k.state, OCR, json!({"budgetYuan": 20})).unwrap();
        {
            let mut i = k.state.inner.lock().unwrap();
            i.profile.machine.name = Some("乙".into());
            i.profile.settings.extra.insert("ocr".into(), json!({"budgetYuan": 9}));
        }
        assert_eq!(get(&k.state, OCR).unwrap().unwrap()["budgetYuan"], 20);
        assert_eq!(get(&k.state, LINEART).unwrap().unwrap(), v);
        // 坏了：留一份 .bad，重新从机器设置里搬，不报错
        std::fs::write(root.join(COMMON_FILE), "{坏").unwrap();
        assert_eq!(get(&k.state, OCR).unwrap().unwrap()["budgetYuan"], 9);
        assert!(root.join(format!("{COMMON_FILE}.bad")).is_file());
    }

    /// 新包带着共用设置，照包里的；老包里没有，从包里那台机器的设置搬。
    #[test]
    fn importing_old_and_new_packages() {
        let (k, root) = two("common_import", json!({}), json!({}));
        let name = k.state.inner.lock().unwrap().profile.machine.name.clone().unwrap();
        let base = json!({"presets": [["人像", {"a": 1}]]});
        put(&k.state, OCR, json!({"budgetYuan": 1})).unwrap();
        put(&k.state, LINEART, base).unwrap();
        let pack = |tag: &str, common: Option<Value>| {
            let cd = ConfigDir { root: k.dir.join(tag) };
            let m = cd.machine_dir(&name);
            std::fs::create_dir_all(&m).unwrap();
            let list = vec![k.state.inner.lock().unwrap().profile.machine.clone()];
            bh_config::save_file(&cd.root.join("MachineData[].json"), &list).unwrap();
            let s = json!({"ocr": {"budgetYuan": 7}, "lineart": {"presets": [["猫", {"a": 3}]]}});
            std::fs::write(m.join("settings.json"), s.to_string()).unwrap();
            if let Some(c) = common {
                std::fs::write(cd.root.join(COMMON_FILE), c.to_string()).unwrap();
            }
            let zip = k.dir.join(format!("{tag}.zip"));
            cd.export_zip(&zip).unwrap();
            crate::commands_ext::import_settings_zip(&k.state, zip.display().to_string()).unwrap();
        };
        pack("old", None);
        assert_eq!(get(&k.state, OCR).unwrap().unwrap()["budgetYuan"], 7);
        assert_eq!(get(&k.state, LINEART).unwrap().unwrap()["presets"], json!([["人像", {"a": 1}], ["猫", {"a": 3}]]));
        pack("new", Some(json!({"ocr": {"budgetYuan": 3}})));
        assert_eq!(get(&k.state, OCR).unwrap().unwrap()["budgetYuan"], 3);
        assert!(root.join(COMMON_FILE).is_file());

        // 还没用过线稿就导入老包：本机两台机器里存的预设都还在
        let (k2, _) = two("common_first", json!({"lineart": {"presets": [["我的", {"a": 5}]]}}), json!({"lineart": {"presets": [["乙的", {"a": 6}]]}}));
        crate::commands_ext::import_settings_zip(&k2.state, k.dir.join("old.zip").display().to_string()).unwrap();
        let v = get(&k2.state, LINEART).unwrap().unwrap()["presets"].to_string();
        assert!(["我的", "乙的", "猫"].iter().all(|n| v.contains(n)), "{v}");
    }
}
