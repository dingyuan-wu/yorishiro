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

const MAX_DOCUMENT_BYTES: usize = 2 * 1024 * 1024;

/// 她写的文档放在哪：数据目录下的 `files/`
pub fn files_dir(home: &Path) -> std::path::PathBuf {
    home.join("files")
}

/// 文档的文件名：只要最后一段，去掉会出问题的字符。没有扩展名的补上 `.md`。
fn document_name(name: &str) -> Result<String, String> {
    let base = name.trim().rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = base.chars().filter(|c| !c.is_control() && !matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|')).collect();
    let clean = clean.trim().trim_start_matches('.').to_string();
    if clean.is_empty() || clean.chars().count() > 80 {
        return Err("give the document a short file name, for example notes.md or page.html.".into());
    }
    Ok(if clean.contains('.') { clean } else { format!("{clean}.md") })
}

/// 把她写的一份文档存进资料库（数据目录的 `files/`）。同名的直接替换。报错是给模型看的。
pub fn save_document(home: &Path, name: &str, content: &str) -> Result<String, String> {
    let name = document_name(name)?;
    if content.trim().is_empty() {
        return Err("`content` is empty: put the whole document in it.".into());
    }
    if content.len() > MAX_DOCUMENT_BYTES {
        return Err(format!("the document is too large (limit {} MB).", MAX_DOCUMENT_BYTES / 1024 / 1024));
    }
    let dir = files_dir(home);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    std::fs::write(dir.join(&name), content).map_err(|e| e.to_string())?;
    Ok(format!("Saved as `{name}`. It is now in the user's library (资料库) in the app, where they can open it. Tell them it is there; do not paste the content again and do not give a file path."))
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

/// `calls` 是（哪条回复，什么时候，调用记录），按时间先后；`messages` 用来找用户发来的图片；`home` 是数据目录。
/// 返回最新的在前；同一个文件或网址只留最新的一次。
pub fn items(calls: &[(i64, i64, ToolRecord)], messages: &[Message], home: &Path) -> Vec<Item> {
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
            ("write_document", _) => match document_name(s("name")) {
                Ok(name) => ("file", name.clone(), files_dir(home).join(name).display().to_string()),
                Err(_) => continue,
            },
            ("fetch_url", _) => ("page", short(s("url").trim_start_matches("https://").trim_start_matches("http://"), 60), s("url").to_string()),
            _ => continue,
        };
        if !target.is_empty() && out.iter().all(|i| i.target != target) {
            out.push(Item { kind, title, target, created_at: *created_at, message_id: *message_id });
        }
    }
    // files/ 目录里有、但上面没出现的文件也列出来：你自己放进去的，或者她用别的办法（比如执行命令）写进去的。
    // 这些不知道出自哪条回复（message_id 为 0），而且所有角色都看得到
    for entry in std::fs::read_dir(files_dir(home)).into_iter().flatten().filter_map(|e| e.ok()) {
        let (path, name) = (entry.path(), entry.file_name().to_string_lossy().to_string());
        let target = path.display().to_string();
        if path.is_file() && !name.starts_with('.') && out.iter().all(|i| i.target != target) {
            let modified = entry.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
            out.push(Item { kind: "file", title: name, target, created_at: modified.map_or(0, |d| d.as_secs() as i64), message_id: 0 });
        }
    }
    // 几种来源合在一起按时间倒序；同一时刻的保持原来的先后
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
        let got: Vec<_> = items(&calls, &[], Path::new("/h")).into_iter().map(|i| (i.kind, i.title, i.target, i.message_id)).collect();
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
        let got: Vec<_> = items(&calls, &[sent], &home).into_iter().map(|i| (i.title, i.message_id)).collect();
        assert_eq!(got[..3], [("周报.md".to_string(), 4), ("雨里的 黑猫".to_string(), 3), ("你发的图片".to_string(), 9)]);

        // 她存的文档：文件在数据目录的 files/ 下，资料库里算文件
        assert!(save_document(&home, "../../etc/黎曼 猜想.html", "<h1>x</h1>").unwrap().contains("Saved as `黎曼 猜想.html`"));
        assert_eq!(std::fs::read_to_string(home.join("files/黎曼 猜想.html")).unwrap(), "<h1>x</h1>", "只取文件名，出不了这个目录");
        assert!(save_document(&home, "笔记", "内容").unwrap().contains("`笔记.md`"), "没写扩展名的补上");
        assert!(save_document(&home, "  ", "x").is_err() && save_document(&home, "a.md", " ").is_err() && save_document(&home, "..", "x").is_err());
        let saved = [(5, 50, call("write_document", r#"{"name":"黎曼 猜想.html","content":"<h1>x</h1>"}"#, "ok", None))];
        let got = items(&saved, &[], &home);
        let doc = got.iter().find(|i| i.title == "黎曼 猜想.html").unwrap();
        assert_eq!((doc.kind, doc.message_id), ("file", 5));
        assert!(doc.target.ends_with("/files/黎曼 猜想.html") && std::path::Path::new(&doc.target).exists());
        // 目录里别的文件（没有对应的工具记录）也列出来，不重复，隐藏文件不算
        std::fs::write(home.join("files/.DS_Store"), "x").unwrap();
        let all = items(&saved, &[], &home);
        let mut names: Vec<_> = all.iter().map(|i| (i.title.as_str(), i.message_id)).collect();
        names.sort();
        assert_eq!(names, [("笔记.md", 0), ("黎曼 猜想.html", 5)]);
        std::fs::remove_dir_all(home).unwrap();
    }
}
