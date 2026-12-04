//! Tauri 外壳：只把前端的调用转给 yorishiro-core，不放业务逻辑。

use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use tauri::ipc::{Channel, Response};
use tauri::{AppHandle, Emitter, Manager, RunEvent, State};
use yorishiro_core::agent::{self, Cancel};
use yorishiro_core::db::{Db, Message};
use yorishiro_core::image::{self, Image, ImageRequest, ImageServer, Status};
use yorishiro_core::role::Role;
use yorishiro_core::config::{Config, Patch};
use yorishiro_core::tool::{Approver, Card, Decision, Pending, Tools};
use yorishiro_core::{config, context, judge, llm, memory, role, skill};

struct App {
    dir: PathBuf,
    db: Mutex<Db>,
    images: ImageServer,
    /// 停止当前这次生成。同一时间只有一次生成，所以一个信号就够
    cancel: Cancel,
    /// 等用户在确认卡片上回应的工具调用
    pending: Pending,
    /// 正在概括旧对话。同一时间只跑一次，免得两轮对话概括同一批消息
    consolidating: AtomicBool,
}

#[derive(Clone, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum StreamEvent {
    Delta { text: String },
    /// 工具调用的进度。status：start / ok / error / cancelled
    Tool { name: String, status: String },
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
}

/// 回复之后的检查结果，作为全局事件 `judged` 发给界面
#[derive(Clone, Serialize)]
struct Judged {
    /// 哪条回复
    id: i64,
    /// 被越过的底线的原文；非空时这条回复已经不再发给模型
    violated: Vec<String>,
    /// calm / pleased / annoyed
    mood: String,
}

#[tauri::command]
fn set_avatar(app: State<App>, slug: String, png: Vec<u8>) -> Result<(), String> {
    role::set_avatar(&app.dir, &slug, &png).map_err(err)
}

#[tauri::command]
fn resolve_confirm(app: State<App>, id: u64, decision: Decision) {
    app.pending.resolve(id, decision);
}

/// 没有生成在进行时也无妨：下一轮开始前会清掉
#[tauri::command]
fn cancel(app: State<App>) {
    app.cancel.cancel();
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

#[tauri::command]
fn open_data_dir(app: State<App>) -> Result<(), String> {
    // ponytail: 只支持 macOS；要跨平台时换 tauri-plugin-opener
    std::process::Command::new("open").arg(&app.dir).spawn().map(drop).map_err(err)
}

#[tauri::command]
fn history(app: State<App>, role: String) -> Result<Vec<Message>, String> {
    let db = app.db.lock().map_err(err)?;
    let thread = db.main_thread(&role).map_err(err)?;
    db.history(thread).map_err(err)
}

#[tauri::command]
async fn send(
    handle: AppHandle,
    app: State<'_, App>,
    role: String,
    text: String,
    // 这一轮用哪个主模型；不给就用默认的
    model: Option<String>,
    on_event: Channel<StreamEvent>,
) -> Result<(), String> {
    let persona = role::persona(&app.dir, &role).map_err(err)?;
    let role = &persona.role;
    let cfg = config::load(&app.dir).and_then(|c| c.with_model(model.as_deref())).map_err(err)?;

    // 锁只在同步段内持有，不跨 await
    let (thread, messages, job) = {
        let db = app.db.lock().map_err(err)?;
        let thread = db.main_thread(&role.slug).map_err(err)?;
        db.append(thread, "user", &text).map_err(err)?;
        let history = db.history(thread).map_err(err)?;
        // 第几轮：决定这次带哪几句台词做风格锚点
        let turn = history.iter().filter(|m| m.sender == "user").count();
        let extras = context::Extras {
            now: &context::now_local(),
            voice: &context::anchors(&persona.voice, turn),
            // 长期记忆只带索引，内容由她需要时自己用工具打开
            memory: Some(&memory::index(&app.dir)),
            summary: &db.summary(thread).map_err(err)?.map(|s| s.1).unwrap_or_default(),
            skills: &skill::index(&app.dir),
            // 用户用 /名字 指定的技能，整份放进上下文
            active_skills: &skill::active(&app.dir, &history, cfg.history_budget),
        };
        let messages = context::assemble(&role.prompt, &history, cfg.history_budget, &extras);
        // 有没有挤出窗口、该概括进摘要的消息。回复之后再去做
        (thread, messages, memory::job(&db, thread, &history, cfg.history_budget).map_err(err)?)
    };

    app.cancel.reset();
    let ask = Ask { pending: &app.pending, channel: &on_event, dir: &app.dir };
    let tools = Tools::new(&cfg, &app.images, &ask, &app.dir);
    let definitions = tools.definitions();
    let outcome = agent::respond(
        &cfg,
        messages,
        &definitions,
        &app.cancel,
        tools,
        |event| {
            let _ = match event {
                agent::Event::Delta(t) => on_event.send(StreamEvent::Delta { text: t.into() }),
                agent::Event::ToolStart { name, .. } => on_event.send(StreamEvent::Tool { name: name.into(), status: "start".into() }),
                agent::Event::ToolEnd { record, image } => {
                    if let Some(image) = image {
                        let _ = on_event.send(StreamEvent::Image { b64: image.b64.clone() });
                    }
                    on_event.send(StreamEvent::Tool { name: record.name.clone(), status: record.status.clone() })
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
        message.tools = outcome.calls;
        message
    };
    let (id, reply) = (message.id, message.content.clone());
    on_event.send(StreamEvent::Done { message }).map_err(err)?;

    // 回复已经交出去了，下面两件事放到后台，不让用户等。有办事模型就用它，通常比本地小模型稳
    let helper = cfg.worker().unwrap_or_else(|| cfg.clone());
    if let Some(job) = job.filter(|_| !app.consolidating.swap(true, Ordering::SeqCst)) {
        let (handle, helper, name) = (handle.clone(), helper.clone(), role.name.clone());
        tauri::async_runtime::spawn(async move {
            // 概括失败就算了，这批消息下一轮还会再试
            let summary = memory::summarize(&helper, &name, &job).await;
            let app = handle.state::<App>();
            if let (Ok(summary), Ok(db)) = (summary, app.db.lock()) {
                let _ = memory::apply(&db, &job, &summary);
            }
            app.consolidating.store(false, Ordering::SeqCst);
        });
    }
    if cfg.judge {
        let judge_cfg = helper;
        let limits = persona.limits;
        tauri::async_runtime::spawn(async move {
            // 判定失败（模型不通等）就当没发生，不打扰对话
            let Ok(verdict) = judge::judge(&judge_cfg, &limits, &text, &reply).await else { return };
            if !verdict.violated.is_empty() {
                if let Ok(db) = handle.state::<App>().db.lock() {
                    let _ = db.set_in_context(id, false);
                }
            }
            let _ = handle.emit("judged", Judged { id, violated: verdict.violated, mood: verdict.mood });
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
    image::generate(&app.images, &cfg.image, &req).await.map_err(err)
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
            cancel: Cancel::default(),
            pending: Pending::default(),
            consolidating: AtomicBool::new(false),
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
            save_config,
            test_connection,
            history,
            send,
            cancel,
            resolve_confirm,
            set_avatar,
            set_in_context,
            tool_image,
            open_data_dir,
            image_status,
            image_start,
            image_stop,
            generate_image
        ])
        .build(tauri::generate_context!())
        .expect("启动失败")
        // 退出时停掉本应用拉起的生图服务，不留一个占着几 GB 内存的后台进程
        .run(|app, event| {
            if let RunEvent::Exit = event {
                app.state::<App>().images.stop();
            }
        });
}
