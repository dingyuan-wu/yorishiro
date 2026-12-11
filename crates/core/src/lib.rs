//! Yorishiro 内核。界面层（src-tauri）只做转发，逻辑都在这里，方便脱离界面测试。

pub mod agent;
pub mod background;
pub mod chronicle;
pub mod config;
pub mod context;
pub mod engine;
pub mod db;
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
    #[error("{0}")]
    Msg(String),
}

pub type Result<T> = std::result::Result<T, Error>;
