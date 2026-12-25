//! 表格页自动保存的槽位、备份与恢复候选。
//! 笔记、文字、方格页的正文（[`crate::textsave`]）用同一套规则，只是文件名开头不同。
//!
//! - 同时开多个程序时，每个实例占一个「槽位」，互不覆盖：槽 1 是 `excel-autosave.json`（与旧版同名），
//!   其余是 `excel-autosave-2.json` … `excel-autosave-9.json`。槽位由同名 `.lock` 文件的独占文件锁占住，
//!   进程退出（包括崩溃、被杀）后锁由系统释放，下一个启动的实例就能认领并提示恢复。
//! - 恢复提示选「否」时不删文件，而是改名成 `excel-autosave-yyyyMMdd-HHmmss.json` 留作备份。
//! - 空白画布不写自动保存，也不删已有文件，免得拿空页把崩溃前留下的内容冲掉。

use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// 槽位总数，与原实现 `AUTOSAVE_SLOTS` 一致。
pub const SLOTS: u32 = 9;

/// 这台电脑在时刻 `t` 的本地时区偏移（秒，含夏令时）。以前写死东八区，换了时区的电脑上备份名、日志时间都差几个小时。
/// 单元测试固定按东八区，免得测试结果跟着跑测试的电脑变。
pub fn local_offset_secs(t: SystemTime) -> i64 {
    #[cfg(test)]
    {
        let _ = t;
        8 * 3600
    }
    #[cfg(not(test))]
    {
        let dt: chrono::DateTime<chrono::Local> = t.into();
        i64::from(chrono::Offset::fix(dt.offset()).local_minus_utc())
    }
}

/// 画布备份的文件名开头，与原实现同名。
pub const CANVAS: &str = "excel-autosave";

pub struct Autosave {
    pub dir: PathBuf,
    /// 文件名开头：画布和正文各占各的槽位。
    pub stem: &'static str,
    pub slot: u32,
    /// 持有期间独占本槽位；进程退出时系统自动释放。
    pub _lock: Option<File>,
    /// 启动检查完、用户做出选择之前不写自动保存，免得覆盖还没决定是否恢复的内容。
    pub armed: bool,
    /// 恢复提示正在问的那份文件。
    pub pending: Option<PathBuf>,
    /// 上次写进去的内容，没变就不用再写（只有正文备份用）。
    pub written: String,
}

pub struct Candidate {
    pub path: PathBuf,
    pub text: String,
    pub modified: SystemTime,
}

pub fn slot_file(dir: &Path, stem: &str, slot: u32, ext: &str) -> PathBuf {
    if slot <= 1 {
        dir.join(format!("{stem}{ext}"))
    } else {
        dir.join(format!("{stem}-{slot}{ext}"))
    }
}

/// 试着独占锁住槽位：拿到返回持锁的文件句柄，被别的进程占着或打不开返回 `None`。
pub fn try_lock_slot(dir: &Path, stem: &str, slot: u32) -> Option<File> {
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(slot_file(dir, stem, slot, ".lock"))
        .ok()?;
    f.try_lock().ok()?;
    Some(f)
}

impl Autosave {
    /// 认领最小的空闲槽位；一个都锁不上（只读目录、槽位用完）就退回槽 1，不持锁。
    pub fn claim(dir: PathBuf) -> Self {
        Self::claim_as(dir, CANVAS)
    }

    pub fn claim_as(dir: PathBuf, stem: &'static str) -> Self {
        let _ = std::fs::create_dir_all(&dir);
        for slot in 1..=SLOTS {
            if let Some(lock) = try_lock_slot(&dir, stem, slot) {
                return Self { dir, stem, slot, _lock: Some(lock), armed: false, pending: None, written: String::new() };
            }
        }
        Self { dir, stem, slot: 1, _lock: None, armed: false, pending: None, written: String::new() }
    }

    #[cfg(test)]
    pub fn slot(&self) -> u32 {
        self.slot
    }

    pub fn own_file(&self) -> PathBuf {
        slot_file(&self.dir, self.stem, self.slot, ".json")
    }

    /// 临时文件名带进程号：槽位用完、两个程序共用槽 1 时，不会把对方写了一半的临时文件换成正式的。
    fn tmp_file(&self) -> PathBuf {
        slot_file(&self.dir, self.stem, self.slot, &format!(".{}.tmp", std::process::id()))
    }

    /// 其它槽位里、主人已经退出（锁拿得到）的非空自动保存文件。正在运行的实例的文件不碰。
    pub fn orphans(&self) -> Vec<PathBuf> {
        (1..=SLOTS)
            .filter(|&s| s != self.slot)
            .filter_map(|s| {
                let file = slot_file(&self.dir, self.stem, s, ".json");
                let non_empty = std::fs::metadata(&file).map(|m| m.is_file() && m.len() > 0).unwrap_or(false);
                if !non_empty {
                    return None;
                }
                // 拿到锁说明主人不在了；立即放掉，不占别人的槽位
                try_lock_slot(&self.dir, self.stem, s).map(|_| file)
            })
            .collect()
    }

    /// 本槽位文件与已退出实例留下的文件里，取最新的一份作为恢复候选。
    /// `skip_own_text`：画布上已经是这份内容时传入，自己槽位的文件就不再问。
    pub fn find_candidate(&self, skip_own_text: Option<&str>) -> Option<Candidate> {
        self.candidates(skip_own_text).into_iter().next()
    }

    /// 全部恢复候选，从新到旧。最新那份坏了的话，调用方可以接着试旧一点的，别让坏文件挡住好的。
    pub fn candidates(&self, skip_own_text: Option<&str>) -> Vec<Candidate> {
        let mut paths = Vec::new();
        let own = self.own_file();
        if std::fs::metadata(&own).map(|m| m.is_file() && m.len() > 0).unwrap_or(false) {
            paths.push(own);
        }
        paths.extend(self.orphans());
        let mut out: Vec<Candidate> = Vec::new();
        for path in paths {
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            if path == self.own_file() && skip_own_text == Some(text.as_str()) {
                continue;
            }
            let modified = std::fs::metadata(&path).and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH);
            out.push(Candidate { path, text, modified });
        }
        out.sort_by_key(|c| std::cmp::Reverse(c.modified));
        out
    }

    /// 先写临时文件再换名，被强杀时也不会留下半截 JSON。
    pub fn write(&self, text: &str) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let tmp = self.tmp_file();
        crate::craft::write_synced(&tmp, text.as_bytes())?;
        std::fs::rename(&tmp, self.own_file())
    }

    /// 正式保存过后删掉自己槽位的副本，免得下次误提示恢复。
    pub fn remove_own(&self) {
        let _ = std::fs::remove_file(self.own_file());
    }

    /// 把自动保存文件改名成带时间的备份（同一秒的不互相覆盖），返回备份路径。
    pub fn move_to_backup(&self, file: &Path) -> std::io::Result<PathBuf> {
        let modified = std::fs::metadata(file).and_then(|m| m.modified()).unwrap_or_else(|_| SystemTime::now());
        let base = format!("{}-{}", self.stem, format_local(modified, Stamp::Backup));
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
    pub fn adopt(&self, source: &Path) -> std::io::Result<()> {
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

pub enum Stamp {
    /// `yyyyMMdd-HHmmss`，备份文件名用。
    Backup,
    /// `MM-dd HH:mm`，恢复提示用。
    Prompt,
    /// `yyyy-MM-dd`，错误日志文件名用。
    Day,
    /// `yyyy-MM-dd HH:mm:ss`，错误日志行首用。
    Full,
}

/// 按本机时区格式化时间（与 `current_hh_mm` 口径一致）。
pub fn format_local(t: SystemTime, stamp: Stamp) -> String {
    let secs = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64) + local_offset_secs(t);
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
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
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
        assert_eq!(slot_file(d, CANVAS, 1, ".json"), d.join("excel-autosave.json"));
        assert_eq!(slot_file(d, CANVAS, 1, ".lock"), d.join("excel-autosave.lock"));
        assert_eq!(slot_file(d, CANVAS, 3, ".json"), d.join("excel-autosave-3.json"));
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
