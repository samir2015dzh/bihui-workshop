//! 笔绘工坊的配置与模板数据模型，和 原实现存在用户目录里的 JSON 互相读写。
//!
//! - [`properties`]：`app\default.properties`。
//! - [`model`]：各配置类，字段与 Gson 的 JSON 键一一对应，默认值等于 标准 字段初值。
//! - [`template`]：表格页模板 / 自动保存（org.json 格式）。
//! - [`ConfigDir`]：配置目录 `~/.bihui-workshop/`（全局）和 `~/.bihui-workshop/<机器名>/`（按机器）。
//!
//! 读的时候按 Gson 的规则：JSON 里没有的字段保留 标准 初值（[`from_value_with`]），
//! 原始类型字段遇到 `null` 也保留初值；认不出的键进 `extra`，写回不丢。

pub mod model;
pub mod properties;
pub mod template;

use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use properties::DefaultConfig;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("读 {path} 失败：{source}")]
    Io { path: PathBuf, source: std::io::Error },
    #[error("解析 {path} 失败：{source}")]
    Json { path: PathBuf, source: serde_json::Error },
    #[error("打包或解压设置归档失败：{0}")]
    Zip(String),
}

/// Gson 式读取：以 `defaults` 为底，把 `json` 里有的键递归盖上去（`null` 只在底值也是对象/字符串/数组/null 时才盖），再转成 `T`。
pub fn from_value_with<T: Serialize + DeserializeOwned>(json: Value, defaults: T) -> Result<T, serde_json::Error> {
    fn merge_into(base: &mut Value, overlay: Value) {
        match (base, overlay) {
            (Value::Object(b), Value::Object(j)) => {
                for (k, v) in j {
                    let keep_default = v.is_null() && matches!(b.get(&k), Some(Value::Number(_) | Value::Bool(_)));
                    if keep_default {
                        continue;
                    }
                    if let Some(existing) = b.get_mut(&k) {
                        if existing.is_object() && v.is_object() {
                            merge_into(existing, v);
                            continue;
                        }
                    }
                    b.insert(k, v);
                }
            }
            (Value::Object(_), Value::Null) => {}
            (slot, other) => *slot = other,
        }
    }
    let mut base = serde_json::to_value(defaults)?;
    merge_into(&mut base, json);
    serde_json::from_value(base)
}

/// 读一个配置文件；文件不存在时返回 `Ok(None)`。
pub fn load_file<T: Serialize + DeserializeOwned>(path: &Path, defaults: T) -> Result<Option<T>, Error> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(Error::Io { path: path.into(), source }),
    };
    let v: Value = serde_json::from_str(&text).map_err(|source| Error::Json { path: path.into(), source })?;
    from_value_with(v, defaults).map(Some).map_err(|source| Error::Json { path: path.into(), source })
}

/// 写回一个配置文件（需要时自动建父目录，采用同目录临时文件 + `sync_all` + `rename` 原子替换）。仅在界面显式保存时调用，读取/测试时不写盘。
pub fn save_file<T: Serialize>(path: &Path, value: &T) -> Result<(), Error> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    let text = serde_json::to_string_pretty(value).map_err(|source| Error::Json { path: path.into(), source })?;
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => {
            std::fs::create_dir_all(p).map_err(|source| Error::Io { path: p.into(), source })?;
            p
        }
        _ => Path::new("."),
    };
    let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("config.json");
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{fname}.{}.{seq}.tmp", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(source) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(Error::Io { path: tmp, source });
    }
    if let Err(source) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(Error::Io { path: path.into(), source });
    }
    Ok(())
}

/// 单台机器的完整运行期配置（对应 `~/.bihui-workshop/<机器名>/` 下的各 JSON 文件）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineProfileConfig {
    pub machine: model::MachineData,
    pub settings: model::Settings,
    pub advanced: model::AdvancedViewData,
    pub axes: model::AxesData,
    pub fonts_set: model::FontsSetData,
    pub fonts_dialog: model::FontsDialogData,
    pub word_format: model::WordContentFormat,
    pub word_data: model::WordData,
    pub main_window: model::MainWindowData,
    pub export_set: model::ExportSetData,
    pub controller: model::MachineControllerData,
    pub grbl: model::GrblSettings,
    pub marlin: model::MarlinSettings,
    pub kat: model::MarlinSettings,
    pub ebb: model::EbbSettings,
    pub grid_templates: Vec<model::GridTemplate>,
    #[serde(default)]
    pub note_templates: Vec<model::PageInfo>,
}

impl MachineProfileConfig {
    pub fn defaults(d: &DefaultConfig, machine: model::MachineData) -> Self {
        let kind = machine.kind;
        MachineProfileConfig {
            machine,
            settings: model::Settings::defaults(d),
            advanced: model::AdvancedViewData::defaults(d),
            axes: model::AxesData::defaults(d),
            fonts_set: model::FontsSetData::defaults(d),
            fonts_dialog: model::FontsDialogData::defaults(d),
            word_format: model::WordContentFormat::defaults(d),
            word_data: model::WordData::defaults(d),
            main_window: model::MainWindowData::defaults(d),
            export_set: model::ExportSetData::defaults(d),
            controller: model::MachineControllerData::defaults(d, kind),
            grbl: model::GrblSettings::reset_defaults(d),
            marlin: model::MarlinSettings::defaults(d),
            kat: model::MarlinSettings::defaults(d),
            ebb: model::EbbSettings::defaults(d),
            grid_templates: vec![model::GridTemplate::default_preset(d)],
            note_templates: vec![model::PageInfo::default_note_paper(d)],
        }
    }
}

/// 用户配置目录管理器。默认只读，仅在显式调用 `save_*` 时落盘。
#[derive(Debug, Clone)]
pub struct ConfigDir {
    pub root: PathBuf,
}

impl ConfigDir {
    /// 用户默认配置目录（Windows/Linux 为 `~/.bihui-workshop`；macOS 为 `~/Library/Preferences/bihui-workshop`）。
    pub fn user_default() -> Option<ConfigDir> {
        if cfg!(target_os = "macos") {
            let home = std::env::var_os("HOME")?;
            return Some(ConfigDir { root: PathBuf::from(home).join("Library").join("Preferences").join("bihui-workshop") });
        }
        let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
        Some(ConfigDir { root: PathBuf::from(home).join(".bihui-workshop") })
    }

    /// 全局的机器列表（`MachineData[].json`）。
    pub fn machines(&self, d: &DefaultConfig) -> Result<Vec<model::MachineData>, Error> {
        let path = self.root.join("MachineData[].json");
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(Error::Io { path, source }),
        };
        let arr: Vec<Value> = serde_json::from_str(&text).map_err(|source| Error::Json { path: path.clone(), source })?;
        arr.into_iter()
            .map(|v| from_value_with(v, model::MachineData::defaults(d)).map_err(|source| Error::Json { path: path.clone(), source }))
            .collect()
    }

    /// 保存全局机器列表（`MachineData[].json`）。
    pub fn save_machines(&self, machines: &[model::MachineData]) -> Result<(), Error> {
        save_file(&self.root.join("MachineData[].json"), &machines)
    }

    /// 某台机器的配置目录。
    pub fn machine_dir(&self, machine_name: &str) -> PathBuf {
        self.root.join(sanitize_machine_dir_name(machine_name))
    }

    /// 读取指定机器目录下的全部配置；不存在或单个文件损坏时该项安全退回 `DefaultConfig` 默认值。
    pub fn load_machine(&self, d: &DefaultConfig, machine: model::MachineData) -> Result<MachineProfileConfig, Error> {
        fn load_or<T: Serialize + DeserializeOwned + Clone>(md: &Path, file: &str, def: T) -> T {
            load_file(&md.join(file), def.clone()).ok().flatten().unwrap_or(def)
        }
        let name = machine.name.as_deref().filter(|s| !s.is_empty()).unwrap_or("默认Grbl机器");
        let md = self.machine_dir(name);
        let kind = machine.kind;

        let grid_path = md.join("a[].json");
        let grid_templates = match std::fs::read_to_string(&grid_path) {
            Ok(t) => serde_json::from_str::<Vec<Value>>(&t)
                .ok()
                .map(|arr| {
                    let mut gt_def = model::GridTemplate::defaults(d);
                    gt_def.h = Some(model::PageInfo::defaults(d));
                    let parsed: Vec<model::GridTemplate> = arr
                        .into_iter()
                        .filter_map(|mut v| {
                            let has_h = v.get("h").is_some_and(|hv| !hv.is_null());
                            if !has_h {
                                if let Value::Object(m) = &mut v {
                                    m.remove("h");
                                }
                            }
                            let base = if has_h { gt_def.clone() } else { model::GridTemplate::defaults(d) };
                            from_value_with(v, base).ok()
                        })
                        .collect();
                    if parsed.is_empty() { vec![model::GridTemplate::default_preset(d)] } else { parsed }
                })
                .unwrap_or_else(|| vec![model::GridTemplate::default_preset(d)]),
            Err(_) => vec![model::GridTemplate::default_preset(d)],
        };

        let note_path = md.join("page_settings.json");
        let note_templates = match std::fs::read_to_string(&note_path) {
            Ok(t) => serde_json::from_str::<Vec<Value>>(&t)
                .ok()
                .map(|arr| {
                    let parsed: Vec<model::PageInfo> = arr
                        .into_iter()
                        .filter_map(|v| from_value_with(v, model::PageInfo::defaults(d)).ok())
                        .collect();
                    if parsed.is_empty() {
                        vec![model::PageInfo::default_note_paper(d)]
                    } else {
                        parsed
                    }
                })
                .unwrap_or_else(|| vec![model::PageInfo::default_note_paper(d)]),
            Err(_) => vec![model::PageInfo::default_note_paper(d)],
        };

        Ok(MachineProfileConfig {
            machine,
            settings: load_or(&md, "settings.json", model::Settings::defaults(d)),
            advanced: load_or(&md, "AdvancedViewData.json", model::AdvancedViewData::defaults(d)),
            axes: load_or(&md, "AxesData.json", model::AxesData::defaults(d)),
            fonts_set: load_or(&md, "FontsSetData.json", model::FontsSetData::defaults(d)),
            fonts_dialog: load_or(&md, "FontsDialogData.json", model::FontsDialogData::defaults(d)),
            word_format: load_or(&md, "WordContentFormat.json", model::WordContentFormat::defaults(d)),
            word_data: load_or(&md, "WordData.json", model::WordData::defaults(d)),
            main_window: load_or(&md, "MainWindowData.json", model::MainWindowData::defaults(d)),
            export_set: load_or(&md, "ExportSetData.json", model::ExportSetData::defaults(d)),
            controller: load_or(&md, "MachineControllerData.json", model::MachineControllerData::defaults(d, kind)),
            // 读不到 Grbl.json 时 newInstance 后调 `reset()`，抬笔位置 50、落笔 0；
            // 文件存在但缺字段时才是 Gson 的字段默认 0
            grbl: load_file(&md.join("Grbl.json"), model::GrblSettings::defaults(d))
                .ok()
                .flatten()
                .unwrap_or_else(|| model::GrblSettings::reset_defaults(d)),
            marlin: load_or(&md, "Marlin.json", model::MarlinSettings::defaults(d)),
            kat: load_or(&md, "K_AT.json", model::MarlinSettings::defaults(d)),
            ebb: load_or(&md, "EBB.json", model::EbbSettings::defaults(d)),
            grid_templates,
            note_templates,
        })
    }

    /// 定位默认机器（或 `preferred_name` 指定的机器）并读取其全部配置；用户目录不存在或机器表损坏时安全退回出厂默认配置。
    pub fn load_active(&self, d: &DefaultConfig, preferred_name: Option<&str>) -> Result<MachineProfileConfig, Error> {
        let list = self.machines(d).unwrap_or_default();
        let picked = preferred_name
            .and_then(|want| list.iter().find(|m| m.name.as_deref() == Some(want)).cloned())
            .or_else(|| list.iter().find(|m| m.is_default).cloned())
            .or_else(|| list.into_iter().next())
            .unwrap_or_else(|| model::MachineData {
                name: Some("默认Grbl机器".into()),
                kind: Some(model::MachineType::Grbl),
                is_default: true,
                extra: Default::default(),
            });
        self.load_machine(d, picked)
    }

    /// 将某台机器的配置保存到 `~/.bihui-workshop/<机器名>/`。
    pub fn save_machine(&self, profile: &MachineProfileConfig) -> Result<(), Error> {
        let name = profile.machine.name.as_deref().filter(|s| !s.is_empty()).unwrap_or("默认Grbl机器");
        let md = self.machine_dir(name);
        save_file(&md.join("settings.json"), &profile.settings)?;
        save_file(&md.join("AdvancedViewData.json"), &profile.advanced)?;
        save_file(&md.join("AxesData.json"), &profile.axes)?;
        save_file(&md.join("FontsSetData.json"), &profile.fonts_set)?;
        save_file(&md.join("FontsDialogData.json"), &profile.fonts_dialog)?;
        save_file(&md.join("WordContentFormat.json"), &profile.word_format)?;
        save_file(&md.join("WordData.json"), &profile.word_data)?;
        save_file(&md.join("MainWindowData.json"), &profile.main_window)?;
        save_file(&md.join("ExportSetData.json"), &profile.export_set)?;
        save_file(&md.join("MachineControllerData.json"), &profile.controller)?;
        save_file(&md.join("Grbl.json"), &profile.grbl)?;
        save_file(&md.join("Marlin.json"), &profile.marlin)?;
        save_file(&md.join("K_AT.json"), &profile.kat)?;
        save_file(&md.join("EBB.json"), &profile.ebb)?;
        save_file(&md.join("a[].json"), &profile.grid_templates)?;
        save_file(&md.join("page_settings.json"), &profile.note_templates)?;
        Ok(())
    }

    /// 仅写回当前机器目录下的单个 JSON 配置文件。
    pub fn save_machine_file<T: Serialize>(&self, machine_name: &str, filename: &str, value: &T) -> Result<(), Error> {
        let name = if machine_name.trim().is_empty() { "默认Grbl机器" } else { machine_name };
        let md = self.machine_dir(name);
        save_file(&md.join(filename), value)
    }

    /// 读取 `FilePaths.properties`。
    pub fn load_file_paths(&self) -> std::collections::HashMap<String, String> {
        let p = self.root.join("FilePaths.properties");
        let Ok(bytes) = std::fs::read(&p) else {
            return std::collections::HashMap::new();
        };
        let text: String = bytes.iter().map(|&b| b as char).collect();
        properties::parse(&text)
    }

    /// 按用途键保存目录到 `FilePaths.properties`（标准 `.properties` ISO-8859-1 + `\uXXXX` 转义格式）。
    pub fn save_file_path(&self, key: &str, dir_path: &str) -> Result<(), Error> {
        let k = key.trim();
        let v = dir_path.trim();
        if k.is_empty() || v.is_empty() {
            return Ok(());
        }
        let mut map = self.load_file_paths();
        map.insert(k.to_string(), v.to_string());
        std::fs::create_dir_all(&self.root).map_err(|source| Error::Io { path: self.root.clone(), source })?;
        let mut entries: Vec<(&String, &String)> = map.iter().collect();
        entries.sort_by(|a, b| a.0.cmp(b.0));
        let mut out = String::from("#BihuiWorkshop FilePaths\r\n");
        for (ek, ev) in entries {
            out.push_str(&escape_prop(ek, true));
            out.push('=');
            out.push_str(&escape_prop(ev, false));
            out.push_str("\r\n");
        }
        let dest = self.root.join("FilePaths.properties");
        let tmp = self.root.join(format!(".FilePaths.properties.{}.tmp", std::process::id()));
        std::fs::write(&tmp, out.as_bytes()).map_err(|source| Error::Io { path: tmp.clone(), source })?;
        if let Err(source) = std::fs::rename(&tmp, &dest) {
            let _ = std::fs::remove_file(&tmp);
            return Err(Error::Io { path: dest, source });
        }
        Ok(())
    }

    /// 允许持久化的页签配置文件白名单。
    pub const TAB_NAMES: &'static [&'static str] = &[
        "note", "word", "grid", "squiggle", "thinning", "edge",
        "line", "lines", "dot", "sketch", "svg", "dxf", "vector", "imageCommon",
        "edgeExtra",
    ];

    /// 读取指定机器下已保存的全部页签参数（`note.json`、`squiggle.json`、`line.json` 等）。
    pub fn load_tab_states(&self, machine_name: &str) -> serde_json::Map<String, Value> {
        let md = self.machine_dir(machine_name);
        let mut out = serde_json::Map::new();
        for &tab in Self::TAB_NAMES {
            let p = md.join(format!("{tab}.json"));
            if let Ok(text) = std::fs::read_to_string(&p) {
                if let Ok(val @ Value::Object(_)) = serde_json::from_str::<Value>(&text) {
                    out.insert(tab.to_string(), val);
                }
            }
        }
        out
    }

    /// 保存单个页签的参数至 `<机器名>/<tab>.json`。
    pub fn save_tab_state(&self, machine_name: &str, tab: &str, state: &Value) -> Result<(), Error> {
        let clean_tab = tab.trim();
        if !Self::TAB_NAMES.contains(&clean_tab) {
            return Ok(());
        }
        let md = self.machine_dir(machine_name);
        save_file(&md.join(format!("{clean_tab}.json")), state)
    }

    /// 导出整个软件设置目录（`~/.bihui-workshop/`）为 ZIP 归档（顶层 `.bihui-workshop/` 前缀）。
    pub fn export_zip(&self, dest_zip: &Path) -> Result<usize, Error> {
        use std::io::Write;
        use std::sync::atomic::{AtomicU64, Ordering};
        static ZIP_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

        let parent = match dest_zip.parent() {
            Some(p) if !p.as_os_str().is_empty() => {
                std::fs::create_dir_all(p).map_err(|source| Error::Io { path: p.into(), source })?;
                p
            }
            _ => Path::new("."),
        };
        let dest_canon = std::fs::canonicalize(dest_zip).ok();
        let fname = dest_zip.file_name().and_then(|n| n.to_str()).unwrap_or("settings.zip");
        let seq = ZIP_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_zip = parent.join(format!(".{fname}.{}.{seq}.tmp", std::process::id()));

        let res = (|| -> Result<usize, Error> {
            let file = std::fs::File::create(&tmp_zip).map_err(|source| Error::Io { path: tmp_zip.clone(), source })?;
            let mut zw = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            let mut count = 0usize;
            if self.root.is_dir() {
                let mut stack = vec![(self.root.clone(), 0usize)];
                while let Some((dir, depth)) = stack.pop() {
                    if depth >= 16 {
                        continue;
                    }
                    let entries = match std::fs::read_dir(&dir) {
                        Ok(rd) => rd,
                        Err(_) => continue,
                    };
                    let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
                    children.sort();
                    for path in children {
                        let cname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
                        if cname.starts_with('.') && cname.ends_with(".tmp") {
                            continue;
                        }
                        let Ok(meta) = std::fs::symlink_metadata(&path) else {
                            continue;
                        };
                        if meta.file_type().is_symlink() {
                            continue;
                        }
                        if let Some(ref dc) = dest_canon {
                            if std::fs::canonicalize(&path).ok().as_ref() == Some(dc) {
                                continue;
                            }
                        }
                        if meta.is_dir() {
                            stack.push((path, depth + 1));
                        } else if meta.is_file() {
                            if let Ok(rel) = path.strip_prefix(&self.root) {
                                let rel_slash = rel
                                    .components()
                                    .filter_map(|c| c.as_os_str().to_str())
                                    .collect::<Vec<_>>()
                                    .join("/");
                                if rel_slash.is_empty() {
                                    continue;
                                }
                                let zip_entry = format!(".bihui-workshop/{rel_slash}");
                                let bytes = std::fs::read(&path).map_err(|source| Error::Io { path: path.clone(), source })?;
                                zw.start_file(zip_entry, opts).map_err(|e| Error::Zip(e.to_string()))?;
                                zw.write_all(&bytes).map_err(|source| Error::Io { path: tmp_zip.clone(), source })?;
                                count += 1;
                            }
                        }
                    }
                }
            }
            let out_file = zw.finish().map_err(|e| Error::Zip(e.to_string()))?;
            out_file.sync_all().map_err(|source| Error::Io { path: tmp_zip.clone(), source })?;
            Ok(count)
        })();

        match res {
            Ok(count) => {
                if let Err(source) = std::fs::rename(&tmp_zip, dest_zip) {
                    let _ = std::fs::remove_file(&tmp_zip);
                    return Err(Error::Io { path: dest_zip.into(), source });
                }
                Ok(count)
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp_zip);
                Err(e)
            }
        }
    }

    /// 从软件设置 ZIP 归档解压覆盖到 `self.root`（防 Zip Slip 路径穿越、防顶层前缀剥离绕过、防符号链接逃逸与解压炸弹）。
    pub fn import_zip(&self, src_zip: &Path) -> Result<usize, Error> {
        use std::io::Read;
        const MAX_SINGLE_BYTES: usize = 32 * 1024 * 1024;
        const MAX_TOTAL_BYTES: u64 = 128 * 1024 * 1024;
        const MAX_ARCHIVE_FILES: usize = 2048;

        let file = std::fs::File::open(src_zip).map_err(|source| Error::Io { path: src_zip.into(), source })?;
        let mut za = zip::ZipArchive::new(file).map_err(|e| Error::Zip(e.to_string()))?;
        std::fs::create_dir_all(&self.root).map_err(|source| Error::Io { path: self.root.clone(), source })?;
        if std::fs::symlink_metadata(&self.root)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            return Err(Error::Zip("配置根目录不可以是符号链接".into()));
        }

        let mut count = 0usize;
        let mut total_bytes = 0u64;
        for i in 0..za.len() {
            let mut entry = za.by_index(i).map_err(|e| Error::Zip(e.to_string()))?;
            let raw_name = entry.name().to_string();
            if entry.is_dir() || entry.is_symlink() {
                continue;
            }
            if raw_name.chars().any(|c| c.is_control()) {
                return Err(Error::Zip(format!("拒绝包含控制字符的归档路径：{raw_name}")));
            }
            let normalized = raw_name.replace('\\', "/");
            if normalized.starts_with('/') {
                return Err(Error::Zip(format!("拒绝绝对归档路径：{raw_name}")));
            }
            let raw_segs: Vec<&str> = normalized.split('/').filter(|s| !s.is_empty()).collect();
            if raw_segs.is_empty() {
                continue;
            }
            if raw_segs.iter().any(|&s| s == "." || s == ".." || s.contains(':')) {
                return Err(Error::Zip(format!("拒绝不安全的归档条目路径：{raw_name}")));
            }
            let segs = if raw_segs[0].eq_ignore_ascii_case(".bihui-workshop") || raw_segs[0].eq_ignore_ascii_case("bihui-workshop") {
                &raw_segs[1..]
            } else {
                &raw_segs[..]
            };
            if segs.is_empty() {
                continue;
            }
            if count >= MAX_ARCHIVE_FILES {
                return Err(Error::Zip(format!("归档文件数量超出上限 ({MAX_ARCHIVE_FILES})")));
            }

            // 逐级创建目录并拒绝任何符号链接段
            let mut cur = self.root.clone();
            for &dir_seg in &segs[..segs.len() - 1] {
                cur.push(dir_seg);
                match std::fs::symlink_metadata(&cur) {
                    Ok(m) if m.file_type().is_symlink() => {
                        return Err(Error::Zip(format!("拒绝通过符号链接目录写入：{}", cur.display())));
                    }
                    Ok(m) if m.is_dir() => {}
                    Ok(_) => {
                        return Err(Error::Zip(format!("目标父路径已存在非目录文件：{}", cur.display())));
                    }
                    Err(_) => {
                        std::fs::create_dir(&cur).map_err(|source| Error::Io { path: cur.clone(), source })?;
                    }
                }
            }
            let dest = cur.join(segs[segs.len() - 1]);
            if let Ok(m) = std::fs::symlink_metadata(&dest) {
                if m.file_type().is_symlink() {
                    return Err(Error::Zip(format!("拒绝覆盖符号链接文件：{}", dest.display())));
                }
            }

            let mut buf = Vec::with_capacity(entry.size().min(4 * 1024 * 1024) as usize);
            entry
                .by_ref()
                .take((MAX_SINGLE_BYTES + 1) as u64)
                .read_to_end(&mut buf)
                .map_err(|source| Error::Io { path: src_zip.into(), source })?;
            if buf.len() > MAX_SINGLE_BYTES {
                return Err(Error::Zip(format!("归档单文件过大：{raw_name}")));
            }
            total_bytes = total_bytes.saturating_add(buf.len() as u64);
            if total_bytes > MAX_TOTAL_BYTES {
                return Err(Error::Zip("归档解压总体积超出 128 MiB 安全上限".into()));
            }
            std::fs::write(&dest, &buf).map_err(|source| Error::Io { path: dest, source })?;
            count += 1;
        }
        Ok(count)
    }
}

fn sanitize_machine_dir_name(raw: &str) -> String {
    let mut s: String = raw
        .trim()
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    while s.ends_with('.') || s.ends_with(' ') {
        s.pop();
    }
    if s.is_empty() || s == "." || s == ".." {
        return "默认Grbl机器".into();
    }
    let stem = s.split('.').next().unwrap_or(&s).to_ascii_uppercase();
    let is_reserved = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
            | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    );
    if is_reserved {
        s.push('_');
    }
    s
}

/// 按标准 `.properties` 规则转义键与值（ASCII + `\uXXXX`）。
fn escape_prop(s: &str, is_key: bool) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for (idx, c) in s.chars().enumerate() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\x0c' => out.push_str("\\f"),
            '=' | ':' | '#' | '!' => {
                out.push('\\');
                out.push(c);
            }
            ' ' if is_key || idx == 0 => out.push_str("\\ "),
            c if (0x20..=0x7E).contains(&(c as u32)) => out.push(c),
            c => {
                let mut buf = [0u16; 2];
                for u in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{u:04x}"));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod round5_tests {
    use super::*;
    use crate::model::{MachineData, MachineType};

    #[test]
    fn save_machine_file_only_touches_target_and_file_paths_roundtrip() {
        let tmp = std::env::temp_dir().join(format!("bh_cfg_r5_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let dir = ConfigDir { root: tmp.clone() };
        let d = DefaultConfig::default();
        let m = MachineData {
            name: Some("测试机".into()),
            kind: Some(MachineType::Grbl),
            is_default: true,
            extra: Default::default(),
        };
        let mut prof = MachineProfileConfig::defaults(&d, m.clone());
        prof.settings.feed_rate = 1800;
        dir.save_machine(&prof).unwrap();

        // 只单独保存 MachineControllerData.json，不应把内存中尚未落盘的 settings.json 改写
        prof.settings.feed_rate = 9999;
        prof.controller.baud = Some("250000".into());
        dir.save_machine_file("测试机", "MachineControllerData.json", &prof.controller).unwrap();
        let reloaded = dir.load_machine(&d, m).unwrap();
        assert_eq!(reloaded.settings.feed_rate, 1800, "单文件保存不得顺带持久化未落盘的 settings.json");
        assert_eq!(reloaded.controller.baud.as_deref(), Some("250000"));

        // FilePaths.properties 双向兼容含盘符、反斜杠与中文目录的路径
        dir.save_file_path("template", r"C:\example\templates\a=b").unwrap();
        dir.save_file_path("svg", r"C:\example\export\测试 SVG").unwrap();
        let paths = dir.load_file_paths();
        assert_eq!(paths.get("template").map(String::as_str), Some(r"C:\example\templates\a=b"));
        assert_eq!(paths.get("svg").map(String::as_str), Some(r"C:\example\export\测试 SVG"));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
