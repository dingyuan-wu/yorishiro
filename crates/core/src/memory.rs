//! 长期记忆：数据目录下 `memory/<角色目录名>/` 里的 md 文件，一个话题一个文件，每个角色各有各的。
//! 做法参考 Claude：索引（每个文件一行说明）每轮都带进上下文，内容由角色在需要时用工具打开；
//! 记什么、什么时候记，由角色自己用工具写，后台整理时也会写（见 `life::digest`）。文件就是普通的 md，用户可以直接看、直接改。
//!
//! 同一个目录下的 `chronicle/` 是完整记录（见 `chronicle`），不进索引。
//! 带给模型的对话摘要存在数据库里（`summary` 表），也由后台整理时梳理。

use std::path::{Path, PathBuf};

const MAX_FILE_CHARS: usize = 4000;
const MAX_DESCRIPTION_CHARS: usize = 120;
const INDEX_FILE: &str = "MEMORY.md";

/// 一个角色的记忆目录。下面读写记忆的函数收的都是这个目录，不是数据目录。
pub fn dir(home: &Path, role: &str) -> PathBuf {
    home.join("memory").join(role)
}

/// 记忆原来是所有角色共用的，文件直接放在 `memory/` 下。改成每个角色一份之后，
/// 把这些旧文件给现有的每个角色各抄一份（已经有同名的不覆盖），原件挪到 `backups/memory-shared/`。
/// 没有旧文件时什么都不做，所以每次启动都可以调。
pub fn migrate(home: &Path, roles: &[String]) {
    let root = home.join("memory");
    let old: Vec<PathBuf> = std::fs::read_dir(&root)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "md"))
        .collect();
    if old.is_empty() {
        return;
    }
    let backup = home.join("backups").join("memory-shared");
    let _ = std::fs::create_dir_all(&backup);
    for path in old {
        let Some(name) = path.file_name() else { continue };
        let mut placed = !roles.is_empty();
        if name != INDEX_FILE {
            for role in roles {
                placed &= crate::library::verified_copy(&path, &dir(home, role).join(name)).unwrap_or(false);
            }
        }
        if placed {
            crate::library::archive(&path, &backup.join(name));
        }
    }
}

/// 文件名只用小写字母、数字和连字符，前端和模型传什么都出不了这个目录。
fn file(dir: &Path, name: &str) -> std::result::Result<PathBuf, String> {
    let ok = !name.is_empty() && name.len() <= 64 && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        Ok(dir.join(format!("{name}.md")))
    } else {
        Err(format!("`{name}` is not a valid memory name. Use lowercase letters, digits and hyphens, for example `pets` or `work-project`."))
    }
}

/// 把文件拆成（说明，正文）。开头两行 `---` 之间是元数据，只认 `description:` 这一项。
pub(crate) fn split(text: &str) -> (String, &str) {
    let Some(rest) = text.strip_prefix("---\n") else { return (String::new(), text) };
    let Some((meta, body)) = rest.split_once("\n---") else { return (String::new(), text) };
    let description = meta.lines().find_map(|l| l.strip_prefix("description:")).unwrap_or_default().trim();
    (description.to_string(), body.trim_start_matches('\n'))
}

/// 一个记忆文件
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    pub name: String,
    pub description: String,
    pub content: String,
    #[serde(default)]
    pub expires: String,
    #[serde(default)]
    pub expired: bool,
    #[serde(default)]
    pub proposal: Option<String>,
    #[serde(default)]
    pub queued: Vec<String>,
}

fn expiry(text: &str) -> &str {
    text.strip_prefix("---\n")
        .and_then(|s| s.split_once("\n---"))
        .and_then(|(meta, _)| meta.lines().find_map(|l| l.strip_prefix("expires:")))
        .unwrap_or_default()
        .trim()
}

fn expired(date: &str) -> bool {
    !date.is_empty() && date <= &crate::context::now_local()[..10]
}

fn proposal_path(path: &Path) -> PathBuf {
    path.with_extension("proposal")
}

// 首条仍使用原有 .proposal 格式，后续建议逐条排队。
fn pending(path: &Path) -> std::result::Result<Vec<String>, String> {
    let mut items = Vec::new();
    for p in [proposal_path(path), path.with_extension("proposals")] {
        if p.is_symlink() {
            return Err("不能读取符号链接".into());
        }
        if !p.try_exists().map_err(|e| e.to_string())? {
            continue;
        }
        let data = std::fs::read_to_string(&p).map_err(|e| e.to_string())?;
        if p == proposal_path(path) {
            items.push(data);
        } else {
            items.extend(serde_json::from_str::<Vec<String>>(&data).map_err(|e| e.to_string())?);
        }
    }
    Ok(items)
}

fn store(path: &Path, text: &str) -> std::result::Result<(), String> {
    let tmp = path.with_extension(uuid::Uuid::new_v4().to_string());
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(tmp, path).map_err(|e| e.to_string())
}

static EDIT: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 所有记忆文件，按名字排序。
pub fn list(dir: &Path) -> Vec<Entry> {
    if dir.is_symlink() {
        return vec![];
    }
    let mut out: Vec<Entry> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "md") && p.file_name().is_some_and(|n| n != INDEX_FILE))
        .filter_map(|p| {
            if p.is_symlink() {
                return None;
            }
            let text = std::fs::read_to_string(&p).ok()?;
            let expires = expiry(&text).to_string();
            let mut proposals = pending(&p).unwrap_or_default().into_iter();
            let proposal = proposals.next();
            let queued = proposals.collect();
            let (description, body) = split(&text);
            Some(Entry {
                name: p.file_stem()?.to_string_lossy().to_string(),
                description,
                content: body.trim().to_string(),
                expired: expired(&expires),
                expires,
                proposal,
                queued,
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

pub fn active(dir: &Path) -> Vec<Entry> {
    let mut seen = std::collections::HashSet::new();
    list(dir).into_iter().filter(|e| !e.expired && seen.insert(e.content.split_whitespace().collect::<Vec<_>>().join(" "))).collect()
}

/// 记忆的索引：每个文件一行「名字 — 说明」，按名字排序。没有文件时是空串。
///
/// 每次都从文件现算，并顺手写一份 `MEMORY.md` 给人看。所以用户手动加、删、改了文件，索引不会过期。
pub fn index(dir: &Path) -> String {
    let lines: Vec<String> =
        active(dir).into_iter().map(|e| if e.description.is_empty() { format!("- {}", e.name) } else { format!("- {} — {}", e.name, e.description) }).collect();
    let index = lines.join("\n");
    if !dir.is_symlink() && (!index.is_empty() || dir.join(INDEX_FILE).is_file()) && !dir.join(INDEX_FILE).is_symlink() {
        let _ = std::fs::write(dir.join(INDEX_FILE), format!("# 记忆索引\n\n由程序根据本目录里的文件生成，改这里没有用，改各个文件。\n\n{index}\n"));
    }
    index
}

/// 读一个记忆文件的正文。报错是给模型看的。
pub fn read(dir: &Path, name: &str) -> std::result::Result<String, String> {
    let path = file(dir, name)?;
    if path.is_symlink() || dir.is_symlink() {
        return Err("不能读取符号链接".into());
    }
    let text = std::fs::read_to_string(path).map_err(|_| {
        let index = index(dir);
        format!("there is no memory named `{name}`. {}", if index.is_empty() { "Your memory is empty.".into() } else { format!("Available:\n{index}") })
    })?;
    if expired(expiry(&text)) {
        return Err("This memory has expired.".into());
    }
    Ok(split(&text).1.trim().to_string())
}

/// 自动整理和工具调用共用审核队列，相同正文只留一次。
pub fn propose(dir: &Path, name: &str, description: &str, content: &str) -> std::result::Result<bool, String> {
    let path = file(dir, name)?;
    let _guard = EDIT.lock().map_err(|e| e.to_string())?;
    let content = content.trim();
    if content.is_empty() || content.chars().count() > MAX_FILE_CHARS || path.is_symlink() || dir.is_symlink() {
        return Err("无效的记忆内容或路径".into());
    }
    let normalized = content.split_whitespace().collect::<Vec<_>>();
    if active(dir).iter().any(|e| e.content.split_whitespace().eq(normalized.iter().copied())) {
        return Ok(false);
    }
    if path.try_exists().map_err(|e| e.to_string())? {
        let mut items = pending(&path)?;
        if items.iter().any(|item| item.trim() == content) {
            return Ok(false);
        }
        if proposal_path(&path).exists() {
            items.remove(0);
        }
        items.push(content.to_owned());
        store(&path.with_extension("proposals"), &serde_json::to_string(&items).map_err(|e| e.to_string())?)?;
        return Ok(false);
    }
    write(dir, name, description, content)?;
    Ok(true)
}

/// 写一个记忆文件，整个替换。`description` 是索引里显示的那一句。
pub fn write(dir: &Path, name: &str, description: &str, content: &str) -> std::result::Result<String, String> {
    let path = file(dir, name)?;
    if path.is_symlink() || dir.is_symlink() {
        return Err("不能写入符号链接".into());
    }
    if path.exists() {
        let raw = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        if !expiry(&raw).is_empty() || !pending(&path)?.is_empty() {
            return Err("此记忆有到期日或待审核更新，请在设置中编辑".into());
        }
    }
    let description: String = description.split_whitespace().collect::<Vec<_>>().join(" ");
    if description.is_empty() || content.trim().is_empty() {
        return Err("both `description` and `content` are required.".into());
    }
    if content.chars().count() > MAX_FILE_CHARS {
        return Err(format!("the content is too long (limit {MAX_FILE_CHARS} characters). Keep one topic per file and split it up."));
    }
    let description: String = description.chars().take(MAX_DESCRIPTION_CHARS).collect();
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    std::fs::write(&path, format!("---\nname: {name}\ndescription: {description}\n---\n\n{}\n", content.trim())).map_err(|e| e.to_string())?;
    Ok(format!("Saved to memory as `{name}`. It is stored; there is no need to read it back."))
}

/// 编辑时校验打开面板时的版本，避免覆盖后台新整理的内容。
pub fn edit(dir: &Path, previous: &Entry, content: Option<&str>, expires: &str) -> std::result::Result<(), String> {
    let _guard = EDIT.lock().map_err(|e| e.to_string())?;
    let path = file(dir, &previous.name)?;
    if path.is_symlink() || dir.is_symlink() {
        return Err("不能编辑符号链接".into());
    }
    let raw = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let (description, body) = split(&raw);
    let proposal = proposal_path(&path);
    if pending(&path)?.iter().ne(previous.proposal.iter().chain(&previous.queued))
        || expiry(&raw) != previous.expires
        || description != previous.description
        || body.trim() != previous.content
    {
        return Err("记忆已更新，请重新打开后再试".into());
    }
    if let Some(text) = content {
        if text.trim().is_empty() || text.chars().count() > MAX_FILE_CHARS {
            return Err(format!("正文需为 1 至 {MAX_FILE_CHARS} 字"));
        }
        if !expires.is_empty() && (expires.len() != 10 || crate::schedule::parse_local(&format!("{expires} 12:00")).is_none()) {
            return Err("到期日格式应为 YYYY-MM-DD".into());
        }
        let mut header = raw[..raw.len() - body.len()].to_string();
        if expires != previous.expires {
            let meta = header.strip_prefix("---\n").and_then(|h| h.split_once("\n---")).map_or("", |(meta, _)| meta);
            let mut fields: Vec<_> = meta.lines().filter(|line| !line.starts_with("expires:")).map(String::from).collect();
            if !expires.is_empty() {
                fields.push(format!("expires: {expires}"));
            }
            header = if fields.is_empty() { String::new() } else { format!("---\n{}\n---\n\n", fields.join("\n")) };
        }
        let tmp = dir.join(uuid::Uuid::new_v4().to_string());
        std::fs::write(&tmp, format!("{header}{}\n", text.trim())).map_err(|e| e.to_string())?;
        std::fs::rename(tmp, &path).map_err(|e| e.to_string())?;
    } else {
        std::fs::remove_file(&path).map_err(|e| e.to_string())?;
    }
    let queue = path.with_extension("proposals");
    if proposal.exists() {
        std::fs::remove_file(proposal).map_err(|e| e.to_string())?;
    } else if content.is_some() && !previous.queued.is_empty() {
        store(&queue, &serde_json::to_string(&previous.queued).map_err(|e| e.to_string())?)?;
    } else if queue.exists() {
        std::fs::remove_file(&queue).map_err(|e| e.to_string())?;
    }
    if content.is_none() && queue.exists() {
        std::fs::remove_file(queue).map_err(|e| e.to_string())?;
    }
    index(dir);
    Ok(())
}

/// 手动压缩时留下不动的最近几条消息
pub const KEEP: usize = 4;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_memory_is_split_per_role() {
        let home = std::env::temp_dir().join(format!("yori-memory-migrate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        migrate(&home, &["2b".into()]);
        assert!(!home.join("backups").exists(), "没有旧文件就什么都不做");

        std::fs::create_dir_all(home.join("memory")).unwrap();
        write(&home.join("memory"), "pets", "The user's cat", "年糕").unwrap();
        write(&dir(&home, "2b"), "pets", "Hers", "她自己记的").unwrap();
        index(&home.join("memory"));
        migrate(&home, &["2b".into(), "columbina".into()]);
        assert_eq!(read(&dir(&home, "columbina"), "pets").unwrap(), "年糕");
        assert_eq!(read(&dir(&home, "2b"), "pets").unwrap(), "她自己记的", "已经有的不覆盖");
        assert_eq!(read(&home.join("memory"), "pets").unwrap(), "年糕");
        std::fs::remove_file(dir(&home, "2b").join("pets.md")).unwrap();
        migrate(&home, &["2b".into(), "columbina".into()]);
        assert!(home.join("backups/memory-shared/pets.md").exists());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn proposals_duplicates_and_expiry() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        assert!(propose(&dir, "home", "city", "住在 北京").unwrap());
        assert!(!propose(&dir, "other", "city", "住在   北京").unwrap());
        assert!(!propose(&dir, "home", "city", "住在上海").unwrap());
        assert_eq!(read(&dir, "home").unwrap(), "住在 北京");
        propose(&dir, "home", "city", "杭州").unwrap();
        let entry = list(&dir).pop().unwrap();
        assert_eq!(entry.queued, ["杭州"]);
        edit(&dir, &entry, Some(&entry.content), "").unwrap();
        let entry = list(&dir).pop().unwrap();
        assert_eq!(entry.proposal.as_deref(), Some("杭州"));
        edit(&dir, &entry, entry.proposal.as_deref(), "2000-01-01").unwrap();
        assert!(index(&dir).is_empty() && read(&dir, "home").is_err());
        assert!(write(&dir, "home", "city", "覆盖").is_err());
        let entry = list(&dir).pop().unwrap();
        assert!(entry.expired && entry.proposal.is_none());
        edit(&dir, &entry, Some(&entry.content), "").unwrap();
        assert_eq!(read(&dir, "home").unwrap(), "杭州");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn memory_files_round_trip() {
        let home = std::env::temp_dir().join(format!("yori-memory-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        assert_eq!(index(&home), "", "目录都没有也不出错");
        assert!(read(&home, "pets").unwrap_err().contains("Your memory is empty"));

        write(&home, "pets", "The user's cat\nNiangao", "年糕，橘猫，三岁。\n").unwrap();
        write(&home, "about-user", "Name and job", "阿远，在上海做后端。").unwrap();
        assert_eq!(index(&home), "- about-user — Name and job\n- pets — The user's cat Niangao", "说明压成一行，按名字排序");
        assert_eq!(read(&home, "pets").unwrap(), "年糕，橘猫，三岁。");
        // 同名再写是整个替换
        write(&home, "pets", "The user's cat", "年糕，橘猫，四岁了。").unwrap();
        assert_eq!(read(&home, "pets").unwrap(), "年糕，橘猫，四岁了。");
        assert!(std::fs::read_to_string(home.join("MEMORY.md")).unwrap().contains("- pets — The user's cat"));

        // 名字不合法、内容为空、太长，都拒绝；出不了这个目录
        for bad in ["../x", "Pets", "a/b", "", "有中文"] {
            assert!(write(&home, bad, "d", "c").is_err() && read(&home, bad).is_err(), "{bad}");
        }
        assert!(write(&home, "x", "", "c").is_err() && write(&home, "x", "d", "  ").is_err());
        assert!(write(&home, "x", "d", &"字".repeat(MAX_FILE_CHARS + 1)).unwrap_err().contains("too long"));
        assert!(read(&home, "nope").unwrap_err().contains("Available:\n- about-user"), "读不到时告诉模型有哪些");

        // 用户手写的文件：没有元数据也能读，也进索引；删了就从索引里消失
        std::fs::write(home.join("notes.md"), "手写的一行").unwrap();
        assert_eq!(read(&home, "notes").unwrap(), "手写的一行");
        assert!(index(&home).contains("- notes\n- pets"));
        let old = list(&home).pop().unwrap();
        edit(&home, &old, Some("更新正文"), "").unwrap();
        assert!(edit(&home, &old, None, "").is_err());
        assert_eq!(read(&home, "pets").unwrap(), "更新正文");
        edit(&home, &list(&home).pop().unwrap(), None, "").unwrap();
        assert!(!index(&home).contains("pets"));
        std::fs::remove_dir_all(&home).unwrap();
    }
}
