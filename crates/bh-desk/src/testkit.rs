//! 测试公用：带一款小字体的共享状态。

use std::path::PathBuf;

use crate::tests::test_shared;
use crate::*;

pub(crate) struct Kit {
    pub state: SharedState,
    pub dir: PathBuf,
}

impl Drop for Kit {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// 每个字两笔：一横一竖。
pub(crate) fn kit(name: &str, kind: MachineType) -> Kit {
    use bh_gfont::{write_v4, FontKind, Glyph, Header, DEFAULT_MAKER};
    let dir = std::env::temp_dir().join(format!("bh_kit_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let gl: Vec<Glyph> = "一二三四五六七八九十。abcdefg0123456789"
        .encode_utf16()
        .map(|ch| Glyph { ch, coords: vec![-30.0, 0.0, 30.0, 0.0, 0.0, -30.0, 0.0, 30.0], types: vec![0, 1, 0, 1] })
        .collect();
    let hdr = Header {
        version: 4,
        e: DEFAULT_MAKER.into(),
        kind: FontKind::Chinese2500,
        name: "t".into(),
        author: "test".into(),
        c: String::new(),
        size: 100,
        glyph_count: gl.len() as i32,
        n: String::new(),
        o: String::new(),
    };
    std::fs::write(dir.join("t.gfont"), write_v4(&hdr, &gl).unwrap()).unwrap();
    let d = DefaultConfig::default();
    let machine = MachineData { name: Some("测试机".into()), kind: Some(kind), is_default: true, extra: Default::default() };
    let prof = MachineProfileConfig::defaults(&d, machine);
    let doc = bh_api::Doc::with_engine(bh_api::Engine {
        fonts: FontLib::open(&dir).unwrap(),
        rng: Rngs::with_seed(1),
        fs: bh_config::model::FontsSetData::defaults(&d),
        d: d.clone(),
        canvas: Canvas::a4(prof.axes.clone()),
    });
    Kit { state: test_shared(doc, &d, &prof), dir }
}

impl Kit {
    pub fn text(&self, id: Option<usize>, text: &str, x: f32, y: f32) -> ExcelCanvasSnapshot {
        let req: UpsertTextReq = serde_json::from_value(json!({
            "id":id,"name":"字","text":text,"xMm":x,"yMm":y,"widthMm":120.0,"sizeMm":8.0,"spaceMm":1.0,"lineGapOffsetMm":1.0,"rotationDeg":0.0,
            "fonts":["t.gfont"],"chances":[20],"autoGp":false,"gpNum":0,"firstLineAlign":"LEFT"
        }))
        .unwrap();
        excel_upsert_text(&self.state, req).unwrap()
    }

    pub fn line(&self, pts: Vec<[f64; 2]>, x: f32, y: f32) -> ExcelCanvasSnapshot {
        excel_upsert_vector(&self.state, None, "线".into(), "polyline".into(), false, 0.4, pts, Vec::new(), x, y, 0.0).unwrap()
    }

    pub fn gcode(&self, page: usize) -> Result<String, String> {
        build_active_page_gcode(&self.state.inner.lock().unwrap(), page)
    }
}

/// 记录收到了什么的假写字机：每行马上回 `ok`，`left` 行之后不再应答（等于断线、断电）。
#[derive(Default)]
pub(crate) struct Rec {
    pub lines: Vec<String>,
    pub bytes: Vec<u8>,
    pub left: Option<usize>,
    acc: Vec<u8>,
    rx: Vec<u8>,
    kind: Option<MachineType>,
}

#[derive(Clone)]
pub(crate) struct RecPort(pub Arc<Mutex<Rec>>);

impl RecPort {
    pub fn new(kind: MachineType) -> Self {
        RecPort(Arc::new(Mutex::new(Rec { kind: Some(kind), ..Default::default() })))
    }

    /// 接到串口管理上，等于点了「连接」。
    pub fn plug(&self, s: &SharedState) {
        let mut m = s.serial.lock().unwrap();
        m.machine.connect(Box::new(self.clone()), "假端口", 115200, serial_mgr::now_ms());
        for _ in 0..40 {
            m.tick();
        }
        self.0.lock().unwrap().lines.clear();
        self.0.lock().unwrap().bytes.clear();
    }
}

impl bh_serial::Transport for RecPort {
    fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        let mut r = self.0.lock().unwrap();
        let eol: &[u8] = if matches!(r.kind, Some(MachineType::Grbl | MachineType::Ebb)) { b"\r\n" } else { b"\n" };
        for &b in data {
            if b == 0x18 {
                if r.kind == Some(MachineType::Grbl) {
                    r.rx.extend(b"Grbl 1.1h ['$' for help]\r\n");
                }
            } else if b >= 0x80 || b == b'?' {
                r.bytes.push(b);
            } else if b == b'\n' {
                let l = String::from_utf8(std::mem::take(&mut r.acc)).unwrap().trim().to_string();
                if r.left == Some(0) || l.is_empty() {
                    continue;
                }
                r.left = r.left.map(|n| n - 1);
                if l == "V" {
                    r.rx.extend(b"EBBv13_and_above EB Firmware Version 2.7.0\r\n");
                } else {
                    if l == "M115" {
                        r.rx.extend(b"FIRMWARE_NAME:Marlin 2.1.2\n");
                    }
                    let ok = if r.kind == Some(MachineType::Ebb) { b"OK" } else { b"ok" };
                    r.rx.extend(ok);
                    r.rx.extend(eol);
                }
                r.lines.push(l);
            } else {
                r.acc.push(b);
            }
        }
        Ok(())
    }
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut r = self.0.lock().unwrap();
        let n = buf.len().min(r.rx.len()).min(64);
        buf[..n].copy_from_slice(&r.rx[..n]);
        r.rx.drain(..n);
        Ok(n)
    }
    fn is_open(&self) -> bool {
        true
    }
    fn close(&mut self) {}
}
