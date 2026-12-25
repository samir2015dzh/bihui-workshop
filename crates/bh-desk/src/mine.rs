//! 用户自己的公式模板和收藏，存在 `<配置目录>/公式模板.json`，各台机器共用。

use serde::{Deserialize, Serialize};

use crate::SharedState;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Mine {
    /// 收藏的公式源码。
    pub fav: Vec<String>,
    /// 自己存的：名称、源码。
    pub own: Vec<(String, String)>,
}

impl Mine {
    /// 存一条，放在最前面。同一条公式只留一份；名字和别的公式重了就加序号，不把那条换掉。返回用上的名字。
    pub fn add(&mut self, name: &str, latex: String) -> String {
        let name = Some(name.trim()).filter(|n| !n.is_empty()).unwrap_or("公式");
        self.own.retain(|o| o.1 != latex);
        let free = |n: &String| self.own.iter().all(|o| o.0 != *n);
        let name = std::iter::once(name.to_string()).chain((2..).map(|i| format!("{name} {i}"))).find(free).unwrap_or_default();
        self.own.insert(0, (name.clone(), latex));
        name
    }
}

fn path(state: &SharedState) -> Option<std::path::PathBuf> {
    let i = state.inner.lock().ok()?;
    Some(i.config_dir.as_ref()?.root.join("公式模板.json"))
}

/// 没存过返回空的。文件坏了就改名留着、报一次错（以后从空的开始），不拿空的去盖它；
/// 只是一时读不了（被别的程序占着）也报错，不动文件。
pub fn load(state: &SharedState) -> Result<Mine, String> {
    let Some(p) = path(state) else { return Ok(Mine::default()) };
    let b = match std::fs::read(&p) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Mine::default()),
        Err(e) => return Err(format!("公式模板读不出来：{e}")),
    };
    serde_json::from_slice(&b).map_err(|e| {
        let bad = p.with_file_name(format!("公式模板-坏了-{}.json", crate::serial_mgr::now_ms()));
        match std::fs::rename(&p, &bad) {
            Ok(()) => format!("你存的公式模板文件坏了（{e}）。原文件改名留在 {}，现在从空的开始", bad.display()),
            Err(r) => format!("你存的公式模板文件坏了（{e}），也改不了名（{r}）：{}", p.display()),
        }
    })
}

pub fn save(state: &SharedState, m: &Mine) -> Result<(), String> {
    let p = path(state).ok_or("找不到配置目录")?;
    let t = serde_json::to_vec_pretty(m).map_err(|e| e.to_string())?;
    let tmp = p.with_extension("json.tmp");
    crate::craft::write_synced(&tmp, &t).and_then(|_| std::fs::rename(&tmp, &p)).map_err(|e| format!("保存公式模板失败：{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_name_gets_a_number() {
        let mut m = Mine::default();
        assert_eq!([m.add("公式", "a".into()), m.add("公式", "b".into()), m.add(" ", "c".into())], ["公式", "公式 2", "公式 3"]);
        assert_eq!(m.own.len(), 3);
        // 同一条公式再存一次：只留一份，名字能用回来
        assert_eq!(m.add("公式", "a".into()), "公式");
        assert_eq!(m.own.len(), 3);
    }

    #[test]
    fn a_broken_file_is_set_aside_not_overwritten() {
        let k = crate::testkit::kit("mine", bh_config::model::MachineType::Grbl);
        let root = k.dir.join("cfg");
        std::fs::create_dir_all(&root).unwrap();
        k.state.inner.lock().unwrap().config_dir = Some(bh_config::ConfigDir { root: root.clone() });
        assert_eq!(load(&k.state).unwrap(), Mine::default());
        let m = Mine { fav: vec!["a^2".into()], own: vec![("名".into(), "b".into())] };
        save(&k.state, &m).unwrap();
        assert_eq!(load(&k.state).unwrap(), m);
        std::fs::write(root.join("公式模板.json"), "{\"own\":[[\"名\"").unwrap();
        assert!(load(&k.state).unwrap_err().contains("坏了"));
        assert_eq!(load(&k.state).unwrap(), Mine::default(), "报过一次，之后能接着用");
        let kept = std::fs::read_dir(&root).unwrap().flatten().find(|e| e.file_name().to_string_lossy().starts_with("公式模板-坏了")).unwrap();
        assert!(std::fs::read_to_string(kept.path()).unwrap().contains("名"));
    }
}
