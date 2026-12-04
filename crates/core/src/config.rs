//! 数据目录与 config.toml。

use crate::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const TEMPLATE: &str = r#"# Yorishiro 配置。改完直接生效，不用重启。
# 任何 OpenAI 兼容接口都可以：Ollama / LiteLLM / OpenAI ...
base_url = "http://localhost:11434/v1"
model    = ""            # 必填
api_key  = ""

# 发给模型的历史原文上限（估算 token）。越小人设占比越高，越不容易漂。
history_budget = 24000

# 本地生图服务（仓库里的 mflux-server）。不写这一节就用下面的默认值。
# [image]
# url       = "http://127.0.0.1:8188"
# command   = ["/opt/homebrew/bin/uv", "run", "--project", "<仓库>/mflux-server", "<仓库>/mflux-server/server.py", "--port", "8188"]
# autostart = true   # 生图时服务没在跑就自动拉起；command 为空则只连接已有服务（如 launchd 托管的）
"#;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub base_url: String,
    pub model: String,
    // ponytail: 明文存在 config.toml，只适合本机自用；要分享配置时改存钥匙串
    #[serde(default)]
    pub api_key: String,
    #[serde(default = "default_history_budget")]
    pub history_budget: usize,
    #[serde(default)]
    pub image: crate::image::ImageConfig,
    #[serde(default)]
    pub agent: AgentConfig,
}

/// 办事（调用工具）相关的配置，都可以不写。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentConfig {
    /// 单独的办事模型。`model` 为空表示不单独配，办事也用对话的模型
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    /// 文件类工具能访问的目录。为空就没有文件工具
    pub allowed_dirs: Vec<String>,
}

impl Config {
    /// 配了单独的办事模型时，返回指向它的配置。地址留空则沿用对话模型的地址。
    pub fn worker(&self) -> Option<Config> {
        (!self.agent.model.is_empty()).then(|| Config {
            base_url: if self.agent.base_url.is_empty() { self.base_url.clone() } else { self.agent.base_url.clone() },
            model: self.agent.model.clone(),
            api_key: self.agent.api_key.clone(),
            ..self.clone()
        })
    }
}

fn default_history_budget() -> usize {
    24000
}

/// `~/.yorishiro`：放在主目录的隐藏目录里，配置、角色、对话都在这一处。可用 `YORISHIRO_HOME` 覆盖。
pub fn data_dir() -> PathBuf {
    std::env::var_os("YORISHIRO_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".yorishiro"))
}

/// 读 config.toml；不存在时先写一份模板。
pub fn load(dir: &Path) -> Result<Config> {
    let path = dir.join("config.toml");
    if !path.exists() {
        std::fs::create_dir_all(dir)?;
        std::fs::write(&path, TEMPLATE)?;
    }
    Ok(toml::from_str(&std::fs::read_to_string(path)?)?)
}

/// 设置页能改的字段，`None` 表示不动。
#[derive(Debug, Default, Deserialize)]
pub struct Patch {
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub api_key: Option<String>,
    pub history_budget: Option<usize>,
    pub image_url: Option<String>,
    pub image_autostart: Option<bool>,
    pub agent_base_url: Option<String>,
    pub agent_model: Option<String>,
    pub agent_api_key: Option<String>,
    pub agent_allowed_dirs: Option<Vec<String>>,
}

/// 只改 `patch` 里给出的键，文件里其余的键原样保留。
// ponytail: 注释会丢；要保留就换 toml_edit
pub fn save(dir: &Path, patch: &Patch) -> Result<Config> {
    load(dir)?; // 保证文件存在且当前内容合法
    let path = dir.join("config.toml");
    let mut t: toml::Table = toml::from_str(&std::fs::read_to_string(&path)?)?;
    let mut set = |k: &str, v: Option<toml::Value>| v.and_then(|v| t.insert(k.into(), v));
    set("base_url", patch.base_url.clone().map(Into::into));
    set("model", patch.model.clone().map(Into::into));
    set("api_key", patch.api_key.clone().map(Into::into));
    set("history_budget", patch.history_budget.map(|n| (n as i64).into()));
    let nested: [(&str, &str, Option<toml::Value>); 6] = [
        ("image", "url", patch.image_url.clone().map(Into::into)),
        ("image", "autostart", patch.image_autostart.map(Into::into)),
        ("agent", "base_url", patch.agent_base_url.clone().map(Into::into)),
        ("agent", "model", patch.agent_model.clone().map(Into::into)),
        ("agent", "api_key", patch.agent_api_key.clone().map(Into::into)),
        ("agent", "allowed_dirs", patch.agent_allowed_dirs.clone().map(Into::into)),
    ];
    for (section, k, v) in nested {
        let Some(v) = v else { continue };
        t.entry(section)
            .or_insert_with(|| toml::Table::new().into())
            .as_table_mut()
            .ok_or_else(|| crate::Error::Msg(format!("config.toml 里的 {section} 不是一个表")))?
            .insert(k.into(), v);
    }
    let body = toml::to_string(&t).map_err(|e| crate::Error::Msg(e.to_string()))?;
    let tmp = dir.join("config.toml.tmp");
    std::fs::write(&tmp, format!("# Yorishiro 配置，由设置页写入。可以手改，但注释不会保留。\n{body}"))?;
    std::fs::rename(tmp, path)?;
    load(dir)
}

#[cfg(test)]
mod tests {
    #[test]
    fn save_patches_only_given_keys() {
        let d = std::env::temp_dir().join(format!("yori-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("config.toml"),
            "base_url = \"http://a/v1\"\nmodel = \"m\"\napi_key = \"k\"\n[image]\nurl = \"http://127.0.0.1:9000\"\n",
        )
        .unwrap();
        let patch = super::Patch { model: Some("m2".into()), history_budget: Some(8000), image_autostart: Some(false), ..Default::default() };
        let c = super::save(&d, &patch).unwrap();
        assert_eq!((c.model.as_str(), c.history_budget), ("m2", 8000));
        assert_eq!((c.base_url.as_str(), c.api_key.as_str()), ("http://a/v1", "k"), "没给的键不动");
        assert_eq!(c.image.url, "http://127.0.0.1:9000", "设置页不管的键保留");
        assert!(!c.image.autostart);

        // 办事模型：没配时没有；配了以后地址留空就沿用对话模型的
        assert!(c.worker().is_none() && c.agent.allowed_dirs.is_empty());
        let patch = super::Patch { agent_model: Some("deepseek".into()), agent_allowed_dirs: Some(vec!["~/Documents".into()]), ..Default::default() };
        let c = super::save(&d, &patch).unwrap();
        let w = c.worker().unwrap();
        assert_eq!((w.model.as_str(), w.base_url.as_str()), ("deepseek", "http://a/v1"));
        assert_eq!(c.agent.allowed_dirs, ["~/Documents"]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn template_parses() {
        let c: super::Config = toml::from_str(super::TEMPLATE).unwrap();
        assert_eq!(c.history_budget, 24000);
        assert!(c.model.is_empty());
        assert!(c.image.autostart && !c.image.command.is_empty());
    }

    #[test]
    fn image_section_overrides_defaults() {
        let c: super::Config = toml::from_str(
            "base_url = \"x\"\nmodel = \"m\"\n[image]\nurl = \"http://127.0.0.1:9000\"\ncommand = []\n",
        )
        .unwrap();
        assert_eq!(c.image.url, "http://127.0.0.1:9000");
        assert!(c.image.command.is_empty());
        assert!(c.image.autostart); // 没写的字段用默认值
    }
}
