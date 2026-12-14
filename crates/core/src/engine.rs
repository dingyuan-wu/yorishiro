//! 应用的运行时：一轮对话、她主动开口、对话之外的后台整理。界面层（src-tauri）只负责把事件推给界面、
//! 把确认卡片送过去再把用户的回答带回来，以及系统通知这类和平台有关的事。

use crate::agent::{self, Cancel, FailedTask};
use crate::background::{Job, JobOutcome, Spawn};
use crate::config::{self, Config};
use crate::context::{self, ChatMessage};
use crate::db::{Db, Message, ToolRecord};
use crate::image::{self, ImageRequest, ImageServer};
use crate::tool::{self, Approver, Card, Decision, NoApprover, Risk, Tools};
use crate::{chronicle, judge, library, life, mcp, memory, profile, role, schedule, skill, subagent, suggest};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// 推给界面的事
#[derive(Debug, Clone)]
pub enum Event {
    Maintenance(Maintenance),
    /// 她主动说了一句（后台任务做完、到点的提醒、主动开口）
    Spoke {
        role: String,
        message: Message,
    },
    /// 猜的用户下一句。`after` 是接在哪条回复后面：界面上最新的回复不是它时，这条提示已经过时了
    Suggested {
        role: String,
        after: i64,
        text: String,
    },
    /// 回复之后判断出的情绪：calm / pleased / annoyed
    Judged {
        excluded: bool,
        id: i64,
        mood: String,
    },
    /// 发一条系统通知：窗口不在前面时，到点的提醒和她主动说的话靠它让人看到
    Notify {
        title: String,
        body: String,
    },
}

#[derive(Clone, Debug, Serialize)]
pub struct Maintenance {
    role: String,
    kind: &'static str,
    stage: &'static str,
    started: u64,
    done: usize,
    total: usize,
    batch: usize,
}

// 每个角色同时只能有一个整理任务。取消时 future 会被丢弃，守卫负责收尾。
struct Progress<'a> {
    engine: &'a Engine,
    state: Maintenance,
}

impl Progress<'_> {
    fn update(&mut self, stage: &'static str) {
        self.state.stage = stage;
        let mut active = self.engine.maintenance.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(stage, "done" | "paused" | "failed" | "partial") {
            active.remove(&self.state.role);
        } else {
            active.insert(self.state.role.clone(), self.state.clone());
        }
        drop(active);
        self.engine.emit(Event::Maintenance(self.state.clone()));
    }
}

impl Drop for Progress<'_> {
    fn drop(&mut self) {
        if matches!(self.state.stage, "waiting" | "generating" | "saving") {
            self.update(if self.state.kind == "compact" || std::thread::panicking() { "failed" } else { "paused" });
        }
    }
}

pub struct Engine {
    maintenance: Mutex<HashMap<String, Maintenance>>,
    pub dir: PathBuf,
    pub db: Mutex<Db>,
    pub images: ImageServer,
    /// 正在进行和排着队的事：每一轮回复、她主动说的话、对一个角色的后台整理各占一条。
    /// 回复在排队之前就登记，排队时点停止也停得下来
    running: Mutex<Vec<Busy>>,
    /// 每次登记分配唯一编号，结束时按编号精准移除，避免同名 key 并发误删另一条守卫
    next_busy: AtomicU64,
    /// 同一角色按顺序落库，本机推理额外共享 turn。
    role_turns: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    pub turn: tokio::sync::Mutex<()>,
    emit: OnceLock<Box<dyn Fn(Event) + Send + Sync>>,
    /// 把画图这类事交到后台去做的一方（界面层设的，做完由 `run_job` 让她开口）
    jobs: OnceLock<JobHook>,
}

/// 把一件后台任务（哪个角色的，做什么）交出去
type JobHook = Box<dyn Fn(&str, Job) + Send + Sync>;

/// 她主动开口时，画图交到后台：先说一句，图画好了再发。不在排队的锁里等画完
struct Deferred<'a>(&'a Engine, &'a str);
impl Spawn for Deferred<'_> {
    fn spawn(&self, job: Job) {
        if let Some(f) = self.0.jobs.get() {
            f(self.1, job);
        }
    }
}

fn quick(cfg: &Config) -> Config {
    cfg.quick()
}

/// 后台的事依次试哪些模型：配了后台模型先用它，不通、被拒了退回主模型。
/// 本机端点与主对话共用推理锁。
fn helpers(cfg: &Config) -> Vec<(Config, bool)> {
    let mut out: Vec<(Config, bool)> = cfg
        .background()
        .map(|c| {
            let local = agent::is_local_url(&c.base_url);
            (c, local)
        })
        .into_iter()
        .collect();
    out.push((quick(cfg), agent::is_local_url(&cfg.base_url)));
    out
}

/// 用 `helpers` 依次试，直到有一个成功：`background!(engine, cfg, |c| 某个返回 Future<Result> 的表达式)`。
/// 每次失败记进 error.log
macro_rules! background {
    ($engine:expr, $cfg:expr, |$c:ident| $body:expr) => {{
        let mut out = Err(String::from("没有可用的模型"));
        for ($c, local) in helpers($cfg) {
            let _turn = if local { Some($engine.turn.lock().await) } else { None };
            out = match tokio::time::timeout(BACKGROUND_TIMEOUT, $body).await {
                Ok(r) => r.map_err(|e| e.to_string()),
                Err(_) => Err(format!("{} 秒没有回完", BACKGROUND_TIMEOUT.as_secs())),
            };
            match &out {
                Ok(_) => break,
                Err(e) => $engine.log_error(&format!("后台模型 {} 出错：{e}", $c.model)),
            }
        }
        out
    }};
}

/// 配置里叫什么名字的模型。几个名字指向同一个模型时取第一个
fn model_name(cfg: &Config) -> String {
    cfg.models.iter().find(|m| m.model == cfg.model && m.base_url == cfg.base_url).map_or_else(|| cfg.model.clone(), |m| m.name.clone())
}

/// 最近几条消息里用过的工具分组：下一轮预先加载。
/// 角色通道只看 `in_context` 的消息（绝不感知旁白用过的工具）；旁白通道同时看自己的记录。
fn recent_tool_groups_filtered(history: &[Message], include_narrator: bool) -> Vec<String> {
    tool::recent_groups(history.iter().rev().filter(|m| m.in_context || (include_narrator && m.channel == "narrator")).take(6).flat_map(|m| &m.tools))
}

fn recent_tool_groups(history: &[Message]) -> Vec<String> {
    recent_tool_groups_filtered(history, false)
}

/// 最近几条消息里有没有读过本机数据、网页（读到的东西还在上下文里，这一轮按读过算），
/// 和用户给过、结果里出现过的网址（这些之后可以直接去）。
/// 角色通道只看 `in_context` 的消息，旁白通道同时看自己的记录。
fn recent_taint_filtered(history: &[Message], include_narrator: bool) -> (bool, bool, Vec<String>) {
    let recent: Vec<&Message> = history.iter().rev().filter(|m| m.in_context || (include_narrator && m.channel == "narrator")).take(6).collect();
    let (local, web) = tool::taint(recent.iter().flat_map(|m| &m.tools));
    let mut urls: Vec<String> = recent.iter().filter(|m| m.sender == "user").flat_map(|m| tool::urls_in(&m.content)).collect();
    // 帮手可能读过本机文件，不把它的输出里的网址自动放进白名单
    urls.extend(recent.iter().flat_map(|m| &m.tools).filter(|t| t.status == "ok" && t.name != "delegate").flat_map(|t| tool::urls_in(&t.result)));
    (local, web, urls)
}

fn recent_taint(history: &[Message]) -> (bool, bool, Vec<String>) {
    recent_taint_filtered(history, false)
}

/// 今天的日期，YYYY-MM-DD（本地时间）
fn today() -> String {
    context::now_local().chars().take(10).collect()
}

fn hour(now: i64) -> u32 {
    schedule::format_local(now).get(11..13).and_then(|h| h.parse().ok()).unwrap_or(0)
}

/// 她主动开口时带多少 token 的历史原文。说一两句话用不着整个窗口；本机模型换过角色后缓存常常没了，
/// 带满两万多 token 要处理一分多钟，带这么多二十秒上下。更早的事靠摘要和记忆
const SPEAK_BUDGET: usize = 4000;

/// 她主动开口时谁来点确认：只放行列出来的工具，别的一律拒绝
struct Allow(&'static [&'static str]);
impl Approver for Allow {
    async fn ask(&self, card: Card) -> Decision {
        if self.0.contains(&card.tool.as_str()) {
            Decision::Approve
        } else {
            Decision::Deny
        }
    }
}

enum Activity {
    Turn,
    Automatic,
    Exclusive,
}

/// 正在进行或排着队的一件事
struct Busy {
    id: u64,
    slug: String,
    /// 界面停止它时用的编号。她主动说的话、后台整理用 `speak:`、`tend:` 开头的编号，界面停不了
    key: String,
    cancel: Arc<Cancel>,
    activity: Activity,
}

/// 一件事进行期间占着这个角色，结束时（包括出错提前返回）按唯一编号放开
struct Running<'a>(&'a Engine, u64);
impl Drop for Running<'_> {
    fn drop(&mut self) {
        if let Ok(mut m) = self.0.running.lock() {
            m.retain(|b| b.id != self.1);
        }
    }
}

/// 手动压缩时最多先整理几段（一段最多一天、`life::DIGEST_BATCH` 条）；没整理完的下次再压
const COMPACT_ROUNDS: usize = 10;

/// 后台的一次模型调用最多等多久。本机模型卡在半路时不能一直占着队
const BACKGROUND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);
/// 她主动说一句最多等多久（可能要先画一张图）
const SPEAK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(900);

/// 下一次发给模型的上下文由哪几部分组成、各有多大
#[derive(Serialize)]
pub struct ContextUsage {
    /// （名字，大小），大小是估算的 token 数，和对话原文上限是同一个算法
    pub parts: Vec<(&'static str, usize)>,
    /// 这一轮对话原文的上限：配置的预算，总量快到上限时会更小
    pub budget: usize,
    /// 全部内容的上限
    pub limit: usize,
    /// 手动压缩能压掉多少条
    pub compactable: usize,
    /// 历史里有几条还在窗口里、一共几条（都只算会发给模型的）
    pub in_window: usize,
    pub messages: usize,
}

/// 回复交出去之后在后台做的几件事：整理已经挤出窗口的那一段、猜下一句、判断情绪
pub struct AfterReply {
    limits: Vec<String>,
    cfg: Config,
    slug: String,
    name: String,
    /// 这条回复的编号、用户说的那句、她回的那句
    id: i64,
    text: String,
    reply: String,
    /// 猜下一句要用的历史；不猜时为空
    history: Option<Vec<Message>>,
    /// 有消息挤出了窗口还没整理过：只传对话线编号，真正跑整理时拿到排他守卫再现查库，
    /// 避免在回复结束到后台整理启动之间角色被清空或已被别人整理后拿旧快照把数据写回来
    tidy_thread: Option<i64>,
}

impl AfterReply {
    pub async fn run(self, engine: &Engine) {
        let Self { cfg, slug, name, id, text, reply, history, tidy_thread, limits } = self;
        // 人物底线只给本机模型。合并建议和检查时仍只发一次请求。
        let mut reviewer = cfg.clone();
        if cfg.judge && !limits.is_empty() && agent::is_local_url(&cfg.base_url) && cfg.background().is_some_and(|c| !agent::is_local_url(&c.base_url)) {
            reviewer.background_model.clear();
        }
        let local_limits = |c: &Config| if agent::is_local_url(&c.base_url) { limits.as_slice() } else { &[] };
        let judged = |verdict: judge::Verdict| {
            let excluded = !verdict.violated.is_empty()
                && engine.db.lock().map_err(err).and_then(|db| db.exclude_reviewed(id, &reply).map_err(err)).unwrap_or_else(|e| {
                    engine.log_error(&e);
                    false
                });
            engine.emit(Event::Judged { id, mood: verdict.mood, excluded });
        };
        let summarize = async {
            let Some(thread) = tidy_thread else { return };
            let _ = engine
                .automatic(&slug, async {
                    let stretch = engine.db.lock().map_err(err)?.digest_batch(thread).map_err(err)?;
                    if stretch.iter().any(|m| m.sender == "user" && m.in_context) {
                        engine.digest(&cfg, &slug, &name, thread, &stretch).await?;
                    }
                    Ok(())
                })
                .await;
        };
        let guess = async {
            let Some(history) = &history else { return };
            // 猜不出来、调用失败都当作没有提示
            let result = if cfg.judge {
                background!(engine, &reviewer, |c| suggest::with_mood(&c, &name, history, local_limits(&c))).map(|(text, verdict)| {
                    judged(verdict);
                    text
                })
            } else {
                background!(engine, &cfg, |c| suggest::suggest(&c, &name, history))
            };
            if let Ok(text) = result {
                if !text.is_empty() {
                    engine.emit(Event::Suggested { role: slug.clone(), after: id, text });
                }
            }
        };
        let judge = async {
            if !cfg.judge || history.is_some() {
                return;
            }
            if let Ok(verdict) = background!(engine, &reviewer, |c| judge::judge(&c, local_limits(&c), &text, &reply)) {
                judged(verdict);
            }
        };
        futures_util::future::join3(summarize, guess, judge).await;
    }
}

/// 后台循环在两次之间记着的东西
#[derive(Default)]
pub struct Ticker {
    /// 这次启动里已经为哪条用户消息开过口（隔了一阵没说话那种）
    greeted: i64,
    /// 今天的日程，和上次去读的时间
    calendar: (i64, Vec<(i64, String)>),
}

/// 后台整理的循环在两次之间记着的东西：哪件整理什么时候失败过，十分钟内不再试
#[derive(Default)]
pub struct Tidy {
    failed: HashMap<String, i64>,
}

/// 用户停下来之后等多久再主动开口：四十分钟到两个小时之间，按那条消息的编号定。
/// 同一条消息每次算出来都一样，应用重启了也不会重新计时
fn greet_gap(id: i64) -> i64 {
    (40 + (id * 37).rem_euclid(80)) * 60
}

/// 主动开口每个角色每天最多几次。到点的提醒、后台任务做完的转述不算
const DAILY_SPEAKS: u32 = 10;

/// 今天主动开过哪些口，存在 `life/today.json`，换了一天就重来。重启应用也不会重复问候、重复提醒
#[derive(Default, Serialize, Deserialize)]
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
        if t.date == date {
            t
        } else {
            Today { date, ..Default::default() }
        }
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

impl Engine {
    pub fn new(dir: PathBuf) -> crate::Result<Self> {
        let db = Db::open(&dir.join("yorishiro.db"))?;
        Ok(Self {
            images: ImageServer::new(&dir),
            dir,
            db: Mutex::new(db),
            running: Mutex::default(),
            maintenance: Mutex::default(),
            next_busy: AtomicU64::new(1),
            turn: Default::default(),
            role_turns: Default::default(),
            emit: OnceLock::new(),
            jobs: OnceLock::new(),
        })
    }

    pub fn maintenance(&self, slug: &str) -> Option<Maintenance> {
        self.maintenance.lock().unwrap_or_else(|e| e.into_inner()).get(slug).cloned()
    }

    fn progress(&self, slug: &str, kind: &'static str, total: usize) -> Progress<'_> {
        let started = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
        Progress { engine: self, state: Maintenance { role: slug.into(), kind, started, total, done: 0, batch: 0, stage: "waiting" } }
    }

    /// 事件交给谁推给界面。只设一次
    pub fn on_event(&self, f: impl Fn(Event) + Send + Sync + 'static) {
        let _ = self.emit.set(Box::new(f));
    }

    /// 后台任务交给谁去起（参数是角色和要做的事）。只设一次
    pub fn on_job(&self, f: impl Fn(&str, Job) + Send + Sync + 'static) {
        let _ = self.jobs.set(Box::new(f));
    }

    fn emit(&self, event: Event) {
        if let Some(f) = self.emit.get() {
            f(event);
        }
    }

    /// 后台出的错记到 `~/.yorishiro/error.log`，没人看着的时候失败了也查得到
    pub fn log_error(&self, msg: &str) {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        static LOCK: Mutex<()> = Mutex::new(());
        let Ok(_lock) = LOCK.lock() else { return };
        let path = self.dir.join("error.log");
        if path.is_symlink() {
            return;
        }
        if path.metadata().is_ok_and(|m| m.len() >= 1024 * 1024) && std::fs::rename(&path, self.dir.join("error.log.1")).is_err() {
            return;
        }
        let category = [
            "后台模型",
            "压缩前整理",
            "后台画图",
            "主动转述",
            "主动开口转述",
            "主动开口",
            "定时任务",
            "后台整理",
            "读日历",
            "后台任务",
            "文档归属",
            "后台循环",
        ]
        .into_iter()
        .find(|prefix| msg.starts_with(prefix))
        .unwrap_or("应用");
        if let Ok(mut f) = std::fs::OpenOptions::new().mode(0o600).create(true).append(true).open(path) {
            let _ = writeln!(f, "{} {}失败", context::now_local(), category);
        }
    }

    /// 下一轮开头的工具说明有多大（估算 token）：按需加载，只算核心工具和最近用过的分组
    fn definitions_size(&self, cfg: &Config, history: &[Message]) -> usize {
        // 外面接进来的工具只算已经问到手的，这里不联网
        let mcp_tools = mcp::cached(&cfg.mcp);
        let preload = recent_tool_groups(history);
        let tools = Tools::new(cfg, &self.images, &NoApprover, &self.dir).with_mcp(&mcp_tools).lazy(&preload);
        tools.definitions().iter().map(|t| context::estimate_tokens(&t.to_string())).sum()
    }

    /// 拼出这一轮发给模型的消息，和这一轮历史实际能用的预算。
    /// `budget` 是这次最多带多少 token 的历史原文：正常对话用配置里的，她主动开口时用得少
    fn prepare(
        &self,
        db: &Db,
        cfg: &Config,
        persona: &role::Persona,
        thread: i64,
        history: &[Message],
        budget: usize,
    ) -> Result<(Vec<ChatMessage>, usize), String> {
        let role = &persona.role;
        // 第几轮：决定这次带哪几句台词做风格锚点（只算进入角色上下文的消息，旁白指令不影响）
        let turn = db.context_counts(thread, 0).map_err(err)?.2;
        let (upto, summary) = db.summary(thread).map_err(err)?.unwrap_or_default();
        // 已经概括进摘要的不再带原文（手动压缩之后，窗口从这里开始）
        let live = context::live(history, upto);
        let extra_rules = profile::load_rules(&self.dir);
        let extras = context::Extras {
            now: &context::now_local(),
            voice: &context::anchors(&persona.voice, turn, live),
            profile: &profile::load(&self.dir),
            // 长期记忆只带索引，内容由她需要时自己用工具打开
            memory: Some(&memory::index(&memory::dir(&self.dir, &role.slug))),
            summary: &summary,
            skills: &skill::index(&self.dir),
            // 用户用 /名字 指定的技能，整份放进上下文
            active_skills: &skill::active(&self.dir, live, cfg.history_budget),
            abilities: &Tools::new(cfg, &self.images, &NoApprover, &self.dir).with_mcp(&mcp::cached(&cfg.mcp)).abilities(),
            plan: &tool::open_plan(&self.dir, &role.slug),
            life: &life::note(&self.dir, &role.slug, &today()),
            chronicle: chronicle::any(&chronicle::dir(&self.dir, &role.slug)),
            extra_rules: &extra_rules,
        };
        // 历史之外的内容有多大；加上历史超过总上限的话，这一轮少带些历史，免得请求被模型拒绝
        let fixed: usize = context::assemble(&role.prompt, &[], 0, &extras)
            .iter()
            .map(|m| context::estimate_tokens(&m.content) + context::estimate_tokens(&m.skills))
            .sum::<usize>()
            + self.definitions_size(cfg, history);
        let budget = context::fit_budget(budget, cfg.context_limit, fixed);
        Ok((context::assemble(&role.prompt, live, budget, &extras), budget))
    }

    /// 为 `@旁白` 或「画这一段」组装上下文（非角色扮演）：系统提示词 + 角色外貌设定 + 记忆索引 + 最近的剧情消息。
    /// - `up_to_message_id` 给出时截断到该条消息为止（让「画这一段」严格还原当时的场景与衣着）；
    /// - `include_narrator` 为真时带上最近的旁白指令与回复，便于连续微调。
    ///
    /// 返回 `(消息列表, 角色外貌设定, 长期记忆索引)`。
    fn prepare_narrator_context(
        &self,
        cfg: &Config,
        persona: &role::Persona,
        history: &[Message],
        up_to_message_id: Option<i64>,
        include_narrator: bool,
        draft: bool,
    ) -> (Vec<ChatMessage>, String, String) {
        let role = &persona.role;
        let looks = agent::section(&role.prompt, "Pictures");
        let mem_idx = memory::index(&memory::dir(&self.dir, &role.slug));
        let mut sys = format!(
            "{system}\n\nCurrent local time: {now}\nCharacter in this story: {role_name}",
            system = if draft { prompt!("image-draft") } else { agent::NARRATOR_SPEAK_PROMPT },
            now = context::now_local(),
            role_name = role.name
        );
        if !looks.is_empty() {
            sys.push_str(&format!(
                "\n\nCharacter appearance (for pictures/descriptions involving {role_name}):\n{looks}",
                role_name = role.name,
                looks = looks
            ));
        }
        if !mem_idx.is_empty() {
            sys.push_str(&format!("\n\nMemory index (includes drawing rules if any):\n{mem_idx}"));
        }
        if include_narrator {
            sys.push_str("\n\n");
            sys.push_str(prompt!("context", "Narrator messages"));
        }
        let filtered: Vec<&Message> = history
            .iter()
            .filter(|m| up_to_message_id.is_none_or(|upto| m.id <= upto))
            .filter(|m| m.in_context || (include_narrator && m.channel == "narrator") || Some(m.id) == up_to_message_id)
            .collect();
        let fixed = context::estimate_tokens(&sys) + 1200;
        let budget = context::fit_budget(cfg.history_budget.min(6000), cfg.context_limit, fixed);
        let mut used = 0usize;
        let mut kept: Vec<&Message> = vec![];
        for &m in filtered.iter().rev() {
            let cost = context::estimate_tokens(&m.content) + 16;
            if !kept.is_empty() && used + cost > budget {
                break;
            }
            used += cost;
            kept.push(m);
        }
        kept.reverse();
        let latest_img_id = kept.iter().rev().find(|m| m.sender == "user" && !m.images.is_empty()).map(|m| m.id);
        let mut msgs = Vec::with_capacity(kept.len() + 1);
        msgs.push(ChatMessage::new("system", sys));
        for m in kept {
            let role_tag = if m.sender == "user" { "user" } else { "assistant" };
            let content = if m.channel == "narrator" {
                if m.sender == "user" {
                    format!("[旁白指令] {}", m.content)
                } else {
                    // 不给历史 assistant 旁白回复加 [旁白] 前缀，防止模型在下一轮模仿输出重复标签
                    agent::strip_narrator_prefix(&m.content).to_string()
                }
            } else {
                m.content.clone()
            };
            let mut cm = ChatMessage::new(role_tag, content);
            cm.id = Some(m.id);
            if Some(m.id) == latest_img_id {
                cm.images = m.images.iter().filter(|p| Path::new(p).is_file()).cloned().collect();
            }
            msgs.push(cm);
        }
        (msgs, looks, mem_idx)
    }

    pub fn context_usage(&self, role: &str) -> Result<ContextUsage, String> {
        let persona = role::persona(&self.dir, role).map_err(err)?;
        let cfg = config::load(&self.dir).map_err(err)?;
        let size = context::estimate_tokens;
        let db = self.db.lock().map_err(err)?;
        let thread = db.main_thread(role).map_err(err)?;
        let history = db.context_history(thread, i64::MAX, cfg.history_budget).map_err(err)?;
        let tools = self.definitions_size(&cfg, &history);
        let (upto, summary) = db.summary(thread).map_err(err)?.unwrap_or_default();
        let live = context::live(&history, upto);
        let skills = size(&skill::index(&self.dir)) + skill::active(&self.dir, live, cfg.history_budget).iter().map(|s| size(&s.1)).sum::<usize>();
        let mut parts = vec![
            ("人设", size(&persona.role.prompt) + size(&context::platform_rules(&profile::load_rules(&self.dir)))),
            ("用户档案", size(&profile::load(&self.dir))),
            ("记忆索引", size(&memory::index(&memory::dir(&self.dir, &persona.role.slug)))),
            ("对话摘要", size(&summary)),
            ("技能", skills),
            ("工具说明", tools),
        ];
        let budget = context::fit_budget(cfg.history_budget, cfg.context_limit, parts.iter().map(|p| p.1).sum());
        let window: Vec<_> = live[context::window_start(live, budget)..].iter().filter(|m| m.in_context).collect();
        parts.push(("对话原文", window.iter().map(|m| size(&m.content)).sum()));
        let (messages, live_count, _) = db.context_counts(thread, upto).map_err(err)?;
        Ok(ContextUsage { parts, budget, limit: cfg.context_limit, in_window: window.len(), messages, compactable: live_count.saturating_sub(memory::KEEP) })
    }

    /// 手动压缩：除了最近几条，之前的对话不再带原文，靠摘要和完整记录。
    /// 压之前先把还没整理过的整理掉（一天一段地来），整理不到的不压。返回压了多少条；没什么可压的返回 0。
    pub async fn compact(&self, role: &str) -> Result<usize, String> {
        let persona = role::persona(&self.dir, role).map_err(err)?;
        let (slug, name) = (persona.role.slug, persona.role.name);
        let cfg = config::load(&self.dir).map_err(err)?;
        let Some(_running) = self.try_hold_exclusive(&slug, format!("tend:{slug}"))? else {
            return Err("她正在回复或者在整理，稍后再试".into());
        };
        let (thread, upto, target) = {
            let db = self.db.lock().map_err(err)?;
            let thread = db.main_thread(&slug).map_err(err)?;
            let upto = db.summary(thread).map_err(err)?.map_or(0, |s| s.0);
            let Some(target) = db.compact_target(thread, upto).map_err(err)? else { return Ok(0) };
            (thread, upto, target)
        };
        let total = self.db.lock().map_err(err)?.thread_counts(thread, upto, target).map_err(err)?.1;
        let mut progress = self.progress(&slug, "compact", total);
        progress.update("waiting");
        for _ in 0..COMPACT_ROUNDS {
            let stretch = {
                let db = self.db.lock().map_err(err)?;
                let digested = db.digested(thread).map_err(err)?;
                progress.state.done = db.thread_counts(thread, upto, digested.min(target)).map_err(err)?.1;
                if digested >= target {
                    break;
                }
                db.digest_batch(thread).map_err(err)?
            };
            if let Err(e) = self.digest_batch(&cfg, &name, thread, &stretch, &mut progress).await {
                // 已经整理好的那部分照样压掉
                self.log_error(&format!("压缩前整理 {slug} 失败：{e}"));
                break;
            }
        }
        let db = self.db.lock().map_err(err)?;
        let cut = target.min(db.digested(thread).map_err(err)?);
        let n = db.thread_counts(thread, upto, cut).map_err(err)?.1;
        if n == 0 {
            return Err("整理没有成功，对话没有动".into());
        }
        let summary = db.summary(thread).map_err(err)?.unwrap_or_default().1;
        db.set_summary(thread, cut, &summary).map_err(err)?;
        drop(db);
        progress.state.done = n;
        progress.update(if cut == target { "done" } else { "partial" });
        Ok(n)
    }

    /// 整理一段（见 `life::stretch`）：一次调用写长期记忆、完整记录、摘要和她的状态，再记下整理到了哪。
    /// 调用方负责占着这个角色，免得同时整理两次、或者整理到一半被清空
    async fn digest(&self, cfg: &Config, slug: &str, name: &str, thread: i64, stretch: &[Message]) -> Result<(), String> {
        let mut progress = self.progress(slug, "memory", stretch.len());
        let result = self.digest_batch(cfg, name, thread, stretch, &mut progress).await;
        if result.is_ok() {
            progress.state.done = stretch.len();
            progress.update("done");
        } else {
            progress.update("failed");
        }
        result
    }

    async fn digest_batch(&self, cfg: &Config, name: &str, thread: i64, stretch: &[Message], progress: &mut Progress<'_>) -> Result<(), String> {
        let Some(last) = stretch.last().map(|m| m.id) else { return Ok(()) };
        progress.state.batch = stretch.len();
        progress.update("waiting");
        let summary = self.db.lock().map_err(err)?.summary(thread).map_err(err)?.unwrap_or_default().1;
        let out = background!(self, cfg, |c| {
            progress.update("generating");
            life::digest(&c, &self.dir, &progress.state.role, name, &summary, stretch)
        })?;
        progress.update("saving");
        let db = self.db.lock().map_err(err)?;
        db.commit_digest(thread, last, out.summary.as_deref()).map_err(err)?;
        Ok(())
    }

    /// 重置和一个角色的对话：消息、工具调用记录、摘要和任务清单都清掉；`memory` 为真时连她的长期记忆（包括完整记录）、
    /// 她的日子和状态一起。删了就找不回来。她产出的图片和文件留在磁盘上，定时任务也不动。返回删了几条消息
    pub fn reset_role(&self, role: &str, memory: bool) -> Result<usize, String> {
        // 目录名要是真的角色，免得界面传别的东西进来删错地方
        let slug = role::persona(&self.dir, role).map_err(err)?.role.slug;
        // 原子占位直至清空完成：既拦住正在跑的回复/整理，也防清空期间新的回复或后台整理并发写回旧数据
        let Some(_running) = self.try_hold_exclusive(&slug, format!("tend:{slug}"))? else {
            return Err("她正在回复或者在整理，等一会儿再清".into());
        };
        let db = self.db.lock().map_err(err)?;
        let thread = db.main_thread(&slug).map_err(err)?;
        if db.has_running_jobs(thread).map_err(err)? {
            return Err("仍有后台任务，请先等待完成或取消".into());
        }
        let n = db.clear(thread).map_err(err)?;
        let _ = std::fs::remove_file(tool::plan_file(&self.dir, &slug));
        if memory {
            // 她的日子和心情、惦记的事也是跟着这段关系来的，一起清
            for dir in [memory::dir(&self.dir, &slug), life::dir(&self.dir, &slug)] {
                if dir.exists() {
                    std::fs::remove_dir_all(dir).map_err(err)?;
                }
            }
        }
        Ok(n)
    }

    pub fn create_role(&self, slug: &str, files: &[(String, String)], restore: bool) -> Result<(), String> {
        let _guard = self.try_hold_exclusive(slug, format!("create:{slug}"))?.ok_or("角色正忙")?;
        let db = self.db.lock().map_err(err)?;
        let prior = tool::plan_file(&self.dir, slug).exists()
            || db.has_role(slug).map_err(err)?
            || ["memory", "life", "images", "files"].iter().any(|d| self.dir.join(d).join(slug).exists())
            || schedule::list(&self.dir)?.iter().any(|e| e.role == slug);
        if prior && !restore {
            return Err("已有历史数据，请使用新的目录名，或明确选择恢复原角色".into());
        }
        role::create(&self.dir, slug, files).map_err(err)
    }

    pub fn delete_role(&self, slug: &str) -> Result<(), String> {
        let _guard = self.try_hold_exclusive(slug, format!("delete:{slug}"))?.ok_or("角色正忙")?;
        let db = self.db.lock().map_err(err)?;
        let thread = db.main_thread(slug).map_err(err)?;
        if db.has_running_jobs(thread).map_err(err)? {
            return Err("请先结束该角色的后台任务".into());
        }
        role::delete(&self.dir, slug).map_err(err)
    }

    async fn role_turn(&self, slug: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = self.role_turns.lock().unwrap_or_else(|e| e.into_inner()).entry(slug.into()).or_default().clone();
        lock.lock_owned().await
    }

    async fn local_turn(&self, cfg: &Config) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        let worker = cfg.worker();
        if !cfg.orchestrator_model.is_empty() || agent::is_local_url(&cfg.base_url) || worker.is_some_and(|w| agent::is_local_url(&w.base_url)) {
            Some(self.turn.lock().await)
        } else {
            None
        }
    }

    /// 停止编号是 `key` 的那一轮（排着队的也停）。没有就什么都不做
    pub fn cancel(&self, key: &str) {
        if let Some(b) = self.running.lock().ok().and_then(|m| m.iter().find(|b| b.key == key).map(|b| b.cancel.clone())) {
            b.cancel();
        }
    }

    /// 登记一件事，返回它的取消信号和结束时放开的守卫
    fn hold(&self, slug: &str, key: String) -> Result<(Arc<Cancel>, Running<'_>), String> {
        let id = self.next_busy.fetch_add(1, Ordering::SeqCst);
        let cancel = Arc::new(Cancel::default());
        let mut active = self.running.lock().map_err(err)?;
        for busy in active.iter().filter(|b| b.slug == slug) {
            match busy.activity {
                Activity::Exclusive => return Err("角色正在重置、创建、删除或手动压缩，请稍后再试".into()),
                Activity::Automatic => busy.cancel.cancel(),
                Activity::Turn => {}
            }
        }
        active.push(Busy { id, slug: slug.to_string(), key, cancel: cancel.clone(), activity: Activity::Turn });
        Ok((cancel, Running(self, id)))
    }

    /// 原子检查该角色空闲并登记：忙就返回 None，消除 `busy()` 与 `hold()` 之间的竞态窗口
    fn try_hold_exclusive(&self, slug: &str, key: String) -> Result<Option<(Arc<Cancel>, Running<'_>)>, String> {
        self.try_idle(slug, key, Activity::Exclusive)
    }

    fn try_idle(&self, slug: &str, key: String, activity: Activity) -> Result<Option<(Arc<Cancel>, Running<'_>)>, String> {
        let mut m = self.running.lock().map_err(err)?;
        if m.iter().any(|b| b.slug == slug) {
            return Ok(None);
        }
        let id = self.next_busy.fetch_add(1, Ordering::SeqCst);
        let cancel = Arc::new(Cancel::default());
        m.push(Busy { id, slug: slug.to_string(), key, cancel: cancel.clone(), activity });
        Ok(Some((cancel, Running(self, id))))
    }

    /// 新消息可打断自动整理的模型等待。同步写回仍在角色锁内完成，取消不计入失败冷却。
    async fn automatic(&self, slug: &str, work: impl std::future::Future<Output = Result<(), String>>) -> Result<(), String> {
        use futures_util::future::{select, Either};
        use std::pin::pin;
        let Some((cancel, _running)) = self.try_idle(slug, format!("tend:{slug}"), Activity::Automatic)? else { return Ok(()) };
        let job = async {
            let _role = self.role_turn(slug).await;
            work.await
        };
        let stopped = pin!(cancel.cancelled());
        match select(stopped, pin!(job)).await {
            Either::Left(_) => Ok(()),
            Either::Right((result, _)) => result,
        }
    }

    /// 这个角色有没有正在进行或排着队的事
    pub fn busy(&self, slug: &str) -> bool {
        self.running.lock().is_ok_and(|m| m.iter().any(|b| b.slug == slug))
    }

    /// 有没有用户发来、正在回复或排着队的话
    fn replying(&self) -> bool {
        self.running.lock().is_ok_and(|m| m.iter().any(|b| !b.key.starts_with("speak:") && !b.key.starts_with("tend:")))
    }

    /// 旧对话只提供备选文本，避免已经整理或被后续对话引用的内容被改写。
    pub async fn regenerate(&self, key: &str, slug: &str, id: i64, model: Option<&str>, mut emit: impl FnMut(agent::Event)) -> Result<Option<Message>, String> {
        let (cancel, _running) = self.hold(slug, key.into())?;
        let _role = self.role_turn(slug).await;
        let cfg = config::load(&self.dir).and_then(|c| c.with_model(model)).map_err(err)?;
        let _turn = self.local_turn(&cfg).await;
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let persona = role::persona(&self.dir, slug).map_err(err)?;
        let (thread, mut prior, mut messages, preview) = {
            let db = self.db.lock().map_err(err)?;
            let thread = db.main_thread(slug).map_err(err)?;
            let prior = db
                .history_page(thread, Some(id.saturating_add(1)), "", 1)
                .map_err(err)?
                .pop()
                .filter(|m| m.id == id && m.sender == "assistant" && m.channel == "role" && m.in_context && m.tools.is_empty() && m.steps.is_empty())
                .ok_or("只能重新生成普通对话，工具任务请单独重试")?;
            let history = db.context_history(thread, id, cfg.history_budget).map_err(err)?;
            let user = history.last().filter(|m| m.sender == "user" && m.channel == "role").ok_or("没有对应的用户消息")?;
            let latest = db.history_page(thread, None, "", 1).map_err(err)?.pop();
            let preview = latest.is_none_or(|m| m.id != id)
                || db.digested(thread).map_err(err)? >= id
                || db.summary(thread).map_err(err)?.is_some_and(|(upto, _)| upto >= user.id);
            let messages = if preview {
                let rules = profile::load_rules(&self.dir);
                let extras = context::Extras { extra_rules: &rules, ..Default::default() };
                let prompt = context::with_user(&persona.role.prompt, &profile::load(&self.dir));
                let budget = context::fit_budget(cfg.history_budget, cfg.context_limit, context::estimate_tokens(&prompt) + context::estimate_tokens(&rules));
                context::assemble(&prompt, &history, budget, &extras)
            } else {
                self.prepare(&db, &cfg, &persona, thread, &history, cfg.history_budget)?.0
            };
            (thread, prior, messages, preview)
        };
        agent::flatten_tools(&mut messages);
        let reply = crate::llm::stream(&cfg, &messages, &[], cancel.cancelled(), |s| {
            if !preview {
                emit(agent::Event::Delta(s));
            }
        })
        .await
        .map_err(err)?;
        if reply.cancelled || cancel.is_cancelled() || reply.text.trim().is_empty() {
            return Ok(None);
        }
        if preview {
            prior.content = reply.text;
            prior.in_context = false;
            return Ok(Some(prior));
        }
        let mut db = self.db.lock().map_err(err)?;
        let msg = db.replace_reply(thread, id, &reply.text, &model_name(&cfg)).map_err(err)?;
        Ok(Some(msg))
    }

    /// 用户说了一句，她回一轮。排到了才开始，用户这句话也是排到了才存，免得插到前一轮的回复前面。
    /// `model` 是这一轮用哪个主模型（不给用默认的），`images` 是随这句话发来的图片（`data:image/...;base64,`），
    /// `thinking` 是选没选「思考」（只对能开关思考的模型有效）。
    /// `key` 是界面给这一轮的编号，停止时用它。排着队就被停止、或者一个字都没说就被停止时返回 None
    /// （这一轮已经执行过的工具照样记下来）；否则返回存好的回复，和回复之后要在后台做的事
    #[allow(clippy::too_many_arguments)]
    pub async fn reply<A: Approver>(
        &self,
        key: &str,
        slug: &str,
        text: &str,
        model: Option<&str>,
        images: &[String],
        thinking: Option<bool>,
        chat_only: bool,
        approver: &A,
        spawner: &dyn Spawn,
        on_event: impl FnMut(agent::Event),
    ) -> Result<Option<(Message, AfterReply)>, String> {
        let persona = role::persona(&self.dir, slug).map_err(err)?;
        let role = &persona.role;
        if images.len() > library::MAX_UPLOADS {
            return Err(format!("一次最多发 {} 张图片", library::MAX_UPLOADS));
        }
        // 排队之前就登记：排着队时点停止，轮到了也不再说
        let (cancel, _running) = self.hold(&role.slug, key.to_string())?;
        // 外部 MCP 清单放在拿全局 `turn` 锁之前查询并响应取消，避免失效 MCP 服务卡死全部对话
        let cfg = config::load(&self.dir).and_then(|c| c.with_model(model)).map_err(err)?;
        let mcp_tools = if chat_only {
            vec![]
        } else {
            use futures_util::future::{select, Either};
            use std::pin::pin;
            match select(pin!(mcp::catalog(&cfg.mcp, false)), pin!(cancel.cancelled())).await {
                Either::Left(((tools, _), _)) => tools,
                Either::Right(_) => return Ok(None),
            }
        };
        let _role = self.role_turn(slug).await;
        if cancel.is_cancelled() {
            return Ok(None);
        }
        // 拿到队锁后再读一次配置，确保排队期间改的设置生效
        let cfg = config::load(&self.dir).and_then(|c| c.with_model(model)).map_err(err)?;
        // 模型没标可以开关思考，就一个字都不多发
        let _turn = self.local_turn(&cfg).await;
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let switchable = cfg.models.iter().any(|m| m.thinking && m.model == cfg.model && m.base_url == cfg.base_url);
        let mut cfg = cfg.with_thinking(thinking.filter(|_| switchable));
        let mut selected = model;
        if !agent::is_local_url(&cfg.base_url) && skill::invoked(text).is_some_and(|name| skill::read(&self.dir, name).is_ok()) {
            selected = None;
            cfg = cfg.worker().filter(|w| agent::is_local_url(&w.base_url)).ok_or("显式技能需要本机主模型或本机办事模型")?;
        }

        // 锁只在同步段内持有，不跨 await
        let (thread, messages, tidy_thread, attached, preload, taint) = {
            let db = self.db.lock().map_err(err)?;
            let thread = db.main_thread(&role.slug).map_err(err)?;
            let paths = images
                .iter()
                .enumerate()
                .map(|(n, data)| library::save_upload(&self.dir, &role.slug, data, n))
                .collect::<crate::Result<Vec<_>>>()
                .map_err(err)?;
            let sent = db.append(thread, "user", text).map_err(err)?;
            if !paths.is_empty() {
                db.set_images(sent.id, &paths).map_err(err)?;
            }
            let history = db.context_history(thread, i64::MAX, cfg.history_budget).map_err(err)?;
            let (messages, budget) = self.prepare(&db, &cfg, &persona, thread, &history, cfg.history_budget)?;
            let upto = db.summary(thread).map_err(err)?.map_or(0, |s| s.0);
            // 有消息已经挤出窗口、还没整理过：回复之后再现查库整理，不等用户停下来
            let digested = db.digested(thread).map_err(err)?;
            let live = context::live(&history, upto);
            let left = live[..context::window_start(live, budget)].iter().any(|m| m.id > digested);
            let tidy_thread = left.then_some(thread);
            let attached = db.latest_upload(thread, false, None).map_err(err)?;
            let preload = recent_tool_groups(&history);
            (thread, messages, tidy_thread, attached, preload, recent_taint(&history))
        };

        // 工具按需加载：闲聊时只带核心工具，办事时模型自己 load_tools；最近用过的分组先带上
        let tools = Tools::new(&cfg, &self.images, approver, &self.dir)
            .for_role(&role.slug)
            .journal(&self.db, thread)
            .in_background(spawner)
            .with_mcp(&mcp_tools)
            .with_attached(&attached)
            .lazy(&preload)
            .tainted(taint.0, taint.1)
            .seen_urls(taint.2);
        let definitions = if chat_only { vec![] } else { tools.definitions() };
        let outcome = agent::respond(&cfg, &role.name, messages, &definitions, &cancel, tools, on_event).await.map_err(err)?;
        // 一个字都没说就被停止：不存回复；但已经执行过的工具（写了文件、记了东西）要留下记录，
        // 不然资料库里看不到，下一轮她也不知道自己做过
        let stopped = outcome.text.is_empty();
        if stopped && outcome.calls.is_empty() {
            return Ok(None);
        }
        let label = selected.map_or_else(|| model_name(&cfg), String::from);
        let message = self.db.lock().map_err(err)?.save_reply(thread, "role", label, outcome, None).map_err(err)?;
        if stopped {
            return Ok(None);
        }
        let after = AfterReply {
            limits: persona.limits,
            history: if cfg.suggest { Some(self.db.lock().map_err(err)?.suggestion_history(thread).map_err(err)?) } else { None },
            tidy_thread,
            slug: role.slug.clone(),
            name: role.name.clone(),
            id: message.id,
            text: text.to_string(),
            reply: message.content.clone(),
            cfg,
        };
        Ok(Some((message, after)))
    }

    /// `@旁白` 通道：用户直接指挥场外旁白（角色完全无感），可用于画图、写旁白/镜头描写、查资料或调用任意工具。
    /// 写入的消息标记为 `channel = "narrator", in_context = false`，绝不进入角色上下文、记忆、摘要或情绪判定。
    #[allow(clippy::too_many_arguments)]
    pub async fn direct_narrator<A: Approver>(
        &self,
        key: &str,
        slug: &str,
        text: &str,
        model: Option<&str>,
        images: &[String],
        thinking: Option<bool>,
        approver: &A,
        spawner: &dyn Spawn,
        on_event: impl FnMut(agent::Event),
    ) -> Result<Option<Message>, String> {
        let persona = role::persona(&self.dir, slug).map_err(err)?;
        let role = &persona.role;
        if images.len() > library::MAX_UPLOADS {
            return Err(format!("一次最多发 {} 张图片", library::MAX_UPLOADS));
        }
        let (cancel, _running) = self.hold(&role.slug, key.to_string())?;
        let cfg = config::load(&self.dir).and_then(|c| c.with_model(model)).map_err(err)?;
        let draft = text.split_whitespace().next() == Some("/prompt");
        if draft && text.trim() == "/prompt" && images.is_empty() {
            return Err("请描述想要的画面".into());
        }
        let mcp_tools = if draft {
            vec![]
        } else {
            use futures_util::future::{select, Either};
            use std::pin::pin;
            match select(pin!(mcp::catalog(&cfg.mcp, false)), pin!(cancel.cancelled())).await {
                Either::Left(((tools, _), _)) => tools,
                Either::Right(_) => return Ok(None),
            }
        };
        let _role = self.role_turn(slug).await;
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let cfg = config::load(&self.dir).and_then(|c| c.with_model(model)).map_err(err)?;
        let _turn = self.local_turn(&cfg).await;
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let switchable = cfg.models.iter().any(|m| m.thinking && m.model == cfg.model && m.base_url == cfg.base_url);
        let cfg = cfg.with_thinking(thinking.filter(|_| switchable));

        let (thread, messages, looks, mem_idx, attached, preload, taint) = {
            let db = self.db.lock().map_err(err)?;
            let thread = db.main_thread(&role.slug).map_err(err)?;
            let paths = images
                .iter()
                .enumerate()
                .map(|(n, data)| library::save_upload(&self.dir, &role.slug, data, n))
                .collect::<crate::Result<Vec<_>>>()
                .map_err(err)?;
            let sent = db.append_with(thread, "user", text, "narrator", false).map_err(err)?;
            if !paths.is_empty() {
                db.set_images(sent.id, &paths).map_err(err)?;
            }
            let history = db.scene_history(thread, None, true).map_err(err)?;
            let (messages, looks, mem_idx) = self.prepare_narrator_context(&cfg, &persona, &history, None, true, draft);
            let attached = db.latest_upload(thread, true, None).map_err(err)?;
            let preload = recent_tool_groups_filtered(&history, true);
            (thread, messages, looks, mem_idx, attached, preload, recent_taint_filtered(&history, true))
        };

        let tools = Tools::new(&cfg, &self.images, approver, &self.dir)
            .for_role(&role.slug)
            .journal(&self.db, thread)
            .in_background(spawner)
            .with_mcp(&mcp_tools)
            .with_attached(&attached)
            .lazy(&preload)
            .tainted(taint.0, taint.1)
            .seen_urls(taint.2);
        let definitions = if draft { vec![] } else { tools.definitions() };
        let outcome = agent::respond_narrator(&cfg, &role.name, &looks, &mem_idx, messages, &definitions, &cancel, tools, on_event).await.map_err(err)?;
        let stopped = outcome.text.is_empty();
        if stopped && outcome.calls.is_empty() {
            return Ok(None);
        }
        let label = model.map_or_else(|| model_name(&cfg), String::from);
        let message = self.db.lock().map_err(err)?.save_reply(thread, "narrator", label, outcome, None).map_err(err)?;
        if stopped {
            return Ok(None);
        }
        Ok(Some(message))
    }

    /// 「画这一段」：针对历史里的某条消息，由场外旁白提取截至该条的画面上下文并直接发出画图确认卡片，
    /// 不往对话里插入额外消息，画完后直接原地挂在该条消息下面（角色无感）。
    #[allow(clippy::too_many_arguments)]
    pub async fn draw_message<A: Approver>(
        &self,
        key: &str,
        slug: &str,
        message_id: i64,
        model: Option<&str>,
        approver: &A,
        spawner: &dyn Spawn,
        on_event: impl FnMut(agent::Event),
    ) -> Result<(), String> {
        let persona = role::persona(&self.dir, slug).map_err(err)?;
        let role = &persona.role;
        let (cancel, _running) = self.hold(&role.slug, key.to_string())?;
        let _role = self.role_turn(slug).await;
        if cancel.is_cancelled() {
            return Ok(());
        }
        let cfg = config::load(&self.dir).and_then(|c| c.with_model(model)).map_err(err)?;
        let _turn = self.local_turn(&cfg).await;
        if cancel.is_cancelled() {
            return Ok(());
        }
        let (messages, looks, mem_idx, attached) = {
            let db = self.db.lock().map_err(err)?;
            let thread = db.main_thread(&role.slug).map_err(err)?;
            let history = db.scene_history(thread, Some(message_id), false).map_err(err)?;
            if !history.iter().any(|m| m.id == message_id) {
                return Err("找不到要画的那条消息".into());
            }
            let (messages, looks, mem_idx) = self.prepare_narrator_context(&cfg, &persona, &history, Some(message_id), false, false);
            let attached = db.latest_upload(thread, false, Some(message_id)).map_err(err)?;
            (messages, looks, mem_idx, attached)
        };
        // generate_image 是核心工具，无需联网查 MCP 或展开其他分组
        let tools = Tools::new(&cfg, &self.images, approver, &self.dir)
            .for_role(&role.slug)
            .in_background(spawner)
            .with_attached(&attached)
            .with_anchor(Some(message_id))
            .lazy(&[]);
        let definitions = tools.definitions();
        agent::draw_scene(&cfg, &role.name, &looks, &mem_idx, messages, message_id, &definitions, &cancel, tools, on_event).await.map_err(err)?;
        Ok(())
    }

    /// 在画图确认卡片里按用户的自然语言补充要求，让模型改写/丰富英文提示词并同步中文说明。
    /// 不占聊天队列 `turn`（本机串行由 `llm::stream` 内部控制），不写入对话历史。
    pub async fn refine_image_prompt(
        &self,
        slug: &str,
        current_prompt: &str,
        current_zh: &str,
        instruction: &str,
        model: Option<&str>,
    ) -> Result<(String, String), String> {
        if current_prompt.trim().is_empty() {
            return Err("当前提示词为空，无法补充".into());
        }
        if instruction.trim().is_empty() {
            return Err("请先写一点想补充或修改的内容".into());
        }
        let persona = role::persona(&self.dir, slug).map_err(err)?;
        let role = &persona.role;
        let cfg = config::load(&self.dir).and_then(|c| c.with_model(model.filter(|m| !m.trim().is_empty()))).map_err(err)?;
        let looks = agent::section(&role.prompt, "Pictures");
        let mut mem_idx = memory::index(&memory::dir(&self.dir, &role.slug));
        if agent::is_local_url(&cfg.base_url) {
            let db = self.db.lock().map_err(err)?;
            let thread = db.main_thread(slug).map_err(err)?;
            let summary = db.summary(thread).map_err(err)?.unwrap_or_default().1;
            for (label, text) in [("User profile", profile::load(&self.dir)), ("Summary", summary)] {
                if !text.is_empty() {
                    mem_idx.push_str(&format!("\n{label} (only if requested): {text}", text = text.chars().take(800).collect::<String>()));
                }
            }
        }
        let words = image::prompt_words(cfg.image.active_model());
        agent::refine_image_prompt(&cfg, &role.name, &looks, &mem_idx, current_prompt, current_zh, instruction, words).await
    }

    /// 用户手动重试一个之前失败/被拒的编排任务：不改动 config.yaml，也不写入伪造用户消息；
    /// 可临时指定本次重试使用的办事模型（`worker_model`）和修改后的任务说明，再由当前主模型如实开口。
    /// `narrator` 为真时走旁白通道（角色无感、不触发情绪/猜下一句）；`anchor_message_id` 给出时画图结果挂回指定消息。
    #[allow(clippy::too_many_arguments)]
    pub async fn retry_task<A: Approver>(
        &self,
        key: &str,
        slug: &str,
        task: FailedTask,
        worker_model: Option<&str>,
        main_model: Option<&str>,
        thinking: Option<bool>,
        source_message_id: Option<i64>,
        source_step_index: Option<usize>,
        narrator: bool,
        anchor_message_id: Option<i64>,
        approver: &A,
        spawner: &dyn Spawn,
        on_event: impl FnMut(agent::Event),
    ) -> Result<Option<(Message, Option<AfterReply>)>, String> {
        if task.task.trim().is_empty() {
            return Err("任务说明不能为空".into());
        }
        let persona = role::persona(&self.dir, slug).map_err(err)?;
        let role = &persona.role;
        let (cancel, _running) = self.hold(&role.slug, key.to_string())?;
        let base_cfg = config::load(&self.dir).map_err(err)?;
        let mcp_tools = {
            use futures_util::future::{select, Either};
            use std::pin::pin;
            match select(pin!(mcp::catalog(&base_cfg.mcp, false)), pin!(cancel.cancelled())).await {
                Either::Left(((tools, _), _)) => tools,
                Either::Right(_) => return Ok(None),
            }
        };
        let _role = self.role_turn(slug).await;
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let raw_cfg = config::load(&self.dir).map_err(err)?;
        let speak_base = raw_cfg.clone().with_model(main_model).map_err(err)?;
        let switchable = speak_base.models.iter().any(|m| m.thinking && m.model == speak_base.model && m.base_url == speak_base.base_url);
        let speak_cfg = speak_base.with_thinking(thinking.filter(|_| switchable));
        let worker_cfg = raw_cfg.with_model(worker_model.filter(|m| !m.trim().is_empty()).or(main_model)).map_err(err)?.quick();
        let _turn = if agent::is_local_url(&worker_cfg.base_url) || agent::is_local_url(&speak_cfg.base_url) { Some(self.turn.lock().await) } else { None };
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let worker_label = format!("{} {}", if agent::is_local_url(&worker_cfg.base_url) { "本机" } else { "外面" }, worker_cfg.model);

        let (thread, messages, attached, preload, taint, last_user) = {
            let db = self.db.lock().map_err(err)?;
            let thread = db.main_thread(&role.slug).map_err(err)?;
            let history =
                if narrator { db.scene_history(thread, anchor_message_id, true) } else { db.context_history(thread, i64::MAX, speak_cfg.history_budget) }
                    .map_err(err)?;
            let messages = if narrator {
                self.prepare_narrator_context(&speak_cfg, &persona, &history, anchor_message_id, true, false).0
            } else {
                self.prepare(&db, &speak_cfg, &persona, thread, &history, speak_cfg.history_budget)?.0
            };
            let attached = db.latest_upload(thread, narrator, anchor_message_id).map_err(err)?;
            let preload = recent_tool_groups_filtered(&history, narrator);
            let last_user = history.iter().rev().find(|m| m.sender == "user" && m.in_context).map(|m| m.content.clone()).unwrap_or_default();
            (thread, messages, attached, preload, recent_taint_filtered(&history, narrator), last_user)
        };

        let tools = Tools::new(&speak_cfg, &self.images, approver, &self.dir)
            .for_role(&role.slug)
            .journal(&self.db, thread)
            .in_background(spawner)
            .with_mcp(&mcp_tools)
            .with_attached(&attached)
            .with_anchor(anchor_message_id)
            .lazy(&preload)
            .tainted(taint.0, taint.1)
            .seen_urls(taint.2);
        let definitions = tools.definitions();
        let mut outcome =
            agent::run_task(&worker_cfg, &speak_cfg, messages, &task, &worker_label, &definitions, &cancel, tools, on_event).await.map_err(err)?;
        let resolved = source_message_id.zip(source_step_index).filter(|_| !outcome.cancelled).map(|(mid, idx)| {
            let status = if outcome.calls.is_empty() { "（仍未执行）" } else { "并执行" };
            (mid, idx, format!("已用 {worker_label} 重试{status}"))
        });
        if narrator {
            outcome.text = agent::strip_narrator_prefix(&outcome.text).to_string();
        }
        let stopped = outcome.text.is_empty();
        if stopped && outcome.calls.is_empty() {
            return Ok(None);
        }
        let label = main_model.map_or_else(|| model_name(&speak_cfg), String::from);
        let message = self.db.lock().map_err(err)?.save_reply(thread, if narrator { "narrator" } else { "role" }, label, outcome, resolved).map_err(err)?;
        if stopped {
            return Ok(None);
        }
        let after = if narrator {
            None
        } else {
            Some(AfterReply {
                limits: persona.limits,
                history: if speak_cfg.suggest { Some(self.db.lock().map_err(err)?.suggestion_history(thread).map_err(err)?) } else { None },
                tidy_thread: None,
                slug: role.slug.clone(),
                name: role.name.clone(),
                id: message.id,
                text: last_user,
                reply: message.content.clone(),
                cfg: speak_cfg,
            })
        };
        Ok(Some((message, after)))
    }

    /// 由用户直接发起一个带确认卡片的后台画图任务（用于办事模型拒答后跳过 LLM 直接送画图，或对失败的画图记录一键重试）。
    #[allow(clippy::too_many_arguments)]
    pub fn build_image_job(
        &self,
        slug: &str,
        prompt: &str,
        prompt_zh: &str,
        size: Option<String>,
        resolution: Option<String>,
        with_me: bool,
        use_attached: bool,
        anchor_message_id: Option<i64>,
    ) -> Result<Job, String> {
        let prompt = prompt.trim();
        if prompt.is_empty() {
            return Err("画图提示词不能为空".into());
        }
        if prompt.chars().count() > 4000 {
            return Err("画图提示词太长（最多 4000 字）".into());
        }
        let persona = role::persona(&self.dir, slug).map_err(err)?;
        let role_slug = &persona.role.slug;
        let cfg = config::load(&self.dir).map_err(err)?;
        let attached = if use_attached {
            let db = self.db.lock().map_err(err)?;
            let thread = db.main_thread(role_slug).map_err(err)?;
            db.latest_upload(thread, true, anchor_message_id).map_err(err)?.into_iter().filter(|p| Path::new(p).is_file()).collect()
        } else {
            vec![]
        };
        let ref_groups = if with_me && attached.is_empty() { role::ref_groups(&self.dir, role_slug, &format!("{prompt} {prompt_zh}")) } else { vec![] };
        let refs = ref_groups.first().map_or_else(|| attached.iter().take(4).cloned().collect(), |g| g.paths.clone());
        let size = size.filter(|s| image::known_size(s));
        let resolution = resolution.filter(|r| image::RESOLUTIONS.contains(&r.as_str()));
        let prompt_zh = prompt_zh.trim().to_string();

        let mut lines = vec![("提示词".to_string(), prompt.to_string())];
        if !prompt_zh.is_empty() {
            lines.push(("中文".to_string(), prompt_zh.clone()));
        }
        if use_attached || with_me {
            let mut said = vec![];
            if use_attached {
                said.push(if attached.is_empty() { "对话里没有找到你发的图".into() } else { format!("你发的 {} 张", refs.len()) });
            }
            if with_me && attached.is_empty() {
                said.push(if refs.is_empty() { "这个角色还没有放参考图".into() } else { format!("她的 {} 张", refs.len()) });
            }
            if !image::takes_refs(cfg.image.active_model()) {
                said.push(format!("当前模型 {} 用不了参考图，会被忽略", cfg.image.active_model()));
            }
            lines.push(("参考图".to_string(), said.join("；")));
        }

        lines.push(cfg.image.destination_line());
        let card = Card {
            tool: "generate_image".into(),
            title: "画图".into(),
            lines,
            risk: Risk::External,
            can_always: false,
            editable: true,
            ref_groups: if image::takes_refs(cfg.image.active_model()) { ref_groups } else { vec![] },
            sizes: image::SIZES.iter().map(|(v, _, n)| (v.to_string(), n.to_string())).collect(),
            size: size.clone().unwrap_or_else(|| cfg.image.size.clone()),
            resolutions: if image::is_api(&cfg.image.model) { image::RESOLUTIONS.map(String::from).to_vec() } else { vec![] },
            resolution: resolution.clone().unwrap_or_else(|| cfg.image.resolution.clone()),
        };

        Ok(Job::Image {
            prompt: prompt.to_string(),
            prompt_zh,
            size,
            resolution,
            refs,
            confirm: Some(Box::new(card)),
            job_id: uuid::Uuid::new_v4().to_string(),
            destination: cfg.image.destination(),
            anchor_message_id,
        })
    }

    /// 持久化标记某条历史消息的失败步骤为已处理（如已跳过模型直接画图、已忽略）
    pub fn resolve_failed_step(&self, message_id: i64, step_index: usize, note: &str) -> Result<Option<String>, String> {
        let db = self.db.lock().map_err(err)?;
        db.resolve_step(message_id, step_index, note).map_err(err)
    }

    /// 持久化标记某条历史消息的失败工具调用为已处理（如已重新发起画图）
    pub fn resolve_failed_tool(&self, message_id: i64, tool_index: usize, note: &str) -> Result<Option<String>, String> {
        let db = self.db.lock().map_err(err)?;
        db.resolve_tool_error(message_id, tool_index, note).map_err(err)
    }

    /// 重启只查询已知任务号，绝不重新提交提示词或参考图。
    pub async fn resume_cloud_image(&self, job: &crate::db::CloudJob, cancel: &Cancel) -> Result<JobOutcome, String> {
        use futures_util::future::{select, Either};
        use std::pin::pin;
        let _guard = self.hold(&job.role, format!("recover:{}", job.id))?;
        if !self.db.lock().map_err(err)?.owns_cloud_job(job).map_err(err)? {
            return Err("原任务已失效".into());
        }
        let query = async {
            let cfg = config::load(&self.dir)?.image;
            if !image::is_api(&cfg.model) || cfg.model != job.model || cfg.api_url != job.endpoint {
                Err(crate::Error::Msg("生图服务或模型已更换，未查询原任务。恢复原配置后重启可继续查询".into()))
            } else if job.role.is_empty() || !job.role.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')) {
                Err(crate::Error::Msg("角色目录名不对".into()))
            } else {
                image::apimart::collect(&self.dir.join("images").join(&job.role), &cfg, &job.remote_id).await
            }
        };
        let result = match select(pin!(cancel.cancelled()), pin!(query)).await {
            Either::Left(_) => Err(crate::Error::Msg("已停止等待，云端任务可能仍在运行".into())),
            Either::Right((result, _)) => result,
        };
        let image = result.as_ref().ok().map(|img| img.path.clone());
        let resume_on_restart = matches!(&result, Err(e) if !matches!(e, crate::Error::ImageRejected(_)));
        let error = result.err().map(|e| if resume_on_restart { format!("云端任务可继续查询。{e}") } else { e.to_string() });
        let record = ToolRecord {
            name: "generate_image".into(),
            args: job.args.clone(),
            image: image.clone(),
            confirmed: true,
            status: if error.is_some() { "error" } else { "ok" }.into(),
            result: error.clone().unwrap_or_else(|| "The image was generated.".into()),
        };
        let db = self.db.lock().map_err(err)?;
        if !db.owns_cloud_job(job).map_err(err)? {
            if let Some(path) = &image {
                let _ = std::fs::remove_file(path);
            }
            return Err("原任务已失效".into());
        }
        let thread = db.main_thread(&job.role).map_err(err)?;
        let message_id = db.settle_image(thread, Some(&job.id), None, &record).map_err(err)?;
        if !resume_on_restart {
            db.finish_job(&job.id).map_err(err)?;
        }
        Ok(JobOutcome { image, message_id, error, resume_on_restart })
    }

    /// 在后台做一件事：
    /// - 画图（`Job::Image`）：不调 LLM 插话、不往对话末尾插入新消息，而是原地把成品图/报错回挂到发起它的原消息下，由界面轻量提醒；
    /// - 帮手（`Job::Task`）：产出文字报告，做完后仍由角色用自己的口吻转述给用户。
    pub async fn run_cancellable_job(&self, slug: &str, model: Option<&str>, job: &Job, cancel: &Cancel) -> Result<Option<JobOutcome>, String> {
        use futures_util::future::{select, Either};
        use std::pin::pin;
        // 只取消等待服务的阶段。拿到结果后，无论何时收到取消，都完成同一次回写。
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let _guard = self.hold(slug, format!("job:{}", job.id()))?;
        let cfg = config::load(&self.dir).and_then(|c| c.with_model(model)).map_err(err)?;
        match job {
            Job::Image { prompt, size, refs, resolution, job_id, destination, confirm, anchor_message_id, .. } => {
                let req = ImageRequest { prompt: prompt.clone(), size: size.clone(), seed: None, refs: refs.clone(), resolution: resolution.clone() };
                let mut submitting = false;
                let mut checkpointed = false;
                let generated = if destination != &cfg.image.destination() || (confirm.is_none() && !cfg.image.local_only()) {
                    Err(crate::Error::Msg("生图服务或模型已变更，请重新确认后再画".into()))
                } else {
                    let generate = async {
                        if !image::is_api(&cfg.image.model) {
                            return image::generate(&self.images, &cfg.image, &req, slug).await;
                        }
                        if slug.is_empty() || !slug.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')) {
                            return Err(crate::Error::Msg("角色目录名不对".into()));
                        }
                        if cfg.image.api_key.trim().is_empty() {
                            return Err(crate::Error::Msg("请先配置生图密钥".into()));
                        }
                        self.db.lock().map_err(|_| crate::Error::Msg("无法登记生图请求".into()))?.mark_submitting(job_id)?;
                        submitting = true;
                        let task = image::apimart::submit(&cfg.image, &req).await?;
                        self.db.lock().map_err(|_| crate::Error::Msg("无法保存云端任务号".into()))?.checkpoint_image(job_id, &task, &cfg.image)?;
                        checkpointed = true;
                        image::apimart::collect(&self.dir.join("images").join(slug), &cfg.image, &task).await.map(|img| vec![img])
                    };
                    match select(pin!(generate), pin!(cancel.cancelled())).await {
                        Either::Left((output, _)) => output,
                        Either::Right(_) => Err(crate::Error::Msg("已停止等待，服务可能仍在执行".into())),
                    }
                };
                if cancel.is_cancelled() && !submitting && generated.is_err() {
                    return Ok(None);
                }
                let resume_on_restart = checkpointed && matches!(&generated, Err(e) if !matches!(e, crate::Error::ImageRejected(_)));
                let (result, image) = match generated.map(|v| v.into_iter().next()) {
                    Ok(Some(img)) => (Ok("The image was generated.".to_string()), Some(img.path)),
                    Ok(None) => (Err("the image service returned no image.".to_string()), None),
                    Err(_) if submitting && !checkpointed => (Err("云端提交结果未知，请先到服务端核实，避免重复计费。".into()), None),
                    Err(e) if resume_on_restart => (Err(format!("云端任务可继续查询。{e}")), None),
                    Err(e) => (Err(e.to_string()), None),
                };
                let record = job.record(&result, image.clone());
                let settle_once = || -> Result<Option<i64>, String> {
                    let db = self.db.lock().map_err(err)?;
                    let thread = db.main_thread(slug).map_err(err)?;
                    db.settle_image(thread, Some(job_id.as_str()), *anchor_message_id, &record).map_err(err)
                };
                let mut message_id = settle_once()?;
                // 极速失败时可能比发起它的 `reply()` 落库还早：此时才等一次角色锁再匹配，平时完全不抢聊天锁
                if message_id.is_none() && anchor_message_id.is_none() {
                    let _role = self.role_turn(slug).await;
                    message_id = settle_once()?;
                }
                if let Err(e) = &result {
                    self.log_error(&format!("后台画图失败（{slug}）：{e}"));
                }
                Ok(Some(JobOutcome { resume_on_restart, message_id, image, error: result.err() }))
            }
            Job::Task { task, job_id, local_only } => {
                // 帮手和对话在同一个模型服务上（没配办事模型，或者办事模型也在本机）时排进队里，不跟对话抢；
                // 加超时防止子代理长时间卡住导致全局队锁死锁
                let local = *local_only || agent::is_local_url(&cfg.worker().unwrap_or_else(|| cfg.clone()).base_url);
                let work = async {
                    let _turn = if local { Some(self.turn.lock().await) } else { None };
                    match tokio::time::timeout(std::time::Duration::from_secs(600), subagent::run(&cfg, &self.images, &self.dir, task, *local_only)).await {
                        Ok(r) => r.map_err(err),
                        Err(_) => Err("帮手 600 秒没有做完".into()),
                    }
                };
                let result = match select(pin!(cancel.cancelled()), pin!(work)).await {
                    Either::Left(_) => return Ok(None),
                    Either::Right((result, _)) => result,
                };
                if *local_only && !agent::is_local_url(&cfg.base_url) {
                    return Err("私密子任务不能由远端模型转述".into());
                }
                let fallback = if result.is_ok() { "好了。" } else { "没做成。" };
                let outcome = match &result {
                    Ok(_) => "done".to_string(),
                    Err(e) => format!("failed: {}", e.chars().take(200).collect::<String>()),
                };
                self.speak(slug, &cfg, &job.notice(&result), vec![job.record(&result, None)], fallback, None, None, Some((job_id, outcome))).await?;
                Ok(Some(JobOutcome { resume_on_restart: false, message_id: None, image: None, error: result.err() }))
            }
        }
    }

    pub async fn fail_job(&self, slug: &str, job: &Job, reason: &str) -> Result<Option<i64>, String> {
        let _role = self.role_turn(slug).await;
        let db = self.db.lock().map_err(err)?;
        let thread = db.main_thread(slug).map_err(err)?;
        let recoverable = db.cloud_jobs().map_err(err)?.iter().any(|j| j.id == job.id());
        let mid = match job {
            Job::Image { .. } => {
                let detail = if recoverable { format!("云端任务可继续查询。{reason}") } else { reason.to_string() };
                let record = job.record(&Err(detail), None);
                db.settle_image(thread, Some(job.id()), job.anchor_message_id(), &record)
            }
            Job::Task { .. } => db.settle_delegate(thread, job.id(), &format!("failed: {reason}")),
        }
        .map_err(err)?;
        if !recoverable {
            db.finish_job(job.id()).map_err(err)?;
        }
        Ok(mid)
    }

    /// 用户在后台画图卡片上点了取消（或清空/删角色结案）：把原消息上的占位记录标为 cancelled，返回所属 `message_id`
    pub async fn settle_declined(&self, slug: &str, job: &Job) -> Option<i64> {
        match job {
            Job::Image { job_id, anchor_message_id: None, .. } => {
                let decline_once =
                    || self.db.lock().ok().and_then(|db| db.main_thread(slug).and_then(|t| db.settle_image_declined(t, Some(job_id.as_str()))).ok()).flatten();
                if let Some(mid) = decline_once() {
                    return Some(mid);
                }
                let _role = self.role_turn(slug).await;
                decline_once()
            }
            Job::Image { anchor_message_id: Some(_), .. } => None,
            Job::Task { job_id, .. } => {
                let _role = self.role_turn(slug).await;
                let db = self.db.lock().ok()?;
                db.settle_delegate(db.main_thread(slug).ok()?, job_id, "cancelled").ok().flatten()
            }
        }
    }

    /// 让角色主动开口：把 `notice` 作为一条通知交给她，她说的话存成一条新的回复并推给界面。
    /// `tools` 给了就可以先用工具：只读的直接用，要确认的只放行列出来的那几个，别的直接拒绝（这时没人在看）。
    /// `unprompted` 是她主动开口时判断条件用的那条用户消息：拿到队之后用户又说了话、或者有话正排着队，就不说了，返回 None。
    /// `settle` 给了就在拿到 `turn` 锁后、读历史之前先给后台启动记录补结局，避免早于发起轮次落库。
    /// 模型什么也没说、也没有要交代的结果时同样返回 None
    #[allow(clippy::too_many_arguments)]
    async fn speak(
        &self,
        slug: &str,
        cfg: &Config,
        notice: &str,
        mut records: Vec<ToolRecord>,
        fallback: &str,
        tools: Option<&'static [&'static str]>,
        unprompted: Option<i64>,
        settle: Option<(&str, String)>,
    ) -> Result<Option<Message>, String> {
        let (cancel, _running) = self.hold(slug, format!("speak:{slug}"))?;
        let _role = self.role_turn(slug).await;
        let _turn = self.local_turn(cfg).await;
        if let Some((job_id, outcome)) = settle {
            let db = self.db.lock().map_err(err)?;
            let thread = db.main_thread(slug).map_err(err)?;
            if db.settle_delegate(thread, job_id, &outcome).map_err(err)?.is_none() {
                return Ok(None);
            }
        }
        if let Some(id) = unprompted {
            let latest = self.db.lock().map_err(err)?.last_user_message().map_err(err)?.map(|m| m.1);
            if latest != Some(id) || self.replying() {
                return Ok(None);
            }
        }
        let persona = role::persona(&self.dir, slug).map_err(err)?;
        let (thread, mut messages, taint) = {
            let db = self.db.lock().map_err(err)?;
            let thread = db.main_thread(slug).map_err(err)?;
            let history = db.context_history(thread, i64::MAX, cfg.history_budget.min(SPEAK_BUDGET)).map_err(err)?;
            (thread, self.prepare(&db, cfg, &persona, thread, &history, cfg.history_budget.min(SPEAK_BUDGET))?.0, recent_taint(&history))
        };
        // 以 user 的身份放在最后：有的模型模板不接受连着两条 assistant。通知的开头写明了它不是用户说的
        // 画好的图一起给她看，她才说得出图里有什么，而不是每次都只会说「画好了」
        let mut notice = ChatMessage::new("user", notice);
        notice.images = records.iter().filter_map(|r| r.image.clone()).collect();
        let has_notice_images = !notice.images.is_empty();
        messages.push(notice);
        let mcp_tools = mcp::cached(&cfg.mcp);
        let approver = Allow(tools.unwrap_or_default());
        let tools_on = tools.is_some();
        // 没人看着：「以后不再问」和完全放手的目录都不算数，要确认的只放行 `tools` 里列的
        let deferred = Deferred(self, slug);
        let make_tools = || {
            let t = Tools::new(cfg, &self.images, &approver, &self.dir)
                .for_role(slug)
                .journal(&self.db, thread)
                .with_mcp(&mcp_tools)
                .unattended()
                .tainted(taint.0, taint.1)
                .seen_urls(taint.2.clone());
            if self.jobs.get().is_some() {
                t.in_background(&deferred)
            } else {
                t
            }
        };
        let tools_exec = make_tools();
        let definitions = if tools_on { tools_exec.definitions() } else { vec![] };
        let run_speak =
            tokio::time::timeout(SPEAK_TIMEOUT, agent::respond(cfg, &persona.role.name, messages.clone(), &definitions, &cancel, tools_exec, |_| {})).await;
        // 主模型可能不支持看图（notice 带图报 400）：去图重试一次纯文本转述；
        // 若仍有结果（成品图、子代理报告、到点提醒）要交代，失败/超时也不丢，降级用 fallback 照常落库和推给界面
        let mut outcome = match run_speak {
            Ok(Ok(o)) => Ok(o),
            Ok(Err(e)) if has_notice_images => {
                self.log_error(&format!("主动转述带图失败（{slug}），去图重试：{e}"));
                if let Some(last) = messages.last_mut() {
                    last.images.clear();
                }
                let retry_tools = make_tools();
                match tokio::time::timeout(SPEAK_TIMEOUT, agent::respond(cfg, &persona.role.name, messages, &definitions, &cancel, retry_tools, |_| {})).await {
                    Ok(r) => r.map_err(err),
                    Err(_) => Err(format!("{} 秒没有说完", SPEAK_TIMEOUT.as_secs())),
                }
            }
            Ok(Err(e)) => Err(e.to_string()),
            Err(_) => Err(format!("{} 秒没有说完", SPEAK_TIMEOUT.as_secs())),
        };
        if let Err(e) = &outcome {
            if !records.is_empty() || !fallback.is_empty() {
                self.log_error(&format!("主动开口转述失败（{slug}），使用保底文案落库：{e}"));
                outcome = Ok(agent::Outcome::default());
            }
        }
        let outcome = outcome?;
        // 模型没说出话来也要把结果交出去，不然画好的图、到点的提醒就没人知道了
        let text = if outcome.text.trim().is_empty() { fallback.to_string() } else { outcome.text };
        records.extend(outcome.calls);
        let steps = outcome.steps;
        // 什么都没有要交代的（主动开口时模型一句话也没说），不存一条空消息
        if text.trim().is_empty() && records.is_empty() {
            return Ok(None);
        }
        let reply = agent::Outcome { text, calls: records, steps, thinking: outcome.thinking, ..Default::default() };
        let message = self.db.lock().map_err(err)?.save_reply(thread, "role", model_name(cfg), reply, None).map_err(err)?;
        self.emit(Event::Spoke { role: slug.to_string(), message: message.clone() });
        Ok(Some(message))
    }

    /// 她说的话也发一条系统通知
    fn notify(&self, slug: &str, message: Option<Message>) {
        let Some(message) = message else { return };
        let title = role::persona(&self.dir, slug).map(|p| p.role.name).unwrap_or_else(|_| slug.to_string());
        self.emit(Event::Notify { title, body: message.content.chars().take(120).collect() });
    }

    /// 后台循环的一次：到点的定时任务、她主动开口。由界面层每二十秒调一次，
    /// 刚启动时的第一次顺带把应用关着时错过的定时任务补上
    pub async fn tick(&self, now: i64, ticker: &mut Ticker) {
        loop {
            let entry = match schedule::claim_due(&self.dir, now) {
                Ok(Some(entry)) => entry,
                Ok(None) => break,
                Err(e) => {
                    self.log_error(&format!("定时任务领取失败：{e}"));
                    break;
                }
            };
            match self.fire(&entry).await {
                Ok(()) => {
                    if let Err(e) = schedule::complete(&self.dir, &entry, now) {
                        self.log_error(&format!("定时任务 #{} 结算失败：{e}", entry.id));
                    }
                }
                Err(e) => {
                    self.log_error(&format!("定时任务 #{} 执行失败：{e}", entry.id));
                    self.emit(Event::Notify { title: "定时任务需核对".into(), body: entry.text.clone() });
                }
            }
        }
        if let Err(e) = self.proactive(now, ticker).await {
            self.log_error(&format!("主动开口失败：{e}"));
        }
    }

    /// 后台整理循环的一次：整理记忆、写她的一天。可能要一两分钟，和 `tick` 分开在两个循环里跑，
    /// 不然一次整理就能把到点的提醒推迟到错过
    pub async fn tidy(&self, now: i64, tidy: &mut Tidy) {
        if let Err(e) = self.tend(now, &mut tidy.failed).await {
            self.log_error(&format!("后台整理失败：{e}"));
        }
    }

    /// 一条定时任务到点了：让那个角色开口，并发系统通知。
    async fn fire(&self, entry: &schedule::Entry) -> Result<(), String> {
        // 到点的提醒不需要推理，主模型能关思考就关掉
        let cfg = quick(&config::load(&self.dir).map_err(err)?);
        let notice = format!(
            "{NOTICE}\nIt is now {now}. This was scheduled for {when}: {task}\n{guidance}",
            guidance = prompt!("proactive", "Schedule"),
            now = context::now_local(),
            when = schedule::format_local(entry.at),
            task = entry.text,
            NOTICE = NOTICE
        );
        let message = self.speak(&entry.role, &cfg, &notice, vec![], &entry.text, Some(&[]), None, None).await?;
        if message.is_none() {
            return Err("定时任务未能保存结果".into());
        }
        self.notify(&entry.role, message);
        Ok(())
    }

    /// 她主动开口，按先后看三种情况，一次最多说一句：日程快开始了；今天还没说过话（每天第一次的问候）；
    /// 隔了一阵没说话。找的都是用户最近在聊的那个角色。夜里、关了「主动开口」、她今天说够了，都不说。
    async fn proactive(&self, now: i64, ticker: &mut Ticker) -> Result<(), String> {
        let cfg = config::load(&self.dir).map_err(err)?;
        // 只在白天和晚上开口，夜里不打扰；夜里到的点，第二天早上再说
        if !cfg.greet || !(cfg.greet_hours[0]..cfg.greet_hours[1]).contains(&hour(now)) {
            return Ok(());
        }
        let Some((slug, id, at)) = self.db.lock().map_err(err)?.last_user_message().map_err(err)? else { return Ok(()) };
        let mut day = Today::load(&self.dir);
        // 三天没找过的角色不主动找；正在回复的等她说完
        if cfg.greet_muted.contains(&slug) || now - at > 3 * 86400 || day.counts.get(&slug).copied().unwrap_or(0) >= DAILY_SPEAKS || self.busy(&slug) {
            return Ok(());
        }
        let (date, time, cfg) = (today(), context::now_local(), quick(&cfg));

        // 日程开始前十分钟提醒。日历五分钟读一次
        if cfg.agent.calendar {
            let calendar = &mut ticker.calendar;
            if now - calendar.0 >= 300 {
                calendar.0 = now;
                let read = tokio::time::timeout(std::time::Duration::from_secs(150), tool::calendar_day(&self.dir, &date));
                calendar.1 = read.await.unwrap_or_else(|_| Err("读日历超时".into())).unwrap_or_else(|e| {
                    // 没权限、没装开发工具这类错一时好不了，一小时后再试
                    self.log_error(&format!("读日历失败：{e}"));
                    calendar.0 = now + 3300;
                    vec![]
                });
            }
            let soon = calendar.1.iter().find(|(start, title)| (1..=600).contains(&(start - now)) && !day.meetings.contains(&format!("{start} {title}")));
            if let Some((start, title)) = soon.cloned() {
                day.meetings.push(format!("{start} {title}"));
                day.spoke(&self.dir, &slug);
                let notice = format!(
                    "{NOTICE}\nIt is now {time}. On the user's calendar, \"{title}\" starts at {start} (in about {minutes} minutes).\n{guidance}",
                    guidance = prompt!("proactive", "Calendar"),
                    start = schedule::format_local(start).get(11..16).unwrap_or_default(),
                    minutes = (start - now + 59) / 60,
                    NOTICE = NOTICE,
                    time = time,
                    title = title
                );
                let message = self.speak(&slug, &cfg, &notice, vec![], &format!("{title} 快开始了。"), None, None, None).await?;
                self.notify(&slug, message);
                return Ok(());
            }
        }

        // 今天第一次：用户今天还没说过话
        if !day.morning && !schedule::format_local(at).starts_with(&date) {
            day.morning = true;
            day.spoke(&self.dir, &slug);
            let special = life::dates_on(&life::state(&self.dir, &slug), &date);
            let special =
                if special.is_empty() { String::new() } else { format!(" Today is a special day: {dates}. Let it show.", dates = special.join("; ")) };
            let notice = format!(
                "{NOTICE}\nIt is now {time}. The user has not written to you yet today; this is the first time you talk today.\n{guidance} {special} {NO_HELP}",
                guidance = prompt!("proactive", "Morning"),
                NOTICE = NOTICE,
                time = time,
                special = special,
                NO_HELP = prompt!("proactive", "Unprompted messages")
            );
            let message = self.speak(&slug, &cfg, &notice, vec![], "", None, Some(id), None).await?;
            self.notify(&slug, message);
            return Ok(());
        }

        // 隔了一阵没说话：用户停下后四十分钟到两个小时（按那条消息定，重启也不变）。到点之后那条对话线里已经有人说过话
        //（她主动开过口、到点的提醒），就不再说：用户没回之前只说一次。太久以前的对话（隔了一天）也不接着搭话
        let due = at + greet_gap(id);
        if now < due || now - at > 14 * 3600 || id == ticker.greeted {
            return Ok(());
        }
        let spoken = {
            let db = self.db.lock().map_err(err)?;
            let thread = db.main_thread(&slug).map_err(err)?;
            db.last_message(thread).map_err(err)?.is_some_and(|(_, _, t)| t >= due)
        };
        if spoken {
            return Ok(());
        }
        ticker.greeted = id;
        // 每天头一回这样开口时顺手发一张她在做什么的图
        let picture = cfg.greet_image && cfg.image.local_only() && !day.pictured.contains(&slug);
        if picture {
            day.pictured.push(slug.clone());
        }
        day.spoke(&self.dir, &slug);
        let picture_line = if picture { format!(" {}", prompt!("proactive", "Share a picture")) } else { String::new() };
        let notice =
            format!("{NOTICE}\nIt is now {time}. The user last wrote to you about {hours} hours ago and has not asked you anything since.\n{guidance}{picture_line} {NO_HELP}", guidance = prompt!("proactive", "Idle"), hours = ((now - at) / 3600).max(1), NO_HELP = prompt!("proactive", "Unprompted messages"));
        let tools: Option<&'static [&'static str]> = if picture { Some(&["generate_image"]) } else { None };
        let message = self.speak(&slug, &cfg, &notice, vec![], "", tools, Some(id), None).await?;
        self.notify(&slug, message);
        Ok(())
    }

    /// 后台整理，一次只做一件，做完就回去，下一次再看下一件：
    /// - 把聊过的一段整理进记忆、完整记录、摘要和她的状态（见 `life::stretch`，一段不跨天）：
    ///   用户停下来十分钟后；已经过去的一天不用等；配了后台模型（不占本机）时攒够十句也整理
    /// - 给最近三天聊过的角色写今天的日子，早上六点以后
    ///
    /// `failed` 记着哪件事什么时候失败过，十分钟内不再试
    async fn tend(&self, now: i64, failed: &mut HashMap<String, i64>) -> Result<(), String> {
        let cfg = config::load(&self.dir).map_err(err)?;
        let idle = self.db.lock().map_err(err)?.last_user_message().map_err(err)?.is_none_or(|(_, _, at)| now - at >= 600);
        let date = today();
        let cooling = |failed: &HashMap<String, i64>, key: &str| failed.get(key).is_some_and(|t| now - t < 600);
        for r in role::list(&self.dir).map_err(err)? {
            let mut attempted = false;
            self.automatic(&r.slug, async {
                let (thread, pending, last_at, summary) = {
                    let db = self.db.lock().map_err(err)?;
                    let thread = db.main_thread(&r.slug).map_err(err)?;
                    let last_at = db.latest_time(thread).map_err(err)?;
                    let pending = db.digest_batch(thread).map_err(err)?;
                    (thread, pending, last_at, db.summary(thread).map_err(err)?.unwrap_or_default().1)
                };
                let users = pending.iter().filter(|m| m.sender == "user" && m.in_context).count();
                let past = life::is_past(&pending, &date);
                // 一段里全是她说的（用户不在时连着到点的提醒）：没什么可整理的，满一批或者那天已经过去了就直接跳过，不然后面的永远排不进来
                if users == 0 && (pending.len() == life::DIGEST_BATCH || past) {
                    attempted = true;
                    self.db.lock().map_err(err)?.set_digested(thread, pending.last().map_or(0, |m| m.id)).map_err(err)?;
                    return Ok(());
                }
                let key = format!("{}:digest", r.slug);
                if users > 0 && (idle || past || (users >= 10 && cfg.background().is_some())) && !cooling(failed, &key) {
                    attempted = true;
                    if self.digest(&cfg, &r.slug, &r.name, thread, &pending).await.is_err() {
                        failed.insert(key, now);
                    }
                    return Ok(());
                }
                let key = format!("{}:day", r.slug);
                if hour(now) >= 6 && last_at > 0 && now - last_at < 3 * 86400 && life::day(&self.dir, &r.slug, &date).is_empty() && !cooling(failed, &key) {
                    attempted = true;
                    let persona = role::persona(&self.dir, &r.slug).map_err(err)?;
                    let profile = profile::load(&self.dir);
                    let time = context::now_local();
                    let who = life::who(&self.dir, &r.slug, &persona.role.prompt);
                    let mut progress = self.progress(&r.slug, "day", 0);
                    progress.update("waiting");
                    let result = background!(self, &cfg, |c| {
                        progress.update("generating");
                        life::plan_day(&c, &self.dir, &r.slug, &r.name, &who, &profile, &summary, &date, &time)
                    });
                    if result.is_err() {
                        progress.update("failed");
                        failed.insert(key, now);
                    } else {
                        progress.update("done");
                    }
                    return Ok(());
                }
                Ok(())
            })
            .await?;
            if attempted {
                break;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greet_gap_is_fixed_per_message_and_within_range() {
        for id in [1, 2, 37, 252, 10_000] {
            let gap = greet_gap(id);
            assert!((40 * 60..120 * 60).contains(&gap), "{id}: {gap}");
            assert_eq!(gap, greet_gap(id), "同一条消息每次一样，重启也不变");
        }
    }

    #[test]
    fn reusing_a_role_requires_explicit_restore() {
        let home = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&home).unwrap();
        let engine = Engine::new(home.clone()).unwrap();
        engine.db.lock().unwrap().main_thread("old").unwrap();
        let files = [("prompt.md".into(), "hello".into())];
        assert!(engine.create_role("old", &files, false).is_err());
        engine.create_role("old", &files, true).unwrap();
        let held = engine.hold("old", "job:1".into()).unwrap();
        assert!(engine.reset_role("old", false).is_err());
        drop(held);
        assert_eq!(engine.reset_role("old", false).unwrap(), 0);
        drop(engine);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn log_rotation_does_not_include_private_text() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let engine = Engine::new(dir.clone()).unwrap();
        std::fs::File::create(dir.join("error.log")).unwrap().set_len(1024 * 1024).unwrap();
        engine.log_error("定时任务 #12 执行失败：secret-token");
        assert!(dir.join("error.log.1").exists());
        let text = std::fs::read_to_string(dir.join("error.log")).unwrap();
        assert!(!text.contains("secret-token") && text.contains("定时任务"));
        drop(engine);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn role_review_checks_local_limits_and_keeps_history() {
        use crate::llm::tests::{block_on, cfg, fake_server};
        let home = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&home).unwrap();
        let engine = Engine::new(home.clone()).unwrap();
        for suggest in [false, true] {
            let (url, rx) = fake_server(vec![vec![serde_json::json!({"content":r#"{"violations":[1],"suggestion":"行","mood":"calm"}"#})]], false);
            let mut cfg = cfg(&url);
            cfg.judge = true;
            cfg.suggest = suggest;
            cfg.models.push(crate::config::Model {
                name: "remote".into(),
                model: "m".into(),
                base_url: "https://example.invalid".into(),
                ..Default::default()
            });
            cfg.background_model = "remote".into();
            let db = engine.db.lock().unwrap();
            let thread = db.main_thread("r").unwrap();
            db.append(thread, "user", "停").unwrap();
            let reply = db.append(thread, "assistant", "继续").unwrap();
            assert!(!db.exclude_reviewed(reply.id, "旧回复").unwrap());
            let history = suggest.then(|| db.suggestion_history(thread).unwrap());
            drop(db);
            let after = AfterReply {
                limits: vec!["respect a stop".into()],
                cfg,
                slug: "r".into(),
                name: "R".into(),
                id: reply.id,
                text: "停".into(),
                reply: reply.content,
                history,
                tidy_thread: None,
            };
            block_on(after.run(&engine));
            assert!(rx.recv().unwrap().to_string().contains("respect a stop"));
            let db = engine.db.lock().unwrap();
            let rows = db.history(thread).unwrap();
            let last = rows.last().unwrap();
            assert!(!last.in_context && last.content == "继续");
            db.set_in_context(reply.id, true).unwrap();
            db.set_steps(reply.id, "task").unwrap();
            assert!(!db.exclude_reviewed(reply.id, "继续").unwrap());
        }
        drop(engine);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn chat_preempts_automatic_work_and_saves_once() {
        use crate::llm::tests::{block_on, fake_server};
        let home = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        role::create(&home, "r", &[("prompt.md".into(), "p".into()), ("role.json".into(), r#"{"name":"R"}"#.into())]).unwrap();
        let (url, _rx) = fake_server(vec![vec![serde_json::json!({"content":"在呢"})]], false);
        std::fs::write(home.join("config.yaml"), format!("models:\n  - name: local\n    model: l\n    base_url: {url}\n")).unwrap();
        let engine = Engine::new(home.clone()).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        engine.on_event(move |e| {
            if let Event::Maintenance(state) = e {
                tx.send(state.stage).unwrap();
            }
        });
        block_on(async {
            let work = engine.automatic("r", async {
                let mut progress = engine.progress("r", "memory", 3);
                progress.update("generating");
                let _turn = engine.turn.lock().await;
                std::future::pending().await
            });
            let send = async {
                assert!(engine.busy("r"));
                assert_eq!(engine.maintenance("r").unwrap().stage, "generating");
                assert!(engine.maintenance("other").is_none());
                assert!(engine.reset_role("r", false).is_err());
                engine.reply("send", "r", "你好", None, &[], None, true, &NoApprover, &Deferred(&engine, "r"), |_| {}).await
            };
            let (work, reply) = tokio::time::timeout(std::time::Duration::from_secs(5), futures_util::future::join(work, send)).await.unwrap();
            work.unwrap();
            assert!(reply.unwrap().is_some());
        });
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), ["generating", "paused"]);
        assert!(engine.maintenance("r").is_none());
        assert!(!engine.busy("r"));
        let db = engine.db.lock().unwrap();
        let rows = db.history(db.main_thread("r").unwrap()).unwrap();
        assert_eq!(rows.iter().map(|m| m.content.as_str()).collect::<Vec<_>>(), ["你好", "在呢"]);
        drop(db);
        drop(engine);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_turn_stopped_while_queued_never_speaks_or_saves() {
        use crate::llm::tests::block_on;
        let home = std::env::temp_dir().join(format!("yori-engine-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("config.yaml"), "default_model: m\nmodels:\n  - name: m\n    base_url: http://127.0.0.1:9/v1\n    model: m\n").unwrap();
        role::create(&home, "r", &[("prompt.md".into(), "p".into()), ("role.json".into(), r#"{"name":"R"}"#.into())]).unwrap();
        let engine = Engine::new(home.clone()).unwrap();
        struct NoSpawn;
        impl Spawn for NoSpawn {
            fn spawn(&self, _: Job) {}
        }
        block_on(async {
            // 别的事占着队：这一轮排在后面
            let guard = engine.try_hold_exclusive("r", "reset".into()).unwrap().unwrap();
            assert!(engine.hold("r", "send".into()).is_err());
            drop(guard);
            let held = engine.turn.lock().await;
            let first = engine.role_turn("a").await;
            let _other = engine.role_turn("b").await;
            assert!(futures_util::FutureExt::now_or_never(engine.role_turn("a")).is_none());
            drop(first);
            let cloud = crate::llm::tests::cfg("https://example.org/v1");
            assert!(engine.local_turn(&cloud).await.is_none());
            let reply = engine.reply("k", "r", "你好", None, &[], None, false, &NoApprover, &NoSpawn, |_| {});
            let stop = async {
                tokio::task::yield_now().await;
                assert!(engine.busy("r"), "排队时就登记了");
                engine.cancel("k");
                drop(held);
            };
            let (out, ()) = futures_util::future::join(reply, stop).await;
            assert!(matches!(out, Ok(None)), "轮到了也不说");
        });
        assert!(!engine.busy("r"));
        let db = engine.db.lock().unwrap();
        assert!(db.history(db.main_thread("r").unwrap()).unwrap().is_empty(), "用户那句话没存");
        drop(db);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn old_reply_preview_excludes_future_turns_and_does_not_mutate_history() {
        use crate::llm::tests::{block_on, fake_server};
        let home = std::env::temp_dir().join(format!("yori-preview-{}", uuid::Uuid::new_v4()));
        role::create(&home, "r", &[("prompt.md".into(), "p".into()), ("role.json".into(), r#"{"name":"R"}"#.into())]).unwrap();
        let (url, rx) = fake_server(vec![vec![serde_json::json!({"content":"alternate"})]], false);
        std::fs::write(home.join("config.yaml"), format!("models:\n  - name: local\n    model: l\n    base_url: {url}\n")).unwrap();
        let engine = Engine::new(home.clone()).unwrap();
        let db = engine.db.lock().unwrap();
        let t = db.main_thread("r").unwrap();
        db.append(t, "user", "original question").unwrap();
        let old = db.append(t, "assistant", "old reply").unwrap();
        db.append(t, "user", "future question").unwrap();
        db.set_summary(t, old.id, "future summary").unwrap();
        drop(db);
        let preview = block_on(engine.regenerate("k", "r", old.id, None, |_| {})).unwrap().unwrap();
        assert_eq!(preview.content, "alternate");
        let request = rx.recv().unwrap().to_string();
        assert!(request.contains("original question") && !request.contains("future") && !request.contains("old reply"));
        let rows = engine.db.lock().unwrap().history(t).unwrap();
        assert_eq!(rows.len(), 3);
        assert!(rows[1].in_context);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn explicit_skill_uses_local_worker_for_the_whole_turn() {
        use crate::llm::tests::{block_on, fake_server};
        let home = std::env::temp_dir().join(format!("yori-skill-route-{}", uuid::Uuid::new_v4()));
        role::create(&home, "r", &[("prompt.md".into(), "p".into()), ("role.json".into(), r#"{"name":"R"}"#.into())]).unwrap();
        let path = skill::dir(&home).join("weekly");
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("SKILL.md"), "weekly instructions").unwrap();
        let (url, rx) = fake_server(vec![vec![serde_json::json!({"content":r#"{"task":null}"#})], vec![serde_json::json!({"content":"done"})]], false);
        std::fs::write(home.join("config.yaml"), format!("models:\n  - name: cloud\n    model: c\n    base_url: https://example.invalid\n  - name: local\n    model: l\n    base_url: {url}\nagent:\n  model: local\n")).unwrap();
        let engine = Engine::new(home.clone()).unwrap();
        struct NoSpawn;
        impl Spawn for NoSpawn {
            fn spawn(&self, _: Job) {
                unreachable!()
            }
        }
        let (msg, _) = block_on(engine.reply("k", "r", "/weekly", Some("cloud"), &[], None, false, &NoApprover, &NoSpawn, |_| {})).unwrap().unwrap();
        assert_eq!(msg.model, "local");
        assert!(rx.recv().unwrap().to_string().contains("weekly instructions"));
        assert_eq!(rx.recv().unwrap()["model"], "l");
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn helpers_fall_back_to_the_main_model() {
        let mut cfg: Config = toml::from_str("[[models]]\nname = \"local\"\nbase_url = \"http://127.0.0.1:8000/v1\"\nmodel = \"q\"\n\n[[models]]\nname = \"ds\"\nbase_url = \"https://api.example.com\"\nmodel = \"d\"").unwrap();
        cfg = cfg.with_model(Some("local")).unwrap();
        // 没配后台模型：只有主模型，要排队
        let only: Vec<_> = helpers(&cfg).into_iter().map(|(c, local)| (c.model, local)).collect();
        assert_eq!(only, [("q".to_string(), true)]);
        // 配了在别处的后台模型：先用它、不排队，失败了退回主模型
        cfg.background_model = "ds".into();
        let both: Vec<_> = helpers(&cfg).into_iter().map(|(c, local)| (c.model, local)).collect();
        assert_eq!(both, [("d".to_string(), false), ("q".to_string(), true)]);
    }

    #[test]
    fn speak_saves_generated_image_with_fallback_when_llm_fails() {
        use crate::llm::tests::block_on;
        let home = std::env::temp_dir().join(format!("yori-speak-fallback-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("images/r")).unwrap();
        let img = home.join("images/r/pic.png");
        std::fs::write(&img, b"\x89PNG\r\n\x1a\n").unwrap();
        std::fs::write(home.join("config.yaml"), "default_model: m\nmodels:\n  - name: m\n    base_url: http://127.0.0.1:9/v1\n    model: m\n").unwrap();
        role::create(&home, "r", &[("prompt.md".into(), "p".into()), ("role.json".into(), r#"{"name":"R"}"#.into())]).unwrap();
        let engine = Engine::new(home.clone()).unwrap();
        let spoken = Arc::new(Mutex::new(Vec::<Message>::new()));
        let spoken_c = spoken.clone();
        engine.on_event(move |ev| {
            if let Event::Spoke { message, .. } = ev {
                spoken_c.lock().unwrap().push(message);
            }
        });
        let cfg = config::load(&home).unwrap();
        let rec = ToolRecord {
            name: "generate_image".into(),
            args: r#"{"prompt":"a cat","prompt_zh":"一只猫"}"#.into(),
            result: "The image was generated.".into(),
            status: "ok".into(),
            image: Some(img.display().to_string()),
            confirmed: true,
        };
        let msg = block_on(engine.speak("r", &cfg, "notice", vec![rec], "好了。", None, None, None)).unwrap().unwrap();
        assert_eq!(msg.content, "好了。");
        assert_eq!(msg.tools.len(), 1);
        assert_eq!(msg.tools[0].image.as_deref(), Some(img.display().to_string().as_str()));
        assert_eq!(spoken.lock().unwrap().len(), 1, "保底落库后仍会推送 spoke 事件");
        let db = engine.db.lock().unwrap();
        let thread = db.main_thread("r").unwrap();
        let items = library::items(&db.tool_calls(thread).unwrap(), &db.history(thread).unwrap(), &home, "r");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].target, img.display().to_string());
        drop(db);
        assert!(std::fs::read_to_string(home.join("error.log")).unwrap().contains("主动开口转述失败"));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn build_image_job_builds_confirm_card_and_warns_when_refs_ignored() {
        let home = std::env::temp_dir().join(format!("yori-build-image-job-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        role::create(&home, "2b", &[("prompt.md".into(), "p".into()), ("role.json".into(), r#"{"name":"2B"}"#.into())]).unwrap();
        std::fs::create_dir_all(home.join("roles/2b/refs")).unwrap();
        let ref_img = home.join("roles/2b/refs/1.png");
        std::fs::write(&ref_img, b"\x89PNG\r\n\x1a\n").unwrap();
        std::fs::write(
            home.join("config.yaml"),
            "default_model: m\nmodels:\n  - name: m\n    base_url: http://127.0.0.1:8000/v1\n    model: m\nimage:\n  model: local\n  local_model: z-image-turbo\n  size: 1344x768\n",
        )
        .unwrap();
        let engine = Engine::new(home.clone()).unwrap();
        let job = engine.build_image_job("2b", "2B portrait in soft light", "", None, None, true, false, None).unwrap();
        match job {
            Job::Image { prompt, refs, confirm, .. } => {
                assert_eq!(prompt, "2B portrait in soft light");
                assert_eq!(refs, vec![ref_img.canonicalize().unwrap().display().to_string()]);
                let card = confirm.expect("直接送画图应带确认卡片");
                assert!(card.editable && card.size == "1344x768");
                assert!(
                    card.lines.iter().any(|(k, v)| k == "参考图" && v.contains("她的 1 张") && v.contains("z-image-turbo 用不了参考图")),
                    "{:?}",
                    card.lines
                );
            }
            other => panic!("unexpected job: {other:?}"),
        }
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn failed_background_job_settles_immediately() {
        let home = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&home).unwrap();
        let engine = Engine::new(home.clone()).unwrap();
        let job = Job::Task { local_only: true, task: "read".into(), job_id: "test".into() };
        let db = engine.db.lock().unwrap();
        let t = db.main_thread("r").unwrap();
        let m = db.append(t, "assistant", "working").unwrap();
        db.track_job("r", &job, true).unwrap();
        db.add_tool_calls(m.id, &[job.record(&Ok("Started in the background.".into()), None)]).unwrap();
        drop(db);
        assert_eq!(crate::llm::tests::block_on(engine.fail_job("r", &job, "bad config")).unwrap(), Some(m.id));
        let mut db = engine.db.lock().unwrap();
        assert_eq!(db.history(t).unwrap()[0].tools[0].status, "error");
        assert_eq!(db.recover_jobs().unwrap(), 0);
        drop(db);
        drop(engine);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn lost_submission_response_blocks_another_paid_attempt() {
        use std::io::Read;
        let home = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        role::create(&home, "r", &[("prompt.md".into(), "p".into()), ("role.json".into(), r#"{"name":"R"}"#.into())]).unwrap();
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", server.local_addr().unwrap());
        std::fs::write(home.join("config.yaml"), format!("image:\n  model: gpt-image-2-ext\n  api_url: {url}\n  api_key: fixture\n")).unwrap();
        let engine = Engine::new(home.clone()).unwrap();
        let db = engine.db.lock().unwrap();
        let t = db.main_thread("r").unwrap();
        let mid = db.append(t, "assistant", "drawing").unwrap().id;
        let job = engine.build_image_job("r", "cat", "", None, None, false, false, Some(mid)).unwrap();
        db.track_job("r", &job, true).unwrap();
        drop(db);
        let receiver = std::thread::spawn(move || {
            let (mut socket, _) = server.accept().unwrap();
            let mut data = [0; 4096];
            let n = socket.read(&mut data).unwrap();
            assert!(data[..n].starts_with(b"POST /v1/images/generations "));
        });
        let out = crate::llm::tests::block_on(engine.run_cancellable_job("r", None, &job, &Cancel::default())).unwrap().unwrap();
        receiver.join().unwrap();
        assert!(out.error.unwrap().contains("结果未知"));
        let db = engine.db.lock().unwrap();
        assert!(db.mark_submitting(job.id()).is_err());
        assert!(db.cloud_for_tool("r", mid, 0).is_err());
        drop(db);
        drop(engine);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn restart_recovers_cloud_task_by_get_only() {
        use crate::llm::tests::block_on;
        use std::io::{Read, Write};
        let home = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        role::create(&home, "r", &[("prompt.md".into(), "p".into()), ("role.json".into(), r#"{"name":"R"}"#.into())]).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        std::fs::write(home.join("config.yaml"), format!("image:\n  model: gpt-image-2-ext\n  api_url: {url}\n  api_key: fixture\n")).unwrap();
        let engine = Engine::new(home.clone()).unwrap();
        let cfg = config::load(&home).unwrap();
        let db = engine.db.lock().unwrap();
        let t = db.main_thread("r").unwrap();
        let mid = db.append(t, "assistant", "drawing").unwrap().id;
        let job = engine.build_image_job("r", "cat", "", None, None, false, false, None).unwrap();
        db.track_job("r", &job, true).unwrap();
        db.checkpoint_image(job.id(), "task-123", &cfg.image).unwrap();
        drop(db);
        drop(engine);
        let engine = Engine::new(home.clone()).unwrap();
        let mut db = engine.db.lock().unwrap();
        db.recover_jobs().unwrap();
        let saved = db.cloud_jobs().unwrap().pop().unwrap();
        drop(db);
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut data = [0; 4096];
            let size = socket.read(&mut data).unwrap();
            let request = String::from_utf8_lossy(&data[..size]);
            let body = r#"{"data":{"status":"failed","error":{"message":"fixture rejection"}}}"#;
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            assert!(request.starts_with("GET /v1/tasks/task-123 "));
        });
        let cancel = Cancel::default();
        cancel.cancel();
        let paused = block_on(engine.resume_cloud_image(&saved, &cancel)).unwrap();
        assert!(paused.resume_on_restart);
        {
            let db = engine.db.lock().unwrap();
            assert!(db.cloud_for_tool("r", mid, 0).unwrap().is_some());
            assert!(db.restart_query(&saved).unwrap());
            assert!(!db.restart_query(&saved).unwrap());
        }
        let out = block_on(engine.resume_cloud_image(&saved, &Cancel::default())).unwrap();
        server.join().unwrap();
        assert_eq!(out.message_id, Some(mid));
        assert!(out.error.unwrap().contains("fixture rejection"));
        assert!(engine.db.lock().unwrap().cloud_jobs().unwrap().is_empty());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn run_job_image_attaches_in_place_without_speaking() {
        use crate::llm::tests::block_on;
        let home = std::env::temp_dir().join(format!("yori-image-in-place-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        role::create(&home, "2b", &[("prompt.md".into(), "p".into()), ("role.json".into(), r#"{"name":"2B"}"#.into())]).unwrap();
        std::fs::write(
            home.join("config.yaml"),
            "default_model: m\nmodels:\n  - name: m\n    base_url: http://127.0.0.1:9/v1\n    model: m\nimage:\n  model: local\n  url: http://127.0.0.1:9\n  autostart: false\n",
        )
        .unwrap();
        let engine = Engine::new(home.clone()).unwrap();
        let spoke_count = Arc::new(Mutex::new(0usize));
        let sc = spoke_count.clone();
        engine.on_event(move |ev| {
            if matches!(ev, Event::Spoke { .. }) {
                *sc.lock().unwrap() += 1;
            }
        });
        let (thread, origin_id) = {
            let db = engine.db.lock().unwrap();
            let thread = db.main_thread("2b").unwrap();
            let m = db.append(thread, "assistant", "确认卡片发过去了。").unwrap();
            db.add_tool_calls(
                m.id,
                &[ToolRecord {
                    name: "generate_image".into(),
                    args: serde_json::json!({"prompt": "orig prompt", "_job_id": "abc", "prompt_zh": "原图"}).to_string(),
                    result: "Sent to the user for confirmation; it will be drawn in the background.".into(),
                    status: "ok".into(),
                    image: None,
                    confirmed: false,
                }],
            )
            .unwrap();
            // 后续继续聊天
            db.append(thread, "user", "继续聊").unwrap();
            db.append(thread, "assistant", "好。").unwrap();
            (thread, m.id)
        };

        let job = Job::Image {
            prompt: "orig prompt".into(),
            prompt_zh: "原图".into(),
            size: Some("1024x1024".into()),
            resolution: None,
            refs: vec![],
            confirm: None,
            job_id: "abc".into(),
            destination: config::load(&home).unwrap().image.destination(),
            anchor_message_id: None,
        };
        let cancelled = Cancel::default();
        cancelled.cancel();
        assert!(block_on(engine.run_cancellable_job("2b", None, &job, &cancelled)).unwrap().is_none());
        // 生成已结束、等待占位落库时取消，仍需结算已知结果。
        block_on(async {
            let guard = engine.role_turn("2b").await;
            let mut late = job.clone();
            if let Job::Image { destination, job_id, .. } = &mut late {
                destination.1 = "https://other.example".into();
                *job_id = "late".into();
            }
            let stop = Cancel::default();
            let run = engine.run_cancellable_job("2b", None, &late, &stop);
            let release = async {
                tokio::task::yield_now().await;
                stop.cancel();
                drop(guard);
            };
            let (outcome, ()) = futures_util::future::join(run, release).await;
            assert!(outcome.unwrap().unwrap().error.unwrap().contains("重新确认"));
        });
        let mut changed = job.clone();
        if let Job::Image { destination, anchor_message_id, .. } = &mut changed {
            destination.1 = "https://other.example".into();
            *anchor_message_id = Some(-1);
        }
        let blocked = block_on(engine.run_cancellable_job("2b", None, &changed, &Cancel::default())).unwrap().unwrap();
        assert!(blocked.error.unwrap().contains("重新确认"));
        let out = block_on(engine.run_cancellable_job("2b", None, &job, &Cancel::default())).unwrap().unwrap();
        assert_eq!(out.message_id, Some(origin_id), "结果必须回挂到发起它的原消息");
        assert!(out.error.is_some(), "未启动生图服务应返回错误而非吞掉");
        assert_eq!(*spoke_count.lock().unwrap(), 0, "画图结束绝不再触发 Spoke 插话");
        let h = engine.db.lock().unwrap().history(thread).unwrap();
        assert_eq!(h.len(), 3, "对话条数不变，不往末尾插入新消息");
        assert_eq!(h[0].tools[0].status, "error", "原消息上的 tool_call 已原地更新为 error");
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn narrator_messages_are_invisible_to_role_prepare_and_taint() {
        let home = std::env::temp_dir().join(format!("yori-narrator-iso-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        role::create(&home, "2b", &[("prompt.md".into(), "你是 2B。\n\n## Pictures\nsilver bob hair".into()), ("role.json".into(), r#"{"name":"2B"}"#.into())])
            .unwrap();
        std::fs::write(home.join("config.yaml"), "default_model: m\nmodels:\n  - name: m\n    base_url: http://127.0.0.1:8000/v1\n    model: m\n").unwrap();
        let engine = Engine::new(home.clone()).unwrap();
        let cfg = config::load(&home).unwrap();
        let persona = role::persona(&home, "2b").unwrap();

        let db = engine.db.lock().unwrap();
        let thread = db.main_thread("2b").unwrap();
        db.append(thread, "user", "今天真冷。").unwrap();
        db.append(thread, "assistant", "进屋吧。").unwrap();
        // 旁白通道消息：带隐私网址和工具记录，但对角色必须完全不可见
        let nu = db.append_with(thread, "user", "帮我查 https://secret.example.com", "narrator", false).unwrap();
        let na = db.append_with(thread, "assistant", "查好了。", "narrator", false).unwrap();
        db.add_tool_calls(
            na.id,
            &[ToolRecord {
                name: "read_file".into(),
                args: r#"{"path":"/tmp/x"}"#.into(),
                result: "secret".into(),
                status: "ok".into(),
                image: None,
                confirmed: false,
            }],
        )
        .unwrap();
        assert_eq!(nu.channel, "narrator");

        let history = db.history(thread).unwrap();
        let (role_msgs, _) = engine.prepare(&db, &cfg, &persona, thread, &history, cfg.history_budget).unwrap();
        let joined = role_msgs.iter().map(|m| m.content.as_str()).collect::<Vec<_>>().join("\n");
        assert!(joined.contains("今天真冷。") && joined.contains("进屋吧。"));
        assert!(!joined.contains("secret.example.com") && !joined.contains("查好了。"), "角色上下文绝不能包含旁白消息：{joined}");

        let (local, web, urls) = recent_taint(&history);
        assert!((!local && !web && urls.is_empty()), "角色 taint 不应受旁白通道污染");
        assert!(recent_tool_groups(&history).is_empty(), "角色预加载工具分组不应受旁白通道影响");
        let (n_local, _, n_urls) = recent_taint_filtered(&history, true);
        assert!(n_local && n_urls.iter().any(|u| u.contains("secret.example.com")), "旁白通道自身仍应保留 taint 与白名单跟踪");
        drop(db);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn draw_message_anchors_image_job_without_inserting_chat() {
        use crate::llm::tests::{block_on, fake_server};
        struct Rec(Mutex<Vec<Job>>);
        impl Spawn for Rec {
            fn spawn(&self, job: Job) {
                self.0.lock().unwrap().push(job);
            }
        }
        let home = std::env::temp_dir().join(format!("yori-draw-msg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        role::create(&home, "2b", &[("prompt.md".into(), "你是 2B。\n\n## Pictures\nsilver bob hair".into()), ("role.json".into(), r#"{"name":"2B"}"#.into())])
            .unwrap();
        let text = |content: &str| serde_json::json!({"content": content});
        let long_prompt = "2B with silver bob hair and delicate pale skin standing quietly beside a misty rain-streaked apartment window during blue twilight hour, wearing a dark fitted high-collar dress with fine fabric folds, soft cool daylight diffusing across her profile and collarbone, tiny water droplets glowing on the glass pane, warm dim interior shadows behind her, quiet candid waist-up 35mm film photograph with natural skin texture, shallow depth of field, subtle grain, atmospheric mood, realistic lighting and reflections";
        let tool_call = serde_json::json!({"tool_calls":[{"index":0,"id":"c1","function":{"name":"generate_image","arguments": serde_json::json!({"prompt": long_prompt, "prompt_zh": "雾雨窗边的 2B"}).to_string()}}]});
        let (url, _rx) = fake_server(
            vec![
                vec![text(r#"{"task":"Draw 2B standing by a misty rain window.","private":true,"her":true,"refs":[]}"#)],
                vec![tool_call],
                vec![text("Sent for confirmation.")],
            ],
            false,
        );
        std::fs::write(home.join("config.yaml"), format!("default_model: m\nmodels:\n  - name: m\n    base_url: {url}\n    model: m\n")).unwrap();
        let engine = Engine::new(home.clone()).unwrap();
        let (thread, target_id) = {
            let db = engine.db.lock().unwrap();
            let thread = db.main_thread("2b").unwrap();
            db.append(thread, "user", "你在看窗外吗？").unwrap();
            let m = db.append(thread, "assistant", "她安静地望着雾蒙蒙的雨窗。").unwrap();
            db.append(thread, "user", "后面又聊了别的").unwrap();
            (thread, m.id)
        };
        let spawner = Rec(Mutex::new(vec![]));
        block_on(engine.draw_message("draw-1", "2b", target_id, None, &NoApprover, &spawner, |_| {})).unwrap();
        let jobs = spawner.0.lock().unwrap();
        assert_eq!(jobs.len(), 1);
        match &jobs[0] {
            Job::Image { anchor_message_id, confirm, .. } => {
                assert_eq!(*anchor_message_id, Some(target_id), "「画这一段」必须把画图任务锚定到原消息");
                assert!(confirm.is_some(), "应带确认卡片");
            }
            other => panic!("unexpected job: {other:?}"),
        }
        let h = engine.db.lock().unwrap().history(thread).unwrap();
        assert_eq!(h.len(), 3, "「画这一段」不往对话里插入任何额外消息");
        std::fs::remove_dir_all(home).unwrap();
    }
}
