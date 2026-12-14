//! 工具：角色办事时能调用的东西。
//!
//! 一张固定的表，不做插件系统。给模型看的名字、描述和报错都用英文；
//! 报错会原样还给模型，让它自己纠正，所以要写清楚错在哪、该怎么改。

use crate::background::{Job, Spawn};
use crate::config::Config;
use crate::image::{self, Image, ImageRequest, ImageServer};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::oneshot;

mod cards;
mod desktop;
mod drawing;
mod feishu;
mod files;
mod plan;
mod shell;
mod specs;
mod web;

pub use desktop::calendar_day;
use desktop::*;
use drawing::started;
use feishu::*;
pub(crate) use files::expand;
use files::*;
use plan::write_plan;
pub use plan::{clear_plan, open_plan, plan_file};
use shell::*;
use web::*;
pub(crate) use web::{fetch_bytes_public, fetch_url};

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
    /// 只供本轮角色回复参考，不写入工具记录。
    pub(crate) example: Option<&'static str>,
    pub job_id: Option<String>,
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

pub(crate) fn selected_group<'a>(groups: &'a [crate::role::RefGroup], edit: &Value) -> Option<&'a crate::role::RefGroup> {
    let label = edit["ref_group"].as_str()?;
    groups.iter().find(|g| g.label == label)
}

/// 确认卡片：给用户看的，所以是中文。内容由程序从工具的真实参数生成，不是模型写的描述，
/// 这样模型被网页里的文字带偏时，用户能在卡片上看出来。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Card {
    pub ref_groups: Vec<crate::role::RefGroup>,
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
    cards: Mutex<HashMap<u64, (String, Card)>>,
    edits: Mutex<HashMap<u64, Value>>,
    /// 后台卡片按角色登记，清空或删角色时用来把还在等的卡片一并拒绝
    roles: Mutex<HashMap<u64, String>>,
}

impl Pending {
    pub fn register(&self) -> (u64, oneshot::Receiver<Decision>) {
        self.register_for(None)
    }

    /// 登记一条等待用户回应的确认；`role` 给了就按角色记下来，清空或删角色时可批量取消
    pub fn register_for(&self, role: Option<&str>) -> (u64, oneshot::Receiver<Decision>) {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        if let Ok(mut w) = self.waiting.lock() {
            w.insert(id, tx);
        }
        if let (Some(role), Ok(mut r)) = (role, self.roles.lock()) {
            r.insert(id, role.to_string());
        }
        (id, rx)
    }

    pub fn register_card(&self, role: &str, card: Card) -> (u64, oneshot::Receiver<Decision>) {
        let (id, rx) = self.register_for(Some(role));
        let mut cards = self.cards.lock().unwrap_or_else(|e| e.into_inner());
        if self.waiting.lock().is_ok_and(|w| w.contains_key(&id)) {
            cards.insert(id, (role.to_owned(), card));
        }
        (id, rx)
    }

    pub fn cards(&self) -> Vec<(u64, String, Card)> {
        self.cards.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(&id, (role, card))| (id, role.clone(), card.clone())).collect()
    }

    pub async fn wait(&self, id: u64, rx: oneshot::Receiver<Decision>, timeout: Duration) -> Decision {
        struct Cleanup<'a>(&'a Pending, u64);
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                self.0.resolve(self.1, Decision::Deny);
            }
        }
        let _cleanup = Cleanup(self, id);
        tokio::time::timeout(timeout, rx).await.ok().and_then(Result::ok).unwrap_or(Decision::Deny)
    }

    /// 等的那一方已经不在了（比如这一轮被停止）就什么都不做。
    /// 带着用户在卡片上改过的内容回应。
    pub fn resolve_with(&self, id: u64, decision: Decision, edit: Option<Value>) {
        let tx = self.waiting.lock().ok().and_then(|mut w| w.remove(&id));
        if let Ok(mut cards) = self.cards.lock() {
            cards.remove(&id);
        }
        if let Ok(mut r) = self.roles.lock() {
            r.remove(&id);
        }
        if let Some(tx) = tx {
            if let (Some(edit), Ok(mut edits)) = (edit, self.edits.lock()) {
                edits.insert(id, edit);
            }
            if tx.send(decision).is_err() {
                self.take_edit(id);
            }
        }
    }

    pub fn take_edit(&self, id: u64) -> Option<Value> {
        self.edits.lock().ok()?.remove(&id)
    }

    pub fn resolve(&self, id: u64, decision: Decision) {
        self.resolve_with(id, decision, None);
    }

    /// 清空对话或删除角色时，把该角色还在等的后台确认一律按拒绝结案，返回被取消的编号列表
    pub fn cancel_role(&self, role: &str) -> Vec<u64> {
        let ids: Vec<u64> = self.roles.lock().map(|r| r.iter().filter(|(_, v)| v.as_str() == role).map(|(&id, _)| id).collect()).unwrap_or_default();
        for &id in &ids {
            self.resolve(id, Decision::Deny);
        }
        ids
    }
}

pub struct Tools<'a, A> {
    pub cfg: &'a Config,
    journal: Option<(&'a Mutex<crate::db::Db>, i64)>,
    pub images: &'a ImageServer,
    pub approver: &'a A,
    /// 数据目录。长期记忆的文件在它下面的 `memory/<角色>/`
    pub home: &'a Path,
    /// 这一轮里读过本机的数据。之后的联网请求要确认，
    /// 否则网页里的一段文字可以诱导模型先读文件、再把内容拼进网址发出去
    read_local: AtomicBool,
    /// 这一轮（或最近几轮）读过网页、外部服务的输出。这些内容可能藏着给模型的指令，
    /// 之后要长期留下东西的操作（记忆、定时任务）先问
    read_web: AtomicBool,
    /// 没人看着的时候（她主动开口、到点的提醒）：「以后不再问」和完全放手的目录都不算数
    unattended: bool,
    pub(crate) local_delegate: bool,
    /// 用户给过的、之前的结果里出现过的网址。读过网页之后只有这些可以直接去，见 `run`
    seen: Mutex<Vec<String>>,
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
    /// 指定画图完成后回挂到哪条历史消息（如「画这一段」或针对某条消息的重试）
    anchor: Option<i64>,
}

/// 懒加载的工具分组：（名字，给模型看的说明）。不在任何组里的是核心工具，一直都给
const GROUPS: [(&str, &str); 8] = [
    ("files", "list, read and write files in the allowed folders; save a document to the library (write_document); open a web page or app (open)"),
    ("web", "search the web and read web pages"),
    ("shell", "run shell commands"),
    ("calendar", "read and add to the user's calendar and Reminders"),
    ("feishu", "read the user's Feishu chats and messages"),
    ("tasks", "multi-step work: a to-do list shown to the user (plan) and a helper that researches on its own (delegate)"),
    ("mcp", "tools from connected services"),
    ("chronicle", "fix or delete an entry in your chronicle (the record of earlier conversations)"),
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
        "chronicle_write" | "chronicle_delete" => "chronicle",
        n if n.starts_with("mcp_") => "mcp",
        _ => return None,
    })
}

/// 一段文字里出现的网址
pub fn urls_in(text: &str) -> Vec<String> {
    text.split(|c: char| c.is_whitespace() || "\"'<>()[]{}`|，。、；：（）「」".contains(c))
        .filter(|w| w.starts_with("http://") || w.starts_with("https://"))
        .map(|w| w.trim_end_matches(['.', ',', ';', ':', '!', '?']).to_string())
        .collect()
}

/// 这些工具调用里有没有读过本机数据、读过网页或外部服务（见 `Tools::tainted`）
pub fn taint<'r>(records: impl IntoIterator<Item = &'r crate::db::ToolRecord>) -> (bool, bool) {
    records.into_iter().filter(|r| r.status == "ok").fold((false, false), |(local, web), r| {
        let n = r.name.as_str();
        (
            local
                || matches!(
                    n,
                    "list_dir"
                        | "read_file"
                        | "run_shell"
                        | "memory_read"
                        | "chronicle_read"
                        | "calendar_events"
                        | "todo_list"
                        | "schedule_list"
                        | "feishu_chats"
                        | "feishu_messages"
                        | "feishu_search"
                        | "delegate"
                ),
            web || matches!(n, "fetch_url" | "web_search" | "delegate") || n.starts_with("mcp_"),
        )
    })
}

/// 最近用过的分组，下一轮预先加载，连着办事不用每轮再 load_tools。包括 load_tools 本身加载过的
pub fn recent_groups<'r>(records: impl IntoIterator<Item = &'r crate::db::ToolRecord>) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for r in records {
        let names: Vec<&str> = if r.name == "load_tools" {
            let args: Value = serde_json::from_str(&r.args).unwrap_or_default();
            args["groups"]
                .as_str()
                .unwrap_or_default()
                .split([',', ' ', '，'])
                .map(str::trim)
                .filter(|g| !g.is_empty())
                .map(|g| GROUPS.iter().find(|(n, _)| *n == g).map_or("", |(n, _)| *n))
                .collect()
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
        Self {
            cfg,
            images,
            approver,
            home,
            journal: None,
            read_local: AtomicBool::new(false),
            read_web: AtomicBool::new(false),
            unattended: false,
            local_delegate: false,
            seen: Mutex::default(),
            role: "",
            background: None,
            sub: false,
            mcp: &[],
            attached: &[],
            loaded: None,
            anchor: None,
        }
    }

    pub fn journal(mut self, db: &'a Mutex<crate::db::Db>, thread: i64) -> Self {
        self.journal = Some((db, thread));
        self
    }

    fn intent(&self, name: &str, args: &Value) -> Result<Option<String>, String> {
        let Some((db, thread)) = self.journal else { return Ok(None) };
        db.lock().map_err(|e| e.to_string())?.record_intent(thread, name, &args.to_string()).map(Some).map_err(|e| e.to_string())
    }

    /// 指定后台画图完成后回挂到哪条历史消息 id
    pub fn with_anchor(mut self, message_id: Option<i64>) -> Self {
        self.anchor = message_id;
        self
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
            "description": format!("{} Groups — {}.", prompt!("tools", "load_tools"), list.join("; ")),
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
        let mut names: Vec<String> =
            self.offered().iter().filter(|s| group_of(s.name).is_some_and(|g| good.contains(&g))).map(|s| s.name.to_string()).collect();
        if good.contains(&"mcp") {
            names.extend(self.mcp.iter().map(|t| t.name.clone()));
        }
        let skipped = if bad.is_empty() { String::new() } else { format!(" Not found: {}.", bad.join(", ")) };
        Output::ok(format!("Loaded: {}. You can call them now.{skipped}", names.join(", ")))
    }

    /// 最近几轮里读过本机数据、网页的话，这一轮从一开始就按读过算：读到的东西还在上下文里
    pub fn tainted(self, local: bool, web: bool) -> Self {
        self.read_local.store(local, Ordering::SeqCst);
        self.read_web.store(web, Ordering::SeqCst);
        self
    }

    /// 用户给过的、最近的结果里出现过的网址（见 `urls_in`）
    pub fn seen_urls(self, urls: Vec<String>) -> Self {
        if let Ok(mut seen) = self.seen.lock() {
            seen.extend(urls);
        }
        self
    }

    fn remember_urls(&self, text: &str) {
        if let Ok(mut seen) = self.seen.lock() {
            seen.extend(urls_in(text));
        }
    }

    /// 这个网址是不是用户给过、之前的结果里出现过的。`keep_fragment` 为真时保留 `#...`（浏览器 `open` 页面的 JS 可读 `location.hash`）
    fn seen(&self, url: &str, keep_fragment: bool) -> bool {
        let norm = |u: &str| {
            let base = if keep_fragment { u } else { u.split('#').next().unwrap_or_default() };
            base.trim_end_matches('/').to_string()
        };
        let url = norm(url.trim());
        self.seen.lock().is_ok_and(|seen| seen.iter().any(|u| norm(u) == url))
    }

    /// 没人看着的时候用：要确认的只能靠这一次的确认方（见 engine 的 `Allow`），
    /// 选过「以后不再问」的工具和完全放手的目录都不再免问
    pub fn unattended(mut self) -> Self {
        self.unattended = true;
        self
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
        let files = if dirs.is_empty() {
            "You cannot read or write any files on the user's Mac.".to_string()
        } else {
            format!("You can read and write files only inside: {directories}.", directories = dirs.join(", "))
        };
        let mut extra = String::from(" The app can save documents in the library and set reminders.");
        if self.cfg.agent.calendar {
            extra.push_str(" You can read and add to the user's calendar and their Reminders app.");
        }
        if !self.cfg.agent.feishu_cli.is_empty() {
            extra.push_str(" You can read the user's Feishu chats and messages, but not send any.");
        }
        let mut services: Vec<&str> = self.mcp.iter().map(|t| t.server.as_str()).collect();
        services.dedup();
        if !services.is_empty() {
            extra.push_str(&format!(
                " You also have tools from these connected services: {services}; their names start with mcp_.",
                services = services.join(", ")
            ));
        }
        let search = if self.cfg.agent.search_url.is_empty() {
            "You have no web search: you can only read a page when you know its address."
        } else {
            "You can search the web and read web pages."
        };
        let shell = if self.cfg.agent.shell {
            "You can run shell commands; ones that change anything are confirmed by the user first."
        } else {
            "You cannot run commands."
        };
        format!("{}\nAvailable capabilities: {files} {shell} {search}{extra}", prompt!("character"))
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
            out.extend(
                self.mcp
                    .iter()
                    .filter(|t| shown(&t.name))
                    .map(|t| json!({"type": "function", "function": {"name": t.name, "description": t.description, "parameters": t.schema}})),
            );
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
        // 读过本机数据或网页之后，往外发的任何外部工具调用都要问（参数里可能带着本机内容或受网页指令诱导）
        let tainted = self.read_local.load(Ordering::SeqCst) || self.read_web.load(Ordering::SeqCst);
        let risk = if tainted {
            Risk::External
        } else if tool.read_only {
            Risk::Read
        } else {
            Risk::Write
        };
        let skip = risk == Risk::Write && !self.unattended && self.cfg.agent.auto_approve.contains(&tool.name);
        if risk != Risk::Read && !skip {
            let shown: String = args.to_string().chars().take(400).collect();
            let mut lines = vec![("服务".to_string(), tool.server.clone()), ("工具".to_string(), tool.remote.clone()), ("参数".to_string(), shown)];
            if risk == Risk::External {
                lines.push(("为什么问".into(), "这一轮里已经读过本机数据或网页，调用外部工具前需要你确认".into()));
            }
            let card = Card {
                tool: tool.name.clone(),
                title: "调用外部工具".into(),
                lines,
                risk,
                can_always: risk == Risk::Write,
                editable: false,
                ref_groups: vec![],
                sizes: vec![],
                size: String::new(),
                resolutions: vec![],
                resolution: String::new(),
            };
            if self.approver.ask(card).await == Decision::Deny {
                return Output { text: prompt!("responses", "Declined").into(), declined: true, ..Default::default() };
            }
        }
        let intent = if tool.read_only {
            None
        } else {
            match self.intent(&tool.name, &args) {
                Ok(id) => id,
                Err(e) => return Output::err(e),
            }
        };
        let mut out = match tokio::time::timeout(Duration::from_secs(90), crate::mcp::call(server, &tool.remote, &args)).await {
            Ok(Ok(text)) => {
                // 外部服务的输出和网页一样，可能藏着给模型的指令
                self.read_web.store(true, Ordering::SeqCst);
                self.remember_urls(&text);
                Output::ok(truncate(text))
            }
            Ok(Err(e)) => Output::err(e),
            Err(_) => Output::err(format!("`{}` timed out.", tool.name)),
        };
        out.job_id = intent;
        out.confirmed = risk != Risk::Read && !skip && !self.unattended;
        out
    }

    /// 实际给出去的工具：子代理只拿只读的那几个。
    fn offered(&self) -> Vec<Spec> {
        let mut specs = self.specs();
        if self.sub {
            specs.retain(|s| matches!(s.name, "list_dir" | "read_file") || (!self.local_delegate && matches!(s.name, "web_search" | "fetch_url")));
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
        let (local, web) = (self.read_local.load(Ordering::SeqCst), self.read_web.load(Ordering::SeqCst));
        let read_only_shell = name == "run_shell" && shell_read_only(self.cfg, s("command"));
        // 完全放手的目录里的命令不问，但放进沙箱跑；读过网页之后或模型说要出沙箱（联网、写别处）就照常问
        let sandboxed = name == "run_shell"
            && !read_only_shell
            && !self.unattended
            && !web
            && !args["outside_sandbox"].as_bool().unwrap_or(false)
            && shell_in_trusted(self.cfg, s("command"));
        let url = match name {
            "fetch_url" => Some((s("url").trim(), false)),
            "open" if is_url(s("target").trim()) => Some((s("target").trim(), true)),
            _ => None,
        };
        // 因为读过什么才要问的：这种卡片不给「以后不再问」，免得点一次这道防线就没了
        let escalated = if (local && (matches!(name, "fetch_url" | "web_search" | "delegate") || url.is_some()))
            // 读过网页之后，网址只能去用户给过的、之前的结果里出现过的（open 还要核对 #fragment）：网页让她自己拼出来的网址里可能带着上下文里的私事。
            // 交给帮手的任务同理（帮手会联网）。搜索词只发给搜索服务，不发给网页的主人，照常
            || (web && (name == "delegate" || url.is_some_and(|(u, keep_frag)| !self.seen(u, keep_frag))))
        {
            Some(Risk::External)
        } else if ((local || web || self.unattended) && matches!(name, "memory_write" | "chronicle_write" | "schedule_add" | "plan"))
            || ((web || self.unattended) && name == "schedule_cancel")
            || (self.unattended && name == "delegate")
        {
            // 读过本机数据、网页（文件、飞书、日历邀请里都可能藏着指令）之后，长期留下来的东西先问：
            // 记忆和任务清单每轮都带，定时任务到点会自己去做。没人看着的时候这些都不做，免得到点的任务再给自己续上
            Some(Risk::Write)
        } else {
            None
        };
        let risk = escalated.unwrap_or(if read_only_shell || sandboxed || (name == "write_file" && !self.unattended && !web && trusted(self.cfg, s("path"))) {
            Risk::Read
        } else {
            spec.risk
        });
        let skip = risk == Risk::Write && escalated.is_none() && !self.unattended && !web && self.cfg.agent.auto_approve.iter().any(|n| n == name);
        // 正常对话且有后台时，画图不在这一轮里阻塞等用户确认：这里仍先跑 card() 校验词数与中文，
        // 通过后把卡片交给后台任务发全局事件等用户点。主动开口（unattended）不走这里，继续走 Allow 直接画
        if name == "generate_image" && self.unattended && !self.cfg.image.local_only() {
            return Output::err("无人值守时只允许本机生图");
        }
        let deferred_image = name == "generate_image" && self.background.is_some() && !self.unattended;
        let mut deferred_card = None;
        let mut groups = vec![];
        if risk != Risk::Read && !skip {
            // 生成卡片时会把参数解析一遍，不合法的在这里就报错，不拿去打扰用户
            let mut card = match self.card(name, &args, risk) {
                Ok(card) => card,
                Err(e) => return Output::err(e),
            };
            if escalated.is_some() {
                card.can_always = false;
            }
            groups = card.ref_groups.clone();
            if deferred_image {
                deferred_card = Some(card);
            } else if self.approver.ask(card).await == Decision::Deny {
                return Output { text: prompt!("responses", "Declined").into(), declined: true, ..Default::default() };
            }
        }

        let intent = if matches!(
            name,
            "write_file"
                | "write_document"
                | "open"
                | "memory_write"
                | "chronicle_write"
                | "chronicle_delete"
                | "plan"
                | "schedule_add"
                | "schedule_cancel"
                | "calendar_add"
                | "todo_add"
        ) || (name == "run_shell" && !read_only_shell)
        {
            match self.intent(name, &args) {
                Ok(id) => id,
                Err(e) => return Output::err(e),
            }
        } else {
            None
        };
        let work = async {
            match name {
                "skill" => crate::skill::read(self.home, s("name")),
                "plan" => write_plan(self.home, self.role, s("steps")),
                "delegate" => match self.background.filter(|_| args["background"].as_bool().unwrap_or(true)) {
                    Some(spawner) => {
                        let job_id = uuid::Uuid::new_v4().to_string();
                        spawner.spawn(Job::Task { local_only: self.local_delegate, task: s("task").into(), job_id: job_id.clone() });
                        return started(job_id, false);
                    }
                    // 当场做：子代理里又会用到这里的工具，是递归的，所以把它装箱
                    None => {
                        let work: std::pin::Pin<Box<dyn Future<Output = crate::Result<String>> + Send + '_>> =
                            Box::pin(crate::subagent::run(self.cfg, self.images, self.home, s("task"), self.local_delegate));
                        work.await.map_err(|e| e.to_string())
                    }
                },
                "write_document" => crate::library::save_document(self.home, self.role, s("name"), s("content")),
                "memory_read" => crate::memory::read(&crate::memory::dir(self.home, self.role), s("name")),
                "memory_write" => crate::memory::propose(&crate::memory::dir(self.home, self.role), s("name"), s("description"), s("content")).map(|saved| {
                    if saved {
                        "Saved to memory.".into()
                    } else {
                        "Original memory unchanged. Identical content is ignored and changes require user review in settings.".into()
                    }
                }),
                "chronicle_read" => crate::chronicle::search(&crate::chronicle::dir(self.home, self.role), s("id"), s("date"), s("query")),
                "chronicle_write" => crate::chronicle::update(&crate::chronicle::dir(self.home, self.role), s("id"), Some(s("title")), s("content")),
                "chronicle_delete" => crate::chronicle::delete(&crate::chronicle::dir(self.home, self.role), s("id")),
                "list_dir" => list_dir(self.cfg, s("path")),
                "read_file" => read_file(self.cfg, s("path")),
                "write_file" => write_file(self.cfg, s("path"), s("content")),
                "open" => open(s("target")).await,
                // 不用问的命令都在沙箱里跑：只读的只能写临时目录，完全放手目录里的能写那些目录；都不能联网
                "run_shell" if read_only_shell => run_shell_sandboxed(self.cfg, s("command"), false).await,
                "run_shell" if sandboxed => run_shell_sandboxed(self.cfg, s("command"), true).await,
                "run_shell" => run_shell(s("command")).await,
                "fetch_url" => fetch_url(s("url")).await,
                "web_search" => web_search(&self.cfg.agent.search_url, &self.cfg.agent.search_key, s("query")).await,
                "schedule_add" => crate::schedule::add(self.home, self.role, s("when"), s("repeat"), s("text"), unix_now()),
                "schedule_list" => Ok(crate::schedule::describe(self.home, self.role)),
                "schedule_cancel" => crate::schedule::cancel(self.home, Some(self.role), args["id"].as_u64().unwrap_or(0)),
                "calendar_events" => calendar(self.home, &["events", s("from"), s("to")]).await,
                "calendar_add" => calendar(self.home, &["add-event", s("title"), s("start"), s("end")]).await,
                "todo_list" => calendar(self.home, &["todos"]).await,
                "todo_add" => {
                    calendar(self.home, &if s("due").is_empty() { vec!["add-todo", s("title")] } else { vec!["add-todo", s("title"), s("due")] }).await
                }
                "feishu_chats" => {
                    let query = s("query");
                    let args: Vec<&str> = if query.is_empty() {
                        vec!["im", "+chat-list", "--types=p2p,group", "--sort", "active_time", "--page-size", "30"]
                    } else {
                        vec!["im", "+chat-search", "--query", query]
                    };
                    feishu(&self.cfg.agent.feishu_cli, &args, FEISHU_CHATS, "No chats found.").await
                }
                "feishu_messages" => {
                    feishu(
                        &self.cfg.agent.feishu_cli,
                        &["im", "+chat-messages-list", "--chat-id", s("chat_id"), "--page-size", "20", "--no-reactions"],
                        FEISHU_MESSAGES,
                        "No messages in this chat.",
                    )
                    .await
                }
                "feishu_search" => {
                    feishu(&self.cfg.agent.feishu_cli, &["im", "+messages-search", "--query", s("query"), "--no-reactions"], FEISHU_FOUND, "No messages match.")
                        .await
                }
                "generate_image" => {
                    let orig = s("prompt");
                    let mut refs = self.sent_refs(&args);
                    refs.truncate(4);
                    if let Some(group) = groups.first() {
                        refs = group.paths.clone();
                    }
                    if let Some(card) = deferred_card {
                        // 后台确认：这一轮尚未确认，confirmed 为 false；真正确认后的记录在后台完成时标 true
                        return self.generate_image(orig, s("prompt_zh"), &self.cfg.image.size, None, refs, Some(card)).await;
                    }
                    // 同步画图或主动开口：用户在卡片上改过提示词、换过规格就按改过的来；英文改过了，中文就对不上了，不再留
                    let edit = self.approver.edited().unwrap_or_default();
                    if !self.unattended {
                        if let Some(group) = selected_group(&groups, &edit) {
                            refs = group.paths.clone();
                        }
                    }
                    let prompt = edit["prompt"].as_str().map(str::trim).filter(|p| !p.is_empty()).unwrap_or(orig).to_string();
                    let zh = if prompt == orig { s("prompt_zh") } else { "" };
                    let size = edit["size"].as_str().filter(|z| image::known_size(z)).unwrap_or(&self.cfg.image.size);
                    let resolution = edit["resolution"].as_str().filter(|r| image::RESOLUTIONS.contains(r)).map(String::from);
                    return self.generate_image(&prompt, zh, size, resolution, refs, None).await;
                }
                _ => unreachable!("specs 里有的名字这里都要有"),
            }
            .map_or_else(Output::err, Output::ok)
        };
        let mut out = match tokio::time::timeout(spec.timeout, work).await {
            Ok(out) => out,
            Err(_) => Output::err(format!("`{name}` timed out after {} seconds.", spec.timeout.as_secs())),
        };
        if intent.is_some() {
            out.job_id = intent;
        }
        // 记忆、完整记录、帮手（能读本机文件）都可能带出用户的私事，读过它们都算读过本机数据
        if out.ok
            && matches!(
                name,
                "list_dir"
                    | "read_file"
                    | "run_shell"
                    | "memory_read"
                    | "chronicle_read"
                    | "calendar_events"
                    | "todo_list"
                    | "schedule_list"
                    | "feishu_chats"
                    | "feishu_messages"
                    | "feishu_search"
                    | "delegate"
            )
        {
            self.read_local.store(true, Ordering::SeqCst);
        }
        if out.ok && matches!(name, "fetch_url" | "web_search" | "delegate") {
            self.read_web.store(true, Ordering::SeqCst);
            // 结果里的网址之后可以直接去（搜到的、页面上链接的）；帮手可能读过本机文件，不把它的输出自动放进白名单
            if name != "delegate" {
                self.remember_urls(&out.text);
            }
        }
        // 技能的说明要完整给到模型，不受输出长度的限制
        if name != "skill" {
            out.text = truncate(out.text);
        }
        // 后台延迟确认的画图本轮还没经过用户确认，unattended 也没经过用户确认
        out.confirmed = risk != Risk::Read && !skip && !deferred_image && !self.unattended;
        out
    }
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
mod tests;
