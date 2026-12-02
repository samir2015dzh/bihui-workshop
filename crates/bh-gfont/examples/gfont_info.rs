//! 列出字体文件头和字形数：`cargo run -p bh-gfont --example gfont_info -- <.gfont 或目录>`
use bh_gfont::GFont;

fn main() {
    let arg = std::env::args().nth(1).expect("用法：gfont_info <.gfont 文件或目录>");
    let path = std::path::PathBuf::from(arg);
    let mut files: Vec<_> = if path.is_dir() {
        std::fs::read_dir(&path)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "gfont"))
            .collect()
    } else {
        vec![path]
    };
    files.sort();
    for p in files {
        match GFont::open(&p) {
            Ok(f) => println!(
                "{}\t版本 {}\t{}\t作者 {}\t字号 {}\t字形 {}\t预览 {}",
                p.file_name().unwrap().to_string_lossy(),
                f.header.version,
                f.header.name,
                f.header.author,
                f.header.size,
                f.len(),
                f.preview_chars().len()
            ),
            Err(e) => println!("{}\t错误：{e}", p.display()),
        }
    }
}
