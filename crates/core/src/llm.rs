//! OpenAI 兼容的流式对话：POST {base_url}/chat/completions。

use crate::config::Config;
use crate::context::{ChatMessage, ToolCall};
use crate::{Error, Result};
use futures_util::future::{select, Either};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::future::Future;
use std::pin::pin;
use std::time::Duration;

#[derive(Debug, PartialEq)]
enum Event {
    Text(String),
    /// 工具调用的一个分片：第几个调用，以及这一片带来的 id / 名字 / 参数片段
    Tool { index: usize, id: String, name: String, args: String },
    Done,
}

/// 模型一次调用的结果
#[derive(Debug, Default, PartialEq)]
pub struct Reply {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    /// 被取消：`text` 是已收到的部分，`tool_calls` 不可信（参数可能只到一半）
    pub cancelled: bool,
}

/// 把新到的字节并入缓冲，取出其中完整的行。按字节缓冲，多字节字符被拆在两个包里也不会坏。
fn drain_lines(buf: &mut Vec<u8>, chunk: &[u8]) -> Vec<String> {
    buf.extend_from_slice(chunk);
    let mut lines = vec![];
    while let Some(i) = buf.iter().position(|&b| b == b'\n') {
        let line: Vec<u8> = buf.drain(..=i).collect();
        lines.push(String::from_utf8_lossy(&line).trim_end().to_string());
    }
    lines
}

/// 一行 SSE 里可能同时有文字和多个工具调用分片。
fn parse_line(line: &str) -> Vec<Event> {
    let Some(data) = line.strip_prefix("data:").map(str::trim_start) else { return vec![] };
    if data == "[DONE]" {
        return vec![Event::Done];
    }
    let Ok(v) = serde_json::from_str::<Value>(data) else { return vec![] };
    let delta = &v["choices"][0]["delta"];
    let mut out = vec![];
    if let Some(text) = delta["content"].as_str().filter(|t| !t.is_empty()) {
        out.push(Event::Text(text.into()));
    }
    for (i, call) in delta["tool_calls"].as_array().into_iter().flatten().enumerate() {
        let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
        out.push(Event::Tool {
            // 有的服务不带 index，就按它在这一片里的位置算
            index: call["index"].as_u64().map_or(i, |n| n as usize),
            id: s(&call["id"]),
            name: s(&call["function"]["name"]),
            args: s(&call["function"]["arguments"]),
        });
    }
    out
}

/// 把分片并进第 `index` 个调用：id 和名字只在第一片出现，参数是一段段拼起来的。
fn merge(calls: &mut Vec<ToolCall>, index: usize, id: String, name: String, args: String) {
    if calls.len() <= index {
        calls.resize_with(index + 1, ToolCall::default);
    }
    let call = &mut calls[index];
    if !id.is_empty() {
        call.id = id;
    }
    call.name.push_str(&name);
    call.arguments.push_str(&args);
}

fn request(cfg: &Config, body: Value) -> Result<reqwest::RequestBuilder> {
    if cfg.model.is_empty() {
        return Err(Error::Msg("还没配置模型：请在设置里填模型名".into()));
    }
    Ok(reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .build()?
        .post(format!("{}/chat/completions", cfg.base_url.trim_end_matches('/')))
        .bearer_auth(&cfg.api_key)
        .json(&body))
}

async fn check(resp: reqwest::Response) -> Result<reqwest::Response> {
    if resp.status().is_success() {
        return Ok(resp);
    }
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    Err(Error::Msg(format!("模型接口返回 {status}：{body}")))
}

/// 测试连接：发一个只要 1 个 token 的请求，通了就算成功。
pub async fn ping(cfg: &Config) -> Result<()> {
    let body = json!({"model": cfg.model, "messages": [{"role": "user", "content": "hi"}], "max_tokens": 1});
    check(request(cfg, body)?.timeout(Duration::from_secs(30)).send().await?).await?;
    Ok(())
}

/// 调一次模型。每收到一段文字调一次 `on_delta`。
/// `tools` 是给模型看的工具定义（OpenAI 的 function 格式），为空就不带。
/// `cancel` 完成即停止。不需要取消时传 `std::future::pending()`。
pub async fn stream(
    cfg: &Config,
    messages: &[ChatMessage],
    tools: &[Value],
    cancel: impl Future<Output = ()>,
    mut on_delta: impl FnMut(&str),
) -> Result<Reply> {
    let mut body = json!({"model": cfg.model, "messages": messages, "stream": true});
    if !tools.is_empty() {
        body["tools"] = tools.into();
    }
    let mut cancel = pin!(cancel);
    let mut reply = Reply::default();
    let send = pin!(request(cfg, body)?.send());
    // 等首个响应的这段（本地模型可能要加载好一会儿）也要能取消
    let resp = match select(send, cancel.as_mut()).await {
        Either::Left((resp, _)) => check(resp?).await?,
        Either::Right(_) => return Ok(Reply { cancelled: true, ..reply }),
    };

    let mut buf = vec![];
    let mut bytes = resp.bytes_stream();
    'read: loop {
        let chunk = match select(bytes.next(), cancel.as_mut()).await {
            Either::Left((Some(chunk), _)) => chunk?,
            Either::Left((None, _)) => break,
            Either::Right(_) => return Ok(Reply { cancelled: true, tool_calls: vec![], ..reply }),
        };
        for event in drain_lines(&mut buf, &chunk).iter().flat_map(|l| parse_line(l)) {
            match event {
                Event::Text(t) => {
                    on_delta(&t);
                    reply.text.push_str(&t);
                }
                Event::Tool { index, id, name, args } => merge(&mut reply.tool_calls, index, id, name, args),
                Event::Done => break 'read,
            }
        }
    }
    // 没名字的调用没法执行，丢掉
    reply.tool_calls.retain(|c| !c.name.is_empty());
    if reply.text.is_empty() && reply.tool_calls.is_empty() {
        return Err(Error::Msg("模型没有返回内容".into()));
    }
    Ok(reply)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// 假的模型服务端：按顺序对每个请求回一段 SSE，并记下收到的请求体。
    /// `hang` 为真时最后不发 [DONE] 也不断开，用来测取消。
    pub(crate) fn fake_server(replies: Vec<Vec<Value>>, hang: bool) -> (String, std::sync::mpsc::Receiver<Value>) {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for deltas in replies {
                let (sock, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(sock);
                let mut len = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap();
                    }
                    if line == "\r\n" {
                        break;
                    }
                }
                let mut body = vec![0u8; len];
                reader.read_exact(&mut body).unwrap();
                let _ = tx.send(serde_json::from_slice(&body).unwrap());
                let mut sse: String = deltas.iter().map(|d| format!("data: {}\n\n", json!({"choices": [{"delta": d}]}))).collect();
                if !hang {
                    sse.push_str("data: [DONE]\n\n");
                }
                let mut sock = reader.into_inner();
                write!(sock, "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{sse}").unwrap();
                sock.flush().unwrap();
                if hang {
                    std::thread::sleep(Duration::from_secs(5));
                }
            }
        });
        (url, rx)
    }

    pub(crate) fn cfg(url: &str) -> Config {
        toml::from_str(&format!("base_url = \"{url}\"\nmodel = \"m\"")).unwrap()
    }

    pub(crate) fn block_on<T>(f: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
    }

    #[test]
    fn parses_sse_lines() {
        let text = |s: &str| vec![Event::Text(s.into())];
        assert_eq!(parse_line(r#"data: {"choices":[{"delta":{"content":"你好"}}]}"#), text("你好"));
        assert_eq!(parse_line(r#"data:{"choices":[{"delta":{"content":"a"}}]}"#), text("a"));
        assert_eq!(parse_line("data: [DONE]"), [Event::Done]);
        assert!(parse_line(r#"data: {"choices":[{"delta":{"role":"assistant"}}]}"#).is_empty());
        assert!(parse_line(": keep-alive").is_empty());
        assert!(parse_line("").is_empty());
    }

    #[test]
    fn lines_survive_split_multibyte_chunks() {
        let raw = "data: 你好\n\ndata: [DONE]\n".as_bytes();
        let cut = 8; // 落在「你」的三个字节中间
        let mut buf = vec![];
        let mut lines = drain_lines(&mut buf, &raw[..cut]);
        assert!(lines.is_empty());
        lines.extend(drain_lines(&mut buf, &raw[cut..]));
        assert_eq!(lines, ["data: 你好", "", "data: [DONE]"]);
        assert!(buf.is_empty());
    }

    /// 两个工具调用的参数被拆成多片、交错到达，要能各自拼回完整的 JSON。
    #[test]
    fn reassembles_tool_calls_from_fragments() {
        let call = |index: u64, id: &str, name: &str, args: &str| {
            let mut c = json!({"index": index, "function": {"arguments": args}});
            if !id.is_empty() {
                c["id"] = id.into();
                c["function"]["name"] = name.into();
            }
            json!({"tool_calls": [c]})
        };
        let (url, rx) = fake_server(
            vec![vec![
                json!({"content": "我看看。"}),
                call(0, "c0", "read_file", ""),
                call(0, "", "", "{\"path\":"),
                call(1, "c1", "list_dir", "{\"pa"),
                call(0, "", "", "\"a.md\"}"),
                call(1, "", "", "th\":\"~\"}"),
            ]],
            false,
        );
        let tools = [json!({"type": "function", "function": {"name": "read_file"}})];
        let reply = block_on(stream(&cfg(&url), &[ChatMessage::new("user", "hi")], &tools, std::future::pending(), |_| {})).unwrap();
        assert_eq!(reply.text, "我看看。");
        assert_eq!(
            reply.tool_calls,
            [
                ToolCall { id: "c0".into(), name: "read_file".into(), arguments: "{\"path\":\"a.md\"}".into() },
                ToolCall { id: "c1".into(), name: "list_dir".into(), arguments: "{\"path\":\"~\"}".into() },
            ]
        );
        let sent = rx.recv().unwrap();
        assert_eq!(sent["tools"][0]["function"]["name"], "read_file");
        assert_eq!(sent["messages"][0], json!({"role": "user", "content": "hi"}));
    }

    #[test]
    fn plain_reply_sends_no_tools_field() {
        let (url, rx) = fake_server(vec![vec![json!({"content": "在。"})]], false);
        let reply = block_on(stream(&cfg(&url), &[], &[], std::future::pending(), |_| {})).unwrap();
        assert_eq!(reply, Reply { text: "在。".into(), ..Default::default() });
        assert!(rx.recv().unwrap().get("tools").is_none());
    }

    /// 假服务端先吐一段就卡住：取消后应立刻返回已收到的部分，而不是等到超时。
    #[test]
    fn cancel_returns_partial_reply() {
        let (url, _rx) = fake_server(vec![vec![json!({"content": "你"})]], true);
        let start = std::time::Instant::now();
        let mut seen = String::new();
        let cancel = async { tokio::time::sleep(Duration::from_millis(300)).await };
        let reply = block_on(stream(&cfg(&url), &[], &[], cancel, |t| seen.push_str(t))).unwrap();
        assert_eq!((reply.text.as_str(), seen.as_str(), reply.cancelled), ("你", "你", true));
        assert!(start.elapsed() < Duration::from_secs(3), "取消后没有立刻返回");
    }
}
