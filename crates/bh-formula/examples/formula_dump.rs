//! 把一组公式排出来写成 JSON（和 golden\tools\formuladump\formulas.json 同格式），给对比图用。
//! `cargo run -p bh-formula --example formula_dump -- <标准 formulas.json> <输出 json>`
fn main() {
    let mut a = std::env::args().skip(1);
    let src = a.next().expect("参数 1：Java 导出的 formulas.json");
    let dst = a.next().expect("参数 2：输出路径");
    let java: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(src).unwrap()).unwrap();
    let mut out = Vec::new();
    for j in &java {
        let latex = j["latex"].as_str().unwrap();
        let size = j["sizeMm"].as_f64().unwrap();
        match bh_formula::outline_mm(latex, size) {
            Ok(f) => {
                println!("{latex}  {:.2} x {:.2} mm（Java {:.2} x {:.2}），{} 条", f.width, f.height, j["width"].as_f64().unwrap(), j["height"].as_f64().unwrap(), f.paths.len());
                out.push(serde_json::json!({"latex": latex, "sizeMm": size, "width": f.width, "height": f.height, "paths": f.paths}));
            }
            Err(e) => {
                println!("{latex}  出错：{e}");
                out.push(serde_json::json!({"latex": latex, "error": e}));
            }
        }
    }
    std::fs::write(dst, serde_json::to_string(&out).unwrap()).unwrap();
}
