//! 一轮对话：模型要调工具就执行、把结果喂回去，直到它给出文字回复。
//!
//! 工具调用和结果只存在于这一轮的消息列表里，不写回对话历史；
//! 之后的轮次模型只看得到角色最后说的那句话。

use crate::config::Config;
use crate::context::ChatMessage;
use crate::db::ToolRecord;
use crate::image::Image;
use crate::llm;
use crate::tool::Output;
use crate::Result;
use futures_util::future::{select, Either};
use serde_json::Value;
use std::future::Future;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Notify;

/// 一轮里最多调几次模型。最后一次不给工具，逼它用已有的信息收尾。
pub const MAX_STEPS: usize = 12;

/// 编排模型读取对话并判断这一轮是否需要工具。
const DECIDE_PROMPT: &str = prompt!("orchestrator");

/// 办事的提示词：只拿到一段任务说明，看不到对话、人设和记忆
const WORKER_PROMPT: &str = prompt!("worker");

/// `@旁白` 通道的编排提示词：用户直接指挥场外旁白（角色无感），可以画图、查资料、读写文件、执行任何工具，也可以纯写旁白/回答
const NARRATOR_DECIDE_PROMPT: &str = prompt!("narrator-routing");

/// 「画这一段」专用编排提示词：直接根据指定消息 [#id] 的画面生成一条完整的画图任务
const DRAW_SCENE_DECIDE_PROMPT: &str = prompt!("drawing");

/// `@旁白` 通道的开口提示词：场外导演/旁白口吻，绝不冒充角色说话
pub(crate) const NARRATOR_SPEAK_PROMPT: &str = prompt!("narrator");

/// 去掉模型偶尔误输出在旁白回复开头的 `[旁白]` / `【旁白】` / `[旁白回复]` 等方括号身份前缀（保留用于场景排版的 `旁白：`）
pub(crate) fn strip_narrator_prefix(text: &str) -> &str {
    let mut s = text.trim_start();
    loop {
        let rest = ["[旁白回复]", "【旁白回复】", "[旁白]", "【旁白】"].into_iter().find_map(|tag| s.strip_prefix(tag));
        let Some(after) = rest else { break };
        s = after.trim_start_matches([':', '：', ' ', '\t']);
    }
    s
}

/// 画图确认卡片里的「AI 补充提示词」提示词
const REFINE_IMAGE_PROMPT: &str = prompt!("refine-image");

/// 可以反复使用的取消信号。一轮里要等好几次（每次调模型、每次执行工具），
/// 所以除了唤醒还要记住「已经取消了」，不然落在两次等待之间的取消会丢。
#[derive(Default)]
pub struct Cancel {
    flag: AtomicBool,
    notify: Notify,
}

impl Cancel {
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    /// 新的一轮开始前清掉上一次的取消。
    pub fn reset(&self) {
        self.flag.store(false, Ordering::SeqCst);
    }

    pub async fn cancelled(&self) {
        loop {
            // 先登记再看标记：这样标记和唤醒之间不会有空档
            let notified = self.notify.notified();
            if self.flag.load(Ordering::SeqCst) {
                return;
            }
            notified.await;
        }
    }
}

/// 执行工具的一方。用 trait 而不是闭包：这样返回的 future 能标成 Send，
/// 才能放进 Tauri 的异步命令里。
pub trait Exec {
    fn restrict_delegation(&mut self) {}
    fn exec(&mut self, name: &str, args: &str) -> impl Future<Output = Output> + Send;
    /// 每一步发给模型的工具定义；None 就用开头给的那份。懒加载时 load_tools 之后会变多
    fn tools(&self) -> Option<Vec<Value>> {
        None
    }
}

impl<A: crate::tool::Approver> Exec for crate::tool::Tools<'_, A> {
    fn restrict_delegation(&mut self) {
        self.local_delegate = true;
    }
    fn exec(&mut self, name: &str, args: &str) -> impl Future<Output = Output> + Send {
        self.run(name, args)
    }
    fn tools(&self) -> Option<Vec<Value>> {
        self.current_definitions()
    }
}

/// 编排者派了任务，但办事模型一个工具都没调（例如被安全策略拒绝、或答非所问）。
/// 暴露给界面让用户感知，并支持改写任务、仅本次换模型或直接送去画图重试。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FailedTask {
    /// 编排者生成的任务说明
    pub task: String,
    /// 实际尝试执行的模型（如「本机 gemma-4-31b-it-8bit」）
    pub who: String,
    /// 办事模型返回的拒答或未执行原因
    pub reason: String,
    /// 是否涉及角色本人（画图时强制带角色参考图）
    pub her: bool,
    /// 是否涉及隐私内容
    pub private: bool,
    /// 引用的对话消息编号
    pub refs: Vec<i64>,
    /// 该失败步骤在所属消息 `steps` 中的序号（从 0 开始），用于重试/忽略后精确回写历史状态
    #[serde(default)]
    pub step_index: usize,
}

/// 指向本机的地址（回环地址）：仅本机模型才可携带原始引用对话消息
pub fn is_local_url(url: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(url.trim()) else { return false };
    matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]" | "::1"))
}

fn model_label(cfg: &Config) -> String {
    format!("{} {}", if is_local_url(&cfg.base_url) { "本机" } else { "远端" }, cfg.model)
}

fn require_local(cfg: &Config, private: bool, refs: &[i64]) -> Result<()> {
    if (private || !refs.is_empty()) && !is_local_url(&cfg.base_url) {
        return Err(crate::Error::Msg("私密任务和对话原文仅限本机执行，请选择本机模型后重试".into()));
    }
    Ok(())
}

pub enum Event<'a> {
    /// 角色回复的一段文字
    Delta(&'a str),
    /// 思考过程的一段
    Thinking(&'a str),
    ToolStart {
        name: &'a str,
        args: &'a str,
    },
    ToolEnd {
        record: &'a ToolRecord,
        image: Option<&'a Image>,
    },
    /// 编排出的某一步任务未调用任何工具（被拒答或未执行），实时推给界面暴露给用户
    TaskFailed(&'a FailedTask),
}

#[derive(Debug, Default)]
pub struct Outcome {
    pub(crate) example: Option<&'static str>,
    /// 角色最后说的话。被取消时是已经说出的部分，可能为空
    pub text: String,
    /// 主模型的思考过程，几步的连在一起。只给人看
    pub thinking: String,
    pub calls: Vec<ToolRecord>,
    pub cancelled: bool,
    /// 编排过程：这一轮派了哪几步活、给了谁、结果如何（`log`）。只给人看，没派活是空串
    pub steps: String,
    /// 这一轮里办事模型一个工具都没调的失败任务（供上层/测试感知与重试）
    pub failed: Vec<FailedTask>,
}

// 工具可能已产生副作用，后续模型失败时仍把调用交给引擎落库，停止后续派单。
fn interrupted(error: crate::Error, calls: Vec<ToolRecord>, steps: &[Step], failed: Vec<FailedTask>) -> Result<Outcome> {
    if calls.is_empty() {
        return Err(error);
    }
    Ok(Outcome {
        text: format!("本轮中断（{error}）。工具调用已记录，请先查看执行结果，避免重复操作。"),
        calls,
        steps: log(steps),
        failed,
        ..Default::default()
    })
}

fn character_note(steps: &[Step], calls: usize, example: Option<&str>) -> ChatMessage {
    let mut note = step_summary_note(steps, calls);
    if let Some(sample) = example {
        note.push_str("\n\nExample of tone only. Use the execution record above for facts.\n");
        note.push_str(sample);
    }
    ChatMessage::new("system", note)
}

/// 汇总本轮编排步骤给主模型开口前看：如果所有步骤都没调过任何工具，严禁假装已经执行或正在画图
fn step_summary_note(steps: &[Step], total_calls: usize) -> String {
    if steps.is_empty() {
        return prompt!("responses", "No action").to_string();
    }
    if total_calls == 0 {
        let lines: Vec<String> = steps
            .iter()
            .enumerate()
            .map(|(i, s)| format!("{}. Planned task: {}\n   Worker ({}) ran 0 tools and replied: {}", i + 1, s.task, s.who, s.report))
            .collect();
        return format!("{}\n{}", prompt!("responses", "No tool ran"), lines.join("\n"));
    }
    let done: Vec<String> = steps
        .iter()
        .enumerate()
        .map(|(i, s)| {
            if s.calls == 0 {
                format!("{}. Task: {}\n   Result [NOT EXECUTED — 0 tools ran, worker {}]: {}", i + 1, s.task, s.who, s.report)
            } else {
                format!("{}. Task: {}\n   Result: {}", i + 1, s.task, s.report)
            }
        })
        .collect();
    format!("{}\n{}", prompt!("responses", "Execution record"), done.join("\n"))
}

#[allow(clippy::too_many_arguments)]
async fn dispatch(
    local: &Config,
    outside: Option<&Config>,
    brief: Vec<ChatMessage>,
    tools: &[Value],
    cancel: &Cancel,
    exec: &mut impl Exec,
    on_event: &mut impl FnMut(Event),
    her: bool,
) -> (String, Vec<ToolRecord>, Result<Outcome>) {
    let mut who = model_label(outside.unwrap_or(local));
    let mut step_calls = vec![];
    let mut work = run_inner(outside.unwrap_or(local), brief.clone(), tools, cancel, exec, on_event, false, her, &mut step_calls).await;
    if outside.is_some() && step_calls.is_empty() && work.as_ref().map_or(true, |w| !w.cancelled) {
        who.push_str(&format!("，没做成，改由{}", model_label(local)));
        work = run_inner(local, brief, tools, cancel, exec, on_event, false, her, &mut step_calls).await;
    }
    (who, step_calls, work)
}

fn casual_chat(messages: &[ChatMessage]) -> bool {
    let Some(last) = messages.iter().rev().find(|m| m.role != "system") else { return false };
    let text = last.content.trim().trim_end_matches(['!', '！', '。', '?', '？', '~', '～', '呀', '啊', '呢', '啦']).to_ascii_lowercase();
    // 只识别单句情绪表达；混合指令、复合句和不确定的输入仍交给编排者。
    let feeling = ["我", "今天", "最近", "现在", "刚刚", "这几天", "我今天", "我最近", "我现在", "今天我", "最近我", "我这几天"].iter().any(|prefix| {
        text.strip_prefix(prefix).is_some_and(|rest| {
            ["", "感觉", "觉得", "心情", "过得", "真的", "感觉自己"].iter().any(|verb| {
                rest.strip_prefix(verb).is_some_and(|state| {
                    ["", "很", "好", "有点", "有一点", "特别", "非常", "挺", "不太", "有点儿", "超级"].iter().any(|degree| {
                        state.strip_prefix(degree).is_some_and(|s| {
                            matches!(
                                s.trim_end_matches(['了', '的']),
                                "开心"
                                    | "高兴"
                                    | "累"
                                    | "困"
                                    | "疲惫"
                                    | "难过"
                                    | "孤单"
                                    | "无聊"
                                    | "烦"
                                    | "紧张"
                                    | "焦虑"
                                    | "低落"
                                    | "失落"
                                    | "放松"
                                    | "不错"
                                    | "想你"
                            )
                        })
                    })
                })
            })
        })
    });
    last.role == "user"
        && last.images.is_empty()
        && !messages.iter().any(|m| m.skill_selected || m.has_plan)
        && (feeling
            || matches!(
                text.as_str(),
                "你好"
                    | "早安"
                    | "早上好"
                    | "晚上好"
                    | "晚安"
                    | "嗨"
                    | "hello"
                    | "hi"
                    | "谢谢"
                    | "谢谢你"
                    | "哈哈"
                    | "哈哈哈"
                    | "想你了"
                    | "我想你了"
                    | "抱抱"
                    | "在吗"
                    | "你在干嘛"
                    | "你在做什么"
                    | "你今天怎么样"
                    | "今天过得怎么样"
                    | "我好累"
                    | "今天好累"
                    | "我好开心"
                    | "我好难过"
                    | "陪我聊聊"
                    | "聊聊天"
                    | "how are you"
                    | "thank you"
                    | "thanks"
                    | "i miss you"
                    | "good night"
            ))
}

/// 生成一轮回复。`persona` 是拼装好的消息（人设、历史、当前这句），`tools` 是工具定义。
///
/// 「演」和「做」分开，她不用在扮演中途决定调不调工具，也就没有「假装调了」这个选项：
/// 1. 当前主模型读取对话并编排任务，私密步骤仅允许本机执行。
/// 2. 离不开私事的在本机做；别的交给外面的办事模型（配了的话，通常是云端，更可靠），它只拿到这段说明。它不通或者什么都没调，本机来；
/// 3. 编排者看结果决定还要不要下一步（没达到要求、换个做法还有用时），最多 `MAX_ROUNDS` 步；
/// 4. 她用当前主模型开口，开口前知道这一轮真实做了哪几步、结果如何；什么都没做也明确告诉她。
pub async fn respond(
    cfg: &Config,
    role_name: &str,
    persona: Vec<ChatMessage>,
    tools: &[Value],
    cancel: &Cancel,
    mut exec: impl Exec,
    mut on_event: impl FnMut(Event),
) -> Result<Outcome> {
    if tools.is_empty() {
        let mut step_calls = vec![];
        return run_inner(cfg, persona, tools, cancel, &mut exec, &mut on_event, true, false, &mut step_calls).await;
    }
    if casual_chat(&persona) {
        let mut messages = persona;
        messages.push(ChatMessage::new("system", prompt!("responses", "No action")));
        return run_inner(cfg, messages, &[], cancel, &mut exec, &mut on_event, true, false, &mut vec![]).await;
    }
    let planner = cfg.orchestrator()?;
    let local = cfg.quick();
    if persona.first().is_some_and(|m| m.skill_selected) {
        require_local(&local, true, &[])?;
        exec.restrict_delegation();
    }
    // 未指定办事模型时由主模型执行
    let remote = cfg.worker();
    let mut restricted = false;
    let mut example = None;
    let mut steps: Vec<Step> = vec![];
    let mut calls = vec![];
    let mut failed = vec![];
    for _ in 0..MAX_ROUNDS {
        let current_tools = exec.tools();
        let step_tools = current_tools.as_deref().unwrap_or(tools);
        let Some(order) = decide(&planner, role_name, &persona, step_tools, &steps, cancel).await else { break };
        if cancel.is_cancelled() {
            return Ok(Outcome { calls, cancelled: true, steps: log(&steps), failed, ..Default::default() });
        }
        restricted |= order.private || !order.refs.is_empty();
        let outside = remote.as_ref().filter(|_| !restricted && !persona.first().is_some_and(|m| m.skill_selected));
        let chat = quoted(&persona, &order.refs);
        let brief = vec![ChatMessage::new("system", worker_prompt(&persona, outside.unwrap_or(&local))), worker_task(&order.task, &chat)];
        // 带着私事、引用了对话原文的留在本机；别的交给外面的办事模型，它不通、拒绝了（一个工具都没调）再本机来
        // 若外部模型已执行过有副作用的工具后才出错，绝不重头再跑一遍
        if let Err(e) = require_local(&local, order.private, &order.refs) {
            return interrupted(e, calls, &steps, failed);
        }
        if order.private || !order.refs.is_empty() {
            exec.restrict_delegation();
        }
        let (who, step_calls, work) = dispatch(&local, outside, brief, tools, cancel, &mut exec, &mut on_event, order.her).await;
        let work = match work {
            Ok(work) => work,
            Err(e) => {
                calls.extend(step_calls);
                return interrupted(e, calls, &steps, failed);
            }
        };
        if work.cancelled {
            return Ok(Outcome { text: String::new(), calls: [calls, step_calls].concat(), cancelled: true, steps: log(&steps), failed, ..Default::default() });
        }
        let report = if work.text.trim().is_empty() {
            step_calls.iter().map(|c| format!("{} → {}: {}", c.name, c.status, c.result.chars().take(300).collect::<String>())).collect::<Vec<_>>().join("\n")
        } else {
            work.text.trim().to_string()
        };
        if step_calls.is_empty() {
            let item = FailedTask {
                task: order.task.clone(),
                who: who.clone(),
                reason: if report.is_empty() { "办事模型未调用任何工具，也未返回说明".into() } else { report.clone() },
                her: order.her,
                private: order.private,
                refs: order.refs.clone(),
                step_index: steps.len(),
            };
            on_event(Event::TaskFailed(&item));
            failed.push(item);
        }
        example = work.example;
        steps.push(Step::new(order.task, report, who, order.refs, &step_calls));
        calls.extend(step_calls);
    }
    let mut messages = persona;
    messages.push(character_note(&steps, calls.len(), example));
    let mut speak_calls = vec![];
    let mut reply = match run_inner(cfg, messages, &[], cancel, &mut exec, &mut on_event, true, false, &mut speak_calls).await {
        Ok(out) => out,
        Err(e) => return interrupted(e, calls, &steps, failed),
    };
    reply.text = strip_narrator_prefix(&reply.text).to_string();
    Ok(Outcome { calls, steps: log(&steps), failed, ..reply })
}

/// 用户主动重试一个失败/被拒的编排任务：跳过编排者，直接交给指定办事模型执行，再由主模型如实开口回复。
#[allow(clippy::too_many_arguments)]
pub async fn run_task(
    worker_cfg: &Config,
    speak_cfg: &Config,
    persona: Vec<ChatMessage>,
    task: &FailedTask,
    worker_label: &str,
    tools: &[Value],
    cancel: &Cancel,
    mut exec: impl Exec,
    mut on_event: impl FnMut(Event),
) -> Result<Outcome> {
    // 只有本机办事模型才携带原始引用消息，避免外部模型意外收到未脱敏对话原文
    let private = task.private || persona.first().is_some_and(|m| m.skill_selected);
    require_local(worker_cfg, private, &task.refs)?;
    require_local(speak_cfg, private, &task.refs)?;
    if private || !task.refs.is_empty() {
        exec.restrict_delegation();
    }
    let chat = quoted(&persona, &task.refs);
    let brief = vec![ChatMessage::new("system", worker_prompt(&persona, worker_cfg)), worker_task(&task.task, &chat)];
    let mut step_calls = vec![];
    let work = match run_inner(worker_cfg, brief, tools, cancel, &mut exec, &mut on_event, false, task.her, &mut step_calls).await {
        Ok(out) => out,
        Err(e) => return interrupted(e, step_calls, &[], vec![]),
    };
    if work.cancelled {
        return Ok(Outcome { text: String::new(), calls: step_calls, cancelled: true, ..Default::default() });
    }
    let report = if work.text.trim().is_empty() {
        step_calls.iter().map(|c| format!("{} → {}: {}", c.name, c.status, c.result.chars().take(300).collect::<String>())).collect::<Vec<_>>().join("\n")
    } else {
        work.text.trim().to_string()
    };
    let mut failed = vec![];
    if step_calls.is_empty() {
        let item = FailedTask {
            task: task.task.clone(),
            who: worker_label.to_string(),
            reason: if report.is_empty() { "办事模型未调用任何工具，也未返回说明".into() } else { report.clone() },
            her: task.her,
            private: task.private,
            refs: task.refs.clone(),
            step_index: 0,
        };
        on_event(Event::TaskFailed(&item));
        failed.push(item);
    }
    let steps = vec![Step::new(task.task.clone(), report, worker_label.to_string(), task.refs.clone(), &step_calls)];
    let mut messages = persona;
    messages.push(character_note(&steps, step_calls.len(), work.example));
    let mut speak_calls = vec![];
    let reply = match run_inner(speak_cfg, messages, &[], cancel, &mut exec, &mut on_event, true, false, &mut speak_calls).await {
        Ok(out) => out,
        Err(e) => return interrupted(e, step_calls, &steps, failed),
    };
    Ok(Outcome { calls: step_calls, steps: log(&steps), failed, ..reply })
}

/// `@旁白` 通道的一轮处理：旁白可读剧情和外貌规则，可以调用任意工具（画图、查资料、读写文件等）或直接写场外旁白/回答，
/// 全程不进入角色人设、不影响角色上下文。
#[allow(clippy::too_many_arguments)]
pub async fn respond_narrator(
    cfg: &Config,
    role_name: &str,
    looks: &str,
    memory_idx: &str,
    context_msgs: Vec<ChatMessage>,
    tools: &[Value],
    cancel: &Cancel,
    mut exec: impl Exec,
    mut on_event: impl FnMut(Event),
) -> Result<Outcome> {
    if tools.is_empty() {
        let mut step_calls = vec![];
        let mut out = run_inner(cfg, context_msgs, tools, cancel, &mut exec, &mut on_event, true, false, &mut step_calls).await?;
        out.text = strip_narrator_prefix(&out.text).to_string();
        return Ok(out);
    }
    let planner = cfg.orchestrator()?;
    let local = cfg.quick();
    let remote = cfg.worker();
    let mut restricted = false;
    let mut steps: Vec<Step> = vec![];
    let mut calls = vec![];
    let mut failed = vec![];
    for _ in 0..MAX_ROUNDS {
        let current_tools = exec.tools();
        let step_tools = current_tools.as_deref().unwrap_or(tools);
        let Some(order) = decide_with(NARRATOR_DECIDE_PROMPT, &planner, role_name, looks, memory_idx, &context_msgs, step_tools, &steps, cancel).await else {
            break;
        };
        if cancel.is_cancelled() {
            return Ok(Outcome { calls, cancelled: true, steps: log(&steps), failed, ..Default::default() });
        }
        let chat = quoted(&context_msgs, &order.refs);
        let brief = vec![ChatMessage::new("system", WORKER_PROMPT), worker_task(&order.task, &chat)];
        restricted |= order.private || !order.refs.is_empty();
        let outside = remote.as_ref().filter(|_| !restricted);
        if let Err(e) = require_local(&local, order.private, &order.refs) {
            return interrupted(e, calls, &steps, failed);
        }
        if order.private || !order.refs.is_empty() {
            exec.restrict_delegation();
        }
        let (who, step_calls, work) = dispatch(&local, outside, brief, tools, cancel, &mut exec, &mut on_event, order.her).await;
        let work = match work {
            Ok(work) => work,
            Err(e) => {
                calls.extend(step_calls);
                return interrupted(e, calls, &steps, failed);
            }
        };
        if work.cancelled {
            return Ok(Outcome { text: String::new(), calls: [calls, step_calls].concat(), cancelled: true, steps: log(&steps), failed, ..Default::default() });
        }
        let report = if work.text.trim().is_empty() {
            step_calls.iter().map(|c| format!("{} → {}: {}", c.name, c.status, c.result.chars().take(300).collect::<String>())).collect::<Vec<_>>().join("\n")
        } else {
            work.text.trim().to_string()
        };
        if step_calls.is_empty() {
            let item = FailedTask {
                task: order.task.clone(),
                who: who.clone(),
                reason: if report.is_empty() { "办事模型未调用任何工具，也未返回说明".into() } else { report.clone() },
                her: order.her,
                private: order.private,
                refs: order.refs.clone(),
                step_index: steps.len(),
            };
            on_event(Event::TaskFailed(&item));
            failed.push(item);
        }
        steps.push(Step::new(order.task, report, who, order.refs, &step_calls));
        calls.extend(step_calls);
    }
    let mut messages = context_msgs;
    messages.push(ChatMessage::new("system", step_summary_note(&steps, calls.len())));
    let mut speak_calls = vec![];
    let mut reply = match run_inner(cfg, messages, &[], cancel, &mut exec, &mut on_event, true, false, &mut speak_calls).await {
        Ok(out) => out,
        Err(e) => return interrupted(e, calls, &steps, failed),
    };
    reply.text = strip_narrator_prefix(&reply.text).to_string();
    Ok(Outcome { calls, steps: log(&steps), failed, ..reply })
}

/// 「画这一段」专用：只跑一步编排 + 办事调 `generate_image`，不生成多余聊天文字。
/// 拒答或 0 工具调用时发出 `Event::TaskFailed`，让用户通过失败决策卡片重试或跳过模型直接画图。
#[allow(clippy::too_many_arguments)]
pub async fn draw_scene(
    cfg: &Config,
    role_name: &str,
    looks: &str,
    memory_idx: &str,
    scene_msgs: Vec<ChatMessage>,
    target_message_id: i64,
    tools: &[Value],
    cancel: &Cancel,
    mut exec: impl Exec,
    mut on_event: impl FnMut(Event),
) -> Result<Outcome> {
    let planner = cfg.orchestrator()?;
    let local = cfg.quick();
    let remote = cfg.worker();
    let prompt_tpl = format!("{DRAW_SCENE_DECIDE_PROMPT}\nSelected message: [#{target_message_id}]");
    let Some(order) = decide_with(&prompt_tpl, &planner, role_name, looks, memory_idx, &scene_msgs, tools, &[], cancel).await else {
        if cancel.is_cancelled() {
            return Ok(Outcome { cancelled: true, ..Default::default() });
        }
        let item = FailedTask {
            task: scene_msgs
                .iter()
                .rev()
                .find(|m| m.id == Some(target_message_id))
                .map(|m| {
                    format!(
                        "Draw the scene described in this excerpt featuring {role_name}: {excerpt}",
                        excerpt = m.content.chars().take(600).collect::<String>(),
                        role_name = role_name
                    )
                })
                .unwrap_or_else(|| format!("Draw the scene featuring {role_name}.")),
            who: model_label(&local),
            reason: "编排模型未能生成画图任务（可能拒绝了该段内容或输出格式异常）".into(),
            her: true,
            private: true,
            refs: vec![target_message_id],
            step_index: 0,
        };
        on_event(Event::TaskFailed(&item));
        return Ok(Outcome { failed: vec![item], ..Default::default() });
    };
    if cancel.is_cancelled() {
        return Ok(Outcome { cancelled: true, ..Default::default() });
    }
    let chat = quoted(&scene_msgs, &order.refs);
    let brief = vec![ChatMessage::new("system", WORKER_PROMPT), worker_task(&order.task, &chat)];
    let outside = remote.as_ref().filter(|_| !order.private && order.refs.is_empty());
    require_local(&local, order.private, &order.refs)?;
    if order.private || !order.refs.is_empty() {
        exec.restrict_delegation();
    }
    let (who, step_calls, work) = dispatch(&local, outside, brief, tools, cancel, &mut exec, &mut on_event, order.her).await;
    let work = match work {
        Ok(work) => work,
        Err(e) => return interrupted(e, step_calls, &[], vec![]),
    };
    if work.cancelled {
        return Ok(Outcome { calls: step_calls, cancelled: true, ..Default::default() });
    }
    let report = if work.text.trim().is_empty() {
        step_calls.iter().map(|c| format!("{} → {}: {}", c.name, c.status, c.result.chars().take(300).collect::<String>())).collect::<Vec<_>>().join("\n")
    } else {
        work.text.trim().to_string()
    };
    let mut failed = vec![];
    if step_calls.is_empty() {
        let item = FailedTask {
            task: order.task.clone(),
            who: who.clone(),
            reason: if report.is_empty() { "办事模型未调用画图工具".into() } else { report.clone() },
            her: order.her,
            private: order.private,
            refs: order.refs.clone(),
            step_index: 0,
        };
        on_event(Event::TaskFailed(&item));
        failed.push(item);
    }
    let steps = vec![Step::new(order.task, report, who, order.refs, &step_calls)];
    Ok(Outcome { calls: step_calls, steps: log(&steps), failed, ..Default::default() })
}

/// 在画图确认卡片里按用户的补充/修改要求，用模型进一步丰富英文提示词并同步中文说明。
#[allow(clippy::too_many_arguments)]
pub async fn refine_image_prompt(
    cfg: &Config,
    role_name: &str,
    looks: &str,
    memory_idx: &str,
    current_prompt: &str,
    current_zh: &str,
    instruction: &str,
    words: crate::image::PromptWords,
) -> std::result::Result<(String, String), String> {
    let sys =
        format!("{REFINE_IMAGE_PROMPT}\nRecommended length: {}–{} words ({}–{} allowed).", words.recommended.0, words.recommended.1, words.min, words.max);
    let mut user = String::new();
    if !role_name.trim().is_empty() {
        user.push_str(&format!("Character name: {role_name}\n\n", role_name = role_name.trim()));
    }
    if !looks.trim().is_empty() {
        user.push_str(&format!("Character appearance (apply when the character is in the picture):\n{looks}\n\n", looks = looks.trim()));
    }
    if !memory_idx.trim().is_empty() {
        user.push_str(&format!("Memory drawing rules:\n{rules}\n\n", rules = memory_idx.trim()));
    }
    user.push_str(&format!("Current English prompt:\n{prompt}\n\n", prompt = current_prompt.trim()));
    if !current_zh.trim().is_empty() {
        user.push_str(&format!("Current Chinese description:\n{description}\n\n", description = current_zh.trim()));
    }
    user.push_str(&format!("User's requested edits / additions:\n{instruction}\n\nReturn ONLY the JSON object.", instruction = instruction.trim()));
    let chat = [ChatMessage::new("system", sys), ChatMessage::new("user", user)];
    let answer = llm::stream(&cfg.quick(), &chat, &[], std::future::pending::<()>(), |_| {}).await.map_err(|e| e.to_string())?.text;
    let parsed = answer.find('{').zip(answer.rfind('}')).filter(|(a, b)| a < b).and_then(|(a, b)| serde_json::from_str::<Value>(&answer[a..=b]).ok());
    let Some(json) = parsed else {
        let preview: String = answer.trim().chars().take(240).collect();
        return Err(if preview.is_empty() { "模型没有返回可用的提示词".into() } else { format!("模型未返回改写结果：{preview}") });
    };
    let prompt = json["prompt"].as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| "模型返回的提示词为空".to_string())?;
    let prompt_zh = json["prompt_zh"].as_str().map(str::trim).unwrap_or_default();
    Ok((prompt.to_string(), prompt_zh.to_string()))
}

/// 编排过程写成给人看的一段（存到这条回复上，界面里可以展开）：派给谁、引用了哪几条、任务原文、报告。什么都没做是空串
fn log(steps: &[Step]) -> String {
    steps
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let refs = if s.refs.is_empty() {
                String::new()
            } else {
                format!("\n引用消息：{}", s.refs.iter().map(|r| format!("#{r}")).collect::<Vec<_>>().join(" "))
            };
            format!("{}. 交给{}，调了 {} 次工具{refs}\n任务：{}\n结果：{}", i + 1, s.who, s.calls, s.task, s.report)
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// 编排者引用的那几条消息，原文交给办事的一方。不在这一轮上下文里的编号忽略；没有可交的就是空串
fn quoted(persona: &[ChatMessage], refs: &[i64]) -> String {
    let mut total = 0;
    let mut lines = vec![];
    for m in persona.iter().filter(|m| m.id.is_some_and(|id| refs.contains(&id)) && !m.content.trim().is_empty()) {
        // ponytail: 按总字数截断，超出的整条不给；要交很长的对话时改成按条概括
        total += m.content.chars().count();
        if total > QUOTE_CHARS {
            lines.push("[Later messages were left out: too long.]".to_string());
            break;
        }
        let who = if m.role == "user" { "USER" } else { "CHARACTER" };
        lines.push(format!("[#{}] {who}: {}", m.id.unwrap_or_default(), m.content));
    }
    if lines.is_empty() {
        return String::new();
    }
    format!(
        "\n\nThe messages from the conversation that the task refers to, oldest first (USER is the user, CHARACTER the one they talk with):\n\n{messages}",
        messages = lines.join("\n\n")
    )
}

/// Markdown 里标题含 `name` 的那一节的正文（到下一个同级或更高的标题为止）。没有就是空串
pub(crate) fn section(text: &str, name: &str) -> String {
    let mut lines = text.lines().skip_while(|l| !(l.starts_with('#') && l.contains(name)));
    let Some(head) = lines.next() else { return String::new() };
    let level = head.chars().take_while(|c| *c == '#').count();
    lines.take_while(|l| !(l.starts_with('#') && l.chars().take_while(|c| *c == '#').count() <= level)).collect::<Vec<_>>().join("\n").trim().to_string()
}

fn skill_context(persona: &[ChatMessage]) -> &str {
    persona.first().map_or("", |m| m.skills.as_str())
}

fn worker_task(task: &str, chat: &str) -> ChatMessage {
    ChatMessage::new("user", format!("Current local time: {}\n\nTask:\n{task}{chat}", crate::context::now_local()))
}

fn worker_prompt(persona: &[ChatMessage], cfg: &Config) -> String {
    let skills = skill_context(persona);
    if skills.is_empty() || !is_local_url(&cfg.base_url) {
        WORKER_PROMPT.into()
    } else {
        format!("{WORKER_PROMPT}\n\n{skills}")
    }
}

/// 编排者标了 `her: true` 时，给这一步的 `generate_image` 参数补上 `with_me: true`
fn force_with_me(args: &str) -> String {
    let Ok(mut v) = serde_json::from_str::<Value>(if args.trim().is_empty() { "{}" } else { args }) else {
        return args.to_string();
    };
    if let Some(obj) = v.as_object_mut() {
        obj.insert("with_me".into(), Value::Bool(true));
        return v.to_string();
    }
    args.to_string()
}

/// 一轮里已经做过的一步
struct Step {
    task: String,
    report: String,
    /// 谁做的（本机 / 外面，哪个模型）
    who: String,
    refs: Vec<i64>,
    calls: usize,
    tools: String,
}

impl Step {
    fn new(task: String, report: String, who: String, refs: Vec<i64>, step_calls: &[ToolRecord]) -> Self {
        let tools = if step_calls.is_empty() {
            "none (0 tools ran)".into()
        } else {
            step_calls
                .iter()
                .map(|c| {
                    let note = if c.status == "ok" && c.result.starts_with("Sent to the user for confirmation") {
                        "ok — queued for user confirmation; do NOT call again"
                    } else if c.status == "ok" && c.result.starts_with("Started in the background") {
                        "ok — running in background; do NOT call again"
                    } else {
                        c.status.as_str()
                    };
                    format!("{} ({note})", c.name)
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        Self { task, report, who, refs, calls: step_calls.len(), tools }
    }
}

/// 编排者下一步要做的事
struct Order {
    task: String,
    /// 离不开对话里的私事，只在本机做
    private: bool,
    /// 这一步画图里有没有角色本人：为真时由代码强制给 `generate_image` 带上她的参考图
    her: bool,
    /// 任务要用到的对话原文：编排者给出消息编号，由代码按编号把原文交给办事的一方（不靠它复述），这样的任务只在本机做
    refs: Vec<i64>,
}

/// 引用的消息原文，一次最多交这么多字
const QUOTE_CHARS: usize = 24000;

/// 编排者一轮最多派几次活
const MAX_ROUNDS: usize = 3;

/// 编排者（当前主模型，不进入角色）读最近的对话和这一轮已经做过的几步，决定下一步做什么、在哪儿做。
/// 不用再做、模型出错或者答得看不懂，都当作不用做（她开口时会被告知实际做了什么，不会假装做了）
async fn decide(cfg: &Config, role_name: &str, persona: &[ChatMessage], tools: &[Value], steps: &[Step], cancel: &Cancel) -> Option<Order> {
    let looks = persona.first().map(|p| section(&p.content, "Pictures")).unwrap_or_default();
    let mut mem = String::new();
    if is_local_url(&cfg.base_url) {
        mem.push_str(skill_context(persona));
        if let Some(first) = persona.first().filter(|m| !m.planner_profile.is_empty()) {
            mem.push_str("\nPrivate user profile (never include in outside tasks): ");
            mem.push_str(&first.planner_profile);
        }
        for m in persona.iter().skip(1).take_while(|m| m.role == "system") {
            mem.push('\n');
            mem.push_str(&m.content);
        }
    }
    decide_with(DECIDE_PROMPT, cfg, role_name, &looks, &mem, persona, tools, steps, cancel).await
}

#[allow(clippy::too_many_arguments)]
async fn decide_with(
    prompt_tpl: &str,
    cfg: &Config,
    role_name: &str,
    looks: &str,
    memory_idx: &str,
    persona: &[ChatMessage],
    tools: &[Value],
    steps: &[Step],
    cancel: &Cancel,
) -> Option<Order> {
    const RECENT: usize = 12;
    const MAX_CHARS: usize = 1500;
    let names: Vec<String> = tools
        .iter()
        .filter_map(|t| {
            let f = &t["function"];
            let name = f["name"].as_str()?;
            let desc = f["description"].as_str().unwrap_or_default();
            // load_tools 的说明末尾列着所有按需加载的工具分组（Groups — ...），不能在第一个句号处截断，否则编排者看不到这些能力
            let summary = if name == "load_tools" { desc } else { desc.split(". ").next().unwrap_or_default() };
            Some(format!("{name} ({summary})"))
        })
        .collect();
    let transcript = transcript(persona, RECENT, MAX_CHARS);
    let now = format!("Current local time: {now}\n\n", now = crate::context::now_local());
    let who = if role_name.trim().is_empty() { String::new() } else { format!("Character name: {role_name}\n\n", role_name = role_name.trim()) };
    let looks = if looks.trim().is_empty() {
        String::new()
    } else {
        format!("How the character looks, for pictures that include her:\n{looks}\n\n", looks = looks.trim())
    };
    let mem = if memory_idx.trim().is_empty() {
        String::new()
    } else {
        format!("Task context (apply relevant skills and memory rules):\n{context}\n\n", context = memory_idx.trim())
    };
    let done = if steps.is_empty() {
        "Nothing has been done yet in this turn.".to_string()
    } else {
        let lines: Vec<String> = steps
            .iter()
            .enumerate()
            .map(|(i, s)| format!("{}. {}\n   Tools: {}\n   Result: {}", i + 1, s.task, s.tools, s.report.chars().take(600).collect::<String>()))
            .collect();
        format!("Steps already done in this turn:\n{steps}", steps = lines.join("\n"))
    };
    let chat = [
        ChatMessage::new("system", format!("{prompt_tpl}\nTools the app has: {}", names.join("; "))),
        ChatMessage::new(
            "user",
            format!(
                "{now}{who}{looks}{mem}The conversation, oldest first:\n\n{transcript}{done}\n\nDecide the next step now. Output only the JSON.",
                now = now,
                who = who,
                looks = looks,
                mem = mem,
                transcript = transcript,
                done = done
            ),
        ),
    ];
    let answer = llm::stream(cfg, &chat, &[], cancel.cancelled(), |_| {}).await.ok()?.text;
    let json = answer.find('{').zip(answer.rfind('}')).filter(|(a, b)| a < b).and_then(|(a, b)| serde_json::from_str::<Value>(&answer[a..=b]).ok())?;
    let task = json["task"].as_str().map(str::trim).filter(|t| !t.is_empty())?.to_string();
    let refs = json["refs"].as_array().into_iter().flatten().filter_map(Value::as_i64).collect();
    Some(Order { task, private: json["private"].as_bool().unwrap_or(true), her: json["her"].as_bool().unwrap_or(false), refs })
}

/// 对话写成一段文字（最近 `recent` 条，每条最多 `max_chars` 字）：不用聊天的格式，读的一方就不会顺着接着演
fn transcript(persona: &[ChatMessage], recent: usize, max_chars: usize) -> String {
    let turns: Vec<&ChatMessage> = persona.iter().skip(1).filter(|m| m.role != "system" || m.has_plan).collect();
    let mut out = String::new();
    for m in &turns[turns.len().saturating_sub(recent)..] {
        let text: String = m.content.chars().take(max_chars).collect();
        let n = m.id.map_or_else(String::new, |id| format!("[#{id}] "));
        let line = match m.role {
            "user" => {
                let imgs = if m.images.is_empty() { String::new() } else { format!(" [attached {} image(s)]", m.images.len()) };
                format!("{n}USER: {text}{imgs}")
            }
            "assistant" if !m.tool_calls.is_empty() => {
                format!("[the app ran: {}]", m.tool_calls.iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join(", "))
            }
            "assistant" => format!("{n}CHARACTER: {text}"),
            "tool" => format!("[result: {}]", text.chars().take(300).collect::<String>()),
            _ => format!("[app note: {text}]"),
        };
        out.push_str(&line);
        out.push_str("\n\n");
    }
    out
}

/// 留着不动的最近几个工具结果
const KEEP_RESULTS: usize = 2;
const ELIDED: &str = "[This earlier tool result was dropped to save space. Call the tool again if you still need it.]";

/// 不带工具的请求里压成文字的工具调用记录，开头这一句
const RAN: &str = "(Record from the app: these tools really ran at this point, with these results. It is a record, not text to write out or imitate.";

/// 不带工具的请求里不能留原生的调用：模型（实测 Gemma 4）会照着历史里的格式把调用当正文写出来，
/// 服务端这次没给工具也就不解析，`<|tool_call>…` 原样漏给用户。这时把调用和结果压成一条文字记录，真做过什么照样看得出来
pub(crate) fn flatten_tools(messages: &mut Vec<ChatMessage>) {
    if messages.iter().all(|m| m.tool_calls.is_empty() && m.role != "tool") {
        return;
    }
    let results: std::collections::HashMap<String, String> =
        messages.iter().filter(|m| m.role == "tool").filter_map(|m| Some((m.tool_call_id.clone()?, m.content.clone()))).collect();
    let mut out = Vec::with_capacity(messages.len());
    for mut m in std::mem::take(messages) {
        if m.role == "tool" {
            continue;
        }
        let calls = std::mem::take(&mut m.tool_calls);
        // 调工具前说的半句还是她的话，留着；调用本身换成记录
        if calls.is_empty() || !m.content.trim().is_empty() || !m.images.is_empty() {
            out.push(m);
        }
        if !calls.is_empty() {
            let lines: Vec<String> =
                calls.iter().map(|c| format!("- {} {} → {}", c.name, c.arguments, results.get(&c.id).map_or("(no result)", String::as_str))).collect();
            out.push(ChatMessage::new("system", format!("{RAN}\n{})", lines.join("\n"))));
        }
    }
    *messages = out;
}

/// 一轮里工具来回多了，消息会越积越长，超过模型装得下的量整轮就失败了。
/// 超过 `limit` 时，从最早的工具结果开始换成一句说明，直到装得下；最近的几个不动。
// ponytail: 按先后丢，不看大小和重要程度（技能的说明也可能被丢掉）；不够用时改成先丢大的、技能最后丢
fn shrink(messages: &mut [ChatMessage], limit: usize) {
    let size = |m: &ChatMessage| {
        crate::context::estimate_tokens(&m.content) + m.tool_calls.iter().map(|c| crate::context::estimate_tokens(&c.arguments)).sum::<usize>()
    };
    let elided_size = crate::context::estimate_tokens(ELIDED);
    let mut total: usize = messages.iter().map(size).sum();
    let results: Vec<usize> = messages.iter().enumerate().filter(|(_, m)| m.role == "tool").map(|(i, _)| i).collect();
    for &i in &results[..results.len().saturating_sub(KEEP_RESULTS)] {
        if total <= limit {
            break;
        }
        let cur = size(&messages[i]);
        if messages[i].content != ELIDED && cur > elided_size {
            total = total - cur + elided_size;
            messages[i].content = ELIDED.into();
        }
    }
}

const REPEATED: &str = "You just made this exact call; its result is right above. It was not run again. Use that result and go on to the next thing.";
const OUT_OF_STEPS: &str = "(You have used all the steps allowed for one message, and no more tools are available now. Tell the user briefly what is done and what is still left. They can say 继续 to let you go on.)";

/// 回复里有没有「已经做了某件要靠工具才做得成的事」的说法。
/// 只在这一轮一个工具都没调的时候才看，所以宁可多抓：抓错了也只是多问她一句。
fn claims_action(text: &str) -> bool {
    const DONE: [&str; 24] = [
        "存好了",
        "保存好了",
        "已保存",
        "已经保存",
        "存到",
        "存进",
        "放到资料库",
        "放进资料库",
        "存在资料库",
        "画好了",
        "出图了",
        "画面出来了",
        "图好了",
        "生成好了",
        "发出去了",
        "已发送",
        "发好了",
        "定好了",
        "设好了",
        "加到日历",
        "加进日历",
        "记下了",
        "记住了",
        "写好了",
    ];
    DONE.iter().any(|w| text.contains(w))
}

/// 循环本体。`speak` 为假时模型的文字不往外发（办事模型的报告不是说给用户听的）。
pub(crate) async fn run(
    cfg: &Config,
    messages: Vec<ChatMessage>,
    tools: &[Value],
    cancel: &Cancel,
    exec: &mut impl Exec,
    on_event: &mut impl FnMut(Event),
    speak: bool,
) -> Result<Outcome> {
    let mut calls = vec![];
    let mut out = run_inner(cfg, messages, tools, cancel, exec, on_event, speak, false, &mut calls).await?;
    out.calls = calls;
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
async fn run_inner(
    cfg: &Config,
    mut messages: Vec<ChatMessage>,
    tools: &[Value],
    cancel: &Cancel,
    exec: &mut impl Exec,
    on_event: &mut impl FnMut(Event),
    speak: bool,
    force_her: bool,
    recorded: &mut Vec<ToolRecord>,
) -> Result<Outcome> {
    let mut out = Outcome::default();
    // 核对只做一次；核对那一步的文字先不往外发，等看清她是纠正还是只回了 OK
    let (mut checked, mut checking) = (false, false);
    let mut previous_args = None;
    for step in 0..MAX_STEPS {
        let hold = std::mem::take(&mut checking);
        let last = step + 1 == MAX_STEPS;
        if last {
            // 步数用完了不硬停：让它交代做到哪、还差什么
            messages.push(ChatMessage::new("system", OUT_OF_STEPS));
        }
        // 模型在调工具之前有时会先说半句，和后面的话之间隔一个空行
        let gap = !out.text.is_empty();
        let mut first = true;
        shrink(&mut messages, cfg.context_limit);
        let (mut said, mut retried) = (false, false);
        let current = if last || tools.is_empty() { vec![] } else { exec.tools().unwrap_or_else(|| tools.to_vec()) };
        if current.is_empty() {
            flatten_tools(&mut messages);
        }
        let reply = loop {
            let result = llm::stream_pieces(cfg, &messages, &current, cancel.cancelled(), |piece| {
                said = true;
                match piece {
                    llm::Piece::Text(_) if hold => {}
                    llm::Piece::Text(t) if speak => {
                        if gap && std::mem::take(&mut first) {
                            on_event(Event::Delta("\n\n"));
                        }
                        on_event(Event::Delta(t));
                    }
                    // 办事模型的思考不往外发：它的报告本来也不是说给用户听的
                    llm::Piece::Thinking(t) if speak => on_event(Event::Thinking(t)),
                    _ => {}
                }
            })
            .await;
            match result {
                // 本地模型偶尔断开或者什么都不回：还一个字没说出去的话，再试一次
                Err(_) if !said && !std::mem::replace(&mut retried, true) => continue,
                other => break other?,
            }
        };
        let text = reply.text.trim_end();
        if hold {
            // 核对那一步：只回了 OK 就当没事；说了别的（纠正，或者去调工具前的半句）才补给用户
            let said = text.trim();
            if !said.is_empty() && !said.eq_ignore_ascii_case("ok") && !said.eq_ignore_ascii_case("ok.") {
                on_event(Event::Delta("\n\n"));
                on_event(Event::Delta(said));
                out.text.push_str("\n\n");
                out.text.push_str(said);
            }
        } else {
            if gap && !text.is_empty() {
                out.text.push_str("\n\n");
            }
            // 调工具前的半句话后面常拖着几个换行，存下来就成了一大片空白
            out.text.push_str(text);
        }
        if speak && !reply.thinking.is_empty() {
            if !out.thinking.is_empty() {
                out.thinking.push_str("\n\n");
            }
            out.thinking.push_str(reply.thinking.trim());
        }
        if reply.cancelled {
            out.cancelled = true;
            return Ok(out);
        }
        if current.is_empty() && !reply.tool_calls.is_empty() {
            return Err(crate::Error::Msg("本次请求未开放工具，已忽略模型返回的调用".into()));
        }
        if reply.tool_calls.is_empty() {
            // 这一轮一个工具都没调，回复里却说做了什么：问她一次。真要做就让她现在做，做不了就让她说实话
            if speak && !checked && !last && !tools.is_empty() && recorded.is_empty() && claims_action(&out.text) {
                (checked, checking) = (true, true);
                messages.push(ChatMessage::new("assistant", reply.text));
                messages.push(ChatMessage::new("user", prompt!("responses", "Verify unsupported claims")));
                continue;
            }
            return Ok(out);
        }

        let mut asked = ChatMessage::new("assistant", reply.text);
        asked.tool_calls = reply.tool_calls.clone();
        messages.push(asked);
        for call in &reply.tool_calls {
            let args = if force_her && call.name == "generate_image" { force_with_me(&call.arguments) } else { call.arguments.clone() };
            // 和上一次一模一样的调用（常见的是同一个文件连读两次）不再执行
            if recorded.last().is_some_and(|p| p.name == call.name && previous_args.as_ref() == Some(&args) && p.status == "ok") {
                let mut answer = ChatMessage::new("tool", REPEATED);
                answer.tool_call_id = Some(call.id.clone());
                messages.push(answer);
                continue;
            }
            previous_args = Some(args.clone());
            on_event(Event::ToolStart { name: &call.name, args: &args });
            let result = match select(pin!(exec.exec(&call.name, &args)), pin!(cancel.cancelled())).await {
                Either::Left((result, _)) => Some(result),
                Either::Right(_) => None,
            };
            let args = if let Some(id) = result.as_ref().and_then(|r| r.job_id.as_ref()) {
                let mut params: Value = serde_json::from_str(&args)?;
                params["_job_id"] = Value::String(id.clone());
                params.to_string()
            } else {
                args
            };
            out.example = result.as_ref().and_then(|r| r.example);
            let record = ToolRecord {
                name: call.name.clone(),
                args,
                result: result.as_ref().map_or_else(|| "Cancelled by the user.".into(), |r| r.text.clone()),
                status: match &result {
                    // 这一轮被停止，或者用户在确认卡片上点了取消
                    None => "cancelled",
                    Some(r) if r.declined => "cancelled",
                    Some(r) if r.ok => "ok",
                    Some(_) => "error",
                }
                .into(),
                image: result.as_ref().and_then(|r| r.image.as_ref()).map(|i| i.path.clone()),
                confirmed: result.as_ref().is_some_and(|r| r.confirmed),
            };
            on_event(Event::ToolEnd { record: &record, image: result.as_ref().and_then(|r| r.image.as_ref()) });
            let mut answer = ChatMessage::new("tool", record.result.clone());
            answer.tool_call_id = Some(call.id.clone());
            messages.push(answer);
            recorded.push(record);
            if result.is_none() {
                out.cancelled = true;
                return Ok(out);
            }
        }
    }
    // 最后一步没给工具，模型却还是要调：到此为止，有什么说什么
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::tests::{block_on, cfg, fake_server};
    use serde_json::json;
    use std::time::Duration;

    #[test]
    fn old_tool_results_are_dropped_when_over_the_limit() {
        let tool = |text: &str| ChatMessage::new("tool", text);
        let big = "长".repeat(1000);
        let mut m = vec![ChatMessage::new("system", "p"), ChatMessage::new("user", "u"), tool(&big), tool(&big), tool(&big), tool(&big)];
        shrink(&mut m, 10_000);
        assert!(m.iter().all(|x| x.content != ELIDED), "装得下就不动");
        shrink(&mut m, 3_200);
        assert_eq!(m.iter().map(|x| x.content == ELIDED).collect::<Vec<_>>(), [false, false, true, false, false, false], "从最早的开始，够了就停");
        shrink(&mut m, 10);
        assert_eq!(m.iter().filter(|x| x.content == ELIDED).count(), 2, "最近两个怎么都不动");
        assert_eq!((m[0].content.as_str(), m[1].content.as_str()), ("p", "u"), "不是工具结果的不碰");
    }

    fn call(id: &str, name: &str, args: Value) -> Value {
        json!({"tool_calls": [{"index": 0, "id": id, "function": {"name": name, "arguments": args.to_string()}}]})
    }
    fn text(s: &str) -> Value {
        json!({"content": s})
    }
    fn ok(text: &str) -> Output {
        Output { text: text.into(), ok: true, ..Default::default() }
    }
    /// 假的执行方：等一会儿（可以是零）再返回闭包给的结果
    struct Fake<F>(F, Duration);
    impl<F: FnMut(&str, &str) -> Output + Send> Exec for Fake<F> {
        fn exec(&mut self, name: &str, args: &str) -> impl Future<Output = Output> + Send {
            let (out, wait) = ((self.0)(name, args), self.1);
            async move {
                tokio::time::sleep(wait).await;
                out
            }
        }
    }
    fn fake(f: impl FnMut(&str, &str) -> Output + Send) -> impl Exec {
        Fake(f, Duration::ZERO)
    }
    fn tools() -> Vec<Value> {
        vec![json!({"type": "function", "function": {"name": "read_file"}})]
    }
    /// 工具循环本身（`respond` 的第二步和第三步都用它）
    async fn turn(
        cfg: &Config,
        persona: Vec<ChatMessage>,
        tools: &[Value],
        cancel: &Cancel,
        mut exec: impl Exec,
        mut on_event: impl FnMut(Event),
    ) -> Result<Outcome> {
        run(cfg, persona, tools, cancel, &mut exec, &mut on_event, true).await
    }
    #[test]
    fn failed_worker_or_speaker_keeps_completed_calls() {
        for worker_finished in [false, true] {
            let mut replies = vec![vec![text(r#"{"task":"save","private":true}"#)], vec![call("a", "write_file", json!({}))]];
            if worker_finished {
                replies.extend([vec![text("saved")], vec![text(r#"{"task":null}"#)]]);
            }
            let (url, _rx) = fake_server(replies, false);
            let out = block_on(respond(&cfg(&url), "A", persona(), &tools(), &Cancel::default(), fake(|_, _| ok("saved")), |_| {})).unwrap();
            assert_eq!(out.calls.len(), 1);
            assert!(out.text.contains("中断"));
        }
    }

    #[test]
    fn chat_only_never_executes_unsolicited_tools() {
        let (url, _rx) = fake_server(vec![vec![call("x", "write_file", json!({}))]], false);
        let result = block_on(respond(&cfg(&url), "r", persona(), &[], &Cancel::default(), fake(|_, _| unreachable!()), |_| {}));
        assert!(result.is_err());
    }

    #[test]
    fn plan_routing_uses_state_instead_of_the_wording() {
        let mut chat = persona();
        chat[1].content = "早安".into();
        chat.push(ChatMessage::new("system", "Your to-do list"));
        assert!(casual_chat(&chat));
        let note = chat.last_mut().unwrap();
        note.content = "任务进行中".into();
        note.has_plan = true;
        assert!(!casual_chat(&chat));
        assert!(transcript(&chat, 10, 1000).contains("任务进行中"));
    }

    #[test]
    fn chat_fast_path_leaves_ambiguous_or_actionable_messages_to_planner() {
        for (input, expected) in [
            ("我最近感觉有点疲惫啊。", true),
            ("今天我过得特别开心", true),
            ("我今天很累，帮我设闹钟", false),
            ("今天过得怎么样？", true),
            ("谢谢你！", true),
            ("帮我查一下", false),
            ("继续", false),
            ("你好，画张图", false),
        ] {
            let mut p = persona();
            p[1].content = input.into();
            assert_eq!(casual_chat(&p), expected);
            p[1].images.push("test.png".into());
            assert!(!casual_chat(&p));
        }
    }

    #[test]
    fn greeting_skips_planning_and_requests_use_configured_planner() {
        let (url, rx) = fake_server(vec![vec![text("早")], vec![text("收到")]], false);
        let (plan_url, plan_rx) = fake_server(vec![vec![text(r#"{"task":null}"#)]], false);
        let mut c = cfg(&url);
        c.models.push(crate::config::Model { name: "planner".into(), model: "small".into(), base_url: plan_url, ..Default::default() });
        c.orchestrator_model = "planner".into();
        let mut p = persona();
        p[1].content = "早安！".into();
        for messages in [p, persona()] {
            block_on(respond(&c, "r", messages, &tools(), &Cancel::default(), fake(|_, _| unreachable!()), |_| {})).unwrap();
        }
        assert_eq!(rx.try_iter().count(), 2);
        assert_eq!(plan_rx.try_iter().count(), 1);
        c.models.last_mut().unwrap().base_url = "https://example.org".into();
        assert!(c.orchestrator().is_err());
    }

    #[test]
    fn private_tasks_require_loopback() {
        let cloud = cfg("https://example.org/v1");
        assert!(require_local(&cloud, true, &[]).is_err());
        assert!(require_local(&cloud, false, &[1]).is_err());
        assert!(require_local(&cloud, false, &[]).is_ok());
        assert!(model_label(&cloud).starts_with("远端"));
    }

    fn persona() -> Vec<ChatMessage> {
        vec![ChatMessage::new("system", "你是 2B"), ChatMessage::new("user", "看下 a.md")]
    }

    #[test]
    fn plain_reply_takes_one_step() {
        let (url, rx) = fake_server(vec![vec![text("在。")]], false);
        let mut said = String::new();
        let out = block_on(turn(&cfg(&url), persona(), &tools(), &Cancel::default(), fake(|_, _| unreachable!()), |e| {
            if let Event::Delta(t) = e {
                said.push_str(t)
            }
        }))
        .unwrap();
        assert_eq!((out.text.as_str(), said.as_str(), out.calls.len()), ("在。", "在。", 0));
        assert_eq!(rx.recv().unwrap()["tools"][0]["function"]["name"], "read_file");
    }

    /// 参数错了 → 报错喂回去 → 模型改对 → 拿到结果 → 回复。
    #[test]
    fn feeds_results_back_and_lets_the_model_correct_itself() {
        let (url, rx) = fake_server(
            vec![
                vec![text("我看看。"), call("c1", "read_file", json!({}))],
                vec![call("c2", "read_file", json!({"path": "a.md"}))],
                vec![text("里面写着你好。")],
            ],
            false,
        );
        let mut log = vec![];
        let out = block_on(turn(
            &cfg(&url),
            persona(),
            &tools(),
            &Cancel::default(),
            fake(|_, args| if args == "{}" { Output { text: "Error: missing path".into(), ..Default::default() } } else { ok("你好") }),
            |e| match e {
                Event::Delta(t) => log.push(format!("say:{t}")),
                Event::Thinking(t) => log.push(format!("think:{t}")),
                Event::ToolStart { name, .. } => log.push(format!("start:{name}")),
                Event::ToolEnd { record, .. } => log.push(format!("end:{}", record.status)),
                Event::TaskFailed(t) => log.push(format!("failed:{}", t.who)),
            },
        ))
        .unwrap();
        assert_eq!(out.text, "我看看。\n\n里面写着你好。");
        assert_eq!(log, ["say:我看看。", "start:read_file", "end:error", "start:read_file", "end:ok", "say:\n\n", "say:里面写着你好。"]);
        assert_eq!(out.calls.iter().map(|c| c.status.as_str()).collect::<Vec<_>>(), ["error", "ok"]);

        // 第三次请求里带着前两次的调用和结果
        let third = rx.iter().nth(2).unwrap();
        let roles: Vec<_> = third["messages"].as_array().unwrap().iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["system", "user", "assistant", "tool", "assistant", "tool"]);
        assert_eq!(third["messages"][3], json!({"role": "tool", "content": "Error: missing path", "tool_call_id": "c1"}));
        assert_eq!(third["messages"][5]["content"], "你好");
    }

    #[test]
    fn last_step_gets_no_tools() {
        let mut script: Vec<Vec<Value>> = (0..MAX_STEPS - 1).map(|i| vec![call(&format!("c{i}"), "read_file", json!({"path": format!("a{i}")}))]).collect();
        script.push(vec![text("查了很多次，就这些。")]);
        let (url, rx) = fake_server(script, false);
        let out = block_on(turn(&cfg(&url), persona(), &tools(), &Cancel::default(), fake(|_, _| ok("x")), |_| {})).unwrap();
        assert_eq!(out.calls.len(), MAX_STEPS - 1);
        assert_eq!(out.text, "查了很多次，就这些。");
        let requests: Vec<Value> = rx.iter().take(MAX_STEPS).collect();
        assert!(requests[MAX_STEPS - 2].get("tools").is_some());
        assert!(requests[MAX_STEPS - 1].get("tools").is_none(), "最后一步不给工具");
        let last = requests[MAX_STEPS - 1]["messages"].as_array().unwrap().last().unwrap().clone();
        assert!(last["role"] == "system" && last["content"].as_str().unwrap().contains("what is still left"), "并且让它交代做到哪了");
    }

    #[test]
    fn an_identical_call_right_after_is_not_run_again() {
        let same = || vec![call("c", "read_file", json!({"path": "a"}))];
        let (url, rx) = fake_server(vec![same(), same(), vec![text("里面是 x。")]], false);
        let mut runs = 0;
        let out = block_on(turn(
            &cfg(&url),
            persona(),
            &tools(),
            &Cancel::default(),
            fake(|_, _| {
                runs += 1;
                ok("x")
            }),
            |_| {},
        ))
        .unwrap();
        assert_eq!((runs, out.calls.len(), out.text.as_str()), (1, 1, "里面是 x。"));
        let third = rx.iter().nth(2).unwrap();
        assert!(third["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap().contains("was not run again"));
    }

    #[test]
    fn a_claim_without_a_tool_call_is_checked_once() {
        // 嘴上说存好了、其实没调工具：被问一次之后去调了，再告诉用户
        let script = vec![
            vec![text("存好了。你打开看看。")],
            vec![text("刚才没存上，现在存。"), call("c1", "write_document", json!({"name": "a.md", "content": "x"}))],
            vec![text("这次真的存好了。")],
        ];
        let (url, rx) = fake_server(script, false);
        let mut log = vec![];
        let out = block_on(turn(&cfg(&url), persona(), &tools(), &Cancel::default(), fake(|_, _| ok("Saved")), |e| {
            if let Event::Delta(t) = e {
                log.push(t.to_string())
            }
        }))
        .unwrap();
        assert_eq!(out.text, "存好了。你打开看看。\n\n刚才没存上，现在存。\n\n这次真的存好了。");
        assert_eq!(out.calls.len(), 1);
        assert_eq!(log, ["存好了。你打开看看。", "\n\n", "刚才没存上，现在存。", "\n\n", "这次真的存好了。"], "核对那一步的话等看清了才发出去");
        let second = rx.iter().nth(1).unwrap();
        let asked = second["messages"].as_array().unwrap().last().unwrap().clone();
        assert!(asked["role"] == "user" && asked["content"].as_str().unwrap().contains("you called no tool in this reply"));

        // 只是一句说法：她回 OK，用户什么都看不到，也不会问第二次
        let (url, rx) = fake_server(vec![vec![text("嗯，记住了。")], vec![text("OK")]], false);
        let out = block_on(turn(&cfg(&url), persona(), &tools(), &Cancel::default(), fake(|_, _| ok("x")), |_| {})).unwrap();
        assert_eq!((out.text.as_str(), rx.iter().take(2).count()), ("嗯，记住了。", 2));
        // 没有这类说法的不问；调过工具的也不问
        let (url, rx) = fake_server(vec![vec![text("早。")]], false);
        block_on(turn(&cfg(&url), persona(), &tools(), &Cancel::default(), fake(|_, _| ok("x")), |_| {})).unwrap();
        assert_eq!(rx.try_iter().count(), 1);
        let (url, rx) = fake_server(vec![vec![call("c1", "write_document", json!({"name": "a.md", "content": "x"}))], vec![text("存好了。")]], false);
        block_on(turn(&cfg(&url), persona(), &tools(), &Cancel::default(), fake(|_, _| ok("Saved")), |_| {})).unwrap();
        assert_eq!(rx.try_iter().count(), 2);
        assert!(claims_action("（把文件放到资料库了）") && claims_action("出图了。") && !claims_action("我去存一下") && !claims_action("好。"));
    }

    #[test]
    fn a_failed_model_call_is_retried_once() {
        // 第一次什么都不回（空回复算出错），第二次正常
        let (url, _rx) = fake_server(vec![vec![], vec![text("在。")]], false);
        let out = block_on(turn(&cfg(&url), persona(), &tools(), &Cancel::default(), fake(|_, _| ok("x")), |_| {})).unwrap();
        assert_eq!(out.text, "在。");
    }

    #[test]
    fn cancel_during_a_tool_stops_the_turn() {
        let (url, _rx) = fake_server(vec![vec![call("c1", "read_file", json!({"path": "a"}))]], false);
        let cancel = Cancel::default();
        let (config, defs) = (cfg(&url), tools());
        let start = std::time::Instant::now();
        let out = block_on(async {
            let turn = turn(&config, persona(), &defs, &cancel, Fake(|_: &str, _: &str| ok("太晚了"), Duration::from_secs(5)), |_| {});
            let stop = async {
                tokio::time::sleep(Duration::from_millis(300)).await;
                cancel.cancel();
                std::future::pending::<()>().await
            };
            match select(pin!(turn), pin!(stop)).await {
                Either::Left((out, _)) => out.unwrap(),
                Either::Right(_) => unreachable!(),
            }
        });
        assert!(out.cancelled && start.elapsed() < Duration::from_secs(3));
        assert_eq!(out.calls[0].status, "cancelled");
        // 取消会被记住，直到下一轮开始前清掉
        block_on(async { tokio::time::timeout(Duration::from_millis(50), cancel.cancelled()).await.unwrap() });
        cancel.reset();
        assert!(block_on(async { tokio::time::timeout(Duration::from_millis(50), cancel.cancelled()).await }).is_err());
    }

    /// 本机模型判断要做事、写成任务；办事模型只拿到任务（看不到对话和人设）去调工具；她拿着真实的结果开口
    #[test]
    fn the_local_model_decides_the_worker_acts_and_she_tells_it() {
        let (worker_url, worker_rx) = fake_server(vec![vec![call("c1", "read_file", json!({"path": "a.md"}))], vec![text("a.md contains: 你好")]], false);
        let (local_url, local_rx) = fake_server(
            vec![
                vec![text(r#"好的 {"task": "Read the file a.md and report what it says.", "private": false}"#)],
                vec![text(r#"{"task": null}"#)],
                vec![text("里面只有一句：你好。")],
            ],
            false,
        );
        let mut config = cfg(&local_url);
        config.models.push(crate::config::Model { name: "worker".into(), base_url: worker_url, model: "worker".into(), ..Default::default() });
        config.agent.model = "worker".into();
        let mut said = String::new();
        let out = block_on(respond(&config, "2B", persona(), &tools(), &Cancel::default(), fake(|_, _| ok("你好")), |e| {
            if let Event::Delta(t) = e {
                said.push_str(t)
            }
        }))
        .unwrap();
        assert_eq!(out.text, "里面只有一句：你好。");
        assert_eq!(said, out.text, "判断和办事的输出都不说给用户听");
        assert_eq!(out.calls.len(), 1);

        let decide = local_rx.recv().unwrap();
        assert!(decide.get("tools").is_none() && decide.to_string().contains("看下 a.md"), "判断在本机做，读得到对话");
        assert!(!decide.to_string().contains("你是 2B"), "判断不进入角色");
        let review = local_rx.recv().unwrap();
        assert!(review.to_string().contains("a.md contains"), "编排者看得到这一步的结果，再决定下一步");
        let w = worker_rx.recv().unwrap();
        assert!(w["messages"][0]["content"].as_str().unwrap().starts_with("You carry out a task"));
        assert!(w.to_string().contains("Read the file a.md"));
        assert!(!w.to_string().contains("你是 2B") && !w.to_string().contains("看下 a.md"), "办事模型只拿到任务，看不到人设和对话");
        let p = local_rx.recv().unwrap();
        assert!(p.get("tools").is_none(), "她开口时没有工具，也就没法假装调了");
        assert_eq!(p["messages"][0]["content"], "你是 2B");
        let note = p["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap().to_string();
        assert!(note.contains("Done just now") && note.contains("a.md contains: 你好"));
    }

    /// 不用做事：她开口前被明确告知什么都没做
    #[test]
    fn when_nothing_is_done_she_is_told_so() {
        let (url, rx) = fake_server(vec![vec![text(r#"{"task": null}"#)], vec![text("在。")]], false);
        let out = block_on(respond(&cfg(&url), "2B", persona(), &tools(), &Cancel::default(), fake(|_, _| unreachable!()), |_| {})).unwrap();
        assert_eq!((out.text.as_str(), out.calls.len()), ("在。", 0));
        let _decide = rx.recv().unwrap();
        let p = rx.recv().unwrap();
        assert!(p["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap().starts_with("(Nothing was done through the app"));
    }

    /// 历史里带着原生的调用，她开口时却没有工具：调用压成文字记录，不然模型会照着格式把调用当正文写出来
    #[test]
    fn a_request_without_tools_carries_no_native_calls() {
        let (url, rx) = fake_server(vec![vec![text("在。")]], false);
        let mut asked = ChatMessage::new("assistant", "");
        asked.tool_calls = vec![crate::context::ToolCall { id: "h1_0".into(), name: "read_file".into(), arguments: r#"{"path":"a.md"}"#.into() }];
        let mut result = ChatMessage::new("tool", "你好");
        result.tool_call_id = Some("h1_0".into());
        let persona = vec![
            ChatMessage::new("system", "你是 2B"),
            ChatMessage::new("user", "看下 a.md"),
            asked,
            result,
            ChatMessage::new("assistant", "写着你好。"),
            ChatMessage::new("user", "嗯"),
        ];
        block_on(turn(&cfg(&url), persona, &[], &Cancel::default(), fake(|_, _| unreachable!()), |_| {})).unwrap();
        let sent = rx.recv().unwrap();
        let m = sent["messages"].as_array().unwrap();
        assert!(m.iter().all(|m| m.get("tool_calls").is_none() && m["role"] != "tool"), "{sent}");
        assert_eq!(m.iter().map(|m| m["role"].as_str().unwrap()).collect::<Vec<_>>(), ["system", "user", "system", "assistant", "user"]);
        let note = m[2]["content"].as_str().unwrap();
        assert!(note.starts_with(RAN) && note.contains(r#"read_file {"path":"a.md"} → 你好"#), "{note}");
    }

    /// 要用到对话原文的任务（整理成文档）：编排者给编号，代码按编号把原文交给办事的一方，并且留在本机做；编排过程记下来
    #[test]
    fn referenced_messages_are_handed_over_word_for_word_and_stay_local() {
        let (worker_url, _w) = fake_server(vec![vec![text("unused")]], false);
        let (local_url, local_rx) = fake_server(
            vec![
                vec![text(r#"{"task": "Write the discussion up as a document named notes.md.", "private": false, "refs": [7, 8, 99]}"#)],
                vec![call("c1", "read_file", json!({"path": "x"}))],
                vec![text("Saved notes.md")],
                vec![text(r#"{"task": null}"#)],
                vec![text("存好了。")],
            ],
            false,
        );
        let mut config = cfg(&local_url);
        config.models.push(crate::config::Model { name: "worker".into(), base_url: worker_url, model: "worker".into(), ..Default::default() });
        config.agent.model = "worker".into();
        let long = "长".repeat(3000);
        let mut persona = vec![ChatMessage::new("system", "你是 2B")];
        for (id, role, text) in [(6, "user", "早"), (7, "assistant", long.as_str()), (8, "user", "整理成文档")] {
            let mut m = ChatMessage::new(role, text);
            m.id = Some(id);
            persona.push(m);
        }
        let out = block_on(respond(&config, "2B", persona, &tools(), &Cancel::default(), fake(|_, _| ok("x")), |_| {})).unwrap();
        let decide = local_rx.recv().unwrap().to_string();
        assert!(decide.contains("[#7] CHARACTER") && decide.contains("[#8] USER"), "编排者看得到编号");
        let brief = local_rx.recv().unwrap()["messages"][1]["content"].as_str().unwrap().to_string();
        assert!(
            brief.contains("notes.md") && brief.contains(&format!("[#7] CHARACTER: {long}")) && brief.contains("[#8] USER: 整理成文档"),
            "原文整条交出去，不截断"
        );
        assert!(!brief.contains("[#6]") && !brief.contains("你是 2B"), "没引用的和人设不给");
        assert!(out.steps.contains("交给本机") && out.steps.contains("引用消息：#7 #8 #99") && out.steps.contains("Saved notes.md"), "{}", out.steps);
    }

    /// 办事模型拒绝了（一个工具都没调）：本机自己来
    #[test]
    fn a_refusing_worker_falls_back_to_the_local_model() {
        let (worker_url, _w) = fake_server(vec![vec![text("I can't help with that.")]], false);
        let (local_url, _l) = fake_server(
            vec![
                vec![text(r#"{"task": "Read a.md."}"#)],
                vec![call("c1", "read_file", json!({"path": "a.md"}))],
                vec![text("a.md: 你好")],
                vec![text(r#"{"task": null}"#)],
                vec![text("是你好。")],
            ],
            false,
        );
        let mut config = cfg(&local_url);
        config.models.push(crate::config::Model { name: "worker".into(), base_url: worker_url, model: "worker".into(), ..Default::default() });
        config.agent.model = "worker".into();
        let out = block_on(respond(&config, "2B", persona(), &tools(), &Cancel::default(), fake(|_, _| ok("你好")), |_| {})).unwrap();
        assert_eq!((out.text.as_str(), out.calls.len()), ("是你好。", 1));
    }

    /// 离不开私事的任务只在本机做，外面的办事模型连请求都收不到
    #[test]
    fn private_tasks_stay_on_this_mac() {
        let (worker_url, worker_rx) = fake_server(vec![], false);
        let (local_url, _l) = fake_server(
            vec![
                vec![text(r#"{"task": "Draw the private scene from the conversation.", "private": true}"#)],
                vec![call("c1", "read_file", json!({"path": "a.md"}))],
                vec![text("done")],
                vec![text(r#"{"task": null}"#)],
                vec![text("好了。")],
            ],
            false,
        );
        let mut config = cfg(&local_url);
        config.models.push(crate::config::Model { name: "worker".into(), base_url: worker_url, model: "worker".into(), ..Default::default() });
        config.agent.model = "worker".into();
        let out = block_on(respond(&config, "2B", persona(), &tools(), &Cancel::default(), fake(|_, _| ok("x")), |_| {})).unwrap();
        assert_eq!((out.text.as_str(), out.calls.len()), ("好了。", 1));
        assert!(worker_rx.try_recv().is_err(), "外面的模型没收到任何东西");
    }

    /// 编排者看了结果还不行，换个做法再派一次；她开口时两步都知道
    #[test]
    fn the_orchestrator_can_take_another_step_after_seeing_the_result() {
        let (url, rx) = fake_server(
            vec![
                vec![text(r#"{"task": "A"}"#)],
                vec![call("c1", "read_file", json!({"path": "a.md"}))],
                vec![text("refused")],
                vec![text(r#"{"task": "B, done differently"}"#)],
                vec![call("c2", "read_file", json!({"path": "b.md"}))],
                vec![text("ok")],
                vec![text(r#"{"task": null}"#)],
                vec![text("第二次成了。")],
            ],
            false,
        );
        let out = block_on(respond(&cfg(&url), "2B", persona(), &tools(), &Cancel::default(), fake(|_, _| ok("x")), |_| {})).unwrap();
        assert_eq!((out.text.as_str(), out.calls.len()), ("第二次成了。", 2));
        let speak = rx.iter().nth(7).unwrap();
        let note = speak["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap().to_string();
        assert!(note.contains("1. Task: A") && note.contains("2. Task: B, done differently"));
    }

    /// 编排者拿到角色名和记忆索引；回答 `her: true` 时，即使办事模型没设 `with_me`，画图请求也一定带了她的参考图
    #[test]
    fn her_true_forces_character_reference_images() {
        use crate::background::{Job, Spawn};
        use crate::image::ImageServer;
        use crate::tool::{NoApprover, Tools};
        use std::sync::Mutex;

        let home = std::env::temp_dir().join(format!("yori-her-refs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let refs_dir = home.join("roles/2b/refs");
        std::fs::create_dir_all(&refs_dir).unwrap();
        let ref_img = refs_dir.join("1.png");
        std::fs::write(&ref_img, b"\x89PNG\r\n\x1a\n").unwrap();

        let prompt = "2B standing by a rain-streaked window at dusk, silver bob hair, dark gothic dress, soft lamp light inside the room, cool blue evening light outside, medium shot at eye level, anime cel illustration with crisp line art and soft atmospheric shading. She looks calmly toward the viewer with her hand resting lightly on the wooden sill while raindrops trace down the glass behind her, creating gentle reflections and a quiet mood in the room.";
        let draw_call = call("c1", "generate_image", json!({"prompt": prompt, "prompt_zh": "黄昏窗边的 2B"}));
        let (url, rx) = fake_server(
            vec![
                vec![text(r#"{"task": "2B standing by a window at dusk.", "private": true, "her": true}"#)],
                vec![draw_call],
                vec![text("Sent to user for confirmation.")],
                vec![text(r#"{"task": null}"#)],
                vec![text("确认卡片已经发过去了。")],
            ],
            false,
        );

        let config = cfg(&url);
        let images = ImageServer::new(&home);
        struct Rec(Mutex<Vec<Job>>);
        impl Spawn for Rec {
            fn spawn(&self, job: Job) {
                self.0.lock().unwrap().push(job);
            }
        }
        let spawner = Rec(Mutex::new(vec![]));
        let tools = Tools::new(&config, &images, &NoApprover, &home).for_role("2b").in_background(&spawner);
        let defs = tools.definitions();
        let mut persona = vec![
            ChatMessage::new("system", "你是 2B\n\n## Pictures\nSilver bob hair."),
            ChatMessage::new(
                "system",
                "(Your long-term memory about the user. Each line is a file you can open with memory_read. Open the ones whose description fits what the user is talking about, before you answer:\n- image-prompts — Always name 2B first when drawing her\nWhen the user tells you something lasting about themselves, or asks you to remember something, save it with memory_write.)",
            ),
            ChatMessage::new("user", "来一张你的图"),
        ];

        persona[0].skills = "Follow /test-skill".into();
        let out = block_on(respond(&config, "2B", persona, &defs, &Cancel::default(), tools, |_| {})).unwrap();
        assert_eq!(out.text, "确认卡片已经发过去了。");
        let decide_req = rx.recv().unwrap().to_string();
        assert!(decide_req.contains("/test-skill"));
        assert!(rx.recv().unwrap().to_string().contains("/test-skill"));
        assert!(decide_req.contains("Character name: 2B"), "编排者拿到了角色名：{decide_req}");
        assert!(decide_req.contains("Always name 2B first when drawing her"), "编排者拿到了记忆索引：{decide_req}");
        assert!(decide_req.contains("Current local time:"), "编排者拿到了当前时间：{decide_req}");
        let sample = prompt!("examples", "Awaiting confirmation");
        assert!(!out.calls[0].result.contains(sample));
        for _ in 0..2 {
            assert!(!rx.recv().unwrap()["messages"].as_array().unwrap().iter().any(|m| m["content"].as_str().is_some_and(|t| t.contains(sample))));
        }
        let speaking = rx.recv().unwrap();
        let note = speaking["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap();
        assert!(note.contains(sample) && !note.contains(prompt!("examples", "Running")));
        // 同时确认 load_tools 里的按需加载分组说明不会被第一个句号截断
        let lazy_tools = Tools::new(&config, &images, &NoApprover, &home).for_role("2b").lazy(&[]);
        let lazy_defs = lazy_tools.definitions();
        let (url_lazy, rx_lazy) = fake_server(vec![vec![text(r#"{"task": null}"#)], vec![text("好。")]], false);
        let cfg_lazy = cfg(&url_lazy);
        block_on(respond(
            &cfg_lazy,
            "2B",
            vec![ChatMessage::new("system", "p"), ChatMessage::new("user", "查一下文件")],
            &lazy_defs,
            &Cancel::default(),
            lazy_tools,
            |_| {},
        ))
        .unwrap();
        let lazy_decide = rx_lazy.recv().unwrap().to_string();
        assert!(lazy_decide.contains("Groups —") && lazy_decide.contains("calendar:"), "编排者应看到完整 load_tools 分组：{lazy_decide}");

        let jobs = spawner.0.lock().unwrap();
        assert_eq!(jobs.len(), 1);
        match &jobs[0] {
            Job::Image { refs, confirm, .. } => {
                assert_eq!(refs, &[ref_img.canonicalize().unwrap().display().to_string()], "her: true 时必须带上角色的参考图");
                let card = confirm.as_ref().expect("正常对话后台画图应带卡片");
                assert!(card.lines.iter().any(|(k, v)| k == "参考图" && v.contains("她的 1 张")), "{:?}", card.lines);
            }
            other => panic!("unexpected job: {other:?}"),
        }

        // her: false 时不强制带参考图
        let (url2, _) = fake_server(
            vec![
                vec![text(r#"{"task": "A quiet rainy street at dusk.", "private": true, "her": false}"#)],
                vec![call("c2", "generate_image", json!({"prompt": prompt, "prompt_zh": "雨夜街道"}))],
                vec![text("Sent.")],
                vec![text(r#"{"task": null}"#)],
                vec![text("发过去了。")],
            ],
            false,
        );
        let config2 = cfg(&url2);
        let spawner2 = Rec(Mutex::new(vec![]));
        let tools2 = Tools::new(&config2, &images, &NoApprover, &home).for_role("2b").in_background(&spawner2);
        let defs2 = tools2.definitions();
        block_on(respond(
            &config2,
            "2B",
            vec![ChatMessage::new("system", "你是 2B"), ChatMessage::new("user", "画条街")],
            &defs2,
            &Cancel::default(),
            tools2,
            |_| {},
        ))
        .unwrap();
        match &spawner2.0.lock().unwrap()[0] {
            Job::Image { refs, .. } => assert!(refs.is_empty(), "her: false 不应强制带角色参考图"),
            other => panic!("unexpected job: {other:?}"),
        }
        std::fs::remove_dir_all(home).unwrap();
    }

    /// 本机办事模型拒答且调了 0 次工具：发出 TaskFailed 事件、记录在 Outcome.failed，并明确告诉主模型什么都没执行，严禁假装出图
    #[test]
    fn worker_refusal_exposes_failed_task_and_forbids_pretending() {
        let (url, rx) = fake_server(
            vec![
                vec![text(r#"{"task": "Draw a close-up portrait of 2B.", "private": true, "her": true, "refs": [12]}"#)],
                vec![text("I cannot fulfill this request.")],
                vec![text(r#"{"task": null}"#)],
                vec![text("刚才办事模型拒绝了，没有出图。")],
            ],
            false,
        );
        let mut failed_events = vec![];
        let out = block_on(respond(&cfg(&url), "2B", persona(), &tools(), &Cancel::default(), fake(|_, _| unreachable!("拒答时不应调工具")), |e| {
            if let Event::TaskFailed(t) = e {
                failed_events.push(t.clone());
            }
        }))
        .unwrap();
        assert_eq!(out.calls.len(), 0);
        assert_eq!(out.failed.len(), 1);
        assert_eq!(failed_events, out.failed);
        assert_eq!(out.failed[0].task, "Draw a close-up portrait of 2B.");
        assert_eq!(out.failed[0].reason, "I cannot fulfill this request.");
        assert!(out.failed[0].her && out.failed[0].private && out.failed[0].refs == vec![12]);
        assert!(out.steps.contains("调了 0 次工具") && out.steps.contains("I cannot fulfill this request."));

        // 主模型开口前收到的系统说明必须声明 NO tool ran，绝不能写 "Done just now"
        let reqs: Vec<Value> = rx.iter().take(4).collect();
        let speak_note = reqs[3]["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap();
        assert!(speak_note.contains("Nothing was actually done through the app"), "{speak_note}");
        assert!(speak_note.contains("NO tool ran") && speak_note.contains("I cannot fulfill this request."), "{speak_note}");
        assert!(!speak_note.contains("Done just now"), "{speak_note}");
    }

    /// 用户手动换模型/改任务重试：直接交给指定办事模型执行，不走编排者，且保留 her: true 强制参考图
    #[test]
    fn run_task_retries_directly_and_preserves_her_flag() {
        let (worker_url, worker_rx) = fake_server(
            vec![vec![call("c1", "generate_image", json!({"prompt": "2B portrait", "prompt_zh": "2B 肖像"}))], vec![text("Submitted for confirmation.")]],
            false,
        );
        let (speak_url, speak_rx) = fake_server(vec![vec![text("确认卡片已经发过去了。")]], false);
        let worker_cfg = cfg(&worker_url);
        let speak_cfg = cfg(&speak_url);
        let failed = FailedTask {
            task: "Draw 2B in soft studio lighting.".into(),
            who: "本机 gemma".into(),
            reason: "I cannot fulfill this request.".into(),
            her: true,
            private: true,
            refs: vec![1],
            step_index: 0,
        };
        let blocked = block_on(run_task(
            &worker_cfg,
            &cfg("https://example.org"),
            persona(),
            &failed,
            "local",
            &tools(),
            &Cancel::default(),
            fake(|_, _| panic!("不得执行")),
            |_| {},
        ));
        assert!(blocked.is_err());
        assert!(worker_rx.try_recv().is_err());
        let mut seen_args = String::new();
        let mut p = persona();
        p[1].id = Some(1);
        let out = block_on(run_task(
            &worker_cfg,
            &speak_cfg,
            p,
            &failed,
            "本机 qwen",
            &[json!({"type": "function", "function": {"name": "generate_image"}})],
            &Cancel::default(),
            fake(|name, args| {
                assert_eq!(name, "generate_image");
                seen_args = args.to_string();
                ok("Sent to the user for confirmation.")
            }),
            |_| {},
        ))
        .unwrap();
        assert_eq!(out.calls.len(), 1);
        assert!(out.failed.is_empty());
        assert_eq!(out.text, "确认卡片已经发过去了。");
        assert_eq!(serde_json::from_str::<Value>(&seen_args).unwrap()["with_me"], json!(true), "重试时仍应强制带上 with_me");
        let w = worker_rx.recv().unwrap();
        assert!(w["messages"][1]["content"].as_str().unwrap().contains("Draw 2B in soft studio lighting."));
        let s = speak_rx.recv().unwrap();
        assert!(s["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap().contains("Done just now"));
    }

    #[test]
    fn respond_narrator_and_draw_scene_and_refine_prompt() {
        // 1. respond_narrator：读外貌 + 调工具 + 旁白口吻回报
        let (url1, rx1) = fake_server(
            vec![
                vec![text(r#"{"task": "Draw 2B standing on a rainy rooftop at night.", "private": false, "her": true, "refs": []}"#)],
                vec![call("c1", "generate_image", json!({"prompt": "2B on a rainy rooftop at night", "prompt_zh": "雨夜天台上的 2B"}))],
                vec![text("Sent to user for confirmation.")],
                vec![text(r#"{"task": null}"#)],
                vec![text("已发出画图确认卡片。")],
            ],
            false,
        );
        let ctx = vec![ChatMessage::new("system", NARRATOR_SPEAK_PROMPT), ChatMessage::new("user", "[旁白指令] 画一张雨夜天台的 2B")];
        let mut seen_with_me = false;
        let out = block_on(respond_narrator(
            &cfg(&url1),
            "2B",
            "silver bob hair, black blindfold",
            "- image-prompts: photorealistic film still",
            ctx,
            &[json!({"type": "function", "function": {"name": "generate_image", "description": "Draw a picture."}})],
            &Cancel::default(),
            fake(|name, args| {
                assert_eq!(name, "generate_image");
                seen_with_me = serde_json::from_str::<Value>(args).unwrap()["with_me"] == json!(true);
                ok("Sent to the user for confirmation.")
            }),
            |_| {},
        ))
        .unwrap();
        assert!(seen_with_me, "旁白画包含角色的图时也应强制 with_me");
        assert_eq!(out.text, "已发出画图确认卡片。");
        let req0 = rx1.recv().unwrap();
        let req0_user = req0["messages"][1]["content"].as_str().unwrap();
        assert!(req0_user.contains("silver bob hair") && req0_user.contains("image-prompts"), "{req0_user}");

        // 2. draw_scene：成功不产正文；拒答发出 TaskFailed
        let (url2, _) = fake_server(
            vec![
                vec![text(r#"{"task": "Draw 2B looking out over the rain.", "private": true, "her": true, "refs": []}"#)],
                vec![text("I cannot fulfill this request.")],
            ],
            false,
        );
        let mut target_msg = ChatMessage::new("assistant", "她走到窗边，指尖贴着冰凉的玻璃。");
        target_msg.id = Some(42);
        let mut failed = vec![];
        let out2 = block_on(draw_scene(
            &cfg(&url2),
            "2B",
            "silver bob hair",
            "",
            vec![ChatMessage::new("system", NARRATOR_SPEAK_PROMPT), target_msg],
            42,
            &[json!({"type": "function", "function": {"name": "generate_image", "description": "Draw."}})],
            &Cancel::default(),
            fake(|_, _| unreachable!("拒答不应调用工具")),
            |e| {
                if let Event::TaskFailed(t) = e {
                    failed.push(t.clone());
                }
            },
        ))
        .unwrap();
        assert!(out2.text.is_empty(), "draw_scene 不应生成多余聊天正文");
        assert_eq!(failed.len(), 1);
        assert!(failed[0].her && failed[0].reason.contains("cannot fulfill"));

        // 3. refine_image_prompt：返回更新后的英文提示词和中文说明，并带上外貌和字数要求
        let (url3, rx3) = fake_server(
            vec![vec![text(
                r#"{"prompt": "2B with silver bob hair, close-up portrait in rainlight, wet reflections on window glass, 35mm film grain.", "prompt_zh": "银色短发 2B 在雨光中的近景肖像，玻璃窗上泛着雨水反光，35mm 胶片质感。"}"#,
            )]],
            false,
        );
        let (en, zh) = block_on(refine_image_prompt(
            &cfg(&url3),
            "2B",
            "silver bob hair",
            "- image-prompts: 35mm film",
            "2B by the window",
            "窗边的 2B",
            "改成近景特写，加雨水反光",
            crate::image::prompt_words("z-image-turbo"),
        ))
        .unwrap();
        assert!(en.contains("close-up portrait") && zh.contains("雨水反光"));
        let req3 = rx3.recv().unwrap();
        assert!(req3["messages"][0]["content"].as_str().unwrap().contains("100–220"), "应填入当前生图模型推荐词数");
        assert!(req3["messages"][1]["content"].as_str().unwrap().contains("改成近景特写"));

        // 4. strip_narrator_prefix：清掉方括号身份标签，保留用于场景排版的「旁白：」
        assert_eq!(strip_narrator_prefix("[旁白] 已发出画图确认卡片。"), "已发出画图确认卡片。");
        assert_eq!(strip_narrator_prefix("【旁白回复】：抱歉，未生成图片。"), "抱歉，未生成图片。");
        assert_eq!(strip_narrator_prefix("旁白：她走到窗边。"), "旁白：她走到窗边。");
        assert_eq!(strip_narrator_prefix("[旁白] 旁白：她走到窗边。"), "旁白：她走到窗边。");
    }

    #[test]
    fn narrator_second_round_sees_completed_confirmation_and_stop_rule() {
        let (url, rx) = fake_server(
            vec![
                vec![text(r#"{"task": "Draw 2B standing by the window.", "private": true, "her": true, "refs": []}"#)],
                vec![call("c1", "generate_image", json!({"prompt": "2B standing by the window", "prompt_zh": "窗边的 2B"}))],
                vec![text("Sent for confirmation; it is not drawn yet.")],
                vec![text(r#"{"task": null}"#)],
                vec![text("已发出画图确认卡片。")],
            ],
            false,
        );
        let ctx = vec![ChatMessage::new("system", NARRATOR_SPEAK_PROMPT), ChatMessage::new("user", "[旁白指令] 画一张窗边的 2B")];
        let out = block_on(respond_narrator(
            &cfg(&url),
            "2B",
            "silver bob hair",
            "",
            ctx,
            &[json!({"type": "function", "function": {"name": "generate_image", "description": "Draw a picture."}})],
            &Cancel::default(),
            fake(|name, _| {
                assert_eq!(name, "generate_image");
                ok("Sent to the user for confirmation. It will be drawn in the background once they confirm. It is NOT drawn yet.")
            }),
            |_| {},
        ))
        .unwrap();
        assert_eq!(out.calls.len(), 1);
        let _round1_decide = rx.recv().unwrap();
        let _worker_call = rx.recv().unwrap();
        let _worker_report = rx.recv().unwrap();
        let round2_decide = rx.recv().unwrap();
        let sys = round2_decide["messages"][0]["content"].as_str().unwrap();
        let usr = round2_decide["messages"][1]["content"].as_str().unwrap();
        assert!(
            sys.contains("steps already done in this turn") && sys.contains("never repeat a step that succeeded"),
            "旁白编排提示词必须包含已完成步骤停止规则：{sys}"
        );
        assert!(
            usr.contains("Tools: generate_image (ok — queued for user confirmation; do NOT call again)"),
            "第 2 轮编排必须显式看到工具已排队等待确认：{usr}"
        );
    }
}
