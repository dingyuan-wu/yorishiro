//! 猜用户下一句想说什么，显示在输入框里当提示；用户按一下就填进去。
//!
//! 在回复已经显示之后才跑，不增加等待时间。猜不出来、调用失败都当作没有提示。

use crate::config::Config;
use crate::context::ChatMessage;
use crate::db::Message;
use crate::{llm, Result};

/// 看最近几条消息来猜
const RECENT: usize = 6;
const MAX_CHARS: usize = 40;

fn prompt(role: &str, history: &[Message]) -> String {
    let recent: Vec<&Message> = history.iter().filter(|m| m.in_context).collect();
    let mut p = format!("Below is the end of a chat between a user and a character named {role}.\n\n");
    for m in &recent[recent.len().saturating_sub(RECENT)..] {
        p.push_str(&format!("{}: {}\n", if m.sender == "user" { "User" } else { role }, m.content));
    }
    p.push_str(
        "\nWrite the one message the USER is most likely to send next, in the user's own voice and language, as they have been writing above. \
         Keep it short and natural: one line, at most 20 Chinese characters. Do not write the character's reply. Output only the message, with no quotes and no explanation.",
    );
    p
}

/// 把模型给的整理成一行提示：只取第一行，去掉引号和「User:」这样的前缀，太长就不要了。
fn clean(answer: &str) -> String {
    let line = answer.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    let line = line.trim_start_matches("User:").trim_start_matches("用户：").trim_start_matches("用户:");
    let line = line.trim().trim_matches(|c| matches!(c, '"' | '“' | '”' | '「' | '」' | '\''));
    if line.chars().count() > MAX_CHARS { String::new() } else { line.to_string() }
}

/// `history` 是到刚才这条回复为止的对话。没什么可猜的返回空串。
pub async fn suggest(cfg: &Config, role: &str, history: &[Message]) -> Result<String> {
    let chat = [
        ChatMessage::new("system", "You predict what a user will type next in a chat. You output only that message."),
        ChatMessage::new("user", prompt(role, history)),
    ];
    Ok(clean(&llm::stream(cfg, &chat, &[], std::future::pending(), |_| {}).await?.text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::tests::{block_on, cfg, fake_server};
    use serde_json::json;

    fn msg(id: i64, sender: &str, content: &str, in_context: bool) -> Message {
        Message { id, sender: sender.into(), content: content.into(), in_context, created_at: 0, tools: vec![], images: vec![], thinking: String::new(), model: String::new(), steps: String::new(), channel: "role".into() }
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
