//! 表格页自动保存的槽位、备份与恢复候选。
//!
//! - 同时开多个程序时，每个实例占一个「槽位」，互不覆盖：槽 1 是 `excel-autosave.json`（与旧版同名），
//!   其余是 `excel-autosave-2.json` … `excel-autosave-9.json`。槽位由同名 `.lock` 文件的独占文件锁占住，
//!   进程退出（包括崩溃、被杀）后锁由系统释放，下一个启动的实例就能认领并提示恢复。
//! - 恢复提示选「否」时不删文件，而是改名成 `excel-autosave-yyyyMMdd-HHmmss.json` 留作备份。
//! - 空白画布不写自动保存，也不删已有文件，免得拿空页把崩溃前留下的内容冲掉。

use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// 槽位总数，
pub(crate) const SLOTS: u32 = 9;

/// 东八区偏移，与 `current_hh_mm` 的显示口径一致。
const LOCAL_OFFSET_SECS: i64 = 8 * 3600;

pub(crate) struct Autosave {
    dir: PathBuf,
    slot: u32,
    /// 持有期间独占本槽位；进程退出时系统自动释放。
    _lock: Option<File>,
    /// 启动检查完、用户做出选择之前不写自动保存，免得覆盖还没决定是否恢复的内容。
    pub(crate) armed: bool,
    /// 恢复提示正在问的那份文件。
    pub(crate) pending: Option<PathBuf>,
}

pub(crate) struct Candidate {
    pub(crate) path: PathBuf,
    pub(crate) text: String,
    pub(crate) modified: SystemTime,
}

pub(crate) fn slot_file(dir: &Path, slot: u32, ext: &str) -> PathBuf {
    if slot <= 1 {
        dir.join(format!("excel-autosave{ext}"))
    } else {
        dir.join(format!("excel-autosave-{slot}{ext}"))
    }
}

/// 试着独占锁住槽位：拿到返回持锁的文件句柄，被别的进程占着或打不开返回 `None`。
fn try_lock_slot(dir: &Path, slot: u32) -> Option<File> {
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(slot_file(dir, slot, ".lock"))
        .ok()?;
    f.try_lock().ok()?;
    Some(f)
}

impl Autosave {
    /// 认领最小的空闲槽位；一个都锁不上（只读目录、槽位用完）就退回槽 1，不持锁。
    pub(crate) fn claim(dir: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&dir);
        for slot in 1..=SLOTS {
            if let Some(lock) = try_lock_slot(&dir, slot) {
                return Self { dir, slot, _lock: Some(lock), armed: false, pending: None };
            }
        }
        Self { dir, slot: 1, _lock: None, armed: false, pending: None }
    }

    #[cfg(test)]
    pub(crate) fn slot(&self) -> u32 {
        self.slot
    }

    pub(crate) fn own_file(&self) -> PathBuf {
        slot_file(&self.dir, self.slot, ".json")
    }

    fn tmp_file(&self) -> PathBuf {
        slot_file(&self.dir, self.slot, ".tmp")
    }

    /// 其它槽位里、主人已经退出（锁拿得到）的非空自动保存文件。正在运行的实例的文件不碰。
    pub(crate) fn orphans(&self) -> Vec<PathBuf> {
        (1..=SLOTS)
            .filter(|&s| s != self.slot)
            .filter_map(|s| {
                let file = slot_file(&self.dir, s, ".json");
                let non_empty = std::fs::metadata(&file).map(|m| m.is_file() && m.len() > 0).unwrap_or(false);
                if !non_empty {
                    return None;
                }
                // 拿到锁说明主人不在了；立即放掉，不占别人的槽位
                try_lock_slot(&self.dir, s).map(|_| file)
            })
            .collect()
    }

    /// 本槽位文件与已退出实例留下的文件里，取最新的一份作为恢复候选。
    /// `skip_own_text`：画布上已经是这份内容时传入，自己槽位的文件就不再问。
    pub(crate) fn find_candidate(&self, skip_own_text: Option<&str>) -> Option<Candidate> {
        let mut paths = Vec::new();
        let own = self.own_file();
        if std::fs::metadata(&own).map(|m| m.is_file() && m.len() > 0).unwrap_or(false) {
            paths.push(own);
        }
        paths.extend(self.orphans());
        let mut best: Option<Candidate> = None;
        for path in paths {
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            if path == self.own_file() && skip_own_text == Some(text.as_str()) {
                continue;
            }
            let modified = std::fs::metadata(&path).and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH);
            if best.as_ref().is_none_or(|b| modified > b.modified) {
                best = Some(Candidate { path, text, modified });
            }
        }
        best
    }

    /// 先写临时文件再换名，被强杀时也不会留下半截 JSON。
    pub(crate) fn write(&self, text: &str) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let tmp = self.tmp_file();
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, self.own_file())
    }

    /// 正式保存过后删掉自己槽位的副本，免得下次误提示恢复。
    pub(crate) fn remove_own(&self) {
        let _ = std::fs::remove_file(self.own_file());
    }

    /// 把自动保存文件改名成带时间的备份（同一秒的不互相覆盖），返回备份路径。
    pub(crate) fn move_to_backup(&self, file: &Path) -> std::io::Result<PathBuf> {
        let modified = std::fs::metadata(file).and_then(|m| m.modified()).unwrap_or_else(|_| SystemTime::now());
        let base = format!("excel-autosave-{}", format_local(modified, Stamp::Backup));
        let mut backup = self.dir.join(format!("{base}.json"));
        let mut n = 2;
        while backup.exists() {
            backup = self.dir.join(format!("{base}-{n}.json"));
            n += 1;
        }
        std::fs::rename(file, &backup)?;
        Ok(backup)
    }

    /// 恢复别的实例留下的文件时，把它收进自己的槽位，之后由本实例接着自动保存；
    /// 自己槽位里原有的先改名备份。
    pub(crate) fn adopt(&self, source: &Path) -> std::io::Result<()> {
        let own = self.own_file();
        if source == own {
            return Ok(());
        }
        if own.exists() {
            self.move_to_backup(&own)?;
        }
        std::fs::rename(source, own)
    }
}

pub(crate) enum Stamp {
    /// `yyyyMMdd-HHmmss`，备份文件名用。
    Backup,
    /// `MM-dd HH:mm`，恢复提示用。
    Prompt,
    /// `yyyy-MM-dd`，错误日志文件名用。
    Day,
    /// `yyyy-MM-dd HH:mm:ss`，错误日志行首用。
    Full,
}

/// 按东八区格式化时间（无额外依赖，与 `current_hh_mm` 口径一致）。
pub(crate) fn format_local(t: SystemTime, stamp: Stamp) -> String {
    let secs = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64) + LOCAL_OFFSET_SECS;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, mo, d) = civil_from_days(days);
    let (hh, mi, ss) = (rem / 3600, rem / 60 % 60, rem % 60);
    match stamp {
        Stamp::Backup => format!("{y:04}{mo:02}{d:02}-{hh:02}{mi:02}{ss:02}"),
        Stamp::Prompt => format!("{mo:02}-{d:02} {hh:02}:{mi:02}"),
        Stamp::Day => format!("{y:04}-{mo:02}-{d:02}"),
        Stamp::Full => format!("{y:04}-{mo:02}-{d:02} {hh:02}:{mi:02}:{ss:02}"),
    }
}

/// 1970-01-01 起的天数转公历年月日（Howard Hinnant 的 civil_from_days）。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bh-autosave-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn slot_names_follow_convention() {
        let d = Path::new("x");
        assert_eq!(slot_file(d, 1, ".json"), d.join("excel-autosave.json"));
        assert_eq!(slot_file(d, 1, ".lock"), d.join("excel-autosave.lock"));
        assert_eq!(slot_file(d, 3, ".json"), d.join("excel-autosave-3.json"));
    }

    #[test]
    fn two_instances_get_different_slots_and_slot_frees_on_drop() {
        let dir = temp_dir("slots");
        let a = Autosave::claim(dir.clone());
        let b = Autosave::claim(dir.clone());
        assert_eq!(a.slot(), 1);
        assert_eq!(b.slot(), 2);
        a.write("{\"a\":1}").unwrap();
        b.write("{\"b\":2}").unwrap();
        assert_eq!(std::fs::read_to_string(a.own_file()).unwrap(), "{\"a\":1}");
        assert_eq!(std::fs::read_to_string(b.own_file()).unwrap(), "{\"b\":2}");
        // a 还在运行：b 看不到它的文件
        assert!(b.orphans().is_empty());
        drop(a);
        // a 退出后：b 能认领它留下的文件，新实例会拿回槽 1
        assert_eq!(b.orphans(), vec![dir.join("excel-autosave.json")]);
        let c = Autosave::claim(dir.clone());
        assert_eq!(c.slot(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn backup_keeps_file_and_does_not_overwrite() {
        let dir = temp_dir("backup");
        let a = Autosave::claim(dir.clone());
        a.write("one").unwrap();
        let f = std::fs::File::options().write(true).open(a.own_file()).unwrap();
        let fixed = UNIX_EPOCH + Duration::from_secs(1_764_547_200); // 2025-12-01 08:00 (UTC+8)
        f.set_modified(fixed).unwrap();
        drop(f);
        let b1 = a.move_to_backup(&a.own_file()).unwrap();
        assert!(!a.own_file().exists());
        assert_eq!(b1.file_name().unwrap(), "excel-autosave-20251201-080000.json");
        assert_eq!(std::fs::read_to_string(&b1).unwrap(), "one");

        a.write("two").unwrap();
        let f = std::fs::File::options().write(true).open(a.own_file()).unwrap();
        f.set_modified(fixed).unwrap();
        drop(f);
        let b2 = a.move_to_backup(&a.own_file()).unwrap();
        assert_eq!(b2.file_name().unwrap(), "excel-autosave-20251201-080000-2.json");
        assert_eq!(std::fs::read_to_string(&b1).unwrap(), "one");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn candidate_prefers_newest_and_adopt_moves_into_own_slot() {
        let dir = temp_dir("adopt");
        let old = Autosave::claim(dir.clone()); // 槽 1
        let me = Autosave::claim(dir.clone()); // 槽 2
        me.write("mine").unwrap();
        old.write("theirs").unwrap();
        let older = UNIX_EPOCH + Duration::from_secs(1_000_000);
        std::fs::File::options().write(true).open(me.own_file()).unwrap().set_modified(older).unwrap();
        drop(old);

        let c = me.find_candidate(None).unwrap();
        assert_eq!(c.path, dir.join("excel-autosave.json"));
        assert_eq!(c.text, "theirs");
        // 画布已是自己这份时，自己的不再作为候选
        assert_eq!(me.find_candidate(Some("mine")).unwrap().text, "theirs");

        me.adopt(&c.path).unwrap();
        assert_eq!(std::fs::read_to_string(me.own_file()).unwrap(), "theirs");
        assert!(!c.path.exists());
        let backups: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| n.starts_with("excel-autosave-19700112"))
            .collect();
        assert_eq!(backups.len(), 1, "自己槽位原有内容应改名备份");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_format() {
        let t = UNIX_EPOCH + Duration::from_secs(1_764_604_799); // 2025-12-01 23:59:59 (UTC+8)
        assert_eq!(format_local(t, Stamp::Backup), "20251201-235959");
        assert_eq!(format_local(t, Stamp::Prompt), "12-01 23:59");
        assert_eq!(format_local(UNIX_EPOCH + Duration::from_secs(951_800_400), Stamp::Backup), "20000229-130000");
    }
}
