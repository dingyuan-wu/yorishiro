//! Tauri 外壳：只把前端的调用转给 yorishiro-core，不放业务逻辑。

use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use tauri::ipc::{Channel, Response};
use tauri::{AppHandle, Emitter, Manager, RunEvent, State, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_window_state::StateFlags;
use yorishiro_core::agent;
use yorishiro_core::background::{Job, Spawn};
use yorishiro_core::config::{Config, Patch};
use yorishiro_core::db::Message;
use yorishiro_core::engine::{ContextUsage, Engine, Event, Maintenance, Ticker, Tidy};
use yorishiro_core::image::{self, Image, ImageRequest, Status};
use yorishiro_core::role::Role;
use yorishiro_core::tool::{Approver, Card, Decision, Pending};
use yorishiro_core::{chronicle, config, library, life, llm, mcp, memory, profile, role, schedule, skill};

/// 内核的运行时，加上只和界面有关的几样。字段和方法大多在 `Engine` 上，借 Deref 直接用
struct App {
    engine: Engine,
    _instance: std::fs::File,
    /// 多开的对话窗口的编号
    windows: AtomicU64,
    /// 等用户在确认卡片上回应的工具调用
    pending: Pending,
    /// 后台任务的编号
    jobs: AtomicU64,
    recovering: Mutex<Vec<Background>>,
    job_cancels: Mutex<std::collections::HashMap<u64, std::sync::Arc<agent::Cancel>>>,
}

impl std::ops::Deref for App {
    type Target = Engine;
    fn deref(&self) -> &Engine {
        &self.engine
    }
}

#[derive(Clone, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum StreamEvent {
    Warning {
        text: String,
    },
    Delta {
        text: String,
    },
    /// 思考过程的一段
    Thinking {
        text: String,
    },
    /// 工具调用的进度。status：start / ok / error / cancelled
    Tool {
        name: String,
        status: String,
        args: Option<String>,
    },
    /// 工具产出的图片（PNG 的 base64），生成完立刻显示
    Image {
        b64: String,
    },
    /// 有后果的操作，等用户确认。用 resolve_confirm 带着 id 回应
    Confirm {
        id: u64,
        card: Card,
    },
    /// 办事模型拒绝/未调用任何工具导致任务未执行，暴露给界面让用户决策和重试
    #[serde(rename = "task_failed")]
    TaskFailed {
        task: agent::FailedTask,
    },
    Done {
        message: Message,
    },
}

fn emit_agent_event(on_event: &Channel<StreamEvent>, event: agent::Event) {
    let _ = match event {
        agent::Event::Delta(t) => on_event.send(StreamEvent::Delta { text: t.into() }),
        agent::Event::Thinking(t) => on_event.send(StreamEvent::Thinking { text: t.into() }),
        agent::Event::ToolStart { name, .. } => on_event.send(StreamEvent::Tool { name: name.into(), status: "start".into(), args: None }),
        agent::Event::ToolEnd { record, image } => {
            if let Some(image) = image {
                let _ = on_event.send(StreamEvent::Image { b64: image.b64.clone() });
            }
            // 任务清单更新了：把参数也带上，界面直接显示
            let args = (record.name == "plan" && record.status == "ok").then(|| record.args.clone());
            on_event.send(StreamEvent::Tool { name: record.name.clone(), status: record.status.clone(), args })
        }
        agent::Event::TaskFailed(task) => on_event.send(StreamEvent::TaskFailed { task: task.clone() }),
    };
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[tauri::command]
fn list_roles(app: State<App>) -> Result<Vec<Role>, String> {
    role::list(&app.dir).map_err(err)
}

#[tauri::command]
fn create_role(app: State<App>, slug: String, files: Vec<(String, String)>, restore: Option<bool>) -> Result<(), String> {
    app.create_role(&slug, &files, restore.unwrap_or(false))
}

#[tauri::command]
fn delete_role(handle: AppHandle, app: State<App>, slug: String) -> Result<(), String> {
    app.delete_role(&slug)?;
    for id in app.pending.cancel_role(&slug) {
        let _ = handle.emit("confirm_resolved", id);
    }
    Ok(())
}

#[tauri::command]
fn role_files(app: State<App>, slug: String) -> Result<Vec<String>, String> {
    role::files(&app.dir, &slug).map_err(err)
}

/// 返回原始字节（前端拿到的是 ArrayBuffer），文本和图片都走这一个命令
#[tauri::command]
fn read_role_file(app: State<App>, slug: String, path: String) -> Result<Response, String> {
    role::read_file(&app.dir, &slug, &path).map(Response::new).map_err(err)
}

#[tauri::command]
fn save_role_files(app: State<App>, slug: String, files: Vec<(String, String)>) -> Result<(), String> {
    role::save_files(&app.dir, &slug, &files).map_err(err)
}

#[tauri::command]
fn list_skills(app: State<App>) -> Vec<skill::Skill> {
    skill::list(&app.dir)
}

#[tauri::command]
fn get_config(app: State<App>) -> Result<Config, String> {
    config::load(&app.dir).map_err(err)
}

#[tauri::command]
fn save_config(app: State<App>, patch: Patch) -> Result<Config, String> {
    config::save(&app.dir, &patch).map_err(err)
}

/// 用设置页里还没保存的值测试，所以三个值由前端传
#[tauri::command]
async fn test_connection(app: State<'_, App>, base_url: String, model: String, api_key: String) -> Result<(), String> {
    let current = config::load(&app.dir).map_err(err)?;
    config::check_key(&current, &base_url, &api_key).map_err(err)?;
    let cfg = Config { base_url, model, api_key, ..current };
    llm::ping(&cfg).await.map_err(err)
}

#[tauri::command]
fn set_in_context(app: State<App>, id: i64, on: bool) -> Result<(), String> {
    app.db.lock().map_err(err)?.set_in_context(id, on).map_err(err)
}

/// 把确认卡片发给界面，等用户点按钮。
struct Ask<'a> {
    role: &'a str,
    handle: &'a AppHandle,
    /// 用户在最近一张卡片上改过的内容
    edit: Mutex<Option<serde_json::Value>>,
    pending: &'a Pending,
    channel: &'a Channel<StreamEvent>,
    dir: &'a Path,
}

const CONFIRM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

struct CloseCard<'a>(&'a AppHandle, u64, &'a Pending);
impl Drop for CloseCard<'_> {
    fn drop(&mut self) {
        self.2.resolve(self.1, Decision::Deny);
        self.2.take_edit(self.1);
        let _ = self.0.emit("confirm_resolved", self.1);
    }
}

#[tauri::command]
fn pending_cards(app: State<App>) -> Vec<ConfirmEvent> {
    app.pending.cards().into_iter().map(|(id, role, card)| ConfirmEvent { id, role, card }).collect()
}

impl Approver for Ask<'_> {
    async fn ask(&self, card: Card) -> Decision {
        let (id, answer) = self.pending.register_card(self.role, card.clone());
        let _close = CloseCard(self.handle, id, self.pending);
        let (tool, can_always) = (card.tool.clone(), card.can_always);
        if self.channel.send(StreamEvent::Confirm { id, card }).is_err() {
            return Decision::Deny;
        }
        // 这一轮被停止时这里直接被丢弃；发送端没了也按拒绝算
        let decision = self.pending.wait(id, answer, CONFIRM_TIMEOUT).await;
        if let Ok(mut edit) = self.edit.lock() {
            *edit = self.pending.take_edit(id);
        }
        if decision == Decision::Always && can_always {
            if let Err(error) = config::approve_tool(self.dir, &tool) {
                let _ = self.channel.send(StreamEvent::Warning { text: format!("仅本次允许，无法保存自动批准设置：{error}") });
            }
        }
        decision
    }

    fn edited(&self) -> Option<serde_json::Value> {
        self.edit.lock().ok().and_then(|mut e| e.take())
    }
}

/// 猜的用户下一句，作为全局事件 `suggested` 发给界面
#[derive(Clone, Serialize)]
struct Suggested {
    role: String,
    /// 接在哪条回复后面。界面上最新的回复不是它时，这条提示已经过时了
    after: i64,
    text: String,
}

/// 回复之后判断出的情绪，作为全局事件 `judged` 发给界面
#[derive(Clone, Serialize)]
struct Judged {
    excluded: bool,
    /// 哪条回复
    id: i64,
    /// calm / pleased / annoyed
    mood: String,
}

#[tauri::command]
fn set_avatar(app: State<App>, slug: String, file: String, png: Vec<u8>) -> Result<(), String> {
    role::set_avatar(&app.dir, &slug, &file, &png).map_err(err)
}

#[tauri::command]
fn resolve_confirm(handle: AppHandle, app: State<App>, id: u64, decision: Decision, edit: Option<serde_json::Value>) {
    app.pending.resolve_with(id, decision, edit);
    let _ = handle.emit("confirm_resolved", id);
}

/// 停止界面编号是 `key` 的那一轮，排着队的也停。没有就什么都不做
#[tauri::command]
fn cancel(app: State<App>, key: String) {
    app.engine.cancel(&key);
}

/// 重置和一个角色的对话，见 `Engine::reset_role`。返回删了几条消息
#[tauri::command]
fn reset_role(handle: AppHandle, app: State<App>, role: String, memory: bool) -> Result<usize, String> {
    let n = app.reset_role(&role, memory)?;
    for id in app.pending.cancel_role(&role) {
        let _ = handle.emit("confirm_resolved", id);
    }
    Ok(n)
}

/// 再开一个对话窗口，打开就是指定的角色。每个窗口各聊各的
#[tauri::command]
async fn new_window(handle: AppHandle, role: String) -> Result<(), String> {
    // 角色名只会是目录名；挡掉能改写地址的字符
    if !role.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err("角色目录名不对".into());
    }
    let n = handle.state::<App>().windows.fetch_add(1, Ordering::SeqCst) + 1;
    WebviewWindowBuilder::new(&handle, format!("chat-{n}"), WebviewUrl::App(format!("index.html?role={role}").into()))
        .title("Yorishiro")
        .inner_size(960.0, 680.0)
        .min_inner_size(640.0, 420.0)
        .build()
        .map(drop)
        .map_err(err)
}

/// 读工具产出的图片，给历史消息显示用。只能读数据目录下 images/ 里的常规文件，限制单文件大小防 OOM。
#[tauri::command]
async fn tool_image(app: State<'_, App>, path: String) -> Result<Response, String> {
    let root = app.dir.join("images").canonicalize().map_err(err)?;
    let real = PathBuf::from(&path).canonicalize().map_err(err)?;
    if !real.starts_with(&root) {
        return Err(format!("不允许读取 {path}"));
    }
    let meta = std::fs::metadata(&real).map_err(err)?;
    if !meta.is_file() || meta.len() > 50 * 1024 * 1024 {
        return Err("图片不存在或体积过大".into());
    }
    tauri::async_runtime::spawn_blocking(move || std::fs::read(real)).await.map_err(err)?.map(Response::new).map_err(err)
}

fn library_of(app: &App, role: &str) -> Result<Vec<library::Item>, String> {
    let db = app.db.lock().map_err(err)?;
    let thread = db.main_thread(role).map_err(err)?;
    Ok(library::items(&db.tool_calls(thread).map_err(err)?, &db.uploads(thread).map_err(err)?, &app.dir, role))
}

/// 界面传来的角色目录名只能是字母、数字、- 和 _：它会拼进数据目录下的路径，`../` 就出去了
fn slug(role: &str) -> Result<&str, String> {
    if !role.is_empty() && role.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        Ok(role)
    } else {
        Err("角色目录名不对".into())
    }
}

/// 这个角色的对话里产出和用到的东西：画的图、写的文件、看过的网页
#[tauri::command]
fn library(app: State<App>, role: String) -> Result<Vec<library::Item>, String> {
    library_of(&app, slug(&role)?)
}

#[tauri::command]
fn open_chat_link(target: String) -> Result<(), String> {
    let url = tauri::Url::parse(&target).map_err(err)?;
    if !matches!(url.scheme(), "https" | "http") || !url.has_host() || !url.username().is_empty() || url.password().is_some() {
        return Err("仅支持不含登录信息的 HTTP 或 HTTPS 链接".into());
    }
    spawn_and_reap("/usr/bin/open", vec!["--".into(), url.to_string()]);
    Ok(())
}

/// 用系统默认的方式打开资料库里的一项。只认资料库里有的，界面传别的路径进来打不开
#[tauri::command]
fn open_library_item(app: State<App>, role: String, target: String) -> Result<(), String> {
    let Some(item) = library_of(&app, slug(&role)?)?.into_iter().find(|i| i.target == target) else {
        return Err(format!("资料库里没有 {target}"));
    };
    let mut args: Vec<String> = vec![];
    if item.kind == "page" {
        let url = target.trim();
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err("网址格式不正确".into());
        }
        args.push("--".into());
        args.push(url.into());
    } else {
        let path = Path::new(&target);
        if !path.exists() {
            return Err("这个文件已经不在原来的位置了".into());
        }
        // 先解析符号链接再判断扩展名，防符号链接伪装成 .txt 指向 .command / .html 绕过 -R 防护
        let real = path.canonicalize().map_err(err)?;
        // 常见的文档、图片直接打开；别的只在访达里选中，由用户自己决定：.command、.terminal 点开就会执行，
        // 她存的 .html、.svg 会交给浏览器跑里面的脚本（内容可能是网页让她写的）
        const OPEN: [&str; 20] = [
            "md", "markdown", "txt", "csv", "tsv", "json", "yaml", "yml", "xml", "css", "log", "tex", "rtf", "pdf", "png", "jpg", "jpeg", "gif", "webp", "heic",
        ];
        let ext = real.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        if !OPEN.contains(&ext.as_str()) {
            args.push("-R".into());
        }
        args.push("--".into());
        args.push(real.display().to_string());
    }
    spawn_and_reap("/usr/bin/open", args);
    Ok(())
}

/// 在访达里打开数据目录，或者它下面的某一个子目录。
#[tauri::command]
fn open_data_dir(app: State<App>, sub: Option<String>, role: Option<String>) -> Result<(), String> {
    let mut dir = match sub.as_deref() {
        None => app.dir.clone(),
        Some(sub @ ("memory" | "skills" | "images" | "roles")) => app.dir.join(sub),
        Some(other) => return Err(format!("不认识的目录 {other}")),
    };
    // 记忆每个角色各一份：给了角色就直接打开她那一份
    if let (Some("memory"), Some(r)) = (sub.as_deref(), role.as_deref()) {
        dir = dir.join(slug(r)?);
    }
    std::fs::create_dir_all(&dir).map_err(err)?;
    // ponytail: 只支持 macOS；要跨平台时换 tauri-plugin-opener
    spawn_and_reap("/usr/bin/open", vec!["--".into(), dir.display().to_string()]);
    Ok(())
}

/// 拉起短命系统命令并在后台线程回收，避免留下僵尸进程
fn spawn_and_reap(program: &'static str, args: Vec<String>) {
    tauri::async_runtime::spawn_blocking(move || {
        let _ = std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    });
}

/// 旧版只记主窗口宽高的文件（逻辑像素，空格隔开）。现在由 window-state 插件记，第一次启动时搬过去就删
const WINDOW_FILE: &str = "window";

/// 一个目录或文件占多少字节、里面有多少个文件。跳过符号链接，防循环符号链接导致栈溢出。
fn usage(path: &Path) -> (u64, u64) {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return (0, 0) };
    if meta.file_type().is_symlink() {
        return (0, 0);
    }
    if meta.is_file() {
        return (meta.len(), 1);
    }
    if !meta.is_dir() {
        return (0, 0);
    }
    match std::fs::read_dir(path) {
        Ok(entries) => entries
            .filter_map(|e| e.ok())
            .filter(|e| !e.file_type().is_ok_and(|ft| ft.is_symlink()))
            .map(|e| usage(&e.path()))
            .fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1)),
        Err(_) => (0, 0),
    }
}

/// 设置的数据页第一层：数据目录里有什么、各占多少，和每个角色一张卡
#[derive(Serialize)]
struct Overview {
    dir: String,
    /// （名字，字节数，文件数），按界面显示的顺序
    parts: Vec<(&'static str, u64, u64)>,
    messages: i64,
    roles: Vec<RoleStat>,
    skills: Vec<skill::Skill>,
}

/// 数据页上一个角色的卡片
#[derive(Serialize)]
struct RoleStat {
    slug: String,
    name: String,
    messages: usize,
    /// 其中已经整理过的（进了摘要和完整记录）
    summarized: usize,
    memories: usize,
    mood: String,
}

#[tauri::command]
async fn data_overview(app: State<'_, App>) -> Result<Overview, String> {
    let dir = app.dir.clone();
    let parts = tauri::async_runtime::spawn_blocking(move || {
        let named = [("对话", "yorishiro.db"), ("图片", "images"), ("角色", "roles"), ("记忆", "memory"), ("技能", "skills")];
        let mut parts: Vec<_> = named
            .iter()
            .map(|(name, sub)| {
                let (bytes, files) = usage(&dir.join(sub));
                (*name, bytes, files)
            })
            .collect();
        let (total, files) = usage(&dir);
        let (known, known_files) = parts.iter().fold((0, 0), |a, p| (a.0 + p.1, a.1 + p.2));
        parts.push(("其他", total.saturating_sub(known), files.saturating_sub(known_files)));
        parts
    })
    .await
    .map_err(err)?;
    let d = &app.dir;
    let db = app.db.lock().map_err(err)?;
    let mut roles = vec![];
    for r in role::list(d).map_err(err)? {
        let thread = db.main_thread(&r.slug).map_err(err)?;
        let (messages, summarized) = db.thread_counts(thread, 0, db.digested(thread).map_err(err)?).map_err(err)?;
        roles.push(RoleStat {
            messages,
            summarized,
            memories: memory::list(&memory::dir(d, &r.slug)).len(),
            mood: life::state(d, &r.slug).mood,
            slug: r.slug,
            name: r.name,
        });
    }
    Ok(Overview { dir: d.display().to_string(), parts, messages: db.message_count().map_err(err)?, roles, skills: skill::list(d) })
}

/// 数据页点进一个角色看到的：摘要、完整记录、她的日子和状态、长期记忆
#[derive(Serialize)]
struct RoleData {
    /// 带给模型的摘要
    summary: String,
    /// 整理过多少条消息
    summarized: usize,
    /// 完整记录，新的在前
    chronicle: Vec<chronicle::Entry>,
    /// 心情、惦记的事、要记得的日子
    state: life::State,
    /// 最近写过的一天：（日期，内容）
    day: Option<(String, String)>,
    memories: Vec<memory::Entry>,
}

#[tauri::command]
fn edit_memory(app: State<App>, role: String, previous: memory::Entry, content: Option<String>, delete: bool, expires: String) -> Result<(), String> {
    let role = slug(&role)?;
    if app.busy(role) {
        return Err("角色正忙，请稍后再试".into());
    }
    if delete != content.is_none() {
        return Err("请明确选择保存或删除".into());
    }
    memory::edit(&memory::dir(&app.dir, role), &previous, content.as_deref(), &expires)
}

#[tauri::command]
fn role_data(app: State<App>, role: String) -> Result<RoleData, String> {
    let (d, r) = (&app.dir, slug(&role)?);
    let db = app.db.lock().map_err(err)?;
    let thread = db.main_thread(r).map_err(err)?;
    let summary = db.summary(thread).map_err(err)?.unwrap_or_default().1;
    let digested = db.digested(thread).map_err(err)?;
    let mut entries = chronicle::list(&chronicle::dir(d, r));
    entries.reverse();
    Ok(RoleData {
        summary,
        summarized: db.thread_counts(thread, 0, digested).map_err(err)?.1,
        chronicle: entries,
        state: life::state(d, r),
        day: life::latest_day(d, r),
        memories: memory::list(&memory::dir(d, r)),
    })
}

/// 改完整记录里的一段（数据页上用户自己改）
#[tauri::command]
fn chronicle_save(app: State<App>, role: String, id: String, title: String, content: String) -> Result<(), String> {
    chronicle::update(&chronicle::dir(&app.dir, slug(&role)?), &id, Some(&title), &content).map(drop)
}

#[tauri::command]
fn chronicle_delete(app: State<App>, role: String, id: String) -> Result<(), String> {
    chronicle::delete(&chronicle::dir(&app.dir, slug(&role)?), &id).map(drop)
}

/// 手动压缩：除了最近几条，之前的对话先整理好，之后不再带原文（靠摘要和完整记录）。返回压了多少条
#[tauri::command]
async fn compact(app: State<'_, App>, role: String) -> Result<usize, String> {
    app.engine.compact(&role).await
}

#[tauri::command]
fn maintenance(app: State<App>, role: String) -> Option<Maintenance> {
    app.engine.maintenance(&role)
}

/// 下一次发给模型的上下文由哪几部分组成、各有多大
#[tauri::command]
fn context_usage(app: State<App>, role: String) -> Result<ContextUsage, String> {
    app.engine.context_usage(&role)
}

/// 会话列表里一个角色的预览：最后一条消息
#[derive(Serialize)]
struct Preview {
    role: String,
    sender: String,
    /// 截到 80 个字
    content: String,
    created_at: i64,
}

/// 每个角色的最后一条消息。还没说过话的角色不在里面。
#[tauri::command]
fn previews(app: State<App>) -> Result<Vec<Preview>, String> {
    let db = app.db.lock().map_err(err)?;
    let mut out = vec![];
    for role in role::list(&app.dir).map_err(err)? {
        let thread = db.main_thread(&role.slug).map_err(err)?;
        if let Some((sender, content, created_at)) = db.last_message(thread).map_err(err)? {
            out.push(Preview { role: role.slug, sender, content: content.chars().take(80).collect(), created_at });
        }
    }
    Ok(out)
}

/// 用户写的关于自己的档案（数据目录的 user.md），所有角色共用
#[tauri::command]
fn local_rules(app: State<App>) -> Result<String, String> {
    profile::read_rules(&app.dir).map_err(err)
}

#[tauri::command]
fn save_local_rules(app: State<App>, previous: String, text: String) -> Result<(), String> {
    profile::save_rules(&app.dir, &previous, &text).map_err(err)
}

#[tauri::command]
fn user_profile(app: State<App>) -> String {
    profile::load(&app.dir)
}

#[tauri::command]
fn save_user_profile(app: State<App>, text: String) -> Result<(), String> {
    profile::save(&app.dir, &text).map_err(err)
}

#[tauri::command]
fn history(app: State<App>, role: String, before: Option<i64>, query: Option<String>, limit: Option<u16>) -> Result<Vec<Message>, String> {
    let db = app.db.lock().map_err(err)?;
    let thread = db.main_thread(&role).map_err(err)?;
    db.history_page(thread, before, query.as_deref().unwrap_or("").trim(), limit.unwrap_or(100).clamp(1, 101).into()).map_err(err)
}

/// 后台任务的状态，作为全局事件 `background` 发给界面
#[derive(Clone, Serialize)]
struct Background {
    id: u64,
    role: String,
    /// image / task
    kind: &'static str,
    title: String,
    /// 点开后看的全部参数
    detail: String,
    /// waiting / running / done / failed / cancelled
    state: &'static str,
    /// 画图回挂到的原消息 id（供前端局部刷新与「跳到原对话」）
    message_id: Option<i64>,
    /// 画图成功时的图片路径（供前端直接「看大图」）
    image: Option<String>,
    /// 失败时的错误原因
    error: Option<String>,
}

/// 后台任务发来的确认卡片（如画图），作为全局事件 `confirm` 发给界面
#[derive(Clone, Serialize)]
struct ConfirmEvent {
    id: u64,
    role: String,
    card: Card,
}

/// 她在后台任务做完后主动说的话，作为全局事件 `spoke` 发给界面
#[derive(Clone, Serialize)]
struct Spoke {
    role: String,
    message: Message,
}

/// 把画图、查资料放到后台去做的一方。工具那边调一下就返回。
struct Spawner {
    handle: AppHandle,
    role: String,
    model: Option<String>,
}

#[tauri::command]
fn cancel_job(app: State<App>, id: u64) -> Result<(), String> {
    if let Some(cancel) = app.job_cancels.lock().map_err(err)?.get(&id) {
        cancel.cancel();
    }
    Ok(())
}

#[tauri::command]
fn recovering_images(app: State<App>) -> Result<Vec<Background>, String> {
    Ok(app.recovering.lock().map_err(err)?.clone())
}

fn resume_image(handle: AppHandle, job: yorishiro_core::db::CloudJob) {
    let app = handle.state::<App>();
    let id = app.jobs.fetch_add(1, Ordering::SeqCst) + 1;
    let cancel = std::sync::Arc::new(agent::Cancel::default());
    app.job_cancels.lock().unwrap_or_else(|e| e.into_inner()).insert(id, cancel.clone());
    let mut event = Background {
        id,
        role: job.role.clone(),
        kind: "image",
        title: "查询云端原任务".into(),
        detail: "只查询已有任务，不会再次提交".into(),
        state: "running",
        message_id: None,
        image: None,
        error: None,
    };
    app.recovering.lock().unwrap_or_else(|e| e.into_inner()).push(event.clone());
    let _ = handle.emit("background", event.clone());
    tauri::async_runtime::spawn(async move {
        let app = handle.state::<App>();
        match app.resume_cloud_image(&job, &cancel).await {
            Ok(out) => {
                event.state = if out.error.is_some() { "failed" } else { "done" };
                event.message_id = out.message_id;
                event.image = out.image;
                event.error = out.error;
            }
            Err(e) => {
                app.log_error(&e);
                event.state = "failed";
                event.error = Some(e);
            }
        }
        app.job_cancels.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        app.recovering.lock().unwrap_or_else(|e| e.into_inner()).retain(|item| item.id != id);
        let _ = handle.emit("background", event);
    });
}

async fn record_failure(app: &App, role: &str, job: &Job, reason: &str) -> Option<i64> {
    app.log_error(&format!("后台任务失败（{role} / {}）：{reason}", job.kind()));
    app.fail_job(role, job, reason).await.unwrap_or_else(|e| {
        app.log_error(&format!("后台任务状态保存失败：{e}"));
        None
    })
}

impl Spawn for Spawner {
    fn spawn(&self, mut job: Job) {
        let (handle, role, model) = (self.handle.clone(), self.role.clone(), self.model.clone());
        let waiting = matches!(job, Job::Image { confirm: Some(_), .. });
        let tracked = handle.state::<App>().db.lock().map_err(err).and_then(|db| db.track_job(&role, &job, !waiting).map_err(err));
        tauri::async_runtime::spawn(async move {
            let id = handle.state::<App>().jobs.fetch_add(1, Ordering::SeqCst) + 1;
            let emit_bg = |job: &Job, state: &'static str, message_id: Option<i64>, image: Option<String>, error: Option<String>| {
                let _ = handle.emit(
                    "background",
                    Background { id, role: role.clone(), kind: job.kind(), title: job.title(), detail: job.detail(), state, message_id, image, error },
                );
            };
            let app = handle.state::<App>();
            if let Err(e) = tracked {
                let mid = record_failure(&app, &role, &job, &e).await;
                emit_bg(&job, "failed", mid, None, Some(e));
                return;
            }
            let job_key = job.id().to_owned();
            let finish = || {
                if let Err(e) = app.db.lock().map_err(err).and_then(|db| db.finish_job(&job_key).map_err(err)) {
                    app.log_error(&e);
                }
            };
            if let Job::Image { confirm: Some(card), .. } = &job {
                let card = card.as_ref().clone();
                let (cid, rx) = app.pending.register_card(&role, card.clone());
                let _close = CloseCard(&handle, cid, &app.pending);
                emit_bg(&job, "waiting", job.anchor_message_id(), None, None);
                if handle.emit("confirm", ConfirmEvent { id: cid, role: role.clone(), card }).is_err()
                    || app.pending.wait(cid, rx, CONFIRM_TIMEOUT).await == Decision::Deny
                {
                    let mid = handle.state::<App>().settle_declined(&role, &job).await.or_else(|| job.anchor_message_id());
                    finish();
                    emit_bg(&job, "cancelled", mid, None, None);
                    return;
                }
                let edit = handle.state::<App>().pending.take_edit(cid);
                let default_size = config::load(&handle.state::<App>().dir).map(|c| c.image.size).unwrap_or_default();
                job.apply_edit(edit.as_ref(), &default_size);
                let started = app.db.lock().map_err(err).and_then(|db| db.begin_job(&job).map_err(err));
                match started {
                    Ok(true) => {}
                    Ok(false) => {
                        emit_bg(&job, "cancelled", None, None, None);
                        return;
                    }
                    Err(e) => {
                        let mid = record_failure(&app, &role, &job, &e).await;
                        emit_bg(&job, "failed", mid, None, Some(e));
                        return;
                    }
                }
            }
            let cancel = std::sync::Arc::new(agent::Cancel::default());
            app.job_cancels.lock().unwrap_or_else(|e| e.into_inner()).insert(id, cancel.clone());
            emit_bg(&job, "running", job.anchor_message_id(), None, None);
            let outcome = app.run_cancellable_job(&role, model.as_deref(), &job, &cancel).await;
            app.job_cancels.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            match outcome {
                Ok(None) => {
                    let mid = app.settle_declined(&role, &job).await.or_else(|| job.anchor_message_id());
                    finish();
                    emit_bg(&job, "cancelled", mid, None, None);
                }
                Ok(Some(out)) => {
                    if !out.resume_on_restart {
                        finish();
                    }
                    let state = if out.error.is_none() { "done" } else { "failed" };
                    emit_bg(&job, state, out.message_id, out.image, out.error);
                }
                Err(e) => {
                    let mid = record_failure(&app, &role, &job, &e).await;
                    emit_bg(&job, "failed", mid, None, Some(e));
                }
            }
        });
    }
}

/// 发一条系统通知。窗口不在前面的时候，到点的提醒靠它让人看到。
/// 显式传 `--` 结束选项解析（防 body 以 `-e...` 或 `- ` 开头被 osascript 当选项/脚本解析），并异步回收子进程
// ponytail: 借 osascript 发，通知显示的来源是“脚本编辑器”；要显示成应用自己的，换 tauri-plugin-notification
fn notify(title: &str, body: &str) {
    let clean = |s: &str| s.chars().filter(|&c| c != '\0').collect::<String>();
    let args = vec![
        "-e".into(),
        "on run argv".into(),
        "-e".into(),
        "display notification (item 1 of argv) with title (item 2 of argv)".into(),
        "-e".into(),
        "end run".into(),
        "--".into(),
        clean(body),
        clean(title),
    ];
    spawn_and_reap("/usr/bin/osascript", args);
}

/// 内核的事件推给界面：她主动说的话、猜的下一句、情绪；系统通知直接发
fn forward(handle: &AppHandle, event: Event) {
    let _ = match event {
        Event::Maintenance(state) => handle.emit("maintenance", state),
        Event::Spoke { role, message } => handle.emit("spoke", Spoke { role, message }),
        Event::Suggested { role, after, text } => handle.emit("suggested", Suggested { role, after, text }),
        Event::Judged { id, mood, excluded } => handle.emit("judged", Judged { id, mood, excluded }),
        Event::Notify { title, body } => {
            notify(&title, &body);
            Ok(())
        }
    };
}

/// 接进来的 MCP 服务现在的状态。`refresh` 为真时全部重新连一次
#[tauri::command]
async fn mcp_status(app: State<'_, App>, refresh: bool) -> Result<Vec<mcp::Status>, String> {
    let cfg = config::load(&app.dir).map_err(err)?;
    Ok(mcp::catalog(&cfg.mcp, refresh).await.1)
}

/// 用设置页里还没保存的配置试连一个 MCP 服务，返回它有哪些工具
#[tauri::command]
async fn test_mcp(server: mcp::Server) -> Result<Vec<String>, String> {
    server.check()?;
    // 试连时列出全部工具，不受“只接这几个”的限制
    let all = mcp::Server { tools: vec![], disabled: false, ..server };
    Ok(mcp::list(&all).await?.into_iter().map(|t| t.remote).collect())
}

/// 现在排着的定时任务，所有角色的
#[tauri::command]
fn schedules(app: State<App>) -> Result<Vec<schedule::Entry>, String> {
    schedule::list(&app.dir)
}

#[tauri::command]
fn cancel_schedule(app: State<App>, id: u64) -> Result<(), String> {
    schedule::cancel(&app.dir, None, id).map(drop)
}

/// 还没做完的任务清单，一行一步
#[tauri::command]
fn plan(app: State<App>, role: String) -> Result<Vec<String>, String> {
    Ok(yorishiro_core::tool::open_plan(&app.dir, slug(&role)?).lines().map(Into::into).collect())
}

/// 在界面上关掉任务清单
#[tauri::command]
fn clear_plan(app: State<App>, role: String) -> Result<(), String> {
    yorishiro_core::tool::clear_plan(&app.dir, slug(&role)?).map_err(|e| e.to_string())
}

// 参数是界面传过来的各个字段，Tauri 命令按名字取，拆成结构体反而要界面那边一起改
#[allow(clippy::too_many_arguments)]
#[tauri::command]
async fn send(
    handle: AppHandle,
    app: State<'_, App>,
    // 界面给这一轮的编号，停止时用
    key: String,
    role: String,
    text: String,
    // 这一轮用哪个主模型；不给就用默认的
    model: Option<String>,
    // 随这句话发来的图片，`data:image/...;base64,` 形式
    images: Vec<String>,
    // 选模型时选没选「思考」。只对标了可以开关思考的模型有效，别的模型忽略
    thinking: Option<bool>,
    chat_only: Option<bool>,
    on_event: Channel<StreamEvent>,
) -> Result<(), String> {
    let ask = Ask { role: &role, handle: &handle, edit: Mutex::new(None), pending: &app.pending, channel: &on_event, dir: &app.dir };
    let spawner = Spawner { handle: handle.clone(), role: role.clone(), model: model.clone() };
    let reply = app
        .reply(&key, &role, &text, model.as_deref(), &images, thinking, chat_only.unwrap_or(false), &ask, &spawner, |event| emit_agent_event(&on_event, event));
    // 一个字都没说就被停止：不发 Done
    let Some((message, after)) = reply.await? else { return Ok(()) };
    // 概括、猜下一句、判断情绪放到后台，不让用户等。先交出去再发 Done：Done 发不出去（窗口关了）也得做完，
    // 不然概括中的标记一直不复位
    let handle = handle.clone();
    tauri::async_runtime::spawn(async move { after.run(&handle.state::<App>()).await });
    on_event.send(StreamEvent::Done { message }).map_err(err)?;
    Ok(())
}

#[tauri::command]
async fn regenerate(
    app: State<'_, App>,
    key: String,
    role: String,
    id: i64,
    model: Option<String>,
    on_event: Channel<StreamEvent>,
) -> Result<Option<String>, String> {
    let result = app.regenerate(&key, slug(&role)?, id, model.as_deref(), |event| emit_agent_event(&on_event, event)).await?;
    if let Some(message) = result {
        if message.id == id {
            return Ok(Some(message.content));
        }
        on_event.send(StreamEvent::Done { message }).map_err(err)?;
    }
    Ok(None)
}

/// `@旁白` 通道：直接指挥场外旁白（角色完全无感），不触发角色情绪/猜下一句/记忆消化
#[allow(clippy::too_many_arguments)]
#[tauri::command]
async fn send_narrator(
    handle: AppHandle,
    app: State<'_, App>,
    key: String,
    role: String,
    text: String,
    model: Option<String>,
    images: Vec<String>,
    thinking: Option<bool>,
    on_event: Channel<StreamEvent>,
) -> Result<(), String> {
    let ask = Ask { role: &role, handle: &handle, edit: Mutex::new(None), pending: &app.pending, channel: &on_event, dir: &app.dir };
    let spawner = Spawner { handle: handle.clone(), role: role.clone(), model: model.clone() };
    let reply = app.direct_narrator(&key, &role, &text, model.as_deref(), &images, thinking, &ask, &spawner, |event| emit_agent_event(&on_event, event));
    let Some(message) = reply.await? else { return Ok(()) };
    on_event.send(StreamEvent::Done { message }).map_err(err)?;
    Ok(())
}

/// 「画这一段」：由场外旁白读取截至指定消息的场景并直接发出画图确认卡片（锚定到该消息，不产生多余聊天消息）
#[tauri::command]
async fn draw_message(
    handle: AppHandle,
    app: State<'_, App>,
    key: String,
    role: String,
    message_id: i64,
    model: Option<String>,
    on_event: Channel<StreamEvent>,
) -> Result<(), String> {
    let ask = Ask { role: &role, handle: &handle, edit: Mutex::new(None), pending: &app.pending, channel: &on_event, dir: &app.dir };
    let spawner = Spawner { handle: handle.clone(), role: role.clone(), model: model.clone() };
    app.draw_message(&key, &role, message_id, model.as_deref(), &ask, &spawner, |event| emit_agent_event(&on_event, event)).await
}

#[derive(Serialize)]
struct RefinedPrompt {
    prompt: String,
    prompt_zh: String,
}

/// 在画图确认卡片里按用户的补充要求，用模型进一步丰富英文提示词并同步中文说明
#[tauri::command]
async fn refine_image_prompt(
    app: State<'_, App>,
    role: String,
    prompt: String,
    prompt_zh: String,
    instruction: String,
    model: Option<String>,
) -> Result<RefinedPrompt, String> {
    let (prompt, prompt_zh) = app.refine_image_prompt(&role, &prompt, &prompt_zh, &instruction, model.as_deref()).await?;
    Ok(RefinedPrompt { prompt, prompt_zh })
}

/// 用户主动重试一个失败/被拒的任务：支持改写任务说明、仅本次换用另一个已配置模型（不改 config.yaml）
#[allow(clippy::too_many_arguments)]
#[tauri::command]
async fn retry_task(
    handle: AppHandle,
    app: State<'_, App>,
    key: String,
    role: String,
    task: agent::FailedTask,
    worker_model: Option<String>,
    main_model: Option<String>,
    thinking: Option<bool>,
    source_message_id: Option<i64>,
    source_step_index: Option<usize>,
    narrator: Option<bool>,
    anchor_message_id: Option<i64>,
    on_event: Channel<StreamEvent>,
) -> Result<(), String> {
    let ask = Ask { role: &role, handle: &handle, edit: Mutex::new(None), pending: &app.pending, channel: &on_event, dir: &app.dir };
    let spawner = Spawner { handle: handle.clone(), role: role.clone(), model: main_model.clone() };
    let reply = app.retry_task(
        &key,
        &role,
        task,
        worker_model.as_deref(),
        main_model.as_deref(),
        thinking,
        source_message_id,
        source_step_index,
        narrator.unwrap_or(false),
        anchor_message_id,
        &ask,
        &spawner,
        |event| emit_agent_event(&on_event, event),
    );
    let Some((message, after)) = reply.await? else { return Ok(()) };
    if let Some(after) = after {
        let handle = handle.clone();
        tauri::async_runtime::spawn(async move { after.run(&handle.state::<App>()).await });
    }
    on_event.send(StreamEvent::Done { message }).map_err(err)?;
    Ok(())
}

/// 跳过办事模型，由用户直接把提示词送入带确认卡片的后台画图流程（可用于办事模型拒答或画图报错后直接重试）
#[allow(clippy::too_many_arguments)]
#[tauri::command]
async fn queue_image_task(
    handle: AppHandle,
    app: State<'_, App>,
    role: String,
    prompt: String,
    prompt_zh: Option<String>,
    size: Option<String>,
    resolution: Option<String>,
    with_me: bool,
    use_attached: bool,
    model: Option<String>,
    source_message_id: Option<i64>,
    source_step_index: Option<usize>,
    source_tool_index: Option<usize>,
) -> Result<(), String> {
    if let (Some(mid), Some(idx)) = (source_message_id, source_tool_index) {
        let db = app.db.lock().map_err(err)?;
        if let Some(saved) = db.cloud_for_tool(&role, mid, idx).map_err(err)? {
            if !db.restart_query(&saved).map_err(err)? {
                return Err("任务已在查询或已结束".into());
            }
            drop(db);
            resume_image(handle, saved);
            return Ok(());
        }
    }
    let job = app.build_image_job(&role, &prompt, prompt_zh.as_deref().unwrap_or(""), size, resolution, with_me, use_attached, source_message_id)?;
    Spawner { handle, role, model }.spawn(job);
    if let (Some(mid), Some(idx)) = (source_message_id, source_step_index) {
        let _ = app.resolve_failed_step(mid, idx, "已跳过模型直接送画图");
    }
    if let (Some(mid), Some(tidx)) = (source_message_id, source_tool_index) {
        let _ = app.resolve_failed_tool(mid, tidx, "已重新发起画图");
    }
    Ok(())
}

/// 把历史消息里某一步失败记录标为已处理（如已忽略），持久化到数据库
#[tauri::command]
fn resolve_failed_step(app: State<App>, message_id: i64, step_index: usize, note: String) -> Result<Option<String>, String> {
    app.resolve_failed_step(message_id, step_index, &note)
}

#[tauri::command]
async fn image_status(app: State<'_, App>) -> Result<Status, String> {
    let cfg = config::load(&app.dir).map_err(err)?;
    Ok(app.images.status(&cfg.image).await)
}

#[tauri::command]
async fn image_start(app: State<'_, App>) -> Result<(), String> {
    let cfg = config::load(&app.dir).map_err(err)?;
    app.images.start(&cfg.image).await.map_err(err)
}

#[tauri::command]
async fn image_stop(handle: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || handle.state::<App>().images.stop()).await.map_err(err)
}

#[tauri::command]
async fn generate_image(app: State<'_, App>, mut req: ImageRequest, idle_role: Option<String>) -> Result<Vec<Image>, String> {
    // 校验前端传入的参考图路径：最多 4 张，且只能是应用数据目录下 images/ 或 roles/*/refs/ 内的常规图片文件（<=10 MB）
    if req.refs.len() > 4 {
        return Err("一次最多带 4 张参考图".into());
    }
    let images_root = app.dir.join("images").canonicalize().ok();
    let roles_root = app.dir.join("roles").canonicalize().ok();
    let mut checked = Vec::with_capacity(req.refs.len());
    for raw in &req.refs {
        let real = PathBuf::from(raw).canonicalize().map_err(|_| format!("参考图不存在：{raw}"))?;
        let in_images = images_root.as_ref().is_some_and(|r| real.starts_with(r));
        let in_role_refs = roles_root.as_ref().is_some_and(|r| {
            real.strip_prefix(r).ok().is_some_and(|rel| {
                let mut cs = rel.components();
                matches!((cs.next(), cs.next(), cs.next(), cs.next()), (Some(_), Some(c), Some(_), None) if c.as_os_str() == "refs")
            })
        });
        if !in_images && !in_role_refs {
            return Err("参考图只能来自应用目录的 images/ 或角色 refs/".into());
        }
        let meta = std::fs::metadata(&real).map_err(err)?;
        if !meta.is_file() || meta.len() > 10 * 1024 * 1024 {
            return Err("参考图不是常规文件或超过 10 MB".into());
        }
        checked.push(real.display().to_string());
    }
    req.refs = checked;
    let cfg = config::load(&app.dir).map_err(err)?;
    if let Some(role) = idle_role {
        if !req.refs.is_empty() || !image::takes_refs(cfg.image.active_model()) {
            return Err("请选择支持参考图的模型，且不要同时指定其他参考图".into());
        }
        req.refs.push(role::idle_reference(&app.dir, slug(&role)?).map_err(err)?.display().to_string());
    }
    image::generate(&app.images, &cfg.image, &req, "").await.map_err(err)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let dir = config::data_dir();
    std::fs::create_dir_all(&dir).expect("无法创建数据目录");
    // 恢复只针对已退出的进程，禁止两个应用实例同时管理一个数据目录。
    let instance = std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(dir.join("instance.lock")).expect("无法打开实例锁");
    if let Err(error) = instance.try_lock() {
        eprintln!("无法独占该数据目录，请检查是否已有运行中的 Yorishiro 实例。{error}");
        return;
    }
    skill::seed(&dir);
    let engine = Engine::new(dir).expect("无法打开数据库");

    engine.db.lock().unwrap().recover_jobs().expect("无法恢复中断任务");
    tauri::Builder::default()
        .manage(App {
            engine,
            _instance: instance,
            windows: AtomicU64::new(0),
            pending: Pending::default(),
            jobs: AtomicU64::new(0),
            recovering: Default::default(),
            job_cancels: Default::default(),
        })
        .invoke_handler(tauri::generate_handler![
            list_roles,
            list_skills,
            create_role,
            delete_role,
            role_files,
            read_role_file,
            save_role_files,
            get_config,
            user_profile,
            local_rules,
            save_local_rules,
            save_user_profile,
            save_config,
            test_connection,
            history,
            previews,
            context_usage,
            maintenance,
            plan,
            clear_plan,
            schedules,
            mcp_status,
            test_mcp,
            cancel_schedule,
            compact,
            send,
            regenerate,
            send_narrator,
            draw_message,
            refine_image_prompt,
            cancel,
            cancel_job,
            recovering_images,
            new_window,
            reset_role,
            resolve_confirm,
            pending_cards,
            set_avatar,
            set_in_context,
            tool_image,
            open_data_dir,
            data_overview,
            role_data,
            edit_memory,
            chronicle_save,
            chronicle_delete,
            library,
            open_library_item,
            open_chat_link,
            image_status,
            image_start,
            image_stop,
            generate_image,
            retry_task,
            queue_image_task,
            resolve_failed_step
        ])
        // 主窗口的大小、位置、是否最大化由插件记住，下次打开照着来；多开的窗口大小不一，不记
        .plugin(
            tauri_plugin_window_state::Builder::new()
                .with_state_flags(StateFlags::SIZE | StateFlags::POSITION | StateFlags::MAXIMIZED | StateFlags::FULLSCREEN)
                .with_filter(|label| label == "main")
                .build(),
        )
        .setup(|app| {
            // 旧版的 window 文件只有宽高：有的话说明插件还没记过，先用它的大小，然后删掉
            let old = app.state::<App>().dir.join(WINDOW_FILE);
            let saved = std::fs::read_to_string(&old).ok().and_then(|t| {
                let (w, h) = t.trim().split_once(' ')?;
                Some((w.parse::<f64>().ok()?, h.parse::<f64>().ok()?))
            });
            if let (Some((w, h)), Some(window)) = (saved, app.get_webview_window("main")) {
                let _ = window.set_size(tauri::LogicalSize::new(w.max(640.0), h.max(420.0)));
                let _ = std::fs::remove_file(&old);
            }
            // 记忆原来是所有角色共用的，现在每个角色一份：把旧文件分给现有的角色
            let home = &app.state::<App>().dir;
            let slugs: Vec<String> = role::list(home).unwrap_or_default().into_iter().map(|r| r.slug).collect();
            memory::migrate(home, &slugs);
            // 她存的文档原来也是共用的，现在每个角色一个目录：谁存过的归谁
            if let Ok(db) = app.state::<App>().db.lock() {
                let owners = slugs
                    .iter()
                    .map(|s| db.main_thread(s).and_then(|t| db.tool_calls(t)).map(|calls| (s.clone(), library::saved_names(&calls))))
                    .collect::<yorishiro_core::Result<Vec<_>>>();
                match owners {
                    Ok(owners) => library::migrate(home, &owners),
                    Err(_) => app.state::<App>().log_error("文档归属查询失败，跳过迁移"),
                }
                // 图片也是：谁的记录里用到归谁
                library::migrate_images(home, &db);
            }
            let recovered = app.state::<App>().db.lock().unwrap().cloud_jobs()?;
            for job in recovered {
                resume_image(app.handle().clone(), job);
            }
            // 启动时先把外面接进来的工具问一遍，第一句话就不用等
            let dir = app.state::<App>().dir.clone();
            tauri::async_runtime::spawn(async move {
                if let Ok(cfg) = config::load(&dir) {
                    mcp::catalog(&cfg.mcp, false).await;
                }
            });
            let handle = app.handle().clone();
            app.state::<App>().on_event(move |event| forward(&handle, event));
            // 她主动开口时要画的图交到后台，和对话里交出去的一样记进后台任务、做完再说
            let handle = app.handle().clone();
            app.state::<App>().on_job(move |role, job| Spawner { handle: handle.clone(), role: role.to_string(), model: None }.spawn(job));
            // 后台循环：每二十秒看一次到点的定时任务、要不要主动开口。
            // 刚启动时先看一次，把应用关着时错过的定时任务补上
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                let mut ticker = Ticker::default();
                loop {
                    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
                    // 某一次出了没料到的错（panic）也不能让提醒、主动开口从此停掉
                    let tick =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tauri::async_runtime::block_on(handle.state::<App>().tick(now, &mut ticker))));
                    if tick.is_err() {
                        handle.state::<App>().log_error("后台循环出错（panic），二十秒后接着跑");
                    }
                    std::thread::sleep(std::time::Duration::from_secs(20));
                }
            });
            // 整理记忆、写她的一天：一次可能要一两分钟，单独一个循环，不推迟提醒
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                let mut tidy = Tidy::default();
                loop {
                    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
                    let run =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tauri::async_runtime::block_on(handle.state::<App>().tidy(now, &mut tidy))));
                    if run.is_err() {
                        handle.state::<App>().log_error("后台整理出错（panic），二十秒后接着跑");
                    }
                    std::thread::sleep(std::time::Duration::from_secs(20));
                }
            });
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("启动失败")
        // 退出时停掉本应用拉起的生图服务，不留一个占着几 GB 内存的后台进程
        .run(|app, event| {
            if let RunEvent::Exit = event {
                app.state::<App>().images.stop();
            }
        });
}
