//! 写字机档案：切换、新建、删除，以及启动时的「选择机器」窗口。

use crate::app::{app, ok};
use crate::dlg::{self, Dialog, View};
use crate::form::{btn, card, gap, grid, row, sel, txt, Card, C};
use crate::js::{int_or, js, J};
use crate::rt::{call, oneshot, spawn, Tx};
use bh_config::model::MachineType;
use serde_json::Value;
use std::cell::RefCell;
use std::rc::Rc;

const KINDS: [(&str, &str, &str); 4] = [
    ("Grbl", "Grbl (舵机 / Z步进 / 激光)", "Grbl（最常用的机器）"),
    ("Marlin", "Marlin", "Marlin（3D打印机主板）"),
    ("K_AT", "K_AT (自动换纸机)", "自动换纸写字机（勿动）"),
    ("Ebb", "EBB (EiBotBoard)", "Ebb"),
];

struct Form {
    /// 选中的已有机器名。
    pick: String,
    name: String,
    kind: usize,
    adding: bool,
}

struct Machines {
    f: RefCell<Form>,
    /// 启动时的选择窗口：选定后送出；平时的管理窗口为空。
    startup: Option<Tx<()>>,
}

fn names() -> Vec<String> {
    app().st.borrow().machines.iter().map(|m| m.s("name")).collect()
}

fn current() -> String {
    let n = app().st.borrow().profile.get("machine").map(|m| m.s("name")).unwrap_or_default();
    if n.is_empty() {
        "默认Grbl机器".into()
    } else {
        n
    }
}

/// 书写中换机型、删机型会断开串口把这一页腰斩（笔也不抬）：先拦下。后端也拦，这里提示得早一点、不白弹确认框。
fn blocked(what: &str) -> bool {
    let a = app();
    let busy = a.writing_busy();
    if busy {
        a.toast(&format!("正在书写，不能{what}，请先停止或等待完成"));
    }
    busy
}

/// 切换或新建，成功后界面跟着换过去，返回当前机器名。
async fn switch(name: String, kind: Option<usize>, persist: bool) -> Option<String> {
    let k: Option<MachineType> = kind.and_then(|k| serde_json::from_value(Value::from(KINDS[k].0)).ok());
    let create = kind.is_some();
    let r = call(move |s| bh_desk::switch_or_create_machine(s, name, k, persist, Some(create))).await;
    let (m, p) = match r {
        Ok(x) => x,
        Err(e) => {
            // 弹出来的说明里已经写了是哪个文件，后面不用再说一遍
            let _ = call(bh_desk::take_config_problems).await;
            dlg::alert(&e).await;
            return None;
        }
    };
    applied(js(&m), js(&p)).await
}

/// 有配置文件坏了、读不出来就说一声：抬落笔高度、坐标方向、速度可能都回到了出厂值。
pub async fn warn_config() {
    let bad = call(bh_desk::take_config_problems).await.unwrap_or_default();
    if !bad.is_empty() {
        dlg::alert(&format!("有设置没能读出来：\n{}\n\n书写之前先检查一遍抬落笔、坐标方向和速度。", bad.join("\n"))).await;
    }
}

async fn applied(m: Value, p: Value) -> Option<String> {
    let a = app();
    let name = p.get("machine").map(|x| x.s("name")).unwrap_or_default();
    a.clone().apply_machine(m.as_array().cloned().unwrap_or_default(), p).await;
    a.touch();
    Some(name)
}

impl Machines {
    async fn delete(self: Rc<Self>) {
        let name = self.f.borrow().pick.clone();
        if name.is_empty() || blocked("删除机器") {
            return;
        }
        let mut msg = format!("确定删除机器「{name}」吗？\n它的坐标系、固件、字体等全部配置文件会一起删除，无法恢复。");
        if self.startup.is_none() && name == current() {
            msg += "\n这是当前使用的机器，删除后会切换到列表里的第一台。";
        }
        if !dlg::confirm_with("删除机器", &msg, "删除", "取消", true).await {
            return;
        }
        let n = name.clone();
        let Some((m, p)) = ok(call(move |s| bh_desk::delete_machine(s, n)).await) else { return };
        let cur = applied(js(&m), js(&p)).await;
        self.f.borrow_mut().pick = cur.unwrap_or_default();
        app().toast(&format!("已删除机器「{name}」"));
        // 启动时的选择窗口还要接着选，等选好了一起说
        if self.startup.is_none() {
            dlg::close(&self);
            warn_config().await;
        }
    }

    /// 管理窗口的「切换」。
    async fn apply(self: Rc<Self>, persist: bool) {
        if blocked("切换机型") {
            return;
        }
        let (name, kind) = {
            let f = self.f.borrow();
            let n = f.name.trim().to_string();
            if n.is_empty() {
                (f.pick.clone(), None)
            } else {
                (n, Some(f.kind))
            }
        };
        if let Some(n) = switch(name, kind, persist).await {
            app().toast(&format!("已切换到机型：{n}"));
            dlg::close(&self);
            warn_config().await;
        }
    }

    /// 启动窗口的「确定添加」。
    async fn add(self: Rc<Self>) {
        let (name, kind) = {
            let f = self.f.borrow();
            (f.name.trim().to_string(), f.kind)
        };
        if name.is_empty() {
            return app().toast("请为你的机器取个名字");
        }
        if names().iter().any(|n| bh_config::same_machine_dir(n, &name)) {
            return app().toast("此机器名字已存在！");
        }
        if switch(name.clone(), Some(kind), true).await.is_some() {
            *self.f.borrow_mut() = Form { pick: name, name: String::new(), kind: 0, adding: false };
            app().touch();
        }
    }
}

impl Dialog for Machines {
    fn view(&self) -> View {
        let f = self.f.borrow();
        let st = app();
        let st = st.st.borrow();
        let opts: Vec<String> = st
            .machines
            .iter()
            .map(|m| format!("{} ({})", m.s("name"), if m.s("type").is_empty() { "Grbl".into() } else { m.s("type") }))
            .collect();
        let cur = st.machines.iter().position(|m| m.s("name") == f.pick).unwrap_or(0);
        let del = btn("del", "删除").tip("删除所选机器及其全部配置文件");
        if self.startup.is_none() {
            let kinds: Vec<&str> = KINDS.iter().map(|k| k.1).collect();
            return View {
                title: "写字机档案管理".into(),
                cards: vec![
                    crate::form::plain(vec![crate::form::rowg(8.0, vec![sel("pick", "选择已有机器配置档案", &opts, cur), low(del)])]),
                    card(
                        "或新建机器档案",
                        vec![],
                        grid(
                            2,
                            vec![
                                txt("name", "新机器名称", &f.name).live().tip("如：桌面 A4 写字机"),
                                sel("kind", "运动控制固件协议", &kinds, f.kind),
                            ],
                        ),
                    ),
                ],
                foot: vec![btn("cancel", "取消"), btn("once", if f.name.trim().is_empty() { "仅本次会话切换" } else { "新建，仅本次使用" }), btn("save", if f.name.trim().is_empty() { "切换并设为默认" } else { "新建并设为默认" }).st(1)],
                ..Default::default()
            };
        }
        let mut cards: Vec<Card> = vec![card(
            "机器选择",
            vec![],
            vec![row(vec![sel("pick", "", &opts, cur)]), crate::form::rowg(8.0, vec![gap(), btn("toggle", "添加"), del])],
        )];
        if f.adding {
            let kinds: Vec<&str> = KINDS.iter().map(|k| k.2).collect();
            let mut rows = grid(2, vec![txt("name", "名称", &f.name).live(), sel("kind", "类型", &kinds, f.kind)]);
            rows.push(row(vec![gap(), btn("add", "确定添加")]));
            cards.push(card("添加机器", vec![], rows));
        }
        View { title: "选择机器".into(), protect: true, cards, foot: vec![btn("use", "确定选择").st(1)], ..Default::default() }
    }

    fn act(self: Rc<Self>, id: &str, v: &str) {
        match id {
            "pick" => {
                if let Some(n) = names().get(int_or(v, 0) as usize) {
                    self.f.borrow_mut().pick = n.clone();
                }
            }
            "name" => self.f.borrow_mut().name = v.into(),
            "kind" => self.f.borrow_mut().kind = (int_or(v, 0) as usize).min(KINDS.len() - 1),
            "toggle" => {
                let mut f = self.f.borrow_mut();
                f.adding = !f.adding;
            }
            "del" => spawn(self.delete()),
            "once" => spawn(self.apply(false)),
            "save" => spawn(self.apply(true)),
            "add" => spawn(self.add()),
            "enter" if self.startup.is_some() => spawn(self.add()),
            "cancel" => dlg::close(&self),
            "use" => spawn(async move {
                let name = self.f.borrow().pick.clone();
                if name.is_empty() {
                    return app().toast("请选择机器，或者添加一个机器。");
                }
                if switch(name, None, true).await.is_some() {
                    dlg::close(&self);
                }
            }),
            _ => {}
        }
    }

    fn closed(self: Rc<Self>) {
        if let Some(tx) = &self.startup {
            tx.send(());
        }
    }

    /// 启动窗口点 × 等同退出程序（仍先确认）；不退出就留着继续选。
    fn on_x(&self) -> bool {
        if self.startup.is_some() {
            crate::confirm_exit();
        }
        self.startup.is_some()
    }
}

/// 带标题的控件旁边的按钮往下对齐：补一个空标题。
pub fn low(c: C) -> C {
    c.label(" ")
}

fn form() -> RefCell<Form> {
    RefCell::new(Form { pick: current(), name: String::new(), kind: 0, adding: false })
}

pub fn manage() {
    if blocked("切换机型") {
        return;
    }
    dlg::open(Rc::new(Machines { f: form(), startup: None }));
}

/// 启动时选机器，选定后返回。
pub async fn startup_pick() {
    let (tx, fut) = oneshot();
    dlg::open(Rc::new(Machines { f: form(), startup: Some(tx) }));
    fut.await;
}
