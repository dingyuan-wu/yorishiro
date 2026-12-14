//! 数据目录与配置文件 config.yaml。
//!
//! 早先用的是 TOML（`config.toml`）。第一次读到旧文件时自动转成 YAML，旧文件改名成 `config.toml.bak` 留着。
//! 内存里的通用结构仍然用 `toml::Table`：它只是一棵「键 → 值」的树，和文件是什么格式无关。

use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const FILE: &str = "config.yaml";
/// 旧版的配置文件。第一次读到时转成 YAML，原文件改名留着
const LEGACY: &str = "config.toml";

const TEMPLATE: &str = r#"# Yorishiro 配置。改完直接生效，不用重启。
# 用缩进表示层级，缩进用空格，不要用 Tab。

# 默认的主模型，填下面 models 里的一个名字。对话时可以临时换成别的。
default_model: local

# 发给模型的历史原文上限（估算 token）。越小人设占比越高，越不容易漂。
history_budget: 24000

# 一次发给模型的全部内容的上限（估算 token），按你的模型能装下多少来设。
# 快到上限时会自动少带历史、丢掉这一轮里较早的工具结果，免得请求被模型拒绝。
context_limit: 64000

# 可以配多个模型，任何 OpenAI 兼容接口都可以：oMLX / Ollama / LM Studio / DeepSeek ...
# 每个模型以「- name:」开头。
models:
  - name: local            # 自己起的名字，界面上显示它
    base_url: http://localhost:11434/v1
    model: ""              # 必填：服务端的模型名
    api_key: ""
    # thinking: true       # 这个模型的思考可以开关（本地的思考型模型）。设了之后，对话里选中它时旁边多一个「思考」开关
    # extra:               # 原样并进请求的额外参数
    #   chat_template_kwargs:
    #     enable_thinking: false

# 办事相关。搜索默认用 Exa 的公开接口，搜索的关键词会发给它；不想联网搜索就把 search_url 设成 ""。
# agent:
#   search_url: https://mcp.exa.ai/mcp
#   search_key: ""                  # Exa 的 key（https://dashboard.exa.ai/api-keys）。不填用公开接口，用多了会被限流
#   calendar: true                  # 看和加系统的日历、提醒事项；第一次用时系统会弹授权框
#   feishu_cli: /完整路径/lark-cli    # 填了才有飞书的工具（只读：看会话、看消息、搜消息）
#   allowed_dirs:                   # 角色能读写的目录，不写就不能读写文件
#     - ~/Documents/notes
#   trusted_dirs:                   # 完全放手的目录：在里面写文件不再问；cd 进去跑的命令也不问，但在沙箱里跑（不能联网，只能写这些目录）
#     - ~/code/some-project

# 接入外部的工具服务（MCP）。每个服务以「- name:」开头，url 和 command 二选一。也可以在设置的“外部工具”里加。
# mcp:
#   - name: exa                     # 自己起的名字：小写字母、数字、连字符
#     url: https://mcp.exa.ai/mcp   # HTTP 的服务
#     headers:                      # 需要密钥时
#       Authorization: Bearer xxx
#     tools: [web_search_exa]       # 可选：只接这几个工具，不写就全接（一个服务最多 30 个）
#   - name: files
#     command: [npx, -y, "@modelcontextprotocol/server-filesystem", /某个目录]   # 在本机启动的服务

# 本地生图服务（仓库里的 mflux-server）。不写这一节就用默认值。
# image:
#   url: http://127.0.0.1:8188
#   command: [/opt/homebrew/bin/uv, run, --project, <仓库>/mflux-server, <仓库>/mflux-server/server.py, --port, "8188"]
#   autostart: true   # 生图时服务没在跑就自动拉起；command 为空则只连接已有服务（如 launchd 托管的）
#   size: 1024x1024        # 默认规格：1024x1024 / 832x1216 / 768x1344 / 1216x832 / 1344x768，画图卡片上可以临时换
#   model: local           # 画图走哪条路：local 走本机服务；或云端（APIMart）模型 gemini-nano-banana-2.1-ext / gpt-image-2-ext / seedream-5-5，都能用参考图
#   local_model: z-image-turbo   # 本机服务用的模型：z-image-turbo / flux3-klein / qwen-image-edit，后两个能用参考图，服务一次只放一个模型
#   resolution: 2K         # 云端模型的清晰度：1K / 2K / 4K
#   api_key: sk-...        # 云端模型的 APIMart Key
#   api_url: https://api.apimart.ai/v1
"#;

/// 一个可用的模型
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Model {
    /// 自己起的名字，配置里靠它引用，界面上显示它
    pub name: String,
    pub base_url: String,
    /// 服务端的模型名
    pub model: String,
    // ponytail: 明文存在 config.toml，只适合本机自用；要分享配置时改存钥匙串
    pub api_key: String,
    /// 原样并进请求体的额外参数，各家服务不一样的开关放这里。
    /// 比如关掉思考：`extra = { chat_template_kwargs = { enable_thinking = false } }`
    #[serde(skip_serializing_if = "toml::Table::is_empty")]
    pub extra: toml::Table,
    /// 这个模型的思考能不能开关。能的话，对话里选中它时模型下拉旁边多一个「思考」开关；
    /// 关着时明确关掉，开着时明确打开。不支持的模型不要设，免得多发一个它不认的参数
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub thinking: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// 当前这次调用用的模型的三项。`load` 填的是默认主模型，`with_model` 可以换。
    /// 旧版配置把唯一的模型直接写在顶层，所以这三项也从文件里读，读到后并进 `models`。
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub api_key: String,
    /// 当前模型的额外请求参数，随 `select` 一起换
    #[serde(default, skip_serializing)]
    pub extra: toml::Table,
    #[serde(default)]
    pub models: Vec<Model>,
    /// 默认的主模型，`models` 里的一个名字
    #[serde(default)]
    pub default_model: String,
    /// 后台的事（摘要、猜下一句、情绪、整理记忆、写她的一天）用的模型，`models` 里的一个名字。
    /// 为空就跟以前一样：跟随主模型
    #[serde(default)]
    pub background_model: String,
    #[serde(default)]
    pub orchestrator_model: String,
    #[serde(default = "default_history_budget")]
    pub history_budget: usize,
    /// 一次发给模型的全部内容的上限（估算 token）
    #[serde(default = "default_context_limit")]
    pub context_limit: usize,
    /// 回复之后判断情绪，本机模型同时检查角色底线。可和输入建议共用一次请求。
    #[serde(default = "yes")]
    pub judge: bool,
    /// 回复之后猜用户下一句想说什么，显示在输入框里。每轮多一次模型调用
    #[serde(default = "yes")]
    pub suggest: bool,
    /// 隔一阵没说话时，角色自己找个时间开口说一句。时间不固定
    #[serde(default = "yes")]
    pub greet: bool,
    #[serde(default)]
    pub greet_image: bool,
    #[serde(default)]
    pub greet_muted: Vec<String>,
    #[serde(default = "greet_hours")]
    pub greet_hours: [u32; 2],
    #[serde(default)]
    pub image: crate::image::ImageConfig,
    #[serde(default)]
    pub agent: AgentConfig,
    /// 接进来的 MCP 服务（`[[mcp]]`）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp: Vec<crate::mcp::Server>,
}

fn greet_hours() -> [u32; 2] {
    [9, 23]
}

fn default_context_limit() -> usize {
    64_000
}

fn default_history_budget() -> usize {
    24000
}

fn yes() -> bool {
    true
}

/// 办事（调用工具）相关的配置，都可以不写。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentConfig {
    /// 单独的办事模型，`models` 里的一个名字。为空表示办事也用主模型
    pub model: String,
    /// 文件类工具能访问的目录。为空就没有文件工具
    pub allowed_dirs: Vec<String>,
    /// 完全放手的目录：在里面写文件不再问；以 cd 进去开头的命令也不问，但在沙箱里跑：不能联网，只能写这些目录（见 `tool::shell`）。也算在能访问的目录里
    pub trusted_dirs: Vec<String>,
    /// 用户选过「以后不再问」的工具。只对改本机东西的那一级有效
    pub auto_approve: Vec<String>,
    /// 是否开放执行命令的工具。默认关
    pub shell: bool,
    /// 搜索服务的地址（Exa 的 MCP 接口，不用 key）。设成空串就没有搜索工具
    pub search_url: String,
    /// 搜索服务的 key，用请求头带上。不填就用不带 key 的公开接口（有限流）
    pub search_key: String,
    /// 能不能看和加系统的日历、提醒事项。第一次用时系统会弹授权框
    pub calendar: bool,
    /// 飞书命令行工具 lark-cli 的完整路径。为空就没有飞书的工具。
    /// 要写完整路径：从访达启动的应用拿不到终端里的 PATH
    pub feishu_cli: String,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            model: String::new(),
            allowed_dirs: vec![],
            trusted_dirs: vec![],
            auto_approve: vec![],
            shell: false,
            search_url: "https://mcp.exa.ai/mcp".into(),
            search_key: String::new(),
            calendar: true,
            feishu_cli: String::new(),
        }
    }
}

impl Config {
    /// 把读进来的配置理顺：旧版顶层的模型并进列表，默认模型指向一个存在的名字，
    /// 再把默认模型的三项填到顶层。
    fn normalize(mut self) -> Self {
        if self.models.is_empty() && (!self.model.is_empty() || !self.base_url.is_empty()) {
            let name = if self.model.is_empty() { "default".into() } else { self.model.clone() };
            self.models.push(Model { name, base_url: self.base_url.clone(), model: self.model.clone(), api_key: self.api_key.clone(), ..Default::default() });
        }
        if !self.models.iter().any(|m| m.name == self.default_model) {
            self.default_model = self.models.first().map(|m| m.name.clone()).unwrap_or_default();
        }
        let name = self.default_model.clone();
        self.select(&name);
        // 旧配置的 image.model 直接写本机模型名，挪到 local_model
        let img = &mut self.image;
        if img.model != crate::image::LOCAL && !crate::image::is_api(&img.model) {
            img.local_model = std::mem::replace(&mut img.model, crate::image::LOCAL.into());
        }
        self
    }

    fn select(&mut self, name: &str) -> bool {
        let Some(m) = self.models.iter().find(|m| m.name == name).cloned() else { return false };
        (self.base_url, self.model, self.api_key, self.extra) = (m.base_url, m.model, m.api_key, m.extra);
        true
    }

    /// 这一轮对话用哪个主模型。`None` 用默认的。
    pub fn with_model(&self, name: Option<&str>) -> Result<Config> {
        let mut cfg = self.clone();
        match name {
            Some(name) if !cfg.select(name) => Err(Error::Msg(format!("找不到模型 {name}，请在设置里检查"))),
            _ => Ok(cfg),
        }
    }

    /// 这一轮开或关主模型的思考，盖过 `extra` 里写的。`None` 不动（模型不支持开关时就是 `None`）。
    // ponytail: 只认 `chat_template_kwargs.enable_thinking` 这一种开关（oMLX、vLLM、LM Studio 这类本地服务用的）。
    // 别家的开关不一样（有的是换模型名，有的是别的参数），遇到时在这里按服务分别处理
    pub fn with_thinking(mut self, on: Option<bool>) -> Config {
        if let Some(on) = on {
            let kwargs = self.extra.entry("chat_template_kwargs").or_insert_with(|| toml::Table::new().into());
            if let Some(table) = kwargs.as_table_mut() {
                table.insert("enable_thinking".into(), on.into());
            }
        }
        self
    }

    /// 配了单独的办事模型、而且它不是当前的主模型时，返回指向它的配置。
    /// 当前模型关掉思考（它能开关的话）。后台的事、判断要不要做事、她主动开口都用不着推理，关了快很多
    pub fn quick(&self) -> Config {
        let switchable = self.models.iter().any(|m| m.thinking && m.model == self.model && m.base_url == self.base_url);
        self.clone().with_thinking(switchable.then_some(false))
    }

    /// 后台模型（配了且和主模型不是同一个时），没配跟随主模型。
    pub fn background(&self) -> Option<Config> {
        let mut cfg = self.clone();
        if cfg.select(&self.background_model) {
            return ((cfg.base_url.as_str(), cfg.model.as_str()) != (self.base_url.as_str(), self.model.as_str())).then_some(cfg);
        }
        None
    }

    pub fn orchestrator(&self) -> Result<Config> {
        if self.orchestrator_model.is_empty() {
            return Ok(self.quick());
        }
        let cfg = self.with_model(Some(&self.orchestrator_model))?;
        if !crate::agent::is_local_url(&cfg.base_url) {
            return Err(Error::Msg("独立编排模型须使用本机回环地址".into()));
        }
        Ok(cfg.quick())
    }

    pub fn worker(&self) -> Option<Config> {
        let mut cfg = self.clone();
        (cfg.select(&self.agent.model) && (cfg.base_url.as_str(), cfg.model.as_str()) != (self.base_url.as_str(), self.model.as_str())).then_some(cfg)
    }
}

/// `~/.yorishiro`：放在主目录的隐藏目录里，配置、角色、对话都在这一处。可用 `YORISHIRO_HOME` 覆盖。
pub fn data_dir() -> PathBuf {
    std::env::var_os("YORISHIRO_HOME").map(PathBuf::from).unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".yorishiro"))
}

/// 读 config.toml；不存在时先写一份模板。
fn yaml_error(e: impl std::fmt::Display) -> Error {
    Error::Msg(format!("{FILE} 格式错误：{e}"))
}

/// 把一棵配置树写成 YAML。顶层的每一节前面空一行，读起来分得开。
fn to_yaml(table: &toml::Table) -> Result<String> {
    // 模型和外部服务的每一项，把名字排在第一行：一眼看得出这一段是谁
    let mut table = table.clone();
    for list in ["models", "mcp"] {
        for item in table.get_mut(list).and_then(|v| v.as_array_mut()).into_iter().flatten().filter_map(|v| v.as_table_mut()) {
            if let Some(name) = item.remove("name") {
                let rest = std::mem::take(item);
                item.insert("name".into(), name);
                item.extend(rest);
            }
        }
    }
    let body = serde_saphyr::to_string(&table).map_err(|e| Error::Msg(e.to_string()))?;
    let mut out = String::new();
    for line in body.lines() {
        // 顶层的键、而且它下面还有内容（以冒号结尾）：这是一节的开头
        if !out.is_empty() && !line.starts_with([' ', '-', '#']) && line.ends_with(':') {
            out.push('\n');
        }
        out.push_str(line);
        out.push('\n');
    }
    Ok(out)
}

pub(crate) fn atomic_write(path: &Path, text: &str) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    let result = file.write_all(text.as_bytes()).and_then(|_| file.sync_all()).and_then(|_| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    Ok(result?)
}

fn write(dir: &Path, text: &str) -> Result<()> {
    atomic_write(&dir.join(FILE), text)
}

/// 读出配置文件的原文。文件不存在时：有旧版的 TOML 就转过来，没有就写一份模板。
fn read(dir: &Path) -> Result<String> {
    let path = dir.join(FILE);
    if !path.exists() {
        std::fs::create_dir_all(dir)?;
        let legacy = dir.join(LEGACY);
        if legacy.exists() {
            let table: toml::Table = toml::from_str(&std::fs::read_to_string(&legacy)?)?;
            write(dir, &format!("# Yorishiro 配置。由旧的 {LEGACY} 转换而来，原文件留在 {LEGACY}.bak。\n{}", to_yaml(&table)?))?;
            // 备份里也有密钥，同样只让本人读写
            #[cfg(unix)]
            std::fs::set_permissions(&legacy, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
            std::fs::rename(&legacy, dir.join(format!("{LEGACY}.bak")))?;
        } else {
            write(dir, TEMPLATE)?;
        }
    }
    Ok(std::fs::read_to_string(path)?)
}

static CONFIG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn load(dir: &Path) -> Result<Config> {
    let _guard = CONFIG_LOCK.lock().map_err(|_| Error::Msg("配置锁异常".into()))?;
    load_locked(dir)
}

fn load_locked(dir: &Path) -> Result<Config> {
    Ok(serde_saphyr::from_str::<Config>(&read(dir)?).map_err(yaml_error)?.normalize())
}

/// 设置页能改的字段，`None` 表示不动。
#[derive(Debug, Default, Deserialize)]
pub struct Patch {
    /// 整个模型列表。给了就整体替换
    pub models: Option<Vec<Model>>,
    pub previous_models: Option<Vec<Model>>,
    pub default_model: Option<String>,
    pub background_model: Option<String>,
    pub orchestrator_model: Option<String>,
    pub history_budget: Option<usize>,
    pub context_limit: Option<usize>,
    pub judge: Option<bool>,
    pub suggest: Option<bool>,
    pub greet: Option<bool>,
    pub greet_image: Option<bool>,
    pub greet_muted: Option<Vec<String>>,
    pub greet_hours: Option<[u32; 2]>,
    /// 整个 MCP 服务列表，给了就整体替换
    pub mcp: Option<Vec<crate::mcp::Server>>,
    pub image_url: Option<String>,
    pub image_autostart: Option<bool>,
    pub image_model: Option<String>,
    pub image_local_model: Option<String>,
    pub image_size: Option<String>,
    pub image_resolution: Option<String>,
    pub image_api_key: Option<String>,
    pub image_api_url: Option<String>,
    pub agent_model: Option<String>,
    pub agent_allowed_dirs: Option<Vec<String>>,
    pub agent_trusted_dirs: Option<Vec<String>>,
    pub agent_auto_approve: Option<Vec<String>>,
    pub revoke_approval: Option<String>,
    pub image_key_endpoint: Option<String>,
    pub agent_shell: Option<bool>,
    pub agent_calendar: Option<bool>,
    pub agent_search_url: Option<String>,
    pub agent_search_key: Option<String>,
    pub agent_feishu_cli: Option<String>,
}

fn check_models(models: &[Model]) -> Result<()> {
    let err = |m: &str| Err(Error::Msg(m.into()));
    if models.is_empty() {
        return err("至少要留一个模型");
    }
    for (i, m) in models.iter().enumerate() {
        if m.name.trim().is_empty() {
            return err("模型要有名字");
        }
        if models[..i].iter().any(|other| other.name == m.name) {
            return Err(Error::Msg(format!("有两个模型都叫 {}", m.name)));
        }
    }
    Ok(())
}

// 用解析器定位注释，避免把密钥里的 # 或多行字符串误当作注释。
fn preserve_comments(original: &str, generated: &str) -> Result<String> {
    use granit_parser::{Event, Parser, Placement};
    if !original.contains('#') {
        return Ok(generated.into());
    }
    let mut lines: Vec<String> = generated.lines().map(String::from).collect();
    let old: Vec<_> = original.lines().collect();
    let mut above = vec![Vec::new(); lines.len() + 1];
    let header = old.iter().take_while(|l| l.trim().is_empty() || l.trim_start().starts_with('#')).count();
    let destinations = yaml_keys(generated);
    let mut keys = vec![None; old.len()];
    for (path, line) in yaml_keys(original) {
        keys[line] = destinations.get(&path).copied();
    }
    for next in Parser::new_from_str(original) {
        let (event, span) = next.map_err(yaml_error)?;
        let Event::Comment(text, placement) = event else { continue };
        let i = span.start.line() - 1;
        let at = keys[i..].iter().flatten().next().copied().unwrap_or(lines.len());
        if placement == Placement::Right && keys[i].is_some() {
            lines[at].push_str(&format!(" #{text}"));
        } else {
            let indent = old[i].len() - old[i].trim_start().len();
            let at = if i < header { 0 } else { at };
            above[at].push(format!("{}#{text}", " ".repeat(indent)));
        }
    }
    let mut out = String::new();
    for (i, comments) in above.into_iter().enumerate() {
        for line in comments.iter().chain(lines.get(i)) {
            out.push_str(line);
            out.push('\n');
        }
    }
    Ok(out)
}

// 同名字段按父级区分，列表项按名字关联，调整模型顺序后注释仍跟随原模型。
fn yaml_keys(text: &str) -> std::collections::HashMap<Vec<String>, usize> {
    let mut keys = std::collections::HashMap::new();
    let mut stack: Vec<(usize, String)> = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        let item = trimmed.strip_prefix("- ");
        let Some((key, value)) = item.unwrap_or(trimmed).split_once(':') else { continue };
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            continue;
        }
        let level = indent + if item.is_some() { 2 } else { 0 };
        while stack.last().is_some_and(|(n, _)| *n >= level) {
            stack.pop();
        }
        if item.is_some() {
            while stack.last().is_some_and(|(n, _)| *n > indent) {
                stack.pop();
            }
            let name = value.split(" #").next().unwrap_or("").trim().trim_matches(['"', '\'']);
            stack.push((indent + 1, format!("[{name}]")));
        }
        stack.push((level, key.to_owned()));
        keys.insert(stack.iter().map(|(_, k)| k.clone()).collect(), i);
    }
    keys
}

fn same_endpoint(a: &str, b: &str) -> bool {
    let parse = |s: &str| reqwest::Url::parse(s.trim().trim_end_matches('/')).ok();
    match (parse(a), parse(b)) {
        (Some(a), Some(b)) => a == b,
        _ => a.trim() == b.trim(),
    }
}

pub fn check_key(cfg: &Config, url: &str, key: &str) -> Result<()> {
    if !key.trim().is_empty()
        && cfg.models.iter().any(|m| m.api_key.trim() == key.trim())
        && !cfg.models.iter().any(|m| m.api_key.trim() == key.trim() && same_endpoint(url, &m.base_url))
    {
        return Err(Error::Msg("服务地址已变化，请清空旧密钥并为新服务填写密钥".into()));
    }
    Ok(())
}

pub fn approve_tool(dir: &Path, tool: &str) -> Result<()> {
    let _guard = CONFIG_LOCK.lock().map_err(|_| Error::Msg("配置锁异常".into()))?;
    let mut list = load_locked(dir)?.agent.auto_approve;
    if !list.iter().any(|name| name == tool) {
        list.push(tool.into());
        save_locked(dir, &Patch { agent_auto_approve: Some(list), ..Default::default() })?;
    }
    Ok(())
}

pub fn save(dir: &Path, patch: &Patch) -> Result<Config> {
    let _guard = CONFIG_LOCK.lock().map_err(|_| Error::Msg("配置锁异常".into()))?;
    save_locked(dir, patch)
}

fn save_locked(dir: &Path, patch: &Patch) -> Result<Config> {
    if let Some(url) = patch.agent_search_url.as_ref().filter(|s| !s.is_empty()) {
        if !reqwest::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "https" | "http") && u.has_host()) {
            return Err(Error::Msg("搜索地址须为 HTTP 或 HTTPS 网址".into()));
        }
    }
    if patch.agent_feishu_cli.as_ref().is_some_and(|s| !s.is_empty() && !Path::new(s).is_absolute()) {
        return Err(Error::Msg("请填写飞书 CLI 的绝对路径".into()));
    }
    let original = read(dir)?;
    let current = serde_saphyr::from_str::<Config>(&original).map_err(yaml_error)?.normalize();
    let image_changed = patch.image_api_url.as_ref().is_some_and(|url| !same_endpoint(url, &current.image.api_url));
    let image_key = if image_changed { Some(String::new()) } else { patch.image_api_key.clone() };
    if image_key.as_deref().is_some_and(|k| !k.trim().is_empty())
        && !patch.image_key_endpoint.as_deref().is_some_and(|url| same_endpoint(url, &current.image.api_url))
    {
        return Err(Error::Msg("生图地址已变化，请刷新设置后重新填写密钥".into()));
    }
    let approvals = patch
        .revoke_approval
        .as_ref()
        .map(|name| current.agent.auto_approve.iter().filter(|v| *v != name).cloned().collect::<Vec<_>>())
        .or_else(|| patch.agent_auto_approve.clone());
    if patch.previous_models.as_ref().is_some_and(|previous| previous != &current.models) {
        return Err(Error::Msg("模型列表已经变化，请重新打开设置后再编辑".into()));
    }
    if let Some(models) = &patch.models {
        for m in models {
            check_key(&current, &m.base_url, &m.api_key)?;
        }
    }
    let changed_endpoint = patch.agent_search_url.as_ref().is_some_and(|url| url != &current.agent.search_url);
    let search_key = patch.agent_search_key.clone().or_else(|| changed_endpoint.then(String::new));
    let mut t: toml::Table = serde_saphyr::from_str(&original).map_err(yaml_error)?;
    // 文件统一写成新格式：模型都在 models 里，顶层不再留旧版的三项
    let models = patch.models.clone().unwrap_or(current.models);
    check_models(&models)?;
    for old in ["base_url", "model", "api_key", "extra"] {
        t.remove(old);
    }
    t.insert("models".into(), toml::Value::try_from(&models).map_err(|e| Error::Msg(e.to_string()))?);
    t.insert("default_model".into(), patch.default_model.clone().unwrap_or(current.default_model).into());
    if let Some(name) = &patch.orchestrator_model {
        t.insert("orchestrator_model".into(), name.clone().into());
    }
    if let Some(name) = &patch.background_model {
        t.insert("background_model".into(), name.clone().into());
    }
    if let Some(n) = patch.history_budget {
        t.insert("history_budget".into(), (n as i64).into());
    }
    if let Some(n) = patch.context_limit {
        t.insert("context_limit".into(), (n as i64).into());
    }
    if let Some(on) = patch.suggest {
        t.insert("suggest".into(), on.into());
    }
    if let Some(on) = patch.greet {
        t.insert("greet".into(), on.into());
    }
    if let Some(on) = patch.greet_image {
        t.insert("greet_image".into(), on.into());
    }
    if let Some(muted) = &patch.greet_muted {
        t.insert("greet_muted".into(), muted.clone().into());
    }
    if let Some([start, end]) = patch.greet_hours {
        if start >= end || end > 24 {
            return Err(Error::Msg("主动开口时段须在 0 至 24 点内，结束时间须晚于开始时间".into()));
        }
        t.insert("greet_hours".into(), vec![start as i64, end as i64].into());
    }
    if let Some(servers) = &patch.mcp {
        for (i, s) in servers.iter().enumerate() {
            s.check().map_err(|e| Error::Msg(format!("{}：{e}", if s.name.is_empty() { "新服务" } else { &s.name })))?;
            if servers[..i].iter().any(|o| o.name == s.name) {
                return Err(Error::Msg(format!("有两个服务都叫 {}", s.name)));
            }
        }
        // 空的就不留这一节
        match servers.is_empty() {
            true => t.remove("mcp"),
            false => t.insert("mcp".into(), toml::Value::try_from(servers).map_err(|e| Error::Msg(e.to_string()))?),
        };
    }
    if let Some(on) = patch.judge {
        t.insert("judge".into(), on.into());
    }
    if patch.image_size.as_deref().is_some_and(|s| !crate::image::known_size(s)) {
        return Err(Error::Msg("不是可选的规格".into()));
    }
    if patch.image_resolution.as_deref().is_some_and(|r| !crate::image::RESOLUTIONS.contains(&r)) {
        return Err(Error::Msg("不是可选的清晰度".into()));
    }
    if patch.image_model.as_deref().is_some_and(|m| m != crate::image::LOCAL && !crate::image::is_api(m)) {
        return Err(Error::Msg("不是可选的生图模型".into()));
    }
    let nested: [(&str, &str, Option<toml::Value>); 17] = [
        ("image", "url", patch.image_url.clone().map(Into::into)),
        // 这两项总按迁移后的值写回，免得文件里旧格式的 model 又把 local_model 盖掉
        ("image", "model", Some(patch.image_model.clone().unwrap_or(current.image.model.clone()).into())),
        ("image", "local_model", Some(patch.image_local_model.clone().unwrap_or(current.image.local_model.clone()).into())),
        ("image", "size", patch.image_size.clone().map(Into::into)),
        ("image", "resolution", patch.image_resolution.clone().map(Into::into)),
        ("image", "api_key", image_key.map(|k| k.trim().to_string().into())),
        ("image", "api_url", patch.image_api_url.clone().map(|u| u.trim().to_string().into())),
        ("image", "autostart", patch.image_autostart.map(Into::into)),
        ("agent", "model", patch.agent_model.clone().map(Into::into)),
        ("agent", "allowed_dirs", patch.agent_allowed_dirs.clone().map(Into::into)),
        ("agent", "trusted_dirs", patch.agent_trusted_dirs.clone().map(Into::into)),
        ("agent", "auto_approve", approvals.map(Into::into)),
        ("agent", "shell", patch.agent_shell.map(Into::into)),
        ("agent", "calendar", patch.agent_calendar.map(Into::into)),
        ("agent", "search_url", patch.agent_search_url.clone().map(Into::into)),
        ("agent", "search_key", search_key.map(Into::into)),
        ("agent", "feishu_cli", patch.agent_feishu_cli.clone().map(Into::into)),
    ];
    for (section, k, v) in nested {
        let Some(v) = v else { continue };
        t.entry(section)
            .or_insert_with(|| toml::Table::new().into())
            .as_table_mut()
            .ok_or_else(|| Error::Msg(format!("{FILE} 里的 {section} 下面应该是一组键值")))?
            .insert(k.into(), v);
    }
    let body = to_yaml(&t)?;
    let next: Config = serde_saphyr::from_str(&body).map_err(yaml_error)?;
    next.orchestrator()?;
    let body = preserve_comments(&original, &body)?;
    let parsed: toml::Table = serde_saphyr::from_str(&body).map_err(yaml_error)?;
    if parsed != t {
        return Err(Error::Msg("配置回读不一致，原文件未改动".into()));
    }
    if read(dir)? != original {
        return Err(Error::Msg("配置已被外部修改，请刷新后重试".into()));
    }
    write(dir, &body)?;
    load_locked(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str, config: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("yori-cfg-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        // 以 `#` 或者 YAML 的键开头的当作新格式，其余当作旧的 TOML（顺便测到迁移）
        let yaml = config.is_empty() || config == TEMPLATE || config.lines().any(|l| l.contains(": ") && !l.contains(" = "));
        std::fs::write(d.join(if yaml { FILE } else { LEGACY }), config).unwrap();
        d
    }
    fn model(name: &str, url: &str) -> Model {
        Model { name: name.into(), base_url: url.into(), model: format!("{name}-id"), ..Default::default() }
    }

    #[test]
    fn endpoint_credentials_and_concurrent_writes() {
        let d = dir("endpoint-guard", TEMPLATE);
        let mut m = model("a", "http://127.0.0.1:10101/v1");
        m.api_key = "fixture".into();
        let old = load(&d).unwrap();
        let c = save(
            &d,
            &Patch { models: Some(vec![m.clone()]), image_api_key: Some("old".into()), image_key_endpoint: Some(old.image.api_url), ..Default::default() },
        )
        .unwrap();
        m.base_url = "http://127.0.0.1:10102/v1".into();
        assert!(check_key(&c, &m.base_url, &m.api_key).is_err());
        assert!(save(&d, &Patch { models: Some(vec![m.clone()]), ..Default::default() }).is_err());
        std::thread::scope(|scope| {
            scope.spawn(|| approve_tool(&d, "one").unwrap());
            scope.spawn(|| approve_tool(&d, "two").unwrap());
            scope.spawn(|| save(&d, &Patch { image_api_url: Some(m.base_url.clone()), ..Default::default() }).unwrap());
        });
        let next = load(&d).unwrap();
        assert!(save(&d, &Patch { previous_models: Some(old.models), models: Some(next.models.clone()), ..Default::default() }).is_err());
        assert!(next.image.api_key.is_empty());
        assert_eq!(next.agent.auto_approve.len(), 2);
        assert!(save(&d, &Patch { image_api_key: Some("old".into()), image_key_endpoint: Some(c.image.api_url), ..Default::default() }).is_err());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn changing_search_endpoint_drops_previous_credentials() {
        let d = dir("search-key", TEMPLATE);
        save(&d, &Patch { agent_search_key: Some("previous".into()), ..Default::default() }).unwrap();
        let cfg = save(&d, &Patch { agent_search_url: Some("https://example.org/search".into()), ..Default::default() }).unwrap();
        assert!(cfg.agent.search_key.is_empty());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn model_comments_follow_names_after_reordering() {
        let raw = "models:\n  - name: a\n    api_key: 'x # private' # alpha\n  - name: b\n    api_key: y # beta\n";
        let out = preserve_comments(raw, "models:\n  - name: b\n    api_key: z\n  - name: a\n    api_key: w\n").unwrap();
        assert!(out.contains("api_key: w # alpha") && out.contains("api_key: z # beta") && !out.contains("private"), "{out}");
    }

    #[test]
    fn nested_comments_remain_with_their_section() {
        let raw = "agent:\n  model: a # worker\nimage:\n  model: local # picture\n";
        let out = preserve_comments(raw, "image:\n  model: local\nagent:\n  model: b\n").unwrap();
        assert!(out.contains("model: b # worker") && out.contains("model: local # picture"));
    }

    #[test]
    fn annotated_yaml_survives_settings_changes() {
        let raw = "# my comment\ngreet: true # default\nmodels:\n  - name: local\n    model: m\n    base_url: http://localhost/v1\n";
        let d = dir("annotated", raw);
        save(&d, &Patch { greet: Some(false), ..Default::default() }).unwrap();
        let saved = read(&d).unwrap();
        assert!(saved.starts_with("# my comment\n") && saved.contains("greet: false # default"), "{saved}");
        assert!(!d.join("config.annotated.yaml").exists());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn template_parses() {
        let c = serde_saphyr::from_str::<Config>(TEMPLATE).unwrap().normalize();
        assert_eq!((c.history_budget, c.context_limit), (24000, 64000));
        assert_eq!((c.models.len(), c.default_model.as_str()), (1, "local"));
        assert_eq!(c.base_url, "http://localhost:11434/v1");
        assert!(c.model.is_empty(), "模板里模型名留空，等用户填");
        assert!(c.image.autostart && !c.image.command.is_empty());
        // 顶层的键没有掉进 [[models]] 里
        let raw: toml::Table = serde_saphyr::from_str(TEMPLATE).unwrap();
        assert!(raw.contains_key("history_budget") && raw["models"][0].as_table().unwrap().len() == 4);
    }

    #[test]
    fn legacy_local_image_model_moves_to_local_model() {
        let d = dir("img-legacy", "models:\n  - name: a\n    base_url: http://a/v1\n    model: a\nimage:\n  model: flux3-klein\n");
        let c = load(&d).unwrap();
        assert_eq!((c.image.model.as_str(), c.image.active_model()), (crate::image::LOCAL, "flux3-klein"));
        // 只改本机模型，文件里旧的 model 不能再把它盖回去
        let c = save(&d, &Patch { image_local_model: Some("qwen-image-edit".into()), ..Default::default() }).unwrap();
        assert_eq!((c.image.model.as_str(), c.image.local_model.as_str()), (crate::image::LOCAL, "qwen-image-edit"));
        // 切到云端再切回本机，本机模型还在
        let c = save(&d, &Patch { image_model: Some("seedream-5-5".into()), ..Default::default() }).unwrap();
        assert_eq!(c.image.active_model(), "seedream-5-5");
        let c = save(&d, &Patch { image_model: Some(crate::image::LOCAL.into()), ..Default::default() }).unwrap();
        assert_eq!(c.image.active_model(), "qwen-image-edit");
        assert!(save(&d, &Patch { image_model: Some("flux3-klein".into()), ..Default::default() }).is_err());
    }

    #[test]
    fn image_section_overrides_defaults() {
        let c: Config = toml::from_str("[image]\nurl = \"http://127.0.0.1:9000\"\ncommand = []\n").unwrap();
        assert_eq!(c.image.url, "http://127.0.0.1:9000");
        assert!(c.image.command.is_empty());
        assert!(c.image.autostart); // 没写的字段用默认值
    }

    /// 旧版配置（模型直接写在顶层）照常能用，保存一次后变成新格式。
    #[test]
    fn legacy_single_model_is_migrated() {
        let d = dir("legacy", "base_url = \"http://a/v1\"\nmodel = \"qwen\"\napi_key = \"k\"\n[image]\nurl = \"http://127.0.0.1:9000\"\n");
        let c = load(&d).unwrap();
        assert_eq!(c.models, [Model { name: "qwen".into(), base_url: "http://a/v1".into(), model: "qwen".into(), api_key: "k".into(), ..Default::default() }]);
        assert_eq!((c.default_model.as_str(), c.model.as_str()), ("qwen", "qwen"));

        assert!(c.judge && c.suggest, "没写就是开");
        assert!(!c.greet_image);
        assert_eq!(c.greet_hours, [9, 23]);
        let c = save(&d, &Patch { history_budget: Some(8000), image_autostart: Some(false), judge: Some(false), ..Default::default() }).unwrap();
        assert!(!c.judge);
        assert_eq!((c.history_budget, c.models.len(), c.api_key.as_str()), (8000, 1, "k"));
        assert_eq!(c.image.url, "http://127.0.0.1:9000", "设置页不管的键保留");
        assert!(!c.image.autostart);
        let file = std::fs::read_to_string(d.join(FILE)).unwrap();
        // 顶层（没有缩进的行）不再有旧版的三项，模型都在 models 下面
        let top: Vec<&str> = file.lines().filter(|l| !l.starts_with([' ', '-', '#'])).collect();
        assert!(
            file.contains("\nmodels:\n- name: qwen") && top.iter().all(|l| !l.starts_with("base_url") && !l.starts_with("api_key") && !l.starts_with("model:")),
            "{file}"
        );
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn old_toml_is_converted_to_yaml_once() {
        let old = "default_model = \"qwen\"\nhistory_budget = 8000\n\n[agent]\nshell = true\nallowed_dirs = [\"~/notes\"]\n\n[[models]]\nbase_url = \"http://a/v1\"\nname = \"qwen\"\nmodel = \"q\"\napi_key = \"k: 1\"\nextra = { chat_template_kwargs = { enable_thinking = false } }\n";
        let d = dir("migrate", old);
        assert!(d.join(LEGACY).exists() && !d.join(FILE).exists());
        let c = load(&d).unwrap();
        assert_eq!((c.default_model.as_str(), c.history_budget, c.agent.shell, c.models[0].api_key.as_str()), ("qwen", 8000, true, "k: 1"));
        assert_eq!(c.models[0].extra["chat_template_kwargs"]["enable_thinking"].as_bool(), Some(false));
        // 旧文件改名留着；新文件是 YAML，键的先后和原来一样，各节之间空一行
        assert!(!d.join(LEGACY).exists() && std::fs::read_to_string(d.join("config.toml.bak")).unwrap() == old);
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(d.join(FILE)).unwrap().permissions()) & 0o777, 0o600, "里面有密钥，只让本人读写");
        let file = std::fs::read_to_string(d.join(FILE)).unwrap();
        assert!(file.contains("default_model: qwen\nhistory_budget: 8000\n\nagent:\n  shell: true\n"), "{file}");
        assert!(file.contains("\nmodels:\n- name: qwen\n  base_url: http://a/v1\n  model: q\n"), "名字排到第一行，其余的先后不变：{file}");
        assert!(file.contains("    chat_template_kwargs:\n      enable_thinking: false"), "{file}");
        // 再读一次不再转；在设置里保存之后还是 YAML，没改的内容不动
        std::fs::write(d.join(LEGACY), "default_model = \"别的\"").unwrap();
        assert_eq!(load(&d).unwrap().default_model, "qwen", "已经有 YAML 了，旧文件不再管");
        let c = save(&d, &Patch { judge: Some(false), ..Default::default() }).unwrap();
        assert!(!c.judge && c.agent.allowed_dirs == ["~/notes"] && c.models[0].api_key == "k: 1");
        // 缩进写错了：报错里说得出是哪个文件、哪一行
        std::fs::write(d.join(FILE), "models:\n  - name: a\n   model: b\n").unwrap();
        let e = load(&d).unwrap_err().to_string();
        assert!(e.contains("config.yaml 格式错误") && e.contains("line 3"), "{e}");
    }

    #[test]
    fn mcp_servers_are_saved_and_checked() {
        use crate::mcp::Server;
        let d = dir("mcp", TEMPLATE);
        let exa = Server { name: "exa".into(), url: "https://mcp.exa.ai/mcp".into(), ..Default::default() };
        let files = Server { name: "files".into(), command: vec!["npx".into(), "-y".into(), "x".into()], disabled: true, ..Default::default() };
        let c = save(&d, &Patch { mcp: Some(vec![exa.clone(), files.clone()]), ..Default::default() }).unwrap();
        assert_eq!(c.mcp, [exa.clone(), files]);
        assert_eq!(load(&d).unwrap().mcp.len(), 2, "写进文件、读得回来");
        assert!(save(&d, &Patch { mcp: Some(vec![exa.clone(), exa.clone()]), ..Default::default() }).unwrap_err().to_string().contains("都叫 exa"));
        assert!(
            save(&d, &Patch { mcp: Some(vec![Server { name: "Bad".into(), url: "http://x".into(), ..Default::default() }]), ..Default::default() }).is_err()
        );
        // 不带 mcp 的保存不动它；清空就把这一节去掉
        assert_eq!(save(&d, &Patch { judge: Some(false), ..Default::default() }).unwrap().mcp.len(), 2);
        assert!(save(&d, &Patch { mcp: Some(vec![]), ..Default::default() }).unwrap().mcp.is_empty());
        assert!(!std::fs::read_to_string(d.join(FILE)).unwrap().contains("\nmcp:"));
    }

    #[test]
    fn thinking_can_be_overridden_for_one_turn() {
        let blank = || toml::from_str::<Config>("").unwrap();
        let mut c = blank();
        c.extra = toml::from_str("temperature = 0.7\nchat_template_kwargs = { enable_thinking = false, other = 1 }").unwrap();
        let on = c.clone().with_thinking(Some(true));
        assert_eq!(on.extra["chat_template_kwargs"]["enable_thinking"].as_bool(), Some(true));
        assert_eq!((on.extra["chat_template_kwargs"]["other"].as_integer(), on.extra["temperature"].as_float()), (Some(1), Some(0.7)), "别的参数不动");
        assert_eq!(c.clone().with_thinking(None).extra, c.extra);
        // 配置里没写过的也能加上
        assert_eq!(blank().with_thinking(Some(false)).extra["chat_template_kwargs"]["enable_thinking"].as_bool(), Some(false));
    }

    #[test]
    fn worker_and_background_do_not_select_each_other() {
        let mut c = serde_saphyr::from_str::<Config>(TEMPLATE).unwrap().normalize();
        c.models.push(model("second", &c.base_url));
        c.agent.model = "second".into();
        assert!(c.worker().is_some() && c.background().is_none());
        c.background_model = std::mem::take(&mut c.agent.model);
        assert!(c.worker().is_none() && c.background().is_some());
    }

    #[test]
    fn several_models_default_switch_and_worker() {
        let d = dir("multi", "");
        let models = vec![model("local", "http://localhost:11434/v1"), model("deepseek", "https://api.deepseek.com/v1")];
        let c = save(&d, &Patch { models: Some(models.clone()), default_model: Some("deepseek".into()), ..Default::default() }).unwrap();
        assert_eq!((c.default_model.as_str(), c.model.as_str()), ("deepseek", "deepseek-id"));

        // 对话时临时换主模型；不存在的名字报错
        assert_eq!(c.with_model(Some("local")).unwrap().base_url, "http://localhost:11434/v1");
        assert_eq!(c.with_model(None).unwrap().model, "deepseek-id");
        assert!(c.with_model(Some("nope")).is_err());

        // 办事模型：没配时没有；配成别的模型时有；和当前主模型是同一个时不算
        assert!(c.worker().is_none());
        assert!(save(&d, &Patch { greet_hours: Some([23, 9]), ..Default::default() }).is_err());
        let saved = save(&d, &Patch { greet_hours: Some([10, 18]), greet_image: Some(true), agent_calendar: Some(false), ..Default::default() }).unwrap();
        assert_eq!(saved.greet_hours, [10, 18]);
        assert!(saved.greet_image && !saved.agent.calendar);
        let c = save(&d, &Patch { agent_model: Some("deepseek".into()), agent_allowed_dirs: Some(vec!["~/Documents".into()]), ..Default::default() }).unwrap();
        assert!(c.worker().is_none(), "主模型就是它，不必两次调用");
        assert_eq!(c.with_model(Some("local")).unwrap().worker().unwrap().model, "deepseek-id");
        assert_eq!(c.agent.allowed_dirs, ["~/Documents"]);

        // 额外请求参数跟着模型走，保存后还在
        let mut with_extra = models.clone();
        with_extra[0].extra = toml::from_str("chat_template_kwargs = { enable_thinking = false }").unwrap();
        let c = save(&d, &Patch { models: Some(with_extra), ..Default::default() }).unwrap();
        assert!(c.extra.is_empty(), "当前是 deepseek，它没有额外参数");
        let local = c.with_model(Some("local")).unwrap();
        assert_eq!(local.extra["chat_template_kwargs"]["enable_thinking"].as_bool(), Some(false));
        assert_eq!(load(&d).unwrap().models[0].extra, local.extra);

        // 默认模型被删掉后，退回到列表里的第一个
        let c = save(&d, &Patch { models: Some(models[..1].to_vec()), ..Default::default() }).unwrap();
        assert_eq!(c.default_model, "local");
        // 不合法的列表不写盘
        assert!(save(&d, &Patch { models: Some(vec![]), ..Default::default() }).is_err());
        assert!(save(&d, &Patch { models: Some(vec![model("a", "x"), model("a", "y")]), ..Default::default() }).is_err());
        assert!(save(&d, &Patch { models: Some(vec![model(" ", "x")]), ..Default::default() }).is_err());
        assert_eq!(load(&d).unwrap().models.len(), 1);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
