//! 用真模型跑本地识别。模型不进 git：放在 `BH_OCR_MODELS`（默认 `target/models`），
//! 没有就跳过（打印一行说明），不算失败。

use bh_ocr::local::{self, Tier};
use std::path::PathBuf;

fn models() -> Option<PathBuf> {
    let d = PathBuf::from(std::env::var("BH_OCR_MODELS").unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/models").into()));
    if local::have(&d, &local::FAST) && local::runtime_dll(&d).is_some() {
        Some(d)
    } else {
        eprintln!("跳过：{} 里没有本地模型", d.display());
        None
    }
}

fn rgba(name: &str) -> (Vec<u8>, u32, u32) {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name);
    let im = image::open(p).unwrap().to_rgba8();
    let (w, h) = im.dimensions();
    (im.into_raw(), w, h)
}

#[test]
fn printed_text_is_read_locally() {
    let Some(d) = models() else { return };
    let (px, w, h) = rgba("print6.png");
    let truth: Vec<String> = include_str!("data/print6.txt").lines().map(String::from).collect();
    for tier in [Tier::Fast, Tier::Accurate] {
        if tier == Tier::Accurate && !local::have(&d, &local::ACCURATE) {
            continue;
        }
        let doc = local::recognize(&px, w, h, &d, tier).unwrap();
        let got: Vec<String> = doc.lines.iter().map(|l| l.text.replace(' ', "")).collect();
        assert_eq!(got, truth, "{tier:?}");
        for l in &doc.lines {
            assert_eq!(l.chars.len(), l.text.chars().filter(|c| !c.is_whitespace()).count());
            assert!(l.conf > 0.8 && l.bbox[2] > l.bbox[0]);
        }
        assert!(doc.millis < 5000, "{tier:?} {} ms", doc.millis);
    }
}

#[test]
fn formulas_are_read_locally() {
    let Some(d) = models() else { return };
    if !local::have(&d, &local::FORMULA) {
        return;
    }
    let want = [
        ("f004", "x_1+x_2=-\\frac{b}{a},\\quad x_1x_2=\\frac{c}{a}"),
        ("f019", "a^2=b^2+c^2-2bc\\cos A"),
        ("f026", "\\frac{x^2}{a^2}+\\frac{y^2}{b^2}=1\\quad(a>b>0)"),
        ("f037", "\\frac{dy}{dx}=\\frac{dy}{du}\\cdot\\frac{du}{dx}"),
    ];
    for (f, w0) in want {
        let (px, w, h) = rgba(&format!("{f}.png"));
        let t = local::formula(&px, w, h, &d, &|| false).unwrap();
        assert_eq!(t, w0, "{f}");
    }
}

/// 地址固定在提交号上：校验值写死了，不能跟着上游的最新版走。
#[test]
fn model_addresses_are_pinned() {
    for f in local::PACKS.iter().flat_map(|p| p.files) {
        let c = f.url.split("/resolve/").nth(1).and_then(|s| s.split('/').next()).unwrap();
        assert!(c.len() == 40 && c.bytes().all(|b| b.is_ascii_hexdigit()), "{}", f.url);
    }
}

/// 下载：从本机假服务器下，校验对了才留下；坏的丢掉；已经有的不再下。
#[test]
fn packs_download_with_checksum() {
    use std::io::{Read, Write};
    let body: &'static [u8] = b"fake onnx model bytes";
    let srv = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = srv.local_addr().unwrap().port();
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let h2 = hits.clone();
    std::thread::spawn(move || {
        for s in srv.incoming() {
            let Ok(mut s) = s else { continue };
            let mut buf = [0u8; 2048];
            let n = s.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            h2.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let b: &[u8] = if req.starts_with("GET /bad") { b"corrupted" } else { body };
            if req.starts_with("GET /none") {
                let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                continue;
            }
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", b.len());
            let _ = s.write_all(b);
        }
    });
    let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
    let sha = leak(local::sha256_hex(body));
    let good = local::Pack {
        id: "t",
        name: "测试",
        license: "",
        files: Box::leak(Box::new([local::File { path: "t/a.onnx", url: leak(format!("http://127.0.0.1:{port}/a")), sha256: sha, size: body.len() as u64 }])),
    };
    let bad = local::Pack {
        id: "b",
        name: "测试",
        license: "",
        files: Box::leak(Box::new([local::File { path: "b/a.onnx", url: leak(format!("http://127.0.0.1:{port}/bad")), sha256: sha, size: body.len() as u64 }])),
    };
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("bh-ocr-dl");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!local::have(&dir, &good));
    local::download(&dir, &good, &mut |_, _, _| true).unwrap();
    assert!(local::have(&dir, &good));
    assert_eq!(std::fs::read(dir.join("t/a.onnx")).unwrap(), body);
    let n = hits.load(std::sync::atomic::Ordering::Relaxed);
    local::download(&dir, &good, &mut |_, _, _| true).unwrap();
    assert_eq!(hits.load(std::sync::atomic::Ordering::Relaxed), n, "已经有的不该再下");
    let n = hits.load(std::sync::atomic::Ordering::Relaxed);
    let e = local::download(&dir, &bad, &mut |_, _, _| true).unwrap_err();
    assert!(e.contains("校验不对"), "{e}");
    assert_eq!(hits.load(std::sync::atomic::Ordering::Relaxed) - n, 4, "校验不对要重下几回");
    assert!(!dir.join("b/a.onnx").exists() && !dir.join("b/a.part").exists());
    // 说明文件下不下来不算失败，也不算没装好
    let noted = local::Pack {
        id: "n",
        name: "测试",
        license: "",
        files: Box::leak(Box::new([
            local::File { path: "t/README.md", url: leak(format!("http://127.0.0.1:{port}/none")), sha256: "", size: 9 },
            local::File { path: "t/a.onnx", url: leak(format!("http://127.0.0.1:{port}/a")), sha256: sha, size: body.len() as u64 },
        ])),
    };
    local::download(&dir, &noted, &mut |_, _, _| true).unwrap();
    assert!(local::have(&dir, &noted) && !dir.join("t/README.md").exists());
    // 中途停：不留半个文件
    let _ = std::fs::remove_dir_all(dir.join("t"));
    assert_eq!(local::download(&dir, &good, &mut |_, _, _| false).unwrap_err(), local::STOPPED);
    assert!(!dir.join("t/a.onnx").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// 线稿模型：白底上一个深色圆，画出来是白底黑线，线在圆边上，圆心和空白处是白的。
#[test]
fn lineart_model_draws_outlines() {
    let d = PathBuf::from(std::env::var("BH_OCR_MODELS").unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/models").into()));
    if !local::have(&d, &local::LINEART) || local::runtime_dll(&d).is_none() {
        eprintln!("跳过：{} 里没有线稿模型", d.display());
        return;
    }
    let (w, h) = (256usize, 200usize);
    let mut px = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            let inside = (x as f32 - 128.0).hypot(y as f32 - 100.0) < 60.0;
            px.extend(if inside { [70u8, 90, 160] } else { [240, 235, 225] });
        }
    }
    let g = local::sketch(&d, &px, w, h).unwrap();
    assert_eq!(g.len(), w * h);
    // 圆右边那条边附近最黑的一点
    let edge = (183..194).map(|x| g[100 * w + x]).min().unwrap();
    assert!(edge < 170 && g[100 * w + 128] > 225 && g[20 * w + 20] > 225, "{edge} {} {}", g[100 * w + 128], g[20 * w + 20]);
    assert!(local::sketch(&d, &px, w, h - 1).is_err());
}

/// 看效果用：`BH_SKETCH_JOB` 是「原图 输出PNG」，按线稿窗口同样的缩放跑一遍模型，把稿子存下来。
#[test]
#[ignore = "看效果用"]
fn lineart_sketch_dump() {
    let d = PathBuf::from(std::env::var("BH_OCR_MODELS").unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/models").into()));
    let job = std::env::var("BH_SKETCH_JOB").unwrap();
    let (src, out) = job.split_once(' ').unwrap();
    let img = image::open(src).unwrap().to_rgb8();
    let long = img.width().max(img.height()) as f32;
    let k = (long * 2.0).clamp(640.0, 1024.0) / long;
    let four = |v: u32| ((v as f32 * k / 4.0).round() as u32 * 4).max(16);
    let part = image::imageops::resize(&img, four(img.width()), four(img.height()), image::imageops::FilterType::Lanczos3);
    let (w, h) = (part.width() as usize, part.height() as usize);
    let g = local::sketch(&d, &part, w, h).unwrap();
    image::GrayImage::from_raw(w as u32, h as u32, g).unwrap().save(out).unwrap();
}
