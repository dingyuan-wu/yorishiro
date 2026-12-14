//! 技能：数据目录下 `skills/<名字>/SKILL.md`，一份写给模型的做事说明。做法和格式参考 Claude 的 skill。
//!
//! - 索引（每个技能一行说明）每轮都带，角色觉得用得上时用 `skill` 工具打开。
//! - 用户在对话里以 `/名字` 开头，就是指定用这个技能：程序直接把说明放进上下文，不靠模型自己去开。
//!   仅最近一条用户消息激活正文。

use crate::context::window_start;
use crate::db::Message;
use serde::Serialize;
use std::path::{Path, PathBuf};

const FILE: &str = "SKILL.md";
/// 随应用带的技能，第一次启动时放进数据目录
const BUNDLED: &[(&str, &str)] = &[("role-replication", include_str!("../../../skills/role-replication/SKILL.md"))];

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Skill {
    pub name: String,
    pub description: String,
}

pub fn dir(home: &Path) -> PathBuf {
    home.join("skills")
}

fn valid(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `skills/` 目录还不存在时，把随应用带的技能放进去。之后用户删了改了都不再管。
pub fn seed(home: &Path) {
    if dir(home).exists() {
        return;
    }
    for (name, text) in BUNDLED {
        let d = dir(home).join(name);
        let _ = std::fs::create_dir_all(&d).and_then(|_| std::fs::write(d.join(FILE), text));
    }
}

/// 所有技能，按名字排序。名字就是目录名。
pub fn list(home: &Path) -> Vec<Skill> {
    let mut out: Vec<Skill> = std::fs::read_dir(dir(home))
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let text = std::fs::read_to_string(e.path().join(FILE)).ok()?;
            valid(&name).then(|| Skill { name, description: crate::memory::split(&text).0 })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// 给模型看的索引：每个技能一行。没有技能时是空串。
pub fn index(home: &Path) -> String {
    list(home).iter().map(|s| format!("- {} — {}", s.name, s.description)).collect::<Vec<_>>().join("\n")
}

/// 读一个技能的正文。报错是给模型看的。
pub fn read(home: &Path, name: &str) -> Result<String, String> {
    let text = valid(name).then(|| std::fs::read_to_string(dir(home).join(name).join(FILE)).ok()).flatten();
    match text {
        Some(text) => Ok(crate::memory::split(&text).1.trim().to_string()),
        None => {
            let index = index(home);
            Err(format!(
                "there is no skill named `{name}`. {}",
                if index.is_empty() { "No skills are installed.".into() } else { format!("Available:\n{index}") }
            ))
        }
    }
}

/// 用户这句话有没有指定技能：以 `/名字` 开头，后面是空白或结束。
pub fn invoked(text: &str) -> Option<&str> {
    let name = text.strip_prefix('/')?.split(char::is_whitespace).next()?;
    valid(name).then_some(name)
}

/// 仅显式调用的这一轮加载正文，避免后续无关任务继承旧指令。
pub fn active(home: &Path, history: &[Message], budget: usize) -> Vec<(String, String)> {
    history[window_start(history, budget)..]
        .iter()
        .rev()
        .find(|m| m.in_context && m.sender == "user")
        .and_then(|m| invoked(&m.content))
        .and_then(|name| read(home, name).ok().map(|body| (name.to_owned(), body)))
        .into_iter()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(id: i64, sender: &str, content: &str) -> Message {
        Message {
            id,
            sender: sender.into(),
            content: content.into(),
            in_context: true,
            created_at: 0,
            tools: vec![],
            images: vec![],
            thinking: String::new(),
            model: String::new(),
            steps: String::new(),
            channel: "role".into(),
        }
    }

    #[test]
    fn seeds_lists_reads_and_tracks_invocations() {
        let home = std::env::temp_dir().join(format!("yori-skill-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        assert!(list(&home).is_empty() && index(&home).is_empty());
        assert!(read(&home, "x").unwrap_err().contains("No skills are installed"));

        seed(&home);
        assert_eq!(list(&home)[0].name, "role-replication");
        assert!(index(&home).starts_with("- role-replication — Build the persona files"));
        let body = read(&home, "role-replication").unwrap();
        assert!(body.starts_with("# 角色还原"), "正文不带开头的元数据");

        // 用户自己加的；删掉自带的之后不会再被放回来
        std::fs::create_dir_all(dir(&home).join("weekly")).unwrap();
        std::fs::write(dir(&home).join("weekly/SKILL.md"), "---\nname: weekly\ndescription: Write the weekly report\n---\n\n先列提纲。").unwrap();
        std::fs::remove_dir_all(dir(&home).join("role-replication")).unwrap();
        seed(&home);
        assert_eq!(index(&home), "- weekly — Write the weekly report");
        assert!(read(&home, "../config").is_err() && read(&home, "nope").unwrap_err().contains("Available:\n- weekly"));

        assert_eq!(invoked("/weekly 这周的"), Some("weekly"));
        assert_eq!(invoked("/weekly"), Some("weekly"));
        assert_eq!((invoked("帮我 /weekly"), invoked("/Users/a/b"), invoked("/ x"), invoked("/")), (None, None, None, None));

        let history = [msg(1, "user", "/weekly 写一下"), msg(2, "assistant", "/weekly 不算"), msg(3, "user", "/nope 没有这个"), msg(4, "user", "/weekly 再来")];
        assert_eq!(active(&home, &history, 10_000), [("weekly".to_string(), "先列提纲。".to_string())]);
        assert!(active(&home, &history[..3], 10_000).is_empty());
        assert!(active(&home, &history[1..3], 10_000).is_empty());
        std::fs::remove_dir_all(&home).unwrap();
    }
}
