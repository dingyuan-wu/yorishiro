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
    /// 她主动说了一句（后台任务做完、到点的提醒、主动开口）
    Spoke { role: String, message: Message },
    /// 猜的用户下一句。`after` 是接在哪条回复后面：界面上最新的回复不是它时，这条提示已经过时了
    Suggested { role: String, after: i64, text: String },
    /// 回复之后判断出的情绪：calm / pleased / annoyed
    Judged { id: i64, mood: String },
    /// 发一条系统通知：窗口不在前面时，到点的提醒和她主动说的话靠它让人看到
    Notify { title: String, body: String },
}

pub struct Engine {
    pub dir: PathBuf,
    pub db: Mutex<Db>,
    pub images: ImageServer,
    /// 正在进行和排着队的事：每一轮回复、她主动说的话、对一个角色的后台整理各占一条。
    /// 回复在排队之前就登记，排队时点停止也停得下来
    running: Mutex<Vec<Busy>>,
    /// 每次登记分配唯一编号，结束时按编号精准移除，避免同名 key 并发误删另一条守卫
    next_busy: AtomicU64,
    /// 一次只生成一轮：所有角色、所有窗口的回复和她主动说的话，按到达的先后排队（tokio 的锁先到先得）。
    /// 本机模型同时跑两轮只会互相拖慢、抢内存，同一个角色两轮交错还会把顺序弄乱
    // ponytail: 全局一把锁，云端模型也跟着排队；要让云端并行，按模型的 base_url 分锁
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

/// 后台的事依次试哪些模型：配了后台模型（或办事模型）先用它，不通、被拒了退回主模型。
/// 第二项为真表示和主模型在同一个服务上，要排进队里，不跟对话抢本机模型
// ponytail: 按服务地址是否和主模型相同判断；主模型在云端、后台用本机时不排队，真遇到再按地址是不是本机来判断
fn helpers(cfg: &Config) -> Vec<(Config, bool)> {
    let mut out: Vec<(Config, bool)> = cfg
        .background()
        .map(|c| {
            let local = c.base_url == cfg.base_url;
            (c, local)
        })
        .into_iter()
        .collect();
    out.push((quick(cfg), true));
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
    tool::recent_groups(
        history.iter().rev().filter(|m| m.in_context || (include_narrator && m.channel == "narrator")).take(6).flat_map(|m| &m.tools),
    )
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
        if self.0.contains(&card.tool.as_str()) { Decision::Approve } else { Decision::Deny }
    }
}

/// 正在进行或排着队的一件事
struct Busy {
    id: u64,
    slug: String,
    /// 界面停止它时用的编号。她主动说的话、后台整理用 `speak:`、`tend:` 开头的编号，界面停不了
    key: String,
    cancel: Arc<Cancel>,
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
        let Self { cfg, slug, name, id, text, reply, history, tidy_thread } = self;
        let summarize = async {
            let Some(thread) = tidy_thread else { return };
            // 原子检查空闲并占位：她又在回复、清空、或者后台循环正在整理她就让开
            let Ok(Some((_, _running))) = engine.try_hold_exclusive(&slug, format!("tend:{slug}")) else { return };
            let stretch = {
                let Ok(db) = engine.db.lock() else { return };
                let Ok(history) = db.history(thread) else { return };
                let Ok(digested) = db.digested(thread) else { return };
                life::stretch(&history, digested).to_vec()
            };
            if stretch.iter().any(|m| m.sender == "user" && m.in_context) {
                let _ = engine.digest(&cfg, &slug, &name, thread, &stretch).await;
            }
        };
        let guess = async {
            let Some(history) = &history else { return };
            // 猜不出来、调用失败都当作没有提示
            if let Ok(text) = background!(engine, &cfg, |c| suggest::suggest(&c, &name, history)) {
                if !text.is_empty() {
                    engine.emit(Event::Suggested { role: slug.clone(), after: id, text });
                }
            }
        };
        let judge = async {
            if !cfg.judge {
                return;
            }
            // 只判断情绪，反映到立绘上。判定失败（模型不通等）就当没发生，不打扰对话
            if let Ok(verdict) = background!(engine, &cfg, |c| judge::judge(&c, &[], &text, &reply)) {
                engine.emit(Event::Judged { id, mood: verdict.mood });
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

impl Engine {
    pub fn new(dir: PathBuf) -> crate::Result<Self> {
        let db = Db::open(&dir.join("yorishiro.db"))?;
        Ok(Self {
            images: ImageServer::new(&dir),
            dir,
            db: Mutex::new(db),
            running: Mutex::default(),
            next_busy: AtomicU64::new(1),
            turn: Default::default(),
            emit: OnceLock::new(),
            jobs: OnceLock::new(),
        })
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
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(self.dir.join("error.log")) {
            let _ = writeln!(f, "{} {msg}", context::now_local());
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
    fn prepare(&self, db: &Db, cfg: &Config, persona: &role::Persona, thread: i64, history: &[Message], budget: usize) -> Result<(Vec<ChatMessage>, usize), String> {
        let role = &persona.role;
        // 第几轮：决定这次带哪几句台词做风格锚点（只算进入角色上下文的消息，旁白指令不影响）
        let turn = history.iter().filter(|m| m.sender == "user" && m.in_context).count();
        let (upto, summary) = db.summary(thread).map_err(err)?.unwrap_or_default();
        // 已经概括进摘要的不再带原文（手动压缩之后，窗口从这里开始）
        let live = context::live(history, upto);
        let extra_rules = profile::load_rules(&self.dir);
        let extras = context::Extras {
            now: &context::now_local(),
            voice: &context::anchors(&persona.voice, turn),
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
        // 用户写的关于自己的档案跟在人设后面，所有角色都带
        let prompt = context::with_user(&role.prompt, &profile::load(&self.dir));
        // 历史之外的内容有多大；加上历史超过总上限的话，这一轮少带些历史，免得请求被模型拒绝
        let fixed: usize = context::assemble(&prompt, &[], 0, &extras).iter().map(|m| context::estimate_tokens(&m.content)).sum::<usize>() + self.definitions_size(cfg, history);
        let budget = context::fit_budget(budget, cfg.context_limit, fixed);
        Ok((context::assemble(&prompt, live, budget, &extras), budget))
    }

    /// 为 `@旁白` 或「画这一段」组装上下文（非角色扮演）：系统提示词 + 角色外貌设定 + 记忆索引 + 最近的剧情消息。
    /// - `up_to_message_id` 给出时截断到该条消息为止（让「画这一段」严格还原当时的场景与衣着）；
    /// - `include_narrator` 为真时带上最近的旁白指令与回复，便于连续微调。
    /// 返回 `(消息列表, 角色外貌设定, 长期记忆索引)`。
    fn prepare_narrator_context(
        &self,
        cfg: &Config,
        persona: &role::Persona,
        history: &[Message],
        up_to_message_id: Option<i64>,
        include_narrator: bool,
    ) -> (Vec<ChatMessage>, String, String) {
        let role = &persona.role;
        let looks = agent::section(&role.prompt, "Pictures");
        let mem_idx = memory::index(&memory::dir(&self.dir, &role.slug));
        let mut sys = format!(
            "{}\n\nCurrent local time: {}\nCharacter in this story: {}",
            agent::NARRATOR_SPEAK_PROMPT,
            context::now_local(),
            role.name
        );
        if !looks.is_empty() {
            sys.push_str(&format!("\n\nCharacter appearance (for pictures/descriptions involving {}):\n{looks}", role.name));
        }
        if !mem_idx.is_empty() {
            sys.push_str(&format!("\n\nMemory index (includes drawing rules if any):\n{mem_idx}"));
        }
        if include_narrator {
            sys.push_str("\n\nUser messages prefixed with [旁白指令] are direct out-of-character instructions to you (and the assistant reply immediately following one is your own previous reply); all other messages are the in-story dialogue between the user and the character.");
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
        let history = db.history(thread).map_err(err)?;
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
        Ok(ContextUsage {
            parts,
            budget,
            limit: cfg.context_limit,
            in_window: window.len(),
            messages: history.iter().filter(|m| m.in_context).count(),
            compactable: live.iter().filter(|m| m.in_context).count().saturating_sub(memory::KEEP),
        })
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
        let (thread, old) = {
            let db = self.db.lock().map_err(err)?;
            let thread = db.main_thread(&slug).map_err(err)?;
            let history = db.history(thread).map_err(err)?;
            let live = context::live(&history, db.summary(thread).map_err(err)?.map_or(0, |s| s.0));
            (thread, live[..live.len().saturating_sub(memory::KEEP)].to_vec())
        };
        let Some(target) = old.last().map(|m| m.id).filter(|_| old.iter().any(|m| m.in_context)) else { return Ok(0) };
        for _ in 0..COMPACT_ROUNDS {
            let stretch = {
                let db = self.db.lock().map_err(err)?;
                let digested = db.digested(thread).map_err(err)?;
                if digested >= target {
                    break;
                }
                life::stretch(&db.history(thread).map_err(err)?, digested).to_vec()
            };
            if let Err(e) = self.digest(&cfg, &slug, &name, thread, &stretch).await {
                // 已经整理好的那部分照样压掉
                self.log_error(&format!("压缩前整理 {slug} 失败：{e}"));
                break;
            }
        }
        let db = self.db.lock().map_err(err)?;
        let cut = target.min(db.digested(thread).map_err(err)?);
        let n = old.iter().filter(|m| m.id <= cut).count();
        if n == 0 {
            return Err("整理没有成功，对话没有动".into());
        }
        let summary = db.summary(thread).map_err(err)?.unwrap_or_default().1;
        db.set_summary(thread, cut, &summary).map_err(err)?;
        Ok(n)
    }

    /// 整理一段（见 `life::stretch`）：一次调用写长期记忆、完整记录、摘要和她的状态，再记下整理到了哪。
    /// 调用方负责占着这个角色，免得同时整理两次、或者整理到一半被清空
    async fn digest(&self, cfg: &Config, slug: &str, name: &str, thread: i64, stretch: &[Message]) -> Result<(), String> {
        let Some(last) = stretch.last().map(|m| m.id) else { return Ok(()) };
        let summary = self.db.lock().map_err(err)?.summary(thread).map_err(err)?.unwrap_or_default().1;
        let out = background!(self, cfg, |c| life::digest(&c, &self.dir, slug, name, &summary, stretch))?;
        let db = self.db.lock().map_err(err)?;
        db.set_digested(thread, last).map_err(err)?;
        if let Some(summary) = out.summary {
            db.set_summary_text(thread, &summary).map_err(err)?;
        }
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
        let n = db.clear(db.main_thread(&slug).map_err(err)?).map_err(err)?;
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
        self.running.lock().map_err(err)?.push(Busy { id, slug: slug.to_string(), key, cancel: cancel.clone() });
        Ok((cancel, Running(self, id)))
    }

    /// 原子检查该角色空闲并登记：忙就返回 None，消除 `busy()` 与 `hold()` 之间的竞态窗口
    fn try_hold_exclusive(&self, slug: &str, key: String) -> Result<Option<(Arc<Cancel>, Running<'_>)>, String> {
        let mut m = self.running.lock().map_err(err)?;
        if m.iter().any(|b| b.slug == slug) {
            return Ok(None);
        }
        let id = self.next_busy.fetch_add(1, Ordering::SeqCst);
        let cancel = Arc::new(Cancel::default());
        m.push(Busy { id, slug: slug.to_string(), key, cancel: cancel.clone() });
        Ok(Some((cancel, Running(self, id))))
    }

    /// 这个角色有没有正在进行或排着队的事
    pub fn busy(&self, slug: &str) -> bool {
        self.running.lock().is_ok_and(|m| m.iter().any(|b| b.slug == slug))
    }

    /// 有没有用户发来、正在回复或排着队的话
    fn replying(&self) -> bool {
        self.running.lock().is_ok_and(|m| m.iter().any(|b| !b.key.starts_with("speak:") && !b.key.starts_with("tend:")))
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
        let mcp_tools = {
            use futures_util::future::{select, Either};
            use std::pin::pin;
            match select(pin!(mcp::catalog(&cfg.mcp, false)), pin!(cancel.cancelled())).await {
                Either::Left(((tools, _), _)) => tools,
                Either::Right(_) => return Ok(None),
            }
        };
        let _turn = self.turn.lock().await;
        if cancel.is_cancelled() {
            return Ok(None);
        }
        // 拿到队锁后再读一次配置，确保排队期间改的设置生效
        let cfg = config::load(&self.dir).and_then(|c| c.with_model(model)).map_err(err)?;
        // 模型没标可以开关思考，就一个字都不多发
        let switchable = cfg.models.iter().any(|m| m.thinking && m.model == cfg.model && m.base_url == cfg.base_url);
        let cfg = cfg.with_thinking(thinking.filter(|_| switchable));

        // 锁只在同步段内持有，不跨 await
        let (thread, messages, tidy_thread, attached, preload, taint) = {
            let db = self.db.lock().map_err(err)?;
            let thread = db.main_thread(&role.slug).map_err(err)?;
            let paths = images.iter().enumerate().map(|(n, data)| library::save_upload(&self.dir, &role.slug, data, n)).collect::<crate::Result<Vec<_>>>().map_err(err)?;
            let sent = db.append(thread, "user", text).map_err(err)?;
            if !paths.is_empty() {
                db.set_images(sent.id, &paths).map_err(err)?;
            }
            let history = db.history(thread).map_err(err)?;
            let (messages, budget) = self.prepare(&db, &cfg, &persona, thread, &history, cfg.history_budget)?;
            let upto = db.summary(thread).map_err(err)?.map_or(0, |s| s.0);
            // 有消息已经挤出窗口、还没整理过：回复之后再现查库整理，不等用户停下来
            let digested = db.digested(thread).map_err(err)?;
            let live = context::live(&history, upto);
            let left = live[..context::window_start(live, budget)].iter().any(|m| m.id > digested);
            let tidy_thread = left.then_some(thread);
            // 用户最近发来的图：她画图时可以拿来当参考图。和发给模型看的是同一条（见 context）
            let attached = history.iter().rev().find(|m| m.in_context && m.sender == "user" && !m.images.is_empty()).map(|m| m.images.clone()).unwrap_or_default();
            let preload = recent_tool_groups(&history);
            (thread, messages, tidy_thread, attached, preload, recent_taint(&history))
        };

        // 工具按需加载：闲聊时只带核心工具，办事时模型自己 load_tools；最近用过的分组先带上
        let tools = Tools::new(&cfg, &self.images, approver, &self.dir).for_role(&role.slug).in_background(spawner).with_mcp(&mcp_tools).with_attached(&attached).lazy(&preload).tainted(taint.0, taint.1).seen_urls(taint.2);
        let definitions = tools.definitions();
        let outcome = agent::respond(&cfg, &role.name, messages, &definitions, &cancel, tools, on_event).await.map_err(err)?;
        // 一个字都没说就被停止：不存回复；但已经执行过的工具（写了文件、记了东西）要留下记录，
        // 不然资料库里看不到，下一轮她也不知道自己做过
        if outcome.text.is_empty() {
            if !outcome.calls.is_empty() {
                let db = self.db.lock().map_err(err)?;
                let message = db.append(thread, "assistant", "（停止了）").map_err(err)?;
                db.add_tool_calls(message.id, &outcome.calls).map_err(err)?;
                db.set_steps(message.id, &outcome.steps).map_err(err)?;
            }
            return Ok(None);
        }

        let message = {
            let db = self.db.lock().map_err(err)?;
            let mut message = db.append(thread, "assistant", &outcome.text).map_err(err)?;
            db.add_tool_calls(message.id, &outcome.calls).map_err(err)?;
            // 选了哪个就记哪个：同一个模型配了两个名字（比如带不带思考）时，按名字分得开
            message.model = model.map_or_else(|| model_name(&cfg), String::from);
            db.set_model(message.id, &message.model).map_err(err)?;
            message.tools = outcome.calls;
            db.set_steps(message.id, &outcome.steps).map_err(err)?;
            message.steps = outcome.steps;
            if !outcome.thinking.is_empty() {
                db.set_thinking(message.id, &outcome.thinking).map_err(err)?;
                message.thinking = outcome.thinking;
            }
            message
        };
        let after = AfterReply {
            history: if cfg.suggest { Some(self.db.lock().map_err(err)?.history(thread).map_err(err)?) } else { None },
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
        let mcp_tools = {
            use futures_util::future::{select, Either};
            use std::pin::pin;
            match select(pin!(mcp::catalog(&cfg.mcp, false)), pin!(cancel.cancelled())).await {
                Either::Left(((tools, _), _)) => tools,
                Either::Right(_) => return Ok(None),
            }
        };
        let _turn = self.turn.lock().await;
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let cfg = config::load(&self.dir).and_then(|c| c.with_model(model)).map_err(err)?;
        let switchable = cfg.models.iter().any(|m| m.thinking && m.model == cfg.model && m.base_url == cfg.base_url);
        let cfg = cfg.with_thinking(thinking.filter(|_| switchable));

        let (thread, messages, looks, mem_idx, attached, preload, taint) = {
            let db = self.db.lock().map_err(err)?;
            let thread = db.main_thread(&role.slug).map_err(err)?;
            let paths = images.iter().enumerate().map(|(n, data)| library::save_upload(&self.dir, &role.slug, data, n)).collect::<crate::Result<Vec<_>>>().map_err(err)?;
            let sent = db.append_with(thread, "user", text, "narrator", false).map_err(err)?;
            if !paths.is_empty() {
                db.set_images(sent.id, &paths).map_err(err)?;
            }
            let history = db.history(thread).map_err(err)?;
            let (messages, looks, mem_idx) = self.prepare_narrator_context(&cfg, &persona, &history, None, true);
            let attached = history
                .iter()
                .rev()
                .find(|m| (m.in_context || m.channel == "narrator") && m.sender == "user" && !m.images.is_empty())
                .map(|m| m.images.clone())
                .unwrap_or_default();
            let preload = recent_tool_groups_filtered(&history, true);
            (thread, messages, looks, mem_idx, attached, preload, recent_taint_filtered(&history, true))
        };

        let tools = Tools::new(&cfg, &self.images, approver, &self.dir)
            .for_role(&role.slug)
            .in_background(spawner)
            .with_mcp(&mcp_tools)
            .with_attached(&attached)
            .lazy(&preload)
            .tainted(taint.0, taint.1)
            .seen_urls(taint.2);
        let definitions = tools.definitions();
        let outcome = agent::respond_narrator(&cfg, &role.name, &looks, &mem_idx, messages, &definitions, &cancel, tools, on_event).await.map_err(err)?;
        if outcome.text.is_empty() {
            if !outcome.calls.is_empty() {
                let db = self.db.lock().map_err(err)?;
                let message = db.append_with(thread, "assistant", "（停止了）", "narrator", false).map_err(err)?;
                db.add_tool_calls(message.id, &outcome.calls).map_err(err)?;
                db.set_steps(message.id, &outcome.steps).map_err(err)?;
            }
            return Ok(None);
        }

        let message = {
            let db = self.db.lock().map_err(err)?;
            let mut message = db.append_with(thread, "assistant", &outcome.text, "narrator", false).map_err(err)?;
            db.add_tool_calls(message.id, &outcome.calls).map_err(err)?;
            message.model = model.map_or_else(|| model_name(&cfg), String::from);
            db.set_model(message.id, &message.model).map_err(err)?;
            message.tools = outcome.calls;
            db.set_steps(message.id, &outcome.steps).map_err(err)?;
            message.steps = outcome.steps;
            if !outcome.thinking.is_empty() {
                db.set_thinking(message.id, &outcome.thinking).map_err(err)?;
                message.thinking = outcome.thinking;
            }
            message
        };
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
        let _turn = self.turn.lock().await;
        if cancel.is_cancelled() {
            return Ok(());
        }
        let cfg = config::load(&self.dir).and_then(|c| c.with_model(model)).map_err(err)?;
        let (messages, looks, mem_idx, attached) = {
            let db = self.db.lock().map_err(err)?;
            let thread = db.main_thread(&role.slug).map_err(err)?;
            let history = db.history(thread).map_err(err)?;
            if !history.iter().any(|m| m.id == message_id) {
                return Err("找不到要画的那条消息".into());
            }
            let (messages, looks, mem_idx) = self.prepare_narrator_context(&cfg, &persona, &history, Some(message_id), false);
            let attached = history
                .iter()
                .rev()
                .find(|m| m.id <= message_id && m.in_context && m.sender == "user" && !m.images.is_empty())
                .map(|m| m.images.clone())
                .unwrap_or_default();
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
        let mem_idx = memory::index(&memory::dir(&self.dir, &role.slug));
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
        let _turn = self.turn.lock().await;
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let raw_cfg = config::load(&self.dir).map_err(err)?;
        let speak_base = raw_cfg.clone().with_model(main_model).map_err(err)?;
        let switchable = speak_base.models.iter().any(|m| m.thinking && m.model == speak_base.model && m.base_url == speak_base.base_url);
        let speak_cfg = speak_base.with_thinking(thinking.filter(|_| switchable));
        let worker_cfg = raw_cfg.with_model(worker_model.filter(|m| !m.trim().is_empty()).or(main_model)).map_err(err)?.quick();
        let worker_label = format!("{} {}", if agent::is_local_url(&worker_cfg.base_url) { "本机" } else { "外面" }, worker_cfg.model);

        let (thread, messages, attached, preload, taint, last_user) = {
            let db = self.db.lock().map_err(err)?;
            let thread = db.main_thread(&role.slug).map_err(err)?;
            let history = db.history(thread).map_err(err)?;
            let messages = if narrator {
                self.prepare_narrator_context(&speak_cfg, &persona, &history, anchor_message_id, true).0
            } else {
                self.prepare(&db, &speak_cfg, &persona, thread, &history, speak_cfg.history_budget)?.0
            };
            let attached = history
                .iter()
                .rev()
                .find(|m| (m.in_context || (narrator && m.channel == "narrator")) && m.sender == "user" && !m.images.is_empty())
                .map(|m| m.images.clone())
                .unwrap_or_default();
            let preload = recent_tool_groups_filtered(&history, narrator);
            let last_user = history.iter().rev().find(|m| m.sender == "user" && m.in_context).map(|m| m.content.clone()).unwrap_or_default();
            (thread, messages, attached, preload, recent_taint_filtered(&history, narrator), last_user)
        };

        let tools = Tools::new(&speak_cfg, &self.images, approver, &self.dir)
            .for_role(&role.slug)
            .in_background(spawner)
            .with_mcp(&mcp_tools)
            .with_attached(&attached)
            .with_anchor(anchor_message_id)
            .lazy(&preload)
            .tainted(taint.0, taint.1)
            .seen_urls(taint.2);
        let definitions = tools.definitions();
        let outcome = agent::run_task(&worker_cfg, &speak_cfg, messages, &task, &worker_label, &definitions, &cancel, tools, on_event).await.map_err(err)?;
        // 非取消情况下把原历史消息里对应的失败步骤标为已重试，避免原条一直挂着红警告
        if !outcome.cancelled {
            if let (Some(mid), Some(idx)) = (source_message_id, source_step_index) {
                let note = if outcome.calls.is_empty() {
                    format!("已用 {worker_label} 重试（仍未执行）")
                } else {
                    format!("已用 {worker_label} 重试并执行")
                };
                if let Ok(db) = self.db.lock() {
                    let _ = db.resolve_step(mid, idx, &note);
                }
            }
        }
        let (channel, in_context) = if narrator { ("narrator", false) } else { ("role", true) };
        let final_text = if narrator { agent::strip_narrator_prefix(&outcome.text).to_string() } else { outcome.text };
        if final_text.is_empty() {
            if !outcome.calls.is_empty() {
                let db = self.db.lock().map_err(err)?;
                let message = db.append_with(thread, "assistant", "（停止了）", channel, in_context).map_err(err)?;
                db.add_tool_calls(message.id, &outcome.calls).map_err(err)?;
                db.set_steps(message.id, &outcome.steps).map_err(err)?;
            }
            return Ok(None);
        }

        let message = {
            let db = self.db.lock().map_err(err)?;
            let mut message = db.append_with(thread, "assistant", &final_text, channel, in_context).map_err(err)?;
            db.add_tool_calls(message.id, &outcome.calls).map_err(err)?;
            message.model = main_model.map_or_else(|| model_name(&speak_cfg), String::from);
            db.set_model(message.id, &message.model).map_err(err)?;
            message.tools = outcome.calls;
            db.set_steps(message.id, &outcome.steps).map_err(err)?;
            message.steps = outcome.steps;
            if !outcome.thinking.is_empty() {
                db.set_thinking(message.id, &outcome.thinking).map_err(err)?;
                message.thinking = outcome.thinking;
            }
            message
        };
        let after = if narrator {
            None
        } else {
            Some(AfterReply {
                history: if speak_cfg.suggest { Some(self.db.lock().map_err(err)?.history(thread).map_err(err)?) } else { None },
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
            let history = db.history(thread).map_err(err)?;
            history
                .iter()
                .rev()
                .find(|m| (m.in_context || m.channel == "narrator") && m.sender == "user" && !m.images.is_empty())
                .map(|m| m.images.iter().filter(|p| Path::new(p).is_file()).cloned().collect::<Vec<_>>())
                .unwrap_or_default()
        } else {
            vec![]
        };
        let own = if with_me { role::refs(&self.dir, role_slug) } else { vec![] };
        let refs = if !attached.is_empty() { attached.clone() } else { own.clone() };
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
                said.push(if attached.is_empty() { "对话里没有找到你发的图".into() } else { format!("你发的 {} 张", attached.len()) });
            }
            if with_me && attached.is_empty() {
                said.push(if own.is_empty() { "这个角色还没有放参考图".into() } else { format!("她的 {} 张", own.len()) });
            }
            if !image::takes_refs(cfg.image.active_model()) {
                said.push(format!("当前模型 {} 用不了参考图，会被忽略", cfg.image.active_model()));
            }
            lines.push(("参考图".to_string(), said.join("；")));
        }

        let card = Card {
            tool: "generate_image".into(),
            title: "画图".into(),
            lines,
            risk: Risk::External,
            can_always: false,
            editable: true,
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
            confirm: Some(card),
            orig_prompt: prompt.to_string(),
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

    /// 在后台做一件事：
    /// - 画图（`Job::Image`）：不调 LLM 插话、不往对话末尾插入新消息，而是原地把成品图/报错回挂到发起它的原消息下，由界面轻量提醒；
    /// - 帮手（`Job::Task`）：产出文字报告，做完后仍由角色用自己的口吻转述给用户。
    pub async fn run_job(&self, slug: &str, model: Option<&str>, job: &Job) -> Result<JobOutcome, String> {
        let cfg = config::load(&self.dir).and_then(|c| c.with_model(model)).map_err(err)?;
        match job {
            Job::Image { prompt, size, refs, resolution, orig_prompt, anchor_message_id, .. } => {
                let req = ImageRequest { prompt: prompt.clone(), size: size.clone(), seed: None, refs: refs.clone(), resolution: resolution.clone() };
                let (result, image) = match image::generate(&self.images, &cfg.image, &req, slug).await.map(|v| v.into_iter().next()) {
                    Ok(Some(img)) => (Ok("The image was generated.".to_string()), Some(img.path)),
                    Ok(None) => (Err("the image service returned no image.".to_string()), None),
                    Err(e) => (Err(e.to_string()), None),
                };
                let record = job.record(&result, image.clone());
                let settle_once = || -> Result<Option<i64>, String> {
                    let db = self.db.lock().map_err(err)?;
                    let thread = db.main_thread(slug).map_err(err)?;
                    db.settle_image(thread, Some(orig_prompt.as_str()), *anchor_message_id, &record).map_err(err)
                };
                let mut message_id = settle_once()?;
                // 极速失败时可能比发起它的 `reply()` 落库还早：此时才等一次 `turn` 锁再匹配，平时完全不抢聊天锁
                if message_id.is_none() && anchor_message_id.is_none() {
                    let _turn = self.turn.lock().await;
                    message_id = settle_once()?;
                }
                if let Err(e) = &result {
                    self.log_error(&format!("后台画图失败（{slug}）：{e}"));
                }
                Ok(JobOutcome { message_id, image, error: result.err() })
            }
            Job::Task { task } => {
                // 帮手和对话在同一个模型服务上（没配办事模型，或者办事模型也在本机）时排进队里，不跟对话抢；
                // 加超时防止子代理长时间卡住导致全局队锁死锁
                let local = cfg.worker().is_none_or(|w| w.base_url == cfg.base_url);
                let _turn = if local { Some(self.turn.lock().await) } else { None };
                let result = match tokio::time::timeout(std::time::Duration::from_secs(600), subagent::run(&cfg, &self.images, &self.dir, task)).await {
                    Ok(r) => r.map_err(err),
                    Err(_) => Err("帮手 600 秒没有做完".into()),
                };
                let fallback = if result.is_ok() { "好了。" } else { "没做成。" };
                let outcome = match &result {
                    Ok(_) => "done".to_string(),
                    Err(e) => format!("failed: {}", e.chars().take(200).collect::<String>()),
                };
                self.speak(slug, &cfg, &job.notice(&result), vec![job.record(&result, None)], fallback, None, None, Some(("delegate", None, outcome))).await?;
                Ok(JobOutcome { message_id: None, image: None, error: result.err() })
            }
        }
    }

    /// 用户在后台画图卡片上点了取消（或清空/删角色结案）：把原消息上的占位记录标为 cancelled，返回所属 `message_id`
    pub async fn settle_declined(&self, slug: &str, job: &Job) -> Option<i64> {
        match job {
            Job::Image { orig_prompt, anchor_message_id: None, .. } => {
                let decline_once = || {
                    self.db
                        .lock()
                        .ok()
                        .and_then(|db| db.main_thread(slug).and_then(|t| db.settle_image_declined(t, Some(orig_prompt.as_str()))).ok())
                        .flatten()
                };
                if let Some(mid) = decline_once() {
                    return Some(mid);
                }
                let _turn = self.turn.lock().await;
                decline_once()
            }
            Job::Image { anchor_message_id: Some(_), .. } => None,
            Job::Task { .. } => {
                let _turn = self.turn.lock().await;
                if let Ok(db) = self.db.lock() {
                    let _ = db.main_thread(slug).and_then(|t| db.settle_started(t, "delegate", None, "declined by the user"));
                }
                None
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
        settle: Option<(&'static str, Option<&str>, String)>,
    ) -> Result<Option<Message>, String> {
        let (cancel, _running) = self.hold(slug, format!("speak:{slug}"))?;
        let _turn = self.turn.lock().await;
        if let Some((tool, orig, outcome)) = settle {
            if let Ok(db) = self.db.lock() {
                let _ = db.main_thread(slug).and_then(|t| db.settle_started(t, tool, orig, &outcome));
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
            let history = db.history(thread).map_err(err)?;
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
            let t = Tools::new(cfg, &self.images, &approver, &self.dir).for_role(slug).with_mcp(&mcp_tools).unattended().tainted(taint.0, taint.1).seen_urls(taint.2.clone());
            if self.jobs.get().is_some() { t.in_background(&deferred) } else { t }
        };
        let tools_exec = make_tools();
        let definitions = if tools_on { tools_exec.definitions() } else { vec![] };
        let run_speak = tokio::time::timeout(SPEAK_TIMEOUT, agent::respond(cfg, &persona.role.name, messages.clone(), &definitions, &cancel, tools_exec, |_| {})).await;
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
        let message = {
            let db = self.db.lock().map_err(err)?;
            let mut message = db.append(thread, "assistant", &text).map_err(err)?;
            db.add_tool_calls(message.id, &records).map_err(err)?;
            message.model = model_name(cfg);
            db.set_model(message.id, &message.model).map_err(err)?;
            db.set_steps(message.id, &steps).map_err(err)?;
            message.tools = records;
            message.steps = steps;
            message
        };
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
        for entry in schedule::take_due(&self.dir, now) {
            // 一条失败（模型不通等）不影响下一条；失败的那条已经从清单里拿掉了，至少发个通知
            if let Err(e) = self.fire(&entry).await {
                self.log_error(&format!("定时任务失败（{}）：{e}", entry.text));
                self.emit(Event::Notify { title: "Yorishiro".into(), body: entry.text.clone() });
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
            "{NOTICE}\nIt is now {}. This was scheduled for {}: {}\n\
             Do it now. If it is a reminder for the user, remind them in your own voice, briefly. If it asks you to look something up first, use your tools, then tell them. Do not mention this notice.",
            context::now_local(),
            schedule::format_local(entry.at),
            entry.text
        );
        let message = self.speak(&entry.role, &cfg, &notice, vec![], &entry.text, Some(&[]), None, None).await?;
        self.notify(&entry.role, message);
        Ok(())
    }

    /// 她主动开口，按先后看三种情况，一次最多说一句：日程快开始了；今天还没说过话（每天第一次的问候）；
    /// 隔了一阵没说话。找的都是用户最近在聊的那个角色。夜里、关了「主动开口」、她今天说够了，都不说。
    async fn proactive(&self, now: i64, ticker: &mut Ticker) -> Result<(), String> {
        let cfg = config::load(&self.dir).map_err(err)?;
        // 只在白天和晚上开口，夜里不打扰；夜里到的点，第二天早上再说
        if !cfg.greet || !(9..23).contains(&hour(now)) {
            return Ok(());
        }
        let Some((slug, id, at)) = self.db.lock().map_err(err)?.last_user_message().map_err(err)? else { return Ok(()) };
        let mut day = Today::load(&self.dir);
        // 三天没找过的角色不主动找；正在回复的等她说完
        if now - at > 3 * 86400 || day.counts.get(&slug).copied().unwrap_or(0) >= DAILY_SPEAKS || self.busy(&slug) {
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
                    "{NOTICE}\nIt is now {time}. On the user's calendar, \"{title}\" starts at {} (in about {} minutes). \
                     Remind them in your own voice, briefly: one or two sentences. Do not mention this notice.",
                    schedule::format_local(start).get(11..16).unwrap_or_default(),
                    (start - now + 59) / 60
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
            let special = if special.is_empty() { String::new() } else { format!(" Today is a special day: {}. Let it show.", special.join("; ")) };
            let notice = format!(
                "{NOTICE}\nIt is now {time}. The user has not written to you yet today; this is the first time you talk today. \
                 Say something to start the day with them, one or two sentences, in your own voice. It can come from your own day or from something on your mind (see your notes).{special} {NO_HELP}"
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
        let picture = !day.pictured.contains(&slug);
        if picture {
            day.pictured.push(slug.clone());
        }
        day.spoke(&self.dir, &slug);
        let picture_line = if picture {
            " Also send them a picture of what you are doing right now: call generate_image with with_me set, showing you in this moment of your day. \
             It is drawn in the background and sent to them when it is ready, so say your line without describing the picture."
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
            if self.busy(&r.slug) {
                continue;
            }
            let (thread, pending, last_at, summary) = {
                let db = self.db.lock().map_err(err)?;
                let thread = db.main_thread(&r.slug).map_err(err)?;
                let history = db.history(thread).map_err(err)?;
                let last_at = history.last().map_or(0, |m| m.created_at);
                let pending = life::stretch(&history, db.digested(thread).map_err(err)?).to_vec();
                (thread, pending, last_at, db.summary(thread).map_err(err)?.unwrap_or_default().1)
            };
            let users = pending.iter().filter(|m| m.sender == "user" && m.in_context).count();
            let past = life::is_past(&pending, &date);
            // 一段里全是她说的（用户不在时连着到点的提醒）：没什么可整理的，满一批或者那天已经过去了就直接跳过，不然后面的永远排不进来
            if users == 0 && (pending.len() == life::DIGEST_BATCH || past) {
                self.db.lock().map_err(err)?.set_digested(thread, pending.last().map_or(0, |m| m.id)).map_err(err)?;
                return Ok(());
            }
            let key = format!("{}:digest", r.slug);
            if users > 0 && (idle || past || (users >= 10 && cfg.background().is_some())) && !cooling(failed, &key) {
                // 原子占位：避免在上面读历史期间已有回复或另一处整理启动
                let Some((_, _running)) = self.try_hold_exclusive(&r.slug, format!("tend:{}", r.slug))? else { continue };
                if self.digest(&cfg, &r.slug, &r.name, thread, &pending).await.is_err() {
                    failed.insert(key, now);
                }
                return Ok(());
            }
            let key = format!("{}:day", r.slug);
            if hour(now) >= 6 && last_at > 0 && now - last_at < 3 * 86400 && life::day(&self.dir, &r.slug, &date).is_empty() && !cooling(failed, &key) {
                let Some((_, _running)) = self.try_hold_exclusive(&r.slug, format!("tend:{}", r.slug))? else { continue };
                let persona = role::persona(&self.dir, &r.slug).map_err(err)?;
                let profile = profile::load(&self.dir);
                let time = context::now_local();
                let who = life::who(&self.dir, &r.slug, &persona.role.prompt);
                if background!(self, &cfg, |c| life::plan_day(&c, &self.dir, &r.slug, &r.name, &who, &profile, &summary, &date, &time)).is_err() {
                    failed.insert(key, now);
                }
                return Ok(());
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
            let held = engine.turn.lock().await;
            let reply = engine.reply("k", "r", "你好", None, &[], None, &NoApprover, &NoSpawn, |_| {});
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
                    args: serde_json::json!({"prompt": "orig prompt", "prompt_zh": "原图"}).to_string(),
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
            orig_prompt: "orig prompt".into(),
            anchor_message_id: None,
        };
        let out = block_on(engine.run_job("2b", None, &job)).unwrap();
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
        role::create(&home, "2b", &[("prompt.md".into(), "你是 2B。\n\n## Pictures\nsilver bob hair".into()), ("role.json".into(), r#"{"name":"2B"}"#.into())]).unwrap();
        std::fs::write(
            home.join("config.yaml"),
            "default_model: m\nmodels:\n  - name: m\n    base_url: http://127.0.0.1:8000/v1\n    model: m\n",
        )
        .unwrap();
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
        role::create(&home, "2b", &[("prompt.md".into(), "你是 2B。\n\n## Pictures\nsilver bob hair".into()), ("role.json".into(), r#"{"name":"2B"}"#.into())]).unwrap();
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
        std::fs::write(
            home.join("config.yaml"),
            format!("default_model: m\nmodels:\n  - name: m\n    base_url: {url}\n    model: m\n"),
        )
        .unwrap();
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
