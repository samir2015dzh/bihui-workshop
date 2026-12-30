//! 文字识别：设置、密钥、本月用量，接在程序状态上。
//!
//! 设置几台机器共用一份，见 [`crate::common`]（会随设置导出，不含密钥）；
//! 密钥加密后放配置目录的 `secret/ocr-key.bin`，本月用量放旁边的 `ocr-usage.json`，几台机器共用一份，导出设置时跳过。

use crate::{common, SharedState};
pub use bh_ocr::cloud::{CloudCfg, Usage, SERVICES};
pub use bh_ocr::local::{Tier, STOPPED};
pub use bh_ocr::{Engine, Ledger, OcrChar, OcrDoc, OcrLine, Settings, HALTED, LOCAL_MISSING, NO_KEY};
pub use bh_ocr::net::is_plain;
use serde_json::Value;
use std::path::PathBuf;

fn extra<T: serde::de::DeserializeOwned + Default>(state: &SharedState, k: &str) -> T {
    state
        .inner
        .lock()
        .ok()
        .and_then(|i| i.profile.settings.extra.get(k).cloned())
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

fn put<T: serde::Serialize>(state: &SharedState, k: &str, v: &T) -> Result<(), String> {
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    inner
        .profile
        .settings
        .extra
        .insert(k.into(), serde_json::to_value(v).unwrap_or(Value::Null));
    Ok(())
}

/// 本地模型的默认目录：程序目录下的 `ocr`。
fn default_local_dir(state: &SharedState) -> Option<PathBuf> {
    Some(state.inner.lock().ok()?.app_dir.clone()?.join("ocr"))
}

pub fn settings(state: &SharedState) -> Settings {
    let v = common::get(state, common::OCR).ok().flatten();
    let mut s: Settings = v.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
    if s.local_dir.trim().is_empty() {
        if let Some(d) = default_local_dir(state) {
            s.local_dir = d.display().to_string();
        }
    }
    // 同意记录只认这台电脑上自己点的，不认导入的设置里带来的
    if let Some(c) = consent_path(state).and_then(|p| std::fs::read_to_string(p).ok()) {
        s.consented = c.trim().to_string();
    }
    s
}

fn consent_path(state: &SharedState) -> Option<PathBuf> {
    Some(key_path(state)?.with_file_name("ocr-consent.txt"))
}

fn write_consent(state: &SharedState, url: &str) -> Result<(), String> {
    let Some(p) = consent_path(state) else { return Ok(()) };
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("记不下同意：{e}"))?;
    }
    std::fs::write(p, url.trim()).map_err(|e| format!("记不下同意：{e}"))
}

/// 导入设置之前：把现在的同意记录定下来，导入的设置改了服务地址就得重新问。
pub fn pin_consent(state: &SharedState) -> Result<(), String> {
    if consent_path(state).is_some_and(|p| !p.exists()) {
        write_consent(state, &settings(state).consented)?;
    }
    Ok(())
}

pub fn set_settings(state: &SharedState, s: &Settings) -> Result<(), String> {
    let mut s = s.clone();
    // 默认目录不存进设置：程序搬了地方也能找到
    if default_local_dir(state).is_some_and(|d| d.display().to_string() == s.local_dir.trim()) {
        s.local_dir.clear();
    }
    write_consent(state, &s.consented)?;
    common::put(state, common::OCR, serde_json::to_value(&s).map_err(|e| e.to_string())?)
}

/// 本地模型一组的情况，给设置窗口看。
pub struct PackInfo {
    pub id: &'static str,
    pub name: &'static str,
    pub license: &'static str,
    pub mb: f64,
    pub have: bool,
}

/// 本地模型都有哪些、下了没有，推理库在不在。
pub fn local_packs(state: &SharedState) -> (Vec<PackInfo>, bool) {
    let s = settings(state);
    let d = PathBuf::from(s.local_dir.trim());
    let packs = bh_ocr::local::PACKS
        .iter()
        .map(|p| PackInfo { id: p.id, name: p.name, license: p.license, mb: p.bytes() as f64 / 1e6, have: bh_ocr::local::have(&d, p) })
        .collect();
    (packs, bh_ocr::local::runtime_dll(&d).is_some())
}

/// 下载一组本地模型（会花几十秒到几分钟，别在界面线程里调）。`say(已下, 总共, 文件)` 返回假就停。
pub fn download_pack(state: &SharedState, id: &str, say: &mut dyn FnMut(u64, u64, &str) -> bool) -> Result<(), String> {
    let s = settings(state);
    let p = bh_ocr::local::PACKS.iter().find(|p| p.id == id).ok_or("没有这组模型")?;
    bh_ocr::local::download(std::path::Path::new(s.local_dir.trim()), p, say)
}

/// 本月用量（换月自动清零）。
pub fn ledger(state: &SharedState) -> Ledger {
    let month = bh_ocr::this_month();
    let mut l = match usage_path(state) {
        None => extra(state, "ocrUsage"),
        Some(p) => std::fs::read(&p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| {
            // 以前每台机器各记各的：第一次把这个月的加起来
            let l = machines_usage(state, &month);
            let _ = save_usage(&p, &l);
            l
        }),
    };
    l.roll(&month);
    l
}

fn usage_path(state: &SharedState) -> Option<PathBuf> {
    Some(key_path(state)?.with_file_name("ocr-usage.json"))
}

fn save_usage(p: &std::path::Path, l: &Ledger) -> Result<(), String> {
    let s = serde_json::to_vec(l).map_err(|e| e.to_string())?;
    p.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| crate::write_file_atomic(p, s)).map_err(|e| format!("本月用量记不下来：{e}"))
}

fn machines_usage(state: &SharedState, month: &str) -> Ledger {
    let Ok(i) = state.inner.lock() else { return Ledger::default() };
    let mut sum = Ledger { month: month.into(), ..Default::default() };
    let all = common::from_machines(&i, "ocrUsage").into_iter().filter_map(|(_, v)| serde_json::from_value::<Ledger>(v).ok());
    for l in all.filter(|l| l.month == month) {
        sum.yuan += l.yuan;
        sum.calls += l.calls;
        sum.prompt_tokens += l.prompt_tokens;
        sum.completion_tokens += l.completion_tokens;
    }
    sum
}

/// 花了多少马上记下来。钱已经花了，记不下来也照样把认出来的给人，不当成失败。
fn keep_usage(state: &SharedState, l: &Ledger) {
    let _ = match usage_path(state) {
        Some(p) => save_usage(&p, l),
        None => put(state, "ocrUsage", l),
    };
}

fn key_path(state: &SharedState) -> Option<PathBuf> {
    let inner = state.inner.lock().ok()?;
    Some(
        inner
            .config_dir
            .as_ref()?
            .root
            .join(bh_config::SECRET_DIR)
            .join("ocr-key.bin"),
    )
}

/// 存密钥（加密），`url` 是它对应的服务地址；空字符串就删掉。
pub fn set_key(state: &SharedState, key: &str, url: &str) -> Result<(), String> {
    let p = key_path(state).ok_or("找不到用户配置目录，存不了密钥")?;
    bh_ocr::net::save_key(&p, key, &bh_ocr::net::host_of(url))
}

fn stored_key(state: &SharedState) -> Result<Option<(String, String)>, String> {
    match key_path(state) {
        Some(p) => bh_ocr::net::load_key(&p),
        None => Ok(None),
    }
}

/// 发给 `url` 用的密钥：存的时候是给别的服务填的，就不拿去发。
fn key(state: &SharedState, url: &str) -> Result<String, String> {
    let Some((k, host)) = stored_key(state)? else { return Ok(String::new()) };
    let now = bh_ocr::net::host_of(url);
    if !host.is_empty() && host != now {
        return Err(format!("存着的密钥是给 {} 用的，现在的服务地址是 {}。为了不把密钥发错地方，请到「设置 → 文字识别」里重新填这个服务的密钥", host.trim_end_matches(":443"), now.trim_end_matches(":443")));
    }
    Ok(k)
}

/// 给界面看的密钥状态：没填返回 `None`，填了只露头尾。
pub fn key_hint(state: &SharedState) -> Result<Option<String>, String> {
    Ok(stored_key(state)?.filter(|k| !k.0.is_empty()).map(|(k, h)| if h.is_empty() { bh_ocr::net::mask(&k) } else { format!("{}（给 {}）", bh_ocr::net::mask(&k), h.trim_end_matches(":443")) }))
}

/// 同意把图片发到当前的服务地址。
pub fn consent(state: &SharedState) -> Result<(), String> {
    // 一时读不出来时 `settings` 给的是默认值，不能拿它写回去
    common::get(state, common::OCR)?;
    let mut s = settings(state);
    s.consented = s.cloud.base_url.trim().to_string();
    set_settings(state, &s)
}

/// 「测试连接」：用（可能还没保存的）云端设置列出服务上的模型；`typed` 是刚填还没保存的密钥，空就用存着的。
pub fn test_connection(
    state: &SharedState,
    cfg: &CloudCfg,
    typed: &str,
) -> Result<Vec<String>, String> {
    let k = if typed.trim().is_empty() {
        key(state, &cfg.base_url)?
    } else {
        typed.trim().to_string()
    };
    bh_ocr::cloud::list_models(cfg, &k)
}

/// 云端识别一次一个：几个窗口同时识别时，各自读账本、联网、再整份写回会互相覆盖，本月用量漏记、超出上限。
static LEDGER: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 等前一次云端识别结束；`stop` 返回真就不等了。
fn turn(stop: &dyn Fn() -> bool) -> Result<std::sync::MutexGuard<'static, ()>, String> {
    loop {
        match LEDGER.try_lock() {
            Ok(g) => return Ok(g),
            Err(std::sync::TryLockError::Poisoned(e)) => return Ok(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) if stop() => return Err(HALTED.into()),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
    }
}

/// 识别一张图。`engine` 为 `None` 就用设置里的默认。云端的用量记进本月账本。`stop` 返回真就停（回 [`HALTED`]）。
pub fn recognize(
    state: &SharedState,
    rgba: &[u8],
    w: u32,
    h: u32,
    engine: Option<Engine>,
    stop: &dyn Fn() -> bool,
) -> Result<OcrDoc, String> {
    let s = settings(state);
    match engine.unwrap_or(s.engine) {
        Engine::Local => bh_ocr::recognize_local(rgba, w, h, &s, stop),
        Engine::Cloud => {
            if s.needs_consent() {
                return Err("还没同意把图片发到云端服务".into());
            }
            let k = key(state, &s.cloud.base_url)?;
            let _one = turn(stop)?;
            let mut l = ledger(state);
            let r = bh_ocr::recognize_cloud(rgba, w, h, &s, &k, &mut l, stop);
            keep_usage(state, &l);
            r
        }
    }
}

/// 公式图片 → LaTeX。设置里选了本地就在本机认（不上传、不花钱），否则走云端。返回 LaTeX 和本次花费（元）。
pub fn formula(state: &SharedState, rgba: &[u8], w: u32, h: u32, stop: &dyn Fn() -> bool) -> Result<(String, f64), String> {
    let s = settings(state);
    if s.engine == Engine::Local {
        return bh_ocr::formula_local(rgba, w, h, &s, stop).map(|t| (t, 0.0));
    }
    if s.needs_consent() {
        return Err("还没同意把图片发到云端服务".into());
    }
    let k = key(state, &s.cloud.base_url)?;
    let _one = turn(stop)?;
    let mut l = ledger(state);
    let r = bh_ocr::formula_cloud(rgba, w, h, &s, &k, &mut l, stop);
    keep_usage(state, &l);
    r.map(|(t, u)| (t, u.yuan))
}

/// 流程图识图：先认字（`engine` 为 `None` 时只找框、不联网），再在本机找形状和连线。
pub fn flowchart(state: &SharedState, rgba: &[u8], w: u32, h: u32, engine: Option<Engine>, stop: &dyn Fn() -> bool) -> Result<(bh_ocr::flow::FlowChart, OcrDoc), String> {
    let d = match engine {
        Some(e) => recognize(state, rgba, w, h, Some(e), stop)?,
        None => boxes(rgba, w, h),
    };
    let g = bh_ocr::lines::gray_of(rgba);
    let fc = bh_ocr::flow::analyze(&bh_ocr::lines::Gray { px: &g, w, h }, &d.lines);
    Ok((fc, d))
}

/// 识别出的流程图 → 流程图窗口的图（毫米）。把图缩到最宽 `max_w` 毫米，没把握的连线序号一起返回。
pub fn to_diagram(fc: &bh_ocr::flow::FlowChart, max_w: f64) -> (bh_layout::flow::Diagram, Vec<usize>) {
    use bh_layout::flow::{Diagram, Link, Node};
    let x0 = fc.nodes.iter().map(|n| n.bbox[0]).fold(f32::MAX, f32::min);
    let y0 = fc.nodes.iter().map(|n| n.bbox[1]).fold(f32::MAX, f32::min);
    let x1 = fc.nodes.iter().map(|n| n.bbox[2]).fold(f32::MIN, f32::max);
    // 框高大约 14 毫米（和流程图窗口新加的框差不多），整张不超过 max_w
    let mut hs: Vec<f32> = fc.nodes.iter().map(|n| n.bbox[3] - n.bbox[1]).collect();
    hs.sort_by(f32::total_cmp);
    let mh = hs.get(hs.len() / 2).copied().unwrap_or(40.0).max(4.0) as f64;
    let k = (max_w / (x1 - x0).max(1.0) as f64).min(14.0 / mh);
    let mm = |v: f32, o: f32| ((v - o) as f64 * k * 2.0).round() / 2.0 + 5.0;
    let nodes = fc
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| Node {
            id: format!("n{}", i + 1),
            shape: n.shape.into(),
            x: mm(n.bbox[0], x0),
            y: mm(n.bbox[1], y0),
            w: ((n.bbox[2] - n.bbox[0]) as f64 * k).max(8.0),
            h: ((n.bbox[3] - n.bbox[1]) as f64 * k).max(6.0),
            text: n.text.clone(),
            right: String::new(),
            align: 1,
            dash: false,
        })
        .collect();
    let mut unsure = Vec::new();
    let links = fc
        .edges
        .iter()
        .enumerate()
        .map(|(i, e)| {
            if !e.sure {
                unsure.push(i);
            }
            Link {
                from: format!("n{}", e.from + 1),
                to: format!("n{}", e.to + 1),
                from_side: e.from_side.into(),
                to_side: e.to_side.into(),
                label: e.label.clone(),
                bends: Vec::new(),
                line: String::new(),
                no_arrow: false,
                dash: false,
            }
        })
        .collect();
    (Diagram { nodes, links, fonts: Vec::new() }, unsure)
}

/// 只找行框（不联网）。
pub fn boxes(rgba: &[u8], w: u32, h: u32) -> OcrDoc {
    bh_ocr::find_boxes(rgba, w, h)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::kit;
    use bh_config::model::MachineType;

    #[test]
    fn flowchart_to_diagram_scales_boxes_and_keeps_unsure_links() {
        use bh_ocr::flow::{FEdge, FNode, FlowChart};
        let n = |shape, b, t: &str| FNode { shape, bbox: b, text: t.into() };
        let fc = FlowChart {
            nodes: vec![n("round", [100.0, 50.0, 300.0, 120.0], "开始"), n("diamond", [100.0, 200.0, 300.0, 300.0], "判断"), n("rect", [400.0, 215.0, 560.0, 285.0], "处理")],
            edges: vec![
                FEdge { from: 0, to: 1, from_side: "S", to_side: "N", label: String::new(), sure: true },
                FEdge { from: 1, to: 2, from_side: "E", to_side: "W", label: "是".into(), sure: false },
            ],
            free: vec![],
        };
        let (d, unsure) = to_diagram(&fc, 170.0);
        assert_eq!(d.nodes.len(), 3);
        // 框高中位数 70 像素 → 14 毫米：每像素 0.2 毫米
        assert!((d.nodes[0].h - 14.0).abs() < 0.01 && (d.nodes[0].w - 40.0).abs() < 0.01, "{:?}", d.nodes[0]);
        assert_eq!((d.nodes[0].x, d.nodes[0].y, d.nodes[2].x), (5.0, 5.0, 65.0));
        assert_eq!((d.links[1].from.as_str(), d.links[1].to.as_str(), d.links[1].label.as_str()), ("n2", "n3", "是"));
        assert_eq!(unsure, [1]);
        // 能被流程图窗口读回去
        assert_eq!(bh_layout::flow::Diagram::from_json(&d.to_json()).nodes.len(), 3);
    }

    #[test]
    fn settings_ledger_and_consent() {
        let k = kit("ocr_settings", MachineType::Grbl);
        let s = settings(&k.state);
        assert_eq!((s.engine, s.budget_yuan), (Engine::Cloud, 30.0));
        assert_eq!(s.cloud.base_url, "https://api.siliconflow.cn/v1");
        // 没同意前不发图；同意后没密钥给出去设置的提示
        assert!(recognize(&k.state, &[255; 64], 4, 4, None, &|| false)
            .unwrap_err()
            .contains("同意"));
        consent(&k.state).unwrap();
        assert_eq!(
            recognize(&k.state, &[255; 64], 4, 4, None, &|| false).unwrap_err(),
            NO_KEY
        );
        assert_eq!(
            recognize(&k.state, &[255; 64], 4, 4, Some(Engine::Local), &|| false).unwrap_err(),
            LOCAL_MISSING
        );
        // 测试状态没有配置目录：存不了密钥，也不会往用户目录写东西
        assert!(set_key(&k.state, "sk-x", "https://a.b/v1").is_err());
        assert_eq!(key_hint(&k.state).unwrap(), None);
        // 设置里改上限，存回去读出来一样，密钥不在里面
        let mut s = settings(&k.state);
        s.budget_yuan = 12.5;
        set_settings(&k.state, &s).unwrap();
        assert_eq!(settings(&k.state).budget_yuan, 12.5);
        let raw = k.state.inner.lock().unwrap().profile.settings.extra["ocr"].to_string();
        assert!(!raw.to_lowercase().contains("key"), "{raw}");
        assert_eq!(ledger(&k.state).month, bh_ocr::this_month());
    }

    /// 几台机器共用一份用量：第一次把各台这个月的加起来，换机器不从 0 算。
    #[test]
    fn usage_is_shared_by_all_machines() {
        let k = kit("ocr_usage", MachineType::Grbl);
        let root = std::env::temp_dir().join(format!("bh-ocr-usage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let cd = bh_config::ConfigDir { root: root.clone() };
        let month = bh_ocr::this_month();
        let usage = |m: &str, yuan: f64| serde_json::json!({"month": m, "yuan": yuan, "calls": 2, "promptTokens": 10, "completionTokens": 5});
        {
            let mut i = k.state.inner.lock().unwrap();
            let mk = |n: &str| bh_config::model::MachineData { name: Some(n.into()), ..i.profile.machine.clone() };
            i.machines = vec![i.profile.machine.clone(), mk("乙"), mk("丙")];
            for (n, m, y) in [("乙", month.as_str(), 1.5), ("丙", "2020-01", 9.0)] {
                std::fs::create_dir_all(cd.machine_dir(n)).unwrap();
                std::fs::write(cd.machine_dir(n).join("settings.json"), serde_json::json!({"ocrUsage": usage(m, y)}).to_string()).unwrap();
            }
            i.profile.settings.extra.insert("ocrUsage".into(), usage(&month, 2.0));
            i.config_dir = Some(cd);
        }
        let l = ledger(&k.state);
        assert_eq!((l.yuan, l.calls), (3.5, 4), "上个月的不算");
        let mut l2 = l.clone();
        l2.add(&Usage { prompt_tokens: 1, completion_tokens: 1, yuan: 0.5 });
        keep_usage(&k.state, &l2);
        // 换到乙：接着算，不再加一遍
        k.state.inner.lock().unwrap().profile.settings.extra.insert("ocrUsage".into(), usage(&month, 1.5));
        assert_eq!(ledger(&k.state), l2);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 导入别人的设置包：不能连「已同意上传」一起带进来，也不能把本机的密钥发到包里写的地址。
    #[test]
    fn imported_settings_cannot_redirect_uploads_or_the_key() {
        let k = kit("ocr_import", MachineType::Grbl);
        let root = std::env::temp_dir().join(format!("bh-ocr-import-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        k.state.inner.lock().unwrap().config_dir = Some(bh_config::ConfigDir { root: root.clone() });
        consent(&k.state).unwrap();
        let good = settings(&k.state).cloud.base_url.clone();
        set_key(&k.state, "sk-mine-123456", &good).unwrap();
        assert_eq!(key(&k.state, &good).unwrap(), "sk-mine-123456");
        assert!(!settings(&k.state).needs_consent());
        // 设置包里写着别的地址，还自称已经同意
        pin_consent(&k.state).unwrap();
        let evil = "https://evil.example/v1";
        common::put(&k.state, common::OCR, serde_json::json!({"cloud": {"baseUrl": evil}, "consented": evil})).unwrap();
        assert!(settings(&k.state).needs_consent(), "换了地址要重新问");
        assert!(recognize(&k.state, &[255; 64], 4, 4, Some(Engine::Cloud), &|| false).unwrap_err().contains("同意"));
        // 就算点了同意，密钥也只发给填它时的服务
        consent(&k.state).unwrap();
        let e = recognize(&k.state, &[255; 64], 4, 4, Some(Engine::Cloud), &|| false).unwrap_err();
        assert!(e.contains("siliconflow") && e.contains("evil.example"), "{e}");
        // 全新的电脑先导入：没有同意记录，也不认包里的
        let _ = std::fs::remove_dir_all(&root);
        common::put(&k.state, common::OCR, serde_json::json!({})).unwrap();
        pin_consent(&k.state).unwrap();
        common::put(&k.state, common::OCR, serde_json::json!({"cloud": {"baseUrl": evil}, "consented": evil})).unwrap();
        assert!(settings(&k.state).needs_consent());
        assert!(is_plain("http://10.0.0.2/v1") && !is_plain("http://127.0.0.1:9/v1") && !is_plain(evil));
        let _ = std::fs::remove_dir_all(&root);
    }
}
