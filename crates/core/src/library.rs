//! 资料库：一条对话线里产出和用到的东西——画的图、写的文件、看过的网页。
//!
//! 不另外存：全部从这条对话线的工具调用记录里现算，所以和对话天然是关联的。

use crate::db::{Message, ToolRecord};
use std::path::Path;
use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Item {
    /// media / file / page
    pub kind: &'static str,
    pub title: String,
    /// 图片和文件是本机的绝对路径，网页是网址
    pub target: String,
    /// unix 秒
    pub created_at: i64,
    /// 出自哪条回复
    pub message_id: i64,
}

fn short(s: &str, n: usize) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > n { format!("{}…", s.chars().take(n).collect::<String>()) } else { s }
}

/// 用户随消息发来的图片最多几张、每张最大多少
pub const MAX_UPLOADS: usize = 4;
const MAX_UPLOAD_BYTES: usize = 10 * 1024 * 1024;

/// 把界面传来的图片（`data:image/png;base64,...`）存进数据目录的 `images/`，返回路径。
pub fn save_upload(home: &Path, data_url: &str, n: usize) -> crate::Result<String> {
    use base64::Engine;
    let bad = || crate::Error::Msg("不是能识别的图片".into());
    let (head, data) = data_url.strip_prefix("data:image/").and_then(|r| r.split_once(";base64,")).ok_or_else(bad)?;
    let ext = match head {
        "png" => "png",
        "jpeg" => "jpg",
        "webp" => "webp",
        _ => return Err(crate::Error::Msg(format!("不支持 {head} 格式的图片，换成 PNG 或 JPEG"))),
    };
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).map_err(|_| bad())?;
    if bytes.len() > MAX_UPLOAD_BYTES {
        return Err(crate::Error::Msg(format!("图片太大（上限 {} MB）", MAX_UPLOAD_BYTES / 1024 / 1024)));
    }
    let dir = home.join("images");
    std::fs::create_dir_all(&dir)?;
    let millis = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let path = dir.join(format!("paste-{millis}-{n}.{ext}"));
    std::fs::write(&path, bytes)?;
    Ok(path.display().to_string())
}

/// `calls` 是（哪条回复，什么时候，调用记录），按时间先后；`messages` 用来找用户发来的图片。
/// 返回最新的在前；同一个文件或网址只留最新的一次。
pub fn items(calls: &[(i64, i64, ToolRecord)], messages: &[Message]) -> Vec<Item> {
    let mut out: Vec<Item> = messages
        .iter()
        .flat_map(|m| m.images.iter().map(move |path| Item { kind: "media", title: "你发的图片".into(), target: path.clone(), created_at: m.created_at, message_id: m.id }))
        .collect();
    let uploads = out.len();
    for (message_id, created_at, call) in calls.iter().rev().filter(|c| c.2.status == "ok") {
        let args: Value = serde_json::from_str(&call.args).unwrap_or_default();
        let s = |k: &str| args[k].as_str().unwrap_or_default();
        let (kind, title, target) = match (call.name.as_str(), &call.image) {
            ("generate_image", Some(path)) => ("media", short(s("prompt"), 60), path.clone()),
            ("write_file", _) => {
                let path = crate::tool::expand(s("path"));
                ("file", path.file_name().unwrap_or_default().to_string_lossy().to_string(), path.display().to_string())
            }
            ("fetch_url", _) => ("page", short(s("url").trim_start_matches("https://").trim_start_matches("http://"), 60), s("url").to_string()),
            _ => continue,
        };
        if !target.is_empty() && out.iter().all(|i| i.target != target) {
            out.push(Item { kind, title, target, created_at: *created_at, message_id: *message_id });
        }
    }
    // 两种来源合在一起按时间倒序；同一时刻的保持原来的先后
    out[..uploads].reverse();
    out.sort_by_key(|i| std::cmp::Reverse(i.created_at));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(name: &str, args: &str, status: &str, image: Option<&str>) -> ToolRecord {
        ToolRecord { name: name.into(), args: args.into(), result: String::new(), status: status.into(), image: image.map(Into::into) }
    }

    #[test]
    fn collects_images_files_and_pages_newest_first() {
        let calls = [
            (1, 10, call("write_file", r#"{"path":"/tmp/a/周报.md","content":"x"}"#, "ok", None)),
            (1, 11, call("read_file", r#"{"path":"/tmp/a/周报.md"}"#, "ok", None)),
            (2, 20, call("fetch_url", r#"{"url":"https://example.com/a"}"#, "ok", None)),
            (2, 21, call("fetch_url", r#"{"url":"https://bad.example"}"#, "error", None)),
            (3, 30, call("generate_image", r#"{"prompt":"雨里的\n黑猫"}"#, "ok", Some("/h/images/1.png"))),
            (4, 40, call("write_file", r#"{"path":"/tmp/a/周报.md","content":"y"}"#, "ok", None)),
        ];
        let got: Vec<_> = items(&calls, &[]).into_iter().map(|i| (i.kind, i.title, i.target, i.message_id)).collect();
        assert_eq!(
            got,
            [
                ("file", "周报.md".to_string(), "/tmp/a/周报.md".to_string(), 4),
                ("media", "雨里的 黑猫".to_string(), "/h/images/1.png".to_string(), 3),
                ("page", "example.com/a".to_string(), "https://example.com/a".to_string(), 2),
            ],
            "读文件和失败的调用不算；同一个文件只留最新的一次"
        );

        // 用户发来的图片也算，和别的按时间排在一起
        let home = std::env::temp_dir().join(format!("yori-upload-{}", std::process::id()));
        let path = save_upload(&home, "data:image/jpeg;base64,YWJj", 0).unwrap();
        assert!(path.ends_with("-0.jpg") && std::fs::read(&path).unwrap() == b"abc");
        assert!(save_upload(&home, "data:image/gif;base64,YWJj", 0).is_err() && save_upload(&home, "data:text/plain;base64,YWJj", 0).is_err());
        let sent = Message { id: 9, sender: "user".into(), content: String::new(), in_context: true, created_at: 25, tools: vec![], images: vec![path.clone()], thinking: String::new() };
        let got: Vec<_> = items(&calls, &[sent]).into_iter().map(|i| (i.title, i.message_id)).collect();
        assert_eq!(got[..3], [("周报.md".to_string(), 4), ("雨里的 黑猫".to_string(), 3), ("你发的图片".to_string(), 9)]);
        std::fs::remove_dir_all(home).unwrap();
    }
}
