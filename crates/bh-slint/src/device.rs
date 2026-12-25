//! 设备栏动作、书写队列和书写相关的提示窗口。

use crate::app::{app, flush_pending, ok, refresh};
use crate::dlg::{self, Dialog, View};
use crate::form::{btn, chk, gap, para, plain, row};
use crate::js::{from, int_or, num_or, show, J};
use crate::rt::{call, free, oneshot, pick_dir, pick_open, sleep, spawn, Fut, Tx};
use crate::D;
use bh_desk::commands_ext as ext;
use bh_desk::serial_mgr::TelemetrySnapshot;
use bh_desk::SharedState;
use serde_json::{json, Value};
use slint::ComponentHandle;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// 跑一个会返回遥测的设备调用，把结果套到界面上。
async fn tel<F>(f: F)
where
    F: FnOnce(&SharedState) -> Result<TelemetrySnapshot, String> + Send + 'static,
{
    if let Some(t) = ok(free(f).await) {
        app().apply_tel(t);
    }
}

fn serial(action: Value) {
    spawn(async move {
        if let Some(a) = ok(from(action)) {
            tel(move |s| bh_desk::serial_action(s, a)).await;
        }
    });
}

/// 按「手动控制」的步距点动 X / Y。
pub fn jog(ux: f64, uy: f64) {
    let k = app().st.borrow().jog;
    serial(json!({"cmd":"jog","dx":ux * k,"dy":uy * k,"dz":0}));
}

fn queue(action: Value) {
    spawn(async move {
        flush_pending().await;
        if let Some(a) = ok(from(action)) {
            // 生成刀路要读画布，和画布类调用排在同一条线上
            match call(move |s| ext::queue_action(s, a)).await {
                Ok(t) => app().apply_tel(t),
                Err(e) => app().toast(&e),
            }
        }
    });
}

fn set_ctrl(k: &str, v: Value) {
    let a = app();
    {
        let mut st = a.st.borrow_mut();
        match st.profile.get_mut("controller") {
            Some(c) if c.is_object() => c.put(k, v),
            _ => return,
        }
    }
    a.save_keys("controller", &[k]);
}

/// 停下书写并抬笔（和设备栏「停止」一样），等机器把抬笔收下、「狂速」调过的加速度改回来。退出、断开前用；没在写时马上返回。
///
/// 抬笔排在已经发出去的几行后面，那几行可能是长笔画，要走几秒；最多等 10 秒，还不应答就直接发抬笔。
pub async fn stop_writing() {
    if let Ok(t) = free(bh_desk::stream_stop).await {
        app().apply_tel(t);
    }
    let mut said = "";
    for i in 0..100 {
        let Some(what) = crate::rt::beat_call(|s| Ok(bh_desk::is_winding(s))).await.ok().flatten() else { return };
        if i >= 5 && said != what {
            said = what;
            app().toast(what);
        }
        sleep(100).await;
    }
    if let Ok(t) = free(bh_desk::force_pen_up).await {
        app().apply_tel(t);
    }
    sleep(300).await;
}

async fn pick_baud(i: i64) {
    let a = app();
    let picked = a.st.borrow().bauds.get(i as usize).cloned();
    let v = match picked {
        Some(v) => v,
        None => {
            // 「自定义…」：手填波特率
            let prev = a.st.borrow().profile.get("controller").map(|c| c.s("baud")).filter(|s| !s.is_empty()).unwrap_or("115200".into());
            let got = dlg::prompt("输入波特率（bps）：", &prev).await.unwrap_or_default();
            let n = got.trim().parse::<f64>().map(|x| x.round()).ok().filter(|x| (300.0..=4e6).contains(x));
            match n {
                Some(n) => show(n),
                None => {
                    if !got.is_empty() {
                        a.toast("波特率要填 300 到 4000000 之间的整数");
                    }
                    // 先拨到别处再同步，下拉框才会退回原值
                    a.ui.global::<D>().set_baud_index(-1);
                    return a.sync_bauds();
                }
            }
        }
    };
    set_ctrl("baud", json!(v));
    a.sync_bauds();
}

async fn connect() {
    let a = app();
    if a.st.borrow().tel.as_ref().is_some_and(|t| t.port_open) {
        let sd = a.sd_printing();
        if sd || a.writing_busy() {
            // 书写中直接断开，笔就停在纸上、这页也写不完了：问一声，确定了先停笔再断
            let msg = if sd { "写字机正在从 SD 卡打印，断开连接会终止打印。\n确定断开吗？" } else { "正在书写，断开连接会终止这次书写。\n确定断开吗？" };
            if !dlg::confirm_with("断开写字机", msg, "停止并断开", "取消", true).await {
                return;
            }
        }
        // 刚点过「停止」、抬笔还没发出去的也要等
        stop_writing().await;
        return tel(bh_desk::serial_disconnect).await;
    }
    let d = a.ui.global::<D>();
    let (port, baud) = {
        let st = a.st.borrow();
        let port = st.ports.get(d.get_port_index().max(0) as usize).cloned().unwrap_or_default();
        let baud = st.bauds.get(d.get_baud_index().max(0) as usize).map_or(115200, |b| int_or(b, 115200));
        (port, baud as u32)
    };
    let mock = port.starts_with("MOCK");
    let last = a.st.borrow().profile.get("controller").map(|c| c.s("port")).unwrap_or_default().trim().to_string();
    if mock && !last.is_empty() && !last.starts_with("MOCK") {
        // 上次用的端口不见了，下拉框自己落在模拟端口上：不说一声，进度条照走，机器一动不动
        let msg = format!("没找到写字机（上次用的是 {last}）。\n检查 USB 线和电源，再点端口旁边的刷新。\n只想练习的话，可以用模拟端口：界面照走，机器不会动。");
        if !dlg::confirm_with("没找到写字机", &msg, "用模拟端口练习", "取消", false).await {
            return;
        }
    } else if !port.is_empty() {
        set_ctrl("port", json!(port));
    }
    set_ctrl("baud", json!(baud.to_string()));
    tel(move |s| bh_desk::serial_connect(s, port, baud)).await;
}

/// 上次还有一页没写完：开始写新的就把它换掉了，先问一声。可以写了返回真。
async fn resume_gone_ok() -> bool {
    let a = app();
    // 没连上写不了，后面会说原因，不用先问
    if !a.st.borrow().tel.as_ref().is_some_and(|t| t.port_open) {
        return true;
    }
    // 双击「开始书写」：第二下不再叠一个框
    thread_local!(static ASKING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if ASKING.get() {
        return false;
    }
    let Some(r) = ok(crate::rt::beat_call(bh_desk::resume::resume_left).await).flatten() else { return true };
    if ASKING.replace(true) {
        return false;
    }
    let msg = format!("「{}」上次写到 {}% 停下了，还可以接着写。\n现在开始写，就不能再从断点接着写那一页了。", r.label, r.pct);
    let pick = dlg::choose("还有一页没写完", &msg, "不要断点，开始写", "接着上次写", true).await;
    ASKING.set(false);
    match pick {
        Some(true) => true,
        Some(false) => {
            crate::resume::open();
            false
        }
        None => false,
    }
}

async fn start_write() {
    if !resume_gone_ok().await {
        return;
    }
    flush_pending().await;
    let a = app();
    let (kat, empty, page) = {
        let st = a.st.borrow();
        (st.kind() == "K_AT", st.tel.as_ref().is_none_or(|t| t.queue.is_empty()), st.page)
    };
    let r = if kat {
        if empty {
            return a.toast("K_AT 自动换纸机请先添加要写的文件或页面到书写队列！");
        }
        call(move |s| ext::queue_action(s, ext::QueueActionCmd::Start)).await
    } else {
        call(move |s| bh_desk::stream_start(s, page)).await
    };
    if let Some(t) = ok(r) {
        a.apply_tel(t);
    }
}

/// 设备栏的动作；不归这里管的返回 `false`。
pub fn act(id: &str, v: &str) -> bool {
    let a = app();
    let d = a.ui.global::<D>();
    let copies = a.st.borrow().copies.max(1);
    let checked: Vec<u64> = a.st.borrow().q_checked.iter().copied().collect();
    match id {
        "machine" => crate::machine::manage(),
        "port" => {
            let i = int_or(v, 0);
            d.set_port_index(i as i32);
            let p = a.st.borrow().ports.get(i as usize).cloned();
            if let Some(p) = p {
                set_ctrl("port", json!(p));
            }
        }
        "ports-refresh" => spawn(async {
            if let Some(p) = ok(free(|_| Ok(bh_desk::list_serial_ports())).await) {
                let a = app();
                a.st.borrow_mut().ports = p;
                a.sync_ports();
                a.toast("串口列表已更新");
            }
        }),
        "baud" => {
            d.set_baud_index(int_or(v, 0) as i32);
            spawn(pick_baud(int_or(v, 0)));
        }
        "connect" => spawn(connect()),
        // 手打的步距也限个上限：填成 1000 按一下方向键就是一米，没开软限位的机器会撞机架
        "jog-step" => {
            let x = num_or(v, 1.0).clamp(0.01, 200.0);
            if num_or(v, 1.0) > 200.0 {
                a.toast("点动步距最多 200 毫米");
            }
            a.st.borrow_mut().jog = x;
            d.set_jog_step(show(x).into());
            set_ctrl("jogDist", json!(x));
        }
        "z-step" => {
            let x = num_or(v, 1.0).clamp(0.01, 50.0);
            if num_or(v, 1.0) > 50.0 {
                a.toast("Z 步距最多 50 毫米");
            }
            d.set_z_step(show(x).into());
            {
                let mut st = a.st.borrow_mut();
                st.zjog = x;
                match st.profile.get_mut("advanced") {
                    Some(c) if c.is_object() => c.put("zJogStepp", x),
                    _ => return true,
                }
            }
            a.save_keys("advanced", &["zJogStepp"]);
        }
        "sact" => serial(json!({"cmd":v})),
        "macro" => serial(json!({"cmd":"macro","index":int_or(v, 1)})),
        "jog" => {
            let (x, y) = v.split_once(',').unwrap_or(("0", "0"));
            jog(num_or(x, 0.0), num_or(y, 0.0));
        }
        "zjog" => {
            let z = a.st.borrow().zjog.max(0.01);
            serial(json!({"cmd":"jog","dx":0,"dy":0,"dz":num_or(v, 1.0) * z}));
        }
        "raw-text" => a.st.borrow_mut().raw = v.into(),
        "raw-send" => {
            let line = a.st.borrow().raw.trim().to_string();
            if !line.is_empty() {
                spawn(async move {
                    let r = free(move |s| bh_desk::serial_action(s, bh_desk::SerialActionCmd::Raw { line })).await;
                    if let Some(t) = ok(r) {
                        let a = app();
                        a.st.borrow_mut().raw.clear();
                        let d = a.ui.global::<D>();
                        d.set_raw_seq(d.get_raw_seq() + 1);
                        a.apply_tel(t);
                    }
                });
            }
        }
        "log-clear" => spawn(async {
            tel(ext::serial_clear_console).await;
        }),
        "ext-open" => spawn(async {
            let t = "打开外部 G-code 预览与书写";
            if let Some(p) = pick_open(t, &["gcode", "nc", "tap", "txt"], None).await {
                app().load_external(p).await;
            }
        }),
        "ext-clear" => spawn(async {
            ok(call(bh_desk::clear_external_gcode).await);
            refresh(false).await;
        }),
        "q-check" => {
            let n = v.parse::<u64>().unwrap_or(0);
            {
                let mut st = a.st.borrow_mut();
                if !st.q_checked.remove(&n) {
                    st.q_checked.insert(n);
                    // 选中某项时份数框显示它的份数
                    let c = st.tel.as_ref().and_then(|t| t.queue.iter().find(|q| q.id == n)).map_or(1, |q| q.total_num.max(1));
                    st.copies = c as i64;
                    d.set_copies(c.to_string().into());
                }
            }
            a.render_queue();
        }
        "q-copies" => {
            let c = int_or(v, 1).max(1);
            a.st.borrow_mut().copies = c;
            d.set_copies(c.to_string().into());
        }
        "q-start" => spawn(async {
            if resume_gone_ok().await {
                queue(json!({"cmd":"start"}));
            }
        }),
        "q-cur" => {
            let page = a.st.borrow().page;
            queue(json!({"cmd":"addCurrent","activePage":page,"copies":copies}));
        }
        "q-all" => queue(json!({"cmd":"addAll","copies":copies})),
        "q-range" => {
            let n = a.st.borrow().pages;
            spawn(async move {
                let msg = format!("请输入要加入队列的页码范围（当前共 {n} 页，如 1~5、8）：");
                if let Some(s) = dlg::prompt(&msg, &format!("1~{n}")).await.filter(|s| !s.trim().is_empty()) {
                    queue(json!({"cmd":"addRange","rangeSpec":s.trim(),"copies":copies}));
                }
            });
        }
        "q-dir" => spawn(async move {
            if let Some(p) = pick_dir("选择包含 .gcode 的文件夹（自动递归扫描子目录）", None).await {
                queue(json!({"cmd":"importFolder","dirPath":p,"copies":copies}));
            }
        }),
        "q-setcopies" => queue(json!({"cmd":"setCopies","ids":checked,"copies":copies})),
        "q-del" => {
            if checked.is_empty() {
                a.toast("请先勾选要移除的队列项");
            } else {
                a.st.borrow_mut().q_checked.clear();
                queue(json!({"cmd":"remove","ids":checked}));
            }
        }
        "q-clear" => {
            let left = a.st.borrow().tel.as_ref().map_or(0, |t| t.queue.iter().filter(|q| q.num > 0).count());
            spawn(async move {
                if left > 0 && !dlg::confirm_with("清空书写队列", &format!("队列里还有 {left} 项没写完，确定清空吗？"), "清空", "取消", true).await {
                    return;
                }
                app().st.borrow_mut().q_checked.clear();
                queue(json!({"cmd":"clear"}));
            });
        }
        "tempo" => crate::tempo::pick(int_or(v, 1)),
        "resume" => crate::resume::open(),
        "rw-next" => crate::rewrite::next_page(),
        "rw-drop" => crate::rewrite::drop_more(),
        "lineart" => crate::grab::open_for_lineart(),
        "ocr" => crate::ocr::open_new(),
        "ocr-set" => crate::ocr::open_settings(),
        "rewrite" => crate::rewrite::open_new(crate::rewrite::Kind::Print),
        "notes" => crate::rewrite::open_new(crate::rewrite::Kind::Notes),
        "relayout" => crate::rewrite::open_new(crate::rewrite::Kind::Layout),
        "scan-sheet" => crate::sheet::open_scan(),
        "scan-formula" => {
            crate::formula::open(None);
            crate::dlg::act("scan", "");
        }
        "aim" => crate::aim::open(),
        "craft" => crate::craft::open(),
        "craft-photo" => {
            crate::craft::open();
            crate::app::app().toast("点下面的「拍照造字」，选模板纸、手稿或白纸");
        }
        "craft-fill" => crate::craft::open_fill_current(),
        "scan-flow" => {
            crate::flow::open(None);
            crate::dlg::act("scan", "");
        }
        "tip" => crate::tip::open(),
        "tempo-set" => crate::tempo::open(),
        "write-start" => spawn(start_write()),
        "write-pause" => spawn(async {
            tel(bh_desk::stream_pause_resume).await;
        }),
        "write-stop" => spawn(async {
            tel(bh_desk::stream_stop).await;
        }),
        _ => return false,
    }
    true
}

// ==================== 换纸 ====================

struct Paper;

impl Dialog for Paper {
    fn view(&self) -> View {
        let t = "当前页面已书写完成！请将写字机上的纸张更换为新纸并确认笔尖回零正常，然后点击下方「继续书写下一页」。";
        View {
            title: "请更换下一张纸".into(),
            cards: vec![plain(vec![row(vec![para(t, 6)])])],
            foot: vec![btn("stop", "终止队列").st(3), btn("next", "已换好纸，继续书写下一页").st(1)],
            ..Default::default()
        }
    }
    fn act(self: Rc<Self>, id: &str, _v: &str) {
        match id {
            "stop" => spawn(async move {
                if let Ok(t) = free(bh_desk::stream_stop).await {
                    app().apply_tel(t);
                }
                dlg::close(&self);
            }),
            "next" => spawn(async move {
                tel(|s| ext::queue_action(s, ext::QueueActionCmd::ContinueAfterPaperChange)).await;
                dlg::close(&self);
            }),
            _ => {}
        }
    }
    fn closed(self: Rc<Self>) {
        PAPER.with(|p| {
            if p.borrow().as_ref().is_some_and(|d| Rc::ptr_eq(d, &self)) {
                *p.borrow_mut() = None;
            }
        });
        app().paper_prompt_closed();
    }
}

thread_local! {
    /// 开着的换纸窗口。
    static PAPER: RefCell<Option<Rc<Paper>>> = const { RefCell::new(None) };
}

pub fn paper_prompt() {
    // 隐藏到托盘时也要看得见：不换纸就一直停在这里
    crate::bring_back();
    let d = Rc::new(Paper);
    PAPER.with(|p| *p.borrow_mut() = Some(d.clone()));
    dlg::open(d);
}

/// 已经不等换纸了（设备栏点了终止、断开了、本地接口让它继续了）：换纸窗口自己关掉。
pub fn paper_gone() {
    match PAPER.with(|p| p.borrow_mut().take()) {
        Some(d) => dlg::close(&d),
        // 窗口已经没了，只剩标记
        None => app().paper_prompt_closed(),
    }
}

// ==================== 写完关机 ====================

struct Shutdown {
    left: Cell<i32>,
    done: Cell<bool>,
}

impl Dialog for Shutdown {
    fn view(&self) -> View {
        View {
            title: "计划任务：即将自动关闭电脑".into(),
            cards: vec![plain(vec![row(vec![para(
                format!("书写任务已全部完成！系统将在 {} 秒后执行关机命令。", self.left.get().max(0)),
                6,
            )])])],
            foot: vec![btn("cancel", "取消本次自动关机").st(1)],
            ..Default::default()
        }
    }
    fn act(self: Rc<Self>, id: &str, _v: &str) {
        if id == "cancel" {
            self.done.set(true);
            stop_plan();
            spawn(async move {
                let _ = free(|_| ext::cancel_system_shutdown()).await;
                app().toast("已取消自动关机计划");
                dlg::close(&self);
            });
        }
    }
    fn closed(self: Rc<Self>) {
        self.done.set(true);
        // 点 × 也算取消：不关掉计划的话，下次写完又会倒计时关机
        stop_plan();
    }
}

fn stop_plan() {
    let a = app();
    a.st.borrow_mut().auto_shutdown = false;
    crate::menu::build(&a);
}

pub fn shutdown_countdown() {
    // 隐藏到托盘时也得让人看见倒计时，好来得及取消
    crate::bring_back();
    let d = Rc::new(Shutdown { left: Cell::new(10), done: Cell::new(false) });
    dlg::open(d.clone());
    spawn(async move {
        while d.left.get() > 0 {
            sleep(1000).await;
            if d.done.get() {
                return;
            }
            d.left.set(d.left.get() - 1);
            app().touch();
        }
        stop_plan();
        app().save_before_exit().await;
        // 存备份最长要等好几秒，这时点了取消也算数
        if d.done.get() {
            return;
        }
        ok(free(|_| ext::execute_system_shutdown()).await);
        dlg::close(&d);
    });
}

// ==================== 写完提示 ====================

struct Complete {
    mute: Cell<bool>,
}

impl Dialog for Complete {
    fn view(&self) -> View {
        View {
            title: "书写完成".into(),
            cards: vec![plain(vec![
                row(vec![para("当前书写任务已顺利完成！", 6)]),
                row(vec![chk("mute", "以后不用弹出此提示（可在「设置 → 软件显示」重新开启）", self.mute.get()).st(5), gap()]),
            ])],
            foot: vec![btn("ok", "确定").st(1)],
            ..Default::default()
        }
    }
    fn act(self: Rc<Self>, id: &str, v: &str) {
        match id {
            "mute" => self.mute.set(v == "1"),
            "ok" => {
                if self.mute.get() {
                    let a = app();
                    if let Some(s) = a.st.borrow_mut().profile.get_mut("settings") {
                        s.put("alertFileComplete", false);
                    }
                    a.save_keys("settings", &["alertFileComplete"]);
                }
                dlg::close(&self);
            }
            _ => {}
        }
    }
}

pub fn write_complete() {
    // 隐藏到托盘时提示框也看不见：拿出来
    crate::bring_back();
    dlg::open(Rc::new(Complete { mute: Cell::new(false) }));
}

// ==================== 恢复自动备份 ====================

struct Restore {
    canvas: Option<bh_desk::AutosavePending>,
    text: Option<bh_desk::textsave::TextPending>,
    decided: Cell<bool>,
    /// 恢复好了（或另存好了）送一下。
    tx: Tx<()>,
}

impl Restore {
    async fn backup(self: Rc<Self>) {
        if self.decided.replace(true) {
            return;
        }
        let mut kept = Vec::new();
        if self.canvas.is_some() {
            kept.extend(ok(call(bh_desk::excel_backup_autosave).await).flatten());
        }
        if self.text.is_some() {
            kept.extend(ok(call(bh_desk::textsave::text_backup_autosave).await).flatten());
        }
        if !kept.is_empty() {
            app().toast(&format!("已另存为备份：{}", kept.join("；")));
        }
        self.tx.send(());
    }

    async fn restore(self: Rc<Self>) {
        let a = app();
        let mut warn = None;
        let mut done = false;
        if self.canvas.is_some() {
            if let Some(snap) = ok(call(bh_desk::excel_restore_autosave).await) {
                warn = Some((snap.missing_fonts.clone(), snap.skipped_types.clone()));
                // 恢复的就是画布内容：明确切到画布页
                a.apply_snap(snap);
                a.on_stage(|s| s.fit_to_view(true));
                // 恢复的内容不属于哪个文件：Ctrl+S 要问存到哪，不能写回刚才打开的那份模板
                {
                    let mut st = a.st.borrow_mut();
                    st.tpl_path.clear();
                    st.tpl_lossy = false;
                }
                a.set_title("");
                done = true;
            }
        }
        if self.text.is_some() {
            if let Some(r) = ok(call(bh_desk::textsave::text_restore_autosave).await) {
                let first = if r.note.is_some() {
                    Some(0)
                } else if r.word.is_some() {
                    Some(1)
                } else {
                    r.grid.is_some().then_some(3)
                };
                {
                    let mut st = a.st.borrow_mut();
                    if let Some(v) = r.note {
                        st.change_sheet(true, |p| p.merge(v));
                    }
                    if let Some(v) = r.grid {
                        st.change_sheet(false, |p| p.merge(v));
                    }
                }
                if let Some(w) = &r.word {
                    crate::side::take_word(w).await;
                }
                if let Some(e) = r.word_error {
                    dlg::alert(&format!("文字页的备份没能恢复：{e}\n备份文件还留着。")).await;
                }
                if let Some(m) = first {
                    // 画布也恢复了就停在画布页，不然切到有字的那一页
                    if !done && a.st.borrow().mode != m {
                        a.clone().goto_mode(m).await;
                    } else {
                        a.touch();
                        refresh(false).await;
                    }
                    done = true;
                }
            }
        }
        if done {
            a.toast("已恢复未保存的内容");
        }
        // 和打开模板一样：缺字体、有跳过的内容都要说，不然现在保存就把跳过的那部分丢了
        if let Some((miss, skipped)) = warn {
            crate::menu::warn_template(&miss, &skipped).await;
        }
        self.tx.send(());
    }
}

impl Dialog for Restore {
    fn view(&self) -> View {
        let mut rows = vec![row(vec![para("上次有没存的内容，要恢复吗？", 7)])];
        if let Some(p) = &self.canvas {
            let n = if p.count > 0 { format!("共 {} 个元素", p.count) } else { "含画布底图与页面设置".into() };
            let other = if p.from_other_instance { "，来自上次未正常退出的另一个程序窗口" } else { "" };
            rows.push(row(vec![para(format!("画布：{n}（{}{other}）", p.stamp), 7)]));
        }
        if let Some(t) = &self.text {
            for (name, s) in &t.pages {
                let line: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
                let head: String = line.chars().take(18).collect();
                let more = if head.len() < line.len() { "…" } else { "" };
                rows.push(row(vec![para(format!("{name}页：「{head}{more}」共 {} 字（{}）", s.chars().filter(|c| !c.is_whitespace()).count(), t.stamp), 7)]));
            }
        }
        rows.push(row(vec![para("选「不恢复」会把它另存为备份文件，不会删除。", 0)]));
        View {
            title: "恢复未保存的内容".into(),
            cards: vec![plain(rows)],
            foot: vec![btn("no", "不恢复（另存为备份）"), btn("yes", "恢复").st(1)],
            ..Default::default()
        }
    }
    fn act(self: Rc<Self>, id: &str, _v: &str) {
        if id == "yes" && !self.decided.replace(true) {
            spawn(self.clone().restore());
        }
        dlg::close(&self);
    }
    fn closed(self: Rc<Self>) {
        // 点 × 或 Esc 也按「不恢复」处理，否则本次运行会一直不开始自动保存
        spawn(self.backup());
    }
}

/// 问要不要恢复；返回的等到选好、恢复（或另存）完才结束。
pub fn offer_restore(canvas: Option<bh_desk::AutosavePending>, text: Option<bh_desk::textsave::TextPending>) -> Fut<()> {
    let (tx, fut) = oneshot();
    dlg::open(Rc::new(Restore { canvas, text, decided: Cell::new(false), tx }));
    fut
}
