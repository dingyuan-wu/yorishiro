//! 完整记录：和一个角色聊过的每一段经历，一段一个 md 文件，放在她记忆目录下的 `chronicle/` 里。
//!
//! 后台整理时写（见 `life::digest`），一段只写一次，不会被后来的整理改写或压缩。
//! 用户在数据页、她自己用工具都可以改和删。「清空对话」不删，「全部重置」时跟着记忆目录一起删。
//! 带给模型的摘要是另一样东西：存在数据库里，每次整理时按最近的事重新梳理。

use std::path::{Path, PathBuf};

/// 写进记录时一段最长多少字
const MAX_CHARS: usize = 3000;
/// 检索一次最多给模型几段
const MAX_HITS: usize = 8;
/// 什么都不给时列最近几段的标题
const MAX_TITLES: usize = 20;

pub fn dir(home: &Path, role: &str) -> PathBuf {
    crate::memory::dir(home, role).join("chronicle")
}

/// 一段经历
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Entry {
    /// 文件名：`YYYY-MM-DD-NN`，同一天按先后编号
    pub id: String,
    pub title: String,
    /// 这段对话从什么时候到什么时候，`YYYY-MM-DD HH:MM`
    pub from: String,
    pub to: String,
    pub content: String,
}

/// 编号只能是 `YYYY-MM-DD-NN` 这种样子，界面和模型传什么都出不了这个目录
fn file(dir: &Path, id: &str) -> Result<PathBuf, String> {
    let b = id.as_bytes();
    let ok = (13..=14).contains(&b.len()) && b.iter().enumerate().all(|(i, c)| if [4, 7, 10].contains(&i) { *c == b'-' } else { c.is_ascii_digit() });
    if ok {
        Ok(dir.join(format!("{id}.md")))
    } else {
        Err(format!("`{id}` is not a chronicle entry id. Ids look like 2026-12-10-01; find them with chronicle_read."))
    }
}

fn parse(id: String, text: &str) -> Entry {
    let mut e = Entry { id, title: String::new(), from: String::new(), to: String::new(), content: text.trim().to_string() };
    if let Some((meta, body)) = text.strip_prefix("---\n").and_then(|rest| rest.split_once("\n---")) {
        for line in meta.lines() {
            match line.split_once(':').map(|(k, v)| (k.trim(), v.trim().to_string())) {
                Some(("title", v)) => e.title = v,
                Some(("from", v)) => e.from = v,
                Some(("to", v)) => e.to = v,
                _ => {}
            }
        }
        e.content = body.trim().to_string();
    }
    e
}

fn save(path: &Path, e: &Entry, marker: Option<&str>) -> Result<(), String> {
    let prefix = marker.map(|v| format!("{v}\n")).unwrap_or_default();
    let title: String = e.title.split_whitespace().collect::<Vec<_>>().join(" ");
    crate::config::atomic_write(path, &format!("---\n{prefix}title: {title}\nfrom: {}\nto: {}\n---\n\n{}\n", e.from, e.to, e.content.trim()))
        .map_err(|e| e.to_string())
}

/// 全部记录，从早到晚
pub fn list(dir: &Path) -> Vec<Entry> {
    let mut out: Vec<Entry> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let id = e.path().file_stem()?.to_string_lossy().to_string();
            file(dir, &id).ok()?;
            Some(parse(id, &std::fs::read_to_string(e.path()).ok()?))
        })
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// 有没有任何记录。每轮拼上下文时用，不读文件内容
pub fn any(dir: &Path) -> bool {
    std::fs::read_dir(dir).into_iter().flatten().filter_map(|e| e.ok()).any(|e| e.path().extension().is_some_and(|x| x == "md"))
}

/// 追加一段。`from`、`to` 是 `YYYY-MM-DD HH:MM`，编号按 `from` 那天往后排。返回编号
pub fn add(dir: &Path, title: &str, content: &str, from: &str, to: &str) -> Result<String, String> {
    add_inner(dir, title, content, from, to, None)
}

fn add_inner(dir: &Path, title: &str, content: &str, from: &str, to: &str, marker: Option<&str>) -> Result<String, String> {
    if content.trim().is_empty() {
        return Err("the entry is empty.".into());
    }
    let date = from.get(..10).ok_or("bad date")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    // 当天最大的编号往后排：删过中间的也不会撞上还在的
    let n = list(dir).iter().filter(|e| e.id.starts_with(date)).filter_map(|e| e.id[11..].parse::<u32>().ok()).max().unwrap_or(0) + 1;
    let id = format!("{date}-{n:02}");
    let content: String = content.trim().chars().take(MAX_CHARS).collect();
    save(&file(dir, &id)?, &Entry { id: id.clone(), title: title.trim().into(), from: from.into(), to: to.into(), content }, marker)?;
    Ok(id)
}

/// 同一批次的文件先于数据库提交，重试时按消息区间复用。
pub fn add_batch(dir: &Path, title: &str, content: &str, from: &str, to: &str, batch: &str) -> Result<String, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let marker = format!("batch: {batch}");
    for e in list(dir) {
        let raw = std::fs::read_to_string(file(dir, &e.id)?).map_err(|e| e.to_string())?;
        if raw.lines().nth(1) == Some(&marker) {
            return Ok(e.id);
        }
    }
    add_inner(dir, title, content, from, to, Some(&marker))
}

/// 改一段的内容；`title` 为 None 时标题不动。时间不变
pub fn update(dir: &Path, id: &str, title: Option<&str>, content: &str) -> Result<String, String> {
    let path = file(dir, id)?;
    let text = std::fs::read_to_string(&path).map_err(|_| format!("there is no chronicle entry `{id}`."))?;
    if content.trim().is_empty() {
        return Err("the content is empty; to remove the entry use chronicle_delete.".into());
    }
    let mut e = parse(id.into(), &text);
    if let Some(t) = title.filter(|t| !t.trim().is_empty()) {
        e.title = t.trim().into();
    }
    e.content = content.trim().chars().take(MAX_CHARS).collect();
    save(&path, &e, text.lines().nth(1).filter(|line| line.starts_with("batch: ")))?;
    Ok(format!("Chronicle entry `{id}` updated."))
}

pub fn delete(dir: &Path, id: &str) -> Result<String, String> {
    std::fs::remove_file(file(dir, id)?).map_err(|_| format!("there is no chronicle entry `{id}`."))?;
    Ok(format!("Chronicle entry `{id}` deleted."))
}

fn show(e: &Entry) -> String {
    format!("[{}] {} ({} – {})\n{}", e.id, e.title, e.from, e.to, e.content)
}

/// 给模型的检索：给了 `id` 就是那一段；给了日期（`YYYY-MM-DD` 或 `YYYY-MM`）和/或关键词，就是对得上的那几段，新的在前；
/// 都没给时列最近几段的标题。报错和结果都是给模型看的
pub fn search(dir: &Path, id: &str, date: &str, query: &str) -> Result<String, String> {
    let all = list(dir);
    if all.is_empty() {
        return Ok("Your chronicle is empty: nothing from earlier conversations has been recorded yet.".into());
    }
    if !id.trim().is_empty() {
        let id = id.trim();
        file(dir, id)?;
        return all.iter().find(|e| e.id == id).map(show).ok_or_else(|| format!("there is no chronicle entry `{id}`."));
    }
    let (date, words) = (date.trim(), query.split_whitespace().map(str::to_lowercase).collect::<Vec<_>>());
    if date.is_empty() && words.is_empty() {
        let titles: Vec<String> = all.iter().rev().take(MAX_TITLES).map(|e| format!("[{}] {} ({})", e.id, e.title, e.from)).collect();
        return Ok(format!("Latest chronicle entries (open one with its id):\n{}", titles.join("\n")));
    }
    let hits: Vec<&Entry> = all
        .iter()
        .rev()
        .filter(|e| date.is_empty() || e.id.starts_with(date) || e.from.starts_with(date) || e.to.starts_with(date))
        .filter(|e| {
            let text = format!("{}\n{}", e.title, e.content).to_lowercase();
            words.is_empty() || words.iter().any(|w| text.contains(w.as_str()))
        })
        .take(MAX_HITS)
        .collect();
    if hits.is_empty() {
        return Ok("Nothing in the chronicle matches. Try other words, a wider date, or no filter to see the latest titles.".into());
    }
    Ok(hits.into_iter().map(show).collect::<Vec<_>>().join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_round_trip_and_stay_inside_the_folder() {
        let d = std::env::temp_dir().join(format!("yori-chronicle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert!(!any(&d) && list(&d).is_empty());
        assert!(search(&d, "", "", "").unwrap().contains("empty"));

        let a = add(&d, "初遇", "两人第一次长聊，聊了日常作息。", "2026-12-10 12:00", "2026-12-10 12:40").unwrap();
        let b = add(&d, "  画图  ", "写实风格的图几次被审核拦下。", "2026-12-10 15:00", "2026-12-10 16:10").unwrap();
        let c = add(&d, "约定", "聊完沟通方式，两人达成一致。", "2026-12-11 09:00", "2026-12-11 09:30").unwrap();
        assert_eq!((a.as_str(), b.as_str(), c.as_str()), ("2026-12-10-01", "2026-12-10-02", "2026-12-11-01"), "同一天往后编号");
        assert!(any(&d));
        assert_eq!(list(&d).iter().map(|e| e.title.as_str()).collect::<Vec<_>>(), ["初遇", "画图", "约定"], "从早到晚，标题去掉多余空白");
        assert_eq!(list(&d)[0].from, "2026-12-10 12:00");

        // 检索：关键词、日期、编号、什么都不给
        let hit = search(&d, "", "", "审核").unwrap();
        assert!(hit.contains("[2026-12-10-02]") && !hit.contains("初遇"));
        let day = search(&d, "", "2026-12-10", "").unwrap();
        assert!(day.find("画图").unwrap() < day.find("初遇").unwrap(), "新的在前");
        assert!(!day.contains("约定"));
        assert!(search(&d, "2026-12-11-01", "", "").unwrap().contains("达成一致"));
        assert!(search(&d, "", "", "").unwrap().starts_with("Latest"));
        assert!(search(&d, "", "", "年糕").unwrap().starts_with("Nothing"));

        // 改：内容换掉，标题不给就不动，时间不变
        update(&d, &b, None, "图最后画出来了。").unwrap();
        let e = &list(&d)[1];
        assert_eq!((e.title.as_str(), e.content.as_str(), e.to.as_str()), ("画图", "图最后画出来了。", "2026-12-10 16:10"));
        update(&d, &b, Some("出图"), "图最后画出来了。").unwrap();
        assert_eq!(list(&d)[1].title, "出图");
        assert!(update(&d, &b, None, " ").is_err(), "清空内容要用删除");

        // 删；编号不合法的一律拒绝，出不了这个目录
        delete(&d, &a).unwrap();
        assert_eq!(list(&d).len(), 2);
        assert!(delete(&d, &a).is_err());
        for bad in ["../x", "2026-12-10", "2026-12-10-01/../../a", "abcd-ef-gh-ij", ""] {
            // 检索时编号为空就是没给编号，不算错
            assert!(update(&d, bad, None, "c").is_err() && delete(&d, bad).is_err() && (bad.is_empty() || search(&d, bad, "", "").is_err()), "{bad}");
        }
        // 同一天删掉一段之后再加：编号不能撞上还在的那一段
        let again = add(&d, "又一段", "内容", "2026-12-10 20:00", "2026-12-10 21:00").unwrap();
        assert_eq!(again, "2026-12-10-03");
        assert_eq!(list(&d).len(), 3, "没有覆盖掉还在的 02");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
