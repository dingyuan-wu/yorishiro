//! OpenAI 兼容的流式对话：POST {base_url}/chat/completions。

use crate::config::Config;
use crate::context::ChatMessage;
use crate::{Error, Result};
use futures_util::future::{select, Either};
use futures_util::StreamExt;
use serde_json::json;
use std::future::Future;
use std::pin::pin;
use std::time::Duration;

#[derive(Debug, PartialEq)]
enum Event {
    Text(String),
    Done,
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

fn parse_line(line: &str) -> Option<Event> {
    let data = line.strip_prefix("data:")?.trim_start();
    if data == "[DONE]" {
        return Some(Event::Done);
    }
    let v: serde_json::Value = serde_json::from_str(data).ok()?;
    let text = v["choices"][0]["delta"]["content"].as_str()?;
    (!text.is_empty()).then(|| Event::Text(text.into()))
}

fn request(cfg: &Config, body: serde_json::Value) -> Result<reqwest::RequestBuilder> {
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

/// 每收到一段文字调一次 `on_delta`，结束后返回完整回复。
/// `cancel` 完成即停止：返回已收到的部分，可能为空串。不需要取消时传 `std::future::pending()`。
pub async fn stream(
    cfg: &Config,
    messages: &[ChatMessage],
    cancel: impl Future<Output = ()>,
    mut on_delta: impl FnMut(&str),
) -> Result<String> {
    let mut cancel = pin!(cancel);
    let send = pin!(request(cfg, json!({"model": cfg.model, "messages": messages, "stream": true}))?.send());
    // 等首个响应的这段（本地模型可能要加载好一会儿）也要能取消
    let resp = match select(send, cancel.as_mut()).await {
        Either::Left((resp, _)) => check(resp?).await?,
        Either::Right(_) => return Ok(String::new()),
    };

    let mut full = String::new();
    let mut buf = vec![];
    let mut bytes = resp.bytes_stream();
    'read: loop {
        let chunk = match select(bytes.next(), cancel.as_mut()).await {
            Either::Left((Some(chunk), _)) => chunk?,
            Either::Left((None, _)) => break,
            Either::Right(_) => return Ok(full),
        };
        for line in drain_lines(&mut buf, &chunk) {
            match parse_line(&line) {
                Some(Event::Text(t)) => {
                    on_delta(&t);
                    full.push_str(&t);
                }
                Some(Event::Done) => break 'read,
                None => {}
            }
        }
    }
    if full.is_empty() {
        return Err(Error::Msg("模型没有返回内容".into()));
    }
    Ok(full)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sse_lines() {
        let text = |s: &str| Some(Event::Text(s.into()));
        assert_eq!(parse_line(r#"data: {"choices":[{"delta":{"content":"你好"}}]}"#), text("你好"));
        assert_eq!(parse_line(r#"data:{"choices":[{"delta":{"content":"a"}}]}"#), text("a"));
        assert_eq!(parse_line("data: [DONE]"), Some(Event::Done));
        assert_eq!(parse_line(r#"data: {"choices":[{"delta":{"role":"assistant"}}]}"#), None);
        assert_eq!(parse_line(": keep-alive"), None);
        assert_eq!(parse_line(""), None);
    }

    /// 假服务端先吐一段就卡住：取消后应立刻返回已收到的部分，而不是等到超时。
    #[test]
    fn cancel_returns_partial_reply() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let _ = sock.read(&mut [0u8; 4096]);
            let body = "data: {\"choices\":[{\"delta\":{\"content\":\"你\"}}]}\n\n";
            write!(sock, "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n", body.len()).unwrap();
            sock.flush().unwrap();
            std::thread::sleep(Duration::from_secs(5)); // 不发 [DONE]，也不断开
        });
        let cfg: Config = toml::from_str(&format!("base_url = \"http://127.0.0.1:{port}\"\nmodel = \"m\"")).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let start = std::time::Instant::now();
        let mut seen = String::new();
        let cancel = async { tokio::time::sleep(Duration::from_millis(300)).await };
        let reply = rt.block_on(stream(&cfg, &[], cancel, |t| seen.push_str(t))).unwrap();
        assert_eq!((reply.as_str(), seen.as_str()), ("你", "你"));
        assert!(start.elapsed() < Duration::from_secs(3), "取消后没有立刻返回");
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
}
