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
/// 用户可在本地数据目录放置 `rules.md` 追加自定义补充规则（见 `platform_rules`）。
pub const PLATFORM_RULES: &str = prompt!("platform");

/// 在平台规则前拼上可选的本机偏好（`~/.yorishiro/rules.md`）
pub fn platform_rules(extra: &str) -> String {
    let extra = extra.trim();
    if extra.is_empty() {
        PLATFORM_RULES.to_string()
    } else {
        format!("## User preferences\n{extra}\n\n{PLATFORM_RULES}")
    }
}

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
    /// 来自对话历史的，对应库里哪条消息。编排者按这个编号引用消息（见 `agent::decide`），不发给模型
    #[serde(skip)]
    pub id: Option<i64>,
    #[serde(skip)]
    pub skills: String,
    #[serde(skip)]
    pub skill_selected: bool,
    #[serde(skip)]
    pub has_plan: bool,
    #[serde(skip)]
    pub(crate) planner_profile: String,
}

impl ChatMessage {
    pub fn new(role: &'static str, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            tool_calls: vec![],
            tool_call_id: None,
            images: vec![],
            id: None,
            skills: String::new(),
            skill_selected: false,
            has_plan: false,
            planner_profile: String::new(),
        }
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

/// 只在明确邀请时选恋爱语气。含混的复合句和话题切换保留日常语气。
fn voice_context(text: &str) -> &'static str {
    let has = |words: &[&str]| words.iter().any(|word| text.contains(word));
    if has(&["别再", "不要再", "停下", "别抱", "别亲", "说正事", "误会", "没说完", "打断", "生气", "不同意", "道歉", "说错了"]) {
        "repair"
    } else if has(&["累", "疲惫", "难过", "不舒服", "头疼", "生病", "失眠", "委屈", "伤心", "焦虑", "心烦", "不想说", "安静", "撑不住"])
    {
        "care"
    } else if text.starts_with('/')
        || has(&["帮我", "查一下", "查下", "提醒我", "画一", "画图", "文件", "代码", "进度", "列出", "总结", "任务", "保存", "日程"])
    {
        "task"
    } else if matches!(text.trim_matches([' ', '。', '！', '!', '呀', '了']), "想你" | "我想你" | "我爱你" | "抱抱" | "抱抱我" | "抱一下" | "亲一下")
    {
        "love"
    } else if has(&["终于通过", "我做到了", "真厉害", "做得好", "成功了"]) {
        "praise"
    } else {
        "small_talk"
    }
}

pub fn anchors<'a>(voice: &'a [crate::role::Voice], turn: usize, history: &[Message]) -> Vec<&'a str> {
    let last = history.iter().rev().find(|m| m.in_context && m.channel == "role");
    let scene = last.filter(|m| m.sender == "user").map_or("small_talk", |m| voice_context(m.content.trim()));
    let recent = history.iter().rev().filter(|m| m.in_context && m.sender == "assistant").take(6).collect::<Vec<_>>();
    let candidates = |category: &str| {
        voice
            .iter()
            .filter(|v| v.context == category)
            .filter(|v| scene == "love" || !matches!(v.mood.as_str(), "intimate" | "sensual" | "flirty" | "seductive"))
            .filter(|v| !recent.iter().any(|m| m.content.contains(&v.line)))
            .map(|v| v.line.as_str())
            .collect::<Vec<_>>()
    };
    let mut pool = candidates(scene);
    if pool.is_empty() {
        pool = candidates("");
    }
    let count = pool.len().min(if scene == "love" { 1 } else { 2 });
    (0..count).map(|i| pool[(turn * count + i) % pool.len()]).collect()
}

/// 人设和历史之外，拼进上下文的其余内容。都可以为空。
#[derive(Default)]
pub struct Extras<'a> {
    /// 当前时间
    pub now: &'a str,
    pub profile: &'a str,
    /// 风格锚点
    pub voice: &'a [&'a str],
    /// 长期记忆的索引：每个记忆文件一行。`None` 表示这一轮没有记忆功能（不提它）
    pub memory: Option<&'a str>,
    /// 对话摘要：后台按最近的对话梳理的「现在进行到哪了」（见 `life::digest`）
    pub summary: &'a str,
    /// 有没有完整记录（见 `chronicle`）：有的话告诉她更早的事可以去查
    pub chronicle: bool,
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
    /// 可选的本机自定义补充规则（`~/.yorishiro/rules.md`），置于 `PLATFORM_RULES` 之前
    pub extra_rules: &'a str,
}

/// 最近几条用过工具的回复，历史里带上真实的调用和结果（接口原生的格式，不是文字描述）。
/// 这样她分得清自己真做过什么、只是嘴上说过什么：只留她说的话的话，「调了画图」和旁白里的「点了发送」看起来是一回事
const TOOL_REPLIES: usize = 4;
/// 历史里每个工具结果最多带这么多字
const TOOL_RESULT_CHARS: usize = 400;

fn cut(s: &str, n: usize) -> String {
    if s.chars().count() > n {
        format!("{}…", s.chars().take(n).collect::<String>())
    } else {
        s.to_string()
    }
}

/// 一条回复在历史里的样子：用过工具的，先是这些调用和结果，再是她说的话
fn with_tools(m: &Message, c: ChatMessage) -> Vec<ChatMessage> {
    let mut asked = ChatMessage::new("assistant", "");
    asked.tool_calls =
        m.tools.iter().enumerate().map(|(i, t)| ToolCall { id: format!("h{}_{i}", m.id), name: t.name.clone(), arguments: t.args.clone() }).collect();
    let mut out = vec![asked];
    out.extend(m.tools.iter().enumerate().map(|(i, t)| {
        let result = cut(&t.result, TOOL_RESULT_CHARS);
        let mut r = ChatMessage::new("tool", if t.status == "ok" { result } else { format!("[{}] {result}", t.status) });
        r.tool_call_id = Some(format!("h{}_{i}", m.id));
        r
    }));
    if !c.content.trim().is_empty() {
        out.push(c);
    }
    out
}

/// 给模型的回复和这一轮的工具来回留的余量
const RESERVE: usize = 4000;
/// 再紧也给历史留这么多，至少带得上最近几句
const MIN_HISTORY: usize = 1000;

/// 这一轮历史原文实际能用多少：不超过配置的预算，也不让「固定部分 + 历史」超过总上限。
/// `fixed` 是历史之外的全部内容（人设、记忆索引、摘要、技能、工具说明）的大小。
pub fn fit_budget(budget: usize, limit: usize, fixed: usize) -> usize {
    budget.min(limit.saturating_sub(fixed.saturating_add(RESERVE)).max(MIN_HISTORY))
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
        // 用过工具的回复还带着调用和截短的结果（见 `with_tools`），按最多的算
        let tools: usize = m.tools.iter().map(|t| estimate_tokens(&t.args) + estimate_tokens(&cut(&t.result, TOOL_RESULT_CHARS))).sum();
        let cost = estimate_tokens(&m.content).max(1) + tools;
        if used > 0 && used + cost > budget {
            break;
        }
        used += cost;
        start = i;
    }
    start
}

/// 把用户档案接在人设后面，作为每轮都带的固定内容。档案是空的就原样返回人设。
pub fn with_user(persona: &str, profile: &str) -> String {
    if profile.trim().is_empty() {
        return persona.to_string();
    }
    format!("{}\n\n## About the user\n{}\n\n{}", persona.trim_end(), prompt!("context", "User profile"), profile.trim())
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
    let prompt = with_user(persona, x.profile);
    let mut out = vec![ChatMessage::new("system", format!("{}\n\n{}", prompt.trim_end(), platform_rules(x.extra_rules)))];
    out[0].planner_profile = x.profile.trim().chars().take(800).collect();

    let mut memory = vec![];
    if !x.abilities.is_empty() {
        memory.push(x.abilities.to_string());
    }
    if let Some(index) = x.memory {
        memory.push(if index.is_empty() { "(Long-term memory is empty.)".into() } else { format!("(Long-term memory index:\n{index})") });
    }
    if !x.summary.trim().is_empty() {
        memory.push(format!("(Where things stand in this conversation, summarised from what was said before:\n{summary})", summary = x.summary.trim()));
    }
    if x.chronicle {
        memory.push("(Earlier conversations are archived. Never invent missing details.)".into());
    }
    if !x.skills.is_empty() {
        out[0].skills = format!("Available skills (use the skill tool for matching tasks):\n{skills}", skills = x.skills);
    }
    out[0].skill_selected = !x.active_skills.is_empty();
    for (name, body) in x.active_skills {
        out[0].skills.push_str(&format!("\nFollow /{name} for this task:\n{body}"));
    }
    if !memory.is_empty() {
        out.push(ChatMessage::new("system", memory.join("\n\n")));
    }

    // 只带角色说的话：之前轮次的工具调用和结果不再发给模型
    let window = &history[window_start(history, budget)..];
    // ponytail: 图片只发最近带图的那一条，更早的换成一句说明。本地模型每张图都要重新看一遍，很慢；
    // 要让她一直看得到旧图时，改成按张数或大小设上限
    let pictured = window.iter().rev().find(|m| m.in_context && !m.images.is_empty()).map(|m| m.id);
    let tooled: Vec<i64> = window.iter().rev().filter(|m| m.in_context && !m.tools.is_empty()).take(TOOL_REPLIES).map(|m| m.id).collect();
    out.extend(window.iter().filter(|m| m.in_context).flat_map(|m| {
        let mut c = ChatMessage::new(if m.sender == "user" { "user" } else { "assistant" }, m.content.clone());
        c.id = Some(m.id);
        if Some(m.id) == pictured {
            c.images = m.images.clone();
        } else if !m.images.is_empty() {
            c.content.push_str(&format!("\n[The user attached {count} image(s) here. They are no longer shown to you.]", count = m.images.len()));
        }
        if tooled.contains(&m.id) {
            with_tools(m, c)
        } else {
            vec![c]
        }
    }));

    let mut note = vec![];
    if !x.now.is_empty() {
        note.push(format!("(Current local time: {now})", now = x.now));
    }
    if !x.life.is_empty() {
        note.push(x.life.to_string());
    }
    if !x.voice.is_empty() {
        let lines: Vec<_> = x.voice.iter().map(|l| format!("「{l}」")).collect();
        note.push(format!("(Things you have said at other times: {}. {})", lines.join(" "), prompt!("context", "Voice samples")));
    }
    if !x.plan.is_empty() {
        note.push(format!("(Your to-do list for the task in progress:\n{plan})", plan = x.plan));
    }
    if !note.is_empty() {
        let mut message = ChatMessage::new("system", note.join("\n"));
        message.has_plan = !x.plan.is_empty();
        out.push(message);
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
            steps: String::new(),
            channel: "role".into(),
        }
    }

    #[test]
    fn user_profile_follows_the_persona() {
        assert_eq!(with_user("p", " \n"), "p", "没有档案就不提");
        let p = with_user("p\n", "男，工程师");
        let chat = assemble("p", &[], 0, &Extras { profile: "男，工程师", ..Default::default() });
        assert_eq!(chat[0].planner_profile, "男，工程师");
        assert!(chat[0].content.starts_with(&p));
        assert!(serde_json::to_value(&chat[0]).unwrap().get("planner_profile").is_none());
        assert!(p.starts_with("p\n\n## About the user\n") && p.ends_with("男，工程师"));
    }

    #[test]
    fn voice_anchors_rotate_and_go_last() {
        let sample = |line: &str, context: &str| crate::role::Voice { line: line.into(), context: context.into(), mood: String::new() };
        let voice = vec![
            sample("句0", "small_talk"),
            sample("句1", "small_talk"),
            sample("关心", "care"),
            sample("办事", "task"),
            sample("爱", "love"),
            sample("回应", "repair"),
        ];
        for (text, line) in [("抱抱我", "爱"), ("我很累，抱抱我", "关心"), ("别抱了", "回应"), ("帮我查进度", "办事")] {
            assert_eq!(anchors(&voice, 1, &[msg(1, "user", text, true)]), [line]);
        }
        assert_eq!(anchors(&voice, 1, &[msg(1, "assistant", "句1", true), msg(2, "user", "我不想你抱我", true)]), ["句0"]);
        assert!(anchors(&[], 9, &[]).is_empty());
        let mut unsafe_fallback = sample("亲近", "");
        unsafe_fallback.mood = "flirty".into();
        assert!(anchors(&[unsafe_fallback], 1, &[msg(1, "user", "好累", true)]).is_empty());
        let legacy = [sample("一", ""), sample("二", ""), sample("三", "")];
        assert_ne!(anchors(&legacy, 1, &[]), anchors(&legacy, 2, &[]));

        let h = vec![msg(1, "user", "在吗", true)];
        let out = assemble("p", &h, 100, &Extras { now: "T", voice: &anchors(&voice, 9, &h), ..Default::default() });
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
        assert!(out[1].content.contains("- pets — the user's cat"));
        assert!(out[1].content.contains("聊过搬家的事。"));
        assert_eq!(out[2].content, "新的");
        // 记忆是空的：也要告诉模型可以记；没有记忆功能：一个字不提
        let empty = assemble("p", &h, 2, &Extras { memory: Some(""), ..Default::default() });
        assert!(empty[1].content.contains("is empty"));
        assert_eq!(assemble("p", &h, 2, &Extras::default()).len(), 2);
        // 技能单独传给编排和办事阶段
        let active = [("weekly".to_string(), "先列提纲。".to_string())];
        let out = assemble("p", &h, 2, &Extras { skills: "- weekly — Write the weekly report", active_skills: &active, ..Default::default() });
        assert!(out[0].skills.contains("- weekly — Write the weekly report") && out[0].skills.contains("/weekly") && out[0].skills.ends_with("先列提纲。"));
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
    fn abilities_plan_and_recent_tool_calls_are_carried() {
        use crate::db::ToolRecord;
        let call = |name: &str, result: &str| ToolRecord {
            name: name.into(),
            args: r#"{"path":"a.md"}"#.into(),
            result: result.into(),
            status: "ok".into(),
            image: None,
            confirmed: false,
        };
        let mut h = vec![msg(1, "user", "读一下", true), msg(2, "assistant", "读了。", true), msg(3, "user", "继续", true)];
        h[1].tools = vec![call("read_file", &"长".repeat(500)), call("write_file", "Saved.")];
        let x = Extras { abilities: "(You cannot run commands.)", plan: "[x] 读\n[ ] 写", ..Default::default() };
        let out = assemble("p", &h, 10_000, &x);
        assert!(out[1].content.starts_with("(You cannot run commands.)"), "能力说明跟在人设后面");
        // 用过工具的回复：先是真实的调用和结果（接口原生的格式），再是她说的话
        let roles: Vec<&str> = out.iter().map(|m| m.role).collect();
        assert_eq!(roles, ["system", "system", "user", "assistant", "tool", "tool", "assistant", "user", "system"]);
        assert_eq!(out[3].tool_calls.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["read_file", "write_file"]);
        assert_eq!(out[4].tool_call_id.as_deref(), Some(out[3].tool_calls[0].id.as_str()));
        assert!(out[4].content.starts_with("长长") && out[4].content.chars().count() <= 401, "结果只带开头");
        assert_eq!(out[6].content, "读了。");
        assert!(out.last().unwrap().has_plan);
        assert!(out.last().unwrap().content.contains("[x] 读\n[ ] 写"));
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

    #[test]
    fn platform_rules_follow_preferences() {
        let base = assemble("p", &[], 100, &Extras::default());
        assert_eq!(base[0].content, format!("p\n\n{PLATFORM_RULES}"));
        let with = assemble("p", &[], 100, &Extras { extra_rules: "  4. Local custom rule.  ", ..Default::default() });
        assert_eq!(with[0].content, format!("p\n\n## User preferences\n4. Local custom rule.\n\n{PLATFORM_RULES}"));
    }
}
