//! 记忆：两样东西。
//!
//! **长期记忆**是数据目录下 `memory/<角色目录名>/` 里的 md 文件，一个话题一个文件，每个角色各有各的。
//! 做法参考 Claude：索引（每个文件一行说明）每轮都带进上下文，内容由角色在需要时用工具打开；
//! 记什么、什么时候记，也由角色自己用工具写。文件就是普通的 md，用户可以直接看、直接改。
//!
//! **对话摘要**每条对话线一份，存在数据库里：旧消息挤出窗口时，后台让模型把它们概括进去。

use crate::config::Config;
use crate::context::{window_start, ChatMessage};
use crate::db::{Db, Message};
use crate::{llm, Result};
use std::path::{Path, PathBuf};

/// 挤出窗口、还没概括的消息攒到这么多条才概括一次
pub const BATCH: usize = 6;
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
    let old: Vec<PathBuf> = std::fs::read_dir(&root).into_iter().flatten().filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "md")).collect();
    if old.is_empty() {
        return;
    }
    let backup = home.join("backups").join("memory-shared");
    let _ = std::fs::create_dir_all(&backup);
    for path in old {
        let Some(name) = path.file_name() else { continue };
        if name != INDEX_FILE {
            for role in roles {
                let to = dir(home, role);
                if std::fs::create_dir_all(&to).is_ok() && !to.join(name).exists() {
                    let _ = std::fs::copy(&path, to.join(name));
                }
            }
        }
        // 挪不走就留在原地：下次启动再试，已经抄过的不会被覆盖
        let _ = std::fs::rename(&path, backup.join(name));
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
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Entry {
    pub name: String,
    pub description: String,
    pub content: String,
}

/// 所有记忆文件，按名字排序。
pub fn list(dir: &Path) -> Vec<Entry> {
    let mut out: Vec<Entry> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "md") && p.file_name().is_some_and(|n| n != INDEX_FILE))
        .filter_map(|p| {
            let text = std::fs::read_to_string(&p).ok()?;
            let (description, body) = split(&text);
            Some(Entry { name: p.file_stem()?.to_string_lossy().to_string(), description, content: body.trim().to_string() })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// 记忆的索引：每个文件一行「名字 — 说明」，按名字排序。没有文件时是空串。
///
/// 每次都从文件现算，并顺手写一份 `MEMORY.md` 给人看。所以用户手动加、删、改了文件，索引不会过期。
pub fn index(dir: &Path) -> String {
    let lines: Vec<String> = list(dir)
        .into_iter()
        .map(|e| if e.description.is_empty() { format!("- {}", e.name) } else { format!("- {} — {}", e.name, e.description) })
        .collect();
    let index = lines.join("\n");
    if !index.is_empty() {
        let _ = std::fs::write(dir.join(INDEX_FILE), format!("# 记忆索引\n\n由程序根据本目录里的文件生成，改这里没有用，改各个文件。\n\n{index}\n"));
    }
    index
}

/// 读一个记忆文件的正文。报错是给模型看的。
pub fn read(dir: &Path, name: &str) -> std::result::Result<String, String> {
    let text = std::fs::read_to_string(file(dir, name)?).map_err(|_| {
        let index = index(dir);
        format!("there is no memory named `{name}`. {}", if index.is_empty() { "Your memory is empty.".into() } else { format!("Available:\n{index}") })
    })?;
    Ok(split(&text).1.trim().to_string())
}

/// 写一个记忆文件，整个替换。`description` 是索引里显示的那一句。
pub fn write(dir: &Path, name: &str, description: &str, content: &str) -> std::result::Result<String, String> {
    let path = file(dir, name)?;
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

/// 这次该概括哪些消息：已经挤出窗口（`start` 之前）、还没概括进摘要（id 大于 `upto`）的那些。
/// 不够一批就返回空。
pub fn due(history: &[Message], start: usize, upto: i64) -> &[Message] {
    let old = &history[..start];
    let from = old.partition_point(|m| m.id <= upto);
    if old.len() - from >= BATCH { &old[from..] } else { &[] }
}

/// 一次待做的概括：把 `messages` 并进 `summary`。
#[derive(Debug)]
pub struct Job {
    pub thread: i64,
    pub summary: String,
    pub messages: Vec<Message>,
}

/// 现在有没有该概括的。分成「取任务 → 调模型 → 写回」三步，是因为调模型的时候不能一直占着数据库。
pub fn job(db: &Db, thread: i64, history: &[Message], budget: usize) -> Result<Option<Job>> {
    let (upto, summary) = db.summary(thread)?.unwrap_or_default();
    let messages = due(history, window_start(history, budget), upto);
    Ok((!messages.is_empty()).then(|| Job { thread, summary, messages: messages.to_vec() }))
}

/// 手动压缩时留下不动的最近几条消息
pub const KEEP: usize = 4;

/// 手动压缩的任务：除了最近 `KEEP` 条，还没概括的消息全部并进摘要。没什么可压的返回 None。
pub fn compact_job(db: &Db, thread: i64, history: &[Message]) -> Result<Option<Job>> {
    let (upto, summary) = db.summary(thread)?.unwrap_or_default();
    let live = crate::context::live(history, upto);
    let messages = &live[..live.len().saturating_sub(KEEP)];
    Ok(messages.iter().any(|m| m.in_context).then(|| Job { thread, summary, messages: messages.to_vec() }))
}

/// 把新的摘要写回去。模型没给出东西时沿用旧的，但这批消息仍然算处理过了。
pub fn apply(db: &Db, job: &Job, summary: &str) -> Result<()> {
    let summary = if summary.trim().is_empty() { &job.summary } else { summary.trim() };
    db.set_summary(job.thread, job.messages.last().map_or(0, |m| m.id), summary)
}

fn prompt(role: &str, summary: &str, messages: &[Message]) -> String {
    let mut p = format!(
        "Below is a stretch of a chat between a user and a character named {role}. It is about to scroll out of the character's view. \
         Update the running summary so nothing important is lost.\n\nCurrent summary of everything before this stretch:\n"
    );
    p.push_str(if summary.trim().is_empty() { "(none yet)" } else { summary.trim() });
    p.push_str("\n\nThe stretch of chat:\n");
    for m in messages.iter().filter(|m| m.in_context) {
        p.push_str(&format!("{}: {}\n", if m.sender == "user" { "User" } else { role }, m.content));
    }
    p.push_str(
        "\nWrite the updated summary, covering the old summary plus this stretch. Neutral third person, in Chinese, at most 400 characters. \
         Say what was discussed, decided or promised. Call the user 用户, with no he or she. Do not imitate the character's way of speaking. \
         Output only the summary text.",
    );
    p
}

/// 让模型把 `job` 里的消息概括进摘要，返回新的整份摘要。`role` 是角色的名字，只用来标注谁说的。
pub async fn summarize(cfg: &Config, role: &str, job: &Job) -> Result<String> {
    let chat = [
        ChatMessage::new("system", "You keep a running summary of a long chat. You output only the summary."),
        ChatMessage::new("user", prompt(role, &job.summary, &job.messages)),
    ];
    // 和判定一样：本地模型偶尔什么都不回，重试一次
    let ask = || llm::stream(cfg, &chat, &[], std::future::pending(), |_| {});
    let answer = match ask().await {
        Ok(answer) => answer,
        Err(_) => ask().await?,
    };
    Ok(answer.text.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::tests::{block_on, cfg, fake_server};
    use serde_json::json;

    fn msg(id: i64, sender: &str, content: &str) -> Message {
        Message { id, sender: sender.into(), content: content.into(), in_context: true, created_at: 0, tools: vec![], images: vec![], thinking: String::new(), model: String::new() }
    }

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
        assert!(list(&home.join("memory")).is_empty() && !home.join("memory/MEMORY.md").exists(), "旧文件挪走了");
        assert!(home.join("backups/memory-shared/pets.md").exists());
        let _ = std::fs::remove_dir_all(&home);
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
        std::fs::remove_file(home.join("pets.md")).unwrap();
        assert!(!index(&home).contains("pets"));
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn summarizes_in_batches() {
        let h: Vec<Message> = (1..=10).map(|i| msg(i, "user", "x")).collect();
        assert!(due(&h, 5, 0).is_empty(), "挤出去 5 条，不够一批");
        assert_eq!(due(&h, 6, 0).len(), 6);
        assert!(due(&h, 8, 6).is_empty(), "前 6 条概括过了，新挤出的只有 2 条");
        assert_eq!(due(&h, 10, 4).iter().map(|m| m.id).collect::<Vec<_>>(), [5, 6, 7, 8, 9, 10]);
        assert!(due(&h, 0, 0).is_empty());
    }

    #[test]
    fn summary_round_trip() {
        let db = Db::memory().unwrap();
        let t = db.main_thread("2b").unwrap();
        for i in 0..5 {
            db.append(t, "user", &format!("第{i}件事，说得稍微长一点点")).unwrap();
            db.append(t, "assistant", "好。").unwrap();
        }
        let history = db.history(t).unwrap();
        let budget = 20;
        assert!(job(&db, t, &history, 10_000).unwrap().is_none(), "窗口装得下就不用概括");
        let first = job(&db, t, &history, budget).unwrap().expect("挤出去的够一批了");
        assert_eq!((first.summary.as_str(), first.messages[0].content.as_str()), ("", "第0件事，说得稍微长一点点"));
        apply(&db, &first, " 聊了几件事。 ").unwrap();
        assert_eq!(db.summary(t).unwrap().unwrap().1, "聊了几件事。");
        assert!(job(&db, t, &history, budget).unwrap().is_none(), "刚概括过，没有新的一批");
        // 模型什么都没给：沿用取任务时的那份摘要
        let later = Job { thread: t, summary: "聊了几件事。".into(), messages: first.messages.clone() };
        apply(&db, &later, "").unwrap();
        assert_eq!(db.summary(t).unwrap().unwrap().1, "聊了几件事。");
    }

    #[test]
    fn manual_compaction_keeps_the_last_few() {
        let db = Db::memory().unwrap();
        let t = db.main_thread("2b").unwrap();
        for i in 0..KEEP {
            db.append(t, "user", &format!("第{i}句")).unwrap();
        }
        assert!(compact_job(&db, t, &db.history(t).unwrap()).unwrap().is_none(), "只有最近几条，没什么可压的");
        db.append(t, "assistant", "好。").unwrap();
        db.append(t, "user", "再一句").unwrap();
        let history = db.history(t).unwrap();
        let job = compact_job(&db, t, &history).unwrap().unwrap();
        assert_eq!(job.messages.iter().map(|m| m.content.as_str()).collect::<Vec<_>>(), ["第0句", "第1句"]);
        apply(&db, &job, "聊了两句。").unwrap();
        // 压过之后，窗口从摘要之后开始；再压一次没有新的
        let upto = db.summary(t).unwrap().unwrap().0;
        assert_eq!(crate::context::live(&history, upto).len(), KEEP);
        assert!(compact_job(&db, t, &history).unwrap().is_none());
    }

    #[test]
    fn sends_old_summary_and_the_stretch() {
        let (url, rx) = fake_server(vec![vec![json!({"content": " 用户提到猫叫年糕。\n"})]], false);
        let mut hidden = msg(2, "assistant", "出戏的回复");
        hidden.in_context = false;
        let job = Job { thread: 1, summary: "之前聊过工作。".into(), messages: vec![msg(1, "user", "我的猫叫年糕"), hidden, msg(3, "assistant", "记下了。")] };
        assert_eq!(block_on(summarize(&cfg(&url), "2B", &job)).unwrap(), "用户提到猫叫年糕。");
        let sent = rx.recv().unwrap()["messages"][1]["content"].as_str().unwrap().to_string();
        assert!(sent.contains("之前聊过工作。") && sent.contains("User: 我的猫叫年糕") && sent.contains("2B: 记下了。"));
        assert!(!sent.contains("出戏的回复"), "标记为不进上下文的消息不拿去概括");
    }
}
