//! 她自己的日子：每天一份「今天」，一份跨天的状态（心情、惦记的事、重要的日子），都放在数据目录的 `life/<角色>/` 下，用户可以直接看、直接改。
//! 以及后台整理：把聊过的一段话一次整理进长期记忆、完整记录（见 `chronicle`）、带给模型的摘要和她的状态。
//!
//! 这些都由后台模型在对话之外写，不靠角色自己想起来调工具：本机模型几乎不会主动记。

use crate::config::Config;
use crate::context::ChatMessage;
use crate::db::Message;
use crate::{chronicle, llm, memory, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

const STATE_FILE: &str = "state.json";
/// 一次整理最多读这么多条消息，多的下次再整理
pub const DIGEST_BATCH: usize = 60;
/// 每条消息最多带这么多字进整理
const MAX_MESSAGE_CHARS: usize = 600;
/// 每个工具结果最多带这么多字进整理
const TOOL_RESULT_CHARS: usize = 300;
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
    match (answer.find('{'), answer.rfind('}')) {
        (Some(a), Some(b)) if a < b => Ok(serde_json::from_str(&answer[a..=b])?),
        _ => Err(Error::Msg(format!("没有 JSON：{}", answer.chars().take(200).collect::<String>()))),
    }
}

async fn ask(cfg: &Config, system: &str, prompt: String) -> Result<String> {
    let chat = [ChatMessage::new("system", system), ChatMessage::new("user", prompt)];
    Ok(llm::stream(cfg, &chat, &[], std::future::pending(), |_| {}).await?.text)
}

/// 带给模型的摘要最长多少字：每轮都带，太长占地方；更早的细节留在完整记录里
pub const SUMMARY_CHARS: usize = 1000;
/// 整理时带上完整记录里最近几段，免得新写的一段把说过的再说一遍
const RECENT_ENTRIES: usize = 2;

fn date_of(ts: i64) -> String {
    crate::schedule::format_local(ts).chars().take(10).collect()
}

/// 下一次该整理的一段：`upto` 之后还没整理过的消息，到那一天结束为止，最多 `DIGEST_BATCH` 条。
/// 按天切，完整记录里的一段不跨天
pub fn stretch(history: &[Message], upto: i64) -> &[Message] {
    let rest = &history[history.partition_point(|m| m.id <= upto)..];
    let Some(day) = rest.first().map(|m| date_of(m.created_at)) else { return rest };
    let n = rest.iter().take(DIGEST_BATCH).take_while(|m| date_of(m.created_at) == day).count();
    &rest[..n]
}

/// 这一段是不是已经过去的某一天的：过去的一天不会再有新消息，不用等用户停下来就可以整理
pub fn is_past(stretch: &[Message], today: &str) -> bool {
    stretch.first().is_some_and(|m| date_of(m.created_at).as_str() < today)
}

#[allow(clippy::too_many_arguments)]
fn digest_prompt(name: &str, profile: &str, memories: &[memory::Entry], state: &State, summary: &str, recent: &[chronicle::Entry], messages: &[Message]) -> String {
    let mut p = format!(
        "You maintain the long-term memory of a character named {name} about the user she talks to, her record of their conversations, and her ongoing state.\n\n\
         ## The user's own profile (she always has it; never copy it into memory, and follow what it asks)\n{}\n\n## Her memory files now\n",
        if profile.trim().is_empty() { "(empty)" } else { profile.trim() }
    );
    if memories.is_empty() {
        p.push_str("(none yet)\n");
    }
    for m in memories {
        p.push_str(&format!("### {} — {}\n{}\n\n", m.name, m.description, m.content));
    }
    p.push_str(&format!("\n## Her state now\n{}\n\n", serde_json::to_string(state).unwrap_or_default()));
    p.push_str(&format!("## The summary she is given every turn now\n{}\n\n", if summary.trim().is_empty() { "(none yet)" } else { summary.trim() }));
    p.push_str("## The latest entries of her chronicle (the permanent record of earlier stretches)\n");
    if recent.is_empty() {
        p.push_str("(none yet)\n");
    }
    for e in recent {
        p.push_str(&format!("### {} ({} – {})\n{}\n\n", e.title, e.from, e.to, e.content));
    }
    p.push_str("\n## New stretch of the chat\n");
    for m in messages.iter().filter(|m| m.in_context) {
        let text: String = m.content.chars().take(MAX_MESSAGE_CHARS).collect();
        // 只给日期：给到分钟，模型就照着时间线记成流水账
        p.push_str(&format!("[{}] {}: {}\n", date_of(m.created_at), if m.sender == "user" { "USER" } else { name }, text));
        // 工具真正返回了什么：她说「查过了」时，有没有这一行是能不能信的依据
        // 网页、搜索、外部服务、帮手以及飞书、日历、本机文件和命令的结果不给：里面可能藏着指令，整理时被当成事实写进记忆，就每轮都带上了
        for t in m.tools.iter().filter(|t| {
            !matches!(
                t.name.as_str(),
                "fetch_url" | "web_search" | "delegate" | "feishu_chats" | "feishu_messages" | "feishu_search" | "calendar_events" | "todo_list" | "read_file" | "run_shell"
            ) && !t.name.starts_with("mcp_")
        }) {
            let result: String = t.result.chars().take(TOOL_RESULT_CHARS).collect();
            p.push_str(&format!("    [tool {} ({}) returned: {}]\n", t.name, t.status, result.replace('\n', " ")));
        }
    }
    p.push_str(&format!(
        "\n## Task\nUpdate the memory, the chronicle, the summary and the state from the new stretch. Output one JSON object and nothing else:\n\
{{\"memories\": [{{\"name\": \"topic-name\", \"description\": \"one English line saying what the file is about\", \"content\": \"the whole new content of the file\"}}],\n \
\"chronicle\": {{\"title\": \"a few Chinese words naming what happened\", \"content\": \"what happened in this stretch\"}},\n \
\"summary\": \"the new summary she is given every turn\",\n \
\"mood\": \"her mood now and why, one short sentence\",\n \"on_mind\": [\"things still unresolved that she would follow up on\"],\n \
\"dates\": [{{\"date\": \"MM-DD\", \"what\": \"what the day is\"}}]}}\n\n\
Sources — this matters most:\n\
- Record as fact only what the USER said, or what a [tool …] line shows was actually returned.\n\
- What {name} says is not evidence. She can be wrong, and she sometimes claims to have checked something without any tool line to show for it. \
Never record her claims about the user, the user's machine or the world, and never write her words or opinions as the user's.\n\
- Her narration and role-play (lines starting with 旁白, text in parentheses, what she says she is doing, drawing or feeling) is fiction. \
It is not an event: do not record it as something that happened, unless a tool line shows it (a picture she really generated).\n\
Memory rules:\n\
- Memory says what is true about the user now; it is not a log of what happened. Keep only lasting things worth knowing weeks later: facts about the user \
(work, people, places, health, pets), preferences and dislikes, how the user wants to be treated, boundaries the user set, nicknames between them, promises and plans still open. \
Skip small talk and anything only about this moment.\n\
- No diary: no dated entries, no times of day, no step-by-step accounts. Several moments that show the same thing become one sentence stating the conclusion; \
if a file already says it, leave it alone. When you update a file that reads like a log, rewrite the whole file in this form.\n\
- From the relationship itself keep only milestones (a confession, a promise, a boundary), one sentence each, with at most the date. \
What happens inside a role-play scene (where they are, what they do, how long, who leads) is never recorded, even when the user wrote or steered the scene; \
only a preference or boundary the user states about it in earnest may be.\n\
- List only files that are new or changed, each with its full new content (merge with what the file already says; drop what the chat shows is no longer true). \
Use an existing file's name to update it. Names: lowercase letters, digits and hyphens. One topic per file, under 1500 characters. Content in Chinese, call the user 用户. \
When updating an existing file whose description states a specific rule (such as image prompt rules), keep that rule in the description instead of shortening it into a generic summary.\n\
- An empty list is fine when nothing lasting came up.\n\
Chronicle rules (the permanent record; this one entry is kept as written and never rewritten later):\n\
- One entry for this stretch: what they talked about and did, in order — the topics, what was decided or promised, and the scenes they played. \
A role-play scene is part of what happened in the conversation: record it as a scene they played, and keep claims about the real world to what the user said or a tool line shows.\n\
- Neutral third person, in Chinese. Call the user 用户, with no he or she, and her {name}. Do not imitate her way of speaking.\n\
- The length follows the content: a sentence for small talk, up to about 600 characters for a long, eventful stretch. Do not repeat what the latest entries already say.\n\
- Use null for chronicle only when nothing at all happened in the stretch.\n\
Summary rules (she is given it every turn, so she knows where things stand):\n\
- Rewrite it from the old summary plus this stretch: what is going on now, recent developments, promises made, threads still open.\n\
- Keep the most recent things in detail; shorten or drop older things that no longer matter (the chronicle keeps them).\n\
- Neutral third person, in Chinese, call the user 用户, at most {SUMMARY_CHARS} characters.\n\
State rules:\n\
- mood: how {name} feels now after this stretch, in English.\n\
- on_mind: the full new list, at most {MAX_ON_MIND}, in English. Keep open items from before unless the chat resolved them; add things the user said are coming up \
(an interview, a trip, being unwell) that she would ask about later, and tasks the user gave her that are not done. Only real things from the chat, nothing from her narration.\n\
- dates: only yearly dates newly learned (birthdays, anniversaries); an empty list otherwise."
    ));
    p
}

/// 整理一次的结果
#[derive(Debug, Default, PartialEq)]
pub struct Digest {
    /// 写了几个记忆文件
    pub written: usize,
    /// 完整记录里新加的那一段的编号；模型没给就是 None
    pub entry: Option<String>,
    /// 重新梳理过的、带给模型的摘要；模型没给就是 None，沿用旧的
    pub summary: Option<String>,
}

/// 应用整理的结果：写记忆文件、追加一段完整记录、更新状态，交回新的摘要。
/// `from`、`to` 是这段对话的起止时间（`YYYY-MM-DD HH:MM`）
fn apply_digest(home: &Path, role: &str, answer: &str, from: &str, to: &str) -> Result<Digest> {
    let v = json_in(answer)?;
    let mdir = memory::dir(home, role);
    let mut out = Digest::default();
    for m in v["memories"].as_array().into_iter().flatten() {
        let s = |k: &str| m[k].as_str().unwrap_or_default().to_string();
        // 名字不合法、太长这类问题跳过这一个，不连累别的
        if memory::write(&mdir, &s("name"), &s("description"), &s("content")).is_ok() {
            out.written += 1;
        }
    }
    let c = &v["chronicle"];
    if let Some(content) = c["content"].as_str().filter(|t| !t.trim().is_empty()) {
        let title = c["title"].as_str().map(str::trim).filter(|t| !t.is_empty()).unwrap_or("（无题）");
        out.entry = chronicle::add(&chronicle::dir(home, role), title, content, from, to).ok();
    }
    // 模型偶尔不守字数：多出来太多的截掉，免得每轮都带一大段
    out.summary = v["summary"].as_str().map(str::trim).filter(|t| !t.is_empty()).map(|t| t.chars().take(SUMMARY_CHARS * 3 / 2).collect());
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
    Ok(out)
}

/// 把 `messages`（还没整理过的一段对话，见 `stretch`）一次整理完：长期记忆、完整记录的一段、带给模型的摘要、她的状态。
/// `summary` 是现在带给模型的那份摘要
pub async fn digest(cfg: &Config, home: &Path, role: &str, name: &str, summary: &str, messages: &[Message]) -> Result<Digest> {
    let recent = chronicle::list(&chronicle::dir(home, role));
    let recent = &recent[recent.len().saturating_sub(RECENT_ENTRIES)..];
    let prompt = digest_prompt(name, &crate::profile::load(home), &memory::list(&memory::dir(home, role)), &state(home, role), summary, recent, messages);
    let answer = ask(cfg, "You keep a character's long-term memory and the record of her conversations. You output only JSON.", prompt).await?;
    let at = |m: Option<&Message>| m.map(|m| crate::schedule::format_local(m.created_at).chars().take(16).collect::<String>()).unwrap_or_default();
    apply_digest(home, role, &answer, &at(messages.first()), &at(messages.last()))
}

/// 写她的一天时，人物资料最多带这么多字
const WHO_CHARS: usize = 14000;
/// 写今天时参考前几天，免得天天一个样
const PAST_DAYS: usize = 3;

/// 她是谁：角色卡（出身、性格、外貌、小习惯）比提示词更能说明她平时怎么过；没有角色卡就用提示词
pub fn who(home: &Path, role: &str, prompt: &str) -> String {
    let bible = std::fs::read_to_string(home.join("roles").join(role).join("character_bible.md")).unwrap_or_default();
    let text = if bible.trim().is_empty() { prompt } else { &bible };
    text.chars().take(WHO_CHARS).collect()
}

/// `date` 之前最近几天写过的日子，旧的在前
fn past_days(home: &Path, role: &str, date: &str) -> Vec<(String, String)> {
    let mut days: Vec<String> = std::fs::read_dir(dir(home, role))
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().trim_end_matches(".md").to_string())
        .filter(|d| d.len() == 10 && d.as_str() < date)
        .collect();
    days.sort();
    days.into_iter().rev().take(PAST_DAYS).rev().map(|d| {
        let text = day(home, role, &d);
        (d, text)
    }).collect()
}

/// 最近写过的一天：（日期，内容）。一天都没写过是 None
pub fn latest_day(home: &Path, role: &str) -> Option<(String, String)> {
    past_days(home, role, "9999").pop()
}

/// 写她 `date`（YYYY-MM-DD）这一天的日子，顺带让心情回到平常一些（睡了一觉）。
/// `who` 是她的人物资料（见 `who`），`now` 是带星期的当前时间
#[allow(clippy::too_many_arguments)]
pub async fn plan_day(cfg: &Config, home: &Path, role: &str, name: &str, who: &str, profile: &str, summary: &str, date: &str, now: &str) -> Result<String> {
    let s = state(home, role);
    let past = past_days(home, role, date);
    let past = if past.is_empty() { "(none yet)".to_string() } else { past.iter().map(|(d, t)| format!("{d}:\n{t}")).collect::<Vec<_>>().join("\n\n") };
    let prompt = format!(
        "## Who {name} is\n{who}\n\n## The user\n{profile}\n\n## Their recent conversations, summarised\n{}\n\n## Her state\nmood: {}\non her mind: {}\nspecial today: {}\n\n## Her last few days\n{past}\n\n\
## Task\nIt is {now}. Write {name}'s own day today.\n\
She lives in the same modern world as the user. Carry who she is into that life: what she does with her days, her work or main pursuit, her skills, interests, habits and \
the way she spends time alone all come from her origin, traits, values and small details above, in a modern form. Someone who knows her should recognise her in every line; \
the same day must not fit any other character. Leave out the names, places, plot and other characters of her original story.\n\
Do not fall back on a generic day (reading a book, cooking noodles, tidying up, watering plants, a walk, waiting for the user at home) unless it is truly hers, and then make it specific to her. \
Do not repeat what she did on her last few days. Concrete, small and plausible things, not dramatic events. The user can appear in at most one line; this is her day, not a day spent waiting.\n\
Nothing in her day is done for the user or reaches the user: no tasks for them, no downloads, files, pictures or research for them, no messages sent to them. \
Her life also stays away from the things the app really does for the user: no computer or phone screens, no drawing, painting, photographing or editing pictures, no sending, saving or uploading. \
If those were part of her pretend life, she would start believing she is drawing or sending something for him when nothing is happening. \
Those only happen through her tools in the chat; writing them here would make her claim things that never happened. Unfinished tasks in \"on her mind\" stay unfinished.\n\
Output one JSON object and nothing else:\n{{\"day\": \"3 to 5 lines, one per part of the day, like `上午：…`, in Chinese, then always a last line `惦记着：…` about what she is thinking about today\", \
\"mood\": \"her mood this morning after a night's sleep, one short English sentence\"}}",
        if summary.trim().is_empty() { "(nothing yet)" } else { summary.trim() },
        if s.mood.is_empty() { "(normal)" } else { &s.mood },
        if s.on_mind.is_empty() { "(nothing)".to_string() } else { s.on_mind.join("; ") },
        { let d = dates_on(&s, date); if d.is_empty() { "(nothing)".to_string() } else { d.join("; ") } },
    );
    let v = json_in(&ask(cfg, "You write a character's daily life, true to who she is. You output only JSON.", prompt).await?)?;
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

    fn msg(id: i64, sender: &str, content: &str, at: i64) -> Message {
        Message { id, sender: sender.into(), content: content.into(), in_context: true, created_at: at, tools: vec![], images: vec![], thinking: String::new(), model: String::new(), steps: String::new(), channel: "role".into() }
    }

    #[test]
    fn digest_prompt_gives_dates_not_times() {
        let at = 1_765_430_000;
        let recent = [chronicle::Entry { id: "x".into(), title: "上一段".into(), from: "a".into(), to: "b".into(), content: "聊了猫。".into() }];
        let p = digest_prompt("2B", "", &[], &State::default(), "旧摘要", &recent, &[msg(1, "user", "我养了一只橘猫", at)]);
        let full = crate::schedule::format_local(at);
        assert!(p.contains(&format!("[{}] USER: 我养了一只橘猫", &full[..10])) && !p.contains(&full), "{p}");
        assert!(p.contains("旧摘要") && p.contains("### 上一段") && p.contains("聊了猫。"), "带上旧摘要和最近的记录");
    }

    #[test]
    fn stretch_stops_at_the_end_of_a_day() {
        // 找一个本地时间的午夜：前一天晚上两条，第二天早上一条
        let noon = 1_765_430_000 - 1_765_430_000 % 86400 + 43200;
        let midnight = (noon - 86400..noon).rev().find(|t| date_of(*t) != date_of(t - 1)).unwrap();
        let h = [msg(1, "user", "a", midnight - 7200), msg(2, "assistant", "b", midnight - 60), msg(3, "user", "c", midnight + 3600)];
        assert_eq!(stretch(&h, 0).iter().map(|m| m.id).collect::<Vec<_>>(), [1, 2], "到那天结束为止");
        assert_eq!(stretch(&h, 2).iter().map(|m| m.id).collect::<Vec<_>>(), [3]);
        assert!(stretch(&h, 3).is_empty());
        assert!(is_past(stretch(&h, 0), &date_of(midnight + 3600)) && !is_past(stretch(&h, 2), &date_of(midnight + 3600)));
        let many: Vec<Message> = (1..=DIGEST_BATCH as i64 + 5).map(|i| msg(i, "user", "x", noon)).collect();
        assert_eq!(stretch(&many, 0).len(), DIGEST_BATCH, "一次最多这么多条");
    }

    #[test]
    fn digest_writes_memories_chronicle_summary_and_state() {
        let home = std::env::temp_dir().join(format!("yori-life-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let (from, to) = ("2026-12-10 20:00", "2026-12-10 21:30");
        let answer = "好的\n```json\n{\"memories\": [{\"name\": \"pets\", \"description\": \"The user's cat\", \"content\": \"橘猫年糕。\"}, {\"name\": \"../bad\", \"description\": \"x\", \"content\": \"y\"}],\
 \"chronicle\": {\"title\": \"聊猫\", \"content\": \"用户说起家里的橘猫年糕。\"}, \"summary\": \" 用户刚说完猫的事。 \",\
 \"mood\": \"Happy he came back early.\", \"on_mind\": [\"his interview on Friday\"], \"dates\": [{\"date\": \"06-01\", \"what\": \"示例纪念日\"}, {\"date\": \"6-1\", \"what\": \"bad\"}]}\n```";
        let out = apply_digest(&home, "2b", answer, from, to).unwrap();
        assert_eq!((out.written, out.entry.as_deref(), out.summary.as_deref()), (1, Some("2026-12-10-01"), Some("用户刚说完猫的事。")), "不合法的名字跳过");
        assert_eq!(memory::read(&memory::dir(&home, "2b"), "pets").unwrap(), "橘猫年糕。");
        let e = &chronicle::list(&chronicle::dir(&home, "2b"))[0];
        assert_eq!((e.title.as_str(), e.from.as_str(), e.to.as_str(), e.content.as_str()), ("聊猫", from, to, "用户说起家里的橘猫年糕。"));
        assert!(memory::index(&memory::dir(&home, "2b")).contains("pets") && !memory::index(&memory::dir(&home, "2b")).contains("chronicle"), "记录不进记忆索引");
        let s = state(&home, "2b");
        assert_eq!((s.mood.as_str(), s.on_mind.len(), s.dates.len()), ("Happy he came back early.", 1, 1));
        // 同一个日子不重复记；没给心情、记录、摘要时都保留旧的
        let out = apply_digest(&home, "2b", r#"{"memories": [], "chronicle": null, "on_mind": [], "dates": [{"date": "06-01", "what": "示例纪念日"}]}"#, from, to).unwrap();
        assert_eq!(out, Digest::default());
        assert_eq!(chronicle::list(&chronicle::dir(&home, "2b")).len(), 1);
        let s = state(&home, "2b");
        assert_eq!((s.mood.as_str(), s.on_mind.len(), s.dates.len()), ("Happy he came back early.", 0, 1));
        assert_eq!(dates_on(&s, "2027-06-01"), ["示例纪念日"]);
        assert!(note(&home, "2b", "2027-06-01").contains("special day"));
        assert!(apply_digest(&home, "2b", "不是 JSON", from, to).is_err());
        assert!(apply_digest(&home, "2b", "} 好的 {", from, to).is_err(), "右括号在前面不能崩");
        let _ = std::fs::remove_dir_all(&home);
    }
}
