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
use yorishiro_core::engine::{ContextUsage, Engine, Event, Ticker, Tidy};
use yorishiro_core::image::{self, Image, ImageRequest, Status};
use yorishiro_core::role::Role;
use yorishiro_core::tool::{Approver, Card, Decision, Pending};
use yorishiro_core::{chronicle, config, library, life, llm, mcp, memory, profile, role, schedule, skill};

/// 内核的运行时，加上只和界面有关的几样。字段和方法大多在 `Engine` 上，借 Deref 直接用
struct App {
    engine: Engine,
    /// 多开的对话窗口的编号
    windows: AtomicU64,
    /// 等用户在确认卡片上回应的工具调用
    pending: Pending,
    /// 后台任务的编号
    jobs: AtomicU64,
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
    Delta { text: String },
    /// 思考过程的一段
    Thinking { text: String },
    /// 工具调用的进度。status：start / ok / error / cancelled
    Tool { name: String, status: String, args: Option<String> },
    /// 工具产出的图片（PNG 的 base64），生成完立刻显示
    Image { b64: String },
    /// 有后果的操作，等用户确认。用 resolve_confirm 带着 id 回应
    Confirm { id: u64, card: Card },
    Done { message: Message },
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[tauri::command]
fn list_roles(app: State<App>) -> Result<Vec<Role>, String> {
    role::list(&app.dir).map_err(err)
}

#[tauri::command]
fn create_role(app: State<App>, slug: String, files: Vec<(String, String)>) -> Result<(), String> {
    role::create(&app.dir, &slug, &files).map_err(err)
}

#[tauri::command]
fn delete_role(handle: AppHandle, app: State<App>, slug: String) -> Result<(), String> {
    role::delete(&app.dir, &slug).map_err(err)?;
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
    let cfg = Config { base_url, model, api_key, ..config::load(&app.dir).map_err(err)? };
    llm::ping(&cfg).await.map_err(err)
}

#[tauri::command]
fn set_in_context(app: State<App>, id: i64, on: bool) -> Result<(), String> {
    app.db.lock().map_err(err)?.set_in_context(id, on).map_err(err)
}

/// 把确认卡片发给界面，等用户点按钮。
struct Ask<'a> {
    /// 用户在最近一张卡片上改过的内容
    edit: Mutex<Option<serde_json::Value>>,
    pending: &'a Pending,
    channel: &'a Channel<StreamEvent>,
    dir: &'a Path,
}

impl Approver for Ask<'_> {
    async fn ask(&self, card: Card) -> Decision {
        let (id, answer) = self.pending.register();
        let (tool, can_always) = (card.tool.clone(), card.can_always);
        if self.channel.send(StreamEvent::Confirm { id, card }).is_err() {
            return Decision::Deny;
        }
        // 这一轮被停止时这里直接被丢弃；发送端没了也按拒绝算
        let decision = answer.await.unwrap_or(Decision::Deny);
        if let Ok(mut edit) = self.edit.lock() {
            *edit = self.pending.take_edit(id);
        }
        if decision == Decision::Always && can_always {
            // 记进配置，下一轮起这个工具不再问。写失败不影响这一次
            if let Ok(cfg) = config::load(self.dir) {
                let mut list = cfg.agent.auto_approve;
                if !list.contains(&tool) {
                    list.push(tool);
                    let _ = config::save(self.dir, &Patch { agent_auto_approve: Some(list), ..Default::default() });
                }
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

/// 读工具产出的图片，给历史消息显示用。只能读数据目录下 images/ 里的文件。
#[tauri::command]
fn tool_image(app: State<App>, path: String) -> Result<Response, String> {
    let root = app.dir.join("images").canonicalize().map_err(err)?;
    let real = PathBuf::from(&path).canonicalize().map_err(err)?;
    if !real.starts_with(root) {
        return Err(format!("不允许读取 {path}"));
    }
    std::fs::read(real).map(Response::new).map_err(err)
}

fn library_of(app: &App, role: &str) -> Result<Vec<library::Item>, String> {
    let db = app.db.lock().map_err(err)?;
    let thread = db.main_thread(role).map_err(err)?;
    Ok(library::items(&db.tool_calls(thread).map_err(err)?, &db.history(thread).map_err(err)?, &app.dir, role))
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

/// 用系统默认的方式打开资料库里的一项。只认资料库里有的，界面传别的路径进来打不开
#[tauri::command]
fn open_library_item(app: State<App>, role: String, target: String) -> Result<(), String> {
    if !library_of(&app, slug(&role)?)?.iter().any(|i| i.target == target) {
        return Err(format!("资料库里没有 {target}"));
    }
    if !target.starts_with("http") && !Path::new(&target).exists() {
        return Err("这个文件已经不在原来的位置了".into());
    }
    // 网页和常见的文档、图片直接打开；别的只在访达里选中，由用户自己决定：.command、.terminal 点开就会执行，
    // 她存的 .html、.svg 会交给浏览器跑里面的脚本（内容可能是网页让她写的）
    const OPEN: [&str; 20] = ["md", "markdown", "txt", "csv", "tsv", "json", "yaml", "yml", "xml", "css", "log", "tex", "rtf", "pdf", "png", "jpg", "jpeg", "gif", "webp", "heic"];
    let ext = Path::new(&target).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let mut cmd = std::process::Command::new("open");
    if !target.starts_with("http") && !OPEN.contains(&ext.as_str()) {
        cmd.arg("-R");
    }
    cmd.arg(&target).spawn().map(drop).map_err(err)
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
    std::process::Command::new("open").arg(dir).spawn().map(drop).map_err(err)
}

/// 旧版只记主窗口宽高的文件（逻辑像素，空格隔开）。现在由 window-state 插件记，第一次启动时搬过去就删
const WINDOW_FILE: &str = "window";

/// 一个目录或文件占多少字节、里面有多少个文件。
fn usage(path: &Path) -> (u64, u64) {
    match std::fs::read_dir(path) {
        Ok(entries) => entries.filter_map(|e| e.ok()).map(|e| usage(&e.path())).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1)),
        Err(_) => (std::fs::metadata(path).map_or(0, |m| m.len()), path.is_file() as u64),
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
fn data_overview(app: State<App>) -> Result<Overview, String> {
    let d = &app.dir;
    let named = [("对话", "yorishiro.db"), ("图片", "images"), ("角色", "roles"), ("记忆", "memory"), ("技能", "skills")];
    let mut parts: Vec<_> = named.iter().map(|(name, sub)| { let (bytes, files) = usage(&d.join(sub)); (*name, bytes, files) }).collect();
    let (total, files) = usage(d);
    let (known, known_files) = parts.iter().fold((0, 0), |a, p| (a.0 + p.1, a.1 + p.2));
    parts.push(("其他", total.saturating_sub(known), files.saturating_sub(known_files)));
    let db = app.db.lock().map_err(err)?;
    let mut roles = vec![];
    for r in role::list(d).map_err(err)? {
        let thread = db.main_thread(&r.slug).map_err(err)?;
        let (history, digested) = (db.history(thread).map_err(err)?, db.digested(thread).map_err(err)?);
        roles.push(RoleStat {
            messages: history.len(),
            summarized: history.iter().filter(|m| m.id <= digested).count(),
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
        summarized: db.history(thread).map_err(err)?.iter().filter(|m| m.id <= digested).count(),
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
fn user_profile(app: State<App>) -> String {
    profile::load(&app.dir)
}

#[tauri::command]
fn save_user_profile(app: State<App>, text: String) -> Result<(), String> {
    profile::save(&app.dir, &text).map_err(err)
}

#[tauri::command]
fn history(app: State<App>, role: String) -> Result<Vec<Message>, String> {
    let db = app.db.lock().map_err(err)?;
    let thread = db.main_thread(&role).map_err(err)?;
    db.history(thread).map_err(err)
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

impl Spawn for Spawner {
    fn spawn(&self, mut job: Job) {
        let (handle, role, model) = (self.handle.clone(), self.role.clone(), self.model.clone());
        tauri::async_runtime::spawn(async move {
            let id = handle.state::<App>().jobs.fetch_add(1, Ordering::SeqCst) + 1;
            let emit_bg = |job: &Job, state: &'static str| {
                let _ = handle.emit("background", Background { id, role: role.clone(), kind: job.kind(), title: job.title(), detail: job.detail(), state });
            };
            if let Job::Image { confirm: Some(card), .. } = &job {
                let card = card.clone();
                let (cid, rx) = handle.state::<App>().pending.register_for(Some(&role));
                emit_bg(&job, "waiting");
                let _ = handle.emit("confirm", ConfirmEvent { id: cid, role: role.clone(), card });
                if rx.await.unwrap_or(Decision::Deny) == Decision::Deny {
                    handle.state::<App>().settle_declined(&role, &job).await;
                    emit_bg(&job, "cancelled");
                    return;
                }
                let edit = handle.state::<App>().pending.take_edit(cid);
                let default_size = config::load(&handle.state::<App>().dir).map(|c| c.image.size).unwrap_or_default();
                job.apply_edit(edit.as_ref(), &default_size);
            }
            emit_bg(&job, "running");
            let ok = handle.state::<App>().run_job(&role, model.as_deref(), &job).await.is_ok();
            emit_bg(&job, if ok { "done" } else { "failed" });
        });
    }
}

/// 发一条系统通知。窗口不在前面的时候，到点的提醒靠它让人看到。
// ponytail: 借 osascript 发，通知显示的来源是“脚本编辑器”；要显示成应用自己的，换 tauri-plugin-notification
fn notify(title: &str, body: &str) {
    let script = ["-e", "on run argv", "-e", "display notification (item 1 of argv) with title (item 2 of argv)", "-e", "end run"];
    let _ = std::process::Command::new("/usr/bin/osascript").args(script).arg(body).arg(title).spawn();
}

/// 内核的事件推给界面：她主动说的话、猜的下一句、情绪；系统通知直接发
fn forward(handle: &AppHandle, event: Event) {
    let _ = match event {
        Event::Spoke { role, message } => handle.emit("spoke", Spoke { role, message }),
        Event::Suggested { role, after, text } => handle.emit("suggested", Suggested { role, after, text }),
        Event::Judged { id, mood } => handle.emit("judged", Judged { id, mood }),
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
fn schedules(app: State<App>) -> Vec<schedule::Entry> {
    schedule::list(&app.dir)
}

#[tauri::command]
fn cancel_schedule(app: State<App>, id: u64) -> Result<(), String> {
    schedule::cancel(&app.dir, id).map(drop)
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
    on_event: Channel<StreamEvent>,
) -> Result<(), String> {
    let ask = Ask { edit: Mutex::new(None), pending: &app.pending, channel: &on_event, dir: &app.dir };
    let spawner = Spawner { handle: handle.clone(), role: role.clone(), model: model.clone() };
    let reply = app.reply(&key, &role, &text, model.as_deref(), &images, thinking, &ask, &spawner, |event| {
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
        };
    });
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
fn image_stop(app: State<App>) {
    app.images.stop();
}

#[tauri::command]
async fn generate_image(app: State<'_, App>, req: ImageRequest) -> Result<Vec<Image>, String> {
    let cfg = config::load(&app.dir).map_err(err)?;
    image::generate(&app.images, &cfg.image, &req, "").await.map_err(err)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let dir = config::data_dir();
    std::fs::create_dir_all(&dir).expect("无法创建数据目录");
    skill::seed(&dir);
    let engine = Engine::new(dir).expect("无法打开数据库");

    tauri::Builder::default()
        .manage(App { engine, windows: AtomicU64::new(0), pending: Pending::default(), jobs: AtomicU64::new(0) })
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
            save_user_profile,
            save_config,
            test_connection,
            history,
            previews,
            context_usage,
            plan,
            clear_plan,
            schedules,
            mcp_status,
            test_mcp,
            cancel_schedule,
            compact,
            send,
            cancel,
            new_window,
            reset_role,
            resolve_confirm,
            set_avatar,
            set_in_context,
            tool_image,
            open_data_dir,
            data_overview,
            role_data,
            chronicle_save,
            chronicle_delete,
            library,
            open_library_item,
            image_status,
            image_start,
            image_stop,
            generate_image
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
                let saved = |slug: &String| db.main_thread(slug).and_then(|t| db.tool_calls(t)).map(|calls| library::saved_names(&calls)).unwrap_or_default();
                library::migrate(home, &slugs.iter().map(|s| (s.clone(), saved(s))).collect::<Vec<_>>());
                // 图片也是：谁的记录里用到归谁
                library::migrate_images(home, &db);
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
                    let tick = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tauri::async_runtime::block_on(handle.state::<App>().tick(now, &mut ticker))));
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
                    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tauri::async_runtime::block_on(handle.state::<App>().tidy(now, &mut tidy))));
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
