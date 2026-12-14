//! 飞书：通过它的命令行工具只读地看会话和消息。

use super::files::expand;

// 飞书的结果只挑用得上的字段，一条一行。原样的输出是很宽的表格，消息正文还会被它自己截断
pub(super) const FEISHU_CHATS: &str =
    r#".data.chats[] | [.chat_id, .chat_mode, (.name // ""), (if .p2p_target_id then "direct chat with " + .p2p_target_id else "" end)] | join(" | ")"#;
pub(super) const FEISHU_MESSAGES: &str = r#".data.messages[] | select(.deleted | not) | [.create_time, "from " + (.sender.name // .sender.display_name // .sender.id // "?"), .msg_type, (.content | tostring | gsub("\\s+"; " ") | .[0:240])] | join(" | ")"#;
pub(super) const FEISHU_FOUND: &str = r#".data.messages[] | select(.deleted | not) | [.create_time, "in " + (.chat_name // .chat_id), "from " + (.sender.name // .sender.display_name // .sender.id // "?"), (.content | tostring | gsub("\\s+"; " ") | .[0:240])] | join(" | ")"#;

/// 调飞书的命令行工具，只用它只读的几个命令。`filter` 是交给它的 jq 表达式，把结果挑成一条一行。
pub(super) async fn feishu(cli: &str, args: &[&str], filter: &str, empty: &str) -> Result<String, String> {
    let out = tokio::process::Command::new(expand(cli))
        .args(args)
        .args(["--as", "user", "-q", filter])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("could not run the Feishu command line tool at `{cli}`: {e}"))?;
    let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout).trim().to_string(), String::from_utf8_lossy(&out.stderr).trim().to_string());
    if !out.status.success() {
        let detail: String = if stderr.is_empty() { stdout } else { stderr }.chars().take(500).collect();
        return Err(format!("Feishu returned an error: {detail}\nIf this is about login or an expired token, the user needs to run `lark-cli auth login --domain im` in a terminal."));
    }
    // 每一行是一个带引号的 JSON 字符串，解开；解不开的原样留着
    let lines: Vec<String> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<String>(l).unwrap_or_else(|_| l.to_string()).replace('\n', " "))
        .collect();
    Ok(if lines.is_empty() { empty.to_string() } else { lines.join("\n") })
}
