//! 定时任务：到点让角色主动开口（提醒、到时候要做的事）。
//!
//! 存在数据目录的 `schedule.json` 里，所有角色一份，每条记着是哪个角色的。
//! 这里只管存取和「现在该触发哪些」；真正让她开口的是界面层，它每隔一会儿来取一次到点的。
//! 应用没开的时候不会触发；下次打开时，错过的会马上补上。

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAX_ENTRIES: usize = 100;
/// 读改写要连着做完：工具和定时检查可能同时来
static LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub id: u64,
    /// 哪个角色的
    pub role: String,
    /// 什么时候触发，unix 秒
    pub at: i64,
    /// 空串只触发一次；hourly / daily / weekly 是重复的
    pub repeat: String,
    /// 到时候要提醒或要做的事
    pub text: String,
    #[serde(default)]
    pub claim: Option<String>,
}

fn file(home: &Path) -> PathBuf {
    home.join("schedule.json")
}

fn load(home: &Path) -> Result<Vec<Entry>, String> {
    match std::fs::read_to_string(file(home)) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| format!("定时任务文件损坏，已保留原文件：{e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e.to_string()),
    }
}

fn save(home: &Path, entries: &[Entry]) -> Result<(), String> {
    crate::config::atomic_write(&file(home), &serde_json::to_string_pretty(entries).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

fn period(repeat: &str) -> Option<i64> {
    match repeat {
        "hourly" => Some(3600),
        "daily" => Some(86400),
        "weekly" => Some(7 * 86400),
        _ => None,
    }
}

/// `2026-12-05 09:30`（本地时间）→ unix 秒。
pub fn parse_local(when: &str) -> Option<i64> {
    let (date, time) = when.trim().split_once([' ', 'T'])?;
    let mut d = date.split('-').map(|p| p.parse::<i32>().ok());
    let mut t = time.split(':').map(|p| p.parse::<i32>().ok());
    let (y, mo, day, h, mi) = (d.next()??, d.next()??, d.next()??, t.next()??, t.next()??);
    if !(1970..=9999).contains(&y) || !(1..=12).contains(&mo) || !(1..=31).contains(&day) || !(0..24).contains(&h) || !(0..60).contains(&mi) {
        return None;
    }
    // SAFETY: mktime 只读写这里的 tm
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        (tm.tm_year, tm.tm_mon, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_isdst) = (y - 1900, mo - 1, day, h, mi, -1);
        let ts = libc::mktime(&mut tm);
        // 回验年月日时分，挡掉 2026-02-31 这类被 mktime 静默顺延的非法日期
        let exact = tm.tm_year == y - 1900 && tm.tm_mon == mo - 1 && tm.tm_mday == day && tm.tm_hour == h && tm.tm_min == mi;
        (ts != -1 && exact).then_some(ts as i64)
    }
}

/// unix 秒 → `2026-12-05 09:30 Sat`（本地时间）。
pub fn format_local(ts: i64) -> String {
    // SAFETY: localtime_r/strftime 只写入这里提供的缓冲区
    unsafe {
        let t = ts as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return String::new();
        }
        let mut buf = [0u8; 32];
        let n = libc::strftime(buf.as_mut_ptr().cast(), buf.len(), c"%Y-%m-%d %H:%M".as_ptr(), &tm);
        let day = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][tm.tm_wday.rem_euclid(7) as usize];
        format!("{} {day}", String::from_utf8_lossy(&buf[..n]))
    }
}

/// 给模型的回话里用：`2026-12-04 17:28 Fri (5:28 PM)`。只写 24 小时制时，小模型会把 17:28 念成「七点二十八」。
/// 直接从 `localtime_r` 读本地时分，避免 UTC+05:30 这类半小时时区分钟算错
fn spoken(ts: i64) -> String {
    let (h, m) = unsafe {
        let t = ts as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            (0, 0)
        } else {
            (tm.tm_hour, tm.tm_min)
        }
    };
    format!("{} ({}:{m:02} {})", format_local(ts), if h % 12 == 0 { 12 } else { h % 12 }, if h < 12 { "AM" } else { "PM" })
}

pub fn list(home: &Path) -> Result<Vec<Entry>, String> {
    let mut all = load(home)?;
    all.sort_by_key(|e| e.at);
    Ok(all)
}

/// 给模型看的清单。`role` 为空就列全部。
pub fn describe(home: &Path, role: &str) -> String {
    let entries = match list(home) {
        Ok(entries) => entries,
        Err(e) => return e,
    };
    let lines: Vec<String> = entries
        .iter()
        .filter(|e| e.claim.is_none())
        .filter(|e| role.is_empty() || e.role == role)
        .map(|e| format!("#{} {}{} — {}", e.id, format_local(e.at), if e.repeat.is_empty() { String::new() } else { format!(" ({})", e.repeat) }, e.text))
        .collect();
    if lines.is_empty() {
        "Nothing is scheduled.".into()
    } else {
        lines.join("\n")
    }
}

/// 加一条。`when` 是本地时间 `YYYY-MM-DD HH:MM`，`now` 是现在（unix 秒）。报错是给模型看的。
pub fn add(home: &Path, role: &str, when: &str, repeat: &str, text: &str, now: i64) -> Result<String, String> {
    let at =
        parse_local(when).ok_or_else(|| format!("`{when}` is not a valid time. Use local time in the form YYYY-MM-DD HH:MM, for example 2026-12-05 09:30."))?;
    let repeat = repeat.trim().to_lowercase();
    if !repeat.is_empty() && period(&repeat).is_none() {
        return Err(format!("`{repeat}` is not a valid repeat. Leave it out for once, or use hourly, daily or weekly."));
    }
    if text.trim().is_empty() {
        return Err("`text` is required: what should happen at that time.".into());
    }
    if at <= now && repeat.is_empty() {
        return Err(format!("{} is already in the past. The current time is {}.", format_local(at), format_local(now)));
    }
    let _guard = LOCK.lock().map_err(|e| e.to_string())?;
    let mut all = load(home)?;
    if all.len() >= MAX_ENTRIES {
        return Err("too many scheduled items. Cancel some first.".into());
    }
    let id = all.iter().map(|e| e.id).max().unwrap_or(0) + 1;
    all.push(Entry { claim: None, id, role: role.into(), at, repeat: repeat.clone(), text: text.trim().into() });
    save(home, &all)?;
    Ok(format!("Scheduled as #{id} for {}{}.", spoken(at), if repeat.is_empty() { String::new() } else { format!(", repeating {repeat}") }))
}

/// 取消一条定时任务。`role` 给了就只能取消该角色自己的，避免角色间越权取消或报错泄露别的角色的提醒
pub fn cancel(home: &Path, role: Option<&str>, id: u64) -> Result<String, String> {
    let _guard = LOCK.lock().map_err(|e| e.to_string())?;
    let mut all = load(home)?;
    let before = all.len();
    all.retain(|e| !(e.id == id && role.is_none_or(|r| r.is_empty() || e.role == r)));
    if all.len() == before {
        let scope = role.unwrap_or_default();
        all.sort_by_key(|e| e.at);
        let lines: Vec<String> = all
            .iter()
            .filter(|e| scope.is_empty() || e.role == scope)
            .map(|e| format!("#{} {}{} — {}", e.id, format_local(e.at), if e.repeat.is_empty() { String::new() } else { format!(" ({})", e.repeat) }, e.text))
            .collect();
        let shown = if lines.is_empty() { "Nothing is scheduled.".into() } else { lines.join("\n") };
        return Err(format!("there is no scheduled item #{id}. Current items:\n{shown}"));
    }
    save(home, &all)?;
    Ok(format!("Cancelled #{id}."))
}

/// 先持久化本次领取。进程中断后保留领取标记，避免自动重复执行。
pub fn claim_due(home: &Path, now: i64) -> Result<Option<Entry>, String> {
    let _guard = LOCK.lock().map_err(|e| e.to_string())?;
    let mut all = load(home)?;
    let Some(item) = all.iter_mut().find(|e| e.at <= now && e.claim.is_none()) else { return Ok(None) };
    item.claim = Some(uuid::Uuid::new_v4().to_string());
    let claimed = item.clone();
    save(home, &all)?;
    Ok(Some(claimed))
}

pub fn complete(home: &Path, entry: &Entry, now: i64) -> Result<(), String> {
    let _guard = LOCK.lock().map_err(|e| e.to_string())?;
    let mut all = load(home)?;
    let Some(i) = all.iter().position(|e| e == entry && e.claim.is_some()) else { return Ok(()) };
    if let Some(step) = period(&entry.repeat) {
        all[i].at += ((now - entry.at).max(0) / step + 1) * step;
        all[i].claim = None;
    } else {
        all.remove(i);
    }
    save(home, &all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_claim_write_does_not_release_work() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let now = parse_local("2026-12-04 10:00").unwrap();
        add(&dir, "r", "2026-12-04 11:00", "", "test", now).unwrap();
        let mut perms = std::fs::metadata(&dir).unwrap().permissions();
        use std::os::unix::fs::PermissionsExt;
        perms.set_mode(0o500);
        std::fs::set_permissions(&dir, perms.clone()).unwrap();
        let result = claim_due(&dir, now + 3600);
        perms.set_mode(0o700);
        std::fs::set_permissions(&dir, perms).unwrap();
        if std::process::Command::new("id").arg("-u").output().unwrap().stdout != b"0\n" {
            assert!(result.is_err());
            assert!(list(&dir).unwrap()[0].claim.is_none());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn interrupted_claim_does_not_hide_later_jobs_or_overwrite_corruption() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let now = parse_local("2026-12-04 10:00").unwrap();
        for text in ["first", "second"] {
            add(&dir, "r", "2026-12-04 11:00", "", text, now).unwrap();
        }
        let first = claim_due(&dir, now + 3600).unwrap().unwrap();
        let second = claim_due(&dir, now + 3600).unwrap().unwrap();
        assert_ne!(first.id, second.id);
        complete(&dir, &second, now + 3600).unwrap();
        assert!(claim_due(&dir, now + 3600).unwrap().is_none());
        assert_eq!(list(&dir).unwrap(), [first]);
        std::fs::write(file(&dir), "broken").unwrap();
        assert!(claim_due(&dir, now).is_err());
        assert!(add(&dir, "r", "2026-12-04 11:00", "", "new", now).is_err());
        assert_eq!(std::fs::read_to_string(file(&dir)).unwrap(), "broken");
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn take_due(home: &Path, now: i64) -> Vec<Entry> {
        let mut due = vec![];
        while let Some(entry) = claim_due(home, now).unwrap() {
            complete(home, &entry, now).unwrap();
            due.push(entry);
        }
        due
    }

    #[test]
    fn schedules_fire_once_or_repeat() {
        let home = std::env::temp_dir().join(format!("yori-schedule-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let now = parse_local("2026-12-04 10:00").unwrap();
        assert_eq!(format_local(now), "2026-12-04 10:00 Fri");
        assert_eq!(parse_local("2026-12-04T10:30"), Some(now + 1800));
        assert!(
            parse_local("明天早上").is_none()
                && parse_local("2026-13-01 10:00").is_none()
                && parse_local("2026-12-04 25:00").is_none()
                && parse_local("2026-02-31 09:00").is_none()
        );
        assert_eq!(describe(&home, ""), "Nothing is scheduled.");

        assert!(add(&home, "2b", "2026-12-04 09:00", "", "过期的", now).unwrap_err().contains("already in the past"));
        assert!(add(&home, "2b", "下午三点", "", "x", now).unwrap_err().contains("not a valid time"));
        assert!(add(&home, "2b", "2026-12-04 11:00", "monthly", "x", now).unwrap_err().contains("not a valid repeat"));
        assert!(add(&home, "2b", "2026-12-04 11:00", "", "提醒开会", now).unwrap().contains("#1 for 2026-12-04 11:00 Fri (11:00 AM)"));
        assert!(
            spoken(parse_local("2026-12-04 17:28").unwrap()).ends_with("(5:28 PM)") && spoken(parse_local("2026-12-04 00:05").unwrap()).ends_with("(12:05 AM)")
        );
        assert!(add(&home, "2b", "2026-12-04 08:00", "Daily", "喝水", now).unwrap().contains("repeating daily"), "重复的可以从过去的时间起算");
        add(&home, "rem", "2026-12-05 09:00", "", "别的角色的", now).unwrap();
        assert_eq!(describe(&home, "2b"), "#2 2026-12-04 08:00 Fri (daily) — 喝水\n#1 2026-12-04 11:00 Fri — 提醒开会");

        // 十点：只有重复的那条到点了，触发后推到明天
        let due = take_due(&home, now);
        assert_eq!(due.iter().map(|e| e.id).collect::<Vec<_>>(), [2]);
        assert!(take_due(&home, now).is_empty(), "刚触发过的不会再来一次");
        assert!(describe(&home, "2b").contains("#2 2026-12-05 08:00 Sat (daily)"));
        // 三天后才打开应用：一次性的拿掉，重复的只补一次
        let later = now + 3 * 86400;
        assert_eq!(take_due(&home, later).iter().map(|e| e.id).collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!(describe(&home, ""), "#2 2026-12-08 08:00 Tue (daily) — 喝水");

        // 角色不能取消别的角色的任务，报错也不泄露别的角色的日程
        let err = cancel(&home, Some("rem"), 2).unwrap_err();
        assert!(err.contains("no scheduled item #2") && !err.contains("喝水"), "{err}");
        assert!(cancel(&home, None, 9).unwrap_err().contains("no scheduled item #9"));
        assert_eq!(cancel(&home, Some("2b"), 2).unwrap(), "Cancelled #2.");
        assert!(list(&home).unwrap().is_empty());
        std::fs::remove_dir_all(&home).unwrap();
    }
}
