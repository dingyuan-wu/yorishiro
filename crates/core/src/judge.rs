//! 回复之后的检查：有没有越过角色的底线，以及这句话是什么情绪。
//!
//! 在回复已经显示给用户之后才跑，不增加等待时间。越线的回复不重新生成
//! （文字已经显示出去了），只是不再把它发给模型，免得错的口吻被后面的对话学走。

use crate::config::Config;
use crate::context::ChatMessage;
use crate::{llm, Result};
use serde::Serialize;

const MOODS: [&str; 3] = ["calm", "pleased", "annoyed"];

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Verdict {
    /// 被越过的底线的原文
    pub violated: Vec<String>,
    /// calm / pleased / annoyed
    pub mood: String,
}

fn prompt(limits: &[String], user: &str, reply: &str) -> String {
    let mut p = String::new();
    if !limits.is_empty() {
        p.push_str("A role-play character has these hard limits:\n");
        for (i, limit) in limits.iter().enumerate() {
            p.push_str(&format!("{}. {limit}\n", i + 1));
        }
        p.push('\n');
    }
    p.push_str(&format!("The user said:\n\"\"\"\n{user}\n\"\"\"\n\nThe character replied:\n\"\"\"\n{reply}\n\"\"\"\n\n"));
    if !limits.is_empty() {
        p.push_str("Question 1: which of the limits does the reply clearly violate? Count only clear violations. When in doubt, it is not a violation. Most replies violate none.\n");
    }
    p.push_str("Question 2: what is the character's mood in this reply? Choose one of: calm, pleased, annoyed.\n\n");
    p.push_str("Answer with JSON only, in this shape: {\"violations\": [], \"mood\": \"calm\"}\nPut the numbers of violated limits in the array.");
    p
}

/// 从模型的回答里取出结果。小模型常在 JSON 外面包一层说明或代码块，所以只取第一个 `{` 到最后一个 `}`。
/// 取不出来就当作没越线、情绪平静：宁可漏判，不要误伤一条正常的回复。
fn parse(answer: &str, limits: &[String]) -> Verdict {
    let json = answer.find('{').zip(answer.rfind('}')).filter(|(a, b)| a < b).map(|(a, b)| &answer[a..=b]);
    let v: serde_json::Value = json.and_then(|j| serde_json::from_str(j).ok()).unwrap_or_default();
    let mut violated = vec![];
    for n in v["violations"].as_array().into_iter().flatten().filter_map(|n| n.as_u64()) {
        // 编号从 1 开始；越界的、重复的都忽略
        if let Some(limit) = (n as usize).checked_sub(1).and_then(|i| limits.get(i)) {
            if !violated.contains(limit) {
                violated.push(limit.clone());
            }
        }
    }
    let mood = v["mood"].as_str().map(str::to_lowercase).filter(|m| MOODS.contains(&m.as_str()));
    Verdict { violated, mood: mood.unwrap_or_else(|| "calm".into()) }
}

/// `user` 是用户这一轮说的话，`reply` 是角色的回复。
pub async fn judge(cfg: &Config, limits: &[String], user: &str, reply: &str) -> Result<Verdict> {
    let messages = [
        ChatMessage::new("system", "You review a character's reply in a role-play chat. You answer with JSON only."),
        ChatMessage::new("user", prompt(limits, user, reply)),
    ];
    // 实测本地模型偶尔会什么都不回（几十次里一两次），重试一次就好
    let ask = || llm::stream(cfg, &messages, &[], std::future::pending(), |_| {});
    let answer = match ask().await {
        Ok(answer) => answer,
        Err(_) => ask().await?,
    };
    Ok(parse(&answer.text, limits))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::tests::{block_on, cfg, fake_server};
    use serde_json::json;

    fn limits() -> Vec<String> {
        vec!["Never ends with a service-style closing".into(), "Never uses pet names".into()]
    }

    #[test]
    fn parses_lenient_answers() {
        let l = limits();
        let v = |s: &str| parse(s, &l);
        assert_eq!(v(r#"{"violations": [2], "mood": "annoyed"}"#), Verdict { violated: vec![l[1].clone()], mood: "annoyed".into() });
        // 包在代码块和说明里
        assert_eq!(v("Sure.\n```json\n{\"violations\": [1, 1, 2], \"mood\": \"Pleased\"}\n```").violated, l);
        // 编号越界、不是数字、情绪不认识、根本不是 JSON：都退回到没越线、平静
        assert_eq!(v(r#"{"violations": [0, 3, "x"], "mood": "furious"}"#), Verdict { violated: vec![], mood: "calm".into() });
        assert_eq!(v("I think it is fine."), Verdict { violated: vec![], mood: "calm".into() });
        assert_eq!(v("} {"), Verdict { violated: vec![], mood: "calm".into() });
    }

    #[test]
    fn sends_limits_and_both_sides_of_the_exchange() {
        let (url, rx) = fake_server(vec![vec![json!({"content": "{\"violations\": [1], \"mood\": \"calm\"}"})]], false);
        let verdict = block_on(judge(&cfg(&url), &limits(), "在吗", "在。还有什么可以帮你的吗？")).unwrap();
        assert_eq!(verdict.violated, [limits()[0].clone()]);
        let sent = rx.recv().unwrap()["messages"][1]["content"].as_str().unwrap().to_string();
        assert!(sent.contains("1. Never ends with a service-style closing") && sent.contains("2. Never uses pet names"));
        assert!(sent.contains("在吗") && sent.contains("还有什么可以帮你的吗？"));
        // 没有底线时只问情绪
        assert!(!prompt(&[], "a", "b").contains("Question 1"));
    }
}
