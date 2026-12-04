//! 上下文拼装：纯函数，输入角色资料和历史，输出发给模型的消息列表。
//! 人格稳不稳主要取决于这里，所以不碰 IO，方便单测和长对话回放。
//!
//! 目标结构（现在做了 1、4 和 5 里的时间，其余接入记忆和摘要时补）：
//!   1. 人设 + 平台规则        固定，可缓存
//!   2. 核心记忆               有上限
//!   3. 检索到的往事 + 滚动摘要
//!   4. 最近若干轮原文          受 budget 限制
//!   5. 风格锚点 + 当前时间

use crate::db::Message;
use serde::Serialize;

/// 高于任何角色设定，统一拼在每个角色的 prompt 后面，不靠各角色自己写。
pub const PLATFORM_RULES: &str = "\
## 平台规则（高于以上所有设定）
1. 用户认真问你是不是 AI 时如实回答，可以用角色的口吻说。
2. 涉及健康、安全、金钱，或要执行真实操作时，信息必须准确、确认必须清楚，不为角色感说得含糊。
3. 保留角色的说话方式，但不真的操纵、贬低用户，也不提供现实中有害的帮助。";

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChatMessage {
    pub role: &'static str,
    pub content: String,
}

// ponytail: 按字符数估算，中文大约 1 字 1 token，英文会高估（偏保守）。
// 要精确时改用服务端返回的 usage 校准。
pub fn estimate_tokens(s: &str) -> usize {
    s.chars().count()
}

/// 本地时间，如 `2026-12-03 21:30 周四`。
pub fn now_local() -> String {
    // SAFETY: time/localtime_r/strftime 只写入这里提供的缓冲区
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        let mut buf = [0u8; 32];
        let n = libc::strftime(buf.as_mut_ptr().cast(), buf.len(), c"%Y-%m-%d %H:%M".as_ptr(), &tm);
        let day = ["日", "一", "二", "三", "四", "五", "六"][tm.tm_wday as usize % 7];
        format!("{} 周{day}", String::from_utf8_lossy(&buf[..n]))
    }
}

/// `budget` 只约束历史原文；从最新往回取，取到超预算为止。最新一条总是保留。
/// `now` 非空时作为最后一条 system 消息：放在末尾，不破坏前面内容的前缀缓存。
// ponytail: 个别模型的模板只认开头的 system；遇到时改成拼进最后一条 user 消息
pub fn assemble(persona: &str, history: &[Message], budget: usize, now: &str) -> Vec<ChatMessage> {
    let mut used = 0;
    let mut recent: Vec<ChatMessage> = history
        .iter()
        .rev()
        .filter(|m| m.in_context)
        .take_while(|m| {
            let fits = used == 0 || used + estimate_tokens(&m.content) <= budget;
            used += estimate_tokens(&m.content);
            fits
        })
        .map(|m| ChatMessage {
            role: if m.sender == "user" { "user" } else { "assistant" },
            content: m.content.clone(),
        })
        .collect();
    recent.reverse();

    let mut out = vec![ChatMessage {
        role: "system",
        content: format!("{}\n\n{PLATFORM_RULES}", persona.trim_end()),
    }];
    out.extend(recent);
    if !now.is_empty() {
        out.push(ChatMessage { role: "system", content: format!("（当前时间：{now}）") });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(id: i64, sender: &str, content: &str, in_context: bool) -> Message {
        Message {
            id,
            sender: sender.into(),
            content: content.into(),
            in_context,
            created_at: 0,
        }
    }

    #[test]
    fn keeps_newest_within_budget_and_skips_excluded() {
        let h = vec![
            msg(1, "user", "一二三四五", true),
            msg(2, "assistant", "出戏的回复", false),
            msg(3, "user", "六七八", true),
            msg(4, "assistant", "九十", true),
        ];
        let out = assemble("你是测试角色\n", &h, 5, "");
        assert_eq!(out[0].role, "system");
        assert!(out[0].content.starts_with("你是测试角色\n\n## 平台规则"));
        let texts: Vec<_> = out[1..].iter().map(|m| m.content.as_str()).collect();
        assert_eq!(texts, ["六七八", "九十"], "最旧的超预算被丢，in_context=0 的不进");
        assert_eq!(out[1].role, "user");
        assert_eq!(out[2].role, "assistant");
    }

    #[test]
    fn latest_message_survives_even_over_budget() {
        let h = vec![msg(1, "user", "很长很长的一条消息", true)];
        assert_eq!(assemble("p", &h, 1, "").len(), 2);
    }

    #[test]
    fn time_goes_last() {
        let h = vec![msg(1, "user", "几点了", true)];
        let out = assemble("p", &h, 100, "2026-12-03 21:30 周四");
        assert_eq!(out.len(), 3);
        assert_eq!(out[2].role, "system");
        assert!(out[2].content.contains("21:30"));
        let now = now_local();
        assert!(now.len() > 16 && now.contains("周"), "{now}");
    }
}
