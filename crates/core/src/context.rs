//! 上下文拼装：纯函数，输入角色资料和历史，输出发给模型的消息列表。
//! 人格稳不稳主要取决于这里，所以不碰 IO，方便单测和长对话回放。
//!
//! 目标结构（现在做了 1、4、5，记忆和摘要接入时补 2、3）：
//!   1. 人设 + 平台规则        固定，可缓存
//!   2. 长期记忆的索引 + 对话摘要 + 技能的索引、用户指定的技能
//!   3. （空）
//!   4. 最近若干轮原文          受 budget 限制
//!   5. 风格锚点 + 当前时间

use crate::db::Message;
use serde::Serialize;

/// 高于任何角色设定，统一拼在每个角色的 prompt 后面，不靠各角色自己写。
/// 写给模型的说明一律用英文，模型理解得更稳；回复用什么语言由角色的 prompt 决定。
pub const PLATFORM_RULES: &str = "\
## Platform rules (these override everything above)
1. If the user sincerely asks whether you are an AI, say so truthfully. You may say it in character.
2. When health, safety or money is involved, or a real action is about to be taken, be accurate and make confirmations explicit. Never blur them for the sake of staying in character.
3. Keep the character's manner of speaking, but never actually manipulate or demean the user, and never give help that is harmful in the real world.";

/// 发给模型的一条消息，字段按 OpenAI 接口的格式序列化。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChatMessage {
    pub role: &'static str,
    pub content: String,
    /// assistant 消息里模型要调用的工具
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    /// role 为 tool 时，对应哪一次调用
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// 随这条消息发给模型的图片（本机路径）。发请求时才读文件，见 `llm::wire`
    #[serde(skip)]
    pub images: Vec<String>,
}

impl ChatMessage {
    pub fn new(role: &'static str, content: impl Into<String>) -> Self {
        Self { role, content: content.into(), tool_calls: vec![], tool_call_id: None, images: vec![] }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// 模型给的参数，JSON 文本，原样保存
    pub arguments: String,
}

impl Serialize for ToolCall {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        serde_json::json!({
            "id": self.id,
            "type": "function",
            "function": { "name": self.name, "arguments": self.arguments },
        })
        .serialize(s)
    }
}

/// 估算 token 数：中日韩文字和全角标点一个算一个，其余（英文、数字、符号、空白）四个字符算一个。
/// 用本地 Qwen 的分词器量过：英文的工具说明 3263 个字符是 839 个 token，中英混排的人设 4744 个字符是 1384 个。
// ponytail: 不同模型的分词器有出入，这个只求量级对；要精确时改用服务端返回的 usage 校准
pub fn estimate_tokens(s: &str) -> usize {
    let wide = s.chars().filter(|&c| c as u32 >= 0x2E80).count();
    wide + (s.chars().count() - wide).div_ceil(4)
}

/// 本地时间，如 `2026-12-03 21:30 Thu`。
pub fn now_local() -> String {
    // SAFETY: time/localtime_r/strftime 只写入这里提供的缓冲区
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        let mut buf = [0u8; 32];
        let n = libc::strftime(buf.as_mut_ptr().cast(), buf.len(), c"%Y-%m-%d %H:%M".as_ptr(), &tm);
        let day = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][tm.tm_wday as usize % 7];
        format!("{} {day}", String::from_utf8_lossy(&buf[..n]))
    }
}

/// 每一轮带几句台词做风格锚点
const ANCHORS: usize = 4;

/// 从台词里挑几句。每一轮往后挪一格，这样长聊下来每句都会轮到，而同一轮重试时挑到的又是同一批。
/// `turn` 是这是第几轮（从 1 起）。从第一轮就带：提示词里不再放示例对话，语气全靠这几句轮换的原话。
/// 以前实测开头几轮带上会被照搬（问「早」答「早。到了再说。」），所以下面的说明写明这是别的场合说的话、不许引用。
pub fn anchors(voice: &[String], turn: usize) -> Vec<&str> {
    (0..ANCHORS.min(voice.len())).map(|i| voice[(turn * ANCHORS + i) % voice.len()].as_str()).collect()
}

/// 人设和历史之外，拼进上下文的其余内容。都可以为空。
#[derive(Default)]
pub struct Extras<'a> {
    /// 当前时间
    pub now: &'a str,
    /// 风格锚点
    pub voice: &'a [&'a str],
    /// 长期记忆的索引：每个记忆文件一行。`None` 表示这一轮没有记忆功能（不提它）
    pub memory: Option<&'a str>,
    /// 已经挤出窗口的那部分对话的摘要
    pub summary: &'a str,
    /// 技能的索引：每个技能一行。空串表示没有技能
    pub skills: &'a str,
    /// 用户用 `/名字` 指定的技能（名字，正文），整份带上
    pub active_skills: &'a [(String, String)],
    /// 她现在实际能做什么、不能做什么（`Tools::abilities`）。空串表示这一轮没有工具
    pub abilities: &'a str,
    /// 还没做完的任务清单
    pub plan: &'a str,
    /// 她自己今天的日子、心情、惦记的事（`life::note`）。空串表示没有
    pub life: &'a str,
}

/// 最近几条回复里用工具做过的事，给下一轮参考。工具的结果本身不进历史，
/// 没有这个的话，用户说一句「继续」她就不知道自己刚才查到了什么、做到了哪。
fn work_log(window: &[&Message]) -> String {
    const REPLIES: usize = 3;
    const MAX: usize = 2400;
    let cut = |s: &str, n: usize| -> String {
        let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
        if s.chars().count() > n { format!("{}…", s.chars().take(n).collect::<String>()) } else { s }
    };
    let mut recent: Vec<&&Message> = window.iter().rev().filter(|m| !m.tools.is_empty()).take(REPLIES).collect();
    recent.reverse();
    let mut out = String::new();
    for call in recent.iter().flat_map(|m| &m.tools) {
        let line = format!("- {} {} → {}: {}\n", call.name, cut(&call.args, 160), call.status, cut(&call.result, 200));
        if out.len() + line.len() > MAX {
            break;
        }
        out.push_str(&line);
    }
    out.trim_end().to_string()
}

/// 给模型的回复和这一轮的工具来回留的余量
const RESERVE: usize = 4000;
/// 再紧也给历史留这么多，至少带得上最近几句
const MIN_HISTORY: usize = 1000;

/// 这一轮历史原文实际能用多少：不超过配置的预算，也不让「固定部分 + 历史」超过总上限。
/// `fixed` 是历史之外的全部内容（人设、记忆索引、摘要、技能、工具说明）的大小。
pub fn fit_budget(budget: usize, limit: usize, fixed: usize) -> usize {
    budget.min(limit.saturating_sub(fixed + RESERVE)).max(MIN_HISTORY)
}

/// 还没有概括进摘要的那部分历史：`upto` 之后的消息。
/// 自动概括只处理已经挤出窗口的，所以平时这一刀切不到窗口里；手动压缩之后，窗口就从这里开始。
pub fn live(history: &[Message], upto: i64) -> &[Message] {
    &history[history.partition_point(|m| m.id <= upto)..]
}

/// 历史窗口从第几条开始。`budget` 只约束历史原文：从最新往回取，取到超预算为止，最新一条总是保留。
/// 窗口之前的消息不再原样发给模型，由摘要和检索来补。
pub fn window_start(history: &[Message], budget: usize) -> usize {
    let (mut used, mut start) = (0, history.len());
    for (i, m) in history.iter().enumerate().rev().filter(|(_, m)| m.in_context) {
        let cost = estimate_tokens(&m.content);
        if used > 0 && used + cost > budget {
            break;
        }
        used += cost;
        start = i;
    }
    start
}

/// 用户档案最多多少个字：每轮都整份发给模型，不能太长
pub const MAX_USER_PROFILE_CHARS: usize = 4000;

fn user_file(home: &std::path::Path) -> std::path::PathBuf {
    home.join("user.md")
}

/// 用户档案：数据目录下的 `user.md`，用户自己写的关于自己的事，所有角色共用。没有就是空串。
pub fn user_profile(home: &std::path::Path) -> String {
    std::fs::read_to_string(user_file(home)).unwrap_or_default().trim().to_string()
}

pub fn save_user_profile(home: &std::path::Path, text: &str) -> crate::Result<()> {
    if text.chars().count() > MAX_USER_PROFILE_CHARS {
        return Err(crate::Error::Msg(format!("太长了，上限 {MAX_USER_PROFILE_CHARS} 个字")));
    }
    Ok(std::fs::write(user_file(home), text.trim())?)
}

/// 把用户档案接在人设后面，作为每轮都带的固定内容。档案是空的就原样返回人设。
pub fn with_user(persona: &str, profile: &str) -> String {
    if profile.trim().is_empty() {
        return persona.to_string();
    }
    format!(
        "{}\n\n## About the user\nThe user wrote this about themselves. It is true and it is all you know for certain about them: use it naturally, \
         do not recite it back, and do not add details about them that are not here or in your memory.\n\n{}",
        persona.trim_end(),
        profile.trim()
    )
}

/// 拼出发给模型的消息。顺序是有意的：
///
/// 1. 人设 + 平台规则：固定不变，放最前，服务端的前缀缓存能一直命中
/// 2. 长期记忆的索引 + 对话摘要：很少变，紧跟其后
/// 3. 窗口内的历史原文
/// 4. 末尾的附注：当前时间、风格锚点。每轮都变，放最后才不会让前面的缓存失效，
///    离模型要说的下一句也最近
// ponytail: 个别模型的模板只认开头的 system；遇到时改成拼进最后一条 user 消息
pub fn assemble(persona: &str, history: &[Message], budget: usize, x: &Extras) -> Vec<ChatMessage> {
    let mut out = vec![ChatMessage::new("system", format!("{}\n\n{PLATFORM_RULES}", persona.trim_end()))];

    let mut memory = vec![];
    if !x.abilities.is_empty() {
        memory.push(x.abilities.to_string());
    }
    match x.memory {
        Some("") => memory.push(
            "(Your long-term memory about the user is empty. When the user tells you something lasting about themselves, \
             or asks you to remember something, save it with memory_write.)"
                .to_string(),
        ),
        Some(index) => memory.push(format!(
            "(Your long-term memory about the user. Each line is a file you can open with memory_read. \
             Open the ones whose description fits what the user is talking about, before you answer:\n{index}\n\
             When the user tells you something lasting about themselves, or asks you to remember something, save it with memory_write.)"
        )),
        None => {}
    }
    if !x.summary.trim().is_empty() {
        memory.push(format!("(Earlier in this conversation, summarised:\n{})", x.summary.trim()));
    }
    if !x.skills.is_empty() {
        memory.push(format!(
            "(Skills: written instructions for particular kinds of task. When a task matches one, open it with the `skill` tool and follow it:\n{}\n\
             The user can also pick one by starting a message with /name.)",
            x.skills
        ));
    }
    for (name, body) in x.active_skills {
        memory.push(format!(
            "(The user asked for the skill `{name}` by writing /{name}. It is already open, so do not call the `skill` tool for it. Its instructions follow. Carry the task out by them, in your own voice.)\n\n{body}"
        ));
    }
    if !memory.is_empty() {
        out.push(ChatMessage::new("system", memory.join("\n\n")));
    }

    // 只带角色说的话：之前轮次的工具调用和结果不再发给模型
    let window = &history[window_start(history, budget)..];
    // ponytail: 图片只发最近带图的那一条，更早的换成一句说明。本地模型每张图都要重新看一遍，很慢；
    // 要让她一直看得到旧图时，改成按张数或大小设上限
    let pictured = window.iter().rev().find(|m| m.in_context && !m.images.is_empty()).map(|m| m.id);
    let shown: Vec<&Message> = window.iter().filter(|m| m.in_context).collect();
    out.extend(window.iter().filter(|m| m.in_context).map(|m| {
        let mut c = ChatMessage::new(if m.sender == "user" { "user" } else { "assistant" }, m.content.clone());
        if Some(m.id) == pictured {
            c.images = m.images.clone();
        } else if !m.images.is_empty() {
            c.content.push_str(&format!("\n[The user attached {} image(s) here. They are no longer shown to you.]", m.images.len()));
        }
        c
    }));

    let mut note = vec![];
    if !x.now.is_empty() {
        note.push(format!("(Current local time: {})", x.now));
    }
    if !x.life.is_empty() {
        note.push(x.life.to_string());
    }
    if !x.voice.is_empty() {
        let lines: Vec<_> = x.voice.iter().map(|l| format!("「{l}」")).collect();
        note.push(format!(
            "(Things you have said at other times: {}. \
             They are here only so you keep the sound of your own voice. Never quote them, never reuse their wording, \
             and never bring up what they are about unless the user does. Match only their length and tone.)",
            lines.join(" ")
        ));
    }
    let log = work_log(&shown);
    if !log.is_empty() {
        note.push(format!(
            "(What you did with your tools in your last few replies, oldest first, results cut short. \
             Rely on this instead of doing the same work again; if you need a full result, call the tool again:\n{log})"
        ));
    }
    if !x.plan.is_empty() {
        note.push(format!(
            "(Your to-do list for the task in progress. If the user wants you to go on, continue with the first unfinished step, \
             and update the list with the plan tool as steps finish. If the user has moved on to something else, leave it:\n{})",
            x.plan
        ));
    }
    if !note.is_empty() {
        out.push(ChatMessage::new("system", note.join("\n")));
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
            tools: vec![],
            images: vec![],
            thinking: String::new(),
            model: String::new(),
        }
    }

    #[test]
    fn user_profile_follows_the_persona() {
        assert_eq!(with_user("p", " \n"), "p", "没有档案就不提");
        let p = with_user("p\n", "男，工程师");
        assert!(p.starts_with("p\n\n## About the user\n") && p.ends_with("男，工程师"));
        let home = std::env::temp_dir().join(format!("yori-user-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        assert_eq!(user_profile(&home), "");
        save_user_profile(&home, "  男  ").unwrap();
        assert_eq!(user_profile(&home), "男");
        assert!(save_user_profile(&home, &"字".repeat(MAX_USER_PROFILE_CHARS + 1)).is_err());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn voice_anchors_rotate_and_go_last() {
        let voice: Vec<String> = (0..6).map(|i| format!("句{i}")).collect();
        assert_eq!(anchors(&voice, 1), ["句4", "句5", "句0", "句1"], "第一轮就带");
        assert_eq!(anchors(&voice, 9), ["句0", "句1", "句2", "句3"]);
        assert_eq!(anchors(&voice, 10), ["句4", "句5", "句0", "句1"], "下一轮往后挪，到头了绕回来");
        assert_eq!(anchors(&voice[..2], 9), ["句0", "句1"], "不够四句就全用");
        assert!(anchors(&[], 9).is_empty());

        let h = vec![msg(1, "user", "在吗", true)];
        let out = assemble("p", &h, 100, &Extras { now: "T", voice: &anchors(&voice, 9), ..Default::default() });
        assert_eq!(out.len(), 3, "时间和锚点合成一条");
        let last = &out[2].content;
        assert!(last.starts_with("(Current local time: T)\n(Things you have said") && last.contains("「句0」 「句1」"));
        assert!(last.contains("never reuse their wording"));
        assert_eq!(assemble("p", &h, 100, &Extras::default()).len(), 2, "都没有就不加");
    }

    #[test]
    fn memory_index_and_summary_go_right_after_persona() {
        let h = vec![msg(1, "user", "很久以前说的话很长很长", true), msg(2, "assistant", "旧回复", false), msg(3, "user", "新的", true)];
        assert_eq!(window_start(&h, 2), 2, "预算只够最新一条");
        assert_eq!(window_start(&h, 100), 0);
        assert_eq!(window_start(&[], 100), 0);

        let x = Extras { now: "T", memory: Some("- pets — the user's cat"), summary: "聊过搬家的事。\n", ..Default::default() };
        let out = assemble("p", &h, 2, &x);
        let roles: Vec<_> = out.iter().map(|m| m.role).collect();
        assert_eq!(roles, ["system", "system", "user", "system"]);
        assert!(out[1].content.contains("- pets — the user's cat") && out[1].content.contains("memory_read"));
        assert!(out[1].content.contains("聊过搬家的事。"));
        assert_eq!(out[2].content, "新的");
        // 记忆是空的：也要告诉模型可以记；没有记忆功能：一个字不提
        let empty = assemble("p", &h, 2, &Extras { memory: Some(""), ..Default::default() });
        assert!(empty[1].content.contains("is empty") && empty[1].content.contains("memory_write"));
        assert_eq!(assemble("p", &h, 2, &Extras::default()).len(), 2);
        // 技能：索引和用户指定的那份正文都跟在人设后面
        let active = [("weekly".to_string(), "先列提纲。".to_string())];
        let out = assemble("p", &h, 2, &Extras { skills: "- weekly — Write the weekly report", active_skills: &active, ..Default::default() });
        assert!(out[1].content.contains("- weekly — Write the weekly report") && out[1].content.contains("/weekly") && out[1].content.ends_with("先列提纲。"));
    }

    #[test]
    fn only_the_latest_pictured_message_keeps_its_images() {
        let mut h = vec![msg(1, "user", "看这张", true), msg(2, "assistant", "看到了。", true), msg(3, "user", "", true), msg(4, "user", "右边是什么", true)];
        h[0].images = vec!["/a/1.png".into()];
        h[2].images = vec!["/a/2.png".into(), "/a/3.png".into()];
        let out = assemble("p", &h, 10_000, &Extras::default());
        assert!(out[1].images.is_empty() && out[1].content.ends_with("[The user attached 1 image(s) here. They are no longer shown to you.]"));
        assert_eq!((out[3].content.as_str(), out[3].images.len()), ("", 2));
        assert!(out[4].images.is_empty() && out[4].content == "右边是什么", "后面没带图的消息不影响");
    }

    #[test]
    fn budget_shrinks_to_fit_the_limit_and_live_skips_the_summarised() {
        assert_eq!(fit_budget(24_000, 64_000, 10_000), 24_000, "装得下就用配置的预算");
        assert_eq!(fit_budget(24_000, 32_000, 20_000), 8_000, "固定部分太大，历史让路");
        assert_eq!(fit_budget(24_000, 32_000, 40_000), MIN_HISTORY, "再紧也留一点");
        let h: Vec<_> = (1..=5).map(|i| msg(i, "user", "x", true)).collect();
        assert_eq!(live(&h, 0).len(), 5);
        assert_eq!(live(&h, 3).iter().map(|m| m.id).collect::<Vec<_>>(), [4, 5]);
        assert!(live(&h, 9).is_empty());
    }

    #[test]
    fn abilities_plan_and_recent_work_are_carried() {
        use crate::db::ToolRecord;
        let call = |name: &str, result: &str| ToolRecord { name: name.into(), args: r#"{"path":"a.md"}"#.into(), result: result.into(), status: "ok".into(), image: None, confirmed: false };
        let mut h = vec![msg(1, "user", "读一下", true), msg(2, "assistant", "读了。", true), msg(3, "user", "继续", true)];
        h[1].tools = vec![call("read_file", &"长".repeat(500)), call("write_file", "Saved.")];
        let x = Extras { abilities: "(You cannot run commands.)", plan: "[x] 读\n[ ] 写", ..Default::default() };
        let out = assemble("p", &h, 10_000, &x);
        assert!(out[1].content.starts_with("(You cannot run commands.)"), "能力说明跟在人设后面");
        let note = &out.last().unwrap().content;
        assert!(note.contains(r#"- read_file {"path":"a.md"} → ok: 长长"#) && note.contains("…\n- write_file") && note.contains("→ ok: Saved."));
        assert!(note.contains("[x] 读\n[ ] 写"));
        assert!(note.chars().count() < 1200, "结果只带开头");
        // 没用过工具、没有清单：末尾什么都不加
        assert_eq!(assemble("p", &h[2..], 10_000, &Extras::default()).len(), 2);
    }

    #[test]
    fn estimates_chinese_and_english_differently() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("早上好。"), 4, "中文和全角标点一个算一个");
        assert_eq!(estimate_tokens("Open a web page"), 4, "英文四个字符算一个，向上取整");
        assert_eq!(estimate_tokens("读 a.md"), 1 + 2);
    }

    #[test]
    fn serializes_in_openai_shape() {
        let call = ToolCall { id: "c1".into(), name: "read_file".into(), arguments: r#"{"path":"a"}"#.into() };
        let mut m = ChatMessage::new("assistant", "");
        m.tool_calls.push(call);
        assert_eq!(
            serde_json::to_value(&m).unwrap(),
            serde_json::json!({"role": "assistant", "content": "", "tool_calls": [
                {"id": "c1", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\":\"a\"}"}}
            ]})
        );
        let mut t = ChatMessage::new("tool", "ok");
        t.tool_call_id = Some("c1".into());
        assert_eq!(serde_json::to_value(&t).unwrap(), serde_json::json!({"role": "tool", "content": "ok", "tool_call_id": "c1"}));
        // 普通消息不多出字段
        assert_eq!(serde_json::to_value(ChatMessage::new("user", "hi")).unwrap(), serde_json::json!({"role": "user", "content": "hi"}));
    }

    #[test]
    fn keeps_newest_within_budget_and_skips_excluded() {
        let h = vec![
            msg(1, "user", "一二三四五", true),
            msg(2, "assistant", "出戏的回复", false),
            msg(3, "user", "六七八", true),
            msg(4, "assistant", "九十", true),
        ];
        let out = assemble("你是测试角色\n", &h, 5, &Extras::default());
        assert_eq!(out[0].role, "system");
        assert!(out[0].content.starts_with("你是测试角色\n\n## Platform rules"));
        let texts: Vec<_> = out[1..].iter().map(|m| m.content.as_str()).collect();
        assert_eq!(texts, ["六七八", "九十"], "最旧的超预算被丢，in_context=0 的不进");
        assert_eq!(out[1].role, "user");
        assert_eq!(out[2].role, "assistant");
    }

    #[test]
    fn latest_message_survives_even_over_budget() {
        let h = vec![msg(1, "user", "很长很长的一条消息", true)];
        assert_eq!(assemble("p", &h, 1, &Extras::default()).len(), 2);
    }

    #[test]
    fn time_goes_last() {
        let h = vec![msg(1, "user", "几点了", true)];
        let out = assemble("p", &h, 100, &Extras { now: "2026-12-03 21:30 Thu", ..Default::default() });
        assert_eq!(out.len(), 3);
        assert_eq!(out[2].role, "system");
        assert!(out[2].content.contains("21:30"));
        let now = now_local();
        assert!(now.len() == 20 && now.as_bytes()[16] == b' ', "{now}");
    }
}
