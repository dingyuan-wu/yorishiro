//! MCP（Model Context Protocol）客户端：把外部的工具服务接进来，角色就能用它们的工具，不用为每个服务单独写代码。
//!
//! 两种连法：`url` 是 HTTP 的（一次请求一次回应，回应可能是 JSON 也可能是一段 SSE），
//! `command` 是在本机起一个进程、通过标准输入输出一行一条 JSON 地说话。
//!
//! 每次列工具、每次调用都重新握一次手，不留长连接。
// ponytail: 每次调用都重新握手（本机进程的还要重新起进程），慢但没有状态要管。
// 工具用得频繁、或者服务起得慢时，改成每个服务留一个常驻的会话

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const PROTOCOL: &str = "2025-06-18";
const TIMEOUT: Duration = Duration::from_secs(40);
/// 工具清单留多久再重新去问
const CATALOG_TTL: Duration = Duration::from_secs(600);
/// 单次 MCP HTTP 响应体上限（2 MB），防异常服务打爆内存
const MAX_HTTP_BYTES: usize = 2 * 1024 * 1024;
/// 一个服务最多接进来多少个工具。再多上下文装不下，小模型也挑不过来
pub const MAX_TOOLS_PER_SERVER: usize = 30;

/// 配置里的一个 MCP 服务
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Server {
    /// 自己起的名字，只用小写字母、数字和连字符。工具名里会带上它
    pub name: String,
    /// HTTP 的服务地址。和 `command` 二选一
    pub url: String,
    /// 在本机启动的命令和参数，比如 `["npx", "-y", "@modelcontextprotocol/server-filesystem", "/某个目录"]`
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    /// HTTP 请求带的头，放密钥用，比如 `{ Authorization = "Bearer xxx" }`（用 BTreeMap 保证缓存键序列化顺序稳定）
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// 启动本机命令时加的环境变量
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// 只接这几个工具。不写就全接（有上限）
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// 停用：配置留着，但不连接，工具也不给角色
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
}

impl Server {
    /// 配置对不对。报错是给人看的。
    pub fn check(&self) -> Result<(), String> {
        if self.name.is_empty() || !self.name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
            return Err("名字只能用小写字母、数字和连字符".into());
        }
        if self.url.trim().is_empty() == self.command.is_empty() {
            return Err("网址和本机命令要填一个，且只填一个".into());
        }
        if !(self.url.is_empty() || self.url.starts_with("http://") || self.url.starts_with("https://")) {
            return Err("网址要以 http:// 或 https:// 开头".into());
        }
        Ok(())
    }
}

/// 接进来的一个工具
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Tool {
    /// 给模型用的名字：`mcp_<服务>_<工具>`
    pub name: String,
    pub server: String,
    /// 它在服务那边本来的名字
    pub remote: String,
    pub description: String,
    /// 服务给的参数说明（JSON Schema），原样交给模型
    pub schema: Value,
    /// 服务自己声明这个工具只读、不改任何东西。没声明的都当作会改东西，先问用户
    pub read_only: bool,
}

/// 一个服务现在的状态，给设置页看
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Status {
    pub name: String,
    /// 没被停用
    pub enabled: bool,
    /// 接进来的工具名（服务那边的名字）
    pub tools: Vec<String>,
    /// 连不上或者出错时的原因
    pub error: Option<String>,
}

fn rpc(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

fn init_params() -> Value {
    json!({"protocolVersion": PROTOCOL, "capabilities": {}, "clientInfo": {"name": "yorishiro", "version": env!("CARGO_PKG_VERSION")}})
}

/// 从回应里找出编号对得上的那一条。回应可能是一个 JSON，也可能是 SSE（每条前面有 `data:`，中间可能夹着通知）。
fn pick(body: &str, id: u64) -> Result<Value, String> {
    let candidates = body.lines().map(|l| l.strip_prefix("data:").unwrap_or(l).trim()).filter(|l| l.starts_with('{'));
    let found = candidates.filter_map(|l| serde_json::from_str::<Value>(l).ok()).find(|v| v["id"].as_u64() == Some(id));
    let v = found
        .or_else(|| serde_json::from_str::<Value>(body.trim()).ok().filter(|v| v["id"].as_u64() == Some(id)))
        .ok_or("the service sent no usable reply.")?;
    if !v["error"].is_null() {
        let msg = v["error"]["message"].as_str().map(String::from).unwrap_or_else(|| v["error"].to_string());
        return Err(format!("the service reported an error: {msg}"));
    }
    Ok(v["result"].clone())
}

async fn read_body(resp: reqwest::Response) -> Result<String, String> {
    let mut body = vec![];
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("could not read service reply: {}", e.without_url()))?;
        if body.len() + chunk.len() > MAX_HTTP_BYTES {
            return Err("the service reply was too large.".into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// HTTP：握手，然后发一个请求。禁用自动重定向，防止自定义密钥头随跨站跳转泄露
async fn http(server: &Server, method: &str, params: Value) -> Result<Value, String> {
    let client = reqwest::Client::builder().timeout(TIMEOUT).redirect(reqwest::redirect::Policy::none()).build().map_err(|e| e.to_string())?;
    let post = |body: Value, session: Option<&str>| {
        let mut req = client.post(&server.url).header("Accept", "application/json, text/event-stream").header("MCP-Protocol-Version", PROTOCOL).json(&body);
        for (k, v) in &server.headers {
            req = req.header(k, v);
        }
        if let Some(s) = session {
            req = req.header("Mcp-Session-Id", s);
        }
        req.send()
    };
    let unreachable = |e: reqwest::Error| format!("could not reach the service: {}", e.without_url());

    let resp = post(rpc(1, "initialize", init_params()), None).await.map_err(unreachable)?;
    if !resp.status().is_success() {
        return Err(format!("the service returned HTTP {} to the handshake.", resp.status()));
    }
    let session = resp.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()).map(String::from);
    pick(&read_body(resp).await?, 1)?;
    // 这一条是通知，没有回应可等；有的服务不认它也没关系
    let _ = post(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}), session.as_deref()).await;

    let resp = post(rpc(2, method, params), session.as_deref()).await.map_err(unreachable)?;
    if !resp.status().is_success() {
        return Err(format!("the service returned HTTP {}.", resp.status()));
    }
    pick(&read_body(resp).await?, 2)
}

async fn say(stdin: &mut tokio::process::ChildStdin, v: Value) -> Result<(), String> {
    stdin.write_all(format!("{v}\n").as_bytes()).await.map_err(|e| format!("the service closed its input: {e}"))
}

/// 一直读到编号对得上的那条。中间可能夹着日志或通知
async fn wait(lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>, id: u64) -> Result<Value, String> {
    while let Some(line) = lines.next_line().await.map_err(|e| e.to_string())? {
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else { continue };
        if v["id"].as_u64() == Some(id) {
            return pick(&line, id);
        }
    }
    Err("the service exited before replying.".into())
}

/// 本机进程：起进程，握手，发一个请求，读到回应就把进程结束掉。
async fn stdio(server: &Server, method: &str, params: Value) -> Result<Value, String> {
    let (program, args) = server.command.split_first().ok_or("the command is empty.")?;
    let mut child = tokio::process::Command::new(crate::tool::expand(program))
        .args(args)
        .envs(&server.env)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("could not start `{program}`: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("no stdin")?;
    let mut lines = BufReader::new(child.stdout.take().ok_or("no stdout")?).lines();
    let work = async {
        say(&mut stdin, rpc(1, "initialize", init_params())).await?;
        wait(&mut lines, 1).await?;
        say(&mut stdin, json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await?;
        say(&mut stdin, rpc(2, method, params)).await?;
        wait(&mut lines, 2).await
    };
    tokio::time::timeout(TIMEOUT, work).await.map_err(|_| format!("the service did not reply within {} seconds.", TIMEOUT.as_secs()))?
}

async fn request(server: &Server, method: &str, params: Value) -> Result<Value, String> {
    if !server.url.is_empty() {
        http(server, method, params).await
    } else {
        stdio(server, method, params).await
    }
}

/// 工具名只留模型接口允许的字符
fn clean(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect()
}

/// 问一个服务有哪些工具。
pub async fn list(server: &Server) -> Result<Vec<Tool>, String> {
    let result = request(server, "tools/list", json!({})).await?;
    let tools = result["tools"].as_array().ok_or("the service did not list any tools.")?;
    Ok(tools
        .iter()
        .filter_map(|t| {
            let remote = t["name"].as_str()?.to_string();
            if !server.tools.is_empty() && !server.tools.contains(&remote) {
                return None;
            }
            let mut name = format!("mcp_{}_{}", clean(&server.name), clean(&remote));
            name.truncate(64);
            let schema = if t["inputSchema"].is_object() { t["inputSchema"].clone() } else { json!({"type": "object", "properties": {}}) };
            // 说明太长的截短：有的服务一个工具写上千字，十几个工具就把上下文占满了
            let description: String = t["description"].as_str().unwrap_or_default().chars().take(400).collect();
            Some(Tool {
                name,
                server: server.name.clone(),
                remote,
                description,
                schema,
                read_only: t["annotations"]["readOnlyHint"].as_bool().unwrap_or(false),
            })
        })
        .take(MAX_TOOLS_PER_SERVER)
        .collect())
}

/// 调一个工具，返回它给的文字。
pub async fn call(server: &Server, remote: &str, args: &Value) -> Result<String, String> {
    let result = request(server, "tools/call", json!({"name": remote, "arguments": args})).await?;
    let text: Vec<&str> = result["content"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str()).collect();
    let text = if text.is_empty() { result["structuredContent"].to_string() } else { text.join("\n") };
    if result["isError"].as_bool() == Some(true) {
        Err(text)
    } else {
        Ok(text)
    }
}

type Cache = HashMap<String, (Instant, Result<Vec<Tool>, String>)>;
static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

/// 缓存的键带上服务的全部配置：改了地址或命令就当作另一个服务，重新去问
fn key(server: &Server) -> String {
    serde_json::to_string(server).unwrap_or_default()
}

/// 已经问到手的工具，不联网。还没问过的服务不算在内。
pub fn cached(servers: &[Server]) -> Vec<Tool> {
    let Ok(cache) = CACHE.lock() else { return vec![] };
    servers.iter().filter(|s| !s.disabled).filter_map(|s| cache.as_ref()?.get(&key(s))?.1.clone().ok()).flatten().collect()
}

/// 所有配置了的服务现在能用的工具，和每个服务的状态。清单会留十分钟；`refresh` 为真时全部重新问。
pub async fn catalog(servers: &[Server], refresh: bool) -> (Vec<Tool>, Vec<Status>) {
    let (mut tools, mut status) = (vec![], vec![]);
    for server in servers {
        if server.disabled {
            status.push(Status { name: server.name.clone(), enabled: false, tools: vec![], error: None });
            continue;
        }
        let k = key(server);
        let cached = CACHE.lock().ok().and_then(|c| c.as_ref()?.get(&k).cloned()).filter(|(at, _)| !refresh && at.elapsed() < CATALOG_TTL);
        let result = match cached {
            Some((_, result)) => result,
            None => {
                let result = match server.check() {
                    Ok(()) => list(server).await,
                    Err(e) => Err(e),
                };
                if let Ok(mut cache) = CACHE.lock() {
                    let map = cache.get_or_insert_with(HashMap::new);
                    map.retain(|_, (at, _)| at.elapsed() < CATALOG_TTL);
                    map.insert(k, (Instant::now(), result.clone()));
                }
                result
            }
        };
        match result {
            Ok(list) => {
                status.push(Status { name: server.name.clone(), enabled: true, tools: list.iter().map(|t| t.remote.clone()).collect(), error: None });
                tools.extend(list);
            }
            Err(e) => status.push(Status { name: server.name.clone(), enabled: true, tools: vec![], error: Some(e) }),
        }
    }
    (tools, status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::tests::block_on;

    /// 假的 HTTP 服务：按顺序对每个请求回一段给定的正文，并记下收到的请求体和头。
    fn fake_http(replies: Vec<(&'static str, String)>) -> (String, std::sync::mpsc::Receiver<(String, Value)>) {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}/mcp", listener.local_addr().unwrap().port());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for (extra_header, body) in replies {
                let (sock, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(sock);
                let (mut length, mut head) = (0, String::new());
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap();
                    }
                    head.push_str(&line.to_ascii_lowercase());
                }
                let mut buf = vec![0; length];
                reader.read_exact(&mut buf).unwrap();
                tx.send((head, serde_json::from_slice(&buf).unwrap_or_default())).unwrap();
                let mut sock = reader.into_inner();
                write!(sock, "HTTP/1.1 200 OK\r\n{extra_header}content-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        (url, rx)
    }

    #[test]
    fn http_handshake_list_and_call() {
        let init = json!({"jsonrpc": "2.0", "id": 1, "result": {"protocolVersion": PROTOCOL}}).to_string();
        let tools = json!({"jsonrpc": "2.0", "id": 2, "result": {"tools": [
            {"name": "search.docs", "description": "Search", "inputSchema": {"type": "object", "properties": {"q": {"type": "string"}}}, "annotations": {"readOnlyHint": true}},
            {"name": "delete", "description": "x".repeat(900)},
            {"name": "hidden"}
        ]}});
        // 回应是 SSE，正文前面还夹着一条通知
        let sse = format!("event: message\ndata: {}\n\ndata: {tools}\n\n", json!({"jsonrpc": "2.0", "method": "notifications/progress"}));
        let (url, rx) = fake_http(vec![("mcp-session-id: s1\r\n", init.clone()), ("", String::new()), ("", sse)]);
        let server = Server {
            name: "docs".into(),
            url,
            headers: BTreeMap::from([("Authorization".into(), "Bearer k".into())]),
            tools: vec!["search.docs".into(), "delete".into()],
            ..Default::default()
        };
        let got = block_on(list(&server)).unwrap();
        assert_eq!(
            got.iter().map(|t| (t.name.as_str(), t.read_only)).collect::<Vec<_>>(),
            [("mcp_docs_search_docs", true), ("mcp_docs_delete", false)],
            "名字里的点换掉，没列进白名单的不接"
        );
        assert_eq!(got[1].description.chars().count(), 400, "太长的说明截短");
        let requests: Vec<_> = rx.iter().take(3).collect();
        assert_eq!((requests[0].1["method"].as_str(), requests[2].1["method"].as_str()), (Some("initialize"), Some("tools/list")));
        assert!(requests[0].0.contains("authorization: bearer k") && requests[2].0.contains("mcp-session-id: s1"), "带上密钥和握手拿到的会话号");

        let called =
            json!({"jsonrpc": "2.0", "id": 2, "result": {"content": [{"type": "text", "text": "找到两篇"}, {"type": "text", "text": "第二段"}]}}).to_string();
        let (url, rx) = fake_http(vec![("", init.clone()), ("", String::new()), ("", called)]);
        let server = Server { name: "docs".into(), url, ..Default::default() };
        assert_eq!(block_on(call(&server, "search.docs", &json!({"q": "年糕"}))).unwrap(), "找到两篇\n第二段");
        assert_eq!(rx.iter().nth(2).unwrap().1["params"], json!({"name": "search.docs", "arguments": {"q": "年糕"}}));

        // 工具自己说出错了、服务报错，都变成给模型看的报错
        let failed = json!({"jsonrpc": "2.0", "id": 2, "result": {"isError": true, "content": [{"type": "text", "text": "没有权限"}]}}).to_string();
        let (url, _rx) = fake_http(vec![("", init.clone()), ("", String::new()), ("", failed)]);
        assert_eq!(block_on(call(&Server { name: "docs".into(), url, ..Default::default() }, "x", &json!({}))).unwrap_err(), "没有权限");
        let (url, _rx) = fake_http(vec![("", json!({"jsonrpc": "2.0", "id": 1, "error": {"message": "bad key"}}).to_string())]);
        assert!(block_on(list(&Server { name: "docs".into(), url, ..Default::default() })).unwrap_err().contains("bad key"));
    }

    #[test]
    fn stdio_server_and_catalog_status() {
        // 一个最小的本机服务：读一行回一行
        let script = r#"
import sys, json
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m: continue
    if m["method"] == "initialize": r = {"protocolVersion": "2025-06-18"}
    elif m["method"] == "tools/list": r = {"tools": [{"name": "echo", "description": "Echo", "inputSchema": {"type": "object"}}]}
    else: r = {"content": [{"type": "text", "text": "回声：" + m["params"]["arguments"]["text"]}]}
    print("log line that is not json", flush=True)
    print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r}), flush=True)
"#;
        let local = Server { name: "local".into(), command: vec!["/usr/bin/python3".into(), "-c".into(), script.into()], ..Default::default() };
        if !std::path::Path::new("/usr/bin/python3").exists() {
            return;
        }
        assert_eq!(block_on(call(&local, "echo", &json!({"text": "在吗"}))).unwrap(), "回声：在吗");

        let broken = Server { name: "broken".into(), command: vec!["/no/such/program".into()], ..Default::default() };
        let badly_named = Server { name: "Bad Name".into(), url: "http://x".into(), ..Default::default() };
        let off = Server { name: "off".into(), command: vec!["/usr/bin/python3".into(), "-c".into(), script.into()], disabled: true, ..Default::default() };
        let (tools, status) = block_on(catalog(&[local.clone(), broken, badly_named, off.clone()], true));
        assert_eq!(tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["mcp_local_echo"], "连不上的服务不影响别的");
        assert_eq!(status[0], Status { name: "local".into(), enabled: true, tools: vec!["echo".into()], error: None });
        assert!(status[1].error.as_ref().unwrap().contains("could not start") && status[2].error.as_ref().unwrap().contains("小写字母"));
        assert_eq!(status[3], Status { name: "off".into(), enabled: false, tools: vec![], error: None }, "停用的不连接");
        assert!(cached(&[off]).is_empty());
        assert!(Server { name: "a".into(), url: "ftp://x".into(), ..Default::default() }.check().is_err());
        assert!(Server { name: "a".into(), url: "http://x".into(), command: vec!["x".into()], ..Default::default() }.check().is_err());
        // 第二次不重新去问
        let started = Instant::now();
        block_on(catalog(&[local], false));
        assert!(started.elapsed() < Duration::from_millis(20));
    }
}
