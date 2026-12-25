//! 笔绘工坊的配置与模板数据模型，和原实现存在用户目录里的 JSON 互相读写。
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
    match T::deserialize(&base) {
        Ok(v) => Ok(v),
        // 别的程序（或手改）把整数字段写成了 `1500.0`：serde 不让小数进整数字段，整份就会读失败回落默认。
        // 把「其实是整数」的小数换成整数再试一次（小数字段收整数没问题），还不行就报第一次的错
        Err(e) => {
            if whole_floats_to_ints(&mut base) {
                T::deserialize(&base).map_err(|_| e)
            } else {
                Err(e)
            }
        }
    }
}

/// 把 JSON 里小数部分为 0 的数（如 `1500.0`）就地换成整数；返回有没有换过。
fn whole_floats_to_ints(v: &mut Value) -> bool {
    match v {
        Value::Number(n) if !n.is_i64() && !n.is_u64() => match n.as_f64() {
            // 2^53 以内的整数值小数换成整数不丢精度
            Some(f) if f.is_finite() && f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_992.0 => {
                *v = Value::from(f as i64);
                true
            }
            _ => false,
        },
        Value::Array(a) => a.iter_mut().fold(false, |acc, x| whole_floats_to_ints(x) | acc),
        Value::Object(o) => o.values_mut().fold(false, |acc, x| whole_floats_to_ints(x) | acc),
        _ => false,
    }
}

/// 去掉文本开头的 UTF-8 BOM（记事本另存为 UTF-8 会加上，serde_json 不认，整份就读失败了）。
pub fn strip_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

/// 把配置文件的字节变成文本：开头的 UTF-8 BOM 去掉；不是 UTF-8 时再按 GBK 试一次
/// （老版本或别的工具用记事本「ANSI」另存过的中文配置就是 GBK，直接按 UTF-8 读会整份失败、回落默认值）。
/// 两种都解不了返回 `None`。
pub fn decode_text(bytes: &[u8]) -> Option<String> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    if let Ok(s) = std::str::from_utf8(bytes) {
        return Some(s.to_string());
    }
    encoding_rs::GBK
        .decode_without_bom_handling_and_without_replacement(bytes)
        .map(|s| s.into_owned())
}

/// 读配置时碰到的问题，留给界面告诉用户（见 [`take_read_problems`]）。
#[derive(Debug, Clone, PartialEq)]
pub enum ReadProblem {
    /// 内容坏了，先用默认值；原文件另存了一份（没存成是 `None`）。
    Bad { path: PathBuf, backup: Option<PathBuf> },
    /// 一直读不出来（被别的程序占着、没有权限）。
    Unreadable { path: PathBuf },
}

static PROBLEMS: std::sync::Mutex<Vec<ReadProblem>> = std::sync::Mutex::new(Vec::new());
/// 读不出来的那些文件（或没读全的机器目录）：原来的内容没人见过，读到过一次之前不许写，免得拿默认值盖掉。
static UNREAD: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

fn note_problem(p: ReadProblem) {
    let mut l = PROBLEMS.lock().unwrap_or_else(|e| e.into_inner());
    if !l.contains(&p) {
        l.push(p);
    }
}

/// 取走 `root` 目录下到现在为止碰到的问题。
pub fn take_read_problems(root: &Path) -> Vec<ReadProblem> {
    let mut l = PROBLEMS.lock().unwrap_or_else(|e| e.into_inner());
    let (mine, rest) = l.drain(..).partition(|p| match p {
        ReadProblem::Bad { path, .. } | ReadProblem::Unreadable { path } => path.starts_with(root),
    });
    *l = rest;
    mine
}

/// 读文件；被占着的话（杀毒软件、同步盘正在扫）过一会儿再试几次。
fn read_patiently(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut left = 5;
    loop {
        match std::fs::read(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound && left > 0 => {
                left -= 1;
                std::thread::sleep(std::time::Duration::from_millis(80));
            }
            r => return r,
        }
    }
}

/// 读一个配置文本文件：不存在返回 `Ok(None)`；编码认不出按 `InvalidData` 读失败算（调用方会备份成 `.bad`）。
fn read_config_text(path: &Path) -> std::io::Result<Option<String>> {
    let r = read_patiently(path);
    {
        let mut un = UNREAD.lock().unwrap_or_else(|e| e.into_inner());
        un.retain(|p| p != path);
        if r.as_ref().is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound) {
            un.push(path.into());
            note_problem(ReadProblem::Unreadable { path: path.into() });
        }
    }
    let bytes = match r {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    decode_text(&bytes)
        .map(Some)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "文件既不是 UTF-8 也不是 GBK 编码的文本"))
}

static BAD_BACKUP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// 关掉 / 打开「读坏的配置文件先备份成 `.bad`」（默认开）。只给读用户真实目录的测试用，免得测试往用户目录里写东西。
#[doc(hidden)]
pub fn set_bad_backup(enabled: bool) {
    BAD_BACKUP.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

/// 读坏了的配置文件先原样留一份 `<文件名>.bad`：读失败会回落默认值，下次保存就把原文件盖掉了，
/// 留一份用户的设置还找得回来。同样内容已经备份过就不再写；旧备份内容不同就另起 `.bad1`…`.bad9`，都占满了覆盖最后那份。
/// 返回备份文件路径（没备份成返回 `None`）。
pub fn backup_bad(path: &Path) -> Option<PathBuf> {
    if !BAD_BACKUP.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let backup = write_bad(path, &bytes);
    note_problem(ReadProblem::Bad { path: path.into(), backup: backup.clone() });
    backup
}

fn write_bad(path: &Path, bytes: &[u8]) -> Option<PathBuf> {
    let fname = path.file_name()?.to_str()?.to_string();
    let mut last = None;
    for i in 0..10 {
        let cand = path.with_file_name(if i == 0 { format!("{fname}.bad") } else { format!("{fname}.bad{i}") });
        match std::fs::read(&cand) {
            Ok(old) if old == bytes => return Some(cand),
            Ok(_) => last = Some(cand),
            Err(_) => return std::fs::write(&cand, bytes).ok().map(|_| cand),
        }
    }
    let cand = last?;
    std::fs::write(&cand, bytes).ok().map(|_| cand)
}

/// 读一个配置文件；文件不存在时返回 `Ok(None)`。开头的 UTF-8 BOM 会去掉，GBK 编码的也认（见 [`decode_text`]）。
pub fn load_file<T: Serialize + DeserializeOwned>(path: &Path, defaults: T) -> Result<Option<T>, Error> {
    let text = match read_config_text(path) {
        Ok(Some(t)) => t,
        Ok(None) => return Ok(None),
        Err(source) => return Err(Error::Io { path: path.into(), source }),
    };
    let v: Value = serde_json::from_str(strip_bom(&text)).map_err(|source| Error::Json { path: path.into(), source })?;
    from_value_with(v, defaults).map(Some).map_err(|source| Error::Json { path: path.into(), source })
}

/// 同 [`load_file`]，但读失败（不是合法 JSON、字段类型不对、编码认不出、读的时候出错）时先 [`backup_bad`] 再返回错误。
///
/// 不光 JSON 错误要备份：调用方读失败都会回落默认值，下次保存就把原文件盖掉了。
/// 文件真读不出来（被别的程序锁着）时 `backup_bad` 也读不出，什么都不写，没有坏处。
pub fn load_file_or_backup<T: Serialize + DeserializeOwned>(path: &Path, defaults: T) -> Result<Option<T>, Error> {
    let r = load_file(path, defaults);
    if r.is_err() {
        backup_bad(path);
    }
    r
}

/// 写回一个配置文件（需要时自动建父目录，采用同目录临时文件 + `sync_all` + `rename` 原子替换）。仅在界面显式保存时调用，读取/测试时不写盘。
pub fn save_file<T: Serialize>(path: &Path, value: &T) -> Result<(), Error> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    if UNREAD.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|p| path.starts_with(p)) {
        let source = std::io::Error::other("这个文件之前一直读不出来，怕盖掉里面原来的设置，没有保存。请重新打开程序");
        return Err(Error::Io { path: path.into(), source });
    }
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

/// 配置目录下放加密密钥的子目录；导出、导入设置都跳过它。
pub const SECRET_DIR: &str = "secret";
/// 配置目录下的断点续写目录（`job.gcode`、`job.json`）。
pub const RESUME_DIR: &str = "断点续写";
/// 配置目录下书写队列存 G-code 的目录。
pub const PAGE_CACHE_DIR: &str = "缓存的页面";
/// 配置目录下的书写队列缓存。
pub const QUEUE_CACHE_FILE: &str = "KAT_files_chache.json";

/// 几台机器共用的设置（文字识别、线稿预设）。跟着设置包导出、导入。
pub const COMMON_FILE: &str = "CommonData.json";

/// 配置根目录下程序自己占用的名字。机器目录也直接建在根目录下，机器起了这些名字就和它们撞在一起：
/// 删机器会把密钥、断点删掉，清缓存会把机器配置删掉，所以机器目录名遇到它们要加后缀。
const RESERVED_ROOT_NAMES: &[&str] = &[
    SECRET_DIR,
    RESUME_DIR,
    PAGE_CACHE_DIR,
    QUEUE_CACHE_FILE,
    COMMON_FILE,
    "MachineData[].json",
    "FilePaths.properties",
    "SlintView.json",
    "公式模板.json",
];

/// 导入软件设置之前，原来的设置存在这个目录里；不导出，也不从包里导入。
pub const SETTINGS_BACKUP_DIR: &str = "设置备份";

/// 根目录下这一项是不是书写时的缓存（断点续写、队列缓存）：只对这台电脑这一次书写有用，
/// 动辄几十 MB，打进设置包会让包大到导不回来，导到别的电脑上还会冒出一个莫名其妙的「断点续写」。
fn is_runtime_cache_top(name: &str) -> bool {
    [RESUME_DIR, PAGE_CACHE_DIR, QUEUE_CACHE_FILE, SETTINGS_BACKUP_DIR].iter().any(|r| name.eq_ignore_ascii_case(r))
}

/// 是不是读坏时留的备份 `*.bad`、`*.bad1`…`*.bad9`（见 [`backup_bad`]）：留着给人找回设置用，不跟着设置走。
fn is_bad_backup_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let stem = match lower.strip_suffix(|c: char| ('1'..='9').contains(&c)) {
        Some(s) => s,
        None => &lower,
    };
    stem.ends_with(".bad") && stem.len() > ".bad".len()
}

/// 配置目录。默认只读，只有显式调 `save_*` 时才落盘。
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
    ///
    /// 一条记录坏了只跳过那一条（以前整张表读失败，启动时拿到空列表，下次保存就把机器表写没了）；
    /// 有坏条目或整份读不了时先把原文件备份成 `MachineData[].json.bad`。整份不是 JSON 数组时仍返回错误。
    pub fn machines(&self, d: &DefaultConfig) -> Result<Vec<model::MachineData>, Error> {
        let path = self.root.join("MachineData[].json");
        let text = match read_config_text(&path) {
            Ok(Some(t)) => t,
            Ok(None) => return Ok(Vec::new()),
            Err(source) => {
                // 编码认不出或读的时候出错：调用方会当成空表，下次保存就把机器表写没了，先留一份
                backup_bad(&path);
                return Err(Error::Io { path, source });
            }
        };
        let arr: Vec<Value> = match serde_json::from_str(strip_bom(&text)) {
            Ok(a) => a,
            Err(source) => {
                backup_bad(&path);
                return Err(Error::Json { path, source });
            }
        };
        let mut out = Vec::with_capacity(arr.len());
        let mut bad = false;
        for v in arr {
            // 不是对象的条目（null、数字……）按坏条目算：并到默认值上会变出一台没名字的机器
            match v.is_object().then(|| from_value_with(v, model::MachineData::defaults(d)).ok()).flatten() {
                Some(m) => out.push(m),
                None => bad = true,
            }
        }
        if bad {
            backup_bad(&path);
        }
        Ok(out)
    }

    /// 保存全局机器列表（`MachineData[].json`）。
    pub fn save_machines(&self, machines: &[model::MachineData]) -> Result<(), Error> {
        save_file(&self.root.join("MachineData[].json"), &machines)
    }

    /// 某台机器的配置目录（原实现用当前选中机器的 `name`；过滤路径分隔符与 Windows 保留设备名如 `COM3`）。
    ///
    /// 注意 Windows 上目录名不分大小写：`Grbl` 和 `grbl` 是同一个目录，判断两台机器是不是共用目录用 [`same_machine_dir`]。
    pub fn machine_dir(&self, machine_name: &str) -> PathBuf {
        self.root.join(sanitize_machine_dir_name(machine_name))
    }

    /// 读取指定机器目录下的全部配置；不存在或单个文件损坏时该项安全退回 `DefaultConfig` 默认值。
    /// 有文件一直读不出来（被占着）时返回错误，不拿默认值顶替。
    pub fn load_machine(&self, d: &DefaultConfig, machine: model::MachineData) -> Result<MachineProfileConfig, Error> {
        let md = self.machine_dir(machine.name.as_deref().filter(|s| !s.is_empty()).unwrap_or("默认Grbl机器"));
        let r = self.read_machine(d, machine);
        let mut un = UNREAD.lock().unwrap_or_else(|e| e.into_inner());
        un.retain(|p| *p != md);
        if r.is_err() {
            un.push(md);
        }
        r
    }

    fn read_machine(&self, d: &DefaultConfig, machine: model::MachineData) -> Result<MachineProfileConfig, Error> {
        // 单个文件坏了回落默认值，回落前先备份成 `.bad`（下次保存会把它盖成默认值）
        fn load_opt<T: Serialize + DeserializeOwned>(md: &Path, file: &str, def: T) -> Result<Option<T>, Error> {
            match load_file_or_backup(&md.join(file), def) {
                Err(Error::Io { path, source }) if source.kind() != std::io::ErrorKind::InvalidData => Err(Error::Io { path, source }),
                r => Ok(r.ok().flatten()),
            }
        }
        fn load_or<T: Serialize + DeserializeOwned + Clone>(md: &Path, file: &str, def: T) -> Result<T, Error> {
            Ok(load_opt(md, file, def.clone())?.unwrap_or(def))
        }
        fn read_list(path: &Path) -> Result<Option<Vec<Value>>, Error> {
            let t = match read_config_text(path) {
                Ok(Some(t)) => t,
                Ok(None) => return Ok(None),
                Err(source) if source.kind() != std::io::ErrorKind::InvalidData => return Err(Error::Io { path: path.into(), source }),
                Err(_) => {
                    backup_bad(path);
                    return Ok(None);
                }
            };
            let r = serde_json::from_str::<Vec<Value>>(strip_bom(&t)).ok();
            if r.is_none() {
                backup_bad(path);
            }
            Ok(r)
        }
        let name = machine.name.as_deref().filter(|s| !s.is_empty()).unwrap_or("默认Grbl机器");
        let md = self.machine_dir(name);
        let kind = machine.kind;

        // 列表里单条坏了只丢那一条，但丢了就先把原文件备份成 `.bad`：下次保存会把剩下的写回去，坏的那条就没了。
        // 不是对象的条目（null、数字、字符串）也算坏条目：null 并到默认值上会凭空多出一个默认模板
        let grid_path = md.join("a[].json");
        let grid_templates = read_list(&grid_path)?
            .map(|arr| {
                let mut gt_def = model::GridTemplate::defaults(d);
                gt_def.h = Some(model::PageInfo::defaults(d));
                let total = arr.len();
                let parsed: Vec<model::GridTemplate> = arr
                    .into_iter()
                    .filter(Value::is_object)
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
                if parsed.len() < total {
                    backup_bad(&grid_path);
                }
                if parsed.is_empty() { vec![model::GridTemplate::default_preset(d)] } else { parsed }
            })
            .unwrap_or_else(|| vec![model::GridTemplate::default_preset(d)]);

        let note_path = md.join("page_settings.json");
        let note_templates = read_list(&note_path)?
            .map(|arr| {
                let total = arr.len();
                let parsed: Vec<model::PageInfo> = arr
                    .into_iter()
                    .filter(Value::is_object)
                    .filter_map(|v| from_value_with(v, model::PageInfo::defaults(d)).ok())
                    .collect();
                if parsed.len() < total {
                    backup_bad(&note_path);
                }
                if parsed.is_empty() {
                    vec![model::PageInfo::default_note_paper(d)]
                } else {
                    parsed
                }
            })
            .unwrap_or_else(|| vec![model::PageInfo::default_note_paper(d)]);

        Ok(MachineProfileConfig {
            machine,
            settings: load_or(&md, "settings.json", model::Settings::defaults(d))?,
            advanced: load_or(&md, "AdvancedViewData.json", model::AdvancedViewData::defaults(d))?,
            axes: load_or(&md, "AxesData.json", model::AxesData::defaults(d))?,
            fonts_set: load_or(&md, "FontsSetData.json", model::FontsSetData::defaults(d))?,
            fonts_dialog: load_or(&md, "FontsDialogData.json", model::FontsDialogData::defaults(d))?,
            word_format: load_or(&md, "WordContentFormat.json", model::WordContentFormat::defaults(d))?,
            word_data: load_or(&md, "WordData.json", model::WordData::defaults(d))?,
            main_window: load_or(&md, "MainWindowData.json", model::MainWindowData::defaults(d))?,
            export_set: load_or(&md, "ExportSetData.json", model::ExportSetData::defaults(d))?,
            controller: load_or(&md, "MachineControllerData.json", model::MachineControllerData::defaults(d, kind))?,
            // 读不到 Grbl.json 时 newInstance 后调 `reset()`，抬笔位置 50、落笔 0；
            // 文件存在但缺字段时才是 Gson 的字段默认 0
            grbl: load_opt(&md, "Grbl.json", model::GrblSettings::defaults(d))?.unwrap_or_else(|| model::GrblSettings::reset_defaults(d)),
            marlin: load_or(&md, "Marlin.json", model::MarlinSettings::defaults(d))?,
            kat: load_or(&md, "K_AT.json", model::MarlinSettings::defaults(d))?,
            ebb: load_or(&md, "EBB.json", model::EbbSettings::defaults(d))?,
            grid_templates,
            note_templates,
        })
    }

    /// 定位默认机器（或 `preferred_name` 指定的机器）并读取其全部配置；用户目录不存在或机器表损坏时安全退回出厂默认配置。
    pub fn load_active(&self, d: &DefaultConfig, preferred_name: Option<&str>) -> Result<MachineProfileConfig, Error> {
        let list = self.machines(d).unwrap_or_default();
        // 名字先精确找；找不到再按目录找（只差大小写的名字落在同一个目录里，读出来就是那份配置）
        let picked = preferred_name
            .and_then(|want| {
                list.iter()
                    .find(|m| m.name.as_deref() == Some(want))
                    .or_else(|| list.iter().find(|m| same_machine_dir(m.name.as_deref().unwrap_or(""), want)))
                    .cloned()
            })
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
        use std::sync::atomic::{AtomicU64, Ordering};
        // 先读后写：两个线程同时记路径时，不加锁会互相把对方刚记的那条盖掉；临时文件名也要带序号，免得同进程两次写同一个临时文件
        static FILE_PATHS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        static FP_TMP_SEQ: AtomicU64 = AtomicU64::new(0);
        let _guard = FILE_PATHS_LOCK.lock().unwrap_or_else(|p| p.into_inner());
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
        let seq = FP_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = self.root.join(format!(".FilePaths.properties.{}.{seq}.tmp", std::process::id()));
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
            if let Ok(Some(text)) = read_config_text(&p) {
                match serde_json::from_str::<Value>(strip_bom(&text)) {
                    Ok(val @ Value::Object(_)) => {
                        out.insert(tab.to_string(), val);
                    }
                    // 坏了的下次一存就被盖掉，先留一份
                    _ => {
                        backup_bad(&p);
                    }
                }
            } else if p.is_file() {
                backup_bad(&p);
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
                        // 加密的密钥只属于这台电脑这个用户，不导出。机器目录撞名时会加后缀（`secret_`），不会被这里误伤
                        if depth == 0 && cname.eq_ignore_ascii_case(SECRET_DIR) {
                            continue;
                        }
                        // 书写缓存、断点续写不导出（见 `is_runtime_cache_top`）
                        if depth == 0 && is_runtime_cache_top(cname) {
                            continue;
                        }
                        let Ok(meta) = std::fs::symlink_metadata(&path) else {
                            continue;
                        };
                        if meta.file_type().is_symlink() {
                            continue;
                        }
                        // 读坏时留的 `.bad` 备份不导出；只看文件，机器目录叫 `x.bad` 照样导出
                        if meta.is_file() && is_bad_backup_name(cname) {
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

    /// 从软件设置 ZIP 归档解压覆盖到 `self.root`，只返回写进去的文件数。要知道哪些条目被跳过了用 [`ConfigDir::import_zip_report`]。
    pub fn import_zip(&self, src_zip: &Path) -> Result<usize, Error> {
        self.import_zip_report(src_zip).map(|r| r.imported)
    }

    /// 从软件设置 ZIP 归档解压覆盖到 `self.root`（防 Zip Slip 路径穿越、防顶层前缀剥离绕过、防符号链接逃逸与解压炸弹），
    /// 返回导入了几个文件、跳过了哪些。
    ///
    /// 分三步走，尽量做到「要么全换、要么一个不动」：
    /// 1. 只看归档目录：逐条校验名字（含 `CON`、`COM3`、`CON.json` 这类 Windows 设备名）、条数，
    ///    并检查目标位置有没有符号链接、文件和目录撞名；有一条不安全就整包拒绝，什么都没写。
    ///    单个文件太大、或者加上它总量超限的，只跳过这一条（记进 [`ImportReport::skipped`]），别的照常导入。
    ///    书写缓存、断点续写、`.bad` 备份、密钥不导入。
    /// 2. 全部解到配置目录里的临时目录（`.import-….tmp`，导出时会跳过），实际大小比声明的大就当包坏了整包拒绝。
    /// 3. 都解成功了才逐个改名挪到目标位置；被覆盖的原文件先挪进临时目录的 `old/`，
    ///    中途任何一步失败就倒着把新文件撤掉、原文件挪回去、新建的空目录删掉。
    pub fn import_zip_report(&self, src_zip: &Path) -> Result<ImportReport, Error> {
        use std::io::Read;
        use std::sync::atomic::{AtomicU64, Ordering};
        const MAX_SINGLE_BYTES: u64 = 32 * 1024 * 1024;
        const MAX_TOTAL_BYTES: u64 = 128 * 1024 * 1024;
        const MAX_ARCHIVE_FILES: usize = 2048;
        static IMPORT_SEQ: AtomicU64 = AtomicU64::new(0);

        let file = std::fs::File::open(src_zip).map_err(|source| Error::Io { path: src_zip.into(), source })?;
        let mut za = zip::ZipArchive::new(file).map_err(|e| Error::Zip(e.to_string()))?;
        std::fs::create_dir_all(&self.root).map_err(|source| Error::Io { path: self.root.clone(), source })?;
        if std::fs::symlink_metadata(&self.root)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            return Err(Error::Zip("配置根目录不可以是符号链接".into()));
        }

        let mut report = ImportReport::default();

        // ---- 第一步：只读目录做校验，不写盘 ----
        // (条目序号, 落到配置目录下的各段, 声明的大小)
        let mut plan: Vec<(usize, Vec<String>, u64)> = Vec::new();
        let mut declared = 0u64;
        for i in 0..za.len() {
            let entry = za.by_index_raw(i).map_err(|e| Error::Zip(e.to_string()))?;
            if entry.is_dir() || entry.is_symlink() {
                continue;
            }
            let (raw_name, sure) = decode_entry_name(entry.name_raw(), entry.name());
            if !sure {
                report.warnings.push(format!("文件名编码认不出（不是 UTF-8 也不是 GBK），按原样导入：{raw_name}"));
            }
            let Some(segs) = archive_entry_segments(&raw_name)? else { continue };
            if plan.len() >= MAX_ARCHIVE_FILES {
                return Err(Error::Zip(format!("归档文件数量超出上限 ({MAX_ARCHIVE_FILES})")));
            }
            let size = entry.size();
            if size > MAX_SINGLE_BYTES {
                report.skipped.push((raw_name, format!("单个文件超过 {} MiB", MAX_SINGLE_BYTES >> 20)));
                continue;
            }
            if declared.saturating_add(size) > MAX_TOTAL_BYTES {
                report.skipped.push((raw_name, format!("导入总量超过 {} MiB", MAX_TOTAL_BYTES >> 20)));
                continue;
            }
            declared += size;
            plan.push((i, segs, size));
        }
        // 归档内部自己撞名：同一个名字（不分大小写）既当文件又当目录
        {
            let lower = |v: &[String]| v.iter().map(|x| x.to_lowercase()).collect::<Vec<_>>().join("/");
            let files: std::collections::HashSet<String> = plan.iter().map(|(_, s, _)| lower(s)).collect();
            for (_, segs, _) in &plan {
                for k in 1..segs.len() {
                    if files.contains(&lower(&segs[..k])) {
                        return Err(Error::Zip(format!("归档里 {} 既是文件又是目录", segs[..k].join("/"))));
                    }
                }
            }
        }
        // 目标位置：路上不许有符号链接、该是目录的地方不许是文件、要写文件的地方不许是目录
        for (_, segs, _) in &plan {
            let mut cur = self.root.clone();
            for (k, seg) in segs.iter().enumerate() {
                cur.push(seg);
                let last = k + 1 == segs.len();
                match std::fs::symlink_metadata(&cur) {
                    Ok(m) if m.file_type().is_symlink() => {
                        return Err(Error::Zip(format!("拒绝通过符号链接写入：{}", cur.display())));
                    }
                    Ok(m) if !last && !m.is_dir() => {
                        return Err(Error::Zip(format!("目标父路径已存在非目录文件：{}", cur.display())));
                    }
                    Ok(m) if last && m.is_dir() => {
                        return Err(Error::Zip(format!("目标位置已经是目录：{}", cur.display())));
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        }

        // ---- 第二步：全部解到临时目录 ----
        let seq = IMPORT_SEQ.fetch_add(1, Ordering::Relaxed);
        let staging = self.root.join(format!(".import-{}-{seq}.tmp", std::process::id()));
        let _ = std::fs::remove_dir_all(&staging);
        std::fs::create_dir(&staging).map_err(|source| Error::Io { path: staging.clone(), source })?;
        // 走的时候把临时目录删掉；回滚时有原文件没挪回去就留着它（原文件还在里面的 `old/`），不能删
        struct Cleanup {
            dir: PathBuf,
            keep: bool,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if !self.keep {
                    let _ = std::fs::remove_dir_all(&self.dir);
                }
            }
        }
        let mut cleanup = Cleanup { dir: staging.clone(), keep: false };

        let mut total_bytes = 0u64;
        let mut staged: Vec<(PathBuf, &[String])> = Vec::with_capacity(plan.len());
        for (n, (i, segs, size)) in plan.iter().enumerate() {
            let mut entry = za.by_index(*i).map_err(|e| Error::Zip(e.to_string()))?;
            let mut buf = Vec::with_capacity((*size).min(4 * 1024 * 1024) as usize);
            // 声明的大小可能是假的（解压炸弹）：最多读到声明大小多一个字节，多出来就是包坏了，整包拒绝
            entry
                .by_ref()
                .take(size.saturating_add(1))
                .read_to_end(&mut buf)
                .map_err(|source| Error::Io { path: src_zip.into(), source })?;
            if buf.len() as u64 > *size {
                return Err(Error::Zip(format!("归档条目实际大小比声明的大，包可能损坏或被改过：{}", entry.name())));
            }
            // 上面已经保证实际大小不超过声明的，这里再兜一道
            if buf.len() as u64 > MAX_SINGLE_BYTES {
                return Err(Error::Zip(format!("归档单文件过大：{}", entry.name())));
            }
            total_bytes = total_bytes.saturating_add(buf.len() as u64);
            if total_bytes > MAX_TOTAL_BYTES {
                return Err(Error::Zip("归档解压总体积超出 128 MiB 安全上限".into()));
            }
            let part = staging.join(format!("{n}.part"));
            std::fs::write(&part, &buf).map_err(|source| Error::Io { path: part.clone(), source })?;
            staged.push((part, segs.as_slice()));
        }

        // ---- 第三步：挪到位，记下每一步，失败了倒着撤回 ----
        enum Step {
            /// 新建的目录（撤回时空了就删）
            MadeDir(PathBuf),
            /// 原文件从 `dest` 挪进了 `old/` 里的 `saved`
            MovedOld { dest: PathBuf, saved: PathBuf },
            /// 新文件放到了 `dest`
            Placed(PathBuf),
        }
        let old_dir = staging.join("old");
        let mut journal: Vec<Step> = Vec::new();
        let mut count = 0usize;
        let res = (|| -> Result<(), Error> {
            for (n, (part, segs)) in staged.iter().enumerate() {
                let mut cur = self.root.clone();
                for dir_seg in &segs[..segs.len() - 1] {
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
                            journal.push(Step::MadeDir(cur.clone()));
                        }
                    }
                }
                let dest = cur.join(&segs[segs.len() - 1]);
                if let Ok(m) = std::fs::symlink_metadata(&dest) {
                    if m.file_type().is_symlink() {
                        return Err(Error::Zip(format!("拒绝覆盖符号链接文件：{}", dest.display())));
                    }
                    if !old_dir.exists() {
                        std::fs::create_dir_all(&old_dir).map_err(|source| Error::Io { path: old_dir.clone(), source })?;
                    }
                    let saved = old_dir.join(n.to_string());
                    std::fs::rename(&dest, &saved).map_err(|source| Error::Io { path: dest.clone(), source })?;
                    journal.push(Step::MovedOld { dest: dest.clone(), saved });
                }
                std::fs::rename(part, &dest).map_err(|source| Error::Io { path: dest.clone(), source })?;
                journal.push(Step::Placed(dest));
                count += 1;
            }
            Ok(())
        })();

        if let Err(e) = res {
            let mut lost = Vec::new();
            for step in journal.into_iter().rev() {
                match step {
                    Step::Placed(dest) => {
                        let _ = std::fs::remove_file(&dest);
                    }
                    Step::MovedOld { dest, saved } => {
                        if std::fs::rename(&saved, &dest).is_err() {
                            lost.push(dest);
                        }
                    }
                    Step::MadeDir(dir) => {
                        // 只删空目录：里面要是有别的东西（不是这次放的）就留着
                        let _ = std::fs::remove_dir(&dir);
                    }
                }
            }
            if lost.is_empty() {
                return Err(e);
            }
            cleanup.keep = true;
            let names = lost.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("、");
            return Err(Error::Zip(format!(
                "{e}；撤回时有 {} 个原文件没挪回去（{names}），原文件留在 {}",
                lost.len(),
                old_dir.display()
            )));
        }
        report.imported = count;
        report.names = plan.iter().map(|(_, segs, _)| segs.join("/")).collect();
        Ok(report)
    }
}

/// [`ConfigDir::import_zip_report`] 的结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// 写进配置目录的文件数。
    pub imported: usize,
    /// 写进去的都是哪些，相对配置目录，用 `/` 隔开。
    pub names: Vec<String>,
    /// 太大没导入的条目：(归档里的名字, 原因)。书写缓存、`.bad` 备份、密钥这些本来就不该导入的不算在里面。
    pub skipped: Vec<(String, String)>,
    /// 其他要告诉用户的事（比如文件名编码认不出）。
    pub warnings: Vec<String>,
}

/// 归档条目的文件名。zip 规定不带 UTF-8 标记的名字按 CP437 解，zip 库也是这么做的；
/// 可 Windows「发送到压缩文件夹」打的包，中文名是 GBK 字节、又不带标记，按 CP437 解出来全是乱码。
/// 所以拿原始字节：是合法 UTF-8 就按 UTF-8（带标记的、或者 macOS 那种不带标记的 UTF-8），否则按 GBK 试；
/// 都不行就用 zip 库解出来的名字，第二个返回值给 `false` 让调用方提醒一句。
fn decode_entry_name(raw: &[u8], lib_name: &str) -> (String, bool) {
    if let Ok(s) = std::str::from_utf8(raw) {
        return (s.to_string(), true);
    }
    match encoding_rs::GBK.decode_without_bom_handling_and_without_replacement(raw) {
        Some(s) => (s.into_owned(), true),
        None => (lib_name.to_string(), false),
    }
}

/// 校验并拆开一条归档路径：去掉顶层 `.bihui-workshop/` 前缀，返回落到配置目录下的各段；
/// 该跳过的（空路径、`secret/` 下的密钥、书写缓存、断点续写、`.bad` 备份）返回 `Ok(None)`，不安全的整包拒绝。
fn archive_entry_segments(raw_name: &str) -> Result<Option<Vec<String>>, Error> {
    if raw_name.chars().any(|c| c.is_control()) {
        return Err(Error::Zip(format!("拒绝包含控制字符的归档路径：{raw_name}")));
    }
    let normalized = raw_name.replace('\\', "/");
    if normalized.starts_with('/') {
        return Err(Error::Zip(format!("拒绝绝对归档路径：{raw_name}")));
    }
    let raw_segs: Vec<&str> = normalized.split('/').filter(|s| !s.is_empty()).collect();
    if raw_segs.is_empty() {
        return Ok(None);
    }
    // Windows 上写不进去或会被系统改名的：`..`、盘符冒号、`<>"|?*`、结尾的点和空格、设备名（CON、COM3、CON.json……）
    let bad_seg = |s: &str| {
        s == "."
            || s == ".."
            || s.chars().any(|c| matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*'))
            || s.ends_with('.')
            || s.ends_with(' ')
            || is_windows_device_name(s)
    };
    if raw_segs.iter().any(|&s| bad_seg(s)) {
        return Err(Error::Zip(format!("拒绝不安全的归档条目路径：{raw_name}")));
    }
    let segs = if raw_segs[0].eq_ignore_ascii_case(".bihui-workshop") || raw_segs[0].eq_ignore_ascii_case("bihui-workshop") {
        &raw_segs[1..]
    } else {
        &raw_segs[..]
    };
    // 机器目录撞了这些名字会加后缀（`secret_`），按整段比较，不会误伤
    if segs.is_empty() || segs[0].eq_ignore_ascii_case(SECRET_DIR) || is_runtime_cache_top(segs[0]) {
        return Ok(None);
    }
    if segs.last().is_some_and(|f| is_bad_backup_name(f)) {
        return Ok(None);
    }
    Ok(Some(segs.iter().map(|s| s.to_string()).collect()))
}

/// 是不是 Windows 的保留设备名（`CON`、`NUL`、`COM3`、`LPT1`……）；带扩展名（`CON.json`）、
/// 扩展名前有空格（`CON .txt`）也算——这些名字建不出文件，往里写会写到设备上。
pub fn is_windows_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ').to_ascii_uppercase();
    let plain = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    );
    // `COM¹`、`LPT²` 这类带上标数字的也是设备名
    let superscript = ["COM", "LPT"].iter().any(|p| {
        stem.strip_prefix(p).is_some_and(|rest| matches!(rest, "¹" | "²" | "³"))
    });
    plain || superscript
}

/// 机器名对应的配置目录名，按 Windows 不分大小写的规则统一成小写，用来比较两台机器是不是落在同一个目录。
pub fn machine_dir_key(machine_name: &str) -> String {
    let name = if machine_name.trim().is_empty() { "默认Grbl机器" } else { machine_name };
    sanitize_machine_dir_name(name).to_lowercase()
}

/// 两个机器名是不是会用到同一个配置目录（只差大小写、被替换掉的字符、首尾空格、结尾的点都算同一个）。
/// 新建 / 改名时拿它查重，删机器时拿它判断「目录还有别的机器在用」，免得删一台把另一台的配置清掉。
pub fn same_machine_dir(a: &str, b: &str) -> bool {
    machine_dir_key(a) == machine_dir_key(b)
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
    // 设备名、根目录下程序自己占用的名字（`secret`、`断点续写`……）都加个后缀，免得机器目录和它们是同一个
    if is_windows_device_name(&s) || RESERVED_ROOT_NAMES.iter().any(|r| s.eq_ignore_ascii_case(r)) {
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

    fn tmp_root(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("bh_cfg_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn one_bad_machine_entry_is_skipped_and_file_backed_up() {
        let root = tmp_root("machines");
        let dir = ConfigDir { root: root.clone() };
        let d = DefaultConfig::default();
        let path = root.join("MachineData[].json");
        // 开头带 BOM；中间一条 type 认不出、一条不是对象
        let text = "\u{feff}[{\"name\":\"甲\",\"type\":\"Grbl\",\"isDefault\":true},{\"name\":\"乙\",\"type\":\"不存在的机型\"},5,{\"name\":\"丙\",\"type\":\"Grbl\"}]";
        std::fs::write(&path, text).unwrap();
        let list = dir.machines(&d).unwrap();
        let names: Vec<_> = list.iter().map(|m| m.name.clone().unwrap_or_default()).collect();
        assert_eq!(names, ["甲", "丙"], "坏条目跳过，好的都留下");
        let bak = root.join("MachineData[].json.bad");
        assert_eq!(std::fs::read_to_string(&bak).unwrap(), text, "原文件原样备份");
        // 再读一次内容没变：不重复备份
        dir.machines(&d).unwrap();
        assert!(!root.join("MachineData[].json.bad1").exists());

        // 整份不是 JSON：返回错误，但先备份（内容不同的另起一份）
        std::fs::write(&path, "{oops").unwrap();
        assert!(dir.machines(&d).is_err());
        assert_eq!(std::fs::read_to_string(root.join("MachineData[].json.bad1")).unwrap(), "{oops");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bom_and_whole_number_floats_are_accepted_bad_file_is_backed_up() {
        let root = tmp_root("bom");
        let dir = ConfigDir { root: root.clone() };
        let d = DefaultConfig::default();
        let m = MachineData { name: Some("机A".into()), kind: Some(MachineType::Grbl), is_default: true, extra: Default::default() };
        let md = dir.machine_dir("机A");
        std::fs::create_dir_all(&md).unwrap();
        // 带 BOM、整数字段写成 1500.0：都要能读
        std::fs::write(md.join("settings.json"), "\u{feff}{\"feedRate\": 1500.0, \"dpi\": 96.0}").unwrap();
        // 真坏的文件：回落默认值，并备份
        std::fs::write(md.join("AxesData.json"), "{not json").unwrap();
        let prof = dir.load_machine(&d, m).unwrap();
        assert_eq!(prof.settings.feed_rate, 1500);
        assert_eq!(prof.settings.dpi, 96);
        assert_eq!(prof.axes, model::AxesData::defaults(&d));
        assert_eq!(std::fs::read_to_string(md.join("AxesData.json.bad")).unwrap(), "{not json");
        assert!(!md.join("settings.json.bad").exists(), "读得了的文件不备份");
        // 真有小数的整数字段还是读不了
        let r: Result<model::Settings, _> = from_value_with(serde_json::json!({"feedRate": 1500.5}), model::Settings::defaults(&d));
        assert!(r.is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn machine_names_differing_in_case_share_a_dir() {
        assert!(same_machine_dir("Grbl机", "grbl机"));
        assert!(same_machine_dir("Grbl机 ", "GRBL机."));
        assert!(same_machine_dir("", "默认grbl机器"));
        assert!(same_machine_dir("con", "CON"));
        assert!(same_machine_dir("a/b", "A_B"));
        assert!(!same_machine_dir("机器1", "机器2"));
        assert_eq!(machine_dir_key("COM3"), "com3_");
        // load_active 按名字找不到时按目录找
        let root = tmp_root("case");
        let dir = ConfigDir { root: root.clone() };
        let d = DefaultConfig::default();
        let m = MachineData { name: Some("Grbl机".into()), kind: Some(MachineType::Grbl), is_default: false, extra: Default::default() };
        let other = MachineData { name: Some("别的".into()), kind: Some(MachineType::Grbl), is_default: true, extra: Default::default() };
        dir.save_machines(&[other, m]).unwrap();
        let got = dir.load_active(&d, Some("grbl机")).unwrap();
        assert_eq!(got.machine.name.as_deref(), Some("Grbl机"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn concurrent_save_file_path_keeps_every_key() {
        let root = tmp_root("fp");
        let dir = ConfigDir { root: root.clone() };
        let hs: Vec<_> = (0..8)
            .map(|t| {
                let dir = dir.clone();
                std::thread::spawn(move || {
                    for i in 0..10 {
                        dir.save_file_path(&format!("k{t}_{i}"), &format!(r"C:\example\目录{t}\{i}")).unwrap();
                    }
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap();
        }
        let map = dir.load_file_paths();
        assert_eq!(map.len(), 80, "并发记路径不能互相盖掉");
        let leftovers = std::fs::read_dir(&root).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".tmp")).count();
        assert_eq!(leftovers, 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn make_zip(path: &Path, files: &[(&str, &[u8])]) {
        use std::io::Write;
        let f = std::fs::File::create(path).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default();
        for (name, data) in files {
            zw.start_file(*name, opts).unwrap();
            zw.write_all(data).unwrap();
        }
        zw.finish().unwrap();
    }

    #[test]
    fn import_zip_rejects_device_names_without_writing_anything() {
        let base = tmp_root("zip");
        let root = base.join("cfg");
        let dir = ConfigDir { root: root.clone() };
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("keep.json"), "旧").unwrap();
        for bad in ["CON", "COM3", "机器/CON.json", "lpt1.txt", "aux .json", "a/b.", "x?.json"] {
            let z = base.join("bad.zip");
            // 好文件在前：校验不过时前面的也不能写进去
            make_zip(&z, &[(".bihui-workshop/keep.json", b"new"), (".bihui-workshop/good/a.json", b"1"), (&format!(".bihui-workshop/{bad}"), b"x")]);
            assert!(dir.import_zip(&z).is_err(), "{bad} 应该整包拒绝");
            assert_eq!(std::fs::read_to_string(root.join("keep.json")).unwrap(), "旧", "{bad}：不能半途改了别的文件");
            assert!(!root.join("good").exists(), "{bad}：不能先解出一部分");
        }
        // 文件和目录撞名也整包拒绝
        let z = base.join("clash.zip");
        make_zip(&z, &[("a", b"1"), ("A/b.json", b"2")]);
        assert!(dir.import_zip(&z).is_err());
        assert!(!root.join("a").exists());

        // 正常的包：都写进去，临时目录不留
        let z = base.join("ok.zip");
        make_zip(&z, &[(".bihui-workshop/keep.json", b"new"), (".bihui-workshop/good/a.json", b"1"), (".bihui-workshop/secret/k", b"s")]);
        assert_eq!(dir.import_zip(&z).unwrap(), 2);
        assert_eq!(std::fs::read_to_string(root.join("keep.json")).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(root.join("good").join("a.json")).unwrap(), "1");
        assert!(!root.join("secret").exists());
        let tmp_left = std::fs::read_dir(&root).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with(".import-"));
        assert!(!tmp_left, "临时目录要删掉");
        assert!(is_windows_device_name("COM¹") && is_windows_device_name("conout$") && !is_windows_device_name("console.json"));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 手搓一个不压缩的 zip，文件名原样按字节写、不带 UTF-8 标记（模拟 Windows「发送到压缩文件夹」用 GBK 打的包）。
    fn make_raw_name_zip(path: &Path, files: &[(&[u8], &[u8])]) {
        fn crc32(data: &[u8]) -> u32 {
            let mut c = 0xFFFF_FFFFu32;
            for &b in data {
                c ^= b as u32;
                for _ in 0..8 {
                    c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
                }
            }
            !c
        }
        let mut out: Vec<u8> = Vec::new();
        let mut central: Vec<u8> = Vec::new();
        for (name, data) in files {
            let off = out.len() as u32;
            let crc = crc32(data);
            let n = name.len() as u16;
            let sz = data.len() as u32;
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes()); // 版本
            out.extend_from_slice(&0u16.to_le_bytes()); // 标记：没有 UTF-8 位
            out.extend_from_slice(&0u16.to_le_bytes()); // 不压缩
            out.extend_from_slice(&0u32.to_le_bytes()); // 时间日期
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&sz.to_le_bytes());
            out.extend_from_slice(&sz.to_le_bytes());
            out.extend_from_slice(&n.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name);
            out.extend_from_slice(data);

            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&sz.to_le_bytes());
            central.extend_from_slice(&sz.to_le_bytes());
            central.extend_from_slice(&n.to_le_bytes());
            central.extend_from_slice(&[0u8; 12]); // extra、comment、disk、内部属性长度/值
            central.extend_from_slice(&off.to_le_bytes());
            central.extend_from_slice(name);
        }
        let cd_off = out.len() as u32;
        let cd_len = central.len() as u32;
        out.extend_from_slice(&central);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&[0u8; 4]);
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_len.to_le_bytes());
        out.extend_from_slice(&cd_off.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        std::fs::write(path, out).unwrap();
    }

    fn zip_names(path: &Path) -> Vec<String> {
        let f = std::fs::File::open(path).unwrap();
        let mut za = zip::ZipArchive::new(f).unwrap();
        (0..za.len()).map(|i| za.by_index_raw(i).unwrap().name().to_string()).collect()
    }

    #[test]
    fn export_and_import_skip_runtime_cache_and_bad_backups() {
        let base = tmp_root("cache_skip");
        let root = base.join("cfg");
        let dir = ConfigDir { root: root.clone() };
        std::fs::create_dir_all(root.join("缓存的页面")).unwrap();
        std::fs::write(root.join("缓存的页面").join("queue_1.gcode"), "G1").unwrap();
        std::fs::create_dir_all(root.join("断点续写")).unwrap();
        std::fs::write(root.join("断点续写").join("job.gcode"), "G1").unwrap();
        std::fs::write(root.join("断点续写").join("job.json"), "{}").unwrap();
        std::fs::write(root.join("KAT_files_chache.json"), "[]").unwrap();
        std::fs::write(root.join("MachineData[].json"), "[]").unwrap();
        std::fs::write(root.join("MachineData[].json.bad"), "坏").unwrap();
        // 机器起名 secret / 断点续写：目录带后缀，照常导出
        for m in ["secret", "断点续写"] {
            let md = dir.machine_dir(m);
            std::fs::create_dir_all(&md).unwrap();
            std::fs::write(md.join("settings.json"), "{}").unwrap();
            std::fs::write(md.join("AxesData.json.bad3"), "坏").unwrap();
        }
        // 叫 x.bad 的机器目录不算备份
        std::fs::create_dir_all(root.join("x.bad")).unwrap();
        std::fs::write(root.join("x.bad").join("settings.json"), "{}").unwrap();

        let z = base.join("out.zip");
        assert_eq!(dir.export_zip(&z).unwrap(), 4);
        let mut names = zip_names(&z);
        names.sort();
        assert_eq!(
            names,
            [
                ".bihui-workshop/MachineData[].json",
                ".bihui-workshop/secret_/settings.json",
                ".bihui-workshop/x.bad/settings.json",
                ".bihui-workshop/断点续写_/settings.json",
            ]
        );

        // 导入：别的程序打的包里就算带了这些，也不导进来
        let dst = ConfigDir { root: base.join("dst") };
        let z2 = base.join("in.zip");
        make_zip(
            &z2,
            &[
                (".bihui-workshop/缓存的页面/q.gcode", b"G1"),
                (".bihui-workshop/断点续写/job.json", b"{}"),
                (".bihui-workshop/kat_files_chache.json", b"[]"),
                (".bihui-workshop/机/settings.json.bad", b"x"),
                (".bihui-workshop/机/settings.json.bad9", b"x"),
                (".bihui-workshop/机/settings.json", b"{}"),
                (".bihui-workshop/断点续写_/settings.json", b"{}"),
            ],
        );
        let r = dst.import_zip_report(&z2).unwrap();
        assert_eq!(r.imported, 2);
        assert!(r.skipped.is_empty() && r.warnings.is_empty(), "{r:?}");
        assert!(!dst.root.join("缓存的页面").exists() && !dst.root.join("断点续写").exists());
        assert!(!dst.root.join("KAT_files_chache.json").exists());
        assert!(!dst.root.join("机").join("settings.json.bad").exists());
        assert!(dst.root.join("断点续写_").join("settings.json").is_file());
        assert!(is_bad_backup_name("a.json.bad1") && !is_bad_backup_name("a.json.bad10") && !is_bad_backup_name(".bad"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn import_skips_only_the_oversized_entry() {
        let base = tmp_root("zip_big");
        let dir = ConfigDir { root: base.join("cfg") };
        let z = base.join("big.zip");
        let big = vec![0u8; 33 * 1024 * 1024];
        make_zip(&z, &[(".bihui-workshop/a.json", b"1"), (".bihui-workshop/huge.bin", &big), (".bihui-workshop/b.json", b"2")]);
        drop(big);
        let r = dir.import_zip_report(&z).unwrap();
        assert_eq!(r.imported, 2);
        assert_eq!(r.skipped.len(), 1);
        assert_eq!(r.skipped[0].0, ".bihui-workshop/huge.bin");
        assert!(!dir.root.join("huge.bin").exists());
        assert_eq!(std::fs::read_to_string(dir.root.join("b.json")).unwrap(), "2");
        // 老接口照旧只给个数
        assert_eq!(dir.import_zip(&z).unwrap(), 2);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn import_decodes_gbk_entry_names() {
        let base = tmp_root("zip_gbk");
        let dir = ConfigDir { root: base.join("cfg") };
        let z = base.join("gbk.zip");
        let (gbk, _, _) = encoding_rs::GBK.encode(".bihui-workshop/我的机器/settings.json");
        // 0x81 0x20 既不是 UTF-8 也不是 GBK
        make_raw_name_zip(&z, &[(&gbk, b"{}"), (b"odd\x81\x20.json", b"1")]);
        let r = dir.import_zip_report(&z).unwrap();
        assert_eq!(r.imported, 2);
        assert!(dir.root.join("我的机器").join("settings.json").is_file());
        assert_eq!(r.warnings.len(), 1, "{r:?}");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 第三步中途失败（一个要覆盖的文件被别的程序独占着）：已经换掉的要换回来，新建的目录删掉。
    #[cfg(windows)]
    #[test]
    fn import_rolls_back_when_a_move_fails() {
        use std::os::windows::fs::OpenOptionsExt;
        let base = tmp_root("zip_rollback");
        let root = base.join("cfg");
        let dir = ConfigDir { root: root.clone() };
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.json"), "旧a").unwrap();
        std::fs::write(root.join("b.json"), "旧b").unwrap();
        let z = base.join("r.zip");
        make_zip(&z, &[("a.json", b"new a"), ("新目录/c.json", b"c"), ("b.json", b"new b")]);
        let lock = std::fs::OpenOptions::new().read(true).share_mode(0).open(root.join("b.json")).unwrap();
        assert!(dir.import_zip(&z).is_err());
        drop(lock);
        assert_eq!(std::fs::read_to_string(root.join("a.json")).unwrap(), "旧a");
        assert_eq!(std::fs::read_to_string(root.join("b.json")).unwrap(), "旧b");
        assert!(!root.join("新目录").exists());
        let left = std::fs::read_dir(&root).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with(".import-"));
        assert!(!left, "都挪回去了，临时目录要删掉");
        // 不锁了再导一次：正常成功
        assert_eq!(dir.import_zip(&z).unwrap(), 3);
        assert_eq!(std::fs::read_to_string(root.join("b.json")).unwrap(), "new b");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn reserved_machine_names_get_a_suffix_and_ordinary_names_do_not_change() {
        for (name, want) in [
            ("secret", "secret_"),
            ("SECRET", "SECRET_"),
            ("secret.", "secret_"),
            ("断点续写", "断点续写_"),
            ("缓存的页面", "缓存的页面_"),
            ("kat_files_chache.json", "kat_files_chache.json_"),
            ("MachineData[].json", "MachineData[].json_"),
        ] {
            assert_eq!(sanitize_machine_dir_name(name), want, "{name}");
        }
        // 普通名字一个字都不变（已有用户的机器目录不能挪地方）
        for name in ["默认Grbl机器", "测试机", "secret机", "my secret", "断点续写2", "Grbl", "缓存", "secrets"] {
            assert_eq!(sanitize_machine_dir_name(name), name);
        }
        assert_eq!(sanitize_machine_dir_name("a/b"), "a_b");
        assert_eq!(sanitize_machine_dir_name("COM3"), "COM3_");
        assert!(same_machine_dir("Secret", "secret"));
        let dir = ConfigDir { root: PathBuf::from("R") };
        assert_ne!(dir.machine_dir("secret"), dir.root.join(SECRET_DIR));
        assert_ne!(dir.machine_dir("断点续写"), dir.root.join(RESUME_DIR));
    }

    #[test]
    fn bad_files_are_reported_and_tab_params_keep_a_copy() {
        let root = tmp_root("report");
        let dir = ConfigDir { root: root.clone() };
        let d = DefaultConfig::default();
        let m = MachineData { name: Some("机R".into()), kind: Some(MachineType::Grbl), is_default: true, extra: Default::default() };
        let md = dir.machine_dir("机R");
        std::fs::create_dir_all(&md).unwrap();
        std::fs::write(md.join("Grbl.json"), "{坏").unwrap();
        std::fs::write(md.join("note.json"), "[]坏").unwrap();
        dir.load_machine(&d, m).unwrap();
        assert!(dir.load_tab_states("机R").is_empty());
        let got = take_read_problems(&root);
        for f in ["Grbl.json", "note.json"] {
            let want = ReadProblem::Bad { path: md.join(f), backup: Some(md.join(format!("{f}.bad"))) };
            assert!(got.contains(&want), "{f}: {got:?}");
            assert!(md.join(format!("{f}.bad")).is_file());
        }
        assert!(take_read_problems(&root).is_empty(), "只报一次");
    }

    /// 被别的程序占着读不出来：报错，不拿默认值顶替，也不许写；放开以后照常。
    #[cfg(windows)]
    #[test]
    fn locked_file_is_an_error_and_never_overwritten() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = tmp_root("locked");
        let dir = ConfigDir { root: root.clone() };
        let d = DefaultConfig::default();
        let m = MachineData { name: Some("机K".into()), kind: Some(MachineType::Grbl), is_default: true, extra: Default::default() };
        let mut prof = dir.load_machine(&d, m.clone()).unwrap();
        prof.grbl.pen_up_pos = 33;
        dir.save_machine(&prof).unwrap();
        let path = dir.machine_dir("机K").join("Grbl.json");
        let hold = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
        assert!(dir.load_machine(&d, m.clone()).is_err());
        assert!(take_read_problems(&root).contains(&ReadProblem::Unreadable { path }));
        drop(hold);
        assert!(dir.save_machine_file("机K", "Grbl.json", &model::GrblSettings::reset_defaults(&d)).is_err());
        assert!(dir.save_machine_file("机K", "settings.json", &prof.settings).is_err(), "同一台机器别的文件也没读过");
        assert_eq!(dir.load_machine(&d, m).unwrap().grbl.pen_up_pos, 33);
        dir.save_machine(&prof).unwrap();
    }

    #[test]
    fn dropped_grid_and_note_entries_back_up_the_file() {
        let root = tmp_root("lists");
        let dir = ConfigDir { root: root.clone() };
        let d = DefaultConfig::default();
        let m = MachineData { name: Some("机L".into()), kind: Some(MachineType::Grbl), is_default: true, extra: Default::default() };
        let md = dir.machine_dir("机L");
        std::fs::create_dir_all(&md).unwrap();
        let grid = "[{\"a\":\"甲\"},\"坏条目\",null]";
        let note = "[{},7]";
        std::fs::write(md.join("a[].json"), grid).unwrap();
        std::fs::write(md.join("page_settings.json"), note).unwrap();
        let prof = dir.load_machine(&d, m.clone()).unwrap();
        assert_eq!(prof.grid_templates.len(), 1);
        assert_eq!(prof.note_templates.len(), 1);
        assert_eq!(std::fs::read_to_string(md.join("a[].json.bad")).unwrap(), grid);
        assert_eq!(std::fs::read_to_string(md.join("page_settings.json.bad")).unwrap(), note);

        // 都好的不备份
        let root2 = tmp_root("lists_ok");
        let dir2 = ConfigDir { root: root2.clone() };
        let md2 = dir2.machine_dir("机L");
        std::fs::create_dir_all(&md2).unwrap();
        std::fs::write(md2.join("a[].json"), "[{\"a\":\"甲\"}]").unwrap();
        std::fs::write(md2.join("page_settings.json"), "[{}]").unwrap();
        dir2.load_machine(&d, m).unwrap();
        assert!(!md2.join("a[].json.bad").exists() && !md2.join("page_settings.json.bad").exists());
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&root2);
    }

    #[test]
    fn gbk_config_files_are_read_and_undecodable_ones_backed_up() {
        let root = tmp_root("gbk");
        let dir = ConfigDir { root: root.clone() };
        let d = DefaultConfig::default();
        let (bytes, _, _) = encoding_rs::GBK.encode("[{\"name\":\"中文机器\",\"type\":\"Grbl\",\"isDefault\":true}]");
        std::fs::write(root.join("MachineData[].json"), &bytes).unwrap();
        let list = dir.machines(&d).unwrap();
        assert_eq!(list[0].name.as_deref(), Some("中文机器"));
        assert!(!root.join("MachineData[].json.bad").exists());

        // 机器目录里的单个文件也是 GBK
        let md = dir.machine_dir("中文机器");
        std::fs::create_dir_all(&md).unwrap();
        let (tab, _, _) = encoding_rs::GBK.encode("{\"字\":\"值\"}");
        std::fs::write(md.join("note.json"), &tab).unwrap();
        assert_eq!(dir.load_tab_states("中文机器")["note"]["字"], "值");

        // 既不是 UTF-8 也不是 GBK：回落默认值，原文件备份
        let junk: &[u8] = b"{\"feedRate\":\xff\xff}";
        std::fs::write(md.join("settings.json"), junk).unwrap();
        let prof = dir.load_machine(&d, list[0].clone()).unwrap();
        assert_eq!(prof.settings, model::Settings::defaults(&d));
        assert_eq!(std::fs::read(md.join("settings.json.bad")).unwrap(), junk);
        std::fs::write(root.join("MachineData[].json"), junk).unwrap();
        assert!(dir.machines(&d).is_err());
        assert_eq!(std::fs::read(root.join("MachineData[].json.bad")).unwrap(), junk);
        assert_eq!(decode_text(b"\xEF\xBB\xBF{}").as_deref(), Some("{}"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn template_coordinates_tolerate_null_and_bad_numbers() {
        use crate::template::{Element, Template};
        let t = Template::from_json_str(
            "\u{feff}{\"items\":[{\"type\":\"text\",\"x\":null,\"y\":5},{\"type\":\"text\",\"x\":\"12.5\",\"y\":{},\"rotation\":null},{\"type\":\"text\",\"rotation\":\"abc\"}]}",
        )
        .unwrap();
        assert_eq!((t.items[0].x, t.items[0].y), (0.0, 5.0));
        assert_eq!((t.items[1].x, t.items[1].y, t.items[1].rotation), (12.5, 0.0, None));
        assert_eq!(t.items[2].rotation, None);
        // 不认识的字段照样留在 extra 里
        let e: Element = serde_json::from_str("{\"type\":\"text\",\"x\":1,\"text\":\"字\"}").unwrap();
        assert_eq!(e.text(), Some("字"));
        // NaN 写出去是 0，再读回来还是 0
        let mut e2 = e.clone();
        e2.x = f64::NAN;
        e2.y = f64::INFINITY;
        e2.rotation = Some(f64::NAN);
        let v = serde_json::to_value(&e2).unwrap();
        assert_eq!((v["x"].as_f64(), v["y"].as_f64(), v["rotation"].as_f64()), (Some(0.0), Some(0.0), Some(0.0)));
        let back: Element = serde_json::from_value(v).unwrap();
        assert_eq!(back.x, 0.0);
        // 正常数值原样往返
        let mut e3 = e;
        e3.x = 123.25;
        e3.rotation = Some(1.5);
        let back: Element = serde_json::from_str(&serde_json::to_string(&e3).unwrap()).unwrap();
        assert_eq!(back, e3);
    }
}
