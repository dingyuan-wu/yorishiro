//! 工具：角色办事时能调用的东西。
//!
//! 一张固定的表，不做插件系统。给模型看的名字、描述和报错都用英文；
//! 报错会原样还给模型，让它自己纠正，所以要写清楚错在哪、该怎么改。

use crate::config::Config;
use crate::image::{self, Image, ImageRequest, ImageServer};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::Duration;

/// 返回给模型的内容超过这么多字符就截断
const MAX_OUTPUT_CHARS: usize = 4000;
const MAX_FILE_BYTES: u64 = 200 * 1024;
const MAX_PAGE_BYTES: usize = 1024 * 1024;
const MAX_DIR_ENTRIES: usize = 200;

/// 决定要不要用户确认。A1 里只有 Read，Write / External 在接入确认流程时启用。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Risk {
    /// 只读，或只在本机产生无害的结果：直接执行
    Read,
    /// 改本机的东西：要确认，可以选以后不再问
    Write,
    /// 对外发送、执行命令、删除：每次都确认
    External,
}

pub struct Spec {
    pub name: &'static str,
    pub description: &'static str,
    /// JSON Schema。只用平铺的 string / integer / number / boolean，小模型更不容易写错
    pub parameters: Value,
    pub risk: Risk,
    pub timeout: Duration,
}

#[derive(Debug, Default)]
pub struct Output {
    pub text: String,
    pub ok: bool,
    /// 工具产出的图片，由界面显示；模型只看到 `text` 里的路径
    pub image: Option<Image>,
}

impl Output {
    fn err(text: impl Into<String>) -> Self {
        Self { text: format!("Error: {}", text.into()), ok: false, image: None }
    }
}

pub struct Tools<'a> {
    pub cfg: &'a Config,
    pub images: &'a ImageServer,
}

impl Tools<'_> {
    /// 当前可用的工具。没配允许访问的目录就没有文件工具。
    pub fn specs(&self) -> Vec<Spec> {
        let short = Duration::from_secs(30);
        let path = |what: &str| json!({"type": "object", "properties": {"path": {"type": "string", "description": what}}, "required": ["path"]});
        let mut out = vec![];
        if !self.cfg.agent.allowed_dirs.is_empty() {
            out.push(Spec {
                name: "list_dir",
                description: "List the files and folders in a directory on the user's computer. Only the allowed directories can be accessed.",
                parameters: path("Absolute path of the directory. `~` means the home directory."),
                risk: Risk::Read,
                timeout: short,
            });
            out.push(Spec {
                name: "read_file",
                description: "Read a text file on the user's computer. Only files inside the allowed directories can be read.",
                parameters: path("Absolute path of the file. `~` means the home directory."),
                risk: Risk::Read,
                timeout: short,
            });
        }
        out.push(Spec {
            name: "fetch_url",
            description: "Fetch a web page and return its text content. Use it when the user gives a link or asks about something on a specific page.",
            parameters: json!({"type": "object", "properties": {"url": {"type": "string", "description": "Full URL starting with http:// or https://"}}, "required": ["url"]}),
            risk: Risk::Read,
            timeout: short,
        });
        out.push(Spec {
            name: "generate_image",
            description: "Draw a picture with the local image model and show it to the user. Takes about 30 seconds.",
            parameters: json!({"type": "object", "properties": {
                "prompt": {"type": "string", "description": "What to draw, written in English, with concrete visual detail."},
                "size": {"type": "string", "description": "Optional. WIDTHxHEIGHT, for example 1024x1024 (default), 832x1216 for portrait, 1216x832 for landscape."}
            }, "required": ["prompt"]}),
            risk: Risk::Read,
            // 首次要加载模型，单独放宽
            timeout: Duration::from_secs(600),
        });
        out
    }

    /// OpenAI 接口要的工具定义
    pub fn definitions(&self) -> Vec<Value> {
        self.specs()
            .iter()
            .map(|s| json!({"type": "function", "function": {"name": s.name, "description": s.description, "parameters": s.parameters}}))
            .collect()
    }

    /// 执行一个工具。任何失败都变成一段给模型看的报错，不向上抛。
    pub async fn run(&self, name: &str, args: &str) -> Output {
        let specs = self.specs();
        let Some(spec) = specs.iter().find(|s| s.name == name) else {
            let names: Vec<_> = specs.iter().map(|s| s.name).collect();
            return Output::err(format!("unknown tool `{name}`. Available tools: {}.", names.join(", ")));
        };
        let args: Value = match serde_json::from_str(if args.trim().is_empty() { "{}" } else { args }) {
            Ok(v) => v,
            Err(e) => return Output::err(format!("the arguments are not valid JSON ({e}). Send a JSON object.")),
        };
        if let Err(e) = validate(&spec.parameters, &args) {
            return Output::err(e);
        }
        let s = |k: &str| args[k].as_str().unwrap_or_default();
        let work = async {
            match name {
                "list_dir" => list_dir(self.cfg, s("path")),
                "read_file" => read_file(self.cfg, s("path")),
                "fetch_url" => fetch_url(s("url")).await,
                "generate_image" => return self.generate_image(s("prompt"), args["size"].as_str()).await,
                _ => unreachable!("specs 里有的名字这里都要有"),
            }
            .map_or_else(Output::err, |text| Output { text, ok: true, image: None })
        };
        let mut out = match tokio::time::timeout(spec.timeout, work).await {
            Ok(out) => out,
            Err(_) => Output::err(format!("`{name}` timed out after {} seconds.", spec.timeout.as_secs())),
        };
        out.text = truncate(out.text);
        out
    }

    async fn generate_image(&self, prompt: &str, size: Option<&str>) -> Output {
        let req = ImageRequest { prompt: prompt.into(), size: size.map(Into::into), seed: None };
        match image::generate(self.images, &self.cfg.image, &req).await {
            Ok(images) => match images.into_iter().next() {
                Some(img) => Output {
                    text: format!("The image was generated and is now shown to the user. Saved at {}.", img.path),
                    ok: true,
                    image: Some(img),
                },
                None => Output::err("the image service returned no image."),
            },
            Err(e) => Output::err(format!("could not generate the image: {e}")),
        }
    }
}

fn truncate(text: String) -> String {
    match text.char_indices().nth(MAX_OUTPUT_CHARS) {
        Some((cut, _)) => format!("{}\n[truncated: the output was longer than {MAX_OUTPUT_CHARS} characters]", &text[..cut]),
        None => text,
    }
}

/// 只校验用到的这部分 Schema：必填项、不认识的参数、基本类型。
fn validate(schema: &Value, args: &Value) -> Result<(), String> {
    let Some(args) = args.as_object() else {
        return Err("the arguments must be a JSON object.".into());
    };
    let props = schema["properties"].as_object().cloned().unwrap_or_default();
    for key in schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if !args.contains_key(key) {
            return Err(format!("missing required parameter `{key}`."));
        }
    }
    for (key, value) in args {
        let Some(prop) = props.get(key) else {
            let known: Vec<_> = props.keys().map(String::as_str).collect();
            return Err(format!("unknown parameter `{key}`. Allowed parameters: {}.", known.join(", ")));
        };
        let want = prop["type"].as_str().unwrap_or("string");
        let ok = match want {
            "string" => value.is_string(),
            "integer" => value.is_i64() || value.is_u64(),
            "number" => value.is_number(),
            "boolean" => value.is_boolean(),
            _ => true,
        };
        if !ok {
            return Err(format!("parameter `{key}` must be a {want}."));
        }
    }
    Ok(())
}

fn expand(path: &str) -> PathBuf {
    match path.strip_prefix('~') {
        Some(rest) => dirs::home_dir().unwrap_or_default().join(rest.trim_start_matches('/')),
        None => PathBuf::from(path),
    }
}

/// 把模型给的路径解析成真实路径，并确认它在允许的目录里。
/// 先解析符号链接再比较，所以放在允许目录里、指向外面的链接进不去。
fn resolve(cfg: &Config, path: &str) -> Result<PathBuf, String> {
    let allowed = cfg.agent.allowed_dirs.join(", ");
    let p = expand(path.trim());
    if !p.is_absolute() {
        return Err(format!("`{path}` is not an absolute path. Allowed directories: {allowed}."));
    }
    let real = p.canonicalize().map_err(|_| format!("`{path}` does not exist."))?;
    let inside = cfg.agent.allowed_dirs.iter().filter_map(|d| expand(d).canonicalize().ok()).any(|d| real.starts_with(d));
    if !inside {
        return Err(format!("`{path}` is outside the directories the user allowed. Allowed directories: {allowed}."));
    }
    Ok(real)
}

fn list_dir(cfg: &Config, path: &str) -> Result<String, String> {
    let dir = resolve(cfg, path)?;
    if !dir.is_dir() {
        return Err(format!("`{path}` is a file, not a directory. Use read_file to read it."));
    }
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok())
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if e.path().is_dir() { format!("{name}/") } else { name }
        })
        .collect();
    names.sort();
    let total = names.len();
    names.truncate(MAX_DIR_ENTRIES);
    let mut out = if names.is_empty() { "(empty directory)".to_string() } else { names.join("\n") };
    if total > MAX_DIR_ENTRIES {
        out.push_str(&format!("\n[{} more entries not shown]", total - MAX_DIR_ENTRIES));
    }
    Ok(out)
}

fn read_file(cfg: &Config, path: &str) -> Result<String, String> {
    let file = resolve(cfg, path)?;
    if file.is_dir() {
        return Err(format!("`{path}` is a directory. Use list_dir to see what is in it."));
    }
    let size = file.metadata().map_err(|e| e.to_string())?.len();
    if size > MAX_FILE_BYTES {
        return Err(format!("`{path}` is too large to read ({} KB; the limit is {} KB).", size / 1024, MAX_FILE_BYTES / 1024));
    }
    String::from_utf8(std::fs::read(&file).map_err(|e| e.to_string())?)
        .map_err(|_| format!("`{path}` is not a text file."))
}

async fn fetch_url(url: &str) -> Result<String, String> {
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

/// 去掉标签，留正文。
// ponytail: 手写的粗糙版本，不处理嵌套怪异的页面和全部字符实体；正文提取不够好时换成专门的库
fn html_to_text(html: &str) -> String {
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
mod tests {
    use super::*;
    use crate::llm::tests::block_on;

    fn setup(name: &str) -> (PathBuf, Config, ImageServer) {
        let d = std::env::temp_dir().join(format!("yori-tool-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("ok/sub")).unwrap();
        std::fs::create_dir_all(d.join("secret")).unwrap();
        std::fs::write(d.join("ok/a.md"), "你好").unwrap();
        std::fs::write(d.join("ok/.hidden"), "x").unwrap();
        std::fs::write(d.join("ok/bin.dat"), [0xff, 0xfe, 0x00]).unwrap();
        std::fs::write(d.join("ok/big.txt"), vec![b'a'; MAX_FILE_BYTES as usize + 1]).unwrap();
        std::fs::write(d.join("secret/key.txt"), "密钥").unwrap();
        std::os::unix::fs::symlink(d.join("secret"), d.join("ok/link")).unwrap();
        let mut cfg: Config = toml::from_str("base_url = \"x\"\nmodel = \"m\"").unwrap();
        cfg.agent.allowed_dirs = vec![d.join("ok").display().to_string()];
        let images = ImageServer::new(&d);
        (d, cfg, images)
    }

    #[test]
    fn validates_arguments() {
        let schema = json!({"type": "object", "properties": {"path": {"type": "string"}, "n": {"type": "integer"}}, "required": ["path"]});
        assert!(validate(&schema, &json!({"path": "a"})).is_ok());
        assert!(validate(&schema, &json!({"path": "a", "n": 3})).is_ok());
        assert!(validate(&schema, &json!({})).unwrap_err().contains("missing required parameter `path`"));
        assert!(validate(&schema, &json!({"path": 1})).unwrap_err().contains("must be a string"));
        assert!(validate(&schema, &json!({"path": "a", "n": "3"})).unwrap_err().contains("must be a integer"));
        assert!(validate(&schema, &json!({"path": "a", "file": "b"})).unwrap_err().contains("unknown parameter `file`"));
        assert!(validate(&schema, &json!("a")).is_err());
    }

    #[test]
    fn file_tools_stay_inside_allowed_dirs() {
        let (d, cfg, images) = setup("files");
        let tools = Tools { cfg: &cfg, images: &images };
        let run = |name: &str, args: Value| block_on(tools.run(name, &args.to_string()));
        let p = |rel: &str| d.join(rel).display().to_string();

        let out = run("list_dir", json!({"path": p("ok")}));
        assert!(out.ok, "{}", out.text);
        assert_eq!(out.text, "a.md\nbig.txt\nbin.dat\nlink/\nsub/", "隐藏文件不列出");
        assert_eq!(run("read_file", json!({"path": p("ok/a.md")})).text, "你好");

        // 允许目录之外、用 .. 绕出去、经符号链接绕出去，都读不到
        for bad in ["secret/key.txt", "ok/../secret/key.txt", "ok/link/key.txt"] {
            let out = run("read_file", json!({"path": p(bad)}));
            assert!(!out.ok && out.text.contains("outside the directories"), "{bad}: {}", out.text);
        }
        assert!(!run("list_dir", json!({"path": p("ok/link")})).ok);
        // 其余的错误都是给模型看的可读文字
        assert!(run("read_file", json!({"path": "a.md"})).text.contains("not an absolute path"));
        assert!(run("read_file", json!({"path": p("ok/nope.md")})).text.contains("does not exist"));
        assert!(run("read_file", json!({"path": p("ok/bin.dat")})).text.contains("not a text file"));
        assert!(run("read_file", json!({"path": p("ok/big.txt")})).text.contains("too large"));
        assert!(run("read_file", json!({"path": p("ok/sub")})).text.contains("Use list_dir"));
        assert!(run("read_file", json!({})).text.contains("missing required parameter"));
        assert!(run("delete_everything", json!({})).text.contains("unknown tool"));
        assert!(block_on(tools.run("read_file", "{not json")).text.contains("not valid JSON"));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn no_file_tools_without_allowed_dirs() {
        let (d, mut cfg, images) = setup("nodirs");
        cfg.agent.allowed_dirs.clear();
        let tools = Tools { cfg: &cfg, images: &images };
        let names: Vec<_> = tools.specs().iter().map(|s| s.name).collect();
        assert_eq!(names, ["fetch_url", "generate_image"]);
        assert!(block_on(tools.run("read_file", r#"{"path":"/etc/hosts"}"#)).text.contains("unknown tool"));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn fetch_rejects_non_http_and_strips_html() {
        assert!(block_on(fetch_url("file:///etc/passwd")).unwrap_err().contains("not an http"));
        assert!(block_on(fetch_url("ftp://x")).is_err());
        let html = "<html><head><title>T</title><style>p{color:red}</style><script>var a='<b>';</script></head>\
                    <body><h1>标题</h1><p>第一段 &amp; 更多<br>换行</p><SCRIPT>x()</SCRIPT></body></html>";
        assert_eq!(html_to_text(html), "T\n标题\n第一段 & 更多\n换行");
    }

    #[test]
    fn long_output_is_truncated_with_a_note() {
        let long = "字".repeat(MAX_OUTPUT_CHARS + 10);
        let out = truncate(long);
        assert!(out.ends_with("characters]") && out.chars().filter(|&c| c == '字').count() == MAX_OUTPUT_CHARS);
        assert_eq!(truncate("短".into()), "短");
    }

    #[test]
    fn image_tool_reports_a_readable_error_when_service_is_down() {
        let (d, mut cfg, images) = setup("image");
        cfg.image.url = "http://127.0.0.1:9".into();
        cfg.image.autostart = false;
        let tools = Tools { cfg: &cfg, images: &images };
        let out = block_on(tools.run("generate_image", r#"{"prompt":"a cat"}"#));
        assert!(!out.ok && out.text.contains("could not generate the image"), "{}", out.text);
        std::fs::remove_dir_all(d).unwrap();
    }
}
