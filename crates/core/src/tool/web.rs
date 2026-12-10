//! 联网：抓网页、搜索。

use futures_util::StreamExt;
use serde_json::{json, Value};
use std::net::IpAddr;
use std::time::Duration;

const MAX_PAGE_BYTES: usize = 1024 * 1024;

/// 本机、内网、链路本地这类地址。网页可以诱导她去访问路由器的管理页、本机的开发服务，
/// 有的请求本身就有作用，读到的东西还能再发出去
fn private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            // 100.64.0.0/10 运营商级内网；0.0.0.0/8；198.18.0.0/15 测试网段（Clash、Surge 的 fake-ip 用它，代理再替你连到内网）；240.0.0.0/4 保留
            v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_broadcast() || v4.is_multicast() || a == 0 || (a == 100 && b & 0xc0 == 64) || (a == 198 && b & 0xfe == 18) || a >= 240
        }
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            // fc00::/7 唯一本地，fe80::/10 链路本地，64:ff9b::/96 是 NAT64 转出来的 IPv4；::ffff:10.0.0.1 这种按里面的 IPv4 算
            let nat64 = v6.segments()[..6] == [0x64, 0xff9b, 0, 0, 0, 0];
            let embedded = |v6: std::net::Ipv6Addr| {
                let o = v6.octets();
                std::net::Ipv4Addr::new(o[12], o[13], o[14], o[15])
            };
            v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() || first & 0xfe00 == 0xfc00 || first & 0xffc0 == 0xfe80
                || v6.to_ipv4_mapped().is_some_and(|v4| private(IpAddr::V4(v4))) || (nat64 && private(IpAddr::V4(embedded(v6))))
        }
    }
}

/// 网址指到的是不是外面的服务器：先解析出地址，有一个是本机或内网的就不去。返回检查过的地址，
/// 连接时就用它，不让 reqwest 再解析一次（不然第二次解析可以换成 127.0.0.1，即 DNS 重绑定）
async fn check_public(url: &reqwest::Url) -> Result<std::net::SocketAddr, String> {
    let port = url.port_or_known_default().unwrap_or(80);
    let host = url.host_str().ok_or_else(|| format!("`{url}` has no host."))?;
    // IPv6 的地址在网址里带着方括号
    let addrs: Vec<IpAddr> = match host.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>() {
        Ok(ip) => vec![ip],
        Err(_) => tokio::net::lookup_host((host, port)).await.map_err(|e| format!("could not resolve `{host}`: {e}"))?.map(|a| a.ip()).collect(),
    };
    if addrs.is_empty() || addrs.iter().any(|ip| private(*ip)) {
        return Err(format!("`{url}` points to this Mac or the local network, which fetch_url does not reach."));
    }
    Ok(std::net::SocketAddr::new(addrs[0], port))
}

/// 最多跟几次跳转。每一跳都重新检查地址，免得外面的网页跳回本机
const MAX_REDIRECTS: usize = 5;

pub(crate) async fn fetch_url(url: &str) -> Result<String, String> {
    let url = url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(format!("`{url}` is not an http or https URL."));
    }
    let mut at = reqwest::Url::parse(url).map_err(|e| format!("`{url}` is not a valid URL: {e}"))?;
    let mut hops = 0;
    let resp = loop {
        let addr = check_public(&at).await?;
        // 连检查过的那个地址；不走代理（代理会自己再解析一次，fake-ip 的代理还会替你连到内网）
        let mut client = reqwest::Client::builder().timeout(Duration::from_secs(20)).redirect(reqwest::redirect::Policy::none()).no_proxy();
        if let Some(host) = at.host_str().filter(|h| h.parse::<IpAddr>().is_err() && !h.starts_with('[')) {
            client = client.resolve(host, addr);
        }
        let client = client.build().map_err(|e| e.to_string())?;
        let resp = client.get(at.clone()).send().await.map_err(|e| format!("could not fetch `{url}`: {e}"))?;
        let next = resp.headers().get("location").and_then(|l| l.to_str().ok()).and_then(|l| at.join(l).ok());
        match next.filter(|_| resp.status().is_redirection()) {
            Some(next) if hops < MAX_REDIRECTS && matches!(next.scheme(), "http" | "https") => {
                at = next;
                hops += 1;
            }
            Some(_) => return Err(format!("`{url}` redirected too many times or to a non-web address.")),
            None => break resp,
        }
    };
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

#[cfg(test)]
mod private_tests {
    use super::*;

    #[test]
    fn local_and_private_addresses_are_refused() {
        for ip in ["127.0.0.1", "10.1.2.3", "192.168.1.1", "172.16.0.1", "169.254.169.254", "100.64.0.1", "0.0.0.0", "0.1.2.3", "198.18.0.5", "198.19.255.1", "240.0.0.1", "::1", "fe80::1", "fd00::1", "::ffff:192.168.1.1", "64:ff9b::7f00:1"] {
            assert!(private(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["93.184.216.34", "8.8.8.8", "2606:4700::1111"] {
            assert!(!private(ip.parse().unwrap()), "{ip}");
        }
        let block_on = crate::llm::tests::block_on;
        assert!(block_on(fetch_url("http://127.0.0.1:9/x")).unwrap_err().contains("local network"));
        assert!(block_on(fetch_url("http://localhost:9/x")).unwrap_err().contains("local network"));
    }
}
