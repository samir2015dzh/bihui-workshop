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

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let app = take_flag_value(&mut args, "--app").map(PathBuf::from);
    let machine_name = take_flag_value(&mut args, "--machine");
    let factory_defaults = take_bool_flag(&mut args, "--factory-defaults");
    let app = app.or_else(|| ["app", "../app", "../../app"].iter().map(PathBuf::from).find(|p| p.join("gcodeFonts").is_dir()));
    let mut args = args.into_iter();
    let port = args.next().and_then(|p| p.parse().ok()).unwrap_or(bh_api::DEFAULT_PORT);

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
            // 与桌面端 `bh-app` 保持统一口径：画布几何恒定 96 DPI 基准像素，避免跨屏/自定义光栅 DPI 造成坐标换算分叉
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
    if let Some(file) = args.next() {
        let text = std::fs::read_to_string(&file).expect("读元素文件");
        let r = doc.handle("POST", "/elements", &text);
        eprintln!("载入 {file}：{}", r.body);
    }
    if let Err(e) = bh_api::serve(Arc::new(Mutex::new(doc)), port) {
        eprintln!("启动失败：{e}");
        std::process::exit(1);
    }
}
