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
    /// 思考过程的一段（会思考的模型在正文之前给出）
    Thinking(String),
    /// 工具调用的一个分片：第几个调用（有的服务不带 index），以及这一片带来的 id / 名字 / 参数片段
    Tool {
        index: Option<usize>,
        id: String,
        name: String,
        args: String,
    },
    /// 服务端在 HTTP 200 SSE 流里返回的错误帧
    Error(String),
    Done,
}

/// 模型一次调用的结果
#[derive(Debug, Default, PartialEq)]
pub struct Reply {
    pub text: String,
    /// 思考过程。只给人看，不会再发回给模型
    pub thinking: String,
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

/// 单次回复最多接受多少个工具调用分片下标，防异常大 index 溢出或 OOM
const MAX_TOOL_CALLS: usize = 64;
/// 流式读取相邻两个分片之间的最长等待时间，防连接半开永久卡住全局队锁
const READ_TIMEOUT: Duration = Duration::from_secs(240);

/// 一行 SSE 里可能同时有文字和多个工具调用分片。
fn parse_line(line: &str) -> Vec<Event> {
    let Some(data) = line.strip_prefix("data:").map(str::trim_start) else { return vec![] };
    if data == "[DONE]" {
        return vec![Event::Done];
    }
    let Ok(v) = serde_json::from_str::<Value>(data) else { return vec![] };
    if !v["error"].is_null() {
        let msg = v["error"]["message"].as_str().map(String::from).unwrap_or_else(|| v["error"].to_string());
        return vec![Event::Error(msg)];
    }
    let delta = &v["choices"][0]["delta"];
    let mut out = vec![];
    // 各家的字段名不一样：oMLX / vLLM / DeepSeek 用 reasoning_content，有的用 reasoning
    if let Some(text) = delta["reasoning_content"].as_str().or(delta["reasoning"].as_str()).filter(|t| !t.is_empty()) {
        out.push(Event::Thinking(text.into()));
    }
    if let Some(text) = delta["content"].as_str().filter(|t| !t.is_empty()) {
        out.push(Event::Text(text.into()));
    }
    for (i, call) in delta["tool_calls"].as_array().into_iter().flatten().enumerate() {
        let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
        let index = call["index"].as_u64().and_then(|n| usize::try_from(n).ok()).or_else(|| (i > 0).then_some(i));
        out.push(Event::Tool { index, id: s(&call["id"]), name: s(&call["function"]["name"]), args: s(&call["function"]["arguments"]) });
    }
    out
}

/// 把分片并进第 `index` 个调用：id 和名字只在第一片出现，参数是一段段拼起来的。
fn merge(calls: &mut Vec<ToolCall>, index: Option<usize>, id: String, name: String, args: String) {
    let idx = match index {
        Some(n) if n < MAX_TOOL_CALLS => n,
        Some(_) => return,
        None => {
            // 服务端省略 index 时：新分片带着不同的非空 id 就当作新调用，否则续接最后一条
            if !id.is_empty() && calls.last().is_some_and(|c| !c.id.is_empty() && c.id != id) {
                if calls.len() >= MAX_TOOL_CALLS {
                    return;
                }
                calls.len()
            } else {
                calls.len().saturating_sub(1)
            }
        }
    };
    if calls.len() <= idx {
        calls.resize_with(idx + 1, ToolCall::default);
    }
    let call = &mut calls[idx];
    if !id.is_empty() {
        call.id = id;
    }
    call.name.push_str(&name);
    call.arguments.push_str(&args);
}

fn is_loopback(url: &str) -> bool {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .is_some_and(|h| matches!(h.as_str(), "127.0.0.1" | "localhost" | "[::1]" | "::1"))
}

fn request(cfg: &Config, mut body: Value) -> Result<reqwest::RequestBuilder> {
    if cfg.model.is_empty() {
        return Err(Error::Msg("还没配置模型：请在设置里填模型名".into()));
    }
    // 这个模型配的额外参数原样并进请求体（比如关掉思考的开关），但不允许覆写核心控制字段
    if let (Some(body), Ok(Value::Object(extra))) = (body.as_object_mut(), serde_json::to_value(&cfg.extra)) {
        for (k, v) in extra {
            if !matches!(k.as_str(), "model" | "messages" | "stream" | "tools") {
                body.insert(k, v);
            }
        }
    }
    let mut builder =
        reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).connect_timeout(Duration::from_secs(10)).read_timeout(READ_TIMEOUT);
    if is_loopback(&cfg.base_url) {
        builder = builder.no_proxy();
    }
    let mut req = builder.build()?.post(format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'))).json(&body);
    if !cfg.api_key.trim().is_empty() {
        req = req.bearer_auth(cfg.api_key.trim());
    }
    Ok(req)
}

async fn check(resp: reqwest::Response) -> Result<reqwest::Response> {
    if resp.status().is_success() {
        return Ok(resp);
    }
    let status = resp.status();
    let mut buf = vec![];
    let mut stream = resp.bytes_stream();
    while let Some(Ok(chunk)) = stream.next().await {
        let left = 4096usize.saturating_sub(buf.len());
        buf.extend_from_slice(&chunk[..chunk.len().min(left)]);
        if buf.len() >= 4096 {
            break;
        }
    }
    Err(Error::Msg(format!("模型接口返回 {status}：{}", String::from_utf8_lossy(&buf))))
}

/// 测试连接：发一个只要 1 个 token 的请求，通了就算成功。
pub async fn ping(cfg: &Config) -> Result<()> {
    let body = json!({"model": cfg.model, "messages": [{"role": "user", "content": "hi"}], "max_tokens": 1});
    check(request(cfg, body)?.timeout(Duration::from_secs(30)).send().await?).await?;
    Ok(())
}

/// 图片文件的类型，按扩展名。
pub(crate) fn mime(path: &str) -> &'static str {
    if path.ends_with(".jpg") || path.ends_with(".jpeg") {
        "image/jpeg"
    } else if path.ends_with(".webp") {
        "image/webp"
    } else {
        "image/png"
    }
}

/// 消息的请求格式。带图片的消息，内容换成「文字 + 图片」的数组，图片读成 data URL。
/// 文件读不到（被删了）就跳过那一张。
fn wire(messages: &[ChatMessage]) -> Value {
    use base64::Engine;
    let mut out = json!(messages);
    for (m, v) in messages.iter().zip(out.as_array_mut().into_iter().flatten()).filter(|(m, _)| !m.images.is_empty()) {
        let mut parts = vec![];
        if !m.content.is_empty() {
            parts.push(json!({"type": "text", "text": m.content}));
        }
        parts.extend(m.images.iter().filter_map(|path| {
            let data = base64::engine::general_purpose::STANDARD.encode(std::fs::read(path).ok()?);
            Some(json!({"type": "image_url", "image_url": {"url": format!("data:{};base64,{data}", mime(path))}}))
        }));
        if !parts.is_empty() {
            v["content"] = parts.into();
        }
    }
    out
}

/// 模型流式给出的一段
pub enum Piece<'a> {
    Text(&'a str),
    Thinking(&'a str),
}

/// 调一次模型，只关心正文。每收到一段文字调一次 `on_delta`。
pub async fn stream(
    cfg: &Config,
    messages: &[ChatMessage],
    tools: &[Value],
    cancel: impl Future<Output = ()>,
    mut on_delta: impl FnMut(&str),
) -> Result<Reply> {
    stream_pieces(cfg, messages, tools, cancel, |p| {
        if let Piece::Text(t) = p {
            on_delta(t)
        }
    })
    .await
}

/// 调一次模型。每收到一段正文或思考调一次 `on_piece`。
/// `tools` 是给模型看的工具定义（OpenAI 的 function 格式），为空就不带。
/// `cancel` 完成即停止。不需要取消时传 `std::future::pending()`。
pub async fn stream_pieces(
    cfg: &Config,
    messages: &[ChatMessage],
    tools: &[Value],
    cancel: impl Future<Output = ()>,
    mut on_piece: impl FnMut(Piece),
) -> Result<Reply> {
    let mut body = json!({"model": cfg.model, "messages": wire(messages), "stream": true});
    if !tools.is_empty() {
        body["tools"] = tools.into();
    }
    let mut cancel = pin!(cancel);
    let mut reply = Reply::default();
    let req = request(cfg, body)?;
    let local = is_loopback(&cfg.base_url);
    let send = pin!(async {
        if local {
            drop(crate::image::LOCAL_BUSY.lock().await); // 本机正在生图就等它画完
        }
        check(req.send().await?).await
    });
    // 等首个响应及错误体读取的这段（本地模型可能要加载好一会儿）也要能取消
    let resp = match select(send, cancel.as_mut()).await {
        Either::Left((resp, _)) => resp?,
        Either::Right(_) => return Ok(Reply { cancelled: true, ..reply }),
    };

    let mut buf = vec![];
    // 响应的开头留一份，模型什么都没说时放进报错里，方便看服务端到底回了什么
    let mut head = vec![];
    let mut bytes = resp.bytes_stream();
    'read: loop {
        let (chunk, eof) = match select(bytes.next(), cancel.as_mut()).await {
            Either::Left((Some(chunk), _)) => (chunk?.to_vec(), false),
            // 流结束了：最后一行可能没有换行符，补一个让它也被处理，处理完即退出不再二次 poll
            Either::Left((None, _)) => (b"\n".to_vec(), true),
            Either::Right(_) => return Ok(Reply { cancelled: true, tool_calls: vec![], ..reply }),
        };
        if head.len() < 600 {
            head.extend_from_slice(&chunk[..chunk.len().min(600 - head.len())]);
        }
        for event in drain_lines(&mut buf, &chunk).iter().flat_map(|l| parse_line(l)) {
            match event {
                Event::Text(t) => {
                    // 会思考的模型常在正文前留几个空行，开头的空白一律不要
                    let t = if reply.text.is_empty() { t.trim_start() } else { t.as_str() };
                    if !t.is_empty() {
                        on_piece(Piece::Text(t));
                        reply.text.push_str(t);
                    }
                }
                Event::Thinking(t) => {
                    let t = if reply.thinking.is_empty() { t.trim_start() } else { t.as_str() };
                    if !t.is_empty() {
                        on_piece(Piece::Thinking(t));
                        reply.thinking.push_str(t);
                    }
                }
                Event::Tool { index, id, name, args } => merge(&mut reply.tool_calls, index, id, name, args),
                Event::Error(e) => return Err(Error::Msg(format!("模型接口返回错误：{e}"))),
                Event::Done => break 'read,
            }
        }
        if eof {
            break;
        }
    }
    // 没名字的调用没法执行，丢掉
    reply.tool_calls.retain(|c| !c.name.is_empty());
    if reply.text.is_empty() && reply.tool_calls.is_empty() {
        return Err(Error::Msg(format!("模型没有返回内容。服务端回的是：{}", String::from_utf8_lossy(&head).trim())));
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

    /// 最后一行后面没有换行符就断开了，这一行也要算数。
    #[test]
    fn last_line_without_newline_still_counts() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let _ = sock.read(&mut [0u8; 8192]);
            write!(sock, "HTTP/1.1 200 OK\r\nconnection: close\r\n\r\ndata: {{\"choices\":[{{\"delta\":{{\"content\":\"在。\"}}}}]}}").unwrap();
        });
        let reply = block_on(stream(&cfg(&url), &[], &[], std::future::pending(), |_| {})).unwrap();
        assert_eq!(reply.text, "在。");
    }

    #[test]
    fn parse_line_handles_sse_errors_and_caps_tool_index() {
        assert_eq!(parse_line(r#"data: {"error":{"message":"rate limit"}}"#), [Event::Error("rate limit".into())]);
        let mut calls = vec![];
        // 超大 index 不应 panic 或 OOM
        merge(&mut calls, Some(usize::MAX), "bad".into(), "x".into(), "{}".into());
        assert!(calls.is_empty());
        // 省略 index 但带不同 id 时分成两个调用，不拼坏
        merge(&mut calls, None, "c1".into(), "read_file".into(), "{\"a\":1}".into());
        merge(&mut calls, None, "c2".into(), "list_dir".into(), "{\"b\":2}".into());
        assert_eq!(calls.len(), 2);
        assert_eq!((calls[0].name.as_str(), calls[1].name.as_str()), ("read_file", "list_dir"));
    }

    #[test]
    fn plain_reply_sends_no_tools_field() {
        let (url, rx) = fake_server(vec![vec![json!({"content": "在。"})]], false);
        let reply = block_on(stream(&cfg(&url), &[], &[], std::future::pending(), |_| {})).unwrap();
        assert_eq!(reply, Reply { text: "在。".into(), ..Default::default() });
        assert!(rx.recv().unwrap().get("tools").is_none());
    }

    /// 思考型模型：思考的内容不算回复，正文前的空行去掉，正文中间的换行保留。
    #[test]
    fn drops_reasoning_and_leading_blank_lines() {
        let (url, rx) = fake_server(
            vec![vec![
                json!({"reasoning_content": "用户在问我在不在"}),
                json!({"content": "\n"}),
                json!({"content": "\n在。"}),
                json!({"content": "\n\n说。"}),
            ]],
            false,
        );
        let mut config = cfg(&url);
        config.extra = toml::from_str("chat_template_kwargs = { enable_thinking = false }\ntemperature = 0.7").unwrap();
        let mut seen = vec![];
        let reply = block_on(stream(&config, &[], &[], std::future::pending(), |t| seen.push(t.to_string()))).unwrap();
        assert_eq!(reply.text, "在。\n\n说。");
        assert_eq!(seen, ["在。", "\n\n说。"]);
        // 额外参数并进了请求体
        let sent = rx.recv().unwrap();
        assert_eq!(sent["chat_template_kwargs"], json!({"enable_thinking": false}));
        assert_eq!((sent["temperature"].as_f64(), sent["stream"].as_bool()), (Some(0.7), Some(true)));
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

    #[test]
    fn images_become_content_parts() {
        let file = std::env::temp_dir().join(format!("yori-wire-{}.jpg", std::process::id()));
        std::fs::write(&file, b"abc").unwrap();
        let mut with = ChatMessage::new("user", "看这张");
        with.images = vec![file.display().to_string(), "/no/such.png".into()];
        let mut only = ChatMessage::new("user", "");
        only.images = with.images[..1].to_vec();
        let v = wire(&[ChatMessage::new("system", "p"), with, only]);
        assert_eq!(v[0]["content"], "p", "没图的消息还是一段文字");
        assert_eq!(
            v[1]["content"],
            json!([{"type": "text", "text": "看这张"}, {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,YWJj"}}]),
            "读不到的那张跳过"
        );
        assert_eq!(v[2]["content"].as_array().unwrap().len(), 1, "只有图没有字");
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn thinking_is_streamed_apart_from_the_text() {
        let (url, _rx) =
            fake_server(vec![vec![json!({"reasoning_content": "\n用户问"}), json!({"reasoning": "一加一。"}), json!({"content": "\n\n二。"})]], false);
        let mut seen = vec![];
        let reply = block_on(stream_pieces(&cfg(&url), &[ChatMessage::new("user", "1+1")], &[], std::future::pending(), |p| {
            seen.push(match p {
                Piece::Thinking(t) => format!("想:{t}"),
                Piece::Text(t) => format!("说:{t}"),
            })
        }))
        .unwrap();
        assert_eq!(seen, ["想:用户问", "想:一加一。", "说:二。"]);
        assert_eq!((reply.thinking.as_str(), reply.text.as_str()), ("用户问一加一。", "二。"));
        // 只要正文的调用方不受影响
        let (url, _rx) = fake_server(vec![vec![json!({"reasoning_content": "想"}), json!({"content": "二。"})]], false);
        let mut said = String::new();
        block_on(stream(&cfg(&url), &[ChatMessage::new("user", "1+1")], &[], std::future::pending(), |t| said.push_str(t))).unwrap();
        assert_eq!(said, "二。");
    }
}
