//! 笔记、文字、方格页正文的自动备份：程序意外关闭后，下次启动能找回来。
//!
//! 和画布的自动备份同一套槽位规则（见 [`crate::autosave`]），只是另存一份 `text-autosave*.json`。
//! 只备份用户自己写的字：开头的示例、已经存成 `.word` 的，由界面判断后不送过来。
//! 文字页整份按 `.word` 的格式存，每个字的字号、字体、段落格式都在。

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::autosave::{self, Autosave};
use crate::{current_hh_mm, load_word_str, word_file_json, LoadedWordResp, SharedState, WordRenderReq};

/// 备份文件名的开头。
pub const STEM: &str = "text-autosave";

/// 界面送来的正文；没有自己写的字的页是 `None`。
#[derive(Default)]
pub struct TextPages {
    /// 笔记页、方格页的正文和逐行微调。
    pub note: Option<Value>,
    pub grid: Option<Value>,
    /// 文字页要不要存。里面是还没排过版时用的参数，排过的直接取后端那份文档。
    pub word: Option<Option<WordRenderReq>>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Saved {
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    grid: Option<Value>,
    /// `.word` 文件的内容。
    #[serde(skip_serializing_if = "Option::is_none")]
    word: Option<String>,
    word_text: String,
}

impl Saved {
    fn parse(text: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(text.trim_start_matches('\u{feff}'))
    }

    /// 有字的页：`(页名, 正文)`。
    fn pages(&self) -> Vec<(&'static str, String)> {
        let of = |v: &Option<Value>| v.as_ref().and_then(|v| v["text"].as_str()).unwrap_or("").to_string();
        let word = if self.word.is_some() { self.word_text.clone() } else { String::new() };
        [("笔记", of(&self.note)), ("文字", word), ("方格", of(&self.grid))].into_iter().filter(|p| !p.1.trim().is_empty()).collect()
    }
}

/// 有改动就写一份，写了返回时刻。三页都没有自己的字时删掉本槽位的，免得下次误提示。
pub fn text_autosave_tick(state: &SharedState, p: TextPages) -> Result<Option<String>, String> {
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    // 启动时的恢复提示还没答复前不写也不删
    if !inner.text_autosave.as_ref().is_some_and(|a| a.armed) {
        return Ok(None);
    }
    let mut s = Saved { note: p.note, grid: p.grid, ..Default::default() };
    if let Some(req) = p.word {
        let (json, text) = word_file_json(state, &inner, req)?;
        (s.word, s.word_text) = (Some(json), text);
    }
    let Some(a) = inner.text_autosave.as_mut() else { return Ok(None) };
    if s.pages().is_empty() {
        a.remove_own();
        a.written.clear();
        return Ok(None);
    }
    let json = serde_json::to_string(&s).map_err(|e| e.to_string())?;
    if a.written == json && a.own_file().exists() {
        return Ok(None);
    }
    a.write(&json).map_err(|e| format!("自动备份正文失败：{e}"))?;
    a.written = json;
    Ok(Some(current_hh_mm()))
}

/// 启动时找到的没存的正文。
pub struct TextPending {
    /// `(页名, 正文)`。
    pub pages: Vec<(&'static str, String)>,
    /// 文件修改时间 `MM-dd HH:mm`。
    pub stamp: String,
}

/// 启动时检查有没有没存的正文。没有就直接开始自动备份；有则等答复（恢复或另存）后再开始。
pub fn text_check_autosave(state: &SharedState) -> Result<Option<TextPending>, String> {
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let Some(a) = inner.text_autosave.as_mut() else { return Ok(None) };
    // 从新到旧挑第一份读得懂的；读不懂的改名留着，别挡住后面完好的
    for c in a.candidates(None) {
        let Ok(s) = Saved::parse(&c.text) else {
            let _ = a.move_to_backup(&c.path);
            continue;
        };
        let pages = s.pages();
        if pages.is_empty() {
            continue;
        }
        a.pending = Some(c.path);
        a.armed = false;
        return Ok(Some(TextPending { pages, stamp: autosave::format_local(c.modified, autosave::Stamp::Prompt) }));
    }
    a.pending = None;
    a.armed = true;
    Ok(None)
}

/// 恢复出来的正文，由界面放回各页。
#[derive(Default)]
pub struct TextRestored {
    pub note: Option<Value>,
    pub grid: Option<Value>,
    pub word: Option<LoadedWordResp>,
    /// 文字页那份载不进来的原因（其余两页照常恢复，备份文件另外留着）。
    pub word_error: Option<String>,
}

pub fn text_restore_autosave(state: &SharedState) -> Result<TextRestored, String> {
    let s = {
        let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
        let a = inner.text_autosave.as_mut().ok_or("未配置自动保存目录")?;
        // 无论成败都开始自动备份，否则本次运行一直不备份
        a.armed = true;
        let src = a.pending.take().ok_or("没有待恢复的正文")?;
        let read = std::fs::read_to_string(&src).map_err(|e| e.to_string()).and_then(|t| Saved::parse(&t).map_err(|e| e.to_string()));
        match read {
            Ok(s) => {
                let _ = a.adopt(&src);
                s
            }
            Err(e) => {
                let _ = a.move_to_backup(&src);
                return Err(format!("读取正文备份失败：{e}"));
            }
        }
    };
    let mut out = TextRestored { note: s.note, grid: s.grid, ..Default::default() };
    if let Some(w) = &s.word {
        match load_word_str(state, w) {
            Ok(r) => out.word = Some(r),
            Err(e) => {
                out.word_error = Some(e);
                // 已经开始自动备份了，不挪开的话马上被没有文字页的那份盖掉
                if let Some(a) = state.inner.lock().map_err(|_| "状态锁异常")?.text_autosave.as_ref() {
                    let _ = a.move_to_backup(&a.own_file());
                }
            }
        }
    }
    Ok(out)
}

/// 不恢复：备份改名留着，另写一份记事本能直接看的 `.txt`，返回它的路径。
pub fn text_backup_autosave(state: &SharedState) -> Result<Option<String>, String> {
    let mut inner = state.inner.lock().map_err(|_| "状态锁异常")?;
    let Some(a) = inner.text_autosave.as_mut() else { return Ok(None) };
    a.armed = true;
    let Some(src) = a.pending.take() else { return Ok(None) };
    // 自己槽位里可能还有一份更早的，没提起过，也留住
    let own = a.own_file();
    if own != src && own.exists() {
        keep(a, &own)?;
    }
    keep(a, &src).map(Some)
}

fn keep(a: &Autosave, src: &Path) -> Result<String, String> {
    let kept = a.move_to_backup(src).map_err(|e| format!("另存为备份失败：{e}"))?;
    let pages = std::fs::read_to_string(&kept).ok().and_then(|t| Saved::parse(&t).ok()).map(|s| s.pages()).unwrap_or_default();
    let body: Vec<String> = pages.iter().map(|(n, t)| format!("【{n}页】\n{t}\n")).collect();
    let txt = kept.with_extension("txt");
    // 带 BOM，老版本记事本也不会当成乱码
    let text = format!("\u{feff}{}", body.join("\n")).replace("\r\n", "\n").replace('\n', "\r\n");
    let shown = if std::fs::write(&txt, text).is_ok() { txt } else { kept };
    Ok(shown.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::testkit::{kit, Kit};
    use crate::{MachineType, WordEditAction};

    /// 等于在同一台电脑上（重新）打开程序。
    fn start(name: &str, dir: &Path) -> Kit {
        let k = kit(name, MachineType::Grbl);
        k.state.inner.lock().unwrap().text_autosave = Some(Autosave::claim_as(dir.to_path_buf(), STEM));
        k
    }

    fn word_req(text: &str) -> WordRenderReq {
        serde_json::from_value(json!({
            "pageWidthMm":210.0,"pageHeightMm":297.0,"leftGapMm":20.0,"rightGapMm":20.0,"topGapMm":20.0,"bottomGapMm":20.0,"lineNum":20,
            "charSpaceMm":1.0,"textSizePct":100.0,"speType":0,"speValueMm":0.0,"leftIndentMm":0.0,"rightIndentMm":0.0,"align":"Left",
            "fonts":["t.gfont"],"chances":[20],"text":text,"activePage":0
        }))
        .unwrap()
    }

    fn note(t: &str) -> TextPages {
        TextPages { note: Some(json!({ "text": t })), ..Default::default() }
    }

    fn files(dir: &Path, ext: &str) -> Vec<std::path::PathBuf> {
        let mut v: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == ext)).collect();
        v.sort();
        v
    }

    /// 画布没改过的元素用上次排好的：每一步都要和全部重新排的一模一样。
    #[test]
    fn reused_layout_equals_a_fresh_one() {
        let k = kit("laid", MachineType::Grbl);
        let add = |id: Option<usize>, text: &str, x: f32| {
            let r = serde_json::from_value(json!({"id":id,"name":"字","text":text,"xMm":x,"yMm":10.0,"widthMm":60.0,"sizeMm":7.0,"spaceMm":0.5,"lineGapOffsetMm":1.0,
                "rotationDeg":0.0,"fonts":["t.gfont"],"chances":[20],"autoGp":false,"gpNum":0,"firstLineAlign":"LEFT"}));
            crate::excel_upsert_text(&k.state, r.unwrap()).unwrap();
        };
        let page = || {
            let i = k.state.inner.lock().unwrap();
            format!("{:?}{:?}", i.last_pages_preview_mm, i.last_pages_machine)
        };
        let same = |what: &str| {
            crate::render_excel_snapshot(&k.state).unwrap();
            let used = page();
            {
                let mut d = k.state.doc.lock().unwrap();
                let e = d.engine.as_mut().unwrap();
                e.fonts = bh_layout::FontLib::open(e.fonts.file_paths()[0].parent().unwrap()).unwrap();
            }
            crate::render_excel_snapshot(&k.state).unwrap();
            assert!(used == page(), "{what}");
            assert!(used.len() > 100);
        };
        for (i, t) in ["一二三", "四五", "一二三"].iter().enumerate() {
            add(None, t, 10.0 * i as f32);
        }
        k.line(vec![[0.0, 0.0], [30.0, 10.0]], 20.0, 20.0);
        same("刚放上");
        add(Some(1), "四五六七", 12.0);
        same("改中间一个的字，后面的抖动跟着变");
        let edit = |f: &dyn Fn(&mut Vec<bh_config::template::Element>)| f(&mut k.state.doc.lock().unwrap().template.items);
        edit(&|v| (v[0].x, v[0].rotation) = (99.0, Some(0.5)));
        same("只挪、只转");
        edit(&|v| v.swap(0, 2));
        same("换先后");
        edit(&|v| drop(v.remove(1)));
        same("删一个");
        k.state.doc.lock().unwrap().engine.as_mut().unwrap().fs.morph = Some(Default::default());
        same("改字体设置");
        k.state.inner.lock().unwrap().glyph_seed(2, true);
        same("刷新");
    }

    /// 去空的页签转一圈再回文字页：路径要在，不能画面有字、点写却说没有路径。
    #[test]
    fn word_page_can_be_written_after_visiting_an_empty_tab() {
        let k = kit("empty_tab", MachineType::Grbl);
        let points = || k.state.inner.lock().unwrap().last_pages_machine.iter().flatten().count();
        crate::render_word_tab(&k.state, word_req("一二三")).unwrap();
        let n = points();
        assert!(n > 0);
        crate::activate_empty_mode(&k.state, 4).unwrap();
        assert_eq!(points(), 0);
        crate::render_word_tab(&k.state, word_req("一二三")).unwrap();
        assert_eq!(points(), n);
    }

    #[test]
    fn text_comes_back_after_a_crash_with_its_formatting() {
        let home = kit("textsave_home", MachineType::Grbl);
        let dir = home.dir.join("auto");
        let k = start("textsave_a", &dir);
        assert!(text_check_autosave(&k.state).unwrap().is_none());
        crate::render_word_tab(&k.state, word_req("一二三四五")).unwrap();
        // 中间两个字放大一倍
        let big: WordEditAction =
            serde_json::from_value(json!({"op":"setRangeSize","start":1,"end":3,"cursor":3,"textSizePct":200.0})).unwrap();
        crate::commands_ext::word_apply_action(&k.state, big).unwrap();
        let pages = || TextPages {
            note: Some(json!({"text":"七八九"})),
            grid: Some(json!({"text":"六七","customLineOffsets":{"0":2},"customStartOffsets":{}})),
            word: Some(None),
        };
        assert!(text_autosave_tick(&k.state, pages()).unwrap().is_some());
        // 没有改动就不再写盘
        assert!(text_autosave_tick(&k.state, pages()).unwrap().is_none());
        drop(k);

        let k = start("textsave_b", &dir);
        let p = text_check_autosave(&k.state).unwrap().unwrap();
        assert_eq!(p.pages.iter().map(|x| (x.0, x.1.as_str())).collect::<Vec<_>>(), [("笔记", "七八九"), ("文字", "一二三四五"), ("方格", "六七")]);
        // 还没答复：不写也不删
        assert!(text_autosave_tick(&k.state, note("新写的")).unwrap().is_none());
        assert!(text_autosave_tick(&k.state, TextPages::default()).unwrap().is_none());
        let r = text_restore_autosave(&k.state).unwrap();
        assert_eq!(r.note.unwrap()["text"], "七八九");
        assert_eq!(r.grid.unwrap()["customLineOffsets"]["0"], 2);
        assert_eq!(r.word.unwrap().text, "一二三四五");
        let sizes: Vec<f32> = k.state.inner.lock().unwrap().word_doc.as_ref().unwrap().chars.iter().map(|c| c.text_size).collect();
        assert_eq!(sizes, [1.0, 2.0, 2.0, 1.0, 1.0]);
        // 都清空了：备份跟着删，下次不再提示
        text_autosave_tick(&k.state, TextPages::default()).unwrap();
        drop(k);
        assert!(text_check_autosave(&start("textsave_c", &dir).state).unwrap().is_none());
    }

    /// 文字页：打字、删字、改格式都能一步步退回去，字和格式跟当时一样；重做也是。
    #[test]
    fn word_edits_can_be_undone_and_redone() {
        let k = start("word_undo", &kit("word_undo_home", MachineType::Grbl).dir.join("auto"));
        let go = |v: Value| crate::commands_ext::word_apply_action(&k.state, serde_json::from_value(v).unwrap()).map(|r| (r.plain_text, r.cursor, r.sel_start, r.sel_end));
        let look = || {
            let i = k.state.inner.lock().unwrap();
            let d = i.word_doc.as_ref().unwrap();
            let c: Vec<_> = d.chars.iter().map(|c| (c.ch, c.text_size, c.font_name.clone(), c.align, format!("{:?}", c.local_path), c.tx)).collect();
            (c, d.paragraphs.iter().map(|p| (p.chars.clone(), p.indent)).collect::<Vec<_>>())
        };
        let ins = |pos: usize, a: usize, b: usize, t: &str| json!({"op":"insertText","pos":pos,"selStart":a,"selEnd":b,"text":t,"charSpaceMm":1.0,"textSizePct":100.0});
        crate::render_word_tab(&k.state, word_req("一二三\n四五六")).unwrap();
        assert!(go(json!({"op":"undo"})).unwrap_err().contains("没有可撤销"), "刚打开的不能撤");
        let steps = [
            json!({"op":"setRangeSize","start":1,"end":3,"cursor":3,"textSizePct":200.0}),
            json!({"op":"setParagraphIndent","start":4,"end":4,"cursor":5,"indent":{"speType":1,"speValue":8.0,"leftValue":0.0,"rightValue":0.0}}),
            json!({"op":"deleteRange","start":2,"end":5}),
            json!({"op":"setLineAlign","start":0,"end":0,"cursor":0,"align":"Center"}),
            ins(1, 1, 2, "七\n八"),
            ins(0, 0, 6, "九"),
        ];
        let mut seen = vec![look()];
        for s in steps {
            go(s.clone()).unwrap_or_else(|e| panic!("{s}: {e}"));
            assert_ne!(&look(), seen.last().unwrap(), "{s}");
            seen.push(look());
        }
        // 挪光标、换纸张不算一步，也不影响往回退
        go(json!({"op":"selectOrMove","activePage":0,"cursor":0,"selStart":0,"selEnd":0})).unwrap();
        for i in (0..seen.len() - 1).rev() {
            let r = go(json!({"op":"undo"})).unwrap();
            assert!(look() == seen[i], "退到第 {i} 步不一样：{r:?}");
            if i == seen.len() - 2 {
                assert_eq!((r.1, r.2, r.3), (0, 0, 6), "误打的字撤回来，原来的选区也回来");
            }
        }
        assert!(go(json!({"op":"undo"})).is_err());
        for s in &seen[1..] {
            go(json!({"op":"redo"})).unwrap();
            assert!(look() == *s);
        }
        // 整篇换成拖进来的 TXT 能撤；打开另一份 .word 就不能再撤到上一份
        crate::render_word_tab(&k.state, word_req("五五")).unwrap();
        assert_eq!(go(json!({"op":"undo"})).unwrap().0, "九");
        let p = k.dir.join("a.word");
        crate::save_word_file(&k.state, p.display().to_string(), None).unwrap();
        crate::load_word_file(&k.state, p.display().to_string()).unwrap();
        assert!(go(json!({"op":"undo"})).is_err());
    }

    #[test]
    fn declining_keeps_a_readable_copy() {
        let home = kit("textsave_no", MachineType::Grbl);
        let dir = home.dir.join("auto");
        let k = start("textsave_d", &dir);
        text_check_autosave(&k.state).unwrap();
        text_autosave_tick(&k.state, note("一\n二")).unwrap();
        drop(k);
        let k = start("textsave_e", &dir);
        text_check_autosave(&k.state).unwrap().unwrap();
        let txt = text_backup_autosave(&k.state).unwrap().unwrap();
        assert_eq!(std::fs::read_to_string(&txt).unwrap(), "\u{feff}【笔记页】\r\n一\r\n二\r\n");
        text_autosave_tick(&k.state, note("三")).unwrap();
        assert_eq!(files(&dir, "json").len(), 2, "旧的那份没被新写的盖掉");
    }

    /// 最新那份坏了，照样能找回旧一点的；文字页载不进来时，笔记照常恢复，备份留着。
    #[test]
    fn a_broken_backup_does_not_hide_or_lose_the_rest() {
        let home = kit("textsave_bad", MachineType::Grbl);
        let dir = home.dir.join("auto");
        std::fs::create_dir_all(&dir).unwrap();
        let good = r#"{"note":{"text":"一二"},"word":"{不是文档}","wordText":"三"}"#;
        std::fs::write(dir.join("text-autosave-2.json"), good).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::write(dir.join("text-autosave.json"), "{半截").unwrap();
        let k = start("textsave_f", &dir);
        assert_eq!(text_check_autosave(&k.state).unwrap().unwrap().pages.len(), 2);
        let r = text_restore_autosave(&k.state).unwrap();
        assert_eq!(r.note.unwrap()["text"], "一二");
        assert!(r.word.is_none() && r.word_error.is_some());
        text_autosave_tick(&k.state, note("一二")).unwrap();
        let all: Vec<String> = files(&dir, "json").iter().map(|p| std::fs::read_to_string(p).unwrap()).collect();
        assert!(all.iter().any(|t| t == good) && all.iter().any(|t| t == "{半截"), "{all:?}");
    }
}
