//! 本地生图服务（mflux-server）：拉起 / 停止 / 状态 / 生图。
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

/// 开发期 mflux-server 就在仓库里。ponytail: 编译期路径，打包分发时改成 config 里显式配置
const SERVER_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../mflux-server");

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ImageConfig {
    /// 服务地址，不带 /v1
    pub url: String,
    /// 拉起服务的命令；为空表示只连接已有服务，不由应用拉起
    pub command: Vec<String>,
    /// 生图时服务没在跑，是否自动拉起
    pub autostart: bool,
    /// 用哪个模型，名字见 mflux-server 的 MODELS。服务一次只放一个，换了它会先卸载再加载
    pub model: String,
}

impl Default for ImageConfig {
    fn default() -> Self {
        let dir = Path::new(SERVER_DIR);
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
            model: "z-image-turbo".into(),
        }
    }
}

/// 从 Finder 打开的应用 PATH 里没有 Homebrew，按常见位置找 uv。
fn find_uv() -> String {
    let home = dirs::home_dir().unwrap_or_default();
    [
        PathBuf::from("/opt/homebrew/bin/uv"),
        PathBuf::from("/usr/local/bin/uv"),
        home.join(".local/bin/uv"),
        home.join(".cargo/bin/uv"),
    ]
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
    unsafe { libc::kill(pid, 0) == 0 }
}

pub struct ImageServer {
    pid_file: PathBuf,
    log_file: PathBuf,
    /// 本应用管理的进程（进程组长的 pid）
    pid: Mutex<Option<i32>>,
    /// 管理的进程意外退出的说明
    exit_error: Mutex<Option<String>>,
}

impl ImageServer {
    /// `dir` 是数据目录。会尝试认回上次拉起、仍在运行的服务。
    pub fn new(dir: &Path) -> Self {
        let pid_file = dir.join("mflux-server.pid");
        let adopted = std::fs::read_to_string(&pid_file)
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .filter(|&pid| alive(pid) && is_server_process(pid));
        if adopted.is_none() {
            let _ = std::fs::remove_file(&pid_file);
        }
        Self {
            pid_file,
            log_file: dir.join("logs").join("mflux-server.log"),
            pid: Mutex::new(adopted),
            exit_error: Mutex::new(None),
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
        if self.managed_pid().is_some() || health(cfg).await.is_some() {
            return Ok(());
        }
        let (program, args) = cfg
            .command
            .split_first()
            .ok_or_else(|| Error::Msg("config.yaml 里 image 的 command 为空，应用不负责拉起服务".into()))?;

        std::fs::create_dir_all(self.log_file.parent().unwrap())?;
        let log = std::fs::OpenOptions::new().create(true).append(true).open(&self.log_file)?;
        let mut child = {
            use std::os::unix::process::CommandExt;
            Command::new(program)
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
                Status::Stopped { error } => {
                    return Err(Error::Msg(error.unwrap_or_else(|| "生图服务没有在运行".into())))
                }
                Status::Starting if Instant::now() > deadline => {
                    return Err(Error::Msg(format!("生图服务启动超时，日志：{}", self.log_file.display())))
                }
                Status::Starting => tokio::time::sleep(Duration::from_millis(500)).await,
            }
        }
    }

    /// 停止本应用拉起的服务：先 SIGTERM 整个进程组，3 秒没退再 SIGKILL。
    /// 不是本应用拉起的服务不处理。
    pub fn stop(&self) {
        let Some(pid) = self.managed_pid() else { return };
        unsafe { libc::killpg(pid, libc::SIGTERM) };
        let deadline = Instant::now() + Duration::from_secs(3);
        while alive(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        if alive(pid) {
            unsafe { libc::killpg(pid, libc::SIGKILL) };
        }
        if let Ok(mut g) = self.pid.lock() {
            *g = None;
        }
        let _ = std::fs::remove_file(&self.pid_file);
    }
}

/// 防止 pid 被别的进程复用后误杀：认回前确认命令行确实是 mflux-server。
fn is_server_process(pid: i32) -> bool {
    Command::new("ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("server.py"))
        .unwrap_or(false)
}

/// 服务就绪时返回模型是否已加载；连不上返回 None。
async fn health(cfg: &ImageConfig) -> Option<bool> {
    let v: serde_json::Value = reqwest::Client::new()
        .get(format!("{}/health", cfg.url.trim_end_matches('/')))
        .timeout(Duration::from_secs(1))
        .send()
        .await
        .ok()?
        .json()
        .await
        .ok()?;
    (v["status"] == "ok").then(|| v["model_loaded"].as_bool().unwrap_or(false))
}

/// 生图。服务没在跑且 `autostart` 时先拉起。生成一张约 20–30 秒（首次还要加载模型）。
pub async fn generate(server: &ImageServer, cfg: &ImageConfig, req: &ImageRequest) -> Result<Vec<Image>> {
    if req.prompt.trim().is_empty() {
        return Err(Error::Msg("提示词不能为空".into()));
    }
    if health(cfg).await.is_none() {
        if !cfg.autostart {
            return Err(Error::Msg("生图服务没有在运行".into()));
        }
        server.start(cfg).await?;
        server.wait_ready(cfg, Duration::from_secs(60)).await?;
    }

    let resp = reqwest::Client::new()
        .post(format!("{}/v1/images/generations", cfg.url.trim_end_matches('/')))
        .timeout(Duration::from_secs(600))
        .json(&request_body(&cfg.model, req))
        .send()
        .await?;
    let status = resp.status();
    let v: serde_json::Value = resp.json().await?;
    if !status.is_success() {
        let msg = v["error"]["message"].as_str().unwrap_or("未知错误");
        return Err(Error::Msg(format!("生图失败（{status}）：{msg}")));
    }
    Ok(serde_json::from_value(v["data"].clone())?)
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
        let req = |size: Option<&str>, seed| ImageRequest { prompt: "猫".into(), size: size.map(Into::into), seed, refs: vec![] };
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
    fn stopped_when_nothing_listens() {
        let dir = std::env::temp_dir().join(format!("yorishiro-image-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let server = ImageServer::new(&dir);
        // 端口 9 (discard) 本机不会有服务
        let cfg = ImageConfig { url: "http://127.0.0.1:9".into(), command: vec![], autostart: false, model: "z-image-turbo".into() };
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
        let mut cfg = ImageConfig::default();
        cfg.url = "http://127.0.0.1:8199".into();
        *cfg.command.last_mut().unwrap() = "8199".into();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();

        let server = ImageServer::new(&dir);
        let req = ImageRequest { prompt: "a red apple on a table".into(), size: Some("512x512".into()), seed: Some(1), refs: vec![] };
        let imgs = rt.block_on(generate(&server, &cfg, &req)).unwrap(); // autostart 拉起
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
