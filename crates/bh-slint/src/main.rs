#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! 笔绘工坊桌面程序：窗口、托盘和启动退出；业务都在 `bh_desk`。

slint::include_modules!();

mod app;
mod board;
mod device;
mod dialogs;
mod dlg;
mod editor;
mod flow;
mod flowgeo;
mod fontcat;
mod grab;
mod instance;
mod form;
mod formula;
mod formula_lib;
mod js;
mod lineart;
mod machine;
mod menu;
mod ocr;
mod painter;
mod pathview;
#[cfg(debug_assertions)]
mod probe;
mod rt;
mod sdfw;
mod settings;
mod sheet;
mod sheet_cell;
mod resize;
mod resume;
mod rewrite;
mod aim;
mod cam;
mod craft;
mod craftcheck;
mod side;
mod stage;
mod tempo;
mod tip;
mod vector;

use bh_desk::{boot, save_window_maximized, window_was_maximized};
use slint::{CloseRequestResponse, ComponentHandle};

/// 记下窗口是否最大化，然后结束程序。
fn quit() {
    save_window_maximized(&rt::shared(), app::app().ui.window().is_maximized());
    let _ = slint::quit_event_loop();
}

thread_local! {
    static ASKING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// 问过用户再退出，正在书写、画布有没存的改动时多提醒一句；已经在问（或正在退出）就不再叠一层。
///
/// 确定退出后：正在书写的先停下并抬笔，再把画布写一份自动备份、待写的页签参数写掉，都写完才结束。
/// 窗口 ×、顶栏关闭、托盘「退出」都走这里。
pub fn confirm_exit() {
    if ASKING.replace(true) {
        return;
    }
    // 从任务栏关最小化的窗口、从托盘退出隐藏着的窗口时，先拿出来才看得见确认框
    bring_back();
    let a = app::app();
    let sd = a.sd_printing();
    let writing = sd || a.writing_busy();
    let mut msg = String::new();
    if sd {
        msg += "写字机正在从 SD 卡打印，退出会先终止打印并抬笔。\n";
    } else if writing {
        msg += "正在书写，退出会先停下书写并抬笔。\n";
    }
    if a.unsaved_canvas() {
        msg += "画布有未保存的改动（退出前会写一份自动备份，下次启动可以恢复）。\n";
    }
    let left: Vec<&str> = [(0, "笔记"), (1, "文字"), (3, "方格")].into_iter().filter(|x| a.own_text(x.0)).map(|x| x.1).collect();
    if !left.is_empty() {
        msg += &format!("{}页里写的字没有存成文件（退出前会写一份自动备份，下次启动可以恢复）。\n", left.join("、"));
    }
    let open: Vec<String> = a.dlgs.borrow().iter().filter(|l| l.d.dirty()).map(|l| format!("「{}」", l.d.view().title)).collect();
    if !open.is_empty() {
        msg += &format!("{}窗口里的改动还没放进画布，自动备份里也没有，退出就没了。\n", open.join(""));
    }
    msg += "确定要退出笔绘工坊吗？";
    rt::spawn(async move {
        if !dlg::confirm_with("确认退出", &msg, "退出", "取消", writing).await {
            ASKING.set(false);
            return;
        }
        // 退出途中 ASKING 一直为真：再点 × 不会又弹一个确认框。确认框开着时可能刚开始写，
        // 刚点过「停止」的抬笔也可能还没发出去，所以每次都走一遍（没在写时马上返回）
        device::stop_writing().await;
        app::app().save_before_exit().await;
        if rt::beat_call(|s| Ok(bh_desk::accel_left(s))).await.unwrap_or(false) {
            dlg::alert("机器的加速度还停在「狂速」调过的值，没能改回。下次用这个程序连上这台机器会自动改回去；在那之前用别的软件写，会比原来猛一些。").await;
        }
        quit();
    });
}

/// 把窗口从托盘、最小化里拿出来。
pub fn bring_back() {
    let a = app::app();
    let _ = a.ui.show();
    a.ui.window().set_minimized(false);
}

/// 又双击了程序、或者双击了文件：已经开着的这个收到消息，把窗口放到最前面，有文件就打开。
fn on_instance_msgs(msgs: Vec<instance::Msg>) {
    bring_back();
    {
        use slint::winit_030::WinitWindowAccessor;
        app::app().ui.window().with_winit_window(|w| w.focus_window());
    }
    let files: Vec<String> = msgs
        .into_iter()
        .filter_map(|m| match m {
            instance::Msg::Open(p) => Some(p),
            instance::Msg::Show => None,
        })
        .collect();
    if !files.is_empty() {
        // 和拖文件进来一样：弹窗开着时在底下换掉画布，弹窗再保存就写到新画布上了
        if dlg::top().is_some() {
            return app::app().toast("先关掉当前窗口，再打开文件");
        }
        rt::spawn(app::open_files(files));
    }
}

fn main() {
    bh_desk::errlog::set_version(env!("BH_BUILD"));
    // 只开一个程序：已经开着就把「叫到前面 / 打开文件」交给它，这个进程不读配置、不开串口直接退出
    let args: Vec<String> = std::env::args().collect();
    let tool = args.get(1).is_some_and(|a| instance::is_tool_arg(a));
    let files = if tool { Vec::new() } else { instance::file_args(&args) };
    let claim = if tool {
        None
    } else {
        match instance::start(&files) {
            instance::Start::Handed => return,
            instance::Start::First(c) => Some(c),
            instance::Start::Alone => None,
        }
    };
    let shared = boot();
    let maximized = window_was_maximized(&shared);
    rt::init(shared);
    app::setup_window();
    app::setup_fonts();
    let ui = match AppWindow::new() {
        Ok(ui) => ui,
        Err(e) => {
            bh_desk::errlog::log("启动", &format!("界面创建失败：{e}"));
            return;
        }
    };
    let tray = Tray::new().ok();
    if let Some(t) = &tray {
        t.on_show(bring_back);
        // 和窗口 × 一样先确认：书写中直接退出会把笔停在纸上，改动也没备份
        t.on_quit(confirm_exit);
        let _ = t.show();
    }
    let a = app::App::create(ui, tray);
    app::wire(&a);
    a.ui.window().on_close_requested(|| {
        confirm_exit();
        CloseRequestResponse::KeepWindowShown
    });
    a.ui.window().set_maximized(maximized);
    if let Err(e) = a.ui.show() {
        bh_desk::errlog::log("启动", &format!("窗口显示失败：{e}"));
        return;
    }
    #[cfg(debug_assertions)]
    probe::start();
    if let Some(c) = claim {
        c.listen(|msgs| {
            let _ = slint::invoke_from_event_loop(move || on_instance_msgs(msgs));
        });
    }
    // 双击文件、把文件拖到程序图标上启动的：界面起来以后打开它
    app::set_startup_files(files);
    rt::spawn(a.clone().start());
    // 隐藏到托盘时没有可见窗口，也要继续运行
    if let Err(e) = slint::run_event_loop_until_quit() {
        bh_desk::errlog::log("界面", &format!("事件循环出错：{e}"));
    }
}
