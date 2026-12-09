//! 她自己的日子：每天一份「今天」，一份跨天的状态（心情、惦记的事、重要的日子），
//! 以及把聊过的话整理进长期记忆。都放在数据目录的 `life/<角色>/` 下，用户可以直接看、直接改。
//!
//! 这些都由后台模型在对话之外写，不靠角色自己想起来调工具：本机模型几乎不会主动记。

use crate::config::Config;
use crate::context::ChatMessage;
use crate::db::Message;
use crate::{llm, memory, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

const STATE_FILE: &str = "state.json";
/// 一次整理最多读这么多条消息，多的下次再整理
pub const DIGEST_BATCH: usize = 60;
/// 每条消息最多带这么多字进整理
const MAX_MESSAGE_CHARS: usize = 600;
const MAX_ON_MIND: usize = 5;

pub fn dir(home: &Path, role: &str) -> PathBuf {
    home.join("life").join(role)
}

/// 一个每年都要记得的日子
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Date {
    /// MM-DD
    pub date: String,
    pub what: String,
}

/// 跨天延续的状态
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// 最近的心情和原因，一句话
    pub mood: String,
    /// 惦记着、还没有结果的事
    pub on_mind: Vec<String>,
    pub dates: Vec<Date>,
}

pub fn state(home: &Path, role: &str) -> State {
    std::fs::read_to_string(dir(home, role).join(STATE_FILE)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn save_state(home: &Path, role: &str, state: &State) -> Result<()> {
    let d = dir(home, role);
    std::fs::create_dir_all(&d)?;
    std::fs::write(d.join(STATE_FILE), serde_json::to_string_pretty(state)?)?;
    Ok(())
}

/// 她这一天（`date` 是 YYYY-MM-DD）的安排，没写过是空串
pub fn day(home: &Path, role: &str, date: &str) -> String {
    std::fs::read_to_string(dir(home, role).join(format!("{date}.md"))).unwrap_or_default().trim().to_string()
}

/// 今天是哪些要记得的日子（`date` 是 YYYY-MM-DD）
pub fn dates_on(state: &State, date: &str) -> Vec<String> {
    let md = date.get(5..10).unwrap_or_default();
    state.dates.iter().filter(|d| d.date == md).map(|d| d.what.clone()).collect()
}

/// 带进每一轮上下文末尾的那段：她今天的日子、心情、惦记的事。什么都没有就是空串
pub fn note(home: &Path, role: &str, date: &str) -> String {
    let (today, s) = (day(home, role, date), state(home, role));
    let mut parts = vec![];
    if !today.is_empty() {
        parts.push(format!(
            "Your own day today, as it goes (the part before the current time has happened, the rest is only a plan; it is your life, not something to report):\n{today}"
        ));
    }
    if !s.mood.is_empty() {
        parts.push(format!("Your mood lately: {}", s.mood));
    }
    if !s.on_mind.is_empty() {
        parts.push(format!("On your mind, still unresolved: {}", s.on_mind.join("; ")));
    }
    let special = dates_on(&s, date);
    if !special.is_empty() {
        parts.push(format!("Today is a special day: {}", special.join("; ")));
    }
    if parts.is_empty() {
        return String::new();
    }
    format!("({}\nLet this colour what you say only where it fits naturally; do not recite it.)", parts.join("\n"))
}

/// 模型的回答里第一个 `{` 到最后一个 `}`：有的模型会在 JSON 外面包一层 ``` 或者加几句话
fn json_in(answer: &str) -> Result<Value> {
    let (Some(a), Some(b)) = (answer.find('{'), answer.rfind('}')) else { return Err(Error::Msg(format!("没有 JSON：{}", answer.chars().take(200).collect::<String>()))) };
    Ok(serde_json::from_str(&answer[a..=b])?)
}

async fn ask(cfg: &Config, system: &str, prompt: String) -> Result<String> {
    let chat = [ChatMessage::new("system", system), ChatMessage::new("user", prompt)];
    Ok(llm::stream(cfg, &chat, &[], std::future::pending(), |_| {}).await?.text)
}

fn digest_prompt(name: &str, profile: &str, memories: &[memory::Entry], state: &State, messages: &[Message]) -> String {
    let mut p = format!(
        "You maintain the long-term memory of a character named {name} about the user she talks to, and her ongoing state.\n\n\
         ## The user's own profile (she always has it; never copy it into memory, and follow what it asks)\n{}\n\n## Her memory files now\n",
        if profile.trim().is_empty() { "(empty)" } else { profile.trim() }
    );
    if memories.is_empty() {
        p.push_str("(none yet)\n");
    }
    for m in memories {
        p.push_str(&format!("### {} — {}\n{}\n\n", m.name, m.description, m.content));
    }
    p.push_str(&format!("\n## Her state now\n{}\n\n## New stretch of the chat\n", serde_json::to_string(state).unwrap_or_default()));
    for m in messages.iter().filter(|m| m.in_context) {
        let text: String = m.content.chars().take(MAX_MESSAGE_CHARS).collect();
        p.push_str(&format!("[{}] {}: {}\n", crate::schedule::format_local(m.created_at), if m.sender == "user" { "User" } else { name }, text));
    }
    p.push_str(&format!(
        "\n## Task\nUpdate the memory and the state from the new stretch. Output one JSON object and nothing else:\n\
{{\"memories\": [{{\"name\": \"topic-name\", \"description\": \"one English line saying what the file is about\", \"content\": \"the whole new content of the file\"}}],\n \
\"mood\": \"her mood now and why, one short sentence\",\n \"on_mind\": [\"things still unresolved that she would follow up on\"],\n \
\"dates\": [{{\"date\": \"MM-DD\", \"what\": \"what the day is\"}}]}}\n\n\
Memory rules:\n\
- Keep only lasting things worth knowing weeks later: facts about the user (work, people, places, health, pets), preferences and dislikes, how the user wants to be treated, \
nicknames between them, promises and plans, things they did together that matter to the relationship. Skip small talk and anything only about this moment.\n\
- List only files that are new or changed, each with its full new content (merge with what the file already says; drop what the chat shows is no longer true). \
Use an existing file's name to update it. Names: lowercase letters, digits and hyphens. One topic per file, under 1500 characters. Content in Chinese, call the user 用户.\n\
- An empty list is fine when nothing lasting came up.\n\
State rules:\n\
- mood: how {name} feels now after this stretch, in English.\n\
- on_mind: the full new list, at most {MAX_ON_MIND}, in English. Keep open items from before unless the chat resolved them; add things the user said are coming up \
(an interview, a trip, being unwell) that she would ask about later.\n\
- dates: only yearly dates newly learned (birthdays, anniversaries); an empty list otherwise."
    ));
    p
}

/// 应用整理的结果：写记忆文件、更新状态。返回写了几个记忆文件
fn apply_digest(home: &Path, role: &str, answer: &str) -> Result<usize> {
    let v = json_in(answer)?;
    let mdir = memory::dir(home, role);
    let mut written = 0;
    for m in v["memories"].as_array().into_iter().flatten() {
        let s = |k: &str| m[k].as_str().unwrap_or_default().to_string();
        // 名字不合法、太长这类问题跳过这一个，不连累别的
        if memory::write(&mdir, &s("name"), &s("description"), &s("content")).is_ok() {
            written += 1;
        }
    }
    let mut state = state(home, role);
    if let Some(mood) = v["mood"].as_str().filter(|m| !m.trim().is_empty()) {
        state.mood = mood.trim().to_string();
    }
    if let Some(list) = v["on_mind"].as_array() {
        state.on_mind = list.iter().filter_map(|x| x.as_str()).map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).take(MAX_ON_MIND).collect();
    }
    for d in v["dates"].as_array().into_iter().flatten() {
        let (date, what) = (d["date"].as_str().unwrap_or_default(), d["what"].as_str().unwrap_or_default().trim());
        let valid = date.len() == 5 && date.as_bytes()[2] == b'-' && date.chars().filter(|c| c.is_ascii_digit()).count() == 4;
        if valid && !what.is_empty() && !state.dates.iter().any(|x| x.date == date && x.what == what) {
            state.dates.push(Date { date: date.into(), what: what.into() });
        }
    }
    save_state(home, role, &state)?;
    Ok(written)
}

/// 把 `messages`（还没整理过的一段对话）整理进记忆和状态。返回写了几个记忆文件
pub async fn digest(cfg: &Config, home: &Path, role: &str, name: &str, messages: &[Message]) -> Result<usize> {
    let prompt = digest_prompt(name, &crate::context::user_profile(home), &memory::list(&memory::dir(home, role)), &state(home, role), messages);
    let answer = ask(cfg, "You keep a character's long-term memory. You output only JSON.", prompt).await?;
    apply_digest(home, role, &answer)
}

/// 资料不多的时候，告诉模型她是谁只要这一段：人设开头若干字
const PERSONA_CHARS: usize = 6000;

/// 写她 `date`（YYYY-MM-DD）这一天的日子，顺带让心情回到平常一些（睡了一觉）。`now` 是带星期的当前时间
#[allow(clippy::too_many_arguments)]
pub async fn plan_day(cfg: &Config, home: &Path, role: &str, name: &str, persona: &str, profile: &str, summary: &str, date: &str, now: &str) -> Result<String> {
    let prev = std::fs::read_dir(dir(home, role))
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|f| f.ends_with(".md") && f.as_str() < format!("{date}.md").as_str())
        .max()
        .map(|f| day(home, role, f.trim_end_matches(".md")))
        .unwrap_or_default();
    let s = state(home, role);
    let persona: String = persona.chars().take(PERSONA_CHARS).collect();
    let prompt = format!(
        "## Who {name} is\n{persona}\n\n## The user\n{profile}\n\n## Their recent conversations, summarised\n{}\n\n## Her state\nmood: {}\non her mind: {}\nspecial today: {}\n\n## Her previous day\n{}\n\n\
## Task\nIt is {now}. Write {name}'s own day today. She lives an ordinary life in the same modern world as the user, with her own personality: \
reading, cooking, going out, errands, hobbies that suit her, waiting for the user to finish work. Nothing from her original story's world, no plot, no other characters from it. \
Keep it consistent with her previous day and with what is going on between them; small things, not dramatic events. Fit it around the user's routine.\n\
Output one JSON object and nothing else:\n{{\"day\": \"3 to 5 lines, one per part of the day, like `上午：…`, in Chinese, ending with one line `惦记着：…` about what she is thinking about today\", \
\"mood\": \"her mood this morning after a night's sleep, one short English sentence\"}}",
        if summary.trim().is_empty() { "(nothing yet)" } else { summary.trim() },
        if s.mood.is_empty() { "(normal)" } else { &s.mood },
        if s.on_mind.is_empty() { "(nothing)".to_string() } else { s.on_mind.join("; ") },
        { let d = dates_on(&s, date); if d.is_empty() { "(nothing)".to_string() } else { d.join("; ") } },
        if prev.is_empty() { "(not written)" } else { &prev },
    );
    let v = json_in(&ask(cfg, "You write a character's daily life. You output only JSON.", prompt).await?)?;
    let today = v["day"].as_str().map(str::trim).filter(|d| !d.is_empty()).ok_or_else(|| Error::Msg("没写出今天".into()))?.to_string();
    let d = dir(home, role);
    std::fs::create_dir_all(&d)?;
    std::fs::write(d.join(format!("{date}.md")), format!("{today}\n"))?;
    if let Some(mood) = v["mood"].as_str().filter(|m| !m.trim().is_empty()) {
        save_state(home, role, &State { mood: mood.trim().into(), ..s })?;
    }
    Ok(today)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_writes_memories_and_state() {
        let home = std::env::temp_dir().join(format!("yori-life-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let answer = "好的\n```json\n{\"memories\": [{\"name\": \"pets\", \"description\": \"The user's cat\", \"content\": \"橘猫年糕。\"}, {\"name\": \"../bad\", \"description\": \"x\", \"content\": \"y\"}],\
 \"mood\": \"Happy he came back early.\", \"on_mind\": [\"his interview on Friday\"], \"dates\": [{\"date\": \"06-01\", \"what\": \"示例纪念日\"}, {\"date\": \"6-1\", \"what\": \"bad\"}]}\n```";
        assert_eq!(apply_digest(&home, "2b", answer).unwrap(), 1, "不合法的名字跳过");
        assert_eq!(memory::read(&memory::dir(&home, "2b"), "pets").unwrap(), "橘猫年糕。");
        let s = state(&home, "2b");
        assert_eq!((s.mood.as_str(), s.on_mind.len(), s.dates.len()), ("Happy he came back early.", 1, 1));
        // 同一个日子不重复记；没给心情时保留旧的
        apply_digest(&home, "2b", r#"{"memories": [], "on_mind": [], "dates": [{"date": "06-01", "what": "示例纪念日"}]}"#).unwrap();
        let s = state(&home, "2b");
        assert_eq!((s.mood.as_str(), s.on_mind.len(), s.dates.len()), ("Happy he came back early.", 0, 1));
        assert_eq!(dates_on(&s, "2027-06-01"), ["示例纪念日"]);
        assert!(note(&home, "2b", "2027-06-01").contains("special day"));
        assert!(apply_digest(&home, "2b", "不是 JSON").is_err());
        let _ = std::fs::remove_dir_all(&home);
    }
}
