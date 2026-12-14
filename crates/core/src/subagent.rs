//! 子代理：主对话里的她把一件事交出去，这里另起一轮工具循环把它做完，交回一份报告。
//!
//! 子代理不带人设，只有只读的工具（抓网页；配了允许访问的目录时还能列目录、读文件），
//! 所以不需要用户确认，可以放在后台跑。读过本机文件之后再联网仍然会被拦下——
//! 那条规则在工具层，子代理没有人可以问，等于直接拒绝。
//!
//! 什么时候跑、跑完怎么通知用户，不归这里管，见 `background`。

use crate::agent::{self, Cancel};
use crate::config::Config;
use crate::context::ChatMessage;
use crate::image::ImageServer;
use crate::tool::{NoApprover, Tools};
use std::path::Path;

/// 做一件交出来的事，返回报告。`task` 要自己说得清楚，子代理看不到主对话。
pub async fn run(cfg: &Config, images: &ImageServer, home: &Path, task: &str, local_only: bool) -> crate::Result<String> {
    let cfg = if local_only {
        if !agent::is_local_url(&cfg.base_url) {
            return Err(crate::Error::Msg("私密子任务只能在本机处理".into()));
        }
        cfg.clone()
    } else {
        cfg.worker().unwrap_or_else(|| cfg.clone())
    };
    let mut tools = Tools::new(&cfg, images, &NoApprover, home).read_only();
    tools.local_delegate = local_only;
    let definitions = tools.definitions();
    let prompt = if local_only { prompt!("subagent", "Local files only") } else { prompt!("subagent", "Read-only research") };
    let messages = vec![ChatMessage::new("system", prompt), ChatMessage::new("user", task)];
    let out = agent::run(&cfg, messages, &definitions, &Cancel::default(), &mut tools, &mut |_| {}, false).await?;
    Ok(out.text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::tests::{block_on, cfg, fake_server};
    use serde_json::json;

    #[test]
    fn private_delegation_ignores_configured_worker() {
        let (url, rx) = fake_server(vec![vec![json!({"content":"local"})]], false);
        let (worker, requests) = fake_server(vec![vec![json!({"content":"worker"})]], false);
        let mut c = cfg(&url);
        c.models.push(crate::config::Model { name: "worker".into(), model: "w".into(), base_url: worker, ..Default::default() });
        c.agent.model = "worker".into();
        let home = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let images = ImageServer::new(&home);
        assert_eq!(block_on(run(&c, &images, &home, "private", true)).unwrap(), "local");
        assert!(requests.try_recv().is_err());
        let request = rx.recv().unwrap();
        assert!(!request.to_string().contains("web_search"));
        assert!(request.get("tools").is_none());
        c.base_url = "https://example.invalid".into();
        assert!(block_on(run(&c, &images, &home, "private", true)).is_err());
    }

    #[test]
    fn runs_its_own_loop_with_read_only_tools_and_no_persona() {
        let home = std::env::temp_dir().join(format!("yori-sub-{}", std::process::id()));
        let notes = home.join("notes");
        std::fs::create_dir_all(&notes).unwrap();
        std::fs::write(notes.join("a.md"), "年糕三岁").unwrap();
        let call = |id: &str, name: &str, args: serde_json::Value| json!({"tool_calls": [{"index": 0, "id": id, "function": {"name": name, "arguments": args.to_string()}}]});
        let script = vec![
            vec![call("c1", "read_file", json!({"path": notes.join("a.md")}))],
            vec![call("c2", "write_file", json!({"path": notes.join("b.md"), "content": "x"}))],
            vec![call("c3", "fetch_url", json!({"url": "https://example.com"}))],
            vec![json!({"content": "年糕三岁。"})],
        ];
        let (url, rx) = fake_server(script, false);
        let mut cfg = cfg(&url);
        cfg.agent.allowed_dirs = vec![notes.display().to_string()];
        let images = ImageServer::new(&home);
        assert_eq!(block_on(run(&cfg, &images, &home, "年糕几岁", false)).unwrap(), "年糕三岁。");

        let requests: Vec<_> = rx.iter().take(4).collect();
        assert!(requests[0]["messages"][0]["content"].as_str().unwrap().starts_with("You are a helper."));
        let names: Vec<_> = requests[0]["tools"].as_array().unwrap().iter().map(|t| t["function"]["name"].as_str().unwrap().to_string()).collect();
        assert_eq!(names, ["list_dir", "read_file", "web_search", "fetch_url"], "只有只读的工具，也不能再往下派");
        let last = requests[3]["messages"].as_array().unwrap();
        assert_eq!(last[3]["content"], "年糕三岁");
        assert!(last[5]["content"].as_str().unwrap().contains("unknown tool `write_file`"), "写不了");
        assert!(last[7]["content"].as_str().unwrap().contains("declined"), "读过本机文件之后联网被拦下");
        assert!(!notes.join("b.md").exists());
        std::fs::remove_dir_all(home).unwrap();
    }
}
