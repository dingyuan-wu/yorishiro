//! 联网：抓网页、搜索。

use futures_util::StreamExt;
use serde_json::{json, Value};
use std::time::Duration;

const MAX_PAGE_BYTES: usize = 1024 * 1024;

pub(crate) async fn fetch_url(url: &str) -> Result<String, String> {
    let url = url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(format!("`{url}` is not an http or https URL."));
    }
    let resp = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?
        .get(url)
        .send()
        .await
        .map_err(|e| format!("could not fetch `{url}`: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("`{url}` returned HTTP {}.", resp.status()));
    }
    let kind = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("text/html").to_ascii_lowercase();
    if !(kind.contains("text") || kind.contains("json") || kind.contains("xml")) {
        return Err(format!("`{url}` is not a text page (content type: {kind})."));
    }
    // 边收边数，超过上限就停，不把整个大文件读进内存
    let mut body = vec![];
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        body.extend_from_slice(&chunk.map_err(|e| e.to_string())?);
        if body.len() > MAX_PAGE_BYTES {
            body.truncate(MAX_PAGE_BYTES);
            break;
        }
    }
    let text = String::from_utf8_lossy(&body);
    Ok(if kind.contains("html") { html_to_text(&text) } else { text.into_owned() })
}

pub(super) const SEARCH_RESULTS: usize = 5;
pub(super) const SEARCH_EXCERPT_CHARS: usize = 500;

/// 搜索。用的是 Exa 的 MCP 接口：发一个 JSON-RPC 的工具调用，回的是一行 `data: {...}`（SSE）或者直接是 JSON。
pub(super) async fn web_search(endpoint: &str, key: &str, query: &str) -> Result<String, String> {
    let query = query.trim();
    if query.is_empty() {
        return Err("the query is empty.".into());
    }
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "web_search_exa", "arguments": {"query": query, "numResults": SEARCH_RESULTS}}});
    let resp = reqwest::Client::builder()
        .timeout(Duration::from_secs(25))
        .build()
        .map_err(|e| e.to_string())?
        .post(endpoint)
        .header("Accept", "application/json, text/event-stream");
    let resp = if key.is_empty() { resp } else { resp.bearer_auth(key) };
    let resp = resp
        .json(&body)
        .send()
        .await
        // 报错里不带网址：有人把 key 写在网址里，不能让它跟着报错进到对话里
        .map_err(|e| format!("the search service could not be reached: {}", e.without_url()))?;
    if !resp.status().is_success() {
        return Err(format!("the search service returned HTTP {}.", resp.status()));
    }
    let text = resp.text().await.map_err(|e| e.to_string())?;
    let results = search_results(&text)?;
    Ok(if results.is_empty() { format!("No results for `{query}`. Try other words.") } else { results })
}

/// 从搜索服务的回应里取出结果，压成「标题 / 地址 / 一段摘录」。
pub(super) fn search_results(response: &str) -> Result<String, String> {
    let payload = response.lines().find_map(|l| l.strip_prefix("data:")).unwrap_or(response).trim();
    let value: Value = serde_json::from_str(payload).map_err(|_| "the search service sent something that could not be read.".to_string())?;
    if let Some(e) = value["error"]["message"].as_str() {
        return Err(format!("the search service reported an error: {e}"));
    }
    let text = value["result"]["content"][0]["text"].as_str().unwrap_or_default();
    // 每条结果以「Title: 」开头，后面是 URL、发布时间、作者和摘录
    let mut out = vec![];
    for block in text.split("\nTitle: ").map(|b| b.trim_start_matches("Title: ")).filter(|b| !b.trim().is_empty()) {
        let title = block.lines().next().unwrap_or_default().trim();
        let Some(url) = block.lines().find_map(|l| l.strip_prefix("URL: ")) else { continue };
        let excerpt = block.split_once("Highlights:").map_or("", |x| x.1).split_whitespace().collect::<Vec<_>>().join(" ");
        let excerpt: String = excerpt.chars().take(SEARCH_EXCERPT_CHARS).collect();
        out.push(format!("{}. {title}\n   {}\n   {excerpt}", out.len() + 1, url.trim()));
    }
    Ok(out.join("\n"))
}

/// 去掉标签，留正文。
// ponytail: 手写的粗糙版本，不处理嵌套怪异的页面和全部字符实体；正文提取不够好时换成专门的库
pub(super) fn html_to_text(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::new();
    let mut i = 0;
    while i < html.len() {
        let rest = &html[i..];
        if let Some(tag) = ["script", "style", "noscript"].iter().find(|t| lower[i..].starts_with(&format!("<{t}"))) {
            // 整段跳过，连同里面的内容
            i += lower[i..].find(&format!("</{tag}")).unwrap_or(rest.len());
            i += lower[i..].find('>').map_or(lower.len() - i, |n| n + 1);
        } else if rest.starts_with('<') {
            i += rest.find('>').map_or(rest.len(), |n| n + 1);
            out.push('\n');
        } else {
            let end = rest.find('<').unwrap_or(rest.len());
            out.push_str(&rest[..end]);
            i += end;
        }
    }
    let out = [("&nbsp;", " "), ("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&#39;", "'"), ("&amp;", "&")]
        .iter()
        .fold(out, |s, (from, to)| s.replace(from, to));
    // 每行去掉首尾空白，丢掉空行
    out.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
}
