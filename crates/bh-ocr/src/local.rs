//! 本地识别：文字用 PP-OCRv5，公式用 pix2text-mfr，都在本机用 ONNX Runtime 跑：断网能用、不花钱、图片不出本机。
//!
//! 模型不随程序带，你在设置里点「下载」才从 Hugging Face 下，核对 SHA-256 后放进本地模型目录；
//! 推理库 `onnxruntime.dll` 随程序带（放在模型目录或程序旁边），运行时才加载，没有它也不影响别的功能。
//!
//! 位置仍以本机找的行框（[`crate::lines`]）为准：模型找到的文字块落进哪一行，就认成那一行的字，
//! 这样后面拿到的行框和云端识别时一模一样。

use crate::lines::{self, split_chars, split_slanted, Gray, Region, Slant};
use crate::{OcrChar, OcrDoc, OcrLine};
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::Tensor;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// 本地文字识别用哪一档。
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum Tier {
    /// 手机版模型：一页一两秒。
    #[default]
    Fast,
    /// 先用手机版认，没把握的行再用服务端版模型重认（服务端版这台电脑上每行约 2 秒）。
    Accurate,
}

/// 要下载的一个文件。
pub struct File {
    /// 放在模型目录下的相对路径。
    pub path: &'static str,
    pub url: &'static str,
    /// 空串表示不校验（几 KB 的说明文件）。
    pub sha256: &'static str,
    pub size: u64,
}

impl File {
    /// 说明文件：没有它照样能认字。
    fn is_note(&self) -> bool {
        self.path.ends_with(".md")
    }
}

/// 一组模型。
pub struct Pack {
    pub id: &'static str,
    pub name: &'static str,
    pub license: &'static str,
    pub files: &'static [File],
}

impl Pack {
    pub fn bytes(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
}

// 固定到提交号：校验值写死在这里，跟着上游最新版走的话，那边一更新就再也校验不过
macro_rules! hf {
    ($repo:literal, $commit:literal, $file:literal) => {
        concat!("https://huggingface.co/", $repo, "/resolve/", $commit, "/", $file)
    };
}

pub const FAST: Pack = Pack {
    id: "fast",
    name: "文字识别·快速（PP-OCRv5 手机版）",
    license: "Apache-2.0，PaddlePaddle",
    files: &[
        File { path: "fast/det.onnx", url: hf!("PaddlePaddle/PP-OCRv5_mobile_det_onnx", "e6f4fa85f00e168c862bc462aebca69eef9b3d3d", "inference.onnx"), sha256: "a431985659dc921974177a95adcfbb90fd9e51989a5e04d70d0b75f597b6e61d", size: 4_826_518 },
        File { path: "fast/rec.onnx", url: hf!("PaddlePaddle/PP-OCRv5_mobile_rec_onnx", "ed152b8b495f84de93cda5709d768548a9127622", "inference.onnx"), sha256: "da72dc72ca4dc220df0dfde68c1dedc31c58d3e76a25871122e5056227d50092", size: 16_534_782 },
        File { path: "fast/rec.yml", url: hf!("PaddlePaddle/PP-OCRv5_mobile_rec_onnx", "ed152b8b495f84de93cda5709d768548a9127622", "inference.yml"), sha256: "5dfeb2777f6d0db8177d8128a8acfcf6e6276dc4ac73ea3bf0dc06d6a5e85d8e", size: 148_345 },
        File { path: "fast/README.md", url: hf!("PaddlePaddle/PP-OCRv5_mobile_rec_onnx", "ed152b8b495f84de93cda5709d768548a9127622", "README.md"), sha256: "", size: 1_768 },
    ],
};

pub const ACCURATE: Pack = Pack {
    id: "accurate",
    name: "文字识别·精确（PP-OCRv5 服务端版）",
    license: "Apache-2.0，PaddlePaddle",
    files: &[
        File { path: "accurate/det.onnx", url: hf!("PaddlePaddle/PP-OCRv5_server_det_onnx", "dcf248c4dcc064c6d030db241255f9e8fbc6733a", "inference.onnx"), sha256: "10803475a591f7dc623e24670fb5752ec94d39a1f8cf069aac1b6f0ce19cfc85", size: 88_116_791 },
        File { path: "accurate/rec.onnx", url: hf!("PaddlePaddle/PP-OCRv5_server_rec_onnx", "b70df217f4fd99d14f970bad092cebe7d74cc4d1", "inference.onnx"), sha256: "d9dc333c9c7b042c6dffb8e33d72b6f65c9c1d463d0a3c2f78174fea55e94752", size: 84_503_027 },
        File { path: "accurate/rec.yml", url: hf!("PaddlePaddle/PP-OCRv5_server_rec_onnx", "b70df217f4fd99d14f970bad092cebe7d74cc4d1", "inference.yml"), sha256: "2c719dba044c4e2228aef8ff92f5f575394d75d24c16de096a33b7cfd902f66d", size: 148_345 },
    ],
};

pub const FORMULA: Pack = Pack {
    id: "formula",
    name: "公式识别（pix2text-mfr 1.5）",
    license: "MIT，breezedeus",
    files: &[
        File { path: "formula/encoder_model.onnx", url: hf!("breezedeus/pix2text-mfr-1.5", "1cef9f0bdcd6a4c63df7de1311fb0894593340cc", "encoder_model.onnx"), sha256: "080a3f660f08bc9ebcacdd96e34be6b6400f8c7e62d7cd0dd8251badc37f610b", size: 87_510_770 },
        File { path: "formula/decoder_model.onnx", url: hf!("breezedeus/pix2text-mfr-1.5", "1cef9f0bdcd6a4c63df7de1311fb0894593340cc", "decoder_model.onnx"), sha256: "917deb98e91a0453c5f234f58a0f32f9fb037de8527c7eb4ed394daf9e692f2a", size: 32_026_253 },
        File { path: "formula/tokenizer.json", url: hf!("breezedeus/pix2text-mfr-1.5", "1cef9f0bdcd6a4c63df7de1311fb0894593340cc", "tokenizer.json"), sha256: "4ffbeb2143e6a38324bb6111b7a8109530d38a076a8439aa5777535f0a32758a", size: 113_168 },
        File { path: "formula/README.md", url: hf!("breezedeus/pix2text-mfr-1.5", "1cef9f0bdcd6a4c63df7de1311fb0894593340cc", "README.md"), sha256: "", size: 9_441 },
    ],
};

pub const LINEART: Pack = Pack {
    id: "lineart",
    name: "图片转线稿（Informative Drawings 动漫风格）",
    license: "MIT，Caroline Chan 等",
    files: &[File {
        path: "lineart/anime.onnx",
        url: hf!("ipsilondev/informative-drawings-onnx", "8b82fc0163faed5e4e2c002c51cfa9cdaddee1cc", "anime.onnx"),
        sha256: "d0317ccb8713dfa45dbbfc6f51c038aa4d94d5ae4dd568eb0cfb8c2f91e3bd1c",
        size: 8_602_686,
    }],
};

pub const PACKS: [&Pack; 4] = [&FAST, &ACCURATE, &FORMULA, &LINEART];

/// 这组模型的文件都在（大小对得上；内容在下载时校验过）。
pub fn have(dir: &Path, p: &Pack) -> bool {
    p.files.iter().filter(|f| !f.is_note()).all(|f| std::fs::metadata(dir.join(f.path)).is_ok_and(|m| m.is_file() && (f.sha256.is_empty() || m.len() == f.size)))
}

/// 每个文件的内容都对（要整个读一遍，出错了查原因用）。
pub fn intact(dir: &Path, p: &Pack) -> bool {
    p.files.iter().all(|f| f.sha256.is_empty() || std::fs::read(dir.join(f.path)).is_ok_and(|b| sha256_hex(&b) == f.sha256))
}

/// 把这组模型从内存里放掉（正在推理的话等它跑完）。
pub fn unload(dir: &Path, p: &Pack) {
    if let Some(rt) = rt_lock().as_mut() {
        rt.sessions.retain(|k, _| !p.files.iter().any(|f| dir.join(f.path) == *k));
    }
}

/// 推理库在哪儿：模型目录，或者程序旁边。
pub fn runtime_dll(dir: &Path) -> Option<PathBuf> {
    let name = "onnxruntime.dll";
    let mut c = vec![dir.join(name)];
    if let Some(e) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        c.push(e.join(name));
    }
    c.into_iter().find(|p| p.is_file())
}

/// 下载一组模型。已经在、校验对的文件跳过；先写 `.part`，校验对了再改名。
/// `say(已下字节, 总字节, 正在下的文件)` 边下边报，返回假就停（回 [`STOPPED`]，下了一半的不留）。
pub fn download(dir: &Path, p: &Pack, say: &mut dyn FnMut(u64, u64, &str) -> bool) -> Result<(), String> {
    let total = p.bytes();
    let mut done = 0;
    for f in p.files {
        let out = dir.join(f.path);
        if !say(done, total, f.path) {
            return Err(STOPPED.into());
        }
        // 没写校验值的小文件（字表、词表）至少看一眼格式：代理、门户回的 200 网页不能当字表存下来
        let ok = |b: &[u8]| if f.sha256.is_empty() { looks_right(f.path, b) } else { sha256_hex(b) == f.sha256 };
        if std::fs::read(&out).is_ok_and(|b| (f.sha256.is_empty() || b.len() as u64 == f.size) && ok(&b)) {
            done += f.size;
            continue;
        }
        if let Some(d) = out.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("建不了模型目录 {}：{e}", d.display()))?;
        }
        // 网络（尤其走代理时）常有一下连不上、中途断开：每个文件最多试 4 回，校验不对也重下
        let mut last = String::new();
        let mut body = None;
        for k in 0..4u64 {
            if k > 0 {
                std::thread::sleep(std::time::Duration::from_millis(800 * k));
            }
            // 超时是每收一块数据最多等多久，不是整个文件：一分钟都没收到东西就算断了，重试
            match crate::net::request_with("GET", f.url, &[], &[], 60_000, &mut |got, _| say(done + got.min(f.size), total, f.path)) {
                Ok(r) if r.status == 200 && ok(&r.body) => {
                    body = Some(r.body);
                    break;
                }
                Ok(r) if r.status == 200 => last = format!("{} 下载下来校验不对（可能没下完或被改过），已丢弃，请重试", f.path),
                // 4xx 重试也没用
                Ok(r) if (400..500).contains(&r.status) && f.is_note() => break,
                Ok(r) if (400..500).contains(&r.status) => return Err(format!("下载 {} 失败：服务器回 HTTP {}", f.path, r.status)),
                Ok(r) => last = format!("下载 {} 失败：服务器回 HTTP {}", f.path, r.status),
                Err(crate::net::NetErr::Cancelled) => return Err(STOPPED.into()),
                Err(e) => last = format!("下载 {} 失败：{e}", f.path),
            }
        }
        let Some(body) = body else {
            // 说明文件下不下来不耽误用
            if f.is_note() {
                done += f.size;
                continue;
            }
            return Err(last);
        };
        let part = out.with_extension("part");
        std::fs::write(&part, &body).map_err(|e| format!("写不了 {}：{e}", part.display()))?;
        std::fs::rename(&part, &out).map_err(|e| format!("写不了 {}：{e}", out.display()))?;
        done += f.size;
    }
    say(total, total, "");
    Ok(())
}

pub const STOPPED: &str = "已停止下载";

/// 没有校验值的文件内容像不像样。
fn looks_right(path: &str, b: &[u8]) -> bool {
    let Ok(s) = std::str::from_utf8(b) else { return false };
    if path.ends_with(".yml") {
        parse_dict(s).len() >= 100
    } else if path.ends_with(".json") {
        serde_json::from_str::<serde_json::Value>(s).is_ok_and(|j| j["model"]["vocab"].is_object())
    } else {
        true
    }
}

// ---------------------------------------------------------------- 推理库和会话

struct Rt {
    /// 模型会话和上次用的时刻。
    sessions: HashMap<PathBuf, (Session, Instant)>,
}

/// 模型多久没用就从内存里放掉（精确档加公式模型能占好几百 MB；再用时重新加载，一个模型不到一秒）。
const IDLE: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// 后台每分钟看一眼，放掉久没用的模型。只起一个。
fn start_janitor() {
    static ON: std::sync::Once = std::sync::Once::new();
    ON.call_once(|| {
        let _ = std::thread::Builder::new().name("ocr-unload".into()).spawn(|| loop {
            std::thread::sleep(std::time::Duration::from_secs(60));
            let mut g = rt_lock();
            if let Some(rt) = g.as_mut() {
                rt.sessions.retain(|_, (_, t)| t.elapsed() < IDLE);
            }
        });
    });
}

static RT: Mutex<Option<Rt>> = Mutex::new(None);

/// 拿模型会话的锁。上一次推理中途出错（锁中毒）就把会话全放掉重来，不至于以后一直用不了。
fn rt_lock() -> std::sync::MutexGuard<'static, Option<Rt>> {
    RT.lock().unwrap_or_else(|e| {
        let mut g = e.into_inner();
        *g = None;
        RT.clear_poison();
        g
    })
}
static ENV: OnceLock<ort::environment::Environment> = OnceLock::new();

/// 加载推理库。没找到不记住，补上 dll 以后不用重开程序。
fn env(dir: &Path) -> Result<&'static ort::environment::Environment, String> {
    if let Some(e) = ENV.get() {
        return Ok(e);
    }
    let dll = runtime_dll(dir).ok_or_else(|| format!("缺推理库 onnxruntime.dll（应在 {} 或程序旁边）", dir.display()))?;
    let e = ort::init_from(&dll)
        .map_err(|e| format!("加载推理库失败：{e}"))?
        .with_name("bihui")
        .build()
        .map_err(|e| format!("推理库初始化失败：{e}"))?;
    Ok(ENV.get_or_init(|| e))
}

/// 拿一个模型的会话来跑（第一次用时加载，之后留在内存里）。
fn with<T>(dir: &Path, model: &str, f: impl FnOnce(&mut Session) -> Result<T, String>) -> Result<T, String> {
    let env = env(dir)?;
    let path = dir.join(model);
    let mut g = rt_lock();
    let rt = g.get_or_insert_with(|| Rt { sessions: HashMap::new() });
    start_janitor();
    if !rt.sessions.contains_key(&path) {
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8);
        let s = Session::builder(env)
            .and_then(|b| b.with_optimization_level(GraphOptimizationLevel::Level3).map_err(Into::into))
            .and_then(|b| b.with_intra_threads(threads).map_err(Into::into))
            .and_then(|mut b| b.commit_from_file(&path))
            .map_err(|e| format!("加载模型 {model} 失败：{e}"))?;
        rt.sessions.insert(path.clone(), (s, Instant::now()));
    }
    let (s, used) = rt.sessions.get_mut(&path).expect("刚放进去");
    *used = Instant::now();
    f(s)
}

fn run1(s: &mut Session, name: &str, shape: [usize; 4], data: Vec<f32>) -> Result<(Vec<usize>, Vec<f32>), String> {
    let t = Tensor::from_array((shape, data)).map_err(|e| e.to_string())?;
    let out = s.run(ort::inputs![name => t]).map_err(|e| format!("模型运行失败：{e}"))?;
    let (sh, v) = out[0].try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
    Ok((sh.iter().map(|&d| d.max(0) as usize).collect(), v.to_vec()))
}

// ---------------------------------------------------------------- 线稿

/// 把彩色图画成线稿：白底黑线的灰度图，和输入一样大。`rgb` 每像素三字节，宽高要是 4 的倍数。
pub fn sketch(dir: &Path, rgb: &[u8], w: usize, h: usize) -> Result<Vec<u8>, String> {
    if w < 16 || h < 16 || !w.is_multiple_of(4) || !h.is_multiple_of(4) || rgb.len() != w * h * 3 {
        return Err("图片大小不对".into());
    }
    let mut data = vec![0f32; w * h * 3];
    for (i, p) in rgb.as_chunks::<3>().0.iter().enumerate() {
        for c in 0..3 {
            data[c * w * h + i] = p[c] as f32 / 255.0;
        }
    }
    with(dir, LINEART.files[0].path, |s| {
        let t = Tensor::from_array(([1, 3, h, w], data)).map_err(|e| e.to_string())?;
        let out = s.run(ort::inputs![t]).map_err(|e| format!("线稿模型运行失败：{e}"))?;
        let (_, v) = out[0].try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
        if v.len() != w * h {
            return Err("线稿模型出来的大小不对".into());
        }
        Ok(v.iter().map(|&v| (v.clamp(0.0, 1.0) * 255.0).round() as u8).collect())
    })
}

// ---------------------------------------------------------------- 文字

/// 字表（`rec.yml` 里的 `character_dict`），前面加 CTC 的空白，后面加空格。
fn keys(dir: &Path, tier: &str) -> Result<&'static [String], String> {
    static K: OnceLock<Mutex<HashMap<String, &'static [String]>>> = OnceLock::new();
    let m = K.get_or_init(Default::default);
    let mut m = m.lock().map_err(|_| "字表读不了")?;
    if let Some(k) = m.get(tier) {
        return Ok(k);
    }
    let y = std::fs::read_to_string(dir.join(tier).join("rec.yml")).map_err(|e| format!("读不了字表：{e}"))?;
    let k = parse_dict(&y);
    if k.len() < 100 {
        // 坏字表删掉：重新下载时才会补上（已有的文件下载会跳过）
        let _ = std::fs::remove_file(dir.join(tier).join("rec.yml"));
        return Err("字表不对，已删掉，到「本地模型」里重新下载".into());
    }
    let k: &'static [String] = Box::leak(k.into_boxed_slice());
    m.insert(tier.to_string(), k);
    Ok(k)
}

fn parse_dict(yml: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut on = false;
    for l in yml.lines() {
        if l.trim_end() == "  character_dict:" {
            on = true;
            continue;
        }
        if !on {
            continue;
        }
        let Some(v) = l.strip_prefix("  - ") else { break };
        let v = if v.len() >= 2 && v.starts_with('\'') && v.ends_with('\'') {
            v[1..v.len() - 1].replace("''", "'")
        } else {
            v.to_string()
        };
        out.push(v);
    }
    out.push(" ".into());
    out
}

/// 是不是 GB2312 里的汉字（国标简体常用字）。
fn gb2312_hanzi(c: char) -> bool {
    let mut b = [0u8; 4];
    let (e, _, bad) = encoding_rs::GBK.encode(c.encode_utf8(&mut b));
    !bad && e.len() == 2 && (0xB0..=0xF7).contains(&e[0]) && e[1] >= 0xA1
}

fn is_hanzi(s: &str) -> bool {
    let mut it = s.chars();
    matches!((it.next(), it.next()), (Some(c), None) if ('\u{4E00}'..='\u{9FFF}').contains(&c))
}

/// CTC 解码。模型偶尔把简体字认成长得很像的繁体字（脚 → 腳），候选里有接近的简体字就换成简体。
fn ctc(probs: &[f32], steps: usize, n: usize, keys: &[String]) -> (String, Vec<f32>) {
    let mut text = String::new();
    let mut conf = Vec::new();
    let mut last = 0;
    for t in 0..steps {
        let row = &probs[t * n..(t + 1) * n];
        let (mut k, mut p) = (0, f32::MIN);
        for (i, &v) in row.iter().enumerate() {
            if v > p {
                (k, p) = (i, v);
            }
        }
        if k != 0 && k < keys.len() && is_hanzi(&keys[k]) && !keys[k].chars().all(gb2312_hanzi) {
            let mut alt: Vec<(usize, f32)> = row.iter().copied().enumerate().filter(|&(i, v)| i != k && v >= 0.02 * p).collect();
            alt.sort_by(|a, b| b.1.total_cmp(&a.1));
            if let Some(&(i, v)) = alt.iter().take(5).find(|&&(i, _)| i < keys.len() && is_hanzi(&keys[i]) && keys[i].chars().all(gb2312_hanzi)) {
                (k, p) = (i, v.max(p * 0.9));
            }
        }
        if k != 0 && k != last && k < keys.len() {
            // 一项可能不止一个字（国旗之类）：每个字各记一份，后面按字对得上
            text.push_str(&keys[k]);
            conf.extend(std::iter::repeat_n(p, keys[k].chars().count()));
        }
        last = k;
    }
    (text, conf)
}

struct Rgb<'a> {
    px: &'a [u8],
    w: u32,
    h: u32,
}

/// 双线性取一块缩放成 `ow × oh`，按 BGR 排成 CHW，再做 `(v/255 - mean)/std`。
fn chw(img: &Rgb, r: [f32; 4], ow: usize, oh: usize, mean: [f32; 3], std: [f32; 3]) -> Vec<f32> {
    let mut out = vec![0f32; 3 * ow * oh];
    let (sx, sy) = ((r[2] - r[0]) / ow as f32, (r[3] - r[1]) / oh as f32);
    let (w, h) = (img.w as usize, img.h as usize);
    for y in 0..oh {
        let fy = (r[1] + (y as f32 + 0.5) * sy - 0.5).clamp(0.0, (h - 1) as f32);
        let (y0, ty) = (fy as usize, fy.fract());
        let y1 = (y0 + 1).min(h - 1);
        for x in 0..ow {
            let fx = (r[0] + (x as f32 + 0.5) * sx - 0.5).clamp(0.0, (w - 1) as f32);
            let (x0, tx) = (fx as usize, fx.fract());
            let x1 = (x0 + 1).min(w - 1);
            for c in 0..3 {
                let g = |xx: usize, yy: usize| img.px[(yy * w + xx) * 3 + (2 - c)] as f32;
                let v = (g(x0, y0) * (1.0 - tx) + g(x1, y0) * tx) * (1.0 - ty) + (g(x0, y1) * (1.0 - tx) + g(x1, y1) * tx) * ty;
                out[c * ow * oh + y * ow + x] = (v / 255.0 - mean[c]) / std[c];
            }
        }
    }
    out
}

/// 把很长的横向墨线（画的线、下划线）涂白：压在线上的字才认得出、不被切成上下两半。
fn erase_rules(rgb: &mut [u8], gray: &[u8], w: u32, h: u32) {
    let ink = lines::binarize(gray, w, h);
    let long = (w / 12).max(80) as usize;
    for y in 0..h as usize {
        let row = &ink[y * w as usize..(y + 1) * w as usize];
        let mut x = 0;
        while x < row.len() {
            if !row[x] {
                x += 1;
                continue;
            }
            let s = x;
            while x < row.len() && row[x] {
                x += 1;
            }
            if x - s >= long {
                rgb[(y * w as usize + s) * 3..(y * w as usize + x) * 3].fill(255);
            }
        }
    }
}

/// 一串点沿哪个方向又长又窄。斜得明显、确实是一长条才算斜行（`pad` 是往外扩多少）。
fn slant_of(pts: &[[f32; 2]], pad: impl Fn(f32, f32) -> f32) -> Option<Slant> {
    let n = pts.len() as f32;
    let m = pts.iter().fold([0f32; 2], |a, p| [a[0] + p[0] / n, a[1] + p[1] / n]);
    let c = pts.iter().fold([0f32; 3], |a, p| {
        let (x, y) = (p[0] - m[0], p[1] - m[1]);
        [a[0] + x * x / n, a[1] + x * y / n, a[2] + y * y / n]
    });
    let deg = (0.5 * (2.0 * c[1]).atan2(c[0] - c[2])).to_degrees();
    if !(6.0..60.0).contains(&deg.abs()) {
        return None;
    }
    let s0 = Slant { deg, c: m, len: 0.0, h: 0.0 };
    let r = pts.iter().map(|p| s0.to_line(*p)).fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |a, p| [a[0].min(p[0]), a[1].min(p[1]), a[2].max(p[0]), a[3].max(p[1])]);
    let (len, h) = (r[2] - r[0], r[3] - r[1]);
    let flat = pts.iter().fold([f32::MAX, f32::MIN], |a, p| [a[0].min(p[1]), a[1].max(p[1])]);
    if len < 2.2 * h || flat[1] - flat[0] < 1.3 * h {
        return None;
    }
    let d = pad(len, h);
    Some(Slant { deg, c: s0.to_page([(r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0]), len: len + 2.0 * d, h: h + 2.0 * d })
}

/// 斜行转正剪下来（彩色），给认字模型看。
fn upright_rgb(img: &Rgb, s: &Slant) -> (Vec<u8>, u32, u32) {
    let (w, h) = ((s.len.round() as u32).max(2), (s.h.round() as u32).max(2));
    let mut out = vec![255u8; (w * h * 3) as usize];
    for y in 0..h {
        for x in 0..w {
            let p = s.to_page([x as f32 + 0.5, y as f32 + 0.5]);
            let (fx, fy) = (p[0] - 0.5, p[1] - 0.5);
            if fx < 0.0 || fy < 0.0 || fx > (img.w - 1) as f32 || fy > (img.h - 1) as f32 {
                continue;
            }
            let (x0, y0) = (fx as u32, fy as u32);
            let (x1, y1) = ((x0 + 1).min(img.w - 1), (y0 + 1).min(img.h - 1));
            let (tx, ty) = (fx.fract(), fy.fract());
            for c in 0..3 {
                let g = |xx: u32, yy: u32| img.px[((yy * img.w + xx) * 3 + c) as usize] as f32;
                let v = (g(x0, y0) * (1.0 - tx) + g(x1, y0) * tx) * (1.0 - ty) + (g(x0, y1) * (1.0 - tx) + g(x1, y1) * tx) * ty;
                out[((y * w + x) * 3 + c) as usize] = v as u8;
            }
        }
    }
    (out, w, h)
}

/// 找到的一块文字。
struct Det {
    bbox: [f32; 4],
    slant: Option<Slant>,
}

/// 找文字块（DB），原图像素。
fn detect(dir: &Path, model: &str, img: &Rgb) -> Result<Vec<Det>, String> {
    let (w, h) = (img.w as f32, img.h as f32);
    let s = (960.0 / w.max(h)).min(1.0);
    let r32 = |v: f32| (((v * s) / 32.0).round() as usize).max(1) * 32;
    let (nw, nh) = (r32(w), r32(h));
    let x = chw(img, [0.0, 0.0, w, h], nw, nh, [0.485, 0.456, 0.406], [0.229, 0.224, 0.225]);
    let (sh, p) = with(dir, model, |sess| run1(sess, "x", [1, 3, nh, nw], x))?;
    let (ph, pw) = (sh[2], sh[3]);
    // 0.3 二值化后连通块，块里平均把握不到 0.6 的不要；框按面积 / 周长往外扩（DB 的 unclip，比例 1.5）
    let mut lab = vec![0u32; ph * pw];
    let mut out = Vec::new();
    let mut stack = Vec::new();
    let mut id = 0;
    for start in 0..ph * pw {
        if lab[start] != 0 || p[start] <= 0.3 {
            continue;
        }
        id += 1;
        lab[start] = id;
        stack.push(start);
        let mut pts: Vec<[f32; 2]> = Vec::new();
        let (mut x0, mut y0, mut x1, mut y1, mut sum, mut n) = (pw, ph, 0, 0, 0f32, 0f32);
        while let Some(i) = stack.pop() {
            let (x, y) = (i % pw, i / pw);
            pts.push([(x as f32 + 0.5) * w / pw as f32, (y as f32 + 0.5) * h / ph as f32]);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
            sum += p[i];
            n += 1.0;
            let mut push = |j: usize| {
                if lab[j] == 0 && p[j] > 0.3 {
                    lab[j] = id;
                    stack.push(j);
                }
            };
            if x > 0 {
                push(i - 1);
            }
            if x + 1 < pw {
                push(i + 1);
            }
            if y > 0 {
                push(i - pw);
            }
            if y + 1 < ph {
                push(i + pw);
            }
        }
        let (bw, bh) = ((x1 - x0 + 1) as f32, (y1 - y0 + 1) as f32);
        if bw.min(bh) < 3.0 || sum / n < 0.6 {
            continue;
        }
        let d = bw * bh * 1.5 / (2.0 * (bw + bh));
        let (fx, fy) = (w / pw as f32, h / ph as f32);
        out.push(Det {
            bbox: [((x0 as f32 - d) * fx).max(0.0), ((y0 as f32 - d) * fy).max(0.0), ((x1 as f32 + 1.0 + d) * fx).min(w), ((y1 as f32 + 1.0 + d) * fy).min(h)],
            slant: slant_of(&pts, |l, h| l * h * 1.5 / (2.0 * (l + h))),
        });
    }
    Ok(out)
}

/// 认一个文字块。高缩到 48，宽按比例。
fn read_box(dir: &Path, tier: &str, img: &Rgb, b: [f32; 4]) -> Result<(String, Vec<f32>), String> {
    let keys = keys(dir, tier)?;
    let (bw, bh) = (b[2] - b[0], b[3] - b[1]);
    if bw < 2.0 || bh < 2.0 {
        return Ok((String::new(), Vec::new()));
    }
    let ow = ((48.0 * bw / bh).ceil() as usize).clamp(16, 3200);
    let x = chw(img, b, ow, 48, [0.5; 3], [0.5; 3]);
    let (sh, p) = with(dir, &format!("{tier}/rec.onnx"), |s| run1(s, "x", [1, 3, 48, ow], x))?;
    Ok(ctc(&p, sh[1], sh[2], keys))
}

fn inter(a: [f32; 4], b: [f32; 4]) -> f32 {
    (a[2].min(b[2]) - a[0].max(b[0])).max(0.0) * (a[3].min(b[3]) - a[1].max(b[1])).max(0.0)
}

fn area(b: [f32; 4]) -> f32 {
    (b[2] - b[0]).max(0.0) * (b[3] - b[1]).max(0.0)
}

/// 一行的框：以模型找到的文字块为准，行框只用来补全边上的一点笔画。
/// 行框比文字块长出一大截的（同一排上还有插图、连线），多出来的不是字，不能算进来，不然插图会被当字擦掉。
fn line_box(region: [f32; 4], parts: &[[f32; 4]]) -> [f32; 4] {
    let p = parts.iter().copied().reduce(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]).unwrap_or(region);
    let near = 0.6 * (p[3] - p[1]);
    let pick = |r: f32, q: f32, out: f32| if out > 0.0 && out <= near { r } else { q };
    [pick(region[0], p[0], p[0] - region[0]), pick(region[1], p[1], p[1] - region[1]), pick(region[2], p[2], region[2] - p[2]), pick(region[3], p[3], region[3] - p[3])]
}

/// 认字时图的长边最多这么大：再大字也认不得更准，内存却成倍涨（4800 万像素的照片要吃 1GB 多）。
const MAX_SIDE: u32 = 3000;

/// 本地认字。
pub fn recognize(rgba: &[u8], w: u32, h: u32, dir: &Path, tier: Tier) -> Result<OcrDoc, String> {
    recognize_until(rgba, w, h, dir, tier, &|| false)
}

/// 同 [`recognize`]，每认一行看一眼 `stop`，返回真就停（精确档一行要两秒，一页等不起）。
pub fn recognize_until(rgba: &[u8], w: u32, h: u32, dir: &Path, tier: Tier, stop: &dyn Fn() -> bool) -> Result<OcrDoc, String> {
    if !have(dir, &FAST) {
        return Err(crate::LOCAL_MISSING.into());
    }
    if (w as usize) * (h as usize) * 4 > rgba.len() {
        return Err("图片数据不完整".into());
    }
    if w < 8 || h < 8 {
        // 太小的图上不会有字（下面插值要 w-1、h-1）
        return Ok(OcrDoc { width: w, height: h, engine: "local".into(), model: "PP-OCRv5".into(), ..Default::default() });
    }
    if w.max(h) <= MAX_SIDE {
        return recognize_at(rgba, w, h, dir, tier, stop);
    }
    // 大图缩小了认，框再放回原图坐标
    let k = MAX_SIDE as f32 / w.max(h) as f32;
    let (sw, sh) = (((w as f32 * k).round() as u32).max(8), ((h as f32 * k).round() as u32).max(8));
    let small = shrink_rgba(rgba, w, h, sw, sh);
    let mut doc = recognize_at(&small, sw, sh, dir, tier, stop)?;
    let (fx, fy) = (w as f32 / sw as f32, h as f32 / sh as f32);
    let up = |b: &mut [f32; 4]| *b = [b[0] * fx, b[1] * fy, b[2] * fx, b[3] * fy];
    for l in &mut doc.lines {
        up(&mut l.bbox);
        l.slant = l.slant.map(|s| s.scaled(fx, fy));
        for c in &mut l.chars {
            up(&mut c.bbox);
        }
    }
    (doc.width, doc.height) = (w, h);
    Ok(doc)
}

/// 按块求平均缩小（缩小倍数大时比取点清楚，细笔画不会断）。
fn shrink_rgba(rgba: &[u8], w: u32, h: u32, sw: u32, sh: u32) -> Vec<u8> {
    let (w, h, sw, sh) = (w as usize, h as usize, sw as usize, sh as usize);
    let mut out = vec![0u8; sw * sh * 4];
    for y in 0..sh {
        let (y0, y1) = (y * h / sh, ((y + 1) * h / sh).max(y * h / sh + 1).min(h));
        for x in 0..sw {
            let (x0, x1) = (x * w / sw, ((x + 1) * w / sw).max(x * w / sw + 1).min(w));
            let mut acc = [0u32; 4];
            for yy in y0..y1 {
                for p in rgba[(yy * w + x0) * 4..(yy * w + x1) * 4].as_chunks::<4>().0 {
                    for c in 0..4 {
                        acc[c] += p[c] as u32;
                    }
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as u32;
            for c in 0..4 {
                out[(y * sw + x) * 4 + c] = (acc[c] / n) as u8;
            }
        }
    }
    out
}

fn recognize_at(rgba: &[u8], w: u32, h: u32, dir: &Path, tier: Tier, stop: &dyn Fn() -> bool) -> Result<OcrDoc, String> {
    let accurate = tier == Tier::Accurate && have(dir, &ACCURATE);
    let t = Instant::now();
    let gray = lines::gray_of(rgba);
    let g = Gray { px: &gray, w, h };
    let mut regions = lines::find_regions_until(&g, stop).ok_or(crate::HALTED)?;
    let vertical = lines::looks_vertical(&g, &regions);
    let mut rgb: Vec<u8> = rgba.as_chunks::<4>().0.iter().flat_map(|p| {
        let a = p[3] as u32;
        let m = |c: u8| ((c as u32 * a + 255 * (255 - a)) / 255) as u8;
        [m(p[0]), m(p[1]), m(p[2])]
    }).collect();
    erase_rules(&mut rgb, &gray, w, h);
    let img = Rgb { px: &rgb, w, h };
    let det_model = if accurate { "accurate/det.onnx" } else { "fast/det.onnx" };
    let mut dets = detect(dir, det_model, &img)?;
    dets.sort_by(|a, b| a.bbox[0].total_cmp(&b.bbox[0]));
    // 模型看出来是斜着的：自己算一行，落在它里面的本机行框不要了
    let slanted: Vec<Slant> = dets.iter().filter_map(|d| d.slant).collect();
    dets.retain(|d| d.slant.is_none());
    regions.retain(|r| {
        let c = [(r.bbox[0] + r.bbox[2]) / 2.0, (r.bbox[1] + r.bbox[3]) / 2.0];
        !slanted.iter().any(|s| {
            let p = s.to_line(c);
            p[0] >= 0.0 && p[1] >= 0.0 && p[0] <= s.len && p[1] <= s.h
        })
    });
    regions.extend(slanted.into_iter().map(|s| Region { bbox: s.hull(), slant: Some(s) }));
    // 文字块落进哪一行（大半面积在行框里）；没落进任何一行的，自己算一行
    let mut per: Vec<Vec<[f32; 4]>> = vec![Vec::new(); regions.len()];
    let mut loose = Vec::new();
    for Det { bbox: b, .. } in &dets {
        let best = (0..regions.len()).max_by(|&i, &j| inter(*b, regions[i].bbox).total_cmp(&inter(*b, regions[j].bbox)));
        match best {
            Some(i) if inter(*b, regions[i].bbox) >= 0.5 * area(*b) => per[i].push(*b),
            _ => loose.push(*b),
        }
    }
    let mut rows: Vec<(Region, Vec<[f32; 4]>)> = regions.iter().copied().zip(per).collect();
    rows.extend(loose.into_iter().map(|b| (Region { bbox: b, slant: None }, vec![b])));
    rows.sort_by(|a, b| (a.0.bbox[1] + a.0.bbox[3]).total_cmp(&(b.0.bbox[1] + b.0.bbox[3])));
    let mut out = Vec::new();
    for (Region { bbox: region, slant }, mut parts) in rows {
        if stop() {
            return Err(crate::HALTED.into());
        }
        // 斜行转正了整行认
        let up = slant.map(|s| upright_rgb(&img, &s));
        let img = match &up {
            Some((px, w, h)) => {
                parts = vec![[0.0, 0.0, *w as f32, *h as f32]];
                Rgb { px, w: *w, h: *h }
            }
            None => Rgb { px: &rgb, w, h },
        };
        let blind = parts.is_empty();
        if blind {
            // 模型没找到字的行（多半是图形或很淡的字）：整行认一次，有把握才要
            parts.push(region);
        }
        let read_all = |tier: &str, parts: &[[f32; 4]]| -> Result<(String, Vec<f32>), String> {
            let (mut text, mut conf) = (String::new(), Vec::new());
            for (k, b) in parts.iter().enumerate() {
                let (s, c) = read_box(dir, tier, &img, *b)?;
                if k > 0 && !text.is_empty() && !s.is_empty() && b[0] - parts[k - 1][2] > 0.6 * (b[3] - b[1]) {
                    text.push(' ');
                    conf.push(1.0);
                }
                text.push_str(&s);
                conf.extend(c);
            }
            Ok((text, conf))
        };
        let (mut text, mut conf) = read_all("fast", &parts)?;
        let mean = |c: &[f32]| if c.is_empty() { 0.0 } else { c.iter().sum::<f32>() / c.len() as f32 };
        if accurate && (mean(&conf) < 0.93 || conf.iter().any(|&c| c < 0.6)) {
            let (t2, c2) = read_all("accurate", &parts)?;
            if mean(&c2) > mean(&conf) {
                (text, conf) = (t2, c2);
            }
        }
        // 去掉两头的空格，每个字的把握跟着去，免得对错位
        let lead = text.chars().take_while(|c| c.is_whitespace()).count();
        let keep = text.trim().chars().count();
        let conf: Vec<f32> = conf.iter().copied().skip(lead).take(keep).collect();
        let text = text.trim().to_string();
        let m = mean(&conf);
        if text.is_empty() || ((blind || slant.is_some()) && m < 0.5) {
            continue;
        }
        let bbox = if slant.is_some() { region } else { line_box(region, &parts) };
        // 切出来的字不带空白：把握也去掉空白那几项再一一对上
        let solid: Vec<f32> = text.chars().zip(conf.iter()).filter(|(c, _)| !c.is_whitespace()).map(|(_, &v)| v).collect();
        let mut ci = solid.iter();
        let cs = match &slant {
            Some(s) => split_slanted(&g, s, &text),
            None => split_chars(&g, bbox, &text),
        };
        let chars = cs
            .into_iter()
            .map(|(c, b)| OcrChar { text: c.to_string(), bbox: b, conf: *ci.next().unwrap_or(&m) })
            .collect();
        out.push(OcrLine { text, bbox, conf: m, chars, slant, adrift: false });
    }
    Ok(OcrDoc {
        width: w,
        height: h,
        engine: "local".into(),
        model: match (accurate, tier) {
            (true, _) => "PP-OCRv5（精确）".into(),
            // 选了精确档但没下载：照快速档认，并在结果上说一声
            (false, Tier::Accurate) => "PP-OCRv5（快速；精确档没下载）".into(),
            _ => "PP-OCRv5（快速）".into(),
        },
        lines: out,
        usage: None,
        millis: t.elapsed().as_millis() as u64,
        cut: false,
        bad: 0,
        vertical,
    })
}

// ---------------------------------------------------------------- 公式

/// GPT-2 的字节表：词表里每个「字」对应一个字节。
fn byte_of() -> &'static HashMap<char, u8> {
    static T: OnceLock<HashMap<char, u8>> = OnceLock::new();
    T.get_or_init(|| {
        let mut bs: Vec<u32> = (b'!' as u32..=b'~' as u32).chain(0xA1..=0xAC).chain(0xAE..=0xFF).collect();
        let mut cs = bs.clone();
        let mut n = 0;
        for b in 0..256 {
            if !bs.contains(&b) {
                bs.push(b);
                cs.push(256 + n);
                n += 1;
            }
        }
        bs.into_iter().zip(cs).filter_map(|(b, c)| Some((char::from_u32(c)?, b as u8))).collect()
    })
}

fn vocab(dir: &Path) -> Result<&'static [String], String> {
    // 只记住读成功的：读坏了的修好以后不用重开程序
    static V: OnceLock<Vec<String>> = OnceLock::new();
    if let Some(v) = V.get() {
        return Ok(v);
    }
    let p = dir.join("formula/tokenizer.json");
    let s = std::fs::read_to_string(&p).map_err(|e| format!("读不了公式词表：{e}"))?;
    let bad = || {
        let _ = std::fs::remove_file(&p);
        "公式词表坏了，已删掉，到「本地模型」里重新下载".to_string()
    };
    let j: serde_json::Value = serde_json::from_str(&s).map_err(|_| bad())?;
    let m = j["model"]["vocab"].as_object().ok_or_else(bad)?;
    let mut v = vec![String::new(); m.len()];
    for (k, i) in m {
        if let Some(i) = i.as_u64().filter(|&i| (i as usize) < v.len()) {
            v[i as usize] = k.clone();
        }
    }
    Ok(V.get_or_init(|| v))
}

/// 本地认公式：图 → LaTeX（已整理成公式窗口能直接用的写法）。
pub fn formula(rgba: &[u8], w: u32, h: u32, dir: &Path, stop: &dyn Fn() -> bool) -> Result<String, String> {
    if !have(dir, &FORMULA) {
        return Err("本地公式识别要先在「设置 → 文字识别」里下载公式模型".into());
    }
    let voc = vocab(dir)?;
    // 四周留一点白，再拉成 384×384（模型就是这么训的，不保持比例）
    let pad = ((w.max(h) as f32) * 0.06).max(8.0) as u32;
    let (pw, ph) = (w + 2 * pad, h + 2 * pad);
    let mut rgb = vec![255u8; (pw * ph * 3) as usize];
    for y in 0..h {
        for x in 0..w {
            let p = &rgba[((y * w + x) * 4) as usize..][..4];
            let a = p[3] as u32;
            let o = (((y + pad) * pw + x + pad) * 3) as usize;
            for c in 0..3 {
                // 模型要 RGB；chw 按 BGR 取，这里先倒过来
                rgb[o + c] = ((p[2 - c] as u32 * a + 255 * (255 - a)) / 255) as u8;
            }
        }
    }
    let img = Rgb { px: &rgb, w: pw, h: ph };
    let x = chw(&img, [0.0, 0.0, pw as f32, ph as f32], 384, 384, [0.5; 3], [0.5; 3]);
    let (hs, hid) = with(dir, "formula/encoder_model.onnx", |s| run1(s, "pixel_values", [1, 3, 384, 384], x))?;
    let (seq, dim) = (hs[1], hs[2]);
    let mut ids: Vec<i64> = vec![1];
    with(dir, "formula/decoder_model.onnx", |s| {
        for _ in 0..400 {
            if stop() {
                return Err(crate::HALTED.into());
            }
            let ii = Tensor::from_array(([1usize, ids.len()], ids.clone())).map_err(|e| e.to_string())?;
            let hh = Tensor::from_array(([1usize, seq, dim], hid.clone())).map_err(|e| e.to_string())?;
            let out = s.run(ort::inputs!["input_ids" => ii, "encoder_hidden_states" => hh]).map_err(|e| format!("模型运行失败：{e}"))?;
            let (sh, lg) = out[0].try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
            let n = sh[2] as usize;
            let last = &lg[lg.len() - n..];
            let k = last.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).map_or(2, |(i, _)| i);
            if k == 2 {
                break;
            }
            ids.push(k as i64);
        }
        Ok(())
    })?;
    let b2 = byte_of();
    let bytes: Vec<u8> = ids[1..].iter().filter_map(|&i| voc.get(i as usize)).filter(|t| !t.starts_with('<')).flat_map(|t| t.chars().filter_map(|c| b2.get(&c).copied())).collect();
    let t = tidy(&String::from_utf8_lossy(&bytes));
    if t.is_empty() {
        return Err("没认出公式，换一张清楚点的图再试".into());
    }
    Ok(t)
}

/// 公式模型的输出写法很「机器」：`\operatorname { s i n }`、`\cfrac`、多包一层 `aligned`、`\left\{ matrix \right.`……
/// 整理成课本常见、公式窗口认得的写法，空格也收紧。
pub fn tidy(src: &str) -> String {
    // 先切成记号：命令、单个字符、空白
    let mut toks: Vec<String> = Vec::new();
    let cs: Vec<char> = src.chars().collect();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '\\' && i + 1 < cs.len() {
            let mut j = i + 1;
            if cs[j].is_ascii_alphabetic() {
                while j < cs.len() && cs[j].is_ascii_alphabetic() {
                    j += 1;
                }
                if j < cs.len() && cs[j] == '*' {
                    j += 1;
                }
            } else {
                j += 1;
            }
            toks.push(cs[i..j].iter().collect());
            i = j;
        } else {
            toks.push(c.to_string());
            i += 1;
        }
    }
    // \operatorname{s i n} → \sin；\operatorname{xyz} → \operatorname{xyz}
    let known = ["sin", "cos", "tan", "cot", "sec", "csc", "log", "ln", "lg", "lim", "max", "min", "det", "exp", "arcsin", "arccos", "arctan", "sinh", "cosh", "tanh", "sup", "inf", "gcd", "deg", "dim", "ker", "arg"];
    let mut t: Vec<String> = Vec::new();
    let mut k = 0;
    while k < toks.len() {
        let s = toks[k].as_str();
        if (s == "\\operatorname" || s == "\\operatorname*" || s == "\\mathrm") && toks.get(k + 1).is_some_and(|x| x == "{") {
            if let Some(e) = (k + 2..toks.len()).find(|&j| toks[j] == "}") {
                let word: String = toks[k + 2..e].concat();
                if word.chars().all(|c| c.is_ascii_alphabetic()) && !word.is_empty() {
                    if s != "\\mathrm" && known.contains(&word.as_str()) {
                        t.push(format!("\\{word}"));
                    } else {
                        t.push(format!("{s}{{{word}}}"));
                    }
                    k = e + 1;
                    continue;
                }
            }
        }
        let r = match s {
            "\\cfrac" | "\\dfrac" => "\\frac",
            "\\protect" | "\\displaystyle" | "\\textstyle" | "\\!" => "",
            "\\:" | "\\ " | "~" => "\\;",
            "\\lvert" | "\\rvert" | "\\vert" => "|",
            "\\lbrace" => "\\{",
            "\\rbrace" => "\\}",
            "\\boldsymbol" | "\\mathbf" | "\\bm" => "",
            "\\mathsf" => "\\mathrm",
            _ => s,
        };
        if !r.is_empty() {
            t.push(r.to_string());
        }
        k += 1;
    }
    // 连着三个以上的小空白（\, \;）就是一个 \quad
    let mut t2: Vec<String> = Vec::new();
    let mut k = 0;
    while k < t.len() {
        let sp = |x: &String| x == "\\," || x == "\\;";
        if sp(&t[k]) {
            let e = (k..t.len()).find(|&j| !sp(&t[j])).unwrap_or(t.len());
            // 模型爱在分数、字母前后加小空白，课本上没有；只留积分里 dx 前面那个
            if e - k >= 3 {
                t2.push("\\quad".into());
            } else if k > 0 && t.get(e).is_some_and(|x| x == "d") {
                t2.push("\\,".into());
            }
            k = e;
            continue;
        }
        t2.push(t[k].clone());
        k += 1;
    }
    let mut s = join(&t2);
    // ^{^{x}} → ^{x}（模型有时把撇号写成套两层上标）
    loop {
        let n = s.replace("^{^{\\prime}}", "'").replace("^{^{'}}", "'").replace("^{^'}", "'");
        if n == s {
            break;
        }
        s = n;
    }
    // ^{'} → '
    for p in ["^{'}", "^{\\prime}", "^'", "^\\prime"] {
        s = s.replace(p, "'");
    }
    // 只有一行的 aligned 外壳去掉
    if let Some(body) = s.strip_prefix("\\begin{aligned}").and_then(|r| r.strip_suffix("\\end{aligned}")) {
        let body = body.trim().trim_end_matches("\\\\").trim();
        if !body.contains("\\\\") {
            s = body.split('&').map(|c| strip_outer(c).replace("{}", "")).collect();
        }
    }
    // \left\{ \begin{matrix} … \end{matrix} \right. → cases；括号包着的 matrix → pmatrix / vmatrix / bmatrix
    for (l, r, env) in [("\\left\\{", "\\right.", "cases"), ("\\left(", "\\right)", "pmatrix"), ("\\left|", "\\right|", "vmatrix"), ("\\left[", "\\right]", "bmatrix")] {
        let from = format!("{l}\\begin{{matrix}}");
        while let Some(a) = s.find(&from) {
            let Some(b) = s[a..].find(&format!("\\end{{matrix}}{r}")).map(|b| a + b) else { break };
            let body = s[a + from.len()..b].trim().trim_end_matches("\\\\").trim().to_string();
            let body = if env == "cases" { body.replace(",&", ",") } else { body };
            s = format!("{}\\begin{{{env}}}{body}\\end{{{env}}}{}", &s[..a], &s[b + "\\end{matrix}".len() + r.len()..]);
        }
    }
    // 多行 matrix 末尾的 \\ 去掉
    s = s.replace("\\\\\\end{", "\\end{");
    // \underset{x\to\infty}{\lim} → \lim_{x\to\infty}
    for op in ["\\lim", "\\max", "\\min", "\\sup", "\\inf"] {
        let tail = format!("}}{{{op}}}");
        while let Some(a) = s.find("\\underset{") {
            let Some(b) = s[a..].find(&tail).map(|b| a + b) else { break };
            let sub = s[a + "\\underset{".len()..b].to_string();
            if sub.contains('{') {
                break;
            }
            s = format!("{}{op}_{{{sub}}}{}", &s[..a], &s[b + tail.len()..]);
        }
    }
    s = plain_delims(&s);
    strip_outer(s.trim())
}

/// 里面没有分数、求和、积分、矩阵这类高东西时，`\left( … \right)` 换成普通括号（课本上就是这么写的，排出来也一样高）。
fn plain_delims(s: &str) -> String {
    let tall = ["\\frac", "\\sum", "\\int", "\\oint", "\\iint", "\\begin", "\\prod", "\\binom", "\\sqrt"];
    let mut s = s.to_string();
    let mut from = 0;
    // `\leftarrow`、`\rightarrow` 不是括号
    let cmd = |s: &str, i: usize, c: &str| s[i..].starts_with(c) && !s[i + c.len()..].starts_with(|ch: char| ch.is_ascii_alphabetic());
    while let Some(a) = s[from..].match_indices("\\left").map(|(a, _)| a + from).find(|&a| cmd(&s, a, "\\left")) {
        // 配对的 \right
        let mut depth = 0;
        let mut i = a;
        let mut end = None;
        while i < s.len() {
            if cmd(&s, i, "\\left") {
                depth += 1;
                i += 5;
            } else if cmd(&s, i, "\\right") {
                depth -= 1;
                if depth == 0 {
                    end = Some(i);
                    break;
                }
                i += 6;
            } else {
                i += s[i..].chars().next().map_or(1, char::len_utf8);
            }
        }
        let Some(b) = end else { break };
        let open = s[a + 5..].chars().next().unwrap_or(' ');
        // `\left\right.` 这种中间没东西的：不动它，接着往后找
        if b < a + 5 + open.len_utf8() {
            from = a + 5;
            continue;
        }
        let close = s[b + 6..].chars().next().unwrap_or(' ');
        let inner = &s[a + 5 + open.len_utf8()..b];
        if matches!(open, '(' | '[' | '|') && matches!(close, ')' | ']' | '|') && !tall.iter().any(|t| inner.contains(t)) {
            let inner = if open == '|' { strip_outer(inner) } else { inner.to_string() };
            s = format!("{}{open}{inner}{close}{}", &s[..a], &s[b + 6 + close.len_utf8()..]);
            from = a;
        } else {
            from = a + 5;
        }
    }
    s
}

/// 整个包在一对 {} 里就拆掉。
fn strip_outer(s: &str) -> String {
    let s = s.trim();
    if s.starts_with('{') && s.ends_with('}') {
        let mut d = 0;
        for (i, c) in s.char_indices() {
            match c {
                '{' => d += 1,
                '}' => {
                    d -= 1;
                    if d == 0 && i != s.len() - 1 {
                        return s.to_string();
                    }
                }
                _ => {}
            }
        }
        return strip_outer(&s[1..s.len() - 1]);
    }
    s.to_string()
}

/// 记号拼回去：命令后面紧跟字母时才留一个空格，其余都挨着；单个字符的 {x} 拆成 x（`^{2}` → `^2`）。
fn join(t: &[String]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < t.len() {
        // {x} → x（只在 ^ _ 后面，别的地方的 {} 可能是参数）
        if (t[i] == "^" || t[i] == "_") && t.get(i + 1).is_some_and(|x| x == "{") && t.get(i + 3).is_some_and(|x| x == "}") && t[i + 2].chars().count() == 1 {
            out.push_str(&t[i]);
            out.push_str(&t[i + 2]);
            i += 4;
            continue;
        }
        let cur = &t[i];
        let prev_cmd = out.rfind('\\').is_some_and(|p| out[p + 1..].chars().all(|c| c.is_ascii_alphabetic()) && out.len() > p + 1);
        if prev_cmd && cur.chars().next().is_some_and(|c| c.is_ascii_alphanumeric()) {
            out.push(' ');
        }
        out.push_str(cur);
        i += 1;
    }
    out
}

// ---------------------------------------------------------------- SHA-256（核对下载）

pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let mut msg = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for block in msg.chunks(64) {
        let mut w = [0u32; 64];
        for (i, c) in block.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let mut v = h;
        for i in 0..64 {
            let s1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
            let ch = (v[4] & v[5]) ^ (!v[4] & v[6]);
            let t1 = v[7].wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
            let maj = (v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]);
            let t2 = s0.wrapping_add(maj);
            v = [t1.wrapping_add(t2), v[0], v[1], v[2], v[3].wrapping_add(t1), v[4], v[5], v[6]];
        }
        for (a, b) in h.iter_mut().zip(v) {
            *a = a.wrapping_add(b);
        }
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_known_values() {
        assert_eq!(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let long = vec![b'a'; 1_000_000];
        assert_eq!(sha256_hex(&long), "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
    }

    #[test]
    fn dict_is_parsed_with_quotes_and_emoji() {
        let y = "PostProcess:\n  name: CTCLabelDecode\n  character_dict:\n  - 　\n  - 一\n  - ''''\n  - '0'\n  - \\\n  - 🇩🇪\nOther: 1\n";
        let d = parse_dict(y);
        assert_eq!(d, vec!["", "　", "一", "'", "0", "\\", "🇩🇪", " "]);
    }

    #[test]
    fn traditional_lookalikes_become_simplified() {
        assert!(gb2312_hanzi('脚') && !gb2312_hanzi('腳') && gb2312_hanzi('滚') && !gb2312_hanzi('滾'));
        assert!(!gb2312_hanzi('A') && !gb2312_hanzi('，'));
        let keys: Vec<String> = ["", "腳", "脚", "步", " "].iter().map(|s| s.to_string()).collect();
        // 第 0 步：腳 0.6、脚 0.3 → 换成脚；第 1 步空白；第 2 步：步
        let p = [0.0, 0.6, 0.3, 0.1, 0.0, 0.9, 0.05, 0.03, 0.02, 0.0, 0.0, 0.0, 0.0, 0.95, 0.05];
        let (t, c) = ctc(&p, 3, 5, &keys);
        assert_eq!(t, "脚步");
        assert_eq!(c.len(), 2);
        // 没有像样的简体候选就照原样
        let p = [0.0, 0.99, 0.001, 0.009, 0.0];
        assert_eq!(ctc(&p, 1, 5, &keys).0, "腳");
    }

    #[test]
    fn formula_output_is_tidied() {
        let cases = [
            ("x _ { 1 } + x _ { 2 } = - \\cfrac { b } { a } \\, , \\quad x _ { 1 } x _ { 2 } = \\cfrac { c } { a }", "x_1+x_2=-\\frac{b}{a},\\quad x_1x_2=\\frac{c}{a}"),
            ("\\operatorname { s i n } ^ { 2 } { \\alpha } + \\operatorname { c o s } ^ { 2 } { \\alpha } = 1", "\\sin^2{\\alpha}+\\cos^2{\\alpha}=1"),
            ("\\operatorname* { l i m } _ { x \\to 0 } \\frac { \\operatorname { s i n } x } { x } = 1", "\\lim_{x\\to 0}\\frac{\\sin x}{x}=1"),
            ("\\begin{aligned} { \\sum _ { k = 1 } ^ { n } { k ^ { 2 } } } & { { } = \\frac { n ( n + 1 ) } { 6 } } \\\\ \\end{aligned}", "\\sum_{k=1}^n{k^2}=\\frac{n(n+1)}{6}"),
            ("\\left\\{ \\begin{matrix} { x + y = 5 } \\\\ { 2 x - y = 1 } \\\\ \\end{matrix} \\right.", "\\begin{cases}{x+y=5}\\\\{2x-y=1}\\end{cases}"),
            ("\\left( \\begin{matrix} { a } & { b } \\\\ { c } & { d } \\\\ \\end{matrix} \\right)", "\\begin{pmatrix}{a}&{b}\\\\{c}&{d}\\end{pmatrix}"),
            ("\\left( u v \\right) ^ { ^ { \\prime } } = u ^ { ^ { ' } } v", "(uv)'=u'v"),
            ("S _ { n } = \\frac { a } { 1 - q } \\; \\; \\; \\; ( q \\neq 1 )", "S_n=\\frac{a}{1-q}\\quad(q\\neq 1)"),
            ("\\int _ { a } ^ { b } f ( x ) \\, d x", "\\int_a^bf(x)\\,dx"),
            ("\\underset { x \\to \\infty } { \\operatorname* { l i m } } \\left( 1 + \\frac { 1 } { x } \\right) ^ { x }", "\\lim_{x\\to\\infty}\\left(1+\\frac{1}{x}\\right)^x"),
            ("\\left| { A \\cup B } \\right| = \\left\\lvert x \\right\\rvert", "|A\\cup B|=|x|"),
            ("\\protect ( x - a ) ^ { 2 } \\protect", "(x-a)^2"),
            ("\\boldsymbol { E } _ { k } = h \\boldsymbol { \\nu }", "{E}_k=h{\\nu}"),
        ];
        for (a, b) in cases {
            assert_eq!(tidy(a), b, "{a}");
        }
        // 中间没东西的 \left\right 不 panic；箭头不当括号配对
        let _ = tidy("\\left\\right. x");
        assert!(tidy("A \\leftarrow B \\rightarrow C").contains("\\leftarrow"));
    }

    #[test]
    fn each_char_gets_its_own_confidence() {
        let keys: Vec<String> = ["", "a", "🇩🇪", "b"].iter().map(|s| s.to_string()).collect();
        // 三步：a、国旗（两个字）、b
        let probs = [0.0, 0.9, 0.0, 0.0, 0.0, 0.0, 0.8, 0.0, 0.0, 0.0, 0.0, 0.7];
        let (t, c) = ctc(&probs, 3, 4, &keys);
        assert_eq!(t.chars().count(), c.len());
    }

    #[test]
    fn packs_are_complete() {
        for p in PACKS {
            assert!(p.files.iter().all(|f| f.url.starts_with("https://huggingface.co/")), "{}", p.id);
            assert!(p.files.iter().filter(|f| !f.path.ends_with(".md")).all(|f| f.sha256.len() == 64));
            assert!(p.bytes() > 1_000_000);
        }
        let d = Path::new("Z:/bh-ocr-no-such-dir");
        assert!(!have(d, &FAST));
    }
}
