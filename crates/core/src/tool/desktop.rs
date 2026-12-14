//! 本机的应用：打开网址或应用、日历和提醒事项。

use std::path::{Path, PathBuf};

pub(super) fn is_url(target: &str) -> bool {
    target.starts_with("http://") || target.starts_with("https://")
}

/// 只接受网址或应用名。应用名里不许有路径分隔符和开头的减号，免得被当成 `open` 的别的参数。
pub(super) fn open_target(target: &str) -> Result<String, String> {
    let t = target.trim();
    let app_ok = !t.is_empty() && !t.starts_with('-') && t.chars().all(|c| c.is_alphanumeric() || " ._-".contains(c));
    if is_url(t) || app_ok {
        Ok(t.to_string())
    } else {
        Err(format!("`{target}` is neither an http(s) URL nor an application name."))
    }
}

pub(super) async fn open(target: &str) -> Result<String, String> {
    let t = open_target(target)?;
    let mut cmd = tokio::process::Command::new("/usr/bin/open");
    if !is_url(&t) {
        cmd.arg("-a");
    }
    let out = cmd.arg(&t).output().await.map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(format!("Opened {t}."))
    } else {
        Err(format!("could not open `{t}`: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

pub(super) const CALENDAR_HELPER: &str = include_str!("../../helpers/calendar.swift");

/// 日历帮手的可执行文件。第一次用到时编译，放在数据目录的 `bin/` 下；脚本变了文件名跟着变，自然会重新编译。
pub(super) async fn calendar_helper(home: &Path) -> Result<PathBuf, String> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    CALENDAR_HELPER.hash(&mut hasher);
    let dir = home.join("bin");
    let bin = dir.join(format!("yori-calendar-{:016x}", hasher.finish()));
    if bin.exists() {
        return Ok(bin);
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let source = dir.join("calendar.swift");
    std::fs::write(&source, CALENDAR_HELPER).map_err(|e| e.to_string())?;
    let out = tokio::process::Command::new("/usr/bin/swiftc")
        .args(["-O", "-o"])
        .arg(&bin)
        .arg(&source)
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("the calendar helper could not be built ({e}). It needs Apple's command line developer tools: the user can install them with `xcode-select --install`."))?;
    if !out.status.success() {
        return Err(format!("the calendar helper could not be built: {}", String::from_utf8_lossy(&out.stderr).chars().take(400).collect::<String>()));
    }
    Ok(bin)
}

/// 调日历帮手。它的输出第一行以 ERR 开头就是出错了。
pub(super) async fn calendar(home: &Path, args: &[&str]) -> Result<String, String> {
    let bin = calendar_helper(home).await?;
    let out = tokio::process::Command::new(bin).args(args).stdin(std::process::Stdio::null()).kill_on_drop(true).output().await.map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    match text.strip_prefix("ERR ") {
        Some(e) => Err(e.to_string()),
        None if text.is_empty() => {
            Err(format!("the calendar helper gave no output. {}", String::from_utf8_lossy(&out.stderr).chars().take(300).collect::<String>()))
        }
        None => Ok(text),
    }
}

/// 日历里某一天（YYYY-MM-DD）有具体时间的日程：（开始时间的时间戳，标题）。全天的不算。
/// 第一次用时系统会弹授权框；没权限、帮手编译不了都返回错误
pub async fn calendar_day(home: &Path, date: &str) -> Result<Vec<(i64, String)>, String> {
    let text = calendar(home, &["events", date, date]).await?;
    Ok(text
        .lines()
        .filter_map(|l| {
            let mut parts = l.split(" | ");
            let when = parts.next()?;
            let start = crate::schedule::parse_local(when.split(" ~ ").next()?.trim())?;
            Some((start, parts.next().unwrap_or_default().trim().to_string()))
        })
        .collect())
}
