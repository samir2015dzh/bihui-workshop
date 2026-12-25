//! 识别底座的测试：用本机假服务器代替云端，从不连真服务。

use super::*;
use crate::lines::tests::page;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

/// 假的 OpenAI 兼容服务：按顺序回 `(状态码, 内容, 先等多少毫秒)`，记下收到的请求。
fn serve(replies: Vec<(u16, String, u64)>) -> (String, Arc<Mutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}/v1", l.local_addr().unwrap().port());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = seen.clone();
    std::thread::spawn(move || {
        for (code, body, wait) in replies {
            let Ok((mut c, _)) = l.accept() else { return };
            let s2 = s2.clone();
            // 每个连接单独一条线程，慢回应不耽误后面的请求
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 65536];
                // 读完请求头和 Content-Length 那么长的内容
                loop {
                    let n = c.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    let s = String::from_utf8_lossy(&buf);
                    if let Some(i) = s.find("\r\n\r\n") {
                        let len = s[..i]
                            .lines()
                            .find_map(|l| {
                                l.to_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if buf.len() >= i + 4 + len {
                            break;
                        }
                    }
                }
                s2.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf).into_owned());
                std::thread::sleep(std::time::Duration::from_millis(wait));
                let msg = format!("HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = c.write_all(msg.as_bytes());
            });
        }
    });
    (url, seen)
}

fn reply(content: &str, p: u64, c: u64) -> String {
    serde_json::json!({"choices":[{"message":{"role":"assistant","content":content}}],"usage":{"prompt_tokens":p,"completion_tokens":c,"total_tokens":p+c}}).to_string()
}

fn rgba(px: &[u8]) -> Vec<u8> {
    px.iter().flat_map(|&g| [g, g, g, 255]).collect()
}

fn settings(url: &str, model: &str) -> Settings {
    Settings {
        cloud: CloudCfg {
            base_url: url.into(),
            model: model.into(),
            in_price: 1.0,
            out_price: 4.0,
            timeout_s: 10,
        },
        ..Default::default()
    }
}

#[test]
fn cloud_text_without_positions_lands_on_local_boxes() {
    let (px, w, h, truth) = page(&[8, 5, 12]);
    let (url, seen) = serve(vec![(
        200,
        reply(
            "床前明月光疑是地\n上霜举头望\n明月低头思故乡啊呀呀呀呀",
            1200,
            300,
        ),
        0,
    )]);
    let s = settings(&url, "PaddlePaddle/PaddleOCR-VL-1.5");
    let mut led = Ledger::default();
    let doc = recognize_cloud(&rgba(&px), w, h, &s, "sk-test-key", &mut led, &|| false).unwrap();
    assert_eq!(doc.lines.len(), 3);
    for (l, t) in doc.lines.iter().zip(&truth) {
        assert_eq!(l.chars.len(), t.len(), "{}", l.text);
        assert!(l.conf > 0.8, "{} {}", l.text, l.conf);
        for (c, b) in l.chars.iter().zip(t) {
            assert!(
                (c.bbox[0] - b[0]).abs() < 6.0 && (c.bbox[2] - b[2]).abs() < 6.0,
                "{} {:?} vs {b:?}",
                c.text,
                c.bbox
            );
        }
    }
    assert_eq!(doc.text().lines().nth(1), Some("上霜举头望"));
    // 用量和花费：1200×1 + 300×4 = 2400 / 百万
    let u = doc.usage.unwrap();
    assert!((u.yuan - 0.0024).abs() < 1e-9 && led.calls == 1 && (led.yuan - 0.0024).abs() < 1e-9);
    assert_eq!(led.month, this_month());
    // 发出去的请求：带密钥、模型、图片，提示词是 PaddleOCR 的
    let req = seen.lock().unwrap()[0].clone();
    assert!(req.starts_with("POST /v1/chat/completions"));
    assert!(req.contains("Authorization: Bearer sk-test-key"));
    assert!(
        req.contains("\"model\":\"PaddlePaddle/PaddleOCR-VL-1.5\"")
            && req.contains("data:image/jpeg;base64,")
            && req.contains("OCR:")
    );
}

#[test]
fn cloud_positions_snap_to_local_boxes() {
    let (px, w, h, truth) = page(&[8, 5]);
    // 云端给的框故意偏了一截（0～1000 归一化）
    let off = |b: [f32; 4]| {
        [
            b[0] / w as f32 * 1000.0 + 15.0,
            b[1] / h as f32 * 1000.0 + 20.0,
            b[2] / w as f32 * 1000.0 + 15.0,
            b[3] / h as f32 * 1000.0 + 20.0,
        ]
    };
    let (a, b) = (
        off(union(truth[0][0], truth[0][7])),
        off(union(truth[1][0], truth[1][4])),
    );
    let js = format!("[{{\"text\":\"一二三四五六七八\",\"bbox_2d\":{a:?}}},{{\"text\":\"九十一二三\",\"bbox_2d\":{b:?}}}]");
    let (url, _) = serve(vec![(200, reply(&js, 10, 10), 0)]);
    let doc = recognize_cloud(
        &rgba(&px),
        w,
        h,
        &settings(&url, "Qwen/Qwen3-VL-8B-Instruct"),
        "k",
        &mut Ledger::default(),
        &|| false,
    )
    .unwrap();
    assert_eq!(doc.lines.len(), 2);
    for (l, t) in doc.lines.iter().zip(&truth) {
        assert!(l.conf >= 0.75);
        assert!(
            (l.bbox[0] - t[0][0]).abs() < 6.0 && (l.bbox[1] - t[0][1]).abs() < 6.0,
            "{:?} vs {:?}",
            l.bbox,
            t[0]
        );
    }
}

#[test]
fn errors_are_clear_and_budget_stops_before_sending() {
    let (px, w, h, _) = page(&[3]);
    let img = rgba(&px);
    let (url, seen) = serve(vec![
        (401, r#"{"error":{"message":"Invalid token"}}"#.into(), 0),
        (429, r#"{"message":"rate limited"}"#.into(), 0),
        (200, reply("x", 1, 1), 4500),
        (200, "<html>not json</html>".into(), 0),
    ]);
    let mut s = settings(&url, "PaddlePaddle/PaddleOCR-VL-1.5");
    let mut led = Ledger::default();
    let e = recognize_cloud(&img, w, h, &s, "sk-wrong", &mut led, &|| false).unwrap_err();
    assert!(e.contains("密钥不对") && !e.contains("sk-wrong"), "{e}");
    assert!(recognize_cloud(&img, w, h, &s, "k", &mut led, &|| false)
        .unwrap_err()
        .contains("频繁"));
    s.cloud.timeout_s = 1;
    let t = Instant::now();
    let e = recognize_cloud(&img, w, h, &s, "k", &mut led, &|| false).unwrap_err();
    assert!(e.contains("超时") && t.elapsed().as_secs_f32() < 4.0, "{e}");
    s.cloud.timeout_s = 10;
    assert!(recognize_cloud(&img, w, h, &s, "k", &mut led, &|| false)
        .unwrap_err()
        .contains("看不懂"));
    assert_eq!(led.calls, 0, "失败的不记账");
    // 没密钥、到上限：都不发请求
    assert_eq!(
        recognize_cloud(&img, w, h, &s, " ", &mut led, &|| false).unwrap_err(),
        NO_KEY
    );
    led.yuan = 30.0;
    s.budget_yuan = 30.0;
    assert!(recognize_cloud(&img, w, h, &s, "k", &mut led, &|| false)
        .unwrap_err()
        .contains("上限"));
    assert_eq!(seen.lock().unwrap().len(), 4);
    // 换月清零
    led.month = "2000-01".into();
    led.roll(&this_month());
    assert_eq!(led.yuan, 0.0);
}

#[test]
fn list_models_and_unreachable_host() {
    let (url, seen) = serve(vec![(
        200,
        r#"{"object":"list","data":[{"id":"b/model"},{"id":"a/model"}]}"#.into(),
        0,
    )]);
    let cfg = CloudCfg {
        base_url: format!("{url}/"),
        ..Default::default()
    };
    assert_eq!(
        cloud::list_models(&cfg, "k").unwrap(),
        ["a/model", "b/model"]
    );
    assert!(seen.lock().unwrap()[0].starts_with("GET /v1/models"));
    // 端口没人听
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    let cfg = CloudCfg {
        base_url: format!("http://127.0.0.1:{port}/v1"),
        ..Default::default()
    };
    assert!(cloud::list_models(&cfg, "k")
        .unwrap_err()
        .contains("连不上"));
}

fn flat(bs: &[[f32; 4]]) -> Vec<Region> {
    bs.iter().map(|&bbox| Region { bbox, slant: None }).collect()
}

fn texts(ts: &[&str]) -> Vec<Piece> {
    ts.iter().map(|t| Piece { text: t.to_string(), bbox: None }).collect()
}

/// 没对上位置的行：标出来、没有逐字框、也不压在别的行上，后面不会拿它去擦原图。
#[test]
fn lines_without_a_place_are_marked_adrift() {
    let (px, w, h, _) = page(&[8, 5]);
    let g = Gray { px: &px, w, h };
    let regions = find_regions(&g);
    let got = align(&texts(&["床前明月光疑是地", "上霜举头望", "多出来的一行"]), &regions, &g);
    assert_eq!(got.iter().map(|l| l.adrift).collect::<Vec<_>>(), [false, false, true]);
    assert!(got[2].chars.is_empty() && got[2].bbox[1] > got[1].bbox[3], "{:?}", got[2]);
    // 给了位置的里头夹着一行没给的
    let b = |i: usize| Some(regions[i].bbox);
    let ps = vec![Piece { text: "床前明月光疑是地".into(), bbox: b(0) }, Piece { text: "没有位置".into(), bbox: None }, Piece { text: "上霜举头望".into(), bbox: b(1) }];
    let got = align(&ps, &regions, &g);
    assert_eq!(got.iter().map(|l| l.adrift).collect::<Vec<_>>(), [false, true, false]);
    assert_eq!(got[2].bbox, regions[1].bbox);
}

/// 云端把纸上的两三行接成一行回来：拆回各行，后面的行不会跟着错位。
#[test]
fn one_cloud_line_over_two_rows_is_split_back() {
    let (px, w, h, truth) = page(&[12, 12, 6]);
    let g = Gray { px: &px, w, h };
    let regions = find_regions(&g);
    let long = "一二三四五六七八九十甲乙丙丁戊己庚辛壬癸子丑寅卯";
    let got = align(&texts(&[long, "天地玄黄宇宙"]), &regions, &g);
    assert_eq!(got.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["一二三四五六七八九十甲乙", "丙丁戊己庚辛壬癸子丑寅卯", "天地玄黄宇宙"]);
    assert!(got.iter().all(|l| !l.adrift));
    assert!((got[2].bbox[1] - truth[2][0][1]).abs() < 6.0);
}

#[test]
fn order_alignment_handles_split_lines_and_pictures() {
    // 本机：第一行被拆成两段，中间多一块插图框，第三行正常
    let regions = flat(&[
        [0.0, 0.0, 200.0, 40.0],
        [260.0, 0.0, 420.0, 40.0],
        [0.0, 60.0, 600.0, 400.0],
        [0.0, 420.0, 200.0, 460.0],
    ]);
    let pieces: Vec<Piece> = ["一二三四五六七八九十", "甲乙丙丁五"]
        .iter()
        .map(|t| Piece {
            text: t.to_string(),
            bbox: None,
        })
        .collect();
    let r = by_order(&pieces, &regions);
    assert_eq!(r.len(), 2);
    assert_eq!(r[0].bbox, [0.0, 0.0, 420.0, 40.0]);
    assert_eq!(r[1].bbox, regions[3].bbox);
    // 多出来的文字没有框，把握很低
    let pieces: Vec<Piece> = ["一二三四五", "六七八九十", "多的"]
        .iter()
        .map(|t| Piece {
            text: t.to_string(),
            bbox: None,
        })
        .collect();
    let r = by_order(&pieces, &regions[3..]);
    assert_eq!(r.len(), 3);
    assert!(r.iter().filter(|x| x.adrift && x.conf <= 0.3).count() == 2);
}

#[test]
fn local_engine_asks_before_download_and_boxes_work_offline() {
    let s = Settings::default();
    assert_eq!(recognize_local(&[], 0, 0, &s, &|| false).unwrap_err(), LOCAL_MISSING);
    let (px, w, h, _) = page(&[4, 4]);
    let d = find_boxes(&rgba(&px), w, h);
    assert_eq!((d.engine.as_str(), d.lines.len()), ("boxes", 2));
    assert!(s.needs_consent());
    let s = Settings {
        consented: s.cloud.base_url.clone(),
        ..s
    };
    assert!(!s.needs_consent());
}

#[test]
fn formula_from_cloud_is_cleaned_and_charged() {
    let (px, w, h, _) = page(&[3]);
    let (url, seen) = serve(vec![(200, reply("```latex\nF=G\\frac{m_1m_2}{r^2}\n```", 500, 20), 0)]);
    let mut led = Ledger::default();
    let (t, u) = formula_cloud(&rgba(&px), w, h, &settings(&url, "PaddlePaddle/PaddleOCR-VL-1.5"), "k", &mut led, &|| false).unwrap();
    assert_eq!(t, "F=G\\frac{m_1m_2}{r^2}");
    assert_eq!((u.prompt_tokens, led.calls), (500, 1));
    assert!(seen.lock().unwrap()[0].contains("Formula Recognition:"));
}

#[test]
fn inline_formula_text_pairs_with_its_own_line() {
    // 第二行夹着分数：按 LaTeX 源码的字数算会太宽，被配到底下那根很宽的横线框上
    let regions = flat(&[[99.0, 59.0, 717.0, 102.0], [77.0, 128.0, 496.0, 205.0], [77.0, 779.0, 1164.0, 822.0]]);
    let pieces: Vec<cloud::Piece> = ["（2）给两个开关，但不与电源连接。", "原理：由 $I=\\frac{U}{R}$ 得 $R=\\frac{U}{I}$", "地幔"]
        .iter()
        .map(|t| cloud::Piece { text: t.to_string(), bbox: None })
        .collect();
    let got = by_order(&pieces, &regions);
    let boxes: Vec<[f32; 4]> = got.iter().map(|g| g.bbox).collect();
    assert_eq!(boxes, regions.iter().map(|r| r.bbox).collect::<Vec<_>>(), "{got:?}");
    assert!(math_w("I=\\frac{U}{R}") < 2.0 && math_w("I=\\frac{U}{R}") > 1.0);
}


/// 回答太长被截断：照样给出认到的部分，同时标出来。
#[test]
fn a_cut_answer_is_reported() {
    let (px, w, h, _) = page(&[8, 5]);
    let body = serde_json::json!({"choices":[{"finish_reason":"length","message":{"content":"床前明月光疑是地"}}],"usage":{"prompt_tokens":1,"completion_tokens":4096}}).to_string();
    let (url, _) = serve(vec![(200, body.clone(), 0), (200, body, 0)]);
    let s = settings(&url, "Qwen/Qwen3-VL-8B-Instruct");
    let mut led = Ledger::default();
    let d = recognize_cloud(&rgba(&px), w, h, &s, "k", &mut led, &|| false).unwrap();
    assert!(d.cut && d.lines.len() == 1);
    let e = formula_cloud(&rgba(&px), w, h, &s, "k", &mut led, &|| false).unwrap_err();
    assert!(e.contains("截断"), "{e}");
    assert_eq!(led.calls, 2, "截断的也花了钱，要记账");
}

/// 模型迟迟不回时点停止：马上停，不用等到超时。
#[test]
fn waiting_for_the_cloud_can_be_stopped() {
    let (px, w, h, _) = page(&[3]);
    let (url, seen) = serve(vec![(200, reply("一二三", 1, 1), 6000)]);
    let t = Instant::now();
    let mut led = Ledger::default();
    let seen2 = seen.clone();
    let e = recognize_cloud(&rgba(&px), w, h, &settings(&url, "x"), "k", &mut led, &move || !seen2.lock().unwrap().is_empty()).unwrap_err();
    assert!(e == HALTED, "{e}");
    assert!(t.elapsed().as_millis() < 4000, "{:?}", t.elapsed());
    assert_eq!(led.calls, 0);
}
