//! Yorishiro 内核。界面层（src-tauri）只做转发，逻辑都在这里，方便脱离界面测试。

macro_rules! prompt {
    ($path:literal) => {
        include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../prompts/", $path, ".md"))
    };
    ($path:literal, $heading:literal) => {
        crate::prompt_section(prompt!($path), $heading)
    };
}

// 同一文件中的独立场景按完整二级标题匹配，三级标题属于正文。
fn prompt_section(document: &'static str, heading: &str) -> &'static str {
    document
        .split("\n## ")
        .skip(1)
        .filter_map(|part| part.split_once('\n'))
        .find(|(title, _)| title.trim() == heading)
        .map(|(_, body)| body.trim())
        .filter(|body| !body.is_empty())
        .unwrap_or_else(|| panic!("缺少提示词章节 {heading}"))
}

pub mod agent;
pub mod background;
pub mod chronicle;
pub mod config;
pub mod context;
pub mod db;
pub mod engine;
pub mod image;
pub mod judge;
pub mod library;
pub mod life;
pub mod llm;
pub mod mcp;
pub mod memory;
pub mod profile;
pub mod role;
pub mod schedule;
pub mod skill;
pub mod subagent;
pub mod suggest;
pub mod tool;

#[derive(thiserror::Error, Debug)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error("旧的 config.toml 格式错误，转不成 config.yaml：{0}")]
    Toml(#[from] toml::de::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("APIMart 生图失败：{0}")]
    ImageRejected(String),
    #[error("{0}")]
    Msg(String),
}

pub type Result<T> = std::result::Result<T, Error>;
