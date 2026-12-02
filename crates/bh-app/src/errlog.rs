//! 错误日志落盘模块。
//!
//! 发布版以无控制台窗口模式运行，本模块负责收集崩溃与异常信息：
//! - 注册 panic hook，将 panic 详情与调用栈追加写入 `logs/error-yyyy-MM-dd.log`；
//! - 前端未捕获的 JS 异常经 `log_frontend_error` 命令写入同一日志文件。
//!
//! 按需建文件；单文件上限 5MB；自动清理 30 天前的历史日志。
//! 日志目录优先使用程序目录 `app/logs`，不可写时退回至 `~/.bihui-workshop/logs`。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use crate::autosave::{format_local, Stamp};

const MAX_BYTES: u64 = 5 << 20;
const KEEP: Duration = Duration::from_secs(30 * 24 * 3600);

static LOG_DIR: OnceLock<PathBuf> = OnceLock::new();
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// 选日志目录、清理 30 天前的旧日志并装上 panic hook。只在第一次调用时生效。
pub(crate) fn install(app_dir: Option<&Path>, home_fallback: Option<&Path>) {
    let candidates = app_dir.map(|p| p.join("logs")).into_iter().chain(home_fallback.map(|p| p.join("logs")));
    let Some(dir) = candidates.into_iter().find(|d| dir_writable(d)) else {
        return;
    };
    cleanup_old(&dir, SystemTime::now());
    if LOG_DIR.set(dir).is_err() {
        return;
    }
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let bt = std::backtrace::Backtrace::force_capture();
        let thread = std::thread::current();
        log("panic", &format!("线程 {} 崩溃：{info}\n{bt}", thread.name().unwrap_or("<未命名>")));
        prev(info);
    }));
}

/// 追加一条日志；没装过或写失败都静默（日志只是辅助，不能影响使用）。
pub(crate) fn log(source: &str, msg: &str) {
    if let Some(dir) = LOG_DIR.get() {
        let _ = append(dir, SystemTime::now(), source, msg);
    }
}

fn dir_writable(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(".write-test");
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

fn file_for(dir: &Path, now: SystemTime) -> PathBuf {
    dir.join(format!("error-{}.log", format_local(now, Stamp::Day)))
}

fn append(dir: &Path, now: SystemTime, source: &str, msg: &str) -> std::io::Result<()> {
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = file_for(dir, now);
    if std::fs::metadata(&path).map(|m| m.len() >= MAX_BYTES).unwrap_or(false) {
        return Ok(());
    }
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path)?;
    writeln!(f, "{} [{source}] {}", format_local(now, Stamp::Full), msg.trim_end())
}

/// 删掉 30 天前的 `error-*.log`。
fn cleanup_old(dir: &Path, now: SystemTime) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !(name.starts_with("error-") && name.ends_with(".log")) {
            continue;
        }
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age > KEEP);
        if old {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// 前端未捕获的 JS 异常写进错误日志。
#[tauri::command]
pub(crate) fn log_frontend_error(message: String) {
    // 防止前端异常刷屏把文件写满：单条截到 8KB
    let msg: String = message.chars().take(8192).collect();
    log("前端", &msg);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bh-errlog-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn append_names_file_by_day_and_stops_at_size_cap() {
        let dir = temp_dir("append");
        let t = UNIX_EPOCH + Duration::from_secs(1_764_547_200); // 2025-12-01 08:00 (UTC+8)
        append(&dir, t, "panic", "第一条\n").unwrap();
        append(&dir, t, "前端", "第二条").unwrap();
        let path = dir.join("error-2025-12-01.log");
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text, "2025-12-01 08:00:00 [panic] 第一条\n2025-12-01 08:00:00 [前端] 第二条\n");

        // 写满 5MB 后不再追加
        std::fs::File::options().write(true).open(&path).unwrap().set_len(MAX_BYTES).unwrap();
        append(&dir, t, "panic", "第三条").unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), MAX_BYTES);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cleanup_removes_only_old_error_logs() {
        let dir = temp_dir("cleanup");
        let now = SystemTime::now();
        for (name, age_days) in [("error-old.log", 31u64), ("error-new.log", 1), ("other.txt", 90)] {
            let p = dir.join(name);
            std::fs::write(&p, b"x").unwrap();
            let f = std::fs::File::options().write(true).open(&p).unwrap();
            f.set_modified(now - Duration::from_secs(age_days * 24 * 3600)).unwrap();
        }
        cleanup_old(&dir, now);
        assert!(!dir.join("error-old.log").exists());
        assert!(dir.join("error-new.log").exists());
        assert!(dir.join("other.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
