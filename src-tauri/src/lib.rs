//! Tauri 外壳：只把前端的调用转给 yorishiro-core，不放业务逻辑。

use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tauri::ipc::{Channel, Response};
use tauri::{AppHandle, Emitter, Manager, RunEvent, State, WebviewUrl, WebviewWindowBuilder};
use yorishiro_core::agent::{self, Cancel};
use yorishiro_core::background::{Job, Spawn};
use yorishiro_core::context::ChatMessage;
use yorishiro_core::db::{Db, Message};
use yorishiro_core::image::{self, Image, ImageRequest, ImageServer, Status};
use yorishiro_core::role::Role;
use yorishiro_core::config::{Config, Patch};
use yorishiro_core::tool::{Approver, Card, Decision, Pending, Tools};
use yorishiro_core::{config, context, judge, library, life, llm, mcp, memory, role, schedule, skill, subagent, suggest, tool};

struct App {
    dir: PathBuf,
    db: Mutex<Db>,
    images: ImageServer,
    /// 正在回复的角色，和停止它那次生成的信号
    running: Mutex<HashMap<String, Arc<Cancel>>>,
    /// 一次只生成一轮：所有角色、所有窗口的回复和她主动说的话，按到达的先后排队（tokio 的锁先到先得）。
    /// 本机模型同时跑两轮只会互相拖慢、抢内存，同一个角色两轮交错还会把顺序弄乱
    // ponytail: 全局一把锁，云端模型也跟着排队；要让云端并行，按模型的 base_url 分锁
    turn: tauri::async_runtime::Mutex<()>,
    /// 多开的对话窗口的编号
    windows: AtomicU64,
    /// 等用户在确认卡片上回应的工具调用
    pending: Pending,
    /// 正在概括旧对话。同一时间只跑一次，免得两轮对话概括同一批消息
    consolidating: AtomicBool,
    /// 后台任务的编号
    jobs: AtomicU64,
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
fn delete_role(app: State<App>, slug: String) -> Result<(), String> {
    role::delete(&app.dir, &slug).map_err(err)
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
fn resolve_confirm(app: State<App>, id: u64, decision: Decision, edit: Option<serde_json::Value>) {
    app.pending.resolve_with(id, decision, edit);
}

/// 停止这个角色正在进行的生成。没有在生成就什么都不做
#[tauri::command]
fn cancel(app: State<App>, role: String) {
    if let Some(c) = app.running.lock().ok().and_then(|m| m.get(&role).cloned()) {
        c.cancel();
    }
}

/// 重置和一个角色的对话：消息、工具调用记录、摘要和任务清单都清掉；`memory` 为真时连她的长期记忆一起。
/// 删了就找不回来。她产出的图片和文件留在磁盘上，定时任务也不动。返回删了几条消息
#[tauri::command]
fn reset_role(app: State<App>, role: String, memory: bool) -> Result<usize, String> {
    // 目录名要是真的角色，免得界面传别的东西进来删错地方
    let slug = role::persona(&app.dir, &role).map_err(err)?.role.slug;
    if app.running.lock().map_err(err)?.contains_key(&slug) {
        return Err("她正在回复，等她说完再清".into());
    }
    // 后台正在把旧消息概括进摘要：这时清掉，概括完又会把旧内容写回来
    if app.consolidating.load(Ordering::SeqCst) {
        return Err("正在整理旧对话，过几秒再试".into());
    }
    let db = app.db.lock().map_err(err)?;
    let n = db.clear(db.main_thread(&slug).map_err(err)?).map_err(err)?;
    let _ = std::fs::remove_file(yorishiro_core::tool::plan_file(&app.dir, &slug));
    if memory {
        // 她的日子和心情、惦记的事也是跟着这段关系来的，一起清
        for dir in [memory::dir(&app.dir, &slug), life::dir(&app.dir, &slug)] {
            if dir.exists() {
                std::fs::remove_dir_all(dir).map_err(err)?;
            }
        }
    }
    Ok(n)
}

/// 一轮生成进行期间占着这个角色，结束时（包括出错提前返回）放开
struct Running<'a>(&'a App, String);
impl Drop for Running<'_> {
    fn drop(&mut self) {
        if let Ok(mut m) = self.0.running.lock() {
            m.remove(&self.1);
        }
    }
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

/// 这个角色的对话里产出和用到的东西：画的图、写的文件、看过的网页
#[tauri::command]
fn library(app: State<App>, role: String) -> Result<Vec<library::Item>, String> {
    library_of(&app, &role)
}

/// 用系统默认的方式打开资料库里的一项。只认资料库里有的，界面传别的路径进来打不开
#[tauri::command]
fn open_library_item(app: State<App>, role: String, target: String) -> Result<(), String> {
    if !library_of(&app, &role)?.iter().any(|i| i.target == target) {
        return Err(format!("资料库里没有 {target}"));
    }
    if !target.starts_with("http") && !Path::new(&target).exists() {
        return Err("这个文件已经不在原来的位置了".into());
    }
    std::process::Command::new("open").arg(&target).spawn().map(drop).map_err(err)
}

/// 在访达里打开数据目录，或者它下面的某一个子目录。
#[tauri::command]
fn open_data_dir(app: State<App>, sub: Option<String>) -> Result<(), String> {
    let dir = match sub.as_deref() {
        None => app.dir.clone(),
        Some(sub @ ("memory" | "skills" | "images" | "roles")) => app.dir.join(sub),
        Some(other) => return Err(format!("不认识的目录 {other}")),
    };
    std::fs::create_dir_all(&dir).map_err(err)?;
    // ponytail: 只支持 macOS；要跨平台时换 tauri-plugin-opener
    std::process::Command::new("open").arg(dir).spawn().map(drop).map_err(err)
}

/// 窗口的宽和高（逻辑像素），空格隔开
const WINDOW_FILE: &str = "window";

/// 一个目录或文件占多少字节、里面有多少个文件。
fn usage(path: &Path) -> (u64, u64) {
    match std::fs::read_dir(path) {
        Ok(entries) => entries.filter_map(|e| e.ok()).map(|e| usage(&e.path())).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1)),
        Err(_) => (std::fs::metadata(path).map_or(0, |m| m.len()), path.is_file() as u64),
    }
}

/// 设置的数据页：数据目录里有什么、各占多少
#[derive(Serialize)]
struct Overview {
    dir: String,
    /// （名字，字节数，文件数），按界面显示的顺序
    parts: Vec<(&'static str, u64, u64)>,
    messages: i64,
    roles: usize,
    memories: Vec<memory::Entry>,
    skills: Vec<skill::Skill>,
}

#[tauri::command]
fn data_overview(app: State<App>, role: Option<String>) -> Result<Overview, String> {
    let d = &app.dir;
    let named = [("对话", "yorishiro.db"), ("图片", "images"), ("角色", "roles"), ("记忆", "memory"), ("技能", "skills")];
    let mut parts: Vec<_> = named.iter().map(|(name, sub)| { let (bytes, files) = usage(&d.join(sub)); (*name, bytes, files) }).collect();
    let (total, files) = usage(d);
    let (known, known_files) = parts.iter().fold((0, 0), |a, p| (a.0 + p.1, a.1 + p.2));
    parts.push(("其他", total.saturating_sub(known), files.saturating_sub(known_files)));
    Ok(Overview {
        dir: d.display().to_string(),
        parts,
        messages: app.db.lock().map_err(err)?.message_count().map_err(err)?,
        roles: role::list(d).map_err(err)?.len(),
        // 记忆每个角色各一份，这里给的是当前角色的
        memories: role.map(|r| memory::list(&memory::dir(d, &r))).unwrap_or_default(),
        skills: skill::list(d),
    })
}

/// 最近几条消息里用过的工具分组：下一轮预先加载
fn recent_tool_groups(history: &[yorishiro_core::db::Message]) -> Vec<String> {
    tool::recent_groups(history.iter().rev().take(6).flat_map(|m| &m.tools))
}

/// 下一轮开头的工具说明有多大（估算 token）：按需加载，只算核心工具和最近用过的分组
/// 主模型关掉思考（它能开关的话）。后台的事、她主动开口都用不着推理，关了快很多
fn quick(cfg: &Config) -> Config {
    let switchable = cfg.models.iter().any(|m| m.thinking && m.model == cfg.model && m.base_url == cfg.base_url);
    cfg.clone().with_thinking(switchable.then_some(false))
}

/// 后台的事依次试哪些模型：配了后台模型（或办事模型）先用它，不通、被拒了退回主模型。
/// 第二项为真表示和主模型在同一个服务上，要排进队里，不跟对话抢本机模型
// ponytail: 按服务地址是否和主模型相同判断；主模型在云端、后台用本机时不排队，真遇到再按地址是不是本机来判断
fn helpers(cfg: &Config) -> Vec<(Config, bool)> {
    let mut out: Vec<(Config, bool)> = cfg.background().map(|c| {
        let local = c.base_url == cfg.base_url;
        (c, local)
    }).into_iter().collect();
    out.push((quick(cfg), true));
    out
}

/// 用 `helpers` 依次试，直到有一个成功：`background!(app, cfg, |c| 某个返回 Future<Result> 的表达式)`。
/// 每次失败记进 error.log
macro_rules! background {
    ($app:expr, $cfg:expr, |$c:ident| $body:expr) => {{
        let mut out = Err(String::from("没有可用的模型"));
        for ($c, local) in helpers($cfg) {
            let _turn = if local { Some($app.turn.lock().await) } else { None };
            out = $body.await.map_err(|e| e.to_string());
            match &out {
                Ok(_) => break,
                Err(e) => log_error(&$app.dir, &format!("后台模型 {} 出错：{e}", $c.model)),
            }
        }
        out
    }};
}

fn definitions_size(cfg: &Config, app: &App, history: &[yorishiro_core::db::Message]) -> usize {
    // 外面接进来的工具只算已经问到手的，这里不联网
    let mcp_tools = mcp::cached(&cfg.mcp);
    let preload = recent_tool_groups(history);
    let tools = Tools::new(cfg, &app.images, &yorishiro_core::tool::NoApprover, &app.dir).with_mcp(&mcp_tools).lazy(&preload);
    tools.definitions().iter().map(|t| context::estimate_tokens(&t.to_string())).sum()
}

/// 手动压缩：除了最近几条，还没概括的对话全部并进摘要，之后不再带原文。
/// 返回压了多少条；没什么可压的返回 0。
#[tauri::command]
async fn compact(app: State<'_, App>, role: String) -> Result<usize, String> {
    let persona = role::persona(&app.dir, &role).map_err(err)?;
    let cfg = config::load(&app.dir).map_err(err)?;
    let job = {
        let db = app.db.lock().map_err(err)?;
        let thread = db.main_thread(&role).map_err(err)?;
        memory::compact_job(&db, thread, &db.history(thread).map_err(err)?).map_err(err)?
    };
    let Some(job) = job else { return Ok(0) };
    if app.consolidating.swap(true, Ordering::SeqCst) {
        return Err("正在整理摘要，稍后再试".into());
    }
    let summary = background!(app, &cfg, |c| memory::summarize(&c, &persona.role.name, &job));
    app.consolidating.store(false, Ordering::SeqCst);
    let summary = summary?;
    // 模型什么都没给就不动：写回去的话这些消息既没有原文也没有摘要
    if summary.trim().is_empty() {
        return Err("模型没有给出摘要，对话没有动".into());
    }
    memory::apply(&*app.db.lock().map_err(err)?, &job, &summary).map_err(err)?;
    Ok(job.messages.len())
}

/// 下一次发给模型的上下文由哪几部分组成、各有多大
#[derive(Serialize)]
struct ContextUsage {
    /// （名字，大小），大小是估算的 token 数，和历史预算是同一个算法
    parts: Vec<(&'static str, usize)>,
    /// 这一轮历史原文的上限：配置的预算，总量快到上限时会更小
    budget: usize,
    /// 全部内容的上限
    limit: usize,
    /// 手动压缩能压掉多少条
    compactable: usize,
    /// 历史里有几条还在窗口里、一共几条（都只算会发给模型的）
    in_window: usize,
    messages: usize,
}

#[tauri::command]
fn context_usage(app: State<App>, role: String) -> Result<ContextUsage, String> {
    let persona = role::persona(&app.dir, &role).map_err(err)?;
    let cfg = config::load(&app.dir).map_err(err)?;
    let size = context::estimate_tokens;
    let db = app.db.lock().map_err(err)?;
    let thread = db.main_thread(&role).map_err(err)?;
    let history = db.history(thread).map_err(err)?;
    let tools = definitions_size(&cfg, &app, &history);
    let (upto, summary) = db.summary(thread).map_err(err)?.unwrap_or_default();
    let live = context::live(&history, upto);
    let skills = size(&skill::index(&app.dir)) + skill::active(&app.dir, live, cfg.history_budget).iter().map(|s| size(&s.1)).sum::<usize>();
    let mut parts = vec![
        ("人设", size(&persona.role.prompt) + size(context::PLATFORM_RULES)),
        ("用户档案", size(&context::user_profile(&app.dir))),
        ("记忆索引", size(&memory::index(&memory::dir(&app.dir, &persona.role.slug)))),
        ("对话摘要", size(&summary)),
        ("技能", skills),
        ("工具说明", tools),
    ];
    let budget = context::fit_budget(cfg.history_budget, cfg.context_limit, parts.iter().map(|p| p.1).sum());
    let window: Vec<_> = live[context::window_start(live, budget)..].iter().filter(|m| m.in_context).collect();
    parts.push(("历史原文", window.iter().map(|m| size(&m.content)).sum()));
    Ok(ContextUsage {
        parts,
        budget,
        limit: cfg.context_limit,
        in_window: window.len(),
        messages: history.iter().filter(|m| m.in_context).count(),
        compactable: live.iter().filter(|m| m.in_context).count().saturating_sub(memory::KEEP),
    })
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
    context::user_profile(&app.dir)
}

#[tauri::command]
fn save_user_profile(app: State<App>, text: String) -> Result<(), String> {
    context::save_user_profile(&app.dir, &text).map_err(err)
}

#[tauri::command]
fn history(app: State<App>, role: String) -> Result<Vec<Message>, String> {
    let db = app.db.lock().map_err(err)?;
    let thread = db.main_thread(&role).map_err(err)?;
    db.history(thread).map_err(err)
}

/// 拼出这一轮发给模型的消息，和这一轮历史实际能用的预算。send 和后台任务做完后的通知共用。
/// `budget` 是这次最多带多少 token 的历史原文：正常对话用配置里的，她主动开口时用得少
fn prepare(app: &App, db: &Db, cfg: &Config, persona: &role::Persona, thread: i64, history: &[Message], budget: usize) -> Result<(Vec<ChatMessage>, usize), String> {
    let role = &persona.role;
    // 第几轮：决定这次带哪几句台词做风格锚点
    let turn = history.iter().filter(|m| m.sender == "user").count();
    let (upto, summary) = db.summary(thread).map_err(err)?.unwrap_or_default();
    // 已经概括进摘要的不再带原文（手动压缩之后，窗口从这里开始）
    let live = context::live(history, upto);
    let extras = context::Extras {
        now: &context::now_local(),
        voice: &context::anchors(&persona.voice, turn),
        // 长期记忆只带索引，内容由她需要时自己用工具打开
        memory: Some(&memory::index(&memory::dir(&app.dir, &role.slug))),
        summary: &summary,
        skills: &skill::index(&app.dir),
        // 用户用 /名字 指定的技能，整份放进上下文
        active_skills: &skill::active(&app.dir, live, cfg.history_budget),
        abilities: &Tools::new(cfg, &app.images, &yorishiro_core::tool::NoApprover, &app.dir).with_mcp(&mcp::cached(&cfg.mcp)).abilities(),
        plan: &yorishiro_core::tool::open_plan(&app.dir, &role.slug),
        life: &life::note(&app.dir, &role.slug, &today()),
    };
    // 用户写的关于自己的档案跟在人设后面，所有角色都带
    let prompt = context::with_user(&role.prompt, &context::user_profile(&app.dir));
    // 历史之外的内容有多大；加上历史超过总上限的话，这一轮少带些历史，免得请求被模型拒绝
    let fixed: usize = context::assemble(&prompt, &[], 0, &extras).iter().map(|m| context::estimate_tokens(&m.content)).sum::<usize>()
        + definitions_size(cfg, app, history);
    let budget = context::fit_budget(budget, cfg.context_limit, fixed);
    Ok((context::assemble(&prompt, live, budget, &extras), budget))
}

/// 后台任务的状态，作为全局事件 `background` 发给界面
#[derive(Clone, Serialize)]
struct Background {
    id: u64,
    role: String,
    /// image / task
    kind: &'static str,
    title: String,
    /// running / done / failed
    state: &'static str,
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
    fn spawn(&self, job: Job) {
        let (handle, role, model) = (self.handle.clone(), self.role.clone(), self.model.clone());
        tauri::async_runtime::spawn(async move {
            let id = handle.state::<App>().jobs.fetch_add(1, Ordering::SeqCst) + 1;
            let event = |state| Background { id, role: role.clone(), kind: job.kind(), title: job.title(), state };
            let _ = handle.emit("background", event("running"));
            let ok = run_job(&handle, &role, model.as_deref(), &job).await.is_ok();
            let _ = handle.emit("background", event(if ok { "done" } else { "failed" }));
        });
    }
}

/// 在后台做一件事，做完让她用自己的口吻告诉用户。
async fn run_job(handle: &AppHandle, slug: &str, model: Option<&str>, job: &Job) -> Result<(), String> {
    let app = handle.state::<App>();
    let cfg = config::load(&app.dir).and_then(|c| c.with_model(model)).map_err(err)?;
    let (result, image) = match job {
        Job::Image { prompt, size, refs, resolution, .. } => {
            let req = ImageRequest { prompt: prompt.clone(), size: size.clone(), seed: None, refs: refs.clone(), resolution: resolution.clone() };
            match image::generate(&app.images, &cfg.image, &req, slug).await.map(|v| v.into_iter().next()) {
                Ok(Some(img)) => (Ok("The image was generated.".to_string()), Some(img.path)),
                Ok(None) => (Err("the image service returned no image.".to_string()), None),
                Err(e) => (Err(e.to_string()), None),
            }
        }
        Job::Task { task } => (subagent::run(&cfg, &app.images, &app.dir, task).await.map_err(err), None),
    };

    let fallback = if result.is_ok() { "好了。" } else { "没做成。" };
    // 这一句只是转述，不给工具
    speak(handle, slug, &cfg, &job.notice(&result), vec![job.record(&result, image)], fallback, None).await?;
    result.map(drop)
}

/// 她主动开口时带多少 token 的历史原文。说一两句话用不着整个窗口；本机模型换过角色后缓存常常没了，
/// 带满两万多 token 要处理一分多钟，带这么多二十秒上下。更早的事靠摘要和记忆
const SPEAK_BUDGET: usize = 4000;

/// 配置里叫什么名字的模型。几个名字指向同一个模型时取第一个
fn model_name(cfg: &Config) -> String {
    cfg.models.iter().find(|m| m.model == cfg.model && m.base_url == cfg.base_url).map_or_else(|| cfg.model.clone(), |m| m.name.clone())
}

/// 她主动开口时谁来点确认：只放行列出来的工具，别的一律拒绝
struct Allow(&'static [&'static str]);
impl Approver for Allow {
    async fn ask(&self, card: Card) -> Decision {
        if self.0.contains(&card.tool.as_str()) { Decision::Approve } else { Decision::Deny }
    }
}

/// 让角色主动开口：把 `notice` 作为一条通知交给她，她说的话存成一条新的回复并推给界面。
/// `tools` 给了就可以先用工具：只读的直接用，要确认的只放行列出来的那几个，别的直接拒绝（这时没人在看）。
async fn speak(handle: &AppHandle, slug: &str, cfg: &Config, notice: &str, mut records: Vec<yorishiro_core::db::ToolRecord>, fallback: &str, tools: Option<&'static [&'static str]>) -> Result<Message, String> {
    let app = handle.state::<App>();
    let _turn = app.turn.lock().await;
    let persona = role::persona(&app.dir, slug).map_err(err)?;
    let (thread, mut messages) = {
        let db = app.db.lock().map_err(err)?;
        let thread = db.main_thread(slug).map_err(err)?;
        let history = db.history(thread).map_err(err)?;
        (thread, prepare(&app, &db, cfg, &persona, thread, &history, cfg.history_budget.min(SPEAK_BUDGET))?.0)
    };
    // 以 user 的身份放在最后：有的模型模板不接受连着两条 assistant。通知的开头写明了它不是用户说的
    // 画好的图一起给她看，她才说得出图里有什么，而不是每次都只会说「画好了」
    let mut notice = ChatMessage::new("user", notice);
    notice.images = records.iter().filter_map(|r| r.image.clone()).collect();
    messages.push(notice);
    let mcp_tools = mcp::cached(&cfg.mcp);
    let approver = Allow(tools.unwrap_or_default());
    let tools_on = tools.is_some();
    let tools = Tools::new(cfg, &app.images, &approver, &app.dir).for_role(slug).with_mcp(&mcp_tools);
    let definitions = if tools_on { tools.definitions() } else { vec![] };
    let outcome = agent::respond(cfg, messages, &definitions, &Cancel::default(), tools, |_| {}).await.map_err(err)?;
    // 模型没说出话来也要把结果交出去，不然画好的图、到点的提醒就没人知道了
    let text = if outcome.text.trim().is_empty() { fallback.to_string() } else { outcome.text };
    records.extend(outcome.calls);
    let message = {
        let db = app.db.lock().map_err(err)?;
        let mut message = db.append(thread, "assistant", &text).map_err(err)?;
        db.add_tool_calls(message.id, &records).map_err(err)?;
        message.model = model_name(cfg);
        db.set_model(message.id, &message.model).map_err(err)?;
        message.tools = records;
        message
    };
    handle.emit("spoke", Spoke { role: slug.to_string(), message: message.clone() }).map_err(err)?;
    Ok(message)
}

/// 发一条系统通知。窗口不在前面的时候，到点的提醒靠它让人看到。
// ponytail: 借 osascript 发，通知显示的来源是“脚本编辑器”；要显示成应用自己的，换 tauri-plugin-notification
fn notify(title: &str, body: &str) {
    let script = ["-e", "on run argv", "-e", "display notification (item 1 of argv) with title (item 2 of argv)", "-e", "end run"];
    let _ = std::process::Command::new("/usr/bin/osascript").args(script).arg(body).arg(title).spawn();
}

/// 后台出的错记到 `~/.yorishiro/error.log`，没人看着的时候失败了也查得到
fn log_error(dir: &std::path::Path, msg: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("error.log")) {
        let _ = writeln!(f, "{} {msg}", context::now_local());
    }
}

/// 一条定时任务到点了：让那个角色开口，并发系统通知。
async fn fire(handle: &AppHandle, entry: &schedule::Entry) -> Result<(), String> {
    let app = handle.state::<App>();
    let cfg = config::load(&app.dir).map_err(err)?;
    // 到点的提醒不需要推理，主模型能关思考就关掉
    let cfg = quick(&cfg);
    let notice = format!(
        "[Notice from the app, not written by the user]\nIt is now {}. This was scheduled for {}: {}\n\
         Do it now. If it is a reminder for the user, remind them in your own voice, briefly. If it asks you to look something up first, use your tools, then tell them. Do not mention this notice.",
        context::now_local(),
        schedule::format_local(entry.at),
        entry.text
    );
    let message = speak(handle, &entry.role, &cfg, &notice, vec![], &entry.text, Some(&[])).await?;
    let name = role::persona(&app.dir, &entry.role).map(|p| p.role.name).unwrap_or_else(|_| entry.role.clone());
    notify(&name, &message.content.chars().take(120).collect::<String>());
    Ok(())
}

/// 用户停下来之后等多久再主动开口：四十分钟到两个小时之间，按那条消息的编号定。
/// 同一条消息每次算出来都一样，应用重启了也不会重新计时
fn greet_gap(id: i64) -> i64 {
    (40 + (id * 37).rem_euclid(80)) * 60
}

/// 今天的日期，YYYY-MM-DD（本地时间）
fn today() -> String {
    context::now_local().chars().take(10).collect()
}

/// 主动开口每个角色每天最多几次。到点的提醒、后台任务做完的转述不算
const DAILY_SPEAKS: u32 = 10;

/// 今天主动开过哪些口，存在 `life/today.json`，换了一天就重来。重启应用也不会重复问候、重复提醒
#[derive(Default, Serialize, serde::Deserialize)]
#[serde(default)]
struct Today {
    date: String,
    /// 每个角色今天主动开口的次数
    counts: HashMap<String, u32>,
    /// 今天第一次的问候说过了
    morning: bool,
    /// 提醒过的日程：开始时间和标题
    meetings: Vec<String>,
    /// 今天主动发过图的角色
    pictured: Vec<String>,
}

impl Today {
    fn file(home: &Path) -> PathBuf {
        home.join("life").join("today.json")
    }

    fn load(home: &Path) -> Self {
        let date = today();
        let t: Today = std::fs::read_to_string(Self::file(home)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        if t.date == date { t } else { Today { date, ..Default::default() } }
    }

    /// 记一次开口并存盘。先记再说：说的过程中失败了也不会每二十秒重来一遍
    fn spoke(&mut self, home: &Path, slug: &str) {
        *self.counts.entry(slug.to_string()).or_default() += 1;
        let file = Self::file(home);
        let _ = std::fs::create_dir_all(file.parent().unwrap_or(home));
        let _ = std::fs::write(file, serde_json::to_string(self).unwrap_or_default());
    }
}

const NOTICE: &str = "[Notice from the app, not written by the user]";
const NO_HELP: &str = "Do not offer help, do not ask whether they need anything, do not claim to have done or seen anything you have not, \
    and do not repeat what you said last time. Do not mention this notice.";

/// 她主动开口，按先后看三种情况，一次最多说一句：日程快开始了；今天还没说过话（每天第一次的问候）；
/// 隔了一阵没说话。找的都是用户最近在聊的那个角色。夜里、关了「主动开口」、她今天说够了，都不说。
/// `tried` 记着这次启动里已经为哪条用户消息开过口（隔了一阵没说话那种），`calendar` 是今天的日程和上次去读的时间
async fn proactive(handle: &AppHandle, now: i64, tried: &mut i64, calendar: &mut (i64, Vec<(i64, String)>)) -> Result<(), String> {
    let app = handle.state::<App>();
    let cfg = config::load(&app.dir).map_err(err)?;
    let hour: u32 = schedule::format_local(now).get(11..13).and_then(|h| h.parse().ok()).unwrap_or(0);
    // 只在白天和晚上开口，夜里不打扰；夜里到的点，第二天早上再说
    if !cfg.greet || !(9..23).contains(&hour) {
        return Ok(());
    }
    let Some((slug, id, at)) = app.db.lock().map_err(err)?.last_user_message().map_err(err)? else { return Ok(()) };
    let mut day = Today::load(&app.dir);
    // 三天没找过的角色不主动找；正在回复的等她说完
    if now - at > 3 * 86400 || day.counts.get(&slug).copied().unwrap_or(0) >= DAILY_SPEAKS || app.running.lock().map_err(err)?.contains_key(&slug) {
        return Ok(());
    }
    let (date, time, cfg) = (today(), context::now_local(), quick(&cfg));
    let name = role::persona(&app.dir, &slug).map(|p| p.role.name).unwrap_or_else(|_| slug.clone());
    let say = |message: Message| notify(&name, &message.content.chars().take(120).collect::<String>());

    // 日程开始前十分钟提醒。日历五分钟读一次
    if cfg.agent.calendar {
        if now - calendar.0 >= 300 {
            calendar.0 = now;
            calendar.1 = tool::calendar_day(&app.dir, &date).await.unwrap_or_else(|e| {
                // 没权限、没装开发工具这类错一时好不了，一小时后再试
                log_error(&app.dir, &format!("读日历失败：{e}"));
                calendar.0 = now + 3300;
                vec![]
            });
        }
        let soon = calendar.1.iter().find(|(start, title)| (1..=600).contains(&(start - now)) && !day.meetings.contains(&format!("{start} {title}")));
        if let Some((start, title)) = soon.cloned() {
            day.meetings.push(format!("{start} {title}"));
            day.spoke(&app.dir, &slug);
            let notice = format!(
                "{NOTICE}\nIt is now {time}. On the user's calendar, \"{title}\" starts at {} (in about {} minutes). \
                 Remind them in your own voice, briefly: one or two sentences. Do not mention this notice.",
                schedule::format_local(start).get(11..16).unwrap_or_default(),
                (start - now + 59) / 60
            );
            say(speak(handle, &slug, &cfg, &notice, vec![], &format!("{title} 快开始了。"), None).await?);
            return Ok(());
        }
    }

    // 今天第一次：用户今天还没说过话
    if !day.morning && !schedule::format_local(at).starts_with(&date) {
        day.morning = true;
        day.spoke(&app.dir, &slug);
        let special = life::dates_on(&life::state(&app.dir, &slug), &date);
        let special = if special.is_empty() { String::new() } else { format!(" Today is a special day: {}. Let it show.", special.join("; ")) };
        let notice = format!(
            "{NOTICE}\nIt is now {time}. The user has not written to you yet today; this is the first time you talk today. \
             Say something to start the day with them, one or two sentences, in your own voice. It can come from your own day or from something on your mind (see your notes).{special} {NO_HELP}"
        );
        say(speak(handle, &slug, &cfg, &notice, vec![], "", None).await?);
        return Ok(());
    }

    // 隔了一阵没说话：用户停下后四十分钟到两个小时（按那条消息定，重启也不变）。到点之后那条对话线里已经有人说过话
    //（她主动开过口、到点的提醒），就不再说：用户没回之前只说一次。太久以前的对话（隔了一天）也不接着搭话
    let due = at + greet_gap(id);
    if now < due || now - at > 14 * 3600 || id == *tried {
        return Ok(());
    }
    let spoken = {
        let db = app.db.lock().map_err(err)?;
        let thread = db.main_thread(&slug).map_err(err)?;
        db.last_message(thread).map_err(err)?.is_some_and(|(_, _, t)| t >= due)
    };
    if spoken {
        return Ok(());
    }
    *tried = id;
    // 每天头一回这样开口时顺手发一张她在做什么的图
    let picture = !day.pictured.contains(&slug);
    if picture {
        day.pictured.push(slug.clone());
    }
    day.spoke(&app.dir, &slug);
    let picture_line = if picture {
        " Also send them a picture of what you are doing right now: first call generate_image with with_me set, showing you in this moment of your day, then say your line about it."
    } else {
        ""
    };
    let notice = format!(
        "{NOTICE}\nIt is now {time}. The user last wrote to you about {} hours ago and has not asked you anything since.\n\
         You feel like saying something to them, unprompted: one or two sentences, in your own voice. It can come from your own day, \
         something on your mind (if they told you about something that was coming up, you may ask how it went), or simply that you were thinking of them.{picture_line} {NO_HELP}",
        ((now - at) / 3600).max(1)
    );
    let tools: Option<&'static [&'static str]> = if picture { Some(&["generate_image"]) } else { None };
    say(speak(handle, &slug, &cfg, &notice, vec![], "", tools).await?);
    Ok(())
}

/// 后台整理，一次只做一件，做完就回去，二十秒后再看下一件：
/// - 把聊过的话整理进记忆和她的状态：用户停下来十分钟后；配了后台模型（不占本机）时攒够十句也整理
/// - 给最近三天聊过的角色写今天的日子，早上六点以后
///
/// `failed` 记着哪件事什么时候失败过，十分钟内不再试
async fn tend(handle: &AppHandle, now: i64, failed: &mut HashMap<String, i64>) -> Result<(), String> {
    let app = handle.state::<App>();
    let cfg = config::load(&app.dir).map_err(err)?;
    let idle = app.db.lock().map_err(err)?.last_user_message().map_err(err)?.is_none_or(|(_, _, at)| now - at >= 600);
    let (date, hour) = (today(), schedule::format_local(now).get(11..13).and_then(|h| h.parse::<u32>().ok()).unwrap_or(0));
    let cooling = |failed: &HashMap<String, i64>, key: &str| failed.get(key).is_some_and(|t| now - t < 600);
    for r in role::list(&app.dir).map_err(err)? {
        if app.running.lock().map_err(err)?.contains_key(&r.slug) {
            continue;
        }
        let (thread, pending, last_at, summary) = {
            let db = app.db.lock().map_err(err)?;
            let thread = db.main_thread(&r.slug).map_err(err)?;
            let upto = db.digested(thread).map_err(err)?;
            let history = db.history(thread).map_err(err)?;
            let last_at = history.last().map_or(0, |m| m.created_at);
            let pending: Vec<Message> = history.into_iter().filter(|m| m.id > upto).take(life::DIGEST_BATCH).collect();
            (thread, pending, last_at, db.summary(thread).map_err(err)?.unwrap_or_default().1)
        };
        let users = pending.iter().filter(|m| m.sender == "user").count();
        let key = format!("{}:digest", r.slug);
        if users > 0 && (idle || (users >= 10 && cfg.background().is_some())) && !cooling(failed, &key) {
            let upto = pending.last().map_or(0, |m| m.id);
            match background!(app, &cfg, |c| life::digest(&c, &app.dir, &r.slug, &r.name, &pending)) {
                Ok(_) => app.db.lock().map_err(err)?.set_digested(thread, upto).map_err(err)?,
                Err(_) => {
                    failed.insert(key, now);
                }
            }
            return Ok(());
        }
        let key = format!("{}:day", r.slug);
        if hour >= 6 && last_at > 0 && now - last_at < 3 * 86400 && life::day(&app.dir, &r.slug, &date).is_empty() && !cooling(failed, &key) {
            let persona = role::persona(&app.dir, &r.slug).map_err(err)?;
            let profile = context::user_profile(&app.dir);
            let time = context::now_local();
            if background!(app, &cfg, |c| life::plan_day(&c, &app.dir, &r.slug, &r.name, &persona.role.prompt, &profile, &summary, &date, &time)).is_err() {
                failed.insert(key, now);
            }
            return Ok(());
        }
    }
    Ok(())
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
fn plan(app: State<App>, role: String) -> Vec<String> {
    yorishiro_core::tool::open_plan(&app.dir, &role).lines().map(Into::into).collect()
}

// 参数是界面传过来的各个字段，Tauri 命令按名字取，拆成结构体反而要界面那边一起改
#[allow(clippy::too_many_arguments)]
#[tauri::command]
async fn send(
    handle: AppHandle,
    app: State<'_, App>,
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
    let persona = role::persona(&app.dir, &role).map_err(err)?;
    let role = &persona.role;
    // 排到了才开始：用户这句话也是排到了才存，免得插到前一轮的回复前面
    let _turn = app.turn.lock().await;
    let cancel = Arc::new(Cancel::default());
    app.running.lock().map_err(err)?.insert(role.slug.clone(), cancel.clone());
    let _running = Running(&app, role.slug.clone());
    let cfg = config::load(&app.dir).and_then(|c| c.with_model(model.as_deref())).map_err(err)?;
    // 模型没标可以开关思考，就一个字都不多发
    let switchable = cfg.models.iter().any(|m| m.thinking && m.model == cfg.model && m.base_url == cfg.base_url);
    let cfg = cfg.with_thinking(thinking.filter(|_| switchable));

    // 外面接进来的工具：清单有缓存，第一次或过期了才真的去问
    let (mcp_tools, _) = mcp::catalog(&cfg.mcp, false).await;

    // 锁只在同步段内持有，不跨 await
    let (thread, messages, job, attached, preload) = {
        let db = app.db.lock().map_err(err)?;
        let thread = db.main_thread(&role.slug).map_err(err)?;
        if images.len() > library::MAX_UPLOADS {
            return Err(format!("一次最多发 {} 张图片", library::MAX_UPLOADS));
        }
        let paths = images.iter().enumerate().map(|(n, data)| library::save_upload(&app.dir, &role.slug, data, n)).collect::<yorishiro_core::Result<Vec<_>>>().map_err(err)?;
        let sent = db.append(thread, "user", &text).map_err(err)?;
        if !paths.is_empty() {
            db.set_images(sent.id, &paths).map_err(err)?;
        }
        let history = db.history(thread).map_err(err)?;
        let (messages, budget) = prepare(&app, &db, &cfg, &persona, thread, &history, cfg.history_budget)?;
        let upto = db.summary(thread).map_err(err)?.map_or(0, |s| s.0);
        // 用户最近发来的图：她画图时可以拿来当参考图。和发给模型看的是同一条（见 context）
        let attached = history.iter().rev().find(|m| m.in_context && m.sender == "user" && !m.images.is_empty()).map(|m| m.images.clone()).unwrap_or_default();
        let preload = recent_tool_groups(&history);
        // 有没有挤出窗口、该概括进摘要的消息。回复之后再去做
        (thread, messages, memory::job(&db, thread, context::live(&history, upto), budget).map_err(err)?, attached, preload)
    };

    let ask = Ask { edit: Mutex::new(None), pending: &app.pending, channel: &on_event, dir: &app.dir };
    let spawner = Spawner { handle: handle.clone(), role: role.slug.clone(), model: model.clone() };
    // 工具按需加载：闲聊时只带核心工具，办事时模型自己 load_tools；最近用过的分组先带上
    let tools = Tools::new(&cfg, &app.images, &ask, &app.dir).for_role(&role.slug).in_background(&spawner).with_mcp(&mcp_tools).with_attached(&attached).lazy(&preload);
    let definitions = tools.definitions();
    let outcome = agent::respond(
        &cfg,
        messages,
        &definitions,
        &cancel,
        tools,
        |event| {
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
        },
    )
    .await
    .map_err(err)?;
    // 一个字都没说就被停止：不存，也不发 Done
    if outcome.text.is_empty() {
        return Ok(());
    }

    let message = {
        let db = app.db.lock().map_err(err)?;
        let mut message = db.append(thread, "assistant", &outcome.text).map_err(err)?;
        db.add_tool_calls(message.id, &outcome.calls).map_err(err)?;
        // 选了哪个就记哪个：同一个模型配了两个名字（比如带不带思考）时，按名字分得开
        message.model = model.clone().unwrap_or_else(|| model_name(&cfg));
        db.set_model(message.id, &message.model).map_err(err)?;
        message.tools = outcome.calls;
        if !outcome.thinking.is_empty() {
            db.set_thinking(message.id, &outcome.thinking).map_err(err)?;
            message.thinking = outcome.thinking;
        }
        message
    };
    let (id, reply) = (message.id, message.content.clone());
    on_event.send(StreamEvent::Done { message }).map_err(err)?;

    // 回复已经交出去了，下面几件事放到后台，不让用户等。用后台模型，不通再退回主模型（见 helpers）
    if let Some(job) = job.filter(|_| !app.consolidating.swap(true, Ordering::SeqCst)) {
        let (handle, cfg, name) = (handle.clone(), cfg.clone(), role.name.clone());
        tauri::async_runtime::spawn(async move {
            let app = handle.state::<App>();
            // 概括失败就算了，这批消息下一轮还会再试
            if let Ok(summary) = background!(app, &cfg, |c| memory::summarize(&c, &name, &job)) {
                if let Ok(db) = app.db.lock() {
                    let _ = memory::apply(&db, &job, &summary);
                }
            }
            app.consolidating.store(false, Ordering::SeqCst);
        });
    }
    if cfg.suggest {
        let (handle, cfg, slug, name) = (handle.clone(), cfg.clone(), role.slug.clone(), role.name.clone());
        let history = app.db.lock().map_err(err)?.history(thread).map_err(err)?;
        tauri::async_runtime::spawn(async move {
            let app = handle.state::<App>();
            // 猜不出来、调用失败都当作没有提示
            if let Ok(text) = background!(app, &cfg, |c| suggest::suggest(&c, &name, &history)) {
                if !text.is_empty() {
                    let _ = handle.emit("suggested", Suggested { role: slug, after: id, text });
                }
            }
        });
    }
    if cfg.judge {
        // 只判断情绪，反映到立绘上。不再查底线：误判多，标错了的回复就不再发给模型
        tauri::async_runtime::spawn(async move {
            let app = handle.state::<App>();
            // 判定失败（模型不通等）就当没发生，不打扰对话
            let Ok(verdict) = background!(app, &cfg, |c| judge::judge(&c, &[], &text, &reply)) else { return };
            let _ = handle.emit("judged", Judged { id, mood: verdict.mood });
        });
    }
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
    let db = Db::open(&dir.join("yorishiro.db")).expect("无法打开数据库");
    let images = ImageServer::new(&dir);

    tauri::Builder::default()
        .manage(App {
            dir,
            db: Mutex::new(db),
            images,
            running: Mutex::default(),
            turn: Default::default(),
            windows: AtomicU64::new(0),
            pending: Pending::default(),
            consolidating: AtomicBool::new(false),
            jobs: AtomicU64::new(0),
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
            save_user_profile,
            save_config,
            test_connection,
            history,
            previews,
            context_usage,
            plan,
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
            library,
            open_library_item,
            image_status,
            image_start,
            image_stop,
            generate_image
        ])
        // 窗口大小记在数据目录的 window 文件里，下次打开照着来
        .setup(|app| {
            let saved = std::fs::read_to_string(app.state::<App>().dir.join(WINDOW_FILE)).ok().and_then(|t| {
                let (w, h) = t.trim().split_once(' ')?;
                Some((w.parse::<f64>().ok()?, h.parse::<f64>().ok()?))
            });
            if let (Some((w, h)), Some(window)) = (saved, app.get_webview_window("main")) {
                let _ = window.set_size(tauri::LogicalSize::new(w.max(640.0), h.max(420.0)));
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
            // 定时任务：每二十秒看一次有没有到点的。刚启动时先看一次，把应用关着时错过的补上
            let handle = app.handle().clone();
            let (mut greeted, mut calendar, mut failed) = (0i64, (0i64, vec![]), HashMap::new());
            std::thread::spawn(move || loop {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
                for entry in schedule::take_due(&handle.state::<App>().dir, now) {
                    // 一条失败（模型不通等）不影响下一条；失败的那条已经从清单里拿掉了，至少发个通知
                    if let Err(e) = tauri::async_runtime::block_on(fire(&handle, &entry)) {
                        log_error(&handle.state::<App>().dir, &format!("定时任务失败（{}）：{e}", entry.text));
                        notify("Yorishiro", &entry.text);
                    }
                }
                if let Err(e) = tauri::async_runtime::block_on(proactive(&handle, now, &mut greeted, &mut calendar)) {
                    log_error(&handle.state::<App>().dir, &format!("主动开口失败：{e}"));
                }
                // 整理记忆、写她的一天：可能要一两分钟，放在最后
                if let Err(e) = tauri::async_runtime::block_on(tend(&handle, now, &mut failed)) {
                    log_error(&handle.state::<App>().dir, &format!("后台整理失败：{e}"));
                }
                std::thread::sleep(std::time::Duration::from_secs(20));
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::Resized(size) = event {
                // 最小化时有的系统会报 0×0，不记
                // 只记主窗口的；多开的窗口大小不一，不拿来当下次的默认
                if size.width > 0 && size.height > 0 && window.label() == "main" {
                    let logical = size.to_logical::<f64>(window.scale_factor().unwrap_or(1.0));
                    let _ = std::fs::write(window.state::<App>().dir.join(WINDOW_FILE), format!("{} {}", logical.width, logical.height));
                }
            }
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
