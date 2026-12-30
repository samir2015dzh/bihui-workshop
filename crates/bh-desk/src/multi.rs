//! 画布多选和成组：一次改多个元素，撤销时也一起退回。

use std::collections::HashMap;

use bh_config::template::Element;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{mm2px, render_excel_snapshot_with_focus, ExcelCanvasSnapshot, SharedState};

/// 模板元素里记分组号的键。旧版程序不认识它，会原样忽略。
pub const GROUP: &str = "group";

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum MultiOp {
    /// 移动、对齐、等距都走这个：给出每个元素的新位置（毫米）。锁定的元素不动。
    Place { pos: Vec<(usize, f32, f32)> },
    Delete,
    Duplicate,
    Paste { elements: Vec<Element> },
    Group,
    Ungroup,
    Lock { on: bool },
    BringToFront,
    SendToBack,
}

pub fn group_of(el: &Element) -> Option<i64> {
    el.extra.get(GROUP).and_then(Value::as_i64)
}

pub fn locked(el: &Element) -> bool {
    el.extra.get("locked").and_then(Value::as_bool).unwrap_or(false)
}

pub(crate) fn next_group(items: &[Element]) -> i64 {
    items.iter().filter_map(group_of).max().unwrap_or(0) + 1
}

/// 复制出来的元素自成一组，不和原来的混在一起；组里只复制了一个就不再算组。
fn regroup(copies: &mut [Element], mut next: i64) {
    let mut count: HashMap<i64, usize> = HashMap::new();
    for g in copies.iter().filter_map(group_of) {
        *count.entry(g).or_default() += 1;
    }
    let mut map: HashMap<i64, i64> = HashMap::new();
    for el in copies {
        let Some(g) = group_of(el) else { continue };
        if count[&g] < 2 {
            el.extra.remove(GROUP);
            continue;
        }
        let new = *map.entry(g).or_insert_with(|| {
            next += 1;
            next - 1
        });
        el.extra.insert(GROUP.into(), json!(new));
    }
}

pub fn excel_multi(state: &SharedState, ids: Vec<usize>, op: MultiOp) -> Result<ExcelCanvasSnapshot, String> {
    let focus;
    {
        let mut doc = state.doc.lock().map_err(|_| "文档锁异常")?;
        let dpi = doc.engine.as_ref().map_or(96, |e| e.canvas.dpi);
        let n = doc.template.items.len();
        let mut ids: Vec<usize> = ids.into_iter().filter(|&i| i < n).collect();
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() && !matches!(op, MultiOp::Paste { .. }) {
            return Err("没有选中元素".into());
        }
        let shifted = |mut el: Element| {
            el.x += mm2px(8.0, dpi) as f64;
            el.y += mm2px(8.0, dpi) as f64;
            el.extra.remove("locked");
            el
        };
        match op {
            MultiOp::Place { pos } => {
                let free: Vec<_> = pos.into_iter().filter(|p| p.0 < n && !locked(&doc.template.items[p.0])).collect();
                if free.is_empty() {
                    return Err("选中的元素都已锁定，请先解锁".into());
                }
                doc.push_undo();
                for (i, x, y) in free {
                    doc.template.items[i].x = mm2px(x, dpi) as f64;
                    doc.template.items[i].y = mm2px(y, dpi) as f64;
                }
                focus = ids;
            }
            MultiOp::Delete => {
                let gone: Vec<usize> = ids.iter().copied().filter(|&i| !locked(&doc.template.items[i])).collect();
                if gone.is_empty() {
                    return Err("选中的元素都已锁定，请先解锁".into());
                }
                doc.push_undo();
                for i in gone.into_iter().rev() {
                    doc.template.items.remove(i);
                }
                focus = Vec::new();
            }
            MultiOp::Duplicate | MultiOp::Paste { .. } => {
                let mut copies: Vec<Element> = match op {
                    MultiOp::Paste { elements } => elements.into_iter().map(shifted).collect(),
                    _ => ids.iter().map(|&i| shifted(doc.template.items[i].clone())).collect(),
                };
                if copies.is_empty() {
                    return Err("剪贴板里没有元素".into());
                }
                regroup(&mut copies, next_group(&doc.template.items));
                let copies = copies.into_iter().map(|e| doc.normalize_element(e)).collect::<Result<Vec<_>, _>>()?;
                doc.push_undo();
                let k = copies.len();
                doc.template.items.extend(copies);
                focus = (n..n + k).collect();
            }
            MultiOp::Group => {
                if ids.len() < 2 {
                    return Err("至少选两个元素才能成组".into());
                }
                let g = next_group(&doc.template.items);
                doc.push_undo();
                for &i in &ids {
                    doc.template.items[i].extra.insert(GROUP.into(), json!(g));
                }
                focus = ids;
            }
            MultiOp::Ungroup => {
                if !ids.iter().any(|&i| group_of(&doc.template.items[i]).is_some()) {
                    return Err("选中的元素没有成组".into());
                }
                doc.push_undo();
                for &i in &ids {
                    doc.template.items[i].extra.remove(GROUP);
                }
                focus = ids;
            }
            MultiOp::Lock { on } => {
                doc.push_undo();
                for &i in &ids {
                    let x = &mut doc.template.items[i].extra;
                    if on {
                        x.insert("locked".into(), json!(true));
                    } else {
                        x.remove("locked");
                    }
                }
                focus = ids;
            }
            MultiOp::BringToFront | MultiOp::SendToBack => {
                doc.push_undo();
                let (mut sel, mut rest) = (Vec::new(), Vec::new());
                for (i, el) in std::mem::take(&mut doc.template.items).into_iter().enumerate() {
                    if ids.binary_search(&i).is_ok() { sel.push(el) } else { rest.push(el) }
                }
                let (k, r) = (sel.len(), rest.len());
                if matches!(op, MultiOp::BringToFront) {
                    rest.extend(sel);
                    doc.template.items = rest;
                    focus = (r..r + k).collect();
                } else {
                    sel.extend(rest);
                    doc.template.items = sel;
                    focus = (0..k).collect();
                }
            }
        }
    }
    let mut snap = render_excel_snapshot_with_focus(state, (focus.len() == 1).then(|| focus[0]))?;
    if focus.len() > 1 {
        snap.focus_ids = focus;
    }
    Ok(snap)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::kit;
    use crate::{excel_load_template, excel_save_template, excel_transform_box, excel_undo, get_excel_canvas, BoxTransformOp};
    use bh_config::model::MachineType;

    fn groups(s: &ExcelCanvasSnapshot) -> Vec<Option<i64>> {
        s.elements.iter().map(|e| group_of(&e.raw)).collect()
    }

    #[test]
    fn group_moves_together_undoes_and_survives_edit_and_save() {
        let k = kit("multi", MachineType::Grbl);
        k.text(None, "一二三", 20.0, 20.0);
        k.line(vec![[0.0, 0.0], [10.0, 10.0]], 60.0, 60.0);
        let before = k.line(vec![[0.0, 0.0], [5.0, 5.0]], 90.0, 90.0);
        let go = |ids: Vec<usize>, op| excel_multi(&k.state, ids, op);
        let s = go(vec![0, 1], MultiOp::Group).unwrap();
        assert_eq!(groups(&s), [Some(1), Some(1), None]);
        assert_eq!(s.focus_ids, [0, 1]);

        let s = go(vec![0, 1], MultiOp::Place { pos: vec![(0, 30.0, 25.0), (1, 70.0, 65.0)] }).unwrap();
        assert!((s.elements[1].x_mm - 70.0).abs() < 0.01 && (s.elements[0].y_mm - 25.0).abs() < 0.01);
        assert!((s.elements[2].x_mm - before.elements[2].x_mm).abs() < 1e-3, "组外的不动");

        // 改文字、缩放都会重建元素，分组要留着
        let s = k.text(Some(0), "四五六七", 30.0, 25.0);
        assert_eq!(groups(&s)[0], Some(1));
        let s = excel_transform_box(&k.state, 1, BoxTransformOp::Resize { new_w_mm: 20.0, new_h_mm: 20.0, auto_height: false }).unwrap();
        assert_eq!(groups(&s)[1], Some(1));

        // 复制出来的自成一组
        let s = go(vec![0, 1], MultiOp::Duplicate).unwrap();
        assert_eq!(groups(&s), [Some(1), Some(1), None, Some(2), Some(2)]);
        let s = excel_undo(&k.state).unwrap();
        assert_eq!(s.elements.len(), 3, "复制一步退回");

        let f = k.dir.join("t.json").display().to_string();
        excel_save_template(&k.state, f.clone()).unwrap();
        let s = excel_load_template(&k.state, f, Some(false)).unwrap();
        assert_eq!(groups(&s), [Some(1), Some(1), None], "存模板再打开，分组还在");

        let s = go(vec![0, 1], MultiOp::Ungroup).unwrap();
        assert_eq!(groups(&s), [None, None, None]);
        let s = excel_undo(&k.state).unwrap();
        assert_eq!(groups(&s), [Some(1), Some(1), None], "取消分组也能撤销");

        let s = go(vec![0, 1, 2], MultiOp::Delete).unwrap();
        assert!(s.elements.is_empty());
        assert_eq!(excel_undo(&k.state).unwrap().elements.len(), 3);
    }

    #[test]
    fn locked_elements_stay_and_order_is_kept() {
        let k = kit("multi_lock", MachineType::Grbl);
        for i in 0..4 {
            k.line(vec![[0.0, 0.0], [5.0 + i as f64, 5.0]], 10.0 * i as f32, 10.0);
        }
        let go = |ids: Vec<usize>, op| excel_multi(&k.state, ids, op);
        go(vec![1], MultiOp::Lock { on: true }).unwrap();
        let s = go(vec![0, 1], MultiOp::Place { pos: vec![(0, 50.0, 50.0), (1, 50.0, 50.0)] }).unwrap();
        assert!((s.elements[0].x_mm - 50.0).abs() < 0.01 && (s.elements[1].x_mm - 10.0).abs() < 0.01);
        let w = |s: &ExcelCanvasSnapshot| s.elements.iter().map(|e| e.w_mm.round() as i32).collect::<Vec<_>>();
        let s = go(vec![0, 2], MultiOp::BringToFront).unwrap();
        assert_eq!((w(&s), s.focus_ids.clone()), (vec![6, 8, 5, 7], vec![2, 3]));
        let s = go(vec![1, 3], MultiOp::SendToBack).unwrap();
        assert_eq!(w(&s), [8, 7, 6, 5]);
        assert!(go(vec![2], MultiOp::Delete).is_err(), "锁定的删不掉");
        assert_eq!(get_excel_canvas(&k.state).unwrap().elements.len(), 4);
    }
}
