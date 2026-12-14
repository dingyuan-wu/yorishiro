//! 文件类工具：只能碰用户在设置里允许的目录。

use crate::config::Config;
use std::path::PathBuf;

pub(super) const MAX_FILE_BYTES: u64 = 200 * 1024;
const MAX_DIR_ENTRIES: usize = 200;

pub(crate) fn expand(path: &str) -> PathBuf {
    match path.strip_prefix('~') {
        Some(rest) => dirs::home_dir().unwrap_or_default().join(rest.trim_start_matches('/')),
        None => PathBuf::from(path),
    }
}

/// 文件类工具能访问的目录：允许的加上完全放手的。
pub(super) fn file_dirs(cfg: &Config) -> Vec<String> {
    [&cfg.agent.allowed_dirs[..], &cfg.agent.trusted_dirs[..]].concat()
}

/// 这个路径（可以还不存在，看它往上最近一层存在的目录）是不是在用户完全放手的目录里。
/// 不存在的那一截里不许有 `..`，免得 `新目录/../../..` 绕出去
pub(super) fn trusted(cfg: &Config, path: &str) -> bool {
    let p = expand(path.trim());
    let mut base = p.as_path();
    let mut rest = vec![];
    let real = loop {
        if let Ok(real) = base.canonicalize() {
            break real;
        }
        let (Some(parent), Some(name)) = (base.parent(), base.file_name()) else { return false };
        rest.push(name);
        base = parent;
    };
    if p.components().any(|c| c == std::path::Component::ParentDir) && !rest.is_empty() {
        return false;
    }
    cfg.agent.trusted_dirs.iter().filter_map(|d| expand(d).canonicalize().ok()).any(|d| real.starts_with(d))
}

/// 把模型给的路径解析成真实路径，并确认它在允许的目录里。
/// 先解析符号链接再比较，所以放在允许目录里、指向外面的链接进不去。
pub(super) fn resolve(cfg: &Config, path: &str) -> Result<PathBuf, String> {
    let allowed = file_dirs(cfg).join(", ");
    let p = expand(path.trim());
    if !p.is_absolute() {
        return Err(format!("`{path}` is not an absolute path. Allowed directories: {allowed}."));
    }
    let real = p.canonicalize().map_err(|_| format!("`{path}` does not exist."))?;
    let inside = file_dirs(cfg).iter().filter_map(|d| expand(d).canonicalize().ok()).any(|d| real.starts_with(d));
    if !inside {
        return Err(format!("`{path}` is outside the directories the user allowed. Allowed directories: {allowed}."));
    }
    Ok(real)
}

pub(super) fn list_dir(cfg: &Config, path: &str) -> Result<String, String> {
    let dir = resolve(cfg, path)?;
    if !dir.is_dir() {
        return Err(format!("`{path}` is a file, not a directory. Use read_file to read it."));
    }
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok())
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if e.path().is_dir() {
                format!("{name}/")
            } else {
                name
            }
        })
        .collect();
    names.sort();
    let total = names.len();
    names.truncate(MAX_DIR_ENTRIES);
    let mut out = if names.is_empty() { "(empty directory)".to_string() } else { names.join("\n") };
    if total > MAX_DIR_ENTRIES {
        out.push_str(&format!("\n[{} more entries not shown]", total - MAX_DIR_ENTRIES));
    }
    Ok(out)
}

pub(super) fn read_file(cfg: &Config, path: &str) -> Result<String, String> {
    let file = resolve(cfg, path)?;
    if file.is_dir() {
        return Err(format!("`{path}` is a directory. Use list_dir to see what is in it."));
    }
    let size = file.metadata().map_err(|e| e.to_string())?.len();
    if size > MAX_FILE_BYTES {
        return Err(format!("`{path}` is too large to read ({} KB; the limit is {} KB).", size / 1024, MAX_FILE_BYTES / 1024));
    }
    String::from_utf8(std::fs::read(&file).map_err(|e| e.to_string())?).map_err(|_| format!("`{path}` is not a text file."))
}

/// 要写的文件可能还不存在，所以校验的是它所在的目录：目录必须存在、解析符号链接后在允许的范围里。
pub(super) fn resolve_new(cfg: &Config, path: &str) -> Result<PathBuf, String> {
    let p = expand(path.trim());
    let (Some(parent), Some(name)) = (p.parent(), p.file_name()) else {
        return Err(format!("`{path}` is not a file path."));
    };
    let dir = resolve(cfg, &parent.display().to_string()).map_err(|e| e.replace(&parent.display().to_string(), path))?;
    let target = dir.join(name);
    // 目标本身如果是符号链接，写进去就写到别处了
    if target.is_symlink() || target.is_dir() {
        return Err(format!("`{path}` is a directory or a link, not a regular file."));
    }
    Ok(target)
}

pub(super) fn write_file(cfg: &Config, path: &str, content: &str) -> Result<String, String> {
    if content.len() as u64 > MAX_FILE_BYTES {
        return Err(format!("the content is too large ({} KB; the limit is {} KB).", content.len() / 1024, MAX_FILE_BYTES / 1024));
    }
    let target = resolve_new(cfg, path)?;
    std::fs::write(&target, content).map_err(|e| e.to_string())?;
    Ok(format!("Wrote {} characters to {}.", content.chars().count(), target.display()))
}
