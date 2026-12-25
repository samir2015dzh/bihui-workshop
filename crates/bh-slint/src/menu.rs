//! 顶栏菜单、右键菜单，以及画布上方 / 下方那些固定按钮的动作。

use crate::app::{app, base_name, element_cmd, excel, flush_pending, menu_defs, menu_items, ok, page_jump, refresh, word_cmd, App};
use crate::dialogs as dg;
use crate::dlg;
use crate::form::icon;
use crate::js::{from, int_or, num_or, J};
use crate::rt::{call, pick_open, pick_save, spawn};
use crate::side::edit_sheet;
use crate::{MenuItemDef, T};
use bh_desk::commands_ext as ext;
use serde_json::{json, Value};
use slint::{ComponentHandle, Global, SharedString};
use std::cell::RefCell;
use std::rc::Rc;

/// 右键菜单打开时的现场：方格页的行号、表格的行列。
type Context = (Option<usize>, Option<(usize, usize)>);

thread_local! {
    static CTX: RefCell<Context> = const { RefCell::new((None, None)) };
}

fn it(id: &str, text: &str, kbd: &str) -> MenuItemDef {
    MenuItemDef { id: id.into(), text: text.into(), kbd: kbd.into(), ..Default::default() }
}
fn ck(id: &str, text: &str, on: bool) -> MenuItemDef {
    MenuItemDef { check: on, ..it(id, text, "") }
}
/// 一行并排两项。
fn two(a: MenuItemDef, b: MenuItemDef) -> MenuItemDef {
    MenuItemDef { id2: b.id, text2: b.text, icon2: b.icon, off2: b.off, ..a }
}

fn sep() -> MenuItemDef {
    MenuItemDef { sep: true, ..Default::default() }
}

pub fn build(a: &App) {
    let (sleep_on, shut) = {
        let st = a.st.borrow();
        (st.profile.get("controller").is_some_and(|c| c.b("autoSleep")), st.auto_shutdown)
    };
    let t = T::get(&a.ui);
    // 当前用不了的项灰掉，免得点了才弹提示或者什么也不发生
    let (word_page, has_bg, kind, online) = {
        let st = a.st.borrow();
        (st.mode == 1, st.snap.as_ref().is_some_and(|s| s.has_bg), st.kind(), st.tel.as_ref().is_some_and(|t| t.port_open))
    };
    let off = |m: MenuItemDef, on: bool| MenuItemDef { off: !on, ..m };
    a.ui.set_menus(menu_defs(vec![
        (
            "文件",
            vec![
                it("menu-new-tpl", "新建空白画布", "Ctrl+N"),
                it("menu-open-file", "打开（按当前页签）...", "Ctrl+O"),
                off(it("menu-save-word", "保存文字页文档 (.word)", if word_page { "Ctrl+S" } else { "" }), word_page),
                off(it("menu-save-word-as", "文字页文档另存为 (.word)...", if word_page { "Ctrl+Shift+S" } else { "" }), word_page),
                sep(),
                it("menu-open-tpl", "打开排版模板 (.json)", ""),
                it("menu-save-tpl", "保存排版模板", if word_page { "" } else { "Ctrl+S" }),
                it("menu-save-tpl-as", "模板另存为 (.json)...", if word_page { "" } else { "Ctrl+Shift+S" }),
                sep(),
                it("menu-load-bg", "导入页面底图 / PDF", ""),
                off(it("menu-clear-bg", "清除页面底图", ""), has_bg),
                sep(),
                it("menu-export-dialog", "导出（G-code / 图片 / 多份）", "Ctrl+Shift+E"),
                it("menu-export-gcode", "快速导出当前页 G-code", "Ctrl+E"),
                it("menu-export-all-gcode", "快速导出全部页 G-code", ""),
                sep(),
                off(it("menu-sd-files", "SD卡文件（Marlin）", ""), kind == "Marlin"),
            ],
        ),
        (
            "设置",
            vec![
                it("menu-open-axes", "坐标系与原点方向", ""),
                it("menu-open-fontset", "手写间距与随机抖动", ""),
                it("tip", "笔锋（轻重快慢）", ""),
                it("tempo-set", "书写快慢三档", ""),
                it("menu-open-firmware", "机器固件与速度参数", ""),
                it("menu-open-app-prefs", "软件显示与图像识别参数", ""),
                it("ocr-set", "文字识别（云端 / 本地）", ""),
                off(it("menu-fw-params", "读写机器固件参数（连机）", ""), online && ["Grbl", "Marlin"].contains(&kind.as_str())),
                it("menu-open-macros", "起止 G-code 与快捷宏", ""),
                sep(),
                it("menu-font-mgr", "字体管理（导入 / 删除 .gfont）", ""),
                sep(),
                it("menu-export-settings", "导出软件设置 (.zip)", ""),
                it("menu-import-settings", "导入软件设置 (.zip)", ""),
            ],
        ),
        (
            "工具",
            vec![
                it("pick-toggle", "选区书写（只写框住的内容）", ""),
                it("resume", "断点续写（接着没写完的那页）…", ""),
                it("lineart", "图片转写字机线稿…", ""),
                it("ocr", "文字识别…", ""),
                it("rewrite", "识图识文转手写…", ""),
                it("notes", "手写笔记换成自己的字…", ""),
                it("relayout", "一键排版…", ""),
                it("scan-sheet", "扫描建表…", ""),
                it("scan-formula", "公式识图…", ""),
                it("scan-flow", "流程图识图…", ""),
                it("aim", "点哪写哪（摄像头）…", ""),
                sep(),
                it("craft", "造字：手写录字…", ""),
                it("craft-photo", "造字：拍照造字…", ""),
                it("craft-fill", "造字：补全整套字库…", ""),
                sep(),
                it("menu-path-viewer", "实时路径查看器（黑底监控）", ""),
                it("menu-stepper-calc", "步进参数计算工具（皮带 / 丝杆）", ""),
                it("menu-font-convert", "字体格式转换工具 (SHP / 旧版)", ""),
                sep(),
                ck("menu-auto-sleep", "计划任务：完成后释放电机", sleep_on),
                ck("menu-auto-shutdown", "计划任务：完成后关闭电脑", shut),
                sep(),
                it("menu-hide-tray", "隐藏主窗口至系统托盘", ""),
            ],
        ),
        (
            "外观",
            vec![
                ck("menu-theme-light", "浅色宣纸主题", !t.get_dark()),
                ck("menu-theme-dark", "深色玄墨主题", t.get_dark()),
                ck("menu-toggle-white-paper", "深色下保持白纸预览", t.get_white_paper()),
                sep(),
            ],
        ),
        (
            "帮助",
            vec![
                it("menu-shortcuts", "快捷键与画布手势指南", "?"),
                it("menu-about", "关于笔绘工坊 (Rust 原生版)", ""),
            ],
        ),
    ]));
}

// ==================== 右键菜单 ====================

fn ci(id: &str, ico: &'static str, text: &str, kbd: &str, on: bool) -> MenuItemDef {
    MenuItemDef { icon: icon(ico), off: !on, ..it(id, text, kbd) }
}

pub fn open_context(a: &Rc<App>, x: f32, y: f32, grid_row: Option<usize>, cell: Option<(usize, usize)>) {
    CTX.with(|c| *c.borrow_mut() = (grid_row, cell));
    let mode = {
        let st = a.st.borrow();
        if st.ext_name.is_empty() { st.mode } else { return }
    };
    if a.stage.borrow().pick.is_some() {
        let some = !a.st.borrow().picks.is_empty();
        let v = vec![
            ci("pick-write", "pickWrite", "只写选中", "", some),
            ci("pick-clear", "trash", "清除选区", "", some),
            sep(),
            ci("pick-toggle", "close", "退出选区书写", "Esc", true),
        ];
        return show_context(a, v, 232.0, 120.0, x, y);
    }
    let (items, room_w, room_h) = match mode {
        1 => {
            let has = {
                let st = a.st.borrow();
                st.word.start < st.word.end
            };
            let mut del = ci("w.del", "trash", "删除选中文字", "Del", has);
            del.danger = true;
            (
                vec![
                    ci("w.undo", "undo", "撤销", "Ctrl+Z", true),
                    ci("w.redo", "redo", "重做", "Ctrl+Y", true),
                    sep(),
                    ci("w.cut", "cut", "剪切选中文字", "Ctrl+X", has),
                    ci("w.copy", "copy", "复制选中文字", "Ctrl+C", has),
                    ci("w.paste", "paste", "粘贴到光标处", "Ctrl+V", true),
                    ci("w.all", "layers", "全选全文", "Ctrl+A", true),
                    sep(),
                    del,
                ],
                208.0,
                310.0,
            )
        }
        3 => {
            let hit = grid_hit(a, grid_row).is_some();
            let st = a.st.borrow();
            let some = |k: &str| st.gridp.get(k).and_then(Value::as_object).is_some_and(|m| !m.is_empty());
            let custom = some("customLineOffsets") || some("customStartOffsets");
            let t = match grid_row {
                Some(r) if hit => format!("编辑第 {} 行格式…", r + 1),
                _ => "该行暂无正文字符".into(),
            };
            (vec![ci("g.line", "edit", &t, "", hit), ci("g.reset", "refresh", "清除全篇单行格式微调", "", custom)], 220.0, 140.0)
        }
        2 if a.stage.borrow().multi.len() > 1 => {
            let (grouped, locked) = {
                let s = a.stage.borrow();
                let v: Vec<_> = s.multi.iter().map(|&i| &s.elements[i]).collect();
                let g = v[0].group;
                (g.is_some() && v.iter().all(|e| e.group == g), v.iter().all(|e| e.view.locked))
            };
            let any = {
                let s = a.stage.borrow();
                s.multi.iter().any(|&i| s.elements[i].group.is_some())
            };
            let clip = !a.st.borrow().clip.is_empty();
            let mut del = ci("el-del", "trash", "删除选中元素", "Del", !locked);
            del.danger = true;
            (
                vec![
                    ci("el-group", "group", "成组", "Ctrl+G", !grouped),
                    ci("el-ungroup", "ungroup", "取消分组", "Ctrl+Shift+G", any),
                    sep(),
                    ci("el-cut", "cut", "剪切", "Ctrl+X", !locked),
                    ci("el-copy", "copy", "复制", "Ctrl+C", true),
                    ci("el-paste", "paste", "粘贴", "Ctrl+V", clip),
                    ci("el-dup", "duplicate", "克隆副本", "Ctrl+D", true),
                    sep(),
                    ci("el-front", "bringFront", "置于顶层", "", true),
                    ci("el-back", "sendBack", "置于底层", "", true),
                    ci("el-lock", if locked { "unlock" } else { "lock" }, if locked { "解锁位置" } else { "锁定位置" }, "", true),
                    ci("pick-sel", "pickWrite", "只写选中的内容", "", true),
                    sep(),
                    del,
                ],
                232.0,
                380.0,
            )
        }
        2 => {
            let s = a.sel();
            let on = s.is_some();
            let free = s.as_ref().is_some_and(|s| !s.locked);
            let locked = on && !free;
            let mut v = vec![ci("el-edit", "edit", "编辑元素内容", "双击", free)];
            let sheet = s.as_ref().filter(|s| s.kind == "sheet");
            if let Some(s) = sheet {
                let bg = a.st.borrow().snap.as_ref().is_some_and(|x| x.has_bg);
                let border = if s.raw.b("outputBorder") { "取消输出表格边框" } else { "输出表格边框" };
                v = vec![ci("el-edit", "edit", "编辑整张表格…", "", free)];
                if let Some((r, c)) = cell {
                    let n = a.stage.borrow().cells().map_or(1, |s| (s[1] - s[0] + 1) * (s[3] - s[2] + 1));
                    let name = format!("这一格的格式… (R{}C{})", r + 1, c + 1);
                    v = vec![
                        ci("sh.text", "edit", "改这一格的字", "双击", free),
                        ci("sh.cell", "font", &name, "", free),
                        ci("sh.pic", "image", "在这一格放图…", "", free),
                        sep(),
                        two(ci("sh.split-row", "splitRow", "横向分割", "", free), ci("sh.split-col", "splitCol", "纵向分割", "", free)),
                        two(ci("sh.merge", "mergeCells", "合并", "", free && n > 1), ci("sh.unmerge", "unmergeCells", "拆分", "", free && n > 1)),
                        two(ci("sh.even-rows", "evenRows", "行高等距", "", free), ci("sh.even-cols", "evenCols", "列宽等距", "", free)),
                        two(ci("sh.row-up", "arrowUp", "上方加行", "", free), ci("sh.row-down", "arrowDown", "下方加行", "", free)),
                        two(ci("sh.col-left", "arrowLeft", "左边加列", "", free), ci("sh.col-right", "arrowRight", "右边加列", "", free)),
                        two(ci("sh.del-rows", "trash", "删除行", "", free), ci("sh.del-cols", "trash", "删除列", "", free)),
                        sep(),
                        ci("el-edit", "addSheet", "编辑整张表格…", "", free),
                    ];
                }
                v.push(ci("sh.align", "target", "自动对齐到底图表格", "", free && bg));
                v.push(ci("sh.border", "grid", border, "", free));
                v.push(ci("sh.batch", "listQueue", "多表批量导出 G-code…", "", true));
                v.push(ci("sh.xlsx", "download", "导出 Excel (.xlsx)…", "", true));
            }
            let clip = !a.st.borrow().clip.is_empty();
            v.extend([
                ci("el-cut", "cut", "剪切元素", "Ctrl+X", free),
                ci("el-copy", "copy", "复制元素", "Ctrl+C", on),
                ci("el-paste", "paste", "粘贴元素", "Ctrl+V", clip),
                ci("el-dup", "duplicate", "克隆副本", "Ctrl+D", on),
                sep(),
                two(ci("el-front", "bringFront", "置于顶层", "", on), ci("el-back", "sendBack", "置于底层", "", on)),
                two(
                    ci("el-lock", if locked { "unlock" } else { "lock" }, if locked { "解锁位置" } else { "锁定位置" }, "", on),
                    ci("pick-sel", "pickWrite", "只写选中", "", on),
                ),
                sep(),
            ]);
            let mut del = ci("el-del", "trash", "删除元素", "Del", free);
            del.danger = true;
            v.push(del);
            let h = if sheet.is_some() { 665.0 } else { 355.0 };
            (v, 232.0, h)
        }
        _ => return,
    };
    show_context(a, items, room_w, room_h, x, y);
}

fn show_context(a: &App, items: Vec<MenuItemDef>, room_w: f32, room_h: f32, x: f32, y: f32) {
    let ui = &a.ui;
    let k = ui.window().scale_factor();
    let sz = ui.window().size();
    let (w, h) = (sz.width as f32 / k, sz.height as f32 / k);
    let (cx, cy) = (ui.invoke_stage_x() + x, ui.invoke_stage_y() + y);
    ui.set_ctx(menu_items(items));
    ui.set_ctx_x(cx.min(w - room_w).max(8.0));
    ui.set_ctx_y(cy.min(h - room_h).max(8.0));
    ui.set_ctx_open(true);
}

fn grid_hit(a: &App, row: Option<usize>) -> Option<bh_layout::grid::GridLineInfo> {
    let st = a.st.borrow();
    let r = row?;
    st.grid_lines.iter().find(|l| l.page == st.page && l.row_in_page == r).copied()
}

fn grid_line() {
    let a = app();
    let Some(row) = CTX.with(|c| c.borrow().0) else { return };
    let Some(hit) = grid_hit(&a, Some(row)) else { return };
    let by_start = hit.start_offset >= 0;
    let (map, key) = if by_start { ("customStartOffsets", hit.start_offset) } else { ("customLineOffsets", hit.line_index) };
    let key = key.to_string();
    let (cols, cur) = {
        let st = a.st.borrow();
        let c = st.gridp.get(map).map_or(hit.offset as i64, |m| m.i(&key, hit.offset as i64));
        (st.gridp.i("cols", 20), c)
    };
    dg::grid_line(row, hit.char_count as i64, cols, cur, move |n| {
        edit_sheet(false, false, |p| {
            let mut m = p.get(map).cloned().unwrap_or(json!({}));
            m.put(&key, n);
            p.put(map, m);
            if by_start {
                if let Some(Value::Object(l)) = p.get_mut("customLineOffsets") {
                    l.remove(&hit.line_index.to_string());
                }
            }
        });
        spawn(refresh(false));
    });
}

async fn sheet_cmd(cmd: String) {
    let a = app();
    let Some(s) = a.sel().filter(|s| s.kind == "sheet") else { return };
    let id = s.id;
    if crate::sheet_cell::cmd(&a, id, &cmd).await {
        return;
    }
    match cmd.as_str() {
        "text" => {
            if let Some((r, c)) = CTX.with(|c| c.borrow().1) {
                crate::sheet_cell::edit(id, r, c);
            }
        }
        "cell" => {
            if let Some((r, c)) = CTX.with(|c| c.borrow().1) {
                crate::sheet::open_cell(s, r, c);
            }
        }
        "batch" => crate::sheet::batch(id, s.raw.get("redOnly") != Some(&Value::Bool(false))).await,
        "align" => {
            if excel(move |x| ext::excel_auto_align_sheet(x, id)).await {
                a.toast("已按底图表格框线自动对齐位置与行列宽高");
            }
        }
        "border" => {
            let was = s.raw.b("outputBorder");
            if excel(move |x| bh_desk::excel_toggle_sheet_border(x, id)).await {
                a.toast(if was { "已取消输出表格边框" } else { "已开启输出表格边框" });
            }
        }
        "xlsx" => {
            let raw = &s.raw;
            let pick = |x: &str, y: &str| if raw.get(x).is_some_and(Value::is_array) { raw.list(x) } else { raw.list(y) };
            let data = pick("allData", "data");
            let h = raw.list("allRowHeights");
            let heights = if h.len() == data.len() { h } else { raw.list("cellHeight") };
            let (merges, widths) = (pick("allCellRange", "cellRange"), raw.list("cellWidth"));
            let name = if s.name.is_empty() { "表格" } else { &s.name };
            let Some(p) = pick_save("导出 Excel (.xlsx)", &format!("{name}.xlsx"), "xlsx", Some("excel")).await else { return };
            let req = json!({"path":p,"allData":data,"merges":merges,"colWidthsPx":widths,"rowHeightsPx":heights});
            let Some(q) = ok(from(req)) else { return };
            if let Some(p) = ok(call(move |_| bh_desk::excel_export_xlsx(q)).await) {
                a.toast(&format!("导出成功！{p}"));
            }
        }
        _ => {}
    }
}

// ==================== 文件 ====================

async fn new_template() {
    let a = app();
    let work = !a.stage.borrow().elements.is_empty() || a.st.borrow().snap.as_ref().is_some_and(|s| s.has_bg);
    if work && !dlg::confirm_with("新建空白画布", "确定清空当前自由排版画布并新建空白模板吗？", "清空", "取消", true).await {
        return;
    }
    if excel(ext::excel_new_template).await {
        // 成功了才忘掉原来的模板路径：新建失败时画布还是原来那份，Ctrl+S 应该照旧存回原文件
        {
            let mut st = a.st.borrow_mut();
            st.tpl_path.clear();
            st.tpl_lossy = false;
        }
        a.mark_clean();
        a.on_stage(|s| s.fit_to_view(true));
        a.set_title("未命名画布");
        a.toast("已新建空白画布");
    }
}

async fn open_template() {
    if let Some(p) = pick_open("打开排版模板 JSON", &["json"], Some("template")).await {
        open_template_file(p).await;
    }
}

async fn open_template_file(p: String) {
    let a = app();
    let work = !a.stage.borrow().elements.is_empty() || a.st.borrow().snap.as_ref().is_some_and(|s| s.has_bg);
    let msg = "画布上已有内容，是否先清空再打开模板？\n选「合并」会把模板里的内容加到当前画布。";
    let merge = if work {
        match dlg::choose("打开排版模板", msg, "清空后打开", "合并", false).await {
            Some(clear) => !clear,
            None => return,
        }
    } else {
        false
    };
    let path = p.clone();
    let Some(snap) = ok(call(move |s| bh_desk::excel_load_template(s, path, Some(merge))).await) else { return };
    let miss = snap.missing_fonts.clone();
    let skipped = snap.skipped_types.clone();
    if !merge {
        // 合并进来的只是内容：Ctrl+S 还是存回原来那份，不能把被合并的文件盖掉
        let mut st = a.st.borrow_mut();
        st.tpl_path = p.clone();
        st.tpl_lossy = !miss.is_empty() || !skipped.is_empty();
    }
    // 打开模板就是要看画布：明确切过去
    a.apply_snap(snap);
    if !merge {
        a.mark_clean();
    }
    a.on_stage(|s| s.fit_to_view(true));
    if merge {
        a.toast(&format!("已把「{}」的内容加到当前画布", base_name(&p)));
    } else {
        a.set_title(&base_name(&p));
    }
    warn_template(&miss, &skipped).await;
}

/// 载入模板（打开、恢复自动备份）后：缺字体、有跳过的元素都要告诉用户。
pub async fn warn_template(miss: &[String], skipped: &[String]) {
    if !miss.is_empty() {
        dlg::alert(&format!("缺少字体，先用别的字体代替显示。\n{}\n现在保存，记下来的就是代替的字体：想以后装上字体再用，请另存为新文件。", miss.join("\n"))).await;
    }
    if !skipped.is_empty() {
        dlg::alert(&format!("模板里有这个版本不认识的内容（{}），已经跳过，其余照常打开。\n现在保存会丢掉这些内容，建议另存为新文件。", skipped.join("、"))).await;
    }
}

async fn save_template(save_as: bool) {
    let a = app();
    let (cur, lossy) = {
        let st = a.st.borrow();
        (st.tpl_path.clone(), st.tpl_lossy)
    };
    let mut save_as = save_as;
    if !save_as && !cur.is_empty() && lossy {
        // 打开时缺字体、跳过了内容：直接存回去，原文件里的那些就没了
        let msg = format!("「{}」打开时缺字体或跳过了一些内容，直接覆盖会丢掉原文件里的这些信息。", base_name(&cur));
        match dlg::choose("保存模板", &msg, "另存为新文件", "仍然覆盖", false).await {
            Some(other) => save_as = other,
            None => return,
        }
    }
    let path = if save_as || cur.is_empty() {
        let name = if cur.is_empty() { "template.json".into() } else { base_name(&cur) };
        match pick_save("模板另存为 JSON", &name, "json", Some("template")).await {
            Some(p) => p,
            None => return,
        }
    } else {
        cur.clone()
    };
    let p = path.clone();
    if ok(call(move |s| bh_desk::excel_save_template(s, p)).await).is_none() {
        return;
    }
    let n = base_name(&path);
    let same = path == cur;
    {
        let mut st = a.st.borrow_mut();
        st.tpl_path = path;
        st.tpl_lossy = false;
    }
    a.mark_saved();
    a.set_title(&n);
    a.ui.set_doc_sub("已保存模板".into());
    a.toast(&if same { format!("已覆盖保存至 {n}") } else { format!("排版模板已另存为：{n}") });
}

/// 画布页的 Ctrl+O：模板和图片一个框里选，按扩展名分别处理。
async fn open_canvas() {
    let t = "打开排版模板，或导入图片 / PDF 作底图";
    let Some(p) = pick_open(t, &["json", "png", "jpg", "jpeg", "bmp", "gif", "pdf"], Some("template")).await else { return };
    if p.to_lowercase().ends_with(".json") {
        open_template_file(p).await;
    } else {
        load_bg_file(p).await;
    }
}

async fn load_bg() {
    let t = "导入背景图或 PDF 底图";
    if let Some(p) = pick_open(t, &["png", "jpg", "jpeg", "bmp", "gif", "pdf"], None).await {
        load_bg_file(p).await;
    }
}

async fn load_bg_file(p: String) {
    if p.to_lowercase().ends_with(".pdf") {
        dg::pdf(p, 0, 200.0, false).await;
    } else {
        excel(move |s| bh_desk::excel_load_bg_image(s, p, Some(0), Some(200.0))).await;
    }
}

async fn export_gcode(all: bool) {
    flush_pending().await;
    let a = app();
    let title = if all { "选择多页 G-code 文件名前缀" } else { "导出 G-code 文件" };
    let (page, pages) = (a.st.borrow().page, a.st.borrow().pages);
    let mut name = dg::doc_name();
    if !all && pages > 1 {
        name += &format!("-第{}页", page + 1);
    }
    let Some(p) = pick_save(title, &format!("{name}.gcode"), "gcode", None).await else { return };
    if all {
        // 保存框只问过选的那个名字；真正写的是 名字_1、名字_2……
        let p2 = p.clone();
        let old = call(move |s| Ok(bh_desk::export_would_replace(s, &p2))).await.unwrap_or_default();
        if !old.is_empty() {
            let more = if old.len() > 3 { format!("等 {} 个文件", old.len()) } else { String::new() };
            let msg = format!("文件夹里已经有 {}{more}，会被新导出的换掉。要继续吗？", old[..old.len().min(3)].join("、"));
            if !dlg::confirm_with("导出全部页", &msg, "换掉", "取消", true).await {
                return;
            }
        }
    }
    if let Some(w) = ok(call(move |s| bh_desk::export_gcode(s, p, all, page)).await) {
        let dir = w.first().and_then(|f| std::path::Path::new(f).parent()).map(|d| d.display().to_string()).unwrap_or_default();
        let lost = if all && w.len() > 1 && w.len() < pages { format!("（{} 页没有可写的内容或生成失败，跳过了）", pages - w.len()) } else { String::new() };
        a.toast(&format!("已导出 {} 份 G-code{lost}，存在 {dir}", w.len()));
    }
}

/// 「文件 → 打开」按当前页签选文件。
fn open_for_tab() {
    let m = app().st.borrow().mode;
    match m {
        0 | 3 => crate::side::import_text(m == 0),
        1 => spawn(crate::side::open_word()),
        2 => spawn(open_canvas()),
        4..=9 => spawn(crate::side::open_image()),
        _ => spawn(crate::side::open_vector()),
    }
}

async fn import_settings() {
    let a = app();
    // 导入会换掉机器配置、重连串口：书写中先拦下（后端也会拦，这里免得白挑一次文件）
    if a.writing_busy() {
        return a.toast("正在书写，不能导入软件设置，请先停止或等待完成");
    }
    let Some(p) = pick_open("选择要导入的软件设置 (.zip)", &["zip"], Some("settings_zip")).await else { return };
    let msg = "包里的软件设置、机器和纸张会换掉现在的。\n现在的设置会先存一份备份，导错了可以再把备份导回来。";
    if !dlg::confirm_with("导入软件设置", msg, "导入", "取消", false).await {
        return;
    }
    let Some(mut b) = ok(call(move |s| ext::import_settings_zip(s, p)).await) else { return };
    let kept = b.settings_backup.take().map_or(String::new(), |p| format!("\n原来的设置备份在：{p}"));
    let notices = std::mem::take(&mut b.notices);
    a.apply_init(b);
    a.clone().load_catalog().await;
    refresh(false).await;
    if notices.is_empty() {
        dlg::alert(&format!("软件设置已导入并立即生效。{kept}")).await;
    } else {
        dlg::alert(&format!("软件设置已导入并立即生效，但有几项没导进来：\n{}{kept}", notices.join("\n"))).await;
    }
}

pub fn font_convert(tool: &str) {
    dg::font_convert(tool);
}

// ==================== 分发 ====================

pub fn act(id: &str, v: &str) {
    if crate::device::act(id, v) {
        return;
    }
    if let Some(c) = id.strip_prefix("w.") {
        return word_cmd(c);
    }
    if let Some(c) = id.strip_prefix("sh.") {
        return spawn(sheet_cmd(c.into()));
    }
    if crate::sheet_cell::act(id, v) {
        return;
    }
    if id.starts_with("el-") {
        return element_cmd(id);
    }
    let a = app();
    let dark = a.ui.global::<T>().get_dark();
    match id {
        "undo" | "redo" => element_cmd(id),
        // 选区书写
        "pick-toggle" => {
            let on = a.stage.borrow().pick.is_none();
            if on && !a.st.borrow().ext_name.is_empty() {
                return a.toast("外部 G-code 不能选区书写，请先返回画布排版");
            }
            a.pick_mode(on, false);
        }
        "pick-sel" => a.pick_mode(true, true),
        "pick-clear" => a.pick_clear(),
        "pick-write" => {
            if a.st.borrow().picks.is_empty() {
                return a.toast("先在页面上拖框，选出要写的内容");
            }
            crate::device::act("write-start", "");
        }
        "g.line" => grid_line(),
        "g.reset" => {
            edit_sheet(false, true, |_| {});
            spawn(refresh(false));
            a.toast("已恢复全部行的默认段落对齐");
        }
        // 外观
        "accent" => a.set_accent(v),
        "theme" => {
            let (x, y) = v.split_once(',').unwrap_or(("0", "0"));
            a.set_theme(!dark, Some((num_or(x, 0.0) as f32, num_or(y, 0.0) as f32)));
        }
        "menu-theme-light" => a.set_theme(false, Some((200.0, 60.0))),
        "menu-theme-dark" => a.set_theme(true, Some((200.0, 90.0))),
        "menu-toggle-white-paper" => a.toggle_white_paper(),
        "panel" => a.toggle_panel(v == "left", None),
        "panel-left" => a.toggle_panel(true, None),
        "panel-right" => a.toggle_panel(false, None),
        // 页签与视图
        "mode" => spawn(a.goto_mode(int_or(v, 2) as i32)),
        "refresh" => spawn(refresh(true)),
        "pdf-page" => {
            let m = a.st.borrow().media.as_ref().filter(|m| m.is_pdf).map(|m| (m.path.clone(), m.pdf_page_index, m.pdf_dpi));
            if let Some((p, i, dpi)) = m {
                spawn(dg::pdf(p, i, dpi, true));
            }
        }
        "zoom" => a.on_stage(|s| match v {
            "1" => s.step_zoom(true),
            "-1" => s.step_zoom(false),
            _ => s.reset_zoom(),
        }),
        "fit" => a.on_stage(|s| s.fit_to_view(true)),
        "rotate" => spawn(a.rotate(num_or(v, 90.0) as f32)),
        "rulers" => {
            let on = a.on_stage(|s| {
                s.show_rulers = !s.show_rulers;
                s.dirty = true;
                if s.auto_fit {
                    s.fit_to_view(true);
                }
                s.show_rulers
            });
            a.ui.set_vb_rulers(on);
        }
        "grid" => {
            let on = a.on_stage(|s| {
                s.show_grid = !s.show_grid;
                s.dirty = true;
                s.show_grid
            });
            a.ui.set_vb_grid(on);
        }
        "page" => {
            let d = int_or(v, 1);
            let go = {
                let mut st = a.st.borrow_mut();
                let n = st.page as i64 + d;
                let ok = n >= 0 && n < st.pages as i64;
                if ok {
                    st.page = n as usize;
                }
                ok
            };
            if go {
                spawn(crate::app::flip());
            }
        }
        "page-jump" => page_jump(v),
        // 走刀模拟
        "sim-toggle" => a.on_stage(|s| if s.sim_active { s.sim_stop() } else { s.sim_start() }),
        "sim-play" => a.on_stage(|s| s.sim_toggle_play()),
        "sim-close" => a.on_stage(|s| s.sim_stop()),
        "sim-seek" => a.on_stage(|s| s.sim_seek(num_or(v, 0.0) / 1000.0)),
        "sim-speed" => {
            let i = int_or(v, 1).clamp(0, 3);
            a.ui.set_sim_speed(i as i32);
            a.on_stage(|s| s.sim_speed = [1.0, 4.0, 16.0, 48.0][i as usize]);
        }
        "sim-travel" => {
            a.ui.set_sim_travel(v == "1");
            a.on_stage(|s| {
                s.sim_travel = v == "1";
                s.dirty = true;
            });
        }
        "win" => crate::app::window_act(v),
        // 文件
        "menu-new-tpl" => spawn(new_template()),
        "menu-open-file" => open_for_tab(),
        "menu-open-tpl" => spawn(open_template()),
        "menu-save-tpl" => spawn(save_template(false)),
        "menu-save-tpl-as" => spawn(save_template(true)),
        "menu-save-word" | "menu-save-word-as" => {
            if a.st.borrow().mode == 1 {
                spawn(crate::side::save_word(id == "menu-save-word-as"));
            } else {
                a.toast("请先切换到文字页再保存 .word 文档");
            }
        }
        "menu-load-bg" => spawn(load_bg()),
        "menu-clear-bg" => spawn(async {
            excel(bh_desk::excel_clear_bg_image).await;
        }),
        "menu-export-dialog" => spawn(async {
            flush_pending().await;
            dg::export();
        }),
        "menu-export-gcode" => spawn(export_gcode(false)),
        "menu-export-all-gcode" => spawn(export_gcode(true)),
        "menu-sd-files" => {
            if a.st.borrow().kind() == "Marlin" {
                crate::sdfw::open_sd();
            } else {
                a.toast("SD卡文件只支持 Marlin 固件的写字机（当前机型不是 Marlin）");
            }
        }
        // 设置
        "menu-open-axes" => crate::settings::open("axes"),
        "menu-open-fontset" => crate::settings::open("fontset"),
        "menu-open-firmware" => crate::settings::open("firmware"),
        "menu-open-app-prefs" => crate::settings::open("appprefs"),
        "menu-open-macros" => crate::settings::open("macros"),
        "menu-fw-params" => {
            let kind = a.st.borrow().kind();
            if ["Grbl", "Marlin"].contains(&kind.as_str()) {
                crate::sdfw::open_fw(kind == "Grbl");
            } else {
                a.toast("读写机器固件参数只支持 Grbl 和 Marlin 固件（K_AT / EBB 没有这项）");
            }
        }
        "menu-font-mgr" => crate::fontcat::manage(),
        "menu-export-settings" => spawn(async {
            let t = "导出软件设置 (.zip)";
            let Some(p) = pick_save(t, "笔绘工坊设置.zip", "zip", Some("settings_zip")).await else { return };
            let n = base_name(&p);
            if let Some(c) = ok(call(move |s| ext::export_settings_zip(s, p)).await) {
                app().toast(&format!("已导出 {c} 项配置文件到 {n}"));
            }
        }),
        "menu-import-settings" => spawn(import_settings()),
        // 工具
        "menu-path-viewer" => crate::pathview::open(),
        "menu-stepper-calc" => dg::stepper(),
        "menu-font-convert" => dg::font_convert("shptool"),
        "menu-auto-sleep" => {
            let on = {
                let mut st = a.st.borrow_mut();
                let Some(c) = st.profile.get_mut("controller").filter(|c| c.is_object()) else { return };
                let on = !c.b("autoSleep");
                c.put("autoSleep", on);
                on
            };
            a.save_keys("controller", &["autoSleep"]);
            build(&a);
            a.toast(if on { "已开启：书写完成后自动释放电机" } else { "已关闭：书写完成后释放电机" });
        }
        "menu-auto-shutdown" => {
            let on = {
                let mut st = a.st.borrow_mut();
                st.auto_shutdown = !st.auto_shutdown;
                st.auto_shutdown
            };
            build(&a);
            a.toast(if on { "已开启计划任务：本次书写完成后将倒计时关闭电脑" } else { "已取消完成后自动关机计划" });
        }
        "menu-hide-tray" => {
            if a.tray.is_some() {
                let _ = a.ui.hide();
            } else {
                a.toast("系统托盘不可用，不能隐藏窗口");
            }
        }
        "menu-shortcuts" => dg::shortcuts(),
        "menu-about" => dg::about(),
        _ => debug_assert!(id.is_empty(), "没接上的动作：{id} {}", SharedString::from(v)),
    }
}
