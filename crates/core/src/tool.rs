//! 工具：角色办事时能调用的东西。
//!
//! 一张固定的表，不做插件系统。给模型看的名字、描述和报错都用英文；
//! 报错会原样还给模型，让它自己纠正，所以要写清楚错在哪、该怎么改。

use crate::config::Config;
use crate::image::{self, Image, ImageRequest, ImageServer};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::oneshot;

/// 返回给模型的内容超过这么多字符就截断
const MAX_OUTPUT_CHARS: usize = 4000;
const MAX_FILE_BYTES: u64 = 200 * 1024;
const MAX_PAGE_BYTES: usize = 1024 * 1024;
const MAX_DIR_ENTRIES: usize = 200;

/// 决定要不要用户确认。
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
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
    /// 工具产出的图片，由界面显示；模型只知道画好了
    pub image: Option<Image>,
    /// 用户在确认卡片上点了取消
    pub declined: bool,
}

impl Output {
    fn err(text: impl Into<String>) -> Self {
        Self { text: format!("Error: {}", text.into()), ok: false, ..Default::default() }
    }
    fn ok(text: String) -> Self {
        Self { text, ok: true, ..Default::default() }
    }
}

/// 确认卡片：给用户看的，所以是中文。内容由程序从工具的真实参数生成，不是模型写的描述，
/// 这样模型被网页里的文字带偏时，用户能在卡片上看出来。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Card {
    pub tool: String,
    pub title: String,
    /// （标签，内容）
    pub lines: Vec<(String, String)>,
    pub risk: Risk,
    /// 能不能选「以后不再问」
    pub can_always: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Approve,
    /// 同意，并且这个工具以后不再问
    Always,
    Deny,
}

/// 向用户要确认的一方。
pub trait Approver: Sync {
    fn ask(&self, card: Card) -> impl Future<Output = Decision> + Send;
}

/// 没有人可以问的场合：一律拒绝。
pub struct NoApprover;
impl Approver for NoApprover {
    async fn ask(&self, _: Card) -> Decision {
        Decision::Deny
    }
}

/// 等用户回应的确认。界面发事件、用户点按钮、再由另一个命令送回结果，中间靠编号对上。
#[derive(Default)]
pub struct Pending {
    next: AtomicU64,
    waiting: Mutex<HashMap<u64, oneshot::Sender<Decision>>>,
}

impl Pending {
    pub fn register(&self) -> (u64, oneshot::Receiver<Decision>) {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        if let Ok(mut w) = self.waiting.lock() {
            w.insert(id, tx);
        }
        (id, rx)
    }

    /// 等的那一方已经不在了（比如这一轮被停止）就什么都不做。
    pub fn resolve(&self, id: u64, decision: Decision) {
        if let Some(tx) = self.waiting.lock().ok().and_then(|mut w| w.remove(&id)) {
            let _ = tx.send(decision);
        }
    }
}

pub struct Tools<'a, A> {
    pub cfg: &'a Config,
    pub images: &'a ImageServer,
    pub approver: &'a A,
    /// 数据目录。长期记忆的文件在它下面的 `memory/`
    pub home: &'a Path,
    /// 这一轮里读过本机的数据。之后的联网请求要确认，
    /// 否则网页里的一段文字可以诱导模型先读文件、再把内容拼进网址发出去
    read_local: AtomicBool,
}

impl<'a, A: Approver> Tools<'a, A> {
    /// 每一轮对话新建一个：`read_local` 的状态只在一轮之内有效。
    pub fn new(cfg: &'a Config, images: &'a ImageServer, approver: &'a A, home: &'a Path) -> Self {
        Self { cfg, images, approver, home, read_local: AtomicBool::new(false) }
    }

    /// 当前可用的工具。没配允许访问的目录就没有文件工具。
    pub fn specs(&self) -> Vec<Spec> {
        let short = Duration::from_secs(30);
        let path = |what: &str| json!({"type": "object", "properties": {"path": {"type": "string", "description": what}}, "required": ["path"]});
        let mut out = vec![];
        if !crate::skill::list(self.home).is_empty() {
            out.push(Spec {
                name: "skill",
                description: "Open a skill: written instructions for a particular kind of task. The skills are listed under \"Skills\".",
                parameters: json!({"type": "object", "properties": {"name": {"type": "string", "description": "The skill's name as listed."}}, "required": ["name"]}),
                risk: Risk::Read,
                timeout: short,
            });
        }
        out.extend([
            Spec {
                name: "memory_read",
                description: "Open one of your long-term memory files about the user. The files are listed under \"Your long-term memory\".",
                parameters: json!({"type": "object", "properties": {"name": {"type": "string", "description": "The file's name as listed, for example pets."}}, "required": ["name"]}),
                risk: Risk::Read,
                timeout: short,
            },
            Spec {
                name: "memory_write",
                description: "Save something lasting about the user to your long-term memory, so you still know it in later conversations: who they are, \
                              the people and pets in their life, their preferences, their plans, anything they ask you to remember. One topic per file. \
                              Writing to an existing name replaces that file, so include what was already there if it still holds.",
                parameters: json!({"type": "object", "properties": {
                    "name": {"type": "string", "description": "Short topic name: lowercase letters, digits and hyphens, for example pets or food-preferences."},
                    "description": {"type": "string", "description": "One line saying what this file is about, in English. It is shown in your memory list."},
                    "content": {"type": "string", "description": "The facts themselves, as short plain sentences in the user's language."}
                }, "required": ["name", "description", "content"]}),
                risk: Risk::Read,
                timeout: short,
            },
        ]);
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
            out.push(Spec {
                name: "write_file",
                description: "Create or overwrite a text file on the user's computer, inside the allowed directories. The user is asked to confirm first.",
                parameters: json!({"type": "object", "properties": {
                    "path": {"type": "string", "description": "Absolute path of the file. `~` means the home directory. Its folder must already exist."},
                    "content": {"type": "string", "description": "The full text to put in the file."}
                }, "required": ["path", "content"]}),
                risk: Risk::Write,
                timeout: short,
            });
        }
        out.push(Spec {
            name: "open",
            description: "Open a web page in the user's browser, or launch an application on their Mac. The user is asked to confirm first.",
            parameters: json!({"type": "object", "properties": {"target": {"type": "string", "description": "A URL starting with http:// or https://, or the name of an application such as Safari."}}, "required": ["target"]}),
            risk: Risk::Write,
            timeout: short,
        });
        if self.cfg.agent.shell {
            out.push(Spec {
                name: "run_shell",
                description: "Run a shell command on the user's Mac and return its output. The user sees the exact command and must confirm every time.",
                parameters: json!({"type": "object", "properties": {"command": {"type": "string", "description": "The command line to run with zsh, from the home directory."}}, "required": ["command"]}),
                risk: Risk::External,
                timeout: Duration::from_secs(60),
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

        // 要不要先问用户。等用户的时间不算进工具的超时
        let risk = if name == "fetch_url" && self.read_local.load(Ordering::SeqCst) { Risk::External } else { spec.risk };
        let skip = risk == Risk::Write && self.cfg.agent.auto_approve.iter().any(|n| n == name);
        if risk != Risk::Read && !skip {
            // 生成卡片时会把参数解析一遍，不合法的在这里就报错，不拿去打扰用户
            let card = match self.card(name, &args, risk) {
                Ok(card) => card,
                Err(e) => return Output::err(e),
            };
            if self.approver.ask(card).await == Decision::Deny {
                return Output {
                    text: "The user declined this action, so it was not done. Do not try it again; tell the user it was not done.".into(),
                    declined: true,
                    ..Default::default()
                };
            }
        }

        let work = async {
            match name {
                "skill" => crate::skill::read(self.home, s("name")),
                "memory_read" => crate::memory::read(self.home, s("name")),
                "memory_write" => crate::memory::write(self.home, s("name"), s("description"), s("content")),
                "list_dir" => list_dir(self.cfg, s("path")),
                "read_file" => read_file(self.cfg, s("path")),
                "write_file" => write_file(self.cfg, s("path"), s("content")),
                "open" => open(s("target")).await,
                "run_shell" => run_shell(s("command")).await,
                "fetch_url" => fetch_url(s("url")).await,
                "generate_image" => return self.generate_image(s("prompt"), args["size"].as_str()).await,
                _ => unreachable!("specs 里有的名字这里都要有"),
            }
            .map_or_else(Output::err, Output::ok)
        };
        let mut out = match tokio::time::timeout(spec.timeout, work).await {
            Ok(out) => out,
            Err(_) => Output::err(format!("`{name}` timed out after {} seconds.", spec.timeout.as_secs())),
        };
        // 记忆里是用户的私事，读过它也算读过本机数据
        if out.ok && matches!(name, "list_dir" | "read_file" | "memory_read") {
            self.read_local.store(true, Ordering::SeqCst);
        }
        // 技能的说明要完整给到模型，不受输出长度的限制
        if name != "skill" {
            out.text = truncate(out.text);
        }
        out
    }

    /// 从工具的真实参数生成确认卡片。
    fn card(&self, name: &str, args: &Value, risk: Risk) -> Result<Card, String> {
        let s = |k: &str| args[k].as_str().unwrap_or_default().to_string();
        let line = |label: &str, value: String| (label.to_string(), value);
        let (title, lines) = match name {
            "write_file" => {
                let (path, content) = (resolve_new(self.cfg, &s("path"))?, s("content"));
                let mut lines = vec![line("路径", path.display().to_string()), line("长度", format!("{} 字", content.chars().count()))];
                if path.exists() {
                    lines.push(line("注意", "会覆盖已有的文件".into()));
                }
                lines.push(line("开头", content.chars().take(200).collect()));
                ("写入文件", lines)
            }
            "open" => ("打开", vec![line(if is_url(&s("target")) { "网址" } else { "应用" }, open_target(&s("target"))?)]),
            "run_shell" => ("执行命令", vec![line("命令", s("command")), line("工作目录", dirs::home_dir().unwrap_or_default().display().to_string())]),
            "fetch_url" => ("访问网页", vec![line("网址", s("url")), line("为什么问", "这一轮里已经读过本机的文件，联网前需要你确认".into())]),
            _ => (name, vec![line("参数", args.to_string())]),
        };
        Ok(Card { tool: name.into(), title: title.into(), lines, risk, can_always: risk == Risk::Write })
    }

    async fn generate_image(&self, prompt: &str, size: Option<&str>) -> Output {
        let req = ImageRequest { prompt: prompt.into(), size: size.map(Into::into), seed: None };
        match image::generate(self.images, &self.cfg.image, &req).await {
            Ok(images) => match images.into_iter().next() {
                Some(img) => Output {
                    text: "The image was generated and is already shown to the user in the chat. Do not mention a file path or where it was saved.".into(),
                    ok: true,
                    image: Some(img),
                    declined: false,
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

pub(crate) fn expand(path: &str) -> PathBuf {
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

/// 要写的文件可能还不存在，所以校验的是它所在的目录：目录必须存在、解析符号链接后在允许的范围里。
fn resolve_new(cfg: &Config, path: &str) -> Result<PathBuf, String> {
    let p = expand(path.trim());
    let (Some(parent), Some(name)) = (p.parent(), p.file_name()) else {
        return Err(format!("`{path}` is not a file path."));
    };
    let dir = resolve(cfg, &parent.display().to_string()).map_err(|e| e.replace(&parent.display().to_string(), path))?;
    let target = dir.join(name);
    // 目标本身如果是符号链接，写进去就写到别处了
    if target.is_symlink() || target.is_dir() {
        return Err(format!("`{path}` is a directory or a link, not a regular file."));
    }
    Ok(target)
}

fn write_file(cfg: &Config, path: &str, content: &str) -> Result<String, String> {
    if content.len() as u64 > MAX_FILE_BYTES {
        return Err(format!("the content is too large ({} KB; the limit is {} KB).", content.len() / 1024, MAX_FILE_BYTES / 1024));
    }
    let target = resolve_new(cfg, path)?;
    std::fs::write(&target, content).map_err(|e| e.to_string())?;
    Ok(format!("Wrote {} characters to {}.", content.chars().count(), target.display()))
}

fn is_url(target: &str) -> bool {
    target.starts_with("http://") || target.starts_with("https://")
}

/// 只接受网址或应用名。应用名里不许有路径分隔符和开头的减号，免得被当成 `open` 的别的参数。
fn open_target(target: &str) -> Result<String, String> {
    let t = target.trim();
    let app_ok = !t.is_empty() && !t.starts_with('-') && t.chars().all(|c| c.is_alphanumeric() || " ._-".contains(c));
    if is_url(t) || app_ok {
        Ok(t.to_string())
    } else {
        Err(format!("`{target}` is neither an http(s) URL nor an application name."))
    }
}

async fn open(target: &str) -> Result<String, String> {
    let t = open_target(target)?;
    let mut cmd = tokio::process::Command::new("/usr/bin/open");
    if !is_url(&t) {
        cmd.arg("-a");
    }
    let out = cmd.arg(&t).output().await.map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(format!("Opened {t}."))
    } else {
        Err(format!("could not open `{t}`: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

async fn run_shell(command: &str) -> Result<String, String> {
    let out = tokio::process::Command::new("/bin/zsh")
        .arg("-c")
        .arg(command)
        .current_dir(dirs::home_dir().unwrap_or_default())
        .stdin(std::process::Stdio::null())
        // 超时或这一轮被停止时，future 被丢弃，进程跟着结束
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| e.to_string())?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).trim_end().to_string();
    let mut report = format!("exit code: {}", out.status.code().map_or("killed".into(), |c| c.to_string()));
    for (label, body) in [("stdout", text(&out.stdout)), ("stderr", text(&out.stderr))] {
        if !body.is_empty() {
            report.push_str(&format!("\n{label}:\n{body}"));
        }
    }
    Ok(report)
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
        let tools = Tools::new(&cfg, &images, &NoApprover, &d);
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
        let tools = Tools::new(&cfg, &images, &NoApprover, &d);
        let names: Vec<_> = tools.specs().iter().map(|s| s.name).collect();
        assert_eq!(names, ["memory_read", "memory_write", "open", "fetch_url", "generate_image"], "没有文件工具，执行命令默认不开");
        assert!(block_on(tools.run("read_file", r#"{"path":"/etc/hosts"}"#)).text.contains("unknown tool"));
        std::fs::remove_dir_all(d).unwrap();
    }

    /// 假的用户：按预先定好的回答，并记下看到的每张卡片。
    struct Scripted(Decision, Mutex<Vec<Card>>);
    impl Approver for Scripted {
        async fn ask(&self, card: Card) -> Decision {
            self.1.lock().unwrap().push(card);
            self.0
        }
    }
    fn user(d: Decision) -> Scripted {
        Scripted(d, Mutex::new(vec![]))
    }

    #[test]
    fn write_needs_confirmation_and_shows_real_arguments() {
        let (d, cfg, images) = setup("write");
        let p = |rel: &str| d.join(rel).display().to_string();
        let args = |rel: &str| json!({"path": p(rel), "content": "新内容"}).to_string();

        // 取消：文件不动，结果标成被拒绝
        let no = user(Decision::Deny);
        let out = block_on(Tools::new(&cfg, &images, &no, &d).run("write_file", &args("ok/a.md")));
        assert!(out.declined && !out.ok);
        assert_eq!(std::fs::read_to_string(d.join("ok/a.md")).unwrap(), "你好");
        // 卡片上是解析后的真实路径和内容，并提示会覆盖
        let card = no.1.lock().unwrap()[0].clone();
        assert_eq!((card.title.as_str(), card.risk, card.can_always), ("写入文件", Risk::Write, true));
        assert!(card.lines[0].1.ends_with("ok/a.md") && card.lines.iter().any(|l| l.1.contains("覆盖")));
        assert_eq!(card.lines.last().unwrap().1, "新内容");

        // 确认：写入
        let yes = user(Decision::Approve);
        let out = block_on(Tools::new(&cfg, &images, &yes, &d).run("write_file", &args("ok/new.md")));
        assert!(out.ok, "{}", out.text);
        assert_eq!(std::fs::read_to_string(d.join("ok/new.md")).unwrap(), "新内容");

        // 越界的路径在弹卡片之前就报错，不拿去打扰用户
        let yes = user(Decision::Approve);
        let tools = Tools::new(&cfg, &images, &yes, &d);
        for bad in ["secret/x.md", "ok/link/x.md", "ok/nodir/x.md", "ok/sub"] {
            assert!(!block_on(tools.run("write_file", &args(bad))).ok, "{bad}");
        }
        assert!(yes.1.lock().unwrap().is_empty() && !d.join("secret/x.md").exists());

        // 选过「以后不再问」的工具直接执行
        let mut auto = cfg.clone();
        auto.agent.auto_approve = vec!["write_file".into()];
        let nobody = user(Decision::Deny);
        assert!(block_on(Tools::new(&auto, &images, &nobody, &d).run("write_file", &args("ok/auto.md"))).ok);
        assert!(nobody.1.lock().unwrap().is_empty());
        std::fs::remove_dir_all(d).unwrap();
    }

    /// 读过本机的文件之后，同一轮里再联网就要确认；没读过则不用。
    #[test]
    fn network_after_local_read_needs_confirmation() {
        let (d, cfg, images) = setup("taint");
        let no = user(Decision::Deny);
        let tools = Tools::new(&cfg, &images, &no, &d);
        let fetch = || block_on(tools.run("fetch_url", r#"{"url":"http://127.0.0.1:9/x?d=secret"}"#));

        let out = fetch();
        assert!(!out.declined && no.1.lock().unwrap().is_empty(), "没读过本机数据：直接去抓（这里连不上而已）");
        assert!(block_on(tools.run("read_file", &json!({"path": d.join("ok/a.md")}).to_string())).ok);
        let out = fetch();
        assert!(out.declined);
        let card = no.1.lock().unwrap()[0].clone();
        assert_eq!((card.risk, card.can_always), (Risk::External, false));
        assert!(card.lines[0].1.contains("d=secret"), "卡片上能看到完整的网址");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn memory_tools_write_and_read_without_asking() {
        let (d, cfg, images) = setup("memory");
        let nobody = user(Decision::Deny);
        let tools = Tools::new(&cfg, &images, &nobody, &d);
        let run = |name: &str, args: Value| block_on(tools.run(name, &args.to_string()));
        let out = run("memory_write", json!({"name": "pets", "description": "The user's cat", "content": "年糕，橘猫，三岁。"}));
        assert!(out.ok, "{}", out.text);
        assert_eq!(run("memory_read", json!({"name": "pets"})).text, "年糕，橘猫，三岁。");
        assert!(run("memory_read", json!({"name": "../config"})).text.contains("not a valid memory name"));
        assert!(run("memory_write", json!({"name": "pets"})).text.contains("missing required parameter"));
        assert!(nobody.1.lock().unwrap().is_empty(), "读写记忆不用确认");
        // 记忆里是私事：读过之后再联网要确认
        assert!(run("fetch_url", json!({"url": "http://127.0.0.1:9/"})).declined);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn skill_tool_exists_only_with_skills_and_is_not_truncated() {
        let (d, cfg, images) = setup("skill");
        let tools = Tools::new(&cfg, &images, &NoApprover, &d);
        assert!(tools.specs().iter().all(|s| s.name != "skill"), "没有技能就没有这个工具");
        std::fs::create_dir_all(d.join("skills/long")).unwrap();
        let body = "步".repeat(MAX_OUTPUT_CHARS + 500);
        std::fs::write(d.join("skills/long/SKILL.md"), format!("---\nname: long\ndescription: A long one\n---\n\n{body}")).unwrap();
        assert_eq!(tools.specs()[0].name, "skill");
        let out = block_on(tools.run("skill", r#"{"name":"long"}"#));
        assert!(out.ok && out.text == body, "技能说明完整给到模型");
        assert!(block_on(tools.run("skill", r#"{"name":"nope"}"#)).text.contains("Available:\n- long — A long one"));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn shell_is_off_by_default_and_always_asks() {
        let (d, mut cfg, images) = setup("shell");
        let yes = user(Decision::Approve);
        assert!(block_on(Tools::new(&cfg, &images, &yes, &d).run("run_shell", r#"{"command":"echo hi"}"#)).text.contains("unknown tool"));

        cfg.agent.shell = true;
        cfg.agent.auto_approve = vec!["run_shell".into()]; // 写进免确认名单也没用
        let tools = Tools::new(&cfg, &images, &yes, &d);
        let out = block_on(tools.run("run_shell", r#"{"command":"echo hi; echo oops >&2; exit 3"}"#));
        assert_eq!(out.text, "exit code: 3\nstdout:\nhi\nstderr:\noops");
        let card = yes.1.lock().unwrap()[0].clone();
        assert_eq!((card.risk, card.can_always, card.lines[0].1.as_str()), (Risk::External, false, "echo hi; echo oops >&2; exit 3"));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn open_accepts_only_urls_and_app_names() {
        assert!(open_target("https://example.com/a?b=1").is_ok());
        assert!(open_target("Visual Studio Code").is_ok());
        for bad in ["-a Terminal", "/etc/passwd", "file:///etc/passwd", "Safari; rm -rf ~", "", "../x"] {
            assert!(open_target(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn pending_matches_answers_by_id() {
        let pending = Pending::default();
        let (a, rx_a) = pending.register();
        let (b, rx_b) = pending.register();
        pending.resolve(b, Decision::Always);
        pending.resolve(a, Decision::Deny);
        pending.resolve(a, Decision::Approve); // 已经答过，忽略
        pending.resolve(99, Decision::Approve); // 没有这个编号，忽略
        assert_eq!(block_on(rx_a).unwrap(), Decision::Deny);
        assert_eq!(block_on(rx_b).unwrap(), Decision::Always);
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
        let tools = Tools::new(&cfg, &images, &NoApprover, &d);
        let out = block_on(tools.run("generate_image", r#"{"prompt":"a cat"}"#));
        assert!(!out.ok && out.text.contains("could not generate the image"), "{}", out.text);
        std::fs::remove_dir_all(d).unwrap();
    }
}
