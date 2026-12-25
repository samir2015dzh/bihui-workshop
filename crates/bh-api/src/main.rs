//! `bh-api [--app 程序目录] [--machine 机器名] [--factory-defaults] [端口] [整页元素 json]`：
//! 起本地接口，默认 127.0.0.1:8899；可先载入一份 `GET /elements` 格式的元素数组。
//!
//! 程序目录（含 `gcodeFonts\`、`default.properties`）默认依次找 `.\app`、`..\app`、`..\..\app`；找到了才能新建/改文字框、
//! 批量排版，找不到时这几个操作返回 501。默认从 `~/.bihui-workshop/` 读取当前机器的 `FontsSetData`、`AxesData`、`Settings`；
//! 传 `--factory-defaults`（或用户目录不存在）时退回出厂默认值。
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bh_config::model::{AxesData, FontsSetData};
use bh_config::{ConfigDir, DefaultConfig};
use bh_layout::{Canvas, FontLib, Rngs};

fn take_flag_value(args: &mut Vec<String>, flag: &str) -> Option<String> {
    let i = args.iter().position(|a| a == flag)?;
    let val = (i + 1 < args.len()).then(|| args.remove(i + 1));
    args.remove(i);
    val
}

fn take_bool_flag(args: &mut Vec<String>, flag: &str) -> bool {
    if let Some(i) = args.iter().position(|a| a == flag) {
        args.remove(i);
        true
    } else {
        false
    }
}

/// 剩下的参数：一个端口、一个元素文件，都可以不写。是数字的当端口，别的当文件名。
fn port_and_file(args: Vec<String>) -> Result<(u16, Option<String>), String> {
    let (mut port, mut file) = (None, None);
    for a in args {
        match a.parse::<u64>() {
            Ok(n) if port.is_none() => port = Some(u16::try_from(n).map_err(|_| format!("端口「{a}」太大，最大是 65535"))?),
            Err(_) if file.is_none() => file = Some(a),
            _ => return Err(format!("不认识的参数：{a}")),
        }
    }
    Ok((port.unwrap_or(bh_api::DEFAULT_PORT), file))
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let app = take_flag_value(&mut args, "--app").map(PathBuf::from);
    let machine_name = take_flag_value(&mut args, "--machine");
    let factory_defaults = take_bool_flag(&mut args, "--factory-defaults");
    let app = app.or_else(|| ["app", "../app", "../../app"].iter().map(PathBuf::from).find(|p| p.join("gcodeFonts").is_dir()));
    let (port, file) = match port_and_file(args) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };

    let mut doc = match app.as_ref().map(|a| (a, FontLib::open(a.join("gcodeFonts")))) {
        Some((a, Ok(fonts))) => {
            let d = DefaultConfig::load(a.join("default.properties")).unwrap_or_default();
            let (fs, axes) = if factory_defaults {
                (FontsSetData::defaults(&d), AxesData::defaults(&d))
            } else {
                match ConfigDir::user_default().and_then(|dir| dir.load_active(&d, machine_name.as_deref()).ok()) {
                    Some(profile) => {
                        let mname = profile.machine.name.as_deref().unwrap_or("默认");
                        eprintln!("已加载用户配置：机器「{mname}」");
                        (profile.fonts_set, profile.axes)
                    }
                    None => (FontsSetData::defaults(&d), AxesData::defaults(&d)),
                }
            };
            // 与桌面端 `bh-desk` 保持统一口径：画布几何恒定 96 DPI 基准像素，避免跨屏/自定义光栅 DPI 造成坐标换算分叉
            let mut canvas = Canvas::a4(axes);
            canvas.dpi = 96;
            let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_nanos() as i64);
            eprintln!("字体目录：{}", a.join("gcodeFonts").display());
            bh_api::Doc::with_engine(bh_api::Engine {
                fonts,
                rng: Rngs::with_seed(seed),
                fs,
                canvas,
                d,
            })
        }
        _ => {
            eprintln!("没找到程序目录（用 --app 指定）：新建/改文字框、批量排版不可用");
            bh_api::Doc::default()
        }
    };
    if let Some(file) = file {
        let text = std::fs::read_to_string(&file).expect("读元素文件");
        let r = doc.handle("POST", "/elements", &text);
        eprintln!("载入 {file}：{}", r.body);
    }
    if let Err(e) = bh_api::serve(Arc::new(Mutex::new(doc)), port) {
        eprintln!("启动失败：{e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_can_be_left_out() {
        let f = |a: &[&str]| port_and_file(a.iter().map(|s| s.to_string()).collect());
        let some = |s: &str| Some(s.to_string());
        assert_eq!(f(&[]), Ok((bh_api::DEFAULT_PORT, None)));
        assert_eq!(f(&["元素.json"]), Ok((bh_api::DEFAULT_PORT, some("元素.json"))));
        assert_eq!(f(&["9000", "元素.json"]), Ok((9000, some("元素.json"))));
        assert_eq!(f(&["9000"]), Ok((9000, None)));
        assert!(f(&["99999"]).is_err());
        assert!(f(&["a.json", "b.json"]).is_err());
    }
}
