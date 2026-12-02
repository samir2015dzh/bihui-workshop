//! 列出系统里的串口名（只枚举，不打开任何串口）。

fn main() {
    match bh_serial::list_ports() {
        Ok(names) => {
            if names.is_empty() {
                eprintln!("没有找到串口");
            }
            for n in names {
                println!("{n}");
            }
        }
        Err(e) => {
            eprintln!("枚举串口失败：{e}");
            std::process::exit(1);
        }
    }
}
