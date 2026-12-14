//! 猜用户下一句想说什么，显示在输入框里当提示；用户按一下就填进去。
//!
//! 在回复已经显示之后才跑，不增加等待时间。猜不出来、调用失败都当作没有提示。

use crate::config::Config;
use crate::context::ChatMessage;
use crate::db::Message;
use crate::{llm, Result};

/// 看最近几条消息来猜
pub(crate) const RECENT: usize = 6;
const MAX_CHARS: usize = 40;

fn prompt(role: &str, history: &[Message], judge: bool) -> String {
    let recent: Vec<&Message> = history.iter().filter(|m| m.in_context).collect();
    let mut p = format!("Below is the end of a chat between a user and a character named {role}.\n\n");
    for m in &recent[recent.len().saturating_sub(RECENT)..] {
        p.push_str(&format!("{}: {}\n", if m.sender == "user" { "User" } else { role }, m.content));
    }
    p.push('\n');
    p.push_str(prompt!("analysis", "Predict the next message"));
    p.push(' ');
    if judge {
        p.push_str(prompt!("analysis", "Include mood"));
    } else {
        p.push_str(prompt!("analysis", "Message only"));
    }
    p
}

/// 把模型给的整理成一行提示：只取第一行，去掉引号和「User:」这样的前缀，太长就不要了。
fn clean(answer: &str) -> String {
    let line = answer.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    let line = line.trim_start_matches("User:").trim_start_matches("用户：").trim_start_matches("用户:");
    let line = line.trim().trim_matches(|c| matches!(c, '"' | '“' | '”' | '「' | '」' | '\''));
    if line.chars().count() > MAX_CHARS {
        String::new()
    } else {
        line.to_string()
    }
}

/// `history` 是到刚才这条回复为止的对话。没什么可猜的返回空串。
pub async fn suggest(cfg: &Config, role: &str, history: &[Message]) -> Result<String> {
    let chat = [ChatMessage::new("system", prompt!("analysis", "Suggest a message")), ChatMessage::new("user", prompt(role, history, false))];
    Ok(clean(&llm::stream(cfg, &chat, &[], std::future::pending(), |_| {}).await?.text))
}

pub async fn with_mood(cfg: &Config, role: &str, history: &[Message], limits: &[String]) -> Result<(String, crate::judge::Verdict)> {
    let chat = [ChatMessage::new("user", crate::judge::rules(limits) + &prompt(role, history, true))];
    let answer = llm::stream(cfg, &chat, &[], std::future::pending(), |_| {}).await?.text;
    let value: serde_json::Value = serde_json::from_str(answer.trim())?;
    let verdict = crate::judge::parse(&answer, limits);
    Ok((clean(value["suggestion"].as_str().unwrap_or_default()), verdict))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::tests::{block_on, cfg, fake_server};
    use serde_json::json;

    #[test]
    fn one_request_for_suggestion_and_mood() {
        let (url, rx) = fake_server(vec![vec![json!({"content": r#"{"suggestion":"好呀","mood":"pleased","violations":[1]}"#})]], false);
        let (text, verdict) = block_on(with_mood(&cfg(&url), "A", &[], &["avoid clichés".into()])).unwrap();
        assert_eq!((text.as_str(), verdict.mood.as_str()), ("好呀", "pleased"));
        assert_eq!(verdict.violated, ["avoid clichés"]);
        let requests = rx.try_iter().collect::<Vec<_>>();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].to_string().contains("avoid clichés"));
    }

    fn msg(id: i64, sender: &str, content: &str, in_context: bool) -> Message {
        Message {
            id,
            sender: sender.into(),
            content: content.into(),
            in_context,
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
    fn cleans_the_answer_into_one_short_line() {
        assert_eq!(clean("\n“那你陪我去吗”\n解释：因为……"), "那你陪我去吗");
        assert_eq!(clean("User: 好，就这么办"), "好，就这么办");
        assert_eq!(clean(""), "");
        assert_eq!(clean(&"长".repeat(MAX_CHARS + 1)), "", "太长的不像一句随手的话，不要");
    }

    #[test]
    fn sends_only_the_recent_visible_messages() {
        let (url, rx) = fake_server(vec![vec![json!({"content": "「吃了，你呢」"})]], false);
        let mut history: Vec<Message> = (1..=10).map(|i| msg(i, if i % 2 == 1 { "user" } else { "assistant" }, &format!("第{i}句"), true)).collect();
        history.push(msg(11, "assistant", "出戏的一句", false));
        assert_eq!(block_on(suggest(&cfg(&url), "2B", &history)).unwrap(), "吃了，你呢");
        let sent = rx.recv().unwrap()["messages"][1]["content"].as_str().unwrap().to_string();
        assert!(sent.contains("User: 第5句") && sent.contains("2B: 第10句") && !sent.contains("第4句"), "只带最近几条");
        assert!(!sent.contains("出戏的一句"), "不再发给模型的消息也不拿来猜");
    }
}
