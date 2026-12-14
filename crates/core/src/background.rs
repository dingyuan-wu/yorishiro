//! 后台任务：耗时长的事（画图、交给子代理的任务）不让对话等着。
//!
//! 主对话里她只是把事情交出去，马上就能回话；做完之后由界面层让她用自己的口吻告诉用户。
//! 这里只有「交出去的是什么」「做完怎么记、怎么通知」；真正去跑的是界面层（它才有运行时），
//! 子代理本身怎么做事见 `subagent`。

use crate::db::ToolRecord;
use crate::image;
use crate::tool::Card;
use serde_json::{json, Value};

/// 交到后台的一件事
#[derive(Debug, Clone, PartialEq)]
pub enum Job {
    /// `prompt_zh` 是提示词的中文，给人看的；用户改过英文的提示词就是空的（对不上了）
    /// `resolution` 只对云端模型有用
    /// `confirm` 为 Some 时先在后台发全局卡片等用户确认再画；None 表示免确认直接画（每天头一回主动开口顺手发图）
    /// `job_id` 用于唯一匹配原消息上的 `tool_call` 记录
    /// `anchor_message_id` 为 Some 时（如跳过模型直接画图、失败重画），画完后直接挂回指定历史消息
    Image {
        prompt: String,
        prompt_zh: String,
        size: Option<String>,
        resolution: Option<String>,
        refs: Vec<String>,
        confirm: Option<Box<Card>>,
        job_id: String,
        destination: (String, String),
        anchor_message_id: Option<i64>,
    },
    /// 交给子代理的一件事
    Task { task: String, job_id: String, local_only: bool },
}

/// 后台任务结束时的结果摘要：供界面层更新对应历史消息并展示轻量提醒
#[derive(Debug, Clone, Default, PartialEq)]
pub struct JobOutcome {
    pub resume_on_restart: bool,
    /// 图片回挂到的原消息 id（供前端局部刷新和「跳到原对话」）
    pub message_id: Option<i64>,
    /// 成功生成的图片本机路径（供前端直接「看大图」）
    pub image: Option<String>,
    /// 失败时的错误说明
    pub error: Option<String>,
}

impl Job {
    /// 把用户在确认卡片上改过的内容应用到画图任务里。
    /// 英文改过了且没带新中文时，旧中文就对不上了，清空；带了新中文（例如「AI 补充」生成）则同步更新；
    /// `job_id` 保持原值用于后续回填数据库记录。
    pub fn apply_edit(&mut self, edit: Option<&Value>, default_size: &str) {
        let Job::Image { prompt, prompt_zh, size, resolution, refs, confirm, .. } = self else { return };
        let edit = edit.unwrap_or(&Value::Null);
        if let Some(group) = confirm.as_ref().and_then(|card| crate::tool::selected_group(&card.ref_groups, edit)) {
            *refs = group.paths.clone();
        }
        let edit_zh = edit["prompt_zh"].as_str().map(str::trim);
        if let Some(p) = edit["prompt"].as_str().map(str::trim).filter(|p| !p.is_empty()) {
            if p != prompt {
                *prompt = p.to_string();
                if let Some(zh) = edit_zh.filter(|z| !z.is_empty()) {
                    *prompt_zh = zh.to_string();
                } else {
                    prompt_zh.clear();
                }
            }
        }
        if let Some(zh) = edit_zh.filter(|z| !z.is_empty()) {
            *prompt_zh = zh.to_string();
        }
        if let Some(s) = edit["size"].as_str().filter(|z| image::known_size(z)) {
            *size = Some(s.to_string());
        } else if size.is_none() && !default_size.is_empty() {
            *size = Some(default_size.to_string());
        }
        if let Some(r) = edit["resolution"].as_str().filter(|r| image::RESOLUTIONS.contains(r)) {
            *resolution = Some(r.to_string());
        }
    }

    /// 若画图任务显式锚定到了某条历史消息（「画这一段」/「跳过模型直画」/「失败重画」），返回其 id
    pub fn anchor_message_id(&self) -> Option<i64> {
        match self {
            Job::Image { anchor_message_id, .. } => *anchor_message_id,
            Job::Task { .. } => None,
        }
    }

    /// 给界面显示的一句话
    pub fn title(&self) -> String {
        match self {
            Job::Image { prompt, prompt_zh, .. } => if prompt_zh.is_empty() { prompt } else { prompt_zh }.chars().take(40).collect(),
            Job::Task { task, .. } => task.chars().take(40).collect(),
        }
    }
    /// 界面上点开后看的全部参数，一行一项，没有的项不写
    pub fn detail(&self) -> String {
        match self {
            Job::Image { prompt, prompt_zh, size, resolution, refs, .. } => {
                let mut lines = vec![format!("提示词：{prompt}")];
                if !prompt_zh.is_empty() {
                    lines.push(format!("中文：{prompt_zh}"));
                }
                lines.extend(size.as_ref().map(|s| format!("尺寸：{s}")));
                lines.extend(resolution.as_ref().map(|r| format!("清晰度：{r}")));
                lines.extend(refs.iter().map(|r| format!("参考图：{r}")));
                lines.join("\n")
            }
            Job::Task { task, .. } => task.clone(),
        }
    }
    pub fn id(&self) -> &str {
        match self {
            Job::Image { job_id, .. } | Job::Task { job_id, .. } => job_id,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Job::Image { .. } => "image",
            Job::Task { .. } => "task",
        }
    }
}

impl Job {
    /// 做完之后挂到她那条回复上的工具记录：资料库靠它收录图片，调用记录里也看得到。
    pub fn record(&self, result: &Result<String, String>, image: Option<String>) -> ToolRecord {
        let (name, args) = match self {
            Job::Image { prompt, prompt_zh, size, resolution, refs, .. } => (
                "generate_image",
                json!({"_job_id": self.id(), "prompt": prompt, "prompt_zh": prompt_zh, "size": size, "resolution": resolution, "with_me": !refs.is_empty()}),
            ),
            Job::Task { task, .. } => ("delegate", json!({"_job_id": self.id(), "task": task})),
        };
        let (status, result) = match result {
            Ok(text) => ("ok", text.clone()),
            Err(e) => ("error", e.clone()),
        };
        let confirmed = matches!(self, Job::Image { confirm: Some(_), .. });
        ToolRecord { name: name.into(), args: args.to_string(), result, status: status.into(), image, confirmed }
    }

    /// 做完之后给主对话的通知。它以 user 的身份放在消息列表最后（有的模型模板不接受连着两条 assistant），
    /// 所以开头写明这不是用户说的。
    pub fn notice(&self, result: &Result<String, String>) -> String {
        let body = match (self, result) {
            (Job::Image { prompt, .. }, Ok(_)) => format!("The picture you started drawing earlier is finished and is now shown to the user; it is attached here so you can see it. It was drawn from this description: {prompt}\n{guidance}", guidance = prompt!("proactive", "Image Ready")),
            (Job::Image { .. }, Err(e)) => format!("The picture you started drawing earlier could not be drawn: {e}\n{guidance}", guidance = prompt!("proactive", "Image Failed")),
            (Job::Task { task, .. }, Ok(report)) => format!("The task you handed to a helper earlier is finished. The task was: {task}\nThe helper's report:\n{report}\n{guidance}", guidance = prompt!("proactive", "Task Ready")),
            (Job::Task { task, .. }, Err(e)) => format!("The task you handed to a helper earlier failed. The task was: {task}\nError: {e}\n{guidance}", guidance = prompt!("proactive", "Task Failed")),
        };
        format!("[Notice from the app, not written by the user]\n{body}")
    }
}

/// 能把事情放到后台的一方。界面层实现；没有的场合（评测、测试）工具就当场做完。
pub trait Spawn: Sync {
    fn spawn(&self, job: Job);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::Risk;
    use serde_json::Value;

    fn image_job(confirm: Option<Card>) -> Job {
        Job::Image {
            prompt: "a cat".into(),
            prompt_zh: "一只猫".into(),
            size: Some("1024x1536".into()),
            resolution: None,
            refs: vec!["/a.png".into()],
            confirm: confirm.map(Box::new),
            job_id: "a cat".into(),
            destination: Default::default(),
            anchor_message_id: None,
        }
    }

    #[test]
    fn detail_lists_every_parameter_that_was_given() {
        let job = image_job(None);
        assert_eq!(job.detail(), "提示词：a cat\n中文：一只猫\n尺寸：1024x1536\n参考图：/a.png");
    }

    #[test]
    fn apply_edit_updates_fields_and_preserves_job_id() {
        let card = Card {
            tool: "generate_image".into(),
            title: "画图".into(),
            lines: vec![("提示词".into(), "a cat".into())],
            risk: Risk::External,
            can_always: false,
            editable: true,
            ref_groups: vec![],
            sizes: vec![],
            size: "1024x1024".into(),
            resolutions: vec![],
            resolution: String::new(),
        };
        let mut job = image_job(Some(card));
        job.apply_edit(Some(&json!({"prompt": "a dog", "size": "768x1344", "resolution": "4K"})), "1024x1024");
        match &job {
            Job::Image { prompt, prompt_zh, size, resolution, job_id, .. } => {
                assert_eq!((prompt.as_str(), prompt_zh.as_str(), job_id.as_str()), ("a dog", "", "a cat"));
                assert_eq!((size.as_deref(), resolution.as_deref()), (Some("768x1344"), Some("4K")));
            }
            _ => unreachable!(),
        }
        assert!(job.record(&Ok("ok".into()), Some("/h/1.png".into())).confirmed, "经过后台卡片确认的记录标为已确认");
        // 带 prompt_zh（如 AI 补充）时保留新中文
        job.apply_edit(Some(&json!({"prompt": "a golden retriever", "prompt_zh": "一只金毛寻回犬"})), "1024x1024");
        match &job {
            Job::Image { prompt, prompt_zh, job_id, .. } => {
                assert_eq!((prompt.as_str(), prompt_zh.as_str(), job_id.as_str()), ("a golden retriever", "一只金毛寻回犬", "a cat"));
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn records_and_notices() {
        let job = Job::Image {
            prompt: "a \"cat\"".into(),
            prompt_zh: String::new(),
            size: None,
            resolution: None,
            refs: vec![],
            confirm: None,
            job_id: "a \"cat\"".into(),
            destination: Default::default(),
            anchor_message_id: None,
        };
        let done = job.record(&Ok("ok".into()), Some("/h/images/1.png".into()));
        assert_eq!((done.name.as_str(), done.status.as_str(), done.image.as_deref(), done.confirmed), ("generate_image", "ok", Some("/h/images/1.png"), false));
        assert_eq!(serde_json::from_str::<Value>(&done.args).unwrap()["prompt"], "a \"cat\"");
        let notice = job.notice(&Err("服务没起来".into()));
        assert!(notice.starts_with("[Notice from the app, not written by the user]\nThe picture you started drawing earlier could not be drawn: 服务没起来"));
        assert!(notice.contains("ask if they want to try drawing it again"), "{notice}");
        let task = Job::Task { local_only: false, task: "查年糕的做法".into(), job_id: "a".into() };
        assert_eq!((task.kind(), job.kind(), task.record(&Ok("报告".into()), None).name.as_str()), ("task", "image", "delegate"));
        assert!(task.notice(&Ok("蒸二十分钟".into())).contains("The helper's report:\n蒸二十分钟"));
    }
}
