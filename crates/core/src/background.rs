//! 后台任务：耗时长的事（画图、交给子代理的任务）不让对话等着。
//!
//! 主对话里她只是把事情交出去，马上就能回话；做完之后由界面层让她用自己的口吻告诉用户。
//! 这里只有「交出去的是什么」「做完怎么记、怎么通知」；真正去跑的是界面层（它才有运行时），
//! 子代理本身怎么做事见 `subagent`。

use crate::db::ToolRecord;
use serde_json::json;

/// 交到后台的一件事
#[derive(Debug, Clone, PartialEq)]
pub enum Job {
    /// `prompt_zh` 是提示词的中文，给人看的；用户改过英文的提示词就是空的（对不上了）
    /// `resolution` 只对云端模型有用
    Image { prompt: String, prompt_zh: String, size: Option<String>, resolution: Option<String>, refs: Vec<String> },
    /// 交给子代理的一件事
    Task { task: String },
}

impl Job {
    /// 给界面显示的一句话
    pub fn title(&self) -> String {
        match self {
            Job::Image { prompt, prompt_zh, .. } => if prompt_zh.is_empty() { prompt } else { prompt_zh }.chars().take(40).collect(),
            Job::Task { task } => task.chars().take(40).collect(),
        }
    }
    /// 界面上点开后看的全部参数，一行一项，没有的项不写
    pub fn detail(&self) -> String {
        match self {
            Job::Image { prompt, prompt_zh, size, resolution, refs } => {
                let mut lines = vec![format!("提示词：{prompt}")];
                if !prompt_zh.is_empty() {
                    lines.push(format!("中文：{prompt_zh}"));
                }
                lines.extend(size.as_ref().map(|s| format!("尺寸：{s}")));
                lines.extend(resolution.as_ref().map(|r| format!("清晰度：{r}")));
                lines.extend(refs.iter().map(|r| format!("参考图：{r}")));
                lines.join("\n")
            }
            Job::Task { task } => task.clone(),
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
            Job::Image { prompt, prompt_zh, size, resolution, .. } => ("generate_image", json!({"prompt": prompt, "prompt_zh": prompt_zh, "size": size, "resolution": resolution})),
            Job::Task { task } => ("delegate", json!({"task": task})),
        };
        let (status, result) = match result {
            Ok(text) => ("ok", text.clone()),
            Err(e) => ("error", e.clone()),
        };
        ToolRecord { name: name.into(), args: args.to_string(), result, status: status.into(), image, confirmed: false }
    }

    /// 做完之后给主对话的通知。它以 user 的身份放在消息列表最后（有的模型模板不接受连着两条 assistant），
    /// 所以开头写明这不是用户说的。
    pub fn notice(&self, result: &Result<String, String>) -> String {
        let body = match (self, result) {
            (Job::Image { prompt, .. }, Ok(_)) => format!(
                "The picture you started drawing earlier is finished and is now shown to the user; it is attached here so you can see it. It was drawn from this description: {prompt}\n\
                 Look at it and react the way you would when showing someone a picture you just made for them: one or two sentences, in your own voice, about something you actually see in it or how it turned out, \
                 tied to what the two of you were talking about. Do not just announce that it is done, and do not reuse a sentence you already said earlier in this conversation. Do not mention a file path."
            ),
            (Job::Image { .. }, Err(e)) => format!("The picture you started drawing earlier could not be drawn: {e}\nTell the user briefly that it did not work and why."),
            (Job::Task { task }, Ok(report)) => format!(
                "The task you handed to a helper earlier is finished. The task was: {task}\nThe helper's report:\n{report}\n\
                 Tell the user the result, in your own voice. Keep every fact, number and address exact. If it could not be done, say so."
            ),
            (Job::Task { task }, Err(e)) => format!("The task you handed to a helper earlier failed. The task was: {task}\nError: {e}\nTell the user briefly that it did not work."),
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
    use serde_json::Value;

    #[test]
    fn detail_lists_every_parameter_that_was_given() {
        let job = Job::Image { prompt: "a cat".into(), prompt_zh: "一只猫".into(), size: Some("1024x1536".into()), resolution: None, refs: vec!["/a.png".into()] };
        assert_eq!(job.detail(), "提示词：a cat\n中文：一只猫\n尺寸：1024x1536\n参考图：/a.png");
    }

    #[test]
    fn records_and_notices() {
        let job = Job::Image { prompt: "a \"cat\"".into(), prompt_zh: String::new(), size: None, resolution: None, refs: vec![] };
        let done = job.record(&Ok("ok".into()), Some("/h/images/1.png".into()));
        assert_eq!((done.name.as_str(), done.status.as_str(), done.image.as_deref()), ("generate_image", "ok", Some("/h/images/1.png")));
        assert_eq!(serde_json::from_str::<Value>(&done.args).unwrap()["prompt"], "a \"cat\"");
        assert!(job.notice(&Err("服务没起来".into())).starts_with("[Notice from the app, not written by the user]\nThe picture you started drawing earlier could not be drawn: 服务没起来"));
        let task = Job::Task { task: "查年糕的做法".into() };
        assert_eq!((task.kind(), job.kind(), task.record(&Ok("报告".into()), None).name.as_str()), ("task", "image", "delegate"));
        assert!(task.notice(&Ok("蒸二十分钟".into())).contains("The helper's report:\n蒸二十分钟"));
    }
}
