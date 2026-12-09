//! 工具：角色办事时能调用的东西。
//!
//! 一张固定的表，不做插件系统。给模型看的名字、描述和报错都用英文；
//! 报错会原样还给模型，让它自己纠正，所以要写清楚错在哪、该怎么改。

use crate::config::Config;
use crate::background::{Job, Spawn};
use crate::image::{self, Image, ImageRequest, ImageServer};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::oneshot;

mod desktop;
mod feishu;
mod files;
mod shell;
mod web;

use desktop::*;
use feishu::*;
use files::*;
use shell::*;
use web::*;
pub(crate) use files::expand;
pub(crate) use web::fetch_url;

/// 返回给模型的内容超过这么多字符就截断
const MAX_OUTPUT_CHARS: usize = 4000;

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
    /// 执行前问过用户，用户点了确认
    pub confirmed: bool,
}

impl Output {
    pub(crate) fn err(text: impl Into<String>) -> Self {
        Self { text: format!("Error: {}", text.into()), ok: false, ..Default::default() }
    }
    pub(crate) fn ok(text: String) -> Self {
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
    /// 第一行的内容用户可以改，改完的由 `Approver::edited` 取回（`prompt` 字段）
    pub editable: bool,
    /// 可选的规格（`WxH`，名字）。非空时卡片上让用户选一个，选的由 `Approver::edited` 取回（`size` 字段）
    pub sizes: Vec<(String, String)>,
    /// 默认选中的规格
    pub size: String,
    /// 可选的清晰度（云端模型才有）。选的由 `Approver::edited` 取回（`resolution` 字段）
    pub resolutions: Vec<String>,
    pub resolution: String,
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
    /// 用户在刚才那张卡片上改过的内容，比如 `{"prompt": ..., "size": ...}`；没改或者这个实现不支持就是 None。
    fn edited(&self) -> Option<Value> {
        None
    }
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
    edits: Mutex<HashMap<u64, Value>>,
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
    /// 带着用户在卡片上改过的内容回应。
    pub fn resolve_with(&self, id: u64, decision: Decision, edit: Option<Value>) {
        if let (Some(edit), Ok(mut edits)) = (edit, self.edits.lock()) {
            edits.insert(id, edit);
        }
        self.resolve(id, decision);
    }

    pub fn take_edit(&self, id: u64) -> Option<Value> {
        self.edits.lock().ok()?.remove(&id)
    }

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
    /// 数据目录。长期记忆的文件在它下面的 `memory/<角色>/`
    pub home: &'a Path,
    /// 这一轮里读过本机的数据。之后的联网请求要确认，
    /// 否则网页里的一段文字可以诱导模型先读文件、再把内容拼进网址发出去
    read_local: AtomicBool,
    /// 哪个角色在用。任务清单按角色分开存
    role: &'a str,
    /// 能把耗时的事放到后台的一方。没有就当场做完
    background: Option<&'a dyn Spawn>,
    /// 给子代理用：只有只读的工具，不能再往下派
    sub: bool,
    /// 从 MCP 服务接进来的工具
    mcp: &'a [crate::mcp::Tool],
    /// 用户在对话里最近发来的图片（本机路径），画图时可以当参考图
    attached: &'a [String],
    /// 懒加载：开头只给核心工具和 load_tools，其余分组按需加载。None 是一次全给
    loaded: Option<Mutex<Vec<&'static str>>>,
}

/// 懒加载的工具分组：（名字，给模型看的说明）。不在任何组里的是核心工具，一直都给
const GROUPS: [(&str, &str); 7] = [
    ("files", "list, read and write files in the allowed folders; save a document to the library (write_document); open a web page or app (open)"),
    ("web", "search the web and read web pages"),
    ("shell", "run shell commands"),
    ("calendar", "read and add to the user's calendar and Reminders"),
    ("feishu", "read the user's Feishu chats and messages"),
    ("tasks", "multi-step work: a to-do list shown to the user (plan) and a helper that researches on its own (delegate)"),
    ("mcp", "tools from connected services"),
];

/// 一个工具属于哪个懒加载分组；核心工具是 None。
pub fn group_of(name: &str) -> Option<&'static str> {
    Some(match name {
        "list_dir" | "read_file" | "write_file" | "write_document" | "open" => "files",
        "web_search" | "fetch_url" => "web",
        "run_shell" => "shell",
        "calendar_events" | "calendar_add" | "todo_list" | "todo_add" => "calendar",
        "feishu_chats" | "feishu_messages" | "feishu_search" => "feishu",
        "plan" | "delegate" => "tasks",
        n if n.starts_with("mcp_") => "mcp",
        _ => return None,
    })
}

/// 最近用过的分组，下一轮预先加载，连着办事不用每轮再 load_tools。包括 load_tools 本身加载过的
pub fn recent_groups<'r>(records: impl IntoIterator<Item = &'r crate::db::ToolRecord>) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for r in records {
        let names: Vec<&str> = if r.name == "load_tools" {
            let args: Value = serde_json::from_str(&r.args).unwrap_or_default();
            args["groups"].as_str().unwrap_or_default().split([',', ' ', '，']).map(str::trim).filter(|g| !g.is_empty()).map(|g| GROUPS.iter().find(|(n, _)| *n == g).map_or("", |(n, _)| *n)).collect()
        } else {
            group_of(&r.name).into_iter().collect()
        };
        for g in names.into_iter().filter(|g| !g.is_empty()) {
            if !out.iter().any(|o| o == g) {
                out.push(g.to_string());
            }
        }
    }
    out
}

impl<'a, A: Approver> Tools<'a, A> {
    /// 每一轮对话新建一个：`read_local` 的状态只在一轮之内有效。
    pub fn new(cfg: &'a Config, images: &'a ImageServer, approver: &'a A, home: &'a Path) -> Self {
        Self { cfg, images, approver, home, read_local: AtomicBool::new(false), role: "", background: None, sub: false, mcp: &[], attached: &[], loaded: None }
    }

    /// 懒加载：开头只给核心工具、`preload` 里的分组和 load_tools，别的分组等模型自己加载。
    /// 没加载的工具照样能执行（按完整的工具表校验），加载只是让模型看到它的参数说明。
    pub fn lazy(mut self, preload: &[String]) -> Self {
        let groups = GROUPS.iter().map(|(n, _)| *n).filter(|n| preload.iter().any(|p| p == n)).collect();
        self.loaded = Some(Mutex::new(groups));
        self
    }

    /// 懒加载时的当前工具定义（load_tools 之后会变）；不是懒加载就是 None，用开头给的那份
    pub fn current_definitions(&self) -> Option<Vec<Value>> {
        self.loaded.is_some().then(|| self.definitions())
    }

    /// 这次能用到的分组（配置里没开的工具，它所在的组就不出现）
    fn available_groups(&self) -> Vec<&'static str> {
        let specs = self.offered();
        GROUPS
            .iter()
            .map(|(n, _)| *n)
            .filter(|g| if *g == "mcp" { !self.mcp.is_empty() && !self.sub } else { specs.iter().any(|s| group_of(s.name) == Some(*g)) })
            .collect()
    }

    fn load_tools_spec(&self, missing: &[&str]) -> Value {
        let services: Vec<&str> = self.mcp.iter().map(|t| t.server.as_str()).fold(vec![], |mut v, s| {
            if !v.contains(&s) {
                v.push(s);
            }
            v
        });
        let list: Vec<String> = GROUPS
            .iter()
            .filter(|(n, _)| missing.contains(n))
            .map(|(n, d)| if *n == "mcp" { format!("{n}: {d} ({})", services.join(", ")) } else { format!("{n}: {d}") })
            .collect();
        json!({"type": "function", "function": {
            "name": "load_tools",
            "description": format!("Load more tools when a task needs them; then call those tools in this same reply. Not needed for ordinary conversation. Groups — {}.", list.join("; ")),
            "parameters": {"type": "object", "properties": {"groups": {"type": "string", "description": "Group names separated by commas, for example files,web"}}, "required": ["groups"]}
        }})
    }

    fn load(&self, args: &str) -> Output {
        let args: Value = serde_json::from_str(args).unwrap_or_default();
        let available = self.available_groups();
        let asked: Vec<&str> = args["groups"].as_str().unwrap_or_default().split([',', ' ', '，']).map(str::trim).filter(|g| !g.is_empty()).collect();
        let (good, bad): (Vec<&str>, Vec<&str>) = asked.into_iter().partition(|g| available.contains(g));
        if good.is_empty() {
            return Output::err(format!("no such group. Groups: {}.", available.join(", ")));
        }
        if let Some(Ok(mut loaded)) = self.loaded.as_ref().map(|l| l.lock()) {
            for g in &good {
                if let Some(g) = available.iter().find(|a| *a == g) {
                    if !loaded.contains(g) {
                        loaded.push(g);
                    }
                }
            }
        }
        let mut names: Vec<String> = self.offered().iter().filter(|s| group_of(s.name).is_some_and(|g| good.contains(&g))).map(|s| s.name.to_string()).collect();
        if good.contains(&"mcp") {
            names.extend(self.mcp.iter().map(|t| t.name.clone()));
        }
        let skipped = if bad.is_empty() { String::new() } else { format!(" Not found: {}.", bad.join(", ")) };
        Output::ok(format!("Loaded: {}. You can call them now.{skipped}", names.join(", ")))
    }

    /// 子代理的工具表：只留只读的（列目录、读文件、抓网页）。
    pub fn read_only(mut self) -> Self {
        self.sub = true;
        self
    }

    /// 带上从 MCP 服务接进来的工具（先用 `mcp::catalog` 问到手）。
    pub fn with_mcp(mut self, tools: &'a [crate::mcp::Tool]) -> Self {
        self.mcp = tools;
        self
    }

    /// 用户最近发来的图片，画图时 `use_attached` 用的就是这些。
    pub fn with_attached(mut self, paths: &'a [String]) -> Self {
        self.attached = paths;
        self
    }

    pub fn for_role(mut self, role: &'a str) -> Self {
        self.role = role;
        self
    }

    /// 画图和查资料交给 `spawner` 在后台做，工具马上返回。
    pub fn in_background(mut self, spawner: &'a dyn Spawn) -> Self {
        self.background = Some(spawner);
        self
    }

    /// 告诉模型它现在实际能做什么、不能做什么。每一句都从配置现算，所以和真实的工具表对得上。
    /// 目的是让它不再许诺做不到的事（比如「我给你送过去」）。
    pub fn abilities(&self) -> String {
        let dirs = file_dirs(self.cfg);
        let files = if dirs.is_empty() { "You cannot read or write any files on the user's Mac.".to_string() } else { format!("You can read and write files only inside: {}.", dirs.join(", ")) };
        let mut extra = String::from(" You can save documents you write into the user's library with write_document; the library (资料库) is a panel in the app that lists your pictures, saved documents and the pages you read. write_document is the only way to put a document there: a file written anywhere else, by any other means, does not show up in it. You can set reminders and things to do at a later time (schedule_add), and you will be prompted to speak when they come due.");
        if self.cfg.agent.calendar {
            extra.push_str(" You can read and add to the user's calendar and their Reminders app.");
        }
        if !self.cfg.agent.feishu_cli.is_empty() {
            extra.push_str(" You can read the user's Feishu chats and messages, but not send any.");
        }
        let mut services: Vec<&str> = self.mcp.iter().map(|t| t.server.as_str()).collect();
        services.dedup();
        if !services.is_empty() {
            extra.push_str(&format!(" You also have tools from these connected services: {}; their names start with mcp_.", services.join(", ")));
        }
        let search = if self.cfg.agent.search_url.is_empty() { "You have no web search: you can only read a page when you know its address." } else { "You can search the web and read web pages." };
        let shell = if self.cfg.agent.shell { "You can run shell commands; ones that change anything are confirmed by the user first." } else { "You cannot run commands." };
        format!(
            "(What you can actually do, through your tools and nothing else: remember things about the user; {files} {shell} \
             {search} You can open a web page or an app on the user's Mac, draw pictures, and hand a task that only needs reading (web pages, and files in those folders) to a helper.{extra} \
             You cannot send messages, email or make calls, no payments or orders, and nothing in the physical world. \
             Never say you will do or have done something you have no tool for: say plainly that you cannot. This is about real tasks and errands only; how you express closeness in conversation is up to your character. \
             But a picture, a file, a search result or a saved memory exists only if you called the tool for it in this very reply: describing it, or writing it as a gesture in parentheses or a narration line, does not make it happen. \
             When the user asks for a picture or photo of anything, including of you or of the two of you, call generate_image; never answer as if it were already drawn. This list is only so you know your limits: do not bring up tasks or offer help unless the user asks for something.)"
        )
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
        out.push(Spec {
            name: "plan",
            description: "Write or update your to-do list for a task that takes several steps. Call it before you start, and again each time a step is finished. \
                          Send the whole list every time. It is shown to the user and kept for you across messages.",
            parameters: json!({"type": "object", "properties": {"steps": {"type": "string", "description": "One step per line, each starting with [ ] if still to do or [x] if done. For example:\n[x] read the notes\n[ ] write the summary"}}, "required": ["steps"]}),
            risk: Risk::Read,
            timeout: short,
        });
        out.push(Spec {
            name: "write_document",
            description: "Save a document you have written into the user's library (资料库) in the app: a note, a report, a web page, a script, any text file. \
                          Use it whenever the user asks you to write something they will want to keep or open, or asks you to save or put something in the library. \
                          The document exists only if you call this: saying it is saved without calling it saves nothing.",
            parameters: json!({"type": "object", "properties": {
                "name": {"type": "string", "description": "File name with extension, for example riemann.html or 周报.md."},
                "content": {"type": "string", "description": "The whole document."}
            }, "required": ["name", "content"]}),
            risk: Risk::Read,
            timeout: short,
        });
        out.extend([
            Spec {
                name: "memory_read",
                description: "Open a long-term memory file about the user (listed under \"Your long-term memory\").",
                parameters: json!({"type": "object", "properties": {"name": {"type": "string", "description": "The file's name as listed."}}, "required": ["name"]}),
                risk: Risk::Read,
                timeout: short,
            },
            Spec {
                name: "memory_write",
                description: "Save something lasting about the user to long-term memory: who they are, people and pets in their life, preferences, plans, anything they ask you to remember. \
                              One topic per file; writing an existing name replaces it, so keep what still holds.",
                parameters: json!({"type": "object", "properties": {
                    "name": {"type": "string", "description": "Topic: lowercase letters, digits, hyphens, e.g. pets."},
                    "description": {"type": "string", "description": "One line in English for your memory list."},
                    "content": {"type": "string", "description": "The facts, short plain sentences in the user's language."}
                }, "required": ["name", "description", "content"]}),
                risk: Risk::Read,
                timeout: short,
            },
        ]);
        if !file_dirs(self.cfg).is_empty() {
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
        out.extend([
            Spec {
                name: "schedule_add",
                description: "Set something for later: a reminder for the user, or something you should do or say then; you are prompted when it comes due. Only while the app is open; missed items fire when it opens.",
                parameters: json!({"type": "object", "properties": {
                    "when": {"type": "string", "description": "Local time YYYY-MM-DD HH:MM, worked out from the current time."},
                    "text": {"type": "string", "description": "What to remind or do, clear on its own later."},
                    "repeat": {"type": "string", "description": "Optional: hourly, daily or weekly."}
                }, "required": ["when", "text"]}),
                risk: Risk::Read,
                timeout: short,
            },
            Spec {
                name: "schedule_list",
                description: "List what is currently scheduled for you, with the number of each item.",
                parameters: json!({"type": "object", "properties": {}}),
                risk: Risk::Read,
                timeout: short,
            },
            Spec {
                name: "schedule_cancel",
                description: "Cancel a scheduled item by its number (see schedule_list).",
                parameters: json!({"type": "object", "properties": {"id": {"type": "integer", "description": "The item's number."}}, "required": ["id"]}),
                risk: Risk::Read,
                timeout: short,
            },
        ]);
        if self.cfg.agent.calendar {
            // 第一次用要编译帮手、等用户点系统的授权框，所以放宽
            let slow = Duration::from_secs(150);
            out.extend([
                Spec {
                    name: "calendar_events",
                    description: "Read the user's calendar on this Mac: events between two dates, including repeating ones.",
                    parameters: json!({"type": "object", "properties": {
                        "from": {"type": "string", "description": "First day, YYYY-MM-DD."},
                        "to": {"type": "string", "description": "Last day, YYYY-MM-DD. Use the same day as `from` for a single day."}
                    }, "required": ["from", "to"]}),
                    risk: Risk::Read,
                    timeout: slow,
                },
                Spec {
                    name: "calendar_add",
                    description: "Add an event to the user's calendar on this Mac. The user is asked to confirm first.",
                    parameters: json!({"type": "object", "properties": {
                        "title": {"type": "string", "description": "The event's title."},
                        "start": {"type": "string", "description": "Local start time, YYYY-MM-DD HH:MM."},
                        "end": {"type": "string", "description": "Local end time, YYYY-MM-DD HH:MM."}
                    }, "required": ["title", "start", "end"]}),
                    risk: Risk::Write,
                    timeout: slow,
                },
                Spec {
                    name: "todo_list",
                    description: "Read the user's open items in the Reminders app on this Mac.",
                    parameters: json!({"type": "object", "properties": {}}),
                    risk: Risk::Read,
                    timeout: slow,
                },
                Spec {
                    name: "todo_add",
                    description: "Add an item to the user's Reminders app on this Mac, which also reminds them on their phone. The user is asked to confirm first. For a reminder that you yourself should speak, use schedule_add instead.",
                    parameters: json!({"type": "object", "properties": {
                        "title": {"type": "string", "description": "What to be reminded of."},
                        "due": {"type": "string", "description": "Optional. Local time it is due, YYYY-MM-DD HH:MM."}
                    }, "required": ["title"]}),
                    risk: Risk::Write,
                    timeout: slow,
                },
            ]);
        }
        if !self.cfg.agent.feishu_cli.is_empty() {
            out.extend([
                Spec {
                    name: "feishu_chats",
                    description: "List the user's Feishu (Lark) chats, most recently active first, or find chats by name. Gives each chat's id for feishu_messages.",
                    parameters: json!({"type": "object", "properties": {"query": {"type": "string", "description": "Optional. Part of a group chat's name. Leave out to list recent chats."}}}),
                    risk: Risk::Read,
                    timeout: short,
                },
                Spec {
                    name: "feishu_messages",
                    description: "Read the latest messages in one Feishu chat.",
                    parameters: json!({"type": "object", "properties": {"chat_id": {"type": "string", "description": "The chat's id, starting with oc_ (from feishu_chats)."}}, "required": ["chat_id"]}),
                    risk: Risk::Read,
                    timeout: short,
                },
                Spec {
                    name: "feishu_search",
                    description: "Search the user's Feishu messages across all chats by keyword.",
                    parameters: json!({"type": "object", "properties": {"query": {"type": "string", "description": "The keyword to search for."}}, "required": ["query"]}),
                    risk: Risk::Read,
                    timeout: short,
                },
            ]);
        }
        out.push(Spec {
            name: "delegate",
            description: "Hand a task to a helper that works on its own and reports back. Use it for anything that takes reading several web pages or files: looking something up, comparing sources, going through a folder. \
                          The helper cannot see this conversation and can only read, not change anything. For a single page or file you can read yourself, do not delegate.",
            parameters: json!({"type": "object", "properties": {
                "task": {"type": "string", "description": "The task, complete enough to be understood on its own: what to find out or work out, with every name, address and path the helper needs."},
                "background": {"type": "boolean", "description": "true (the default): the helper works in the background, you answer the user now and are told the result later. false: wait for the report and use it in this same reply; only for quick tasks."}
            }, "required": ["task"]}),
            risk: Risk::Read,
            timeout: Duration::from_secs(600),
        });
        if self.cfg.agent.shell {
            out.push(Spec {
                name: "run_shell",
                description: "Run a shell command on the user's Mac and return its output. Commands that only read run directly, as long as every path is inside the home directory (not a dotfile or dot-directory, not ~/Library) or an allowed directory: ls, cat, head, tail, wc, grep, rg, find, stat, du, diff, git status/log/diff/show, chained with `cd <dir> &&`, `&&`, `;` and pipes into sort/uniq/cut/head/tail/wc/grep; quotes, globs and `2>/dev/null` are fine. Avoid `$`, backslashes and other redirection in them. Anything else the user sees and must confirm.",
                parameters: json!({"type": "object", "properties": {"command": {"type": "string", "description": "The command line to run with zsh, from the home directory."}}, "required": ["command"]}),
                risk: Risk::External,
                timeout: Duration::from_secs(60),
            });
        }
        if !self.cfg.agent.search_url.is_empty() {
            out.push(Spec {
                name: "web_search",
                description: "Search the web. Returns a few results, each with a title, an address and an excerpt. Use it when you need current or factual information and do not already have the page's address; then read the most relevant result with fetch_url if the excerpt is not enough.",
                parameters: json!({"type": "object", "properties": {"query": {"type": "string", "description": "What to search for, as you would type it into a search engine. Use the language the answer is most likely written in."}}, "required": ["query"]}),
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
        let w = image::prompt_words(&self.cfg.image.model);
        out.push(Spec {
            name: "generate_image",
            description: "Draw a picture. The user sees your prompt first and may edit or cancel. Call it whenever they ask for a picture of anything, including you or the moment you share; saying it is drawn without calling it produces nothing. Drawn in the background; you are told when it is done.",
            parameters: json!({"type": "object", "properties": {
                "prompt": {"type": "string", "description": format!("What to draw, in English, about {}–{} words ({}–{} allowed). In this order: \
1) who or what, with the features that make them recognisable (face, hair, eyes, build, accessories); 2) pose, expression, action; 3) clothing, materials; \
4) setting; 5) light, time of day, colour; 6) shot size, angle, composition; 7) a concrete art style (medium, line, rendering). \
Visual detail only. With reference pictures, say what to make of them and call the subject \"the character in the reference image\" instead of describing their looks again.", w.recommended.0, w.recommended.1, w.min, w.max)},
                "prompt_zh": {"type": "string", "description": "The same prompt in Chinese, sentence for sentence."},
                "use_attached": {"type": "boolean", "description": "true when the user sent a picture in this conversation and wants it used (drawn after, changed, or shown differently). It becomes the only reference."},
                "with_me": {"type": "boolean", "description": "true when you appear in the picture; your own reference pictures are then used."}
            }, "required": ["prompt", "prompt_zh"]}),
            // 每次都把提示词给用户看，可以改
            risk: Risk::External,
            // 首次要加载模型，单独放宽
            timeout: Duration::from_secs(600),
        });
        out
    }

    /// OpenAI 接口要的工具定义。懒加载时只有核心工具、已加载的分组，和还有分组没加载时的 load_tools
    pub fn definitions(&self) -> Vec<Value> {
        let loaded: Option<Vec<&str>> = self.loaded.as_ref().map(|l| l.lock().map(|g| g.clone()).unwrap_or_default());
        let shown = |name: &str| match (&loaded, group_of(name)) {
            (Some(loaded), Some(g)) => loaded.contains(&g),
            _ => true,
        };
        let mut out: Vec<Value> = self
            .offered()
            .iter()
            .filter(|s| shown(s.name))
            .map(|s| json!({"type": "function", "function": {"name": s.name, "description": s.description, "parameters": s.parameters}}))
            .collect();
        // 外面接进来的工具不给子代理：它没人可问，而这些工具做什么我们并不清楚
        if !self.sub {
            out.extend(self.mcp.iter().filter(|t| shown(&t.name)).map(|t| json!({"type": "function", "function": {"name": t.name, "description": t.description, "parameters": t.schema}})));
        }
        if let Some(loaded) = &loaded {
            let missing: Vec<&str> = self.available_groups().into_iter().filter(|g| !loaded.contains(g)).collect();
            if !missing.is_empty() {
                out.push(self.load_tools_spec(&missing));
            }
        }
        out
    }

    /// 调一个从 MCP 服务接进来的工具。
    async fn run_mcp(&self, tool: &crate::mcp::Tool, args: &str) -> Output {
        let args: Value = match serde_json::from_str(if args.trim().is_empty() { "{}" } else { args }) {
            Ok(v @ Value::Object(_)) => v,
            _ => return Output::err("the arguments must be a JSON object."),
        };
        let Some(server) = self.cfg.mcp.iter().find(|s| s.name == tool.server) else {
            return Output::err(format!("the service `{}` is no longer configured.", tool.server));
        };
        // 服务声明只读的直接调；别的都当作会改东西，先问，可以选以后不再问。
        // 读过本机数据之后，往外发的任何调用都要问（参数里可能带着本机的内容）
        let risk = if self.read_local.load(Ordering::SeqCst) { Risk::External } else if tool.read_only { Risk::Read } else { Risk::Write };
        let skip = risk == Risk::Write && self.cfg.agent.auto_approve.contains(&tool.name);
        if risk != Risk::Read && !skip {
            let shown: String = args.to_string().chars().take(400).collect();
            let mut lines = vec![("服务".to_string(), tool.server.clone()), ("工具".to_string(), tool.remote.clone()), ("参数".to_string(), shown)];
            if risk == Risk::External {
                lines.push(("为什么问".into(), "这一轮里已经读过本机的数据，往外发之前需要你确认".into()));
            }
            let card = Card { tool: tool.name.clone(), title: "调用外部工具".into(), lines, risk, can_always: risk == Risk::Write, editable: false, sizes: vec![], size: String::new(), resolutions: vec![], resolution: String::new() };
            if self.approver.ask(card).await == Decision::Deny {
                return Output { text: "The user declined this action, so it was not done. Do not try it again; tell the user it was not done.".into(), declined: true, ..Default::default() };
            }
        }
        let mut out = match tokio::time::timeout(Duration::from_secs(90), crate::mcp::call(server, &tool.remote, &args)).await {
            Ok(Ok(text)) => Output::ok(truncate(text)),
            Ok(Err(e)) => Output::err(e),
            Err(_) => Output::err(format!("`{}` timed out.", tool.name)),
        };
        out.confirmed = risk != Risk::Read && !skip;
        out
    }

    /// 实际给出去的工具：子代理只拿只读的那几个。
    fn offered(&self) -> Vec<Spec> {
        let mut specs = self.specs();
        if self.sub {
            specs.retain(|s| matches!(s.name, "list_dir" | "read_file" | "web_search" | "fetch_url"));
        }
        specs
    }

    /// 执行一个工具。任何失败都变成一段给模型看的报错，不向上抛。
    pub async fn run(&self, name: &str, args: &str) -> Output {
        if name == "load_tools" && self.loaded.is_some() {
            return self.load(args);
        }
        if let Some(tool) = self.mcp.iter().find(|t| t.name == name).filter(|_| !self.sub) {
            return self.run_mcp(tool, args).await;
        }
        let specs = self.offered();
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
        // 读过本机的数据之后，往外发的两条路（网址、搜索词）都要先问
        let risk = if matches!(name, "fetch_url" | "web_search") && self.read_local.load(Ordering::SeqCst) {
            Risk::External
        } else if (name == "run_shell" && (shell_read_only(self.cfg, s("command")) || shell_in_trusted(self.cfg, s("command"))))
            || (name == "write_file" && trusted(self.cfg, s("path")))
        {
            Risk::Read
        } else {
            spec.risk
        };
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
                "plan" => write_plan(self.home, self.role, s("steps")),
                "delegate" => match self.background.filter(|_| args["background"].as_bool().unwrap_or(true)) {
                    Some(spawner) => {
                        spawner.spawn(Job::Task { task: s("task").into() });
                        Ok(STARTED.into())
                    }
                    // 当场做：子代理里又会用到这里的工具，是递归的，所以把它装箱
                    None => {
                        let work: std::pin::Pin<Box<dyn Future<Output = crate::Result<String>> + Send + '_>> =
                            Box::pin(crate::subagent::run(self.cfg, self.images, self.home, s("task")));
                        work.await.map_err(|e| e.to_string())
                    }
                },
                "write_document" => crate::library::save_document(self.home, self.role, s("name"), s("content")),
                "memory_read" => crate::memory::read(&crate::memory::dir(self.home, self.role), s("name")),
                "memory_write" => crate::memory::write(&crate::memory::dir(self.home, self.role), s("name"), s("description"), s("content")),
                "list_dir" => list_dir(self.cfg, s("path")),
                "read_file" => read_file(self.cfg, s("path")),
                "write_file" => write_file(self.cfg, s("path"), s("content")),
                "open" => open(s("target")).await,
                "run_shell" => run_shell(s("command")).await,
                "fetch_url" => fetch_url(s("url")).await,
                "web_search" => web_search(&self.cfg.agent.search_url, &self.cfg.agent.search_key, s("query")).await,
                "schedule_add" => crate::schedule::add(self.home, self.role, s("when"), s("repeat"), s("text"), unix_now()),
                "schedule_list" => Ok(crate::schedule::describe(self.home, self.role)),
                "schedule_cancel" => crate::schedule::cancel(self.home, args["id"].as_u64().unwrap_or(0)),
                "calendar_events" => calendar(self.home, &["events", s("from"), s("to")]).await,
                "calendar_add" => calendar(self.home, &["add-event", s("title"), s("start"), s("end")]).await,
                "todo_list" => calendar(self.home, &["todos"]).await,
                "todo_add" => calendar(self.home, &if s("due").is_empty() { vec!["add-todo", s("title")] } else { vec!["add-todo", s("title"), s("due")] }).await,
                "feishu_chats" => {
                    let query = s("query");
                    let args: Vec<&str> = if query.is_empty() { vec!["im", "+chat-list", "--types=p2p,group", "--sort", "active_time", "--page-size", "30"] } else { vec!["im", "+chat-search", "--query", query] };
                    feishu(&self.cfg.agent.feishu_cli, &args, FEISHU_CHATS, "No chats found.").await
                }
                "feishu_messages" => {
                    feishu(&self.cfg.agent.feishu_cli, &["im", "+chat-messages-list", "--chat-id", s("chat_id"), "--page-size", "20", "--no-reactions"], FEISHU_MESSAGES, "No messages in this chat.").await
                }
                "feishu_search" => feishu(&self.cfg.agent.feishu_cli, &["im", "+messages-search", "--query", s("query"), "--no-reactions"], FEISHU_FOUND, "No messages match.").await,
                "generate_image" => {
                    // 用户在卡片上改过提示词、换过规格就按改过的来；英文改过了，中文就对不上了，不再留
                    let edit = self.approver.edited().unwrap_or_default();
                    let prompt = edit["prompt"].as_str().map(str::trim).filter(|p| !p.is_empty()).unwrap_or(s("prompt")).to_string();
                    let zh = if prompt == s("prompt") { s("prompt_zh") } else { "" };
                    let size = edit["size"].as_str().filter(|z| image::known_size(z)).unwrap_or(&self.cfg.image.size);
                    let resolution = edit["resolution"].as_str().filter(|r| image::RESOLUTIONS.contains(r)).map(String::from);
                    let refs = self.refs(&args);
                    let mut out = self.generate_image(&prompt, zh, size, resolution, refs).await;
                    out.confirmed = true;
                    return out;
                }
                _ => unreachable!("specs 里有的名字这里都要有"),
            }
            .map_or_else(Output::err, Output::ok)
        };
        let mut out = match tokio::time::timeout(spec.timeout, work).await {
            Ok(out) => out,
            Err(_) => Output::err(format!("`{name}` timed out after {} seconds.", spec.timeout.as_secs())),
        };
        // 记忆里是用户的私事，读过它也算读过本机数据
        if out.ok && matches!(name, "list_dir" | "read_file" | "run_shell" | "memory_read" | "calendar_events" | "todo_list" | "feishu_chats" | "feishu_messages" | "feishu_search") {
            self.read_local.store(true, Ordering::SeqCst);
        }
        // 技能的说明要完整给到模型，不受输出长度的限制
        if name != "skill" {
            out.text = truncate(out.text);
        }
        out.confirmed = risk != Risk::Read && !skip;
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
            "generate_image" => {
                // 字数不对就让模型重写，不拿去打扰用户
                let words = s("prompt").split_whitespace().count();
                let w = image::prompt_words(&self.cfg.image.model);
                if !(w.min..=w.max).contains(&words) {
                    return Err(format!(
                        "the prompt has {words} words; rewrite it in English with about {}–{} words ({} at least, {} at most), and prompt_zh to match.",
                        w.recommended.0, w.recommended.1, w.min, w.max
                    ));
                }
                if s("prompt_zh").trim().is_empty() {
                    return Err("prompt_zh is empty: give the same prompt in Chinese.".into());
                }
                let mut lines = vec![line("提示词", s("prompt")), line("中文", s("prompt_zh"))];
                let (sent, own) = (self.sent_refs(args).len(), self.own_refs(args).len());
                if args["use_attached"].as_bool().unwrap_or(false) || args["with_me"].as_bool().unwrap_or(false) {
                    let mut said = vec![];
                    if args["use_attached"].as_bool().unwrap_or(false) {
                        said.push(if sent == 0 { "对话里没有找到你发的图".into() } else { format!("你发的 {sent} 张") });
                    }
                    // 用户给了图就只用用户的，角色自己的不带
                    if args["with_me"].as_bool().unwrap_or(false) && sent == 0 {
                        said.push(if own == 0 { "这个角色还没有放参考图".into() } else { format!("她的 {own} 张") });
                    }
                    if !image::takes_refs(&self.cfg.image.model) {
                        said.push(format!("当前模型 {} 用不了参考图，会被忽略", self.cfg.image.model));
                    }
                    lines.push(line("参考图", said.join("；")));
                }
                ("画图", lines)
            }
            "run_shell" => ("执行命令", vec![line("命令", s("command")), line("工作目录", dirs::home_dir().unwrap_or_default().display().to_string())]),
            "fetch_url" => ("访问网页", vec![line("网址", s("url")), line("为什么问", "这一轮里已经读过本机的文件，联网前需要你确认".into())]),
            "calendar_add" => ("加到日历", vec![line("标题", s("title")), line("开始", s("start")), line("结束", s("end"))]),
            "todo_add" => ("加到提醒事项", vec![line("内容", s("title")), line("到期", if s("due").is_empty() { "没有设".into() } else { s("due") })]),
            "web_search" => ("联网搜索", vec![line("搜索词", s("query")), line("为什么问", "这一轮里已经读过本机的文件，联网前需要你确认".into())]),
            _ => (name, vec![line("参数", args.to_string())]),
        };
        let image = name == "generate_image";
        Ok(Card {
            tool: name.into(),
            title: title.into(),
            lines,
            risk,
            can_always: risk == Risk::Write && !image,
            editable: image,
            sizes: if image { image::SIZES.iter().map(|(v, _, n)| (v.to_string(), n.to_string())).collect() } else { vec![] },
            size: if image { self.cfg.image.size.clone() } else { String::new() },
            resolutions: if image && image::is_api(&self.cfg.image.model) { image::RESOLUTIONS.map(String::from).to_vec() } else { vec![] },
            resolution: if image { self.cfg.image.resolution.clone() } else { String::new() },
        })
    }

    /// 画图要带的参考图：用户给了就只用用户的，没给才用角色自己的；模型最多收 4 张。
    fn refs(&self, args: &Value) -> Vec<String> {
        let mut refs = self.sent_refs(args);
        if refs.is_empty() {
            refs = self.own_refs(args);
        }
        refs.truncate(4);
        refs
    }
    fn sent_refs(&self, args: &Value) -> Vec<String> {
        if args["use_attached"].as_bool().unwrap_or(false) { self.attached.to_vec() } else { vec![] }
    }
    fn own_refs(&self, args: &Value) -> Vec<String> {
        if args["with_me"].as_bool().unwrap_or(false) { crate::role::refs(self.home, self.role) } else { vec![] }
    }

    async fn generate_image(&self, prompt: &str, prompt_zh: &str, size: &str, resolution: Option<String>, refs: Vec<String>) -> Output {
        if let Some(spawner) = self.background {
            spawner.spawn(Job::Image { prompt: prompt.into(), prompt_zh: prompt_zh.into(), size: Some(size.into()), resolution, refs });
            return Output::ok(STARTED.into());
        }
        let req = ImageRequest { prompt: prompt.into(), size: Some(size.into()), seed: None, refs, resolution };
        match image::generate(self.images, &self.cfg.image, &req, self.role).await {
            Ok(images) => match images.into_iter().next() {
                Some(img) => Output {
                    text: "The image was generated and is already shown to the user in the chat. Do not mention a file path or where it was saved.".into(),
                    ok: true,
                    image: Some(img),
                    declined: false,
                    confirmed: false,
                },
                None => Output::err("the image service returned no image."),
            },
            Err(e) => Output::err(format!("could not generate the image: {e}")),
        }
    }
}

/// 交到后台之后给模型的回话
const STARTED: &str = "Started in the background. It is NOT done yet and you have not seen it, so do not describe a result; you will be told when it is finished. \
    Answer the user naturally, in your own voice, as the conversation goes: you can mention in passing that you are on it, but that need not be the whole reply. \
    Do not reuse a sentence you already said earlier in this conversation.";

/// 日历里某一天（YYYY-MM-DD）有具体时间的日程：（开始时间的时间戳，标题）。全天的不算。
/// 第一次用时系统会弹授权框；没权限、帮手编译不了都返回错误
pub async fn calendar_day(home: &Path, date: &str) -> Result<Vec<(i64, String)>, String> {
    let text = desktop::calendar(home, &["events", date, date]).await?;
    Ok(text
        .lines()
        .filter_map(|l| {
            let mut parts = l.split(" | ");
            let when = parts.next()?;
            let start = crate::schedule::parse_local(when.split(" ~ ").next()?.trim())?;
            Some((start, parts.next().unwrap_or_default().trim().to_string()))
        })
        .collect())
}

/// 任务清单的文件。每个角色一份
pub fn plan_file(home: &Path, role: &str) -> PathBuf {
    home.join("plans").join(format!("{}.md", if role.is_empty() { "default" } else { role }))
}

/// 还没做完的任务清单；没有清单或者都做完了就是空串。
pub fn open_plan(home: &Path, role: &str) -> String {
    let text = std::fs::read_to_string(plan_file(home, role)).unwrap_or_default();
    if text.lines().any(|l| l.starts_with("[ ]")) { text.trim().to_string() } else { String::new() }
}

/// 整份替换任务清单。每行要以 `[ ]` 或 `[x]` 开头，其余的行丢掉。
fn write_plan(home: &Path, role: &str, steps: &str) -> Result<String, String> {
    let lines: Vec<String> = steps
        .lines()
        .map(|l| l.trim().trim_start_matches("- ").replace("[X]", "[x]"))
        .filter(|l| l.starts_with("[ ]") || l.starts_with("[x]"))
        .take(20)
        .collect();
    if lines.is_empty() {
        return Err("no steps found. Write one step per line, each starting with [ ] or [x].".into());
    }
    let file = plan_file(home, role);
    std::fs::create_dir_all(file.parent().unwrap_or(home)).map_err(|e| e.to_string())?;
    std::fs::write(&file, lines.join("\n")).map_err(|e| e.to_string())?;
    let left = lines.iter().filter(|l| l.starts_with("[ ]")).count();
    Ok(if left == 0 { "All steps are done. Tell the user the result.".into() } else { format!("Saved. {left} of {} steps left. Next: {}", lines.len(), lines.iter().find(|l| l.starts_with("[ ]")).map_or("", |l| l[3..].trim())) })
}

pub(crate) fn truncate(text: String) -> String {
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


fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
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
        assert_eq!(names, ["plan", "write_document", "memory_read", "memory_write", "open", "schedule_add", "schedule_list", "schedule_cancel", "calendar_events", "calendar_add", "todo_list", "todo_add", "delegate", "web_search", "fetch_url", "generate_image"], "没有文件工具，执行命令默认不开");
        let can = tools.abilities();
        assert!(can.contains("cannot read or write any files") && can.contains("cannot run commands"), "能力说明跟着配置走");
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
        // 搜索词也是往外发的一条路，同样要先问
        let out = block_on(tools.run("web_search", r#"{"query":"secret"}"#));
        assert!(out.declined && no.1.lock().unwrap()[1].lines[0] == ("搜索词".to_string(), "secret".to_string()));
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
    fn plan_is_kept_per_role_until_done() {
        let (d, cfg, images) = setup("plan");
        let tools = Tools::new(&cfg, &images, &NoApprover, &d).for_role("2b");
        let run = |steps: &str| block_on(tools.run("plan", &json!({"steps": steps}).to_string()));
        assert!(run("先读文件，再写总结").text.contains("no steps found"));
        let out = run("[x] 读笔记\n- [ ] 写总结\n随便一行\n[X] 大写也认");
        assert!(out.ok && out.text.contains("1 of 3 steps left. Next: 写总结"), "{}", out.text);
        assert_eq!(open_plan(&d, "2b"), "[x] 读笔记\n[ ] 写总结\n[x] 大写也认");
        assert_eq!(open_plan(&d, "rem"), "", "别的角色看不到");
        assert!(run("[x] 读笔记\n[x] 写总结").text.contains("All steps are done"));
        assert_eq!(open_plan(&d, "2b"), "", "都做完了就不再带");
        std::fs::remove_dir_all(d).unwrap();
    }

    struct Recorder(Mutex<Vec<Job>>);
    impl Spawn for Recorder {
        fn spawn(&self, job: Job) {
            self.0.lock().unwrap().push(job);
        }
    }

    #[test]
    fn prompt_length_limit_follows_the_image_model() {
        let (d, mut cfg, images) = setup("prompt-words");
        let spawner = Recorder(Mutex::new(vec![]));
        let yes = user(Decision::Approve);
        let long = json!({"prompt": "detail ".repeat(400), "prompt_zh": "细节"}).to_string();
        let out = block_on(Tools::new(&cfg, &images, &yes, &d).in_background(&spawner).run("generate_image", &long));
        assert!(!out.ok && out.text.contains("300 at most"), "Z-Image 只收 300 词：{}", out.text);
        cfg.image.model = "seedream-5-5".into();
        let tools = Tools::new(&cfg, &images, &yes, &d).in_background(&spawner);
        assert!(tools.definitions().iter().any(|t| t.to_string().contains("200–500 words")), "工具说明跟着模型变");
        assert!(block_on(tools.run("generate_image", &long)).ok, "云端模型收得下 400 词");
        let short = json!({"prompt": "detail ".repeat(80), "prompt_zh": "细节"}).to_string();
        assert!(block_on(tools.run("generate_image", &short)).text.contains("120 at least"), "云端模型下限更高");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn slow_tools_are_handed_to_the_background() {
        let (d, cfg, images) = setup("background");
        let spawner = Recorder(Mutex::new(vec![]));
        // 合格的提示词：英文 20–150 词，带中文
        let cat = "a small black cat with green eyes sitting on a worn wooden windowsill at dusk, tail curled around its paws, rain running down the glass, warm lamp light from inside the room, \
                   blue evening outside, soft focus background, medium shot at eye level, watercolor illustration with fine ink lines and soft washes. The cat looks out at the street below, ears turned forward, whiskers catching the light; a potted fern and an old brass key sit beside it on the sill, and drops gather at the bottom of the window frame";
        let draw = |extra: serde_json::Value| {
            let mut v = json!({"prompt": cat, "prompt_zh": "黄昏时坐在木窗台上的黑猫"});
            v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            v.to_string()
        };
        // 画图前把提示词给用户看：没人可问就不画
        assert!(block_on(Tools::new(&cfg, &images, &NoApprover, &d).in_background(&spawner).run("generate_image", &draw(json!({})))).declined);
        // 字数不对、没有中文：直接退回给模型，不问用户
        let yes = user(Decision::Approve);
        let tools = Tools::new(&cfg, &images, &yes, &d).in_background(&spawner);
        let short = block_on(tools.run("generate_image", r#"{"prompt":"a cat","prompt_zh":"猫"}"#));
        assert!(!short.ok && short.text.contains("has 2 words"), "{}", short.text);
        assert!(block_on(tools.run("generate_image", &draw(json!({"prompt_zh": " "})))).text.contains("prompt_zh is empty"));
        assert!(spawner.0.lock().unwrap().is_empty());

        // 用户在卡片上改了提示词、换了规格：按改过的画，中文对不上了就不留
        struct Rewrites;
        impl Approver for Rewrites {
            async fn ask(&self, card: Card) -> Decision {
                assert!(card.editable && !card.can_always && card.lines[0].0 == "提示词" && card.lines[1] == ("中文".to_string(), "黄昏时坐在木窗台上的黑猫".to_string()));
                assert_eq!((card.sizes.len(), card.size.as_str()), (5, "1024x1024"), "可选规格，默认的是设置里的");
                assert!(card.resolutions.is_empty(), "本地模型没有清晰度可选");
                Decision::Approve
            }
            fn edited(&self) -> Option<Value> {
                Some(json!({"prompt": "a dog", "size": "768x1344", "resolution": "4K"}))
            }
        }
        block_on(Tools::new(&cfg, &images, &Rewrites, &d).in_background(&spawner).run("generate_image", &draw(json!({}))));
        assert_eq!(spawner.0.lock().unwrap().drain(..).collect::<Vec<_>>(), [Job::Image { prompt: "a dog".into(), prompt_zh: String::new(), size: Some("768x1344".into()), resolution: Some("4K".into()), refs: vec![] }]);

        // 没改：用原来的提示词和中文、设置里的规格
        let a = block_on(tools.run("generate_image", &draw(json!({}))));
        let b = block_on(tools.run("delegate", r#"{"task":"年糕的做法"}"#));
        assert!(a.ok && b.ok && a.image.is_none() && a.text.contains("NOT done yet") && b.text == a.text, "马上返回，不说结果");
        assert_eq!(*spawner.0.lock().unwrap(), [Job::Image { prompt: cat.into(), prompt_zh: "黄昏时坐在木窗台上的黑猫".into(), size: Some("1024x1024".into()), resolution: None, refs: vec![] }, Job::Task { task: "年糕的做法".into() }]);
        // 用户发来的图：要了才当参考图带上
        spawner.0.lock().unwrap().clear();
        let sent = vec!["/u/paste-0.png".to_string()];
        let tools = Tools::new(&cfg, &images, &yes, &d).in_background(&spawner).with_attached(&sent);
        block_on(tools.run("generate_image", &draw(json!({}))));
        block_on(tools.run("generate_image", &draw(json!({"use_attached": true}))));
        block_on(tools.run("generate_image", &draw(json!({"use_attached": true, "with_me": true}))));
        let refs: Vec<_> = spawner.0.lock().unwrap().iter().map(|j| match j { Job::Image { refs, .. } => refs.clone(), _ => vec![] }).collect();
        assert_eq!(refs, [vec![], sent.clone(), sent.clone()], "用户给了图就只用用户的");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn schedule_tools_work_per_role_and_calendar_writes_ask() {
        let (d, mut cfg, images) = setup("schedule-tools");
        let asked = user(Decision::Deny);
        let tools = Tools::new(&cfg, &images, &asked, &d).for_role("2b");
        let run = |name: &str, args: Value| block_on(tools.run(name, &args.to_string()));
        assert!(run("schedule_add", json!({"when": "2099-01-01 09:00", "text": "提醒开会", "repeat": "daily"})).text.contains("Scheduled as #1"));
        assert!(run("schedule_add", json!({"when": "明天"  , "text": "x"})).text.contains("not a valid time"));
        assert!(run("schedule_list", json!({})).text.contains("#1 2099-01-01 09:00") && asked.1.lock().unwrap().is_empty(), "定时任务不用确认");
        assert!(run("schedule_cancel", json!({"id": 1})).ok && run("schedule_list", json!({})).text.contains("Nothing is scheduled"));
        // 往日历和提醒事项里加东西要先问，卡片上是真实的参数；拒绝了就不执行
        let out = run("calendar_add", json!({"title": "周会", "start": "2099-01-01 10:00", "end": "2099-01-01 11:00"}));
        assert!(out.declined);
        assert!(run("todo_add", json!({"title": "续域名"})).declined);
        let cards = asked.1.lock().unwrap().clone();
        assert_eq!((cards[0].title.as_str(), cards[0].lines[0].1.as_str(), cards[1].lines[1].1.as_str()), ("加到日历", "周会", "没有设"));
        // 关掉日历、不配飞书：这些工具就不存在
        cfg.agent.calendar = false;
        let tools = Tools::new(&cfg, &images, &asked, &d);
        assert!(tools.specs().iter().all(|s| !s.name.starts_with("calendar") && !s.name.starts_with("todo") && !s.name.starts_with("feishu")));
        cfg.agent.feishu_cli = "/no/such/lark-cli".into();
        let tools = Tools::new(&cfg, &images, &asked, &d);
        assert!(tools.abilities().contains("read the user's Feishu chats"));
        assert!(block_on(tools.run("feishu_search", r#"{"query":"x"}"#)).text.contains("could not run the Feishu command line tool"));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn lazy_tools_load_groups_on_demand() {
        use crate::mcp;
        let (d, mut cfg, images) = setup("lazy");
        cfg.mcp = vec![mcp::Server { name: "docs".into(), url: "http://127.0.0.1:9/mcp".into(), ..Default::default() }];
        let catalog = [mcp::Tool { name: "mcp_docs_search".into(), server: "docs".into(), remote: "search".into(), description: "x".into(), schema: json!({"type": "object"}), read_only: true }];
        let names = |t: &Tools<NoApprover>| -> Vec<String> { t.definitions().iter().map(|t| t["function"]["name"].as_str().unwrap().to_string()).collect() };
        let tools = Tools::new(&cfg, &images, &NoApprover, &d).with_mcp(&catalog).lazy(&[]);
        // 开头：核心工具 + load_tools，分组里的都不给
        let first = names(&tools);
        assert!(first.contains(&"memory_write".into()) && first.contains(&"generate_image".into()) && first.contains(&"load_tools".into()), "{first:?}");
        assert!(!first.contains(&"read_file".into()) && !first.contains(&"mcp_docs_search".into()) && !first.contains(&"plan".into()), "{first:?}");
        // 加载之后出现；全加载完就不再给 load_tools
        assert!(block_on(tools.run("load_tools", r#"{"groups":"files, mcp"}"#)).text.contains("read_file"));
        let after = names(&tools);
        assert!(after.contains(&"read_file".into()) && after.contains(&"mcp_docs_search".into()) && after.contains(&"load_tools".into()));
        assert!(block_on(tools.run("load_tools", r#"{"groups":"nope"}"#)).text.contains("no such group"));
        // 没加载的工具照样能调（按完整的工具表校验）
        assert!(block_on(tools.run("plan", r#"{"steps":"[ ] a"}"#)).ok);
        // 最近用过的分组：工具名和 load_tools 的参数都算
        let rec = |name: &str, args: &str| crate::db::ToolRecord { name: name.into(), args: args.into(), result: String::new(), status: "ok".into(), image: None, confirmed: false };
        assert_eq!(recent_groups(&[rec("read_file", "{}"), rec("load_tools", r#"{"groups":"web,bogus"}"#), rec("memory_write", "{}")]), ["files", "web"]);
        assert!(names(&Tools::new(&cfg, &images, &NoApprover, &d).lazy(&["web".into()])).contains(&"fetch_url".into()));
        // 不懒加载时一次全给，也没有 load_tools
        let all = names(&Tools::new(&cfg, &images, &NoApprover, &d));
        assert!(all.contains(&"read_file".into()) && !all.contains(&"load_tools".into()));
    }

    #[test]
    fn mcp_tools_are_offered_and_ask_unless_read_only() {
        use crate::mcp;
        let (d, mut cfg, images) = setup("mcp");
        cfg.mcp = vec![mcp::Server { name: "docs".into(), url: "http://127.0.0.1:9/mcp".into(), ..Default::default() }];
        let tool = |remote: &str, read_only| mcp::Tool { name: format!("mcp_docs_{remote}"), server: "docs".into(), remote: remote.into(), description: "x".into(), schema: json!({"type": "object"}), read_only };
        let catalog = [tool("search", true), tool("delete", false)];
        let asked = user(Decision::Deny);
        let tools = Tools::new(&cfg, &images, &asked, &d).with_mcp(&catalog);
        let names: Vec<String> = tools.definitions().iter().map(|t| t["function"]["name"].as_str().unwrap().to_string()).collect();
        assert!(names.ends_with(&["mcp_docs_search".to_string(), "mcp_docs_delete".to_string()]) && tools.abilities().contains("connected services: docs"));
        // 没声明只读的先问，卡片上是服务、工具和真实的参数；拒绝了就不调
        let out = block_on(tools.run("mcp_docs_delete", r#"{"id": 7}"#));
        assert!(out.declined);
        let card = asked.1.lock().unwrap()[0].clone();
        assert_eq!((card.title.as_str(), card.risk, card.can_always, card.lines[2].1.as_str()), ("调用外部工具", Risk::Write, true, r#"{"id":7}"#));
        // 只读的不问，直接去调（这里的地址连不上）
        assert!(block_on(tools.run("mcp_docs_search", "{}")).text.contains("could not reach the service") && asked.1.lock().unwrap().len() == 1);
        assert!(block_on(tools.run("mcp_docs_search", "[1]")).text.contains("must be a JSON object"));
        // 读过本机数据之后，只读的也要问
        assert!(block_on(tools.run("memory_write", &json!({"name": "a", "description": "d", "content": "c"}).to_string())).ok);
        assert!(block_on(tools.run("memory_read", r#"{"name":"a"}"#)).ok);
        assert!(block_on(tools.run("mcp_docs_search", "{}")).declined);
        assert_eq!(asked.1.lock().unwrap()[1].risk, Risk::External);
        // 子代理拿不到外面接进来的工具
        let sub = Tools::new(&cfg, &images, &asked, &d).with_mcp(&catalog).read_only();
        assert!(sub.definitions().iter().all(|t| !t["function"]["name"].as_str().unwrap().starts_with("mcp_")));
        assert!(block_on(sub.run("mcp_docs_search", "{}")).text.contains("unknown tool"));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn read_only_shell_inside_allowed_dirs_skips_confirmation() {
        let (d, mut cfg, images) = setup("shell-ro");
        cfg.agent.shell = true;
        let ok = d.join("ok").canonicalize().unwrap();
        std::fs::write(ok.join("a.txt"), "x\n").unwrap();
        std::fs::write(d.join("secret.txt"), "s").unwrap();
        let (ok, out) = (ok.display().to_string(), d.canonicalize().unwrap().display().to_string());
        for (cmd, free) in [
            (format!("cat {ok}/a.txt"), true),
            (format!("ls -la {ok}"), true),
            (format!("grep -rn x {ok} | sort | head -3"), true),
            (format!("git -C {ok} status"), true),
            ("pwd".into(), true),
            (format!(r#"cd {ok} && echo "=== a ===" && cat a.txt 2>/dev/null | head -20"#), true),
            (format!("cd {ok} && ls -la && git log"), true),
            (format!(r#"cd {ok} && find . -maxdepth 2 -iname "readme*" -o -name "*.md" 2>/dev/null | grep -iE "a|b""#), true),
            (format!(r#"cd {ok} && grep -rniE "x|y" . --include=*.txt"#), true),
            (format!(r#"grep -rniE "x|y" {ok} --include=*.txt"#), true),
            (format!("cat {ok}/*.txt"), true),
            ("ls".into(), true),                                    // 家目录本身可以看
            ("ls -la ~/Library".into(), false),                     // 别的应用的数据
            ("cd ~/Library && ls".into(), false),
            ("cat /etc/hosts".into(), false),                       // 家目录之外
            (format!("cat {out}/secret.txt"), false),               // 允许目录之外
            (format!(r#"cat "{out}/secret.txt""#), false),
            (format!("cat {ok}/../secret.txt"), false),
            (format!("cat {ok}/*/../../secret.txt"), false),
            (format!("cd {out} && cat secret.txt"), false),
            (format!("cd {ok}; cat a.txt"), false),
            (format!("cd {ok} && cat ../secret.txt"), false),
            (format!("cat {ok}/a.txt > {ok}/b.txt"), false),
            (format!("cat {ok}/a.txt && rm {ok}/a.txt"), false),
            (format!("cat {ok}/a.txt | sh"), false),
            (format!("cat $(echo {ok}/a.txt)"), false),
            (r#"cat "$HOME/x""#.to_string(), false),
            (format!("find {ok} -delete"), false),
            (format!("sort {ok}/a.txt -o {ok}/a.txt"), false),
            (format!("git -C {ok} push"), false),
            (format!("rm {ok}/a.txt"), false),
            (format!("cat {ok}/a.txt &"), false),
            ("".into(), false),
        ] {
            assert_eq!(shell_read_only(&cfg, &cmd), free, "{cmd}");
        }
        // 完全放手的目录：从里面起跑的命令、写进去的文件都不问
        cfg.agent.trusted_dirs = vec![ok.clone()];
        assert!(shell_in_trusted(&cfg, &format!("cd {ok} && go test ./... > out.log")));
        assert!(!shell_in_trusted(&cfg, &format!("cd {out} && rm secret.txt")));
        assert!(!shell_in_trusted(&cfg, &format!("cd {ok}; rm a.txt")));
        assert!(!shell_in_trusted(&cfg, &format!("rm {ok}/a.txt")));
        let wrote = block_on(Tools::new(&cfg, &images, &NoApprover, &d).run("write_file", &json!({"path": format!("{ok}/new.md"), "content": "hi"}).to_string()));
        assert!(wrote.ok && !wrote.confirmed, "{}", wrote.text);
        assert!(block_on(Tools::new(&cfg, &images, &NoApprover, &d).run("write_file", &json!({"path": format!("{out}/new.md"), "content": "hi"}).to_string())).text.contains("outside"));
        // 免确认的真的不问；没人可问也能跑
        let out = block_on(Tools::new(&cfg, &images, &NoApprover, &d).run("run_shell", &json!({"command": format!("cat {ok}/a.txt")}).to_string()));
        assert_eq!((out.text.as_str(), out.confirmed), ("exit code: 0\nstdout:\nx", false));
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
        assert_eq!((out.text.as_str(), out.confirmed), ("exit code: 3\nstdout:\nhi\nstderr:\noops", true));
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
    fn search_results_are_condensed_and_can_be_turned_off() {
        let text = "Title: Window State | Tauri\nURL: https://v2.tauri.app/plugin/window-state/\nPublished: N/A\nAuthor: N/A\nHighlights:\n## Usage\n\nAll windows will   remember their state.\n\nTitle: 第二条\nURL: https://example.com/b\nHighlights:\n".to_string() + &"长".repeat(900);
        let sse = format!("event: message\ndata: {}\n", json!({"result": {"content": [{"type": "text", "text": text}]}}));
        let got = search_results(&sse).unwrap();
        assert!(got.starts_with("1. Window State | Tauri\n   https://v2.tauri.app/plugin/window-state/\n   ## Usage All windows will remember their state.\n2. 第二条\n   https://example.com/b\n   长长"));
        assert!(got.chars().count() < 700, "摘录有上限");
        assert_eq!(search_results(&json!({"result": {"content": [{"type": "text", "text": ""}]}}).to_string()).unwrap(), "");
        assert!(search_results(r#"{"error":{"message":"rate limited"}}"#).unwrap_err().contains("rate limited"));
        assert!(search_results("<html>").is_err());

        // 搜索地址设成空串：没有这个工具，能力说明也跟着变
        let (d, mut cfg, images) = setup("search");
        cfg.agent.search_url = String::new();
        let tools = Tools::new(&cfg, &images, &NoApprover, &d);
        assert!(tools.specs().iter().all(|s| s.name != "web_search") && tools.abilities().contains("You have no web search"));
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
        let yes = user(Decision::Approve);
        let tools = Tools::new(&cfg, &images, &yes, &d);
        let prompt = "a small black cat with green eyes sitting on a worn wooden windowsill at dusk, tail curled around its paws, rain running down the glass, warm lamp light from inside the room, \
                      blue evening outside, soft focus background, medium shot at eye level, watercolor illustration with fine ink lines. The cat looks out at the street below, ears turned forward, whiskers catching the light; a potted fern and an old brass key sit beside it on the sill, and drops gather at the bottom of the window frame";
        let out = block_on(tools.run("generate_image", &json!({"prompt": prompt, "prompt_zh": "窗台上的黑猫"}).to_string()));
        assert!(!out.ok && out.text.contains("could not generate the image"), "{}", out.text);
        std::fs::remove_dir_all(d).unwrap();
    }
}
