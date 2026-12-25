//! 调试版专用：设了环境变量 `BH_PROBE` 时从标准输入逐行读指令，自动点击、输入和截图。
//!
//! 指令：`shot 文件`、`size 宽 高`、`click/rclick/dbl/move/down/up x y`、`wheel x y dy`、`key 文字`、`act id 值`、`state`（打印弹窗、页签、选中元素）、`port 串口名`（只给模拟端口用）、`file 路径`（下一个文件框直接返回它）、`hot 键`（直接调快捷键函数）、`ctrl 键`（真的按 Ctrl+键）、`close`（等于点窗口的 ×）、`wait 毫秒`、`quit`。

use crate::app::app;
use crate::U;
use slint::platform::{PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, LogicalSize};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::time::Duration;

thread_local! {
    static FILES: RefCell<VecDeque<String>> = const { RefCell::new(VecDeque::new()) };
}

/// 探测时用 `file` 指令预先给好的路径，代替系统文件框。
pub fn picked(title: &str) -> Option<String> {
    let p = FILES.with(|f| f.borrow_mut().pop_front())?;
    println!("  文件框「{title}」→ {p}");
    Some(p)
}

/// 探测时把提示条的文字打到标准输出。
pub fn log(t: &str) {
    if std::env::var_os("BH_PROBE").is_some() {
        println!("  提示 {t}");
    }
}

pub fn start() {
    if std::env::var_os("BH_PROBE").is_none() {
        return;
    }
    // 窗口放到屏幕外，不挡着用电脑的人
    app().ui.window().set_position(LogicalPosition::new(-6000.0, 0.0));
    std::thread::spawn(|| {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            let (cmd, rest) = line.trim().split_once(' ').map(|(a, b)| (a.to_string(), b.to_string())).unwrap_or((line.trim().into(), String::new()));
            if cmd == "wait" {
                std::thread::sleep(Duration::from_millis(rest.parse().unwrap_or(100)));
                continue;
            }
            let _ = slint::invoke_from_event_loop(move || run(&cmd, &rest));
            std::thread::sleep(Duration::from_millis(40));
        }
    });
}

fn run(cmd: &str, rest: &str) {
    let a = app();
    let w = a.ui.window();
    let n: Vec<f32> = rest.split(' ').filter_map(|x| x.parse().ok()).collect();
    let at = |i: usize| n.get(i).copied().unwrap_or(0.0);
    let position = LogicalPosition::new(at(0), at(1));
    let press = |button, times: usize| {
        w.dispatch_event(WindowEvent::PointerMoved { position });
        for _ in 0..times {
            w.dispatch_event(WindowEvent::PointerPressed { position, button });
            w.dispatch_event(WindowEvent::PointerReleased { position, button });
        }
    };
    match cmd {
        "shot" => match w.take_snapshot() {
            Ok(b) => {
                let r = image::save_buffer(rest, b.as_bytes(), b.width(), b.height(), image::ColorType::Rgba8);
                println!("shot {rest} {}x{} {r:?}", b.width(), b.height());
            }
            Err(e) => println!("shot 失败 {e}"),
        },
        "size" => w.set_size(LogicalSize::new(at(0), at(1))),
        "click" => press(PointerEventButton::Left, 1),
        "dbl" => press(PointerEventButton::Left, 2),
        "rclick" => press(PointerEventButton::Right, 1),
        "move" => w.dispatch_event(WindowEvent::PointerMoved { position }),
        "down" => w.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left }),
        "up" => w.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left }),
        "wheel" => w.dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0.0, delta_y: at(2) }),
        "key" => {
            for c in rest.chars() {
                let text: slint::SharedString = c.into();
                w.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
                w.dispatch_event(WindowEvent::KeyReleased { text });
            }
        }
        // Ctrl + 键，走真的按键事件
        "ctrl" => {
            let c: slint::SharedString = slint::platform::Key::Control.into();
            w.dispatch_event(WindowEvent::KeyPressed { text: c.clone() });
            w.dispatch_event(WindowEvent::KeyPressed { text: rest.into() });
            w.dispatch_event(WindowEvent::KeyReleased { text: rest.into() });
            w.dispatch_event(WindowEvent::KeyReleased { text: c });
        }
        "act" => {
            let (id, v) = rest.split_once(' ').unwrap_or((rest, ""));
            a.ui.global::<U>().invoke_act(id.into(), v.replace("\\n", "\n").into());
        }
        "state" => {
            let st = a.st.borrow();
            let dlg = if a.ui.get_dlg_open() { a.ui.get_dlg_title() } else { "无".into() };
            println!("状态 页签{} 第{}/{}页 弹窗={dlg}", st.mode, st.page + 1, st.pages);
            drop(st);
            match a.sel() {
                Some(s) => println!("  选中 {} {} {} x{:.1} y{:.1} w{:.1} h{:.1} r{:.1} 锁{}", s.id, s.kind, s.name, s.x, s.y, s.w, s.h, s.rot, s.locked),
                None => println!("  没有选中"),
            }
        }
        "port" if rest.starts_with("MOCK") || rest.starts_with("SIM") => {
            let i = a.st.borrow().ports.iter().position(|p| p.starts_with(rest));
            println!("端口 {rest} {i:?}");
            if let Some(i) = i {
                a.ui.global::<U>().invoke_act("port".into(), i.to_string().into());
            }
        }
        // text x y 宽 字号 内容
        "text" => {
            let body = rest.splitn(5, ' ').nth(4).unwrap_or("").replace("\\n", "\n");
            let f = a.st.borrow().fonts.first().cloned().into_iter().collect::<Vec<_>>();
            let req = serde_json::json!({"id":null,"name":"字","text":body,"xMm":at(0),"yMm":at(1),"widthMm":at(2),"sizeMm":at(3),"spaceMm":1.0,
                "lineGapOffsetMm":1.0,"rotationDeg":0.0,"fonts":f,"chances":[20],"autoGp":false,"gpNum":0,"firstLineAlign":"LEFT"});
            let q = serde_json::from_value(req).expect("文字参数");
            crate::rt::spawn(async move {
                crate::app::excel(move |s| bh_desk::excel_upsert_text(s, q)).await;
            });
        }
        // 画布上按纸面毫米拖动：mdrag x0 y0 x1 y1；两点相同就是单击
        "mdrag" | "sdrag" => {
            let shift = cmd == "sdrag";
            let p = |x: f32, y: f32| a.stage.borrow().paper_to_screen(x, y);
            let (s, e) = (p(at(0), at(1)), p(at(2), at(3)));
            a.on_stage(|t| {
                t.press(s[0], s[1], false, shift);
                for i in 1..=4 {
                    let k = i as f32 / 4.0;
                    t.mouse_move(s[0] + (e[0] - s[0]) * k, s[1] + (e[1] - s[1]) * k, shift, false);
                }
                t.release();
            });
        }
        // 纸面毫米处点右键、双击
        // 按住、挪动、松开分开来，好在半路截图
        "mpress" | "mto" | "mrelease" => {
            let s = a.stage.borrow().paper_to_screen(at(0), at(1));
            a.on_stage(|t| match cmd {
                "mpress" => t.press(s[0], s[1], false, false),
                "mto" => t.mouse_move(s[0], s[1], false, false),
                _ => t.release(),
            });
        }
        "mright" | "mdbl" => {
            let s = a.stage.borrow().paper_to_screen(at(0), at(1));
            a.on_stage(|t| if cmd == "mright" { t.right_press(s[0], s[1]) } else { t.double_click(s[0], s[1]) });
        }
        // 按住纸面 (x0,y0) 来回拖 2 秒，量每次挪动花多久、一秒能走几帧：bench x0 y0
        "bench" => {
            let s = a.stage.borrow().paper_to_screen(at(0), at(1));
            a.on_stage(|t| t.press(s[0], s[1], false, false));
            println!("计时 开始 拖着={}", a.stage.borrow().is_dragging());
            let timer = std::rc::Rc::new(slint::Timer::default());
            let (t0, keep) = (std::time::Instant::now(), timer.clone());
            let mut ms = [Vec::new(), Vec::new(), Vec::new()];
            timer.start(slint::TimerMode::Repeated, Duration::ZERO, move || {
                let a = app();
                let k = ms[0].len() as f32 * 0.21;
                let mut lap = std::time::Instant::now();
                let mut took = || std::mem::replace(&mut lap, std::time::Instant::now()).elapsed().as_secs_f64() * 1000.0;
                a.on_stage(|t| t.mouse_move(s[0] + 60.0 * k.sin(), s[1] + 40.0 * k.cos(), false, true));
                ms[0].push(took());
                a.paint_now();
                ms[1].push(took());
                a.flush_ui();
                ms[2].push(took());
                if t0.elapsed().as_secs_f32() > 2.0 {
                    keep.stop();
                    a.on_stage(|t| t.cancel());
                    let n = ms[0].len();
                    let mut p = |i: usize| {
                        ms[i].sort_by(f64::total_cmp);
                        format!("{:.2}/{:.2}", ms[i][n / 2], ms[i][n * 95 / 100])
                    };
                    println!("计时 {n} 次，{:.0} 次/秒；中位/95% 毫秒：挪动 {} 画布 {} 侧栏 {}", n as f32 / t0.elapsed().as_secs_f32(), p(0), p(1), p(2));
                }
            });
        }
        // 文字页在光标处插字
        "ins" => crate::app::word_insert(&rest.replace("\\n", "\n")),
        "ids" => println!("  多选 {:?}", a.stage.borrow().ids()),
        "hot" => println!("  快捷键 {}", crate::app::hotkey(rest, true, false, false)),
        "close" => w.dispatch_event(WindowEvent::CloseRequested),
        "file" => FILES.with(|f| f.borrow_mut().push_back(rest.into())),
        "quit" => {
            let _ = slint::quit_event_loop();
        }
        _ => println!("不认识 {cmd}"),
    }
}
