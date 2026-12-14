//! 资料库：一条对话线里产出和用到的东西——画的图、写的文件、看过的网页。
//!
//! 不另外存：全部从这条对话线的工具调用记录里现算，所以和对话天然是关联的。

use crate::db::{Message, ToolRecord};
use serde::Serialize;
use serde_json::Value;
use std::path::Path;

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
    if s.chars().count() > n {
        format!("{}…", s.chars().take(n).collect::<String>())
    } else {
        s
    }
}

const MAX_DOCUMENT_BYTES: usize = 2 * 1024 * 1024;

/// 她写的文档放在哪：数据目录下的 `files/<角色>/`，每个角色各有各的
pub fn files_dir(home: &Path, role: &str) -> std::path::PathBuf {
    home.join("files").join(role)
}

/// 一条对话线里用 write_document 存过的文件名。
pub fn saved_names(calls: &[(i64, i64, ToolRecord)]) -> Vec<String> {
    let name = |c: &ToolRecord| document_name(serde_json::from_str::<Value>(&c.args).unwrap_or_default()["name"].as_str().unwrap_or_default()).ok();
    calls.iter().filter(|c| c.2.name == "write_document" && c.2.status == "ok").filter_map(|c| name(&c.2)).collect()
}

/// 旧文件只在副本逐字节相同后归档。同名冲突保留两边，供用户核对。
pub(crate) fn verified_copy(source: &Path, target: &Path) -> std::io::Result<bool> {
    use std::io::{BufRead, BufReader};
    let parent = target.parent().unwrap();
    if source.is_symlink() || parent.is_symlink() || target.is_symlink() {
        return Ok(false);
    }
    std::fs::create_dir_all(parent)?;
    if !target.try_exists()? {
        let temp = parent.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
        let copied = std::fs::copy(source, &temp).and_then(|_| std::fs::hard_link(&temp, target));
        let _ = std::fs::remove_file(temp);
        copied?;
    }
    if !target.is_file() {
        return Ok(false);
    }
    let mut a = BufReader::new(std::fs::File::open(source)?);
    let mut b = BufReader::new(std::fs::File::open(target)?);
    loop {
        let (x, y) = (a.fill_buf()?, b.fill_buf()?);
        let n = x.len().min(y.len());
        if n == 0 {
            return Ok(x.is_empty() && y.is_empty());
        }
        if x[..n] != y[..n] {
            return Ok(false);
        }
        a.consume(n);
        b.consume(n);
    }
}

pub(crate) fn archive(source: &Path, target: &Path) {
    if verified_copy(source, target).unwrap_or(false) {
        let _ = std::fs::remove_file(source);
    }
}

/// 文档原来是所有角色共用的，直接放在 `files/` 下。改成每个角色一个子目录之后，把旧文件分下去：
/// `owners` 是（角色，它存过的文件名）。谁存过就归谁；没人存过的不知道是谁的，给每个角色各抄一份。
/// 已经有同名的不覆盖，原件挪到 `backups/files-shared/`。没有旧文件时什么都不做，所以每次启动都可以调。
pub fn migrate(home: &Path, owners: &[(String, Vec<String>)]) {
    let old: Vec<_> = std::fs::read_dir(home.join("files")).into_iter().flatten().filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_file()).collect();
    if old.is_empty() {
        return;
    }
    let backup = home.join("backups").join("files-shared");
    let _ = std::fs::create_dir_all(&backup);
    for path in old {
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_string()) else { continue };
        let mut placed = !owners.is_empty();
        if !name.starts_with('.') {
            let known = owners.iter().any(|(_, names)| names.contains(&name));
            for (role, _) in owners.iter().filter(|(_, names)| !known || names.contains(&name)) {
                let to = files_dir(home, role);
                placed &= verified_copy(&path, &to.join(&name)).unwrap_or(false);
            }
        }
        // 挪不走就留在原地：下次启动再试，已经抄过的不会被覆盖
        if placed {
            archive(&path, &backup.join(&name));
        }
    }
}

/// 图片原来所有角色共用 `images/`，改成每个角色一个子目录之后，把旧图分下去：
/// 谁的对话记录里用到就挪给谁（几个角色都用到就各抄一份），记录里的路径跟着改。没人用到的挪到 `backups/images-shared/`。
/// `images/` 下没有散放的图时什么都不做，所以每次启动都可以调。
pub fn migrate_images(home: &Path, db: &crate::db::Db) {
    let old: Vec<_> = std::fs::read_dir(home.join("images")).into_iter().flatten().filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_file()).collect();
    for path in old {
        let (Some(name), from) = (path.file_name().map(|n| n.to_string_lossy().to_string()), path.display().to_string()) else { continue };
        if name.starts_with('.') {
            continue;
        }
        let Ok(roles) = db.image_roles(&from) else { continue };
        let mut placed = true;
        for role in &roles {
            let dir = home.join("images").join(role);
            let to = dir.join(&name);
            placed &= verified_copy(&path, &to).unwrap_or(false) && db.rename_image(role, &from, &to.display().to_string()).is_ok();
        }
        // 有一处没弄好就先留在原地，下次启动再试；已经抄过的不会重复抄
        if placed {
            let backup = home.join("backups").join("images-shared");
            let _ = std::fs::create_dir_all(&backup);
            archive(&path, &backup.join(&name));
        }
    }
}

/// 文档的文件名：只要最后一段，去掉会出问题的字符。没有扩展名的补上 `.md`。
fn document_name(name: &str) -> Result<String, String> {
    let base = name.trim().rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = base.chars().filter(|c| !c.is_control() && !matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|')).collect();
    let clean = clean.trim().trim_start_matches('.').to_string();
    if clean.is_empty() || clean.chars().count() > 80 {
        return Err("give the document a short file name, for example notes.md or page.html.".into());
    }
    // 只能存文字：起名 .png 存进去的也只是一行字，资料库里会多出一个打不开的「图片」
    const BINARY: [&str; 14] = ["png", "jpg", "jpeg", "gif", "webp", "heic", "bmp", "pdf", "docx", "xlsx", "pptx", "zip", "mp3", "mp4"];
    if let Some(ext) = clean.rsplit_once('.').map(|(_, e)| e.to_lowercase()).filter(|e| BINARY.contains(&e.as_str())) {
        return Err(format!("write_document saves text only, so it cannot make a .{ext} file. {}", prompt!("tools", "Unsupported document")));
    }
    // 只认常见的文字格式：资料库里点开时交给系统默认的程序，.command、.terminal、.py 这类点开就会执行
    const TEXT: [&str; 17] = ["md", "markdown", "txt", "html", "htm", "csv", "tsv", "json", "yaml", "yml", "xml", "css", "svg", "log", "tex", "rtf", "ics"];
    match clean.rsplit_once('.').map(|(_, e)| e.to_lowercase()) {
        None => Ok(format!("{clean}.md")),
        Some(ext) if TEXT.contains(&ext.as_str()) => Ok(clean),
        Some(ext) => Err(format!("write_document cannot save a .{ext} file. Use one of: {}.", TEXT.join(", "))),
    }
}

/// 把她写的一份文档存进这个角色的资料库（数据目录的 `files/<角色>/`）。同名的直接替换。报错是给模型看的。
pub fn save_document(home: &Path, role: &str, name: &str, content: &str) -> Result<String, String> {
    let name = document_name(name)?;
    if content.trim().is_empty() {
        return Err("`content` is empty: put the whole document in it.".into());
    }
    if content.len() > MAX_DOCUMENT_BYTES {
        return Err(format!("the document is too large (limit {} MB).", MAX_DOCUMENT_BYTES / 1024 / 1024));
    }
    let dir = files_dir(home, role);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    std::fs::write(dir.join(&name), content).map_err(|e| e.to_string())?;
    Ok(format!("Saved as `{name}`. {}", prompt!("tools", "Document saved")))
}

/// 用户随消息发来的图片最多几张、每张最大多少
pub const MAX_UPLOADS: usize = 4;
const MAX_UPLOAD_BYTES: usize = 10 * 1024 * 1024;

/// 把界面传来的图片（`data:image/png;base64,...`）存进数据目录的 `images/<角色>/`，返回路径。
pub fn save_upload(home: &Path, role: &str, data_url: &str, n: usize) -> crate::Result<String> {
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
    let dir = home.join("images").join(role);
    std::fs::create_dir_all(&dir)?;
    let millis = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let path = dir.join(format!("paste-{millis}-{n}.{ext}"));
    std::fs::write(&path, bytes)?;
    Ok(path.display().to_string())
}

/// `calls` 是（哪条回复，什么时候，调用记录），按时间先后；`messages` 用来找用户发来的图片；`home` 是数据目录，`role` 是这条对话线的角色。
/// 返回最新的在前；同一个文件或网址只留最新的一次。
pub fn items(calls: &[(i64, i64, ToolRecord)], messages: &[Message], home: &Path, role: &str) -> Vec<Item> {
    let mut out: Vec<Item> = messages
        .iter()
        .flat_map(|m| {
            m.images.iter().map(move |path| Item {
                kind: "media",
                title: "你发的图片".into(),
                target: path.clone(),
                created_at: m.created_at,
                message_id: m.id,
            })
        })
        .collect();
    let uploads = out.len();
    let mut seen: std::collections::HashSet<String> = out.iter().map(|i| i.target.clone()).collect();
    for (message_id, created_at, call) in calls.iter().rev().filter(|c| c.2.status == "ok") {
        let args: Value = serde_json::from_str(&call.args).unwrap_or_default();
        let s = |k: &str| args[k].as_str().unwrap_or_default();
        let (kind, title, target) = match (call.name.as_str(), &call.image) {
            // 有中文就用中文当标题，方便看
            ("generate_image", Some(path)) => ("media", short(if s("prompt_zh").is_empty() { s("prompt") } else { s("prompt_zh") }, 60), path.clone()),
            ("write_file", _) => {
                let path = crate::tool::expand(s("path"));
                ("file", path.file_name().unwrap_or_default().to_string_lossy().to_string(), path.display().to_string())
            }
            ("write_document", _) => match document_name(s("name")) {
                Ok(name) => ("file", name.clone(), files_dir(home, role).join(name).display().to_string()),
                Err(_) => continue,
            },
            ("fetch_url", _) => ("page", short(s("url").trim_start_matches("https://").trim_start_matches("http://"), 60), s("url").to_string()),
            _ => continue,
        };
        if !target.is_empty() && seen.insert(target.clone()) {
            out.push(Item { kind, title, target, created_at: *created_at, message_id: *message_id });
        }
    }
    // 这个角色的 files/ 目录里有、但上面没出现的文件也列出来：你自己放进去的，或者她用别的办法（比如执行命令）写进去的。
    // 这些不知道出自哪条回复（message_id 为 0）
    for entry in std::fs::read_dir(files_dir(home, role)).into_iter().flatten().filter_map(|e| e.ok()) {
        let (path, name) = (entry.path(), entry.file_name().to_string_lossy().to_string());
        let target = path.display().to_string();
        if path.is_file() && !name.starts_with('.') && seen.insert(target.clone()) {
            let modified = entry.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
            out.push(Item { kind: "file", title: name, target, created_at: modified.map_or(0, |d| d.as_secs() as i64), message_id: 0 });
        }
    }
    // 几种来源合在一起按时间倒序；同一时刻的保持原来的先后
    out[..uploads].reverse();
    // 记录还在、文件已经被删掉的不列：资料库是从记录现算的，文件删了记录不会跟着删
    out.retain(|i| i.kind == "page" || Path::new(&i.target).exists());
    out.sort_by_key(|i| std::cmp::Reverse(i.created_at));
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn migration_preserves_conflicting_target_and_original() {
        let d = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(d.join("files/a")).unwrap();
        std::fs::write(d.join("files/x.md"), "old").unwrap();
        std::fs::write(d.join("files/a/x.md"), "new").unwrap();
        for _ in 0..2 {
            migrate(&d, &[("a".into(), vec![])]);
        }
        assert_eq!(std::fs::read_to_string(d.join("files/x.md")).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(d.join("files/a/x.md")).unwrap(), "new");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn documents_are_plain_text_formats_only() {
        assert_eq!(document_name("周报").unwrap(), "周报.md");
        assert_eq!(document_name("../../riemann.html").unwrap(), "riemann.html");
        for bad in ["run.command", "x.terminal", "a.py", "evil.inetloc", "p.png"] {
            assert!(document_name(bad).is_err(), "{bad}");
        }
    }

    use super::*;

    fn call(name: &str, args: &str, status: &str, image: Option<&str>) -> ToolRecord {
        ToolRecord { name: name.into(), args: args.into(), result: String::new(), status: status.into(), image: image.map(Into::into), confirmed: false }
    }

    #[test]
    fn collects_images_files_and_pages_newest_first() {
        let home = std::env::temp_dir().join(format!("yori-upload-{}", std::process::id()));
        let (doc, img) = (home.join("a/周报.md"), home.join("images/1.png"));
        for f in [&doc, &img] {
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, "x").unwrap();
        }
        let (doc, img) = (doc.display().to_string(), img.display().to_string());
        let write = |content: &str| serde_json::json!({"path": doc, "content": content}).to_string();
        let calls = [
            (1, 10, call("write_file", &write("x"), "ok", None)),
            (1, 11, call("read_file", &serde_json::json!({"path": doc}).to_string(), "ok", None)),
            (2, 20, call("fetch_url", r#"{"url":"https://example.com/a"}"#, "ok", None)),
            (2, 21, call("fetch_url", r#"{"url":"https://bad.example"}"#, "error", None)),
            (3, 30, call("generate_image", r#"{"prompt":"雨里的\n黑猫"}"#, "ok", Some(&img))),
            (3, 31, call("generate_image", r#"{"prompt":"删掉了"}"#, "ok", Some("/no/such.png"))),
            (4, 40, call("write_file", &write("y"), "ok", None)),
        ];
        let got: Vec<_> = items(&calls, &[], &home, "yori").into_iter().map(|i| (i.kind, i.title, i.target, i.message_id)).collect();
        assert_eq!(
            got,
            [
                ("file", "周报.md".to_string(), doc.clone(), 4),
                ("media", "雨里的 黑猫".to_string(), img.clone(), 3),
                ("page", "example.com/a".to_string(), "https://example.com/a".to_string(), 2),
            ],
            "读文件和失败的调用不算；同一个文件只留最新的一次；文件已经删掉的不列"
        );

        // 用户发来的图片也算，和别的按时间排在一起
        let path = save_upload(&home, "yori", "data:image/jpeg;base64,YWJj", 0).unwrap();
        assert!(path.starts_with(&home.join("images/yori").display().to_string()) && path.ends_with("-0.jpg") && std::fs::read(&path).unwrap() == b"abc");
        assert!(save_upload(&home, "yori", "data:image/gif;base64,YWJj", 0).is_err() && save_upload(&home, "yori", "data:text/plain;base64,YWJj", 0).is_err());
        let sent = Message {
            id: 9,
            sender: "user".into(),
            content: String::new(),
            in_context: true,
            created_at: 25,
            tools: vec![],
            images: vec![path.clone()],
            thinking: String::new(),
            model: String::new(),
            steps: String::new(),
            channel: "role".into(),
        };
        let got: Vec<_> = items(&calls, &[sent], &home, "yori").into_iter().map(|i| (i.title, i.message_id)).collect();
        assert_eq!(got[..3], [("周报.md".to_string(), 4), ("雨里的 黑猫".to_string(), 3), ("你发的图片".to_string(), 9)]);

        // 她存的文档：文件在数据目录的 files/ 下，资料库里算文件
        assert!(save_document(&home, "yori", "../../etc/黎曼 猜想.html", "<h1>x</h1>").unwrap().contains("Saved as `黎曼 猜想.html`"));
        assert_eq!(std::fs::read_to_string(home.join("files/yori/黎曼 猜想.html")).unwrap(), "<h1>x</h1>", "只取文件名，出不了这个目录");
        assert!(save_document(&home, "yori", "笔记", "内容").unwrap().contains("`笔记.md`"), "没写扩展名的补上");
        assert!(
            save_document(&home, "yori", "  ", "x").is_err()
                && save_document(&home, "yori", "a.md", " ").is_err()
                && save_document(&home, "yori", "..", "x").is_err()
        );
        assert!(save_document(&home, "yori", "test.PNG", "/tmp/a.png").unwrap_err().contains("text only"), "图片之类的二进制文件存不了");
        assert!(!home.join("files/yori/test.PNG").exists());
        let saved = [(5, 50, call("write_document", r#"{"name":"黎曼 猜想.html","content":"<h1>x</h1>"}"#, "ok", None))];
        let got = items(&saved, &[], &home, "yori");
        let doc = got.iter().find(|i| i.title == "黎曼 猜想.html").unwrap();
        assert_eq!((doc.kind, doc.message_id), ("file", 5));
        assert!(doc.target.ends_with("/files/yori/黎曼 猜想.html") && std::path::Path::new(&doc.target).exists());
        // 目录里别的文件（没有对应的工具记录）也列出来，不重复，隐藏文件不算
        std::fs::write(home.join("files/yori/.DS_Store"), "x").unwrap();
        let all = items(&saved, &[], &home, "yori");
        let mut names: Vec<_> = all.iter().map(|i| (i.title.as_str(), i.message_id)).collect();
        names.sort();
        assert_eq!(names, [("笔记.md", 0), ("黎曼 猜想.html", 5)]);
        // 别的角色看不到这个角色的文件
        assert!(items(&[], &[], &home, "rin").is_empty());

        // 旧的共用文件分下去：有人存过的归那个人，来历不明的每人一份，原件进备份
        std::fs::write(home.join("files/a.md"), "a").unwrap();
        std::fs::write(home.join("files/stray.md"), "s").unwrap();
        assert_eq!(saved_names(&saved), ["黎曼 猜想.html"]);
        migrate(&home, &[("yori".into(), vec!["a.md".into()]), ("rin".into(), vec![])]);
        assert!(home.join("files/yori/a.md").exists() && !home.join("files/rin/a.md").exists());
        assert!(home.join("files/yori/stray.md").exists() && home.join("files/rin/stray.md").exists());
        assert!(!home.join("files/a.md").exists() && home.join("backups/files-shared/stray.md").exists());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn migrate_images_moves_pictures_to_their_role_and_fixes_paths() {
        let home = std::env::temp_dir().join(format!("yori-migrate-img-{}", std::process::id()));
        std::fs::create_dir_all(home.join("images")).unwrap();
        let p = |n: &str| home.join("images").join(n).display().to_string();
        for n in ["drawn.png", "sent.png", "lost.png"] {
            std::fs::write(home.join("images").join(n), n).unwrap();
        }
        let db = crate::db::Db::memory().unwrap();
        let (yori, rin) = (db.main_thread("yori").unwrap(), db.main_thread("rin").unwrap());
        let reply = db.append(yori, "assistant", "画好了").unwrap();
        db.add_tool_calls(reply.id, &[call("generate_image", "{}", "ok", Some(&p("drawn.png")))]).unwrap();
        let sent = db.append(rin, "user", "看").unwrap();
        db.set_images(sent.id, &[p("x.png"), p("sent.png")]).unwrap();

        migrate_images(&home, &db);
        assert_eq!(db.tool_calls(yori).unwrap()[0].2.image.as_deref(), Some(p("yori/drawn.png").as_str()));
        assert_eq!(db.history(rin).unwrap()[0].images, [p("x.png"), p("rin/sent.png")], "只换这一张，别的路径不动");
        assert!(home.join("images/yori/drawn.png").exists() && home.join("images/rin/sent.png").exists());
        assert!(home.join("backups/images-shared/lost.png").exists() && !home.join("images/lost.png").exists(), "没人用的挪去备份");
        std::fs::remove_dir_all(home).unwrap();
    }
}
