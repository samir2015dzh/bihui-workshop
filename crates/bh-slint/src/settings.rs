//! 「工作室与机器参数设置」五个标签页（网页版 `openSettingsModal`）。

use crate::app::{app, ok, refresh};
use crate::js::show;
use crate::dialogs::Vals;
use crate::board;
use crate::dlg::{self, CvEv, Dialog, View};
use crate::painter::{rgba, Painter};
use bh_config::model::Morph;
use crate::form::*;
use crate::js::{from, int_or, js, num, J};
use crate::rt::{call, spawn};
use crate::side::idx;
use serde_json::{json, Value};
use slint::ComponentHandle;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const SECS: [&str; 5] = ["axes", "fontset", "firmware", "macros", "appprefs"];
const POS: [&str; 4] = ["LeftUp", "RightUp", "LeftDown", "RightDown"];
const GRBL: [&str; 4] = ["Servo", "Stepper", "Laser", "Servo_bachin"];
const MARLIN: [&str; 4] = ["Servo", "Stepper", "EStepper", "Fan"];
/// K_AT 书写质量：键、进给、空移。
const QUALITY: [(&str, i64, i64); 3] = [("High", 1500, 2000), ("Medium", 2000, 3000), ("Low", 3000, 4000)];
/// 成对的随机范围：控件前缀、配置键、说明、默认值。
const PAIRS: [(&str, &str, &str, f64); 5] = [
    ("sz", "randomFontSize", "字号随机范围", 1.0),
    ("sp", "randomSpace", "字距随机范围", 1.0),
    ("rt", "randomRotate", "单字旋转角范围", 0.0),
    ("xs", "randomXScale", "横向缩放范围", 1.0),
    ("ys", "randomYScale", "纵向缩放范围", 1.0),
];

/// 把 `edited` 相对 `orig` 改过的项（按两层：小节、小节里的键）合到 `now` 上。
fn changes_onto(orig: &Value, edited: &Value, mut now: Value) -> Value {
    let Some(ed) = edited.as_object() else { return now };
    let Some(out) = now.as_object_mut() else { return edited.clone() };
    for (sec, v) in ed {
        let o = orig.get(sec);
        if o == Some(v) {
            continue;
        }
        match (v.as_object(), out.get_mut(sec).and_then(Value::as_object_mut)) {
            (Some(vm), Some(cur)) => {
                for (k, x) in vm {
                    if o.and_then(|o| o.get(k)) != Some(x) {
                        cur.insert(k.clone(), x.clone());
                    }
                }
            }
            _ => {
                out.insert(sec.clone(), v.clone());
            }
        }
    }
    now
}

/// 一种变形：控件前缀、名称、是不是一对上下限、不变形时的值、勾上时的推荐值、步长。
type Kind = (&'static str, &'static str, bool, [f64; 2], [f64; 2], f64);

/// 12 种自然变形。
const KINDS: [Kind; 12] = [
    ("sz", "字号大小", true, [1.0, 1.0], [0.95, 1.0], 0.05),
    ("sp", "字距疏密", true, [1.0, 1.0], [0.95, 1.0], 0.05),
    ("rt", "单字旋转 °", true, [0.0, 0.0], [-5.0, 5.0], 0.5),
    ("xs", "左右宽窄", true, [1.0, 1.0], [0.95, 1.0], 0.05),
    ("ys", "上下高矮", true, [1.0, 1.0], [0.95, 1.0], 0.05),
    ("sl", "左右倾斜 °", true, [0.0, 0.0], [-4.0, 6.0], 0.5),
    ("ry", "单字上下抖动", false, [0.0, 0.0], [0.03, 0.0], 0.01),
    ("rfp", "行首偏移 毫米", false, [0.0, 0.0], [1.0, 0.0], 0.2),
    ("wv", "整行起伏 %", false, [0.0, 0.0], [35.0, 0.0], 5.0),
    ("ls", "行距变化 %", false, [0.0, 0.0], [30.0, 0.0], 5.0),
    ("bd", "笔画弯曲 %", false, [0.0, 0.0], [40.0, 0.0], 5.0),
    ("ed", "起收点偏移 %", false, [0.0, 0.0], [40.0, 0.0], 5.0),
];
const LINKS: [&str; 6] = ["不连", "偶尔 15%", "工整 30%", "行云 50%", "飞舞 80%", "全连 100%"];
const SAMPLE: &str = "春风十里扬州路，卷上珠帘总不如。国国国国，的的的的。\n我来到一个地方，看见大江流过田野，年年有新的花开。";

/// 「手写与变形」的示范字。
#[derive(Default)]
struct Sample {
    size: Cell<(f32, f32)>,
    busy: Cell<bool>,
    again: Cell<bool>,
    res: RefCell<Option<bh_desk::MorphPreview>>,
}

struct Settings {
    sample: Sample,
    p: RefCell<Value>,
    /// 打开时的配置：保存时只把本窗口改过的项合进当时最新的配置（开着窗口期间别处改过的不被冲掉）。
    orig: Value,
    sec: Cell<usize>,
    /// 当前页各控件的值。
    v: Vals,
    kind: String,
    locked: bool,
    /// EBB 抬落笔位置、速度的满量程。
    ebb: (f64, f64),
    sys_dpi: i64,
    /// 校验没过的那个数字框。
    bad: RefCell<String>,
    /// 改过东西：点窗口外面、按 Esc 不关。
    touched: Cell<bool>,
}

fn pct(v: f64, full: f64) -> f64 {
    (v / full * 100.0).round().clamp(0.0, 100.0)
}

/// 百分比滑块换回 EBB 的原始值。滑块没动过（还是从原始值换算出来的那个百分比）就原样留着原始值：
/// 0～100 一格对应几百步，来回一换 750 就变成 655，什么都没改也把配置改了。
fn from_pct(shown: f64, orig: Option<f64>, full: f64) -> i64 {
    match orig {
        Some(o) if pct(o, full) == shown => o.round() as i64,
        _ => (shown / 100.0 * full).round() as i64,
    }
}

/// 数字框的合理范围（键、下限、上限、名称）。会直接变成发给机器的数（舵机位置、风扇功率、速度、延时）、
/// 吃内存的数，或者大了排出来没法看的变形量：只认这个范围，手打的超出也拦下。
/// 上下限比原实现和出厂值宽得多，正常用户已有的值不会被判成不合法。
const RANGE: [(&str, f64, f64, &str); 44] = [
    ("feed", 60.0, 100_000.0, "书写速度"),
    ("jog", 60.0, 100_000.0, "空走速度"),
    ("pup", 0.0, 10_000.0, "抬笔位置"),
    ("pdn", 0.0, 10_000.0, "落笔位置"),
    ("lasers", 0.0, 10_000.0, "激光功率"),
    ("mpup", 0.0, 255.0, "抬笔位置"),
    ("mpdn", 0.0, 255.0, "落笔位置"),
    ("mfan", 0.0, 255.0, "风扇功率"),
    // 后端载入图像时按 512～8000 裁，控件也照这个来，免得填 16000 存进去实际只按 8000 用
    ("maximg", 512.0, 8000.0, "最大加载图像边长"),
    ("scale", 10.0, 200.0, "形态核比例"),
    ("dpi", 72.0, 600.0, "换算分辨率"),
    // 单位是秒（G4 P 秒、EBB 换成毫秒发），出厂 0.2；一分钟以上就是填错了单位
    ("ond", 0.0, 60.0, "落笔延时（秒）"),
    ("offd", 0.0, 60.0, "抬笔延时（秒）"),
    ("zspd", 60.0, 100_000.0, "Z 轴速度"),
    ("mzspd", 60.0, 100_000.0, "升降速度"),
    ("steps", 1.0, 10_000.0, "每毫米步数"),
    // Z 轴落笔、抬笔高度和步进行程（毫米）：出厂 0～2，坐标系可能是负的，两边都给足
    ("zon", -200.0, 200.0, "步进落笔 Z"),
    ("zoff", -200.0, 200.0, "步进抬笔 Z"),
    ("mupmm", -200.0, 200.0, "步进抬笔行程"),
    ("mdnmm", -200.0, 200.0, "步进落笔行程"),
    ("near", 0.0, 50.0, "接笔合并距离"),
    // 手写与变形
    ("wadd", -50.0, 50.0, "标点额外加宽"),
    ("spadd", -50.0, 50.0, "空格额外加宽"),
    ("tabadd", -100.0, 100.0, "制表符增量"),
    ("base", -5.0, 5.0, "基线系数"),
    ("simp", 0.0, 10.0, "字形简化阈值"),
    ("sz0", 0.0, 5.0, "字号大小"),
    ("sz1", 0.0, 5.0, "字号大小"),
    ("sp0", 0.0, 5.0, "字距疏密"),
    ("sp1", 0.0, 5.0, "字距疏密"),
    ("xs0", 0.0, 5.0, "左右宽窄"),
    ("xs1", 0.0, 5.0, "左右宽窄"),
    ("ys0", 0.0, 5.0, "上下高矮"),
    ("ys1", 0.0, 5.0, "上下高矮"),
    ("rt0", -90.0, 90.0, "单字旋转"),
    ("rt1", -90.0, 90.0, "单字旋转"),
    ("sl0", -60.0, 60.0, "左右倾斜"),
    ("sl1", -60.0, 60.0, "左右倾斜"),
    ("ry", 0.0, 1.0, "单字上下抖动"),
    ("rfp", 0.0, 50.0, "行首偏移"),
    // 起伏、行距变化、弯曲、起收点偏移后端按 0～100 算
    ("wv", 0.0, 100.0, "整行起伏"),
    ("ls", 0.0, 100.0, "行距变化"),
    ("bd", 0.0, 100.0, "笔画弯曲"),
    ("ed", 0.0, 100.0, "起收点偏移"),
];

/// 超出合理范围就给出提示；不在表里的键不管。
fn out_of_range(k: &str, x: f64) -> Option<String> {
    let (_, lo, hi, label) = RANGE.iter().find(|r| r.0 == k)?;
    (x < *lo || x > *hi).then(|| format!("{label}要在 {} ～ {} 之间", show(*lo), show(*hi)))
}

fn macro_lines(t: &str) -> String {
    t.replace("\r\n", "\n").split('\n').map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(";")
}

impl Settings {
    /// 从配置取出这一页各控件的初值。
    fn load(&self, sec: usize) {
        self.sec.set(sec);
        self.bad.borrow_mut().clear();
        let p = self.p.borrow();
        let g = |k: &str| p.get(k).cloned().unwrap_or_default();
        let v = match SECS[sec] {
            "axes" => {
                let a = g("axes");
                json!({"pos": a.s("pos"), "revxy": a.b("revxy"), "xrev": a.b("xAxeRev"), "yrev": a.b("yAxeRev")})
            }
            "fontset" => {
                let f = g("fontsSet");
                let n = |k: &str, d: f64| num(f.n(k, d));
                let mut v = json!({
                    "chars": if f.get("chars").is_some_and(Value::is_string) { f.s("chars") } else { "，,.。".into() },
                    "wadd": n("widthAdd", 0.0), "spadd": n("spaceWidthAdd", 0.0), "tabadd": n("tabWidthAdd", 0.0), "base": n("baseLine", 1.0),
                    "simp": n("simple", 0.0), "rfp": n("randomFirstPos", 0.0), "ry": n("randomY", 0.0),
                });
                for (id, key, _, d) in PAIRS {
                    let l = f.nums(key);
                    let l = if l.len() >= 2 { [l[0], l[1]] } else { [d, d] };
                    v.put(&format!("{id}0"), num(l[0]));
                    v.put(&format!("{id}1"), num(l[1]));
                }
                let m: Morph = f.get("morph").and_then(|m| from(m.clone()).ok()).unwrap_or_default();
                let r = |v: f32| num((v as f64 * 100.0).round() / 100.0);
                v.merge(json!({
                    "sl0": r(m.slant[0]), "sl1": r(m.slant[1]), "wv": r(m.wave), "ls": r(m.lines), "bd": r(m.bend), "ed": r(m.ends),
                    "link": m.link, "corner": m.corner, "linkall": m.link_all,
                }));
                v
            }
            "firmware" => {
                let (s, c, m, b, e) = (g("settings"), g("controller"), g("marlin"), g("grbl"), g("ebb"));
                let i = |o: &Value, k: &str, d: i64| json!(o.i(k, d));
                let n = |o: &Value, k: &str, d: f64| num(o.n(k, d));
                let or = |o: &Value, k: &str, d: &str| Some(o.s(k)).filter(|x| !x.is_empty()).unwrap_or(d.into());
                let (pos, spd) = self.ebb;
                json!({
                    "dq": or(&s, "drawQuality", "High"), "feed": i(&s, "feedRate", 1500), "jog": i(&s, "jogSpeed", 2500),
                    "ond": n(&s, "toolOnDelay", 0.0), "offd": n(&s, "toolOffDelay", 0.0), "autozero": s.b("autoSetZero"),
                    "autosleep": c.b("autoSleep"), "singlestep": s.b("singleStep"), "ox": n(&s, "offsetX", 0.0), "oy": n(&s, "offsetY", 0.0),
                    "rot": n(&s, "rotate", 0.0), "near": n(&s, "nearDst", 0.3),
                    "mtype": or(&m, "type", "Servo"), "mfan": i(&m, "fanSpeed", 255), "mpup": i(&m, "penUpPos", 50), "mpdn": i(&m, "penDownPos", 0),
                    "mupmm": n(&m, "penUpMM", 0.0), "mdnmm": n(&m, "penDownMM", 2.0), "mzspd": i(&m, "zSpeed", 2000),
                    "gtype": if self.locked { "Servo_bachin".into() } else { or(&b, "type", "Servo") }, "lasers": i(&b, "laserS", 1000),
                    "pup": i(&b, "penUpPos", 50), "pdn": i(&b, "penDownPos", 0), "zon": n(&b, "zOn", 2.0), "zoff": n(&b, "zOff", 0.0),
                    "zspd": i(&b, "zSpeed", 2000), "eco": b.b("ecoServo"),
                    "steps": n(&e, "mmToSteps", 100.0), "eup": num(pct(e.n("penUpPos", 12000.0), pos)), "edn": num(pct(e.n("penDownPos", 18000.0), pos)),
                    "eups": num(pct(e.n("penUpSpeed", 750.0), spd)), "edns": num(pct(e.n("penDownSpeed", 750.0), spd)),
                })
            }
            "macros" => {
                let a = g("advanced");
                json!({
                    "start": a.s("startGcode").replace(';', "\n"), "end": a.s("endGcode").replace(';', "\n"),
                    "m1": a.s("macro1"), "m2": a.s("macro2"), "m3": a.s("macro3"),
                })
            }
            _ => {
                let s = g("settings");
                let sys = s.b("useSysDpi");
                json!({
                    "maximg": s.i("maxImageSize", 4000), "scale": s.i("sheetAutoAlignScale", 60), "sysdpi": sys,
                    "dpi": if sys { self.sys_dpi } else { s.i("dpi", 96) }, "done": s.get("alertFileComplete") != Some(&Value::Bool(false)),
                })
            }
        };
        drop(p);
        self.v.reset(v);
    }

    /// 把当前页的值写回配置。
    fn collect(&self) {
        let v = &self.v;
        let n = |k: &str, d: f64| num(v.n(k, d));
        let mut p = self.p.borrow_mut();
        let had = p.get("fontsSet").and_then(|f| f.get("morph")).is_some_and(|m| !m.is_null());
        let old_ebb = p.get("ebb").cloned().unwrap_or_default();
        let mut put = |sec: &str, src: Value| {
            let mut o = p.get(sec).cloned().unwrap_or_default();
            o.merge(src);
            p.put(sec, o);
        };
        match SECS[self.sec.get()] {
            "axes" => put("axes", json!({"pos": v.s("pos"), "revxy": v.b("revxy"), "xAxeRev": v.b("xrev"), "yAxeRev": v.b("yrev")})),
            "fontset" => {
                let mut o = json!({
                    "chars": v.s("chars"), "widthAdd": n("wadd", 0.0), "spaceWidthAdd": n("spadd", 0.0), "tabWidthAdd": n("tabadd", 0.0),
                    "baseLine": n("base", 1.0), "randomFirstPos": n("rfp", 0.0), "randomY": n("ry", 0.0), "simple": num(v.n("simp", 0.0).max(0.0)),
                });
                for (id, key, _, d) in PAIRS {
                    o.put(key, json!([n(&format!("{id}0"), d), n(&format!("{id}1"), d)]));
                }
                let f = |k: &str| v.n(k, 0.0) as f32;
                let m = Morph {
                    slant: [f("sl0"), f("sl1")],
                    wave: f("wv"),
                    lines: f("ls"),
                    bend: f("bd"),
                    ends: f("ed"),
                    link: v.i("link", 0).clamp(0, 5) as u8,
                    corner: v.i("corner", 0).clamp(0, 8) as u8,
                    link_all: v.b("linkall"),
                };
                if m != Morph::default() || had {
                    o.put("morph", js(&m));
                }
                put("fontsSet", o);
            }
            "firmware" => {
                let mut s = json!({"offsetX": n("ox", 0.0), "offsetY": n("oy", 0.0), "rotate": n("rot", 0.0), "nearDst": num(v.n("near", 0.3).max(0.0))});
                if self.kind == "K_AT" {
                    let q = QUALITY[self.quality()];
                    s.merge(json!({"drawQuality": q.0, "feedRate": q.1, "jogSpeed": q.2}));
                } else {
                    s.merge(json!({
                        "feedRate": v.i("feed", 1500).max(60), "jogSpeed": v.i("jog", 2500).max(60), "toolOnDelay": num(v.n("ond", 0.0).max(0.0)),
                        "toolOffDelay": num(v.n("offd", 0.0).max(0.0)), "autoSetZero": v.b("autozero"), "singleStep": v.b("singlestep"),
                    }));
                    put("controller", json!({"autoSleep": v.b("autosleep")}));
                }
                put("settings", s);
                match self.kind.as_str() {
                    "Marlin" => put(
                        "marlin",
                        json!({
                            "type": v.s("mtype"), "fanSpeed": v.i("mfan", 255), "penUpPos": v.i("mpup", 50), "penDownPos": v.i("mpdn", 0),
                            "penUpMM": n("mupmm", 0.0), "penDownMM": n("mdnmm", 2.0), "zSpeed": v.i("mzspd", 2000).max(60),
                        }),
                    ),
                    // K_AT 自动换纸机的抬落笔由固件固定控制，不改配置
                    "K_AT" => {}
                    "Ebb" => {
                        let of = |k: &str, key: &str, d: f64, full: f64| from_pct(v.n(k, d), old_ebb.get(key).and_then(Value::as_f64), full);
                        let (pos, spd) = self.ebb;
                        put(
                            "ebb",
                            json!({
                                // 配置里是整数，手填的小数要取整，不然存不进去
                                "mmToSteps": v.n("steps", 100.0).round().max(1.0) as i64,
                                "penUpPos": of("eup", "penUpPos", 40.0, pos), "penDownPos": of("edn", "penDownPos", 60.0, pos),
                                "penUpSpeed": of("eups", "penUpSpeed", 2.0, spd).max(1), "penDownSpeed": of("edns", "penDownSpeed", 2.0, spd).max(1),
                            }),
                        );
                    }
                    _ => put(
                        "grbl",
                        json!({
                            "type": if self.locked { "Servo_bachin".into() } else { v.s("gtype") }, "laserS": v.i("lasers", 1000),
                            "penUpPos": v.i("pup", 50), "penDownPos": v.i("pdn", 0), "zOn": n("zon", 2.0), "zOff": n("zoff", 0.0),
                            "zSpeed": v.i("zspd", 2000).max(60), "ecoServo": v.b("eco"),
                        }),
                    ),
                }
            }
            "macros" => put(
                "advanced",
                json!({
                    "startGcode": macro_lines(&v.s("start")), "endGcode": macro_lines(&v.s("end")),
                    "macro1": v.s("m1"), "macro2": v.s("m2"), "macro3": v.s("m3"),
                }),
            ),
            _ => {
                let sys = v.b("sysdpi");
                put(
                    "settings",
                    json!({
                        "maxImageSize": v.i("maximg", 4000).clamp(512, 8000), "useSysDpi": sys, "dpi": if sys { self.sys_dpi } else { v.i("dpi", 96).max(72) },
                        "sheetAutoAlignScale": v.i("scale", 60).max(10), "alertFileComplete": v.b("done"),
                    }),
                );
            }
        }
    }

    fn quality(&self) -> usize {
        let q = self.v.s("dq");
        QUALITY.iter().position(|x| x.0 == q).unwrap_or(0)
    }

    /// 笔控类型决定要显示哪些数字框（Grbl / Marlin）。
    fn pen_fields(&self) -> &'static [&'static str] {
        match (self.kind.as_str(), self.v.s(if self.kind == "Marlin" { "mtype" } else { "gtype" }).as_str()) {
            ("Marlin", "Fan") => &["mfan"],
            ("Marlin", "Servo") => &["mpup", "mpdn"],
            ("Marlin", _) => &["mupmm", "mdnmm", "mzspd"],
            ("K_AT", _) => &[],
            ("Ebb", _) => &["steps"],
            (_, "Laser") => &["lasers"],
            (_, "Stepper") => &["zon", "zoff", "zspd"],
            _ => &["pup", "pdn"],
        }
    }

    /// 当前页看得见的数字框。
    fn numbers(&self) -> Vec<String> {
        let v = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        match SECS[self.sec.get()] {
            "fontset" => {
                let mut l = v(&["wadd", "spadd", "tabadd", "base", "simp", "rfp", "ry", "sl0", "sl1", "wv", "ls", "bd", "ed"]);
                l.extend(PAIRS.iter().flat_map(|p| [format!("{}0", p.0), format!("{}1", p.0)]));
                l
            }
            "firmware" => {
                let mut l = if self.kind == "K_AT" { vec![] } else { v(&["feed", "jog", "ond", "offd"]) };
                l.extend(v(&["ox", "oy", "rot", "near"]));
                l.extend(v(self.pen_fields()));
                l
            }
            "appprefs" if self.v.b("sysdpi") => v(&["maximg", "scale"]),
            "appprefs" => v(&["maximg", "scale", "dpi"]),
            _ => vec![],
        }
    }

    /// 任何一项解析不了就不保存，不悄悄换成默认值。
    fn check(&self) -> Result<(), String> {
        let val = |k: &str| self.v.s(k).trim().parse::<f64>().ok().filter(|x| x.is_finite());
        let fail = |k: String, t: String| {
            *self.bad.borrow_mut() = k;
            app().touch();
            Err(t)
        };
        let keys = self.numbers();
        if let Some(k) = keys.iter().find(|k| val(k).is_none()) {
            return fail(k.clone(), "有数字框为空或格式无效".into());
        }
        if let Some((k, e)) = keys.iter().find_map(|k| Some((k, out_of_range(k, val(k)?)?))) {
            return fail(k.clone(), e);
        }
        if SECS[self.sec.get()] == "fontset" {
            for (id, label, ..) in KINDS.iter().filter(|k| k.2) {
                if val(&format!("{id}0")) > val(&format!("{id}1")) {
                    return fail(format!("{id}0"), format!("{label}的下限不能大于上限"));
                }
                // 字号、宽窄、高矮、字距是倍数：0 或负数会排出看不见或镜像的字
                if matches!(*id, "sz" | "xs" | "ys" | "sp") && val(&format!("{id}0")).is_some_and(|x| x <= 0.0) {
                    return fail(format!("{id}0"), format!("{label}要大于 0"));
                }
            }
        }
        Ok(())
    }

    async fn save(self: Rc<Self>, persist: bool) {
        if let Err(e) = self.check() {
            return app().toast(&format!("保存失败：{e}"));
        }
        self.collect();
        let merged = changes_onto(&self.orig, &self.p.borrow(), app().st.borrow().profile.clone());
        let Some(p) = ok(from(merged)) else { return };
        let Some(p) = ok(call(move |s| bh_desk::save_profile_config(s, p, persist, None)).await) else { return };
        dlg::close(&self);
        applied(js(&p)).await;
    }

    fn kind_on(&self, k: &Kind) -> bool {
        if k.2 {
            (0..2).any(|i| self.v.n(&format!("{}{i}", k.0), k.3[i]) != k.3[i])
        } else {
            self.v.n(k.0, 0.0) != 0.0
        }
    }

    fn set_kind(&self, k: &Kind, v: [f64; 2]) {
        if k.2 {
            self.v.set(&format!("{}0", k.0), num(v[0]));
            self.v.set(&format!("{}1", k.0), num(v[1]));
        } else {
            self.v.set(k.0, num(v[0]));
        }
    }

    /// 按当前的值重算示范字；正在算就等算完再来一次。
    fn preview(self: Rc<Self>) {
        if SECS[self.sec.get()] != "fontset" {
            return;
        }
        if self.sample.busy.get() {
            return self.sample.again.set(true);
        }
        self.collect();
        let Ok(p) = from::<bh_config::MachineProfileConfig>(self.p.borrow().clone()) else { return };
        let (w, _) = self.sample.size.get();
        self.sample.busy.set(true);
        spawn(async move {
            // 一毫米 6 个像素
            let r = call(move |s| bh_desk::preview_morph(s, &p, SAMPLE, w.max(300.0) / 6.0, 25.0)).await;
            self.sample.busy.set(false);
            if let Ok(r) = r {
                let old = self.sample.res.borrow().as_ref().map(|r| (r.cursive, r.odd_order));
                let new = Some((r.cursive, r.odd_order));
                *self.sample.res.borrow_mut() = Some(r);
                if old != new {
                    app().touch();
                }
                if !crate::dlg::is_open(&*self) {
                    return;
                }
                if crate::dlg::paint_ok(&*self) {
                    self.paint();
                }
            }
            if self.sample.again.replace(false) {
                self.preview();
            }
        });
    }

    fn paint(&self) {
        let (w, h) = self.sample.size.get();
        let res = self.sample.res.borrow();
        let Some(r) = res.as_ref().filter(|_| SECS[self.sec.get()] == "fontset" && w > 0.0) else { return };
        let c = board::colors();
        let mut p = Painter::new(w, h);
        p.fill_color(c.paper);
        p.fill_rect(0.0, 0.0, w, h);
        p.width(1.4);
        p.round_caps();
        for red in [false, true] {
            p.stroke_color(if red { rgba(0xe5, 0x3b, 0x3b, 1.0) } else { c.ink });
            p.begin();
            for s in &r.strokes {
                let mut pen = false;
                for q in s.windows(2) {
                    if q[1].2 != red {
                        pen = false;
                        continue;
                    }
                    if !pen {
                        p.move_to(q[0].0 * 6.0, q[0].1 * 6.0);
                    }
                    p.line_to(q[1].0 * 6.0, q[1].1 * 6.0);
                    pen = true;
                }
            }
            p.stroke();
        }
        board::show(p, w, h);
    }

    /// 数字框；没通过校验的标红。
    fn nf(&self, id: &str, label: &str, step: f64) -> C {
        nums(id, label, self.v.s(id)).step(step).live().st(if *self.bad.borrow() == id { 2 } else { 0 })
    }

    fn firmware(&self) -> Vec<Card> {
        let v = &self.v;
        let nf = |id: &str, label: &str, step: f64| self.nf(id, label, step);
        let common = [nf("ox", "全局偏移 X (mm)", 0.5), nf("oy", "全局偏移 Y (mm)", 0.5), nf("rot", "全局旋转 (°)", 1.0), nf("near", "接笔合并 nearDst", 0.05)];
        if self.kind == "K_AT" {
            let [ox, oy, rot, near] = common;
            let q = ["高质量 (进给 1500 / 空移 2000)", "标准 (进给 2000 / 空移 3000)", "快速 (进给 3000 / 空移 4000)"];
            let dq = sel("dq", "K_AT 自动换纸书写质量", &q, self.quality()).w(399.0);
            let t = "K_AT 自动换纸机由固件自动管理抬笔/落笔与换纸动作，仅需配置上方书写质量、全局偏移与旋转参数。";
            return vec![
                plain(vec![rowg(8.0, vec![dq, ox, oy]), Row { pad: 0.0, ..rowg(8.0, vec![rot, near, gap(), gap()]) }]),
                card("K_AT 自动换纸机笔控说明", vec![], vec![row(vec![note(t)])]),
            ];
        }
        let mut cells = vec![
            nf("feed", "书写进给速度 F", 1.0),
            nf("jog", "空移点动速度", 1.0),
            nf("ond", "落笔延时 (秒)", 0.05),
            nf("offd", "抬笔延时 (秒)", 0.05),
        ];
        cells.extend(common);
        let checks = row(
            vec![
                chk("autozero", "开始书写前自动以当前位置为零点", v.b("autozero")).lg(),
                gap(),
                chk("autosleep", "书写完成后自动释放电机", v.b("autosleep")).lg(),
                gap(),
                chk("singlestep", "逐行应答单步流控", v.b("singlestep")).lg(),
            ],
        );
        let field = |id: &str| match id {
            "mfan" => nf(id, "风扇功率 (fanSpeed)", 1.0),
            "mpup" => nf(id, "舵机抬笔脉宽", 1.0),
            "mpdn" => nf(id, "舵机落笔脉宽", 1.0),
            "mupmm" => nf(id, "步进抬笔行程 (mm)", 0.5),
            "mdnmm" => nf(id, "步进落笔行程 (mm)", 0.5),
            "mzspd" => nf(id, "升降速度 (mm/min)", 1.0),
            "steps" => nf(id, "每毫米步数 (mmToSteps)", 1.0),
            "lasers" => nf(id, "激光功率 S", 1.0),
            "pup" => nf(id, "舵机抬笔位置", 1.0),
            "pdn" => nf(id, "舵机落笔位置", 1.0),
            "zon" => nf(id, "步进落笔 Z (zOn)", 0.5),
            "zoff" => nf(id, "步进抬笔 Z (zOff)", 0.5),
            _ => nf(id, "Z 轴速度 (mm/min)", 1.0),
        };
        let fields = self.pen_fields().iter().map(|k| field(k));
        let proto = match self.kind.as_str() {
            "Marlin" => {
                let t = ["舵机 (M280)", "Z 轴步进", "E 挤出轴步进", "风扇 PWM (M106/M107)"];
                let mut c = vec![sel("mtype", "笔控机构类型", &t, idx(&MARLIN, &v.s("mtype")))];
                c.extend(fields);
                card("Marlin 笔控机构参数", vec![], grid(2, c))
            }
            "Ebb" => {
                let r = |id: &str, label: &str| range(id, label, v.n(id, 0.0), 0.0, 100.0);
                let mut c: Vec<C> = fields.collect();
                c.extend([r("eup", "抬笔高度"), r("edn", "落笔高度"), r("eups", "抬笔速度"), r("edns", "落笔速度")]);
                card("EBB (EiBotBoard) 笔控与步进参数 (0 ~ 100 滑块)", vec![btn("edef", "默认").xs()], grid(2, c))
            }
            _ => {
                let t = ["舵机笔控 (M3 S)", "Z 轴步进笔控", "激光雕刻模式", "舵机笔控 2 (Bachin)"];
                let g = v.s("gtype");
                let mut c = vec![sel("gtype", "Grbl 机构类型", &t, idx(&GRBL, &g)).off(self.locked)];
                c.extend(fields);
                if g == "Servo" {
                    c.push(chk("eco", "节能舵机模式", v.b("eco")).lg().label(" ").grow(1.0));
                }
                let head = if self.locked { vec![para("已由固件 $83 锁定为 Bachin 舵机", 13)] } else { vec![] };
                card("Grbl 笔控机构参数", head, grid(2, c))
            }
        };
        vec![plain(grid(4, cells)), plain(vec![checks]), proto]
    }
}

impl Dialog for Settings {
    fn repaint(self: Rc<Self>) {
        self.paint();
    }
    fn view(&self) -> View {
        let v = &self.v;
        let nf = |id: &str, label: &str, step: f64| self.nf(id, label, step);
        let tabs = ["坐标系与原点", "手写与变形", "固件与笔控", "起止宏", "软件与显示"];
        let mut cards = vec![plain(vec![row(vec![seg("sec", "", &tabs, self.sec.get())]), row(vec![]).pad(-3.0)])];
        match SECS[self.sec.get()] {
            "axes" => {
                let pos = ["左上角 (LeftUp)", "右上角 (RightUp)", "左下角 (LeftDown)", "右下角 (RightDown)"];
                cards.push(card(
                    "",
                    vec![],
                    vec![
                        row(vec![sel("pos", "坐标原点所在纸张角落", &pos, idx(&POS, &v.s("pos")))]),
                        row(vec![chk("revxy", "X / Y 轴互换 (revxy)", v.b("revxy")).lg(), gap()]),
                        row(vec![chk("xrev", "X 轴反向 (xAxeRev)", v.b("xrev")).lg(), gap()]),
                        row(vec![chk("yrev", "Y 轴反向 (yAxeRev)", v.b("yrev")).lg(), gap()]),
                    ],
                ));
            }
            "fontset" => {
                let on: Vec<bool> = KINDS.iter().map(|k| self.kind_on(k)).collect();
                let count = on.iter().filter(|x| **x).count();
                cards.push(card(
                    "实时预览",
                    vec![C { s: 0.0, ..para(if v.i("link", 0) > 0 { "红色是连笔连出来的部分" } else { "改动马上能看到" }, 0) }, btn("rec", "推荐设置").xs().st(2), btn("reset", "全部关掉").xs()],
                    vec![row(vec![board(150.0, false)])],
                ));
                let cells = |k: &Kind, on: bool| {
                    // 没勾的变灰；直接填数字也会打开，所以不锁
                    let mut c = vec![chk(&format!("k.{}", k.0), k.1, on).st(if on { 0 } else { 5 }).w(108.0)];
                    if k.2 {
                        c.push(nf(&format!("{}0", k.0), "", k.5).w(58.0).dim(!on));
                        c.push(nf(&format!("{}1", k.0), "", k.5).w(58.0).dim(!on));
                    } else {
                        c.push(nf(k.0, "", k.5).w(58.0).dim(!on));
                        c.push(C { s: 0.0, ..para("", 0) }.w(58.0));
                    }
                    c
                };
                let rows: Vec<Row> = (0..4)
                    .map(|i| {
                        let mut r = Vec::new();
                        for j in 0..3 {
                            r.extend(cells(&KINDS[i * 3 + j], on[i * 3 + j]));
                            r.push(gap());
                        }
                        r.pop();
                        rowg(7.0, r)
                    })
                    .collect();
                cards.push(card(&format!("12 种自然变形（开着 {count} 种）"), vec![C { s: 0.0, ..para("左格到右格之间随机取值；一格的是变化幅度", 0) }], rows));
                let res = self.sample.res.borrow();
                let hint = match &*res {
                    Some(r) if r.cursive && !v.b("linkall") => "当前字体自己带连笔，这里不再加连；要加就勾上右边那项。",
                    Some(r) if r.odd_order => "当前字体的笔画没有按写字顺序存，连出来的地方可能不自然，换一款字体效果更好。",
                    _ => "连笔 6 档 × 折角 9 档，一共 54 种。",
                };
                cards.push(card(
                    "连笔风格",
                    vec![C { s: 0.0, ..para(hint, 0) }],
                    vec![
                        row(vec![seg("link", "", &LINKS, v.i("link", 0).clamp(0, 5) as usize)]),
                        rowg(16.0, vec![range("corner", "折角变圆", v.n("corner", 0.0), 0.0, 8.0).step(1.0).grow(1.0), chk("linkall", "本来就带连笔的字体也处理", v.b("linkall")).dim(v.i("link", 0) == 0)]),
                    ],
                ));
                cards.push(plain(grid(
                    3,
                    vec![
                        txt("chars", "标点加宽字符集", v.s("chars")).live(),
                        nf("wadd", "标点额外加宽 (mm)", 0.1),
                        nf("spadd", "空格额外加宽 (mm)", 0.1),
                        nf("tabadd", "制表符增量 (mm)", 0.5),
                        nf("base", "基线系数", 0.05),
                        nf("simp", "字形简化阈值", 0.05),
                    ],
                )));
            }
            "firmware" => cards.extend(self.firmware()),
            "macros" => {
                let one = |id: &str, label: &str| txt(id, label, v.s(id)).mono().live();
                let ar = |id: &str, label: &str| plain(vec![row(vec![area(id, label, v.s(id), 3.0, "").mono()])]);
                cards.extend([
                    ar("start", "自定义起始 G-code (startGcode，每行一条或分号分隔)"),
                    ar("end", "自定义结束 G-code (endGcode，每行一条或分号分隔)"),
                    plain(grid(2, vec![one("m1", "快捷宏 1"), one("m2", "快捷宏 2")])),
                    plain(vec![row(vec![one("m3", "快捷宏 3")])]),
                ]);
            }
            _ => {
                let sys = v.b("sysdpi");
                let mut rows = grid(
                    2,
                    vec![
                        nf("maximg", "最大加载图像边长 (px)", 256.0).lim(512.0, 8000.0, 256.0),
                        nf("scale", "底图表格识别形态核比例 (sheetAutoAlignScale)", 1.0).lim(10.0, 200.0, 1.0),
                        nf("dpi", "换算分辨率 (DPI)", 1.0).lim(72.0, 600.0, 1.0).off(sys),
                        chk("sysdpi", &format!("自动使用系统屏幕 DPI ({})", self.sys_dpi), sys).lg().label(" ").grow(1.0),
                    ],
                );
                rows.push(row(vec![chk("done", "书写任务完成后弹出完成提示框", v.b("done")).lg(), gap()]));
                cards.push(card("", vec![], rows));
            }
        }
        View {
            title: "工作室与机器参数设置".into(),
            protect: SECS[self.sec.get()] == "macros" || self.touched.get(),
            cards,
            foot: vec![btn("cancel", "取消"), btn("once", "仅本次会话生效"), btn("ok", "保存至配置文件").st(1)],
            ..Default::default()
        }
    }

    fn act(self: Rc<Self>, id: &str, v: &str) {
        let i = int_or(v, 0).max(0) as usize;
        let id = id.strip_prefix("in.").unwrap_or(id);
        if !matches!(id, "sec" | "cancel" | "once" | "ok" | "enter" | "ctrl-enter") && !self.touched.replace(true) {
            app().ui.set_dlg_protected(true);
        }
        if *self.bad.borrow() == id {
            self.bad.borrow_mut().clear();
        }
        match id {
            "sec" => match self.check() {
                Ok(()) => {
                    self.collect();
                    self.load(i.min(4));
                }
                Err(e) => app().toast(&format!("请先改正输入格式：{e}")),
            },
            "pos" => self.v.set("pos", POS[i.min(3)]),
            "gtype" => self.v.set("gtype", GRBL[i.min(3)]),
            "mtype" => self.v.set("mtype", MARLIN[i.min(3)]),
            "dq" => self.v.set("dq", QUALITY[i.min(2)].0),
            "revxy" | "xrev" | "yrev" | "autozero" | "autosleep" | "singlestep" | "eco" | "done" => self.v.set(id, v == "1"),
            "sysdpi" => {
                let dpi = self.sys_dpi.to_string();
                if v == "1" {
                    self.v.set("dpi", dpi);
                } else if self.v.s("dpi") == dpi {
                    // 取消「使用系统 DPI」时输入框填 298
                    self.v.set("dpi", "298");
                }
                self.v.set("sysdpi", v == "1");
            }
            "rec" => KINDS.iter().for_each(|k| self.set_kind(k, k.4)),
            "reset" => {
                KINDS.iter().for_each(|k| self.set_kind(k, k.3));
                self.v.set("link", 0);
                self.v.set("corner", 0);
            }
            "linkall" => self.v.set(id, v == "1"),
            _ if id.starts_with("k.") => {
                if let Some(k) = KINDS.iter().find(|k| k.0 == &id[2..]) {
                    self.set_kind(k, if v == "1" { k.4 } else { k.3 });
                }
            }
            "edef" => {
                let (pos, spd) = self.ebb;
                self.v.set("steps", "100");
                for (k, x) in [("eup", pct(12000.0, pos)), ("edn", pct(18000.0, pos)), ("eups", pct(750.0, spd)), ("edns", pct(750.0, spd))] {
                    self.v.set(k, num(x));
                }
            }
            "cancel" => return dlg::close(&self),
            "once" => return spawn(self.save(false)),
            "ok" => return spawn(self.save(true)),
            "enter" | "ctrl-enter" => {}
            _ => self.v.set(id, v),
        }
        self.preview();
    }

    fn canvas(self: Rc<Self>, e: CvEv) {
        if let CvEv::Size(w, h) = e {
            self.sample.size.set((w, h));
            self.preview();
        }
    }

    fn closed(self: Rc<Self>) {
        board::clear();
    }
}

/// 配置换了以后：刷新设备栏、状态栏和画布；图像边长上限变了要重载图像，换算 DPI 变了要重载 PDF
/// （PDF 按这个 DPI 换算页面尺寸）（网页版 `onProfileSaved`）。
async fn applied(profile: Value) {
    let a = app();
    let max = |p: &Value| p.get("settings").map(|s| s.i("maxImageSize", 0));
    let dpi = |p: &Value| p.get("settings").map(|s| s.i("dpi", 0));
    let media = {
        let mut st = a.st.borrow_mut();
        let size = max(&st.profile) != max(&profile);
        let pdf = dpi(&st.profile) != dpi(&profile) && st.media.as_ref().is_some_and(|m| m.is_pdf);
        st.profile = profile;
        st.media.as_ref().filter(|_| size || pdf).map(|m| (m.path.clone(), m.pdf_page_index, m.pdf_dpi))
    };
    a.sync_controller();
    a.pull_revision().await;
    if let Some((path, page, dpi)) = media {
        // 重载失败就继续用原来那张
        if let Ok(m) = call(move |s| bh_desk::load_media_for_image_tab(s, path, Some(page), Some(dpi))).await {
            a.st.borrow_mut().media = Some(m);
        }
    }
    a.touch();
    refresh(false).await;
    a.toast("配置已生效");
}

/// 打开设置并停在 `sec` 那一页。
pub fn open(sec: &str) {
    let a = app();
    let st = a.st.borrow();
    let full = |v: i32, d: f64| if v > 0 { v as f64 } else { d };
    let d = Rc::new(Settings {
        sample: Sample::default(),
        p: RefCell::new(st.profile.clone()),
        orig: st.profile.clone(),
        sec: Cell::new(0),
        v: Vals::new(Value::Null),
        kind: st.kind(),
        locked: st.locked_bachin && st.kind() == "Grbl",
        ebb: (full(st.ebb_max.0, 30000.0), full(st.ebb_max.1, 32767.0)),
        sys_dpi: ((96.0 * a.ui.window().scale_factor()).round() as i64).max(72),
        bad: RefCell::default(),
        touched: Cell::new(false),
    });
    drop(st);
    d.load(SECS.iter().position(|s| *s == sec).unwrap_or(0));
    dlg::open(d);
}

#[cfg(test)]
mod tests {

    #[test]
    fn save_merges_only_what_this_window_changed() {
        let orig = json!({"grbl": {"penUpPos": 50, "penDownPos": 0}, "settings": {"feedRate": 1500}});
        let edited = json!({"grbl": {"penUpPos": 50, "penDownPos": 0}, "settings": {"feedRate": 2000}});
        // 窗口开着时连机把抬笔位置同步成了 60
        let now = json!({"grbl": {"penUpPos": 60, "penDownPos": 0}, "settings": {"feedRate": 1500}, "ocr": {"engine": "local"}});
        let m = changes_onto(&orig, &edited, now);
        assert_eq!(m, json!({"grbl": {"penUpPos": 60, "penDownPos": 0}, "settings": {"feedRate": 2000}, "ocr": {"engine": "local"}}));
    }
    use super::*;

    fn settings(kind: &str, p: Value) -> Settings {
        Settings {
            sample: Sample::default(),
            orig: p.clone(),
            p: RefCell::new(p),
            sec: Cell::new(0),
            v: Vals::new(Value::Null),
            kind: kind.into(),
            locked: false,
            ebb: (30000.0, 32767.0),
            sys_dpi: 96,
            bad: RefCell::default(),
            touched: Cell::new(false),
        }
    }

    #[test]
    fn macro_text_is_trimmed_and_joined() {
        assert_eq!(macro_lines("G28\r\n  G92 X0 \n\n"), "G28;G92 X0");
    }

    /// 每一页不改任何东西就保存，配置里原有的值必须原样留下。
    #[test]
    fn untouched_pages_keep_profile() {
        let p = json!({
            "axes": {"pos":"RightDown","revxy":true,"xAxeRev":false,"yAxeRev":true},
            "fontsSet": {"chars":"，。","widthAdd":0.5,"spaceWidthAdd":1,"tabWidthAdd":2,"baseLine":0.9,"randomFirstPos":0.2,"randomY":0.1,"simple":0.3,
                "randomFontSize":[0.9,1.1],"randomSpace":[0.8,1.2],"randomRotate":[-3,4],"randomXScale":[0.95,1],"randomYScale":[1,1.05]},
            "settings": {"feedRate":1800,"jogSpeed":2600,"toolOnDelay":0.1,"toolOffDelay":0.2,"autoSetZero":true,"singleStep":false,"offsetX":1.5,"offsetY":-2,
                "rotate":3,"nearDst":0.25,"maxImageSize":5000,"useSysDpi":false,"dpi":150,"sheetAutoAlignScale":70,"alertFileComplete":false},
            "controller": {"autoSleep":true,"port":"COM9"},
            "grbl": {"type":"Stepper","laserS":900,"penUpPos":40,"penDownPos":5,"zOn":3.5,"zOff":0,"zSpeed":1200,"ecoServo":true},
            "advanced": {"startGcode":"G28;G92 X0","endGcode":"M5","macro1":"a","macro2":"b","macro3":""},
        });
        let s = settings("Grbl", p.clone());
        for i in 0..5 {
            s.load(i);
            s.collect();
        }
        assert_eq!(*s.p.borrow(), p);
    }

    #[test]
    fn ebb_percent_round_trip() {
        let s = settings("Ebb", json!({"settings":{},"controller":{},"ebb":{"mmToSteps":80,"penUpPos":12000,"penDownPos":18000,"penUpSpeed":750,"penDownSpeed":750}}));
        s.load(2);
        assert_eq!((s.v.s("eup"), s.v.s("edn"), s.v.s("eups")), ("40".into(), "60".into(), "2".into()));
        s.collect();
        {
            // 滑块没动：原始值原样留着（以前 750 → 2% → 655）
            let p = s.p.borrow();
            assert_eq!((p["ebb"]["penUpPos"].as_i64(), p["ebb"]["penUpSpeed"].as_i64()), (Some(12000), Some(750)));
            assert_eq!(p["ebb"]["mmToSteps"].as_i64(), Some(80));
        }
        // 动过的才按百分比换算
        s.v.set("eups", "10");
        s.v.set("steps", "79.6");
        s.collect();
        let p = s.p.borrow();
        assert_eq!((p["ebb"]["penUpSpeed"].as_i64(), p["ebb"]["penDownSpeed"].as_i64()), (Some(3277), Some(750)));
        assert_eq!(p["ebb"]["mmToSteps"].as_i64(), Some(80));
    }

    #[test]
    fn from_pct_keeps_untouched_value() {
        assert_eq!(from_pct(2.0, Some(750.0), 32767.0), 750);
        assert_eq!(from_pct(3.0, Some(750.0), 32767.0), 983);
        assert_eq!(from_pct(40.0, None, 30000.0), 12000);
    }

    #[test]
    fn ranges() {
        assert!(out_of_range("maximg", 16000.0).is_some());
        assert!(out_of_range("maximg", 8000.0).is_none());
        assert!(out_of_range("ond", 0.2).is_none());
        assert!(out_of_range("ond", 200.0).is_some());
        assert!(out_of_range("offd", -1.0).is_some());
        assert!(out_of_range("zspd", 3000.0).is_none());
        assert!(out_of_range("zspd", 10.0).is_some());
        assert!(out_of_range("steps", 0.0).is_some());
        assert!(out_of_range("zon", -2.0).is_none());
        assert!(out_of_range("wv", 150.0).is_some());
        assert!(out_of_range("rt0", -5.0).is_none());
        // 不在表里的不管
        assert!(out_of_range("ox", 1e6).is_none());
        // 表里每一项都不能把出厂值判成不合法
        let s = settings("Grbl", json!({}));
        for sec in 0..5 {
            s.load(sec);
            for k in s.numbers() {
                let x: f64 = s.v.s(&k).parse().unwrap_or(0.0);
                assert!(out_of_range(&k, x).is_none(), "{k} 的出厂值 {x} 被判成超出范围");
            }
        }
        for kind in ["Marlin", "Ebb"] {
            let s = settings(kind, json!({}));
            s.load(2);
            for k in s.numbers() {
                let x: f64 = s.v.s(&k).parse().unwrap_or(0.0);
                assert!(out_of_range(&k, x).is_none(), "{kind} {k} 的出厂值 {x} 被判成超出范围");
            }
        }
    }
}
