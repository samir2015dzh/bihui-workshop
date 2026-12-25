use std::fmt::Write;

fn main() {
    let cfg = slint_build::CompilerConfiguration::new().with_style("fluent-light".into());
    slint_build::compile_with_config("ui/app.slint", cfg).expect("编译界面文件失败");

    // 版本号：包版本 + 编译时的 git 提交号和提交日期，崩溃日志和「关于」里显示，出了问题知道是哪一版
    println!("cargo:rustc-env=BH_BUILD={}", build_id());

    // 程序文件的图标和版本信息
    embed_resource::compile("app.rc", embed_resource::NONE).manifest_optional().expect("写入程序图标失败");

    // 把 ui/icons 下的图标列成表，Rust 端按名字取
    println!("cargo:rerun-if-changed=ui/icons");
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui/icons");
    let mut names: Vec<_> = std::fs::read_dir(&dir).expect("读不到图标目录").filter_map(|e| Some(e.ok()?.path())).collect();
    names.sort();
    let mut out = String::from("pub static ICONS: &[(&str, &[u8])] = &[\n");
    for p in names {
        let stem = p.file_stem().and_then(|s| s.to_str()).expect("图标文件名");
        writeln!(out, "    ({stem:?}, include_bytes!({:?})),", p.display().to_string()).expect("拼接");
    }
    out.push_str("];\n");
    let dst = std::path::Path::new(&std::env::var("OUT_DIR").expect("OUT_DIR")).join("icons.rs");
    std::fs::write(dst, out).expect("写图标表失败");
}

fn git(args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git").args(args).output().ok()?;
    let s = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (out.status.success() && !s.is_empty()).then_some(s)
}

/// 「0.1.0（a1b2c3d，2026-12-22）」；没有 git 时只有包版本。提交变了要重编这里：盯住 HEAD 和它指向的分支。
fn build_id() -> String {
    let ver = env!("CARGO_PKG_VERSION");
    if let Some(head) = git(&["rev-parse", "--git-path", "HEAD"]) {
        println!("cargo:rerun-if-changed={head}");
    }
    if let Some(r) = git(&["symbolic-ref", "-q", "HEAD"]) {
        if let Some(p) = git(&["rev-parse", "--git-path", &r]) {
            println!("cargo:rerun-if-changed={p}");
        }
    }
    if let Some(p) = git(&["rev-parse", "--git-path", "packed-refs"]) {
        println!("cargo:rerun-if-changed={p}");
    }
    match (git(&["rev-parse", "--short", "HEAD"]), git(&["log", "-1", "--format=%cd", "--date=short"])) {
        (Some(h), Some(d)) => format!("{ver}（{h}，{d}）"),
        (Some(h), None) => format!("{ver}（{h}）"),
        _ => ver.to_string(),
    }
}
