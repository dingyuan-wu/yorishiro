//! 生图：本地生图服务（mflux-server）的拉起 / 停止 / 状态 / 生图；选了云端模型时改走 [`apimart`]。
//!
//! 服务是一个独立的 Python 进程，接口兼容 OpenAI 的 /v1/images/generations。
//! 应用拉起的进程会记 pid 文件：应用崩溃或 `tauri dev` 重启后，下次启动能认回来继续管理。
//! 不是本应用拉起的服务（比如 launchd 托管的）只显示状态，不去停它。

use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub(crate) mod apimart;

fn server_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("YORISHIRO_MFLUX_DIR").map(PathBuf::from).filter(|p| p.is_absolute()) {
        return dir;
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(macos) = exe.parent().filter(|p| p.ends_with("Contents/MacOS")) {
            let bundled = macos.join("../Resources/mflux-server");
            if bundled.join("server.py").is_file() {
                return bundled.canonicalize().unwrap_or(bundled);
            }
        }
        #[cfg(debug_assertions)]
        for parent in exe.ancestors().take(6).filter(|p| p.ends_with("target")) {
            let repo = parent.join("../mflux-server");
            if repo.join("server.py").is_file() {
                return repo;
            }
        }
    }
    crate::config::data_dir().join("mflux-server")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ImageConfig {
    /// 服务地址，不带 /v1
    pub url: String,
    /// 拉起服务的命令；为空表示只连接已有服务，不由应用拉起
    pub command: Vec<String>,
    /// 生图时服务没在跑，是否自动拉起
    pub autostart: bool,
    /// 画图走哪条路：[`LOCAL`] 走本机服务（用 `local_model`），否则是 [`API_MODELS`] 里的云端模型名
    pub model: String,
    /// 本机服务用哪个模型，名字见 mflux-server 的 MODELS。服务一次只放一个，换了它会先卸载再加载
    pub local_model: String,
    /// 默认规格 `WxH`，取 [`SIZES`] 里的一个。画图卡片上可以临时换
    pub size: String,
    /// 云端模型的默认清晰度，取 [`RESOLUTIONS`] 里的一个。本地模型不看它
    pub resolution: String,
    /// 云端模型（APIMart）的 API Key
    pub api_key: String,
    /// 云端模型的接口地址，带 /v1
    pub api_url: String,
}

/// 可选的规格：（`WxH`，宽高比，给人看的名字）。本地模型按 `WxH` 画，都在 100 万像素上下、是 32 的倍数；
/// 云端模型只用宽高比，大小由清晰度决定
pub const SIZES: [(&str, &str, &str); 5] = [
    ("1024x1024", "1:1", "方形 1:1"),
    ("832x1216", "2:3", "竖 2:3"),
    ("768x1344", "9:16", "竖 9:16"),
    ("1216x832", "3:2", "横 3:2"),
    ("1344x768", "16:9", "横 16:9"),
];

/// 云端模型可选的清晰度
pub const RESOLUTIONS: [&str; 3] = ["1K", "2K", "4K"];

/// 云端模型（APIMart）：（模型名，给人看的名字）
pub const API_MODELS: [(&str, &str); 3] =
    [("gemini-nano-banana-2.1-ext", "Nano Banana 2.1"), ("gpt-image-2-ext", "GPT Image 2"), ("seedream-5-5", "Seedream 5.5")];

/// 是不是可选的规格之一
pub fn known_size(size: &str) -> bool {
    SIZES.iter().any(|(s, ..)| *s == size)
}

/// `model` 取这个值表示走本机服务
pub const LOCAL: &str = "local";

impl ImageConfig {
    pub fn local_only(&self) -> bool {
        !is_api(&self.model) && crate::agent::is_local_url(&self.url)
    }

    pub fn destination(&self) -> (String, String) {
        let url = if is_api(&self.model) { &self.api_url } else { &self.url };
        (self.active_model().into(), url.clone())
    }

    pub fn destination_line(&self) -> (String, String) {
        let (model, url) = self.destination();
        let origin = reqwest::Url::parse(&url).map(|u| u.origin().ascii_serialization()).unwrap_or_default();
        ("生图服务".into(), format!("{model} · {origin}"))
    }

    /// 实际画图用的模型名：走本机时是 `local_model`，否则就是云端模型名
    pub fn active_model(&self) -> &str {
        if is_api(&self.model) {
            &self.model
        } else {
            &self.local_model
        }
    }
}

/// 这个模型走云端接口
pub fn is_api(model: &str) -> bool {
    API_MODELS.iter().any(|(m, _)| *m == model)
}

/// 画图提示词的英文词数：建议范围和硬性上下限。
pub struct PromptWords {
    pub recommended: (usize, usize),
    pub min: usize,
    pub max: usize,
}

/// 按模型定，上限看各家收多少：
/// - Z-Image 文字编码只收 512 个 token，300 词左右还放得下；Klein（4096 token）、Qwen（2048 token）放到 500
/// - Seedream 官方建议英文不超过 600 词，再多它会顾此失彼
/// - GPT Image 上限 32000 个字符，约 4000 词；Nano Banana 没写上限，按同样的量算
///
/// 下限：本地 60 词，云端 120 词。云端模型吃得下细节，写少了就浪费了它
pub fn prompt_words(model: &str) -> PromptWords {
    let (recommended, min, max) = match model {
        "z-image-turbo" => ((100, 220), 60, 300),
        "seedream-5-5" => ((200, 500), 120, 600),
        m if is_api(m) => ((250, 700), 120, 4000),
        _ => ((120, 350), 60, 500),
    };
    PromptWords { recommended, min, max }
}

impl Default for ImageConfig {
    fn default() -> Self {
        let dir = server_dir();
        let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        Self {
            url: "http://127.0.0.1:8188".into(),
            command: vec![
                find_uv(),
                "run".into(),
                "--project".into(),
                dir.display().to_string(),
                dir.join("server.py").display().to_string(),
                "--port".into(),
                "8188".into(),
            ],
            autostart: true,
            model: LOCAL.into(),
            local_model: "z-image-turbo".into(),
            size: SIZES[0].0.into(),
            resolution: "2K".into(),
            api_key: String::new(),
            api_url: "https://api.apimart.ai/v1".into(),
        }
    }
}

/// 从 Finder 打开的应用 PATH 里没有 Homebrew，按常见位置找 uv。
fn find_uv() -> String {
    let home = dirs::home_dir().unwrap_or_default();
    [PathBuf::from("/opt/homebrew/bin/uv"), PathBuf::from("/usr/local/bin/uv"), home.join(".local/bin/uv"), home.join(".cargo/bin/uv")]
        .into_iter()
        .find(|p| p.exists())
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "uv".into())
}

/// 这个模型能不能用参考图。和 mflux-server 的 MODELS 对应
pub fn takes_refs(model: &str) -> bool {
    model != "z-image-turbo"
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum Status {
    /// `error`：上次拉起的进程异常退出时的说明
    Stopped { error: Option<String> },
    /// 进程已起，接口还没就绪
    Starting,
    /// `managed`：是否由本应用拉起（只有这种才能在应用里停止）
    Running { model_loaded: bool, managed: bool },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Image {
    pub path: String,
    pub seed: u64,
    /// 原图的 base64（PNG），前端直接显示，不用开放文件读取权限
    #[serde(rename(deserialize = "b64_json"))]
    pub b64: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ImageRequest {
    pub prompt: String,
    /// `WxH`，默认 1024x1024
    pub size: Option<String>,
    pub seed: Option<u64>,
    /// 参考图的本机路径。服务用的模型不支持参考图时会被忽略
    #[serde(default)]
    pub refs: Vec<String>,
    /// 云端模型的清晰度，不给就用配置里的
    #[serde(default)]
    pub resolution: Option<String>,
}

fn request_body(model: &str, req: &ImageRequest) -> serde_json::Value {
    let mut body = json!({
        "model": model,
        "prompt": req.prompt,
        "size": req.size.as_deref().unwrap_or("1024x1024"),
        "response_format": "b64_json",
    });
    if let Some(seed) = req.seed {
        body["seed"] = seed.into();
    }
    if !req.refs.is_empty() {
        body["reference_images"] = req.refs.clone().into();
    }
    body
}

fn alive(pid: i32) -> bool {
    pid > 0 && unsafe { libc::kill(pid, 0) == 0 }
}

/// 进程组里是不是还有任意进程活着（避免组长 uv 先退、python 子进程还在推理时漏发 SIGKILL）
fn group_alive(pgid: i32) -> bool {
    pgid > 0 && unsafe { libc::kill(-pgid, 0) == 0 }
}

pub struct ImageServer {
    pid_file: PathBuf,
    log_file: PathBuf,
    /// 图片存在哪（数据目录的 images/）。本地服务自己往这里存，云端的图下载回来也放这里
    images_dir: PathBuf,
    /// 本应用管理的进程（进程组长的 pid）
    pid: Mutex<Option<i32>>,
    /// 管理的进程意外退出的说明
    exit_error: Mutex<Option<String>>,
    /// 串行化 start()，防并发 autostart 同时拉起两个生图进程留下孤儿
    starting: tokio::sync::Mutex<()>,
}

impl ImageServer {
    /// `dir` 是数据目录。会尝试认回上次拉起、仍在运行的服务。
    pub fn new(dir: &Path) -> Self {
        let pid_file = dir.join("mflux-server.pid");
        let adopted = std::fs::read_to_string(&pid_file).ok().and_then(|s| s.trim().parse::<i32>().ok()).filter(|&pid| alive(pid) && is_server_process(pid));
        if adopted.is_none() {
            let _ = std::fs::remove_file(&pid_file);
        }
        Self {
            pid_file,
            log_file: dir.join("logs").join("mflux-server.log"),
            images_dir: dir.join("images"),
            pid: Mutex::new(adopted),
            exit_error: Mutex::new(None),
            starting: tokio::sync::Mutex::new(()),
        }
    }

    pub fn log_file(&self) -> &Path {
        &self.log_file
    }

    /// 管理的进程还活着就返回 pid；已退出则清理并记下原因。
    fn managed_pid(&self) -> Option<i32> {
        let mut guard = self.pid.lock().ok()?;
        let pid = (*guard)?;
        if alive(pid) {
            return Some(pid);
        }
        *guard = None;
        let _ = std::fs::remove_file(&self.pid_file);
        if let Ok(mut e) = self.exit_error.lock() {
            *e = Some(format!("服务进程已退出，日志：{}", self.log_file.display()));
        }
        None
    }

    pub async fn status(&self, cfg: &ImageConfig) -> Status {
        let managed = self.managed_pid().is_some();
        match health(cfg).await {
            Some(model_loaded) => Status::Running { model_loaded, managed },
            None if managed => Status::Starting,
            None => Status::Stopped { error: self.exit_error.lock().ok().and_then(|e| e.clone()) },
        }
    }

    /// 拉起服务，不等就绪。已经在跑（无论是不是本应用拉起的）就什么都不做。
    pub async fn start(&self, cfg: &ImageConfig) -> Result<()> {
        let _lock = self.starting.lock().await;
        if self.managed_pid().is_some() || health(cfg).await.is_some() {
            return Ok(());
        }
        let (program, args) = cfg.command.split_first().ok_or_else(|| Error::Msg("config.yaml 里 image 的 command 为空，应用不负责拉起服务".into()))?;

        std::fs::create_dir_all(self.log_file.parent().unwrap())?;
        let log = std::fs::OpenOptions::new().create(true).append(true).open(&self.log_file)?;
        let mut child = {
            use std::os::unix::process::CommandExt;
            let mut command = Command::new(program);
            if args.iter().any(|arg| arg.ends_with("/Contents/Resources/mflux-server/server.py")) {
                command.env("UV_PROJECT_ENVIRONMENT", crate::config::data_dir().join("mflux-venv"));
                command.env("UV_FROZEN", "1");
            }
            command
                .args(args)
                .stdin(Stdio::null())
                .stdout(log.try_clone()?)
                .stderr(log)
                // 自成进程组：uv 会再起一个 python 子进程，停止时整组一起停
                .process_group(0)
                .spawn()
                .map_err(|e| Error::Msg(format!("无法执行 {program}：{e}")))?
        };
        let pid = child.id() as i32;
        // 单独线程回收子进程，避免变成僵尸进程
        std::thread::spawn(move || child.wait());

        std::fs::write(&self.pid_file, pid.to_string())?;
        *self.pid.lock().map_err(|e| Error::Msg(e.to_string()))? = Some(pid);
        *self.exit_error.lock().map_err(|e| Error::Msg(e.to_string()))? = None;
        Ok(())
    }

    /// 等到接口就绪。进程中途退出或超时则报错。
    pub async fn wait_ready(&self, cfg: &ImageConfig, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            match self.status(cfg).await {
                Status::Running { .. } => return Ok(()),
                Status::Stopped { error } => return Err(Error::Msg(error.unwrap_or_else(|| "生图服务没有在运行".into()))),
                Status::Starting if Instant::now() > deadline => return Err(Error::Msg(format!("生图服务启动超时，日志：{}", self.log_file.display()))),
                Status::Starting => tokio::time::sleep(Duration::from_millis(500)).await,
            }
        }
    }

    /// 停止本应用拉起的服务：先核对确实是 mflux-server 再 SIGTERM 整个进程组，3 秒仍有组内进程存活再 SIGKILL。
    /// 不是本应用拉起的服务不处理。
    pub fn stop(&self) {
        let Some(pid) = self.managed_pid() else { return };
        // 先清记录，并再次确认 PID 未被操作系统复用给别的进程
        if let Ok(mut g) = self.pid.lock() {
            if *g == Some(pid) {
                *g = None;
            }
        }
        let _ = std::fs::remove_file(&self.pid_file);
        if !is_server_process(pid) {
            return;
        }
        unsafe { libc::killpg(pid, libc::SIGTERM) };
        let deadline = Instant::now() + Duration::from_secs(3);
        while group_alive(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        if group_alive(pid) {
            unsafe { libc::killpg(pid, libc::SIGKILL) };
        }
    }
}

/// 防止 pid 被别的进程复用后误杀：认回和停止前确认命令行确实是 mflux-server/server.py。
fn is_server_process(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    Command::new("/bin/ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .output()
        .map(|o| {
            let cmd = String::from_utf8_lossy(&o.stdout);
            cmd.contains("mflux-server") && cmd.contains("server.py")
        })
        .unwrap_or(false)
}

/// 服务就绪时返回模型是否已加载；连不上返回 None。
async fn health(cfg: &ImageConfig) -> Option<bool> {
    let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(1)).build().ok()?;
    let resp = client.get(format!("{}/health", cfg.url.trim_end_matches('/'))).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let v: serde_json::Value = resp.json().await.ok()?;
    (v["status"] == "ok").then(|| v["model_loaded"].as_bool().unwrap_or(false))
}

/// 本机正在生图时上锁。本机聊天模型发请求前等它放开，免得两个模型同时占内存、聊天被 oMLX 拒掉。
pub static LOCAL_BUSY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 生图。服务没在跑且 `autostart` 时先拉起。生成一张约 20–30 秒（首次还要加载模型）。
/// 图存进数据目录的 `images/<role>/`，每个角色各一个目录；`role` 为空时存在 `images/` 下（编辑器、设置里试画的）。
pub async fn generate(server: &ImageServer, cfg: &ImageConfig, req: &ImageRequest, role: &str) -> Result<Vec<Image>> {
    if req.prompt.trim().is_empty() {
        return Err(Error::Msg("提示词不能为空".into()));
    }
    if !role.is_empty() && !role.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err(Error::Msg("角色目录名不对".into()));
    }
    let dir = server.images_dir.join(role);
    if is_api(&cfg.model) {
        let task = apimart::submit(cfg, req).await?;
        return apimart::collect(&dir, cfg, &task).await.map(|img| vec![img]);
    }
    if health(cfg).await.is_none() {
        if !cfg.autostart {
            return Err(Error::Msg("生图服务没有在运行".into()));
        }
        server.start(cfg).await?;
        server.wait_ready(cfg, Duration::from_secs(60)).await?;
    }

    let _busy = LOCAL_BUSY.lock().await;
    let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(600)).build()?;
    let resp = client.post(format!("{}/v1/images/generations", cfg.url.trim_end_matches('/'))).json(&request_body(cfg.active_model(), req)).send().await?;
    let status = resp.status();
    let v: serde_json::Value = resp.json().await.unwrap_or_default();
    if !status.is_success() {
        let msg = v["error"]["message"].as_str().unwrap_or("未知错误");
        return Err(Error::Msg(format!("生图失败（{status}）：{msg}")));
    }
    let mut images: Vec<Image> = serde_json::from_value(v["data"].clone())?;
    for img in &mut images {
        move_into(img, &server.images_dir, &dir)?;
    }
    Ok(images)
}

/// 本地服务把图存在它自己的输出目录（`images/`）里，挪进这个角色的目录。
/// 校验源路径确实是 `images_root` 下的常规文件，避免不可信服务返回外部路径导致误移
fn move_into(img: &mut Image, images_root: &Path, dir: &Path) -> Result<()> {
    let from = PathBuf::from(&img.path);
    let Some(name) = from.file_name() else { return Ok(()) };
    let meta = std::fs::symlink_metadata(&from)?;
    if !meta.file_type().is_file() {
        return Err(Error::Msg("生图服务返回的路径不是常规文件".into()));
    }
    let real_root = images_root.canonicalize()?;
    let real_from = from.canonicalize()?;
    if !real_from.starts_with(&real_root) {
        return Err(Error::Msg("生图服务返回的路径不在图片目录内".into()));
    }
    let to = dir.join(name);
    if from != to {
        std::fs::create_dir_all(dir)?;
        std::fs::rename(&real_from, &to).or_else(|_| std::fs::copy(&real_from, &to).and_then(|_| std::fs::remove_file(&real_from)))?;
        img.path = to.display().to_string();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_command_points_at_server() {
        let c = ImageConfig::default();
        assert!(c.command.iter().any(|a| a.ends_with("mflux-server/server.py")));
        assert!(c.url.ends_with(":8188") && c.command.ends_with(&["--port".into(), "8188".into()]));
    }

    #[test]
    fn builds_request_body() {
        let req = |size: Option<&str>, seed| ImageRequest { prompt: "猫".into(), size: size.map(Into::into), seed, refs: vec![], resolution: None };
        let b = request_body("flux3-klein", &req(None, None));
        assert_eq!(b, json!({"model": "flux3-klein", "prompt": "猫", "size": "1024x1024", "response_format": "b64_json"}));
        assert_eq!(request_body("x", &req(Some("832x1216"), Some(7)))["seed"], 7);
    }

    #[test]
    fn parses_response_item() {
        let v = json!([{"path": "/tmp/a.png", "seed": 3, "revised_prompt": "x", "b64_json": "iVBO"}]);
        let imgs: Vec<Image> = serde_json::from_value(v).unwrap();
        assert_eq!(imgs, [Image { path: "/tmp/a.png".into(), seed: 3, b64: "iVBO".into() }]);
    }

    #[test]
    fn moves_the_picture_into_the_role_dir() {
        let home = std::env::temp_dir().join(format!("yorishiro-image-move-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("a.png"), "x").unwrap();
        let mut img = Image { path: home.join("a.png").display().to_string(), seed: 0, b64: String::new() };
        move_into(&mut img, &home, &home.join("claude")).unwrap();
        assert_eq!(img.path, home.join("claude/a.png").display().to_string());
        assert!(Path::new(&img.path).exists() && !home.join("a.png").exists());
        // 图片根目录外的文件不允许挪进来
        let outside = std::env::temp_dir().join(format!("yori-outside-{}.png", std::process::id()));
        std::fs::write(&outside, b"secret").unwrap();
        let mut bad = Image { path: outside.display().to_string(), seed: 0, b64: String::new() };
        assert!(move_into(&mut bad, &home, &home.join("claude")).is_err());
        assert!(outside.exists());
        std::fs::remove_file(outside).unwrap();
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn stopped_when_nothing_listens() {
        let dir = std::env::temp_dir().join(format!("yorishiro-image-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let server = ImageServer::new(&dir);
        // 端口 9 (discard) 本机不会有服务
        let cfg = ImageConfig { url: "http://127.0.0.1:9".into(), command: vec![], autostart: false, ..Default::default() };
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        assert_eq!(rt.block_on(server.status(&cfg)), Status::Stopped { error: None });
        assert!(rt.block_on(server.start(&cfg)).is_err()); // command 为空不拉起
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// 真实拉起 mflux-server 走一遍：生图 → 新实例认回 → 停止。约 1 分钟，需要模型。
    /// cargo test -p yorishiro-core -- --ignored --nocapture
    #[test]
    #[ignore]
    fn lifecycle_with_real_server() {
        let dir = std::env::temp_dir().join(format!("yorishiro-image-it-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = ImageConfig { url: "http://127.0.0.1:8199".into(), ..Default::default() };
        *cfg.command.last_mut().unwrap() = "8199".into();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();

        let server = ImageServer::new(&dir);
        let req = ImageRequest { prompt: "a red apple on a table".into(), size: Some("512x512".into()), seed: Some(1), refs: vec![], resolution: None };
        let imgs = rt.block_on(generate(&server, &cfg, &req, "")).unwrap(); // autostart 拉起
        assert_eq!(imgs.len(), 1);
        assert!(Path::new(&imgs[0].path).exists() && imgs[0].b64.starts_with("iVBOR"));
        assert_eq!(rt.block_on(server.status(&cfg)), Status::Running { model_loaded: true, managed: true });
        let pid = server.managed_pid().unwrap();

        // 模拟应用重启：新实例应认回同一个进程
        let again = ImageServer::new(&dir);
        assert_eq!(again.managed_pid(), Some(pid));
        again.stop();
        assert!(!alive(pid));
        assert_eq!(rt.block_on(again.status(&cfg)), Status::Stopped { error: None });
        std::fs::remove_file(&imgs[0].path).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
