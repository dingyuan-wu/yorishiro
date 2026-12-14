//! 角色资产：`<data_dir>/roles/<slug>/` 下的 `role.json` + `prompt.md`。
//! 目录结构沿用角色还原 skill，可以直接用编辑器改。

use crate::Error;
use crate::Result;
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Role {
    /// 目录名，不取 role.json 里的值
    #[serde(skip_deserializing)]
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub pokes: Vec<String>,
    #[serde(skip)]
    pub prompt: String,
}

/// 聊天时用到的角色资料：除了提示词，还有判定用的底线和定语气用的台词。
#[derive(Debug, Clone)]
pub struct Persona {
    pub role: Role,
    /// `character_bible.md` 里的底线，最多 10 条
    pub limits: Vec<String>,
    /// `voice_samples.jsonl` 里的正例台词
    pub voice: Vec<Voice>,
}

const MAX_LIMITS: usize = 10;
const MAX_LIMIT_CHARS: usize = 200;
const MAX_AVATAR_BYTES: usize = 10 * 1024 * 1024;

/// 标题含「底线」的小节下的列表项。这是和角色还原 skill 的约定，编辑器里的检查清单用的是同一个取法。
fn parse_limits(bible: &str) -> Vec<String> {
    let mut inside = false;
    let mut out = vec![];
    for line in bible.lines().map(str::trim) {
        if line.starts_with('#') {
            inside = line.contains("底线");
            continue;
        }
        if !inside {
            continue;
        }
        // 列表项：`- x`、`* x` 或 `1. x`
        let item = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")).or_else(|| {
            let (n, rest) = line.split_once(". ")?;
            n.chars().all(|c| c.is_ascii_digit()).then_some(rest)
        });
        if let Some(item) = item.map(str::trim).filter(|i| !i.is_empty()) {
            out.push(item.chars().take(MAX_LIMIT_CHARS).collect());
        }
    }
    out.truncate(MAX_LIMITS);
    out
}

#[derive(Debug, Clone, Deserialize)]
pub struct Voice {
    pub line: String,
    #[serde(default)]
    pub context: String,
    #[serde(default)]
    pub mood: String,
}

/// 每行一个 JSON，取 `polarity` 为 positive 的 `line`。写坏的行跳过。
fn parse_voice(jsonl: &str) -> Vec<Voice> {
    jsonl
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v["polarity"] == "positive")
        .filter_map(|v| serde_json::from_value::<Voice>(v).ok())
        .map(|mut v| {
            v.line = v.line.trim().to_string();
            v
        })
        .filter(|v| !v.line.is_empty())
        .collect()
}

/// 角色连同底线和台词。这两个文件没有也没关系，对应的功能就不起作用。
pub fn persona(dir: &Path, slug: &str) -> Result<Persona> {
    let role = load(dir, slug)?;
    let read = |file: &str| std::fs::read_to_string(dir.join("roles").join(&role.slug).join(file)).unwrap_or_default();
    Ok(Persona { limits: parse_limits(&read("character_bible.md")), voice: parse_voice(&read("voice_samples.jsonl")), role })
}

/// 立绘能存成的文件：编辑器缩略图用的 `avatar.png`，和对话界面按状态切换的那几张。
pub const AVATAR_FILES: [&str; 12] = [
    "avatar.png",
    "sprites/idle.png",
    "sprites/blink.png",
    "sprites/think.png",
    "sprites/poke.png",
    "sprites/pleased.png",
    "sprites/listen.png",
    "sprites/talk.png",
    // 画她自己时交给画图模型的参考图
    "refs/1.png",
    "refs/2.png",
    "refs/3.png",
    "refs/4.png",
];

/// 仅在用户明确选择后使用默认立绘作为参考图。
pub fn idle_reference(dir: &Path, slug: &str) -> Result<PathBuf> {
    let path = resolve(dir, slug, "sprites/idle.png")?.canonicalize()?;
    let expected = dir.join("roles").canonicalize()?.join(slug).join("sprites/idle.png");
    if path != expected || !path.is_file() || path.metadata()?.len() > MAX_AVATAR_BYTES as u64 {
        return Err(Error::Msg("立绘参考图必须是角色自己的 idle.png，且不超过 10 MB".into()));
    }
    Ok(path)
}

const GROUPS: [&str; 5] = ["identity", "daily", "classic", "illustration", "private"];

fn group_slots(group: &str) -> usize {
    if group == "private" {
        8
    } else {
        4
    }
}

fn grouped_ref(file: &str) -> bool {
    let Some((group, name)) = file.strip_prefix("refs/").and_then(|s| s.split_once('/')) else { return false };
    GROUPS.contains(&group) && (1..=group_slots(group)).any(|n| name == format!("{n}.png"))
}

fn ref_path(dir: &Path, slug: &str, file: &str) -> Option<String> {
    let path = resolve(dir, slug, file).ok()?;
    let real = path.canonicalize().ok()?;
    let meta = real.metadata().ok()?;
    // 禁止通过链接把私密组或角色目录外的图片混入普通组。
    let expected = dir.join("roles").canonicalize().ok()?.join(slug).join(file);
    (real == expected && meta.is_file() && meta.len() <= MAX_AVATAR_BYTES as u64).then(|| real.display().to_string())
}

pub fn refs(dir: &Path, slug: &str) -> Vec<String> {
    AVATAR_FILES.iter().filter(|f| f.starts_with("refs/")).filter_map(|f| ref_path(dir, slug, f)).collect()
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RefGroup {
    pub label: &'static str,
    pub count: usize,
    #[serde(skip)]
    pub paths: Vec<String>,
}

impl RefGroup {
    pub fn new(label: &'static str, paths: Vec<String>) -> Self {
        Self { label, count: paths.len(), paths }
    }
}

/// 首项是本次默认组合。私密组只能通过确认卡选择，路径始终由后端决定。
pub fn ref_groups(dir: &Path, slug: &str, prompt: &str) -> Vec<RefGroup> {
    let read = |group: &str| (1..=group_slots(group)).filter_map(|i| ref_path(dir, slug, &format!("refs/{group}/{i}.png"))).collect::<Vec<_>>();
    let identity = read("identity");
    let mut groups = vec![];
    if !identity.is_empty() {
        groups.push(RefGroup::new("肖像", identity.clone()));
    }
    let lower = prompt.to_lowercase();
    let has = |terms: &[&str]| terms.iter().any(|term| lower.contains(term));
    let preferred = if has(&["illustration", "anime", "watercolor", "manga", "cel shading", "插画", "水彩", "动漫", "二次元", "手绘"]) {
        "illustration"
    } else if has(&["casual", "everyday", "at home", "selfie", "日常", "居家", "便装", "自拍"]) {
        "daily"
    } else if has(&["classic outfit", "blindfolded", "wearing a blindfold", "gothic dress", "yorha uniform", "经典", "战斗", "哥特", "戴着眼罩"]) {
        "classic"
    } else if has(&["portrait", "headshot", "close-up", "肖像", "特写", "证件照"]) {
        "identity"
    } else {
        "daily"
    };
    let mut matched = false;
    for (key, label, limit) in [("daily", "日常", 2), ("classic", "经典", 2), ("illustration", "插画", 3), ("private", "私密", 2)] {
        let scene = read(key);
        for (index, chunk) in scene.chunks(limit).enumerate() {
            let paths = identity.iter().take(4 - limit).chain(chunk).cloned().collect();
            let title = match (key, index) {
                ("private", 1) => "私密 2",
                ("private", 2) => "私密 3",
                ("private", 3) => "私密 4",
                ("daily", 1) => "日常 2",
                ("classic", 1) => "经典 2",
                ("illustration", 1) => "插画 2",
                _ => label,
            };
            let group = RefGroup::new(title, paths);
            if key == preferred && index == 0 {
                matched = true;
                groups.insert(0, group);
            } else {
                groups.push(group);
            }
        }
    }
    let old = refs(dir, slug);
    if !matched && identity.is_empty() {
        groups.insert(0, RefGroup::new("默认", old));
    } else if !old.is_empty() {
        groups.push(RefGroup::new("默认", old));
    }
    groups
}

/// 保存默认立绘、参考图或指定皮肤下的同名立绘。
pub fn set_avatar(dir: &Path, slug: &str, file: &str, png: &[u8]) -> Result<()> {
    let skin = match file.split('/').collect::<Vec<_>>().as_slice() {
        ["skins", id, name] => {
            !id.is_empty()
                && id.len() <= 64
                && id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                && AVATAR_FILES.contains(&format!("sprites/{name}").as_str())
        }
        _ => false,
    };
    if !skin && !AVATAR_FILES.contains(&file) && !grouped_ref(file) {
        return Err(Error::Msg(format!("不是立绘的文件名：{file}")));
    }
    if !png.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(Error::Msg("立绘要用 PNG 图片".into()));
    }
    if png.len() > MAX_AVATAR_BYTES {
        return Err(Error::Msg("图片太大，上限 10 MB".into()));
    }
    let target = resolve(dir, slug, file)?;
    if file.starts_with("refs/") {
        let mut path = dir.join("roles");
        for part in std::iter::once(slug).chain(file.split('/')) {
            path.push(part);
            if path.is_symlink() {
                return Err(Error::Msg("参考图路径不能是符号链接".into()));
            }
        }
    }
    std::fs::create_dir_all(target.parent().unwrap())?;
    Ok(std::fs::write(target, png)?)
}

const DEFAULT_SLUG: &str = "yori";
const DEFAULT_JSON: &str = r#"{ "name": "Yori", "description": "默认角色，换成你想要的人" }"#;
const DEFAULT_PROMPT: &str = prompt!("roles/default");

/// 列出所有角色，按 slug 排序。没有 prompt.md 的目录跳过。
pub fn list(dir: &Path) -> Result<Vec<Role>> {
    let roles = dir.join("roles");
    if !roles.exists() {
        let d = roles.join(DEFAULT_SLUG);
        std::fs::create_dir_all(&d)?;
        std::fs::write(d.join("role.json"), DEFAULT_JSON)?;
        std::fs::write(d.join("prompt.md"), DEFAULT_PROMPT)?;
    }
    let mut out = vec![];
    for entry in std::fs::read_dir(roles)? {
        let path = entry?.path();
        let Ok(prompt) = std::fs::read_to_string(path.join("prompt.md")) else {
            continue;
        };
        let slug = path.file_name().unwrap_or_default().to_string_lossy().to_string();
        let mut role: Role = match std::fs::read_to_string(path.join("role.json")) {
            Ok(json) if serde_json::from_str::<Role>(&json).is_ok() => serde_json::from_str(&json)?,
            // 没有 role.json，或者写坏了：用目录名顶上，保证还能在应用里打开它来修
            _ => Role { slug: String::new(), name: slug.clone(), description: String::new(), pokes: vec![], prompt: String::new() },
        };
        role.pokes.retain(|line| !line.trim().is_empty());
        role.slug = slug;
        role.prompt = prompt;
        out.push(role);
    }
    out.sort_by(|a, b| a.slug.cmp(&b.slug));
    Ok(out)
}

/// 只从 `list` 的结果里找，slug 不会被拼进路径，前端传什么都越不了界。
pub fn load(dir: &Path, slug: &str) -> Result<Role> {
    list(dir)?.into_iter().find(|r| r.slug == slug).ok_or_else(|| crate::Error::Msg(format!("找不到角色 {slug}")))
}

fn role_dir(dir: &Path, slug: &str) -> Result<PathBuf> {
    let ok = !slug.is_empty() && slug.len() <= 64 && slug.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !ok {
        return Err(Error::Msg("目录名只能用小写字母、数字和连字符".into()));
    }
    Ok(dir.join("roles").join(slug))
}

/// 角色目录内的相对路径 → 真实路径。所有文件读写都走这里，前端传什么都出不了 `roles/<slug>/`。
fn resolve(dir: &Path, slug: &str, rel: &str) -> Result<PathBuf> {
    let base = role_dir(dir, slug)?.canonicalize().map_err(|_| Error::Msg(format!("找不到角色 {slug}")))?;
    // 每一段都得是普通名字：挡掉 ..、绝对路径、隐藏文件
    let plain = !rel.is_empty() && Path::new(rel).components().all(|c| matches!(c, Component::Normal(n) if !n.to_string_lossy().starts_with('.')));
    if !plain {
        return Err(Error::Msg(format!("不允许的路径：{rel}")));
    }
    let target = base.join(rel);
    // 已存在的最深一级解析符号链接后必须还在角色目录里。
    // 用 symlink_metadata：悬空的符号链接也算「存在」，随后 canonicalize 失败而被拒绝。
    let mut existing = target.as_path();
    while existing.symlink_metadata().is_err() {
        existing = existing.parent().unwrap_or(&base);
    }
    match existing.canonicalize() {
        Ok(p) if p.starts_with(&base) => Ok(target),
        _ => Err(Error::Msg(format!("不允许的路径：{rel}"))),
    }
}

/// 角色目录里的所有文件，相对路径，`/` 分隔，已排序。跳过隐藏文件，不跟随符号链接。
pub fn files(dir: &Path, slug: &str) -> Result<Vec<String>> {
    let base = resolve(dir, slug, "x")?.parent().unwrap().to_path_buf();
    let mut out = vec![];
    let mut stack = vec![base.clone()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(d)? {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let kind = entry.file_type()?;
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() {
                let rel = entry.path().strip_prefix(&base).unwrap().to_string_lossy().replace('\\', "/");
                out.push(rel);
            }
        }
    }
    out.sort();
    Ok(out)
}

/// 原始字节：文本和图片（avatar.png）都从这里读，由前端决定怎么用。
pub fn read_file(dir: &Path, slug: &str, rel: &str) -> Result<Vec<u8>> {
    Ok(std::fs::read(resolve(dir, slug, rel)?)?)
}

/// 写入若干文本文件 `(相对路径, 内容)`，子目录不存在就建。
/// 先全部校验路径再动盘；每个文件先写临时文件再改名，中途断电不会留下半个文件。
pub fn save_files(dir: &Path, slug: &str, files: &[(String, String)]) -> Result<()> {
    let targets = files.iter().map(|(rel, _)| resolve(dir, slug, rel)).collect::<Result<Vec<_>>>()?;
    for (target, (_, content)) in targets.iter().zip(files) {
        std::fs::create_dir_all(target.parent().unwrap())?;
        let tmp = target.with_file_name(format!(".{}.tmp", target.file_name().unwrap().to_string_lossy()));
        std::fs::write(&tmp, content)?;
        std::fs::rename(tmp, target)?;
    }
    Ok(())
}

/// 新建角色。`files` 里必须有 prompt.md（没有它的目录不算角色）。
pub fn create(dir: &Path, slug: &str, files: &[(String, String)]) -> Result<()> {
    let d = role_dir(dir, slug)?;
    if d.exists() {
        return Err(Error::Msg(format!("目录 {slug} 已经存在")));
    }
    if !files.iter().any(|(rel, _)| rel == "prompt.md") {
        return Err(Error::Msg("新角色至少要有 prompt.md".into()));
    }
    std::fs::create_dir_all(&d)?;
    save_files(dir, slug, files).inspect_err(|_| {
        let _ = std::fs::remove_dir_all(&d);
    })
}

/// 删除角色：整个目录移到废纸篓，不直接删。最后一个角色不能删。对话记录留在数据库里。
pub fn delete(dir: &Path, slug: &str) -> Result<()> {
    delete_to(dir, slug, &dirs::home_dir().unwrap_or_default().join(".Trash"))
}

fn delete_to(dir: &Path, slug: &str, trash: &Path) -> Result<()> {
    let d = role_dir(dir, slug)?;
    if !d.is_dir() {
        return Err(Error::Msg(format!("找不到角色 {slug}")));
    }
    if list(dir)?.iter().filter(|r| r.slug != slug).count() == 0 {
        return Err(Error::Msg("至少要留一个角色".into()));
    }
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|t| t.as_secs()).unwrap_or_default();
    // 加时间戳，废纸篓里已有同名目录也不会冲突
    std::fs::rename(d, trash.join(format!("yorishiro-{slug}-{stamp}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scene_refs_keep_identity_and_require_explicit_private_selection() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        create(&dir, "hero", &[("prompt.md".into(), "hero".into())]).unwrap();
        let add = |file: &str| set_avatar(&dir, "hero", file, b"\x89PNG\r\n\x1a\n").unwrap();
        let pick = |prompt: &str| ref_groups(&dir, "hero", prompt);
        add("refs/private/1.png");
        assert!(pick("private bedroom")[0].paths.is_empty());
        add("refs/1.png");
        assert_eq!(pick("日常")[0].paths, refs(&dir, "hero"));
        for key in GROUPS {
            for i in 1..=group_slots(key) {
                add(&format!("refs/{key}/{i}.png"));
            }
        }
        for (prompt, label, count) in
            [("anime portrait", "插画", 1), ("经典黑裙", "经典", 2), ("casual selfie", "日常", 2), ("headshot", "肖像", 4), ("private", "日常", 2)]
        {
            let groups = pick(prompt);
            assert_eq!(groups[0].label, label);
            assert_eq!(groups[0].paths.iter().filter(|p| p.contains("/identity/")).count(), count);
            assert!(groups.iter().all(|g| g.paths.len() <= 4 && g.count == g.paths.len()));
            assert!(!groups[0].paths.iter().any(|p| p.contains("/refs/private/")));
            assert!(!serde_json::to_string(&groups).unwrap().contains("/refs/"));
        }
        let groups = pick("private");
        assert!(groups.iter().find(|g| g.label == "私密 4").unwrap().paths.last().unwrap().ends_with("private/8.png"));
        assert!(!grouped_ref("refs/daily/5.png"));
        assert!(set_avatar(&dir, "hero", "refs/private/9.png", b"\x89PNG\r\n\x1a\n").is_err());
        #[cfg(unix)]
        {
            let base = dir.join("roles/hero/refs");
            std::fs::remove_file(base.join("daily/1.png")).unwrap();
            std::os::unix::fs::symlink(base.join("private/1.png"), base.join("daily/1.png")).unwrap();
            assert!(!pick("daily")[0].paths.iter().any(|p| p.ends_with("daily/1.png")));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reads_limits_voice_and_avatar() {
        let bible = "# X\n\n### Relationship with the user（与用户的关系）\n- not a limit\n\n### Hard limits（底线）\n\
                     1. Never lies\n2. Never uses pet names\n- dash item\n* star item\nplain text\n12. twelve\n\n## After\n- outside\n";
        assert_eq!(parse_limits(bible), ["Never lies", "Never uses pet names", "dash item", "star item", "twelve"]);
        let many: String = (1..=14).map(|i| format!("{i}. limit {i}\n")).collect();
        assert_eq!(parse_limits(&format!("## 底线\n{many}")).len(), 10, "最多 10 条");
        assert_eq!(parse_limits(&format!("## 底线\n- {}", "长".repeat(300)))[0].chars().count(), 200, "每条截到 200 字");
        assert!(parse_limits("# no such section\n- a").is_empty());

        let jsonl = "{\"polarity\":\"positive\",\"line\":\"在。\"}\n{not json\n\n{\"polarity\":\"negative\",\"line\":\"还有什么可以帮你的吗？\"}\n{\"polarity\":\"positive\",\"line\":\" 交给我。 \"}\n";
        assert_eq!(parse_voice(jsonl).iter().map(|v| v.line.as_str()).collect::<Vec<_>>(), ["在。", "交给我。"]);

        let d = std::env::temp_dir().join(format!("yori-persona-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        list(&d).unwrap();
        // 只有 prompt.md 的角色也能用，底线和台词是空的
        let p = persona(&d, "yori").unwrap();
        assert!(p.limits.is_empty() && p.voice.is_empty());
        std::fs::write(d.join("roles/yori/character_bible.md"), bible).unwrap();
        std::fs::write(d.join("roles/yori/voice_samples.jsonl"), jsonl).unwrap();
        let p = persona(&d, "yori").unwrap();
        assert_eq!((p.limits.len(), p.voice.len()), (5, 2));

        let png = b"\x89PNG\r\n\x1a\nxx";
        assert!(set_avatar(&d, "yori", "avatar.png", b"GIF89a").is_err());
        assert!(set_avatar(&d, "../yori", "avatar.png", png).is_err());
        assert!(set_avatar(&d, "yori", "prompt.md", png).is_err(), "只能写立绘的那几个文件名");
        set_avatar(&d, "yori", "avatar.png", png).unwrap();
        set_avatar(&d, "yori", "sprites/think.png", png).unwrap();
        assert!(files(&d, "yori").unwrap().contains(&"sprites/think.png".to_string()));
        assert!(files(&d, "yori").unwrap().contains(&"avatar.png".to_string()));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn file_ops_stay_inside_role_dir() {
        let d = std::env::temp_dir().join(format!("yori-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        list(&d).unwrap(); // 种子角色 yori
        let f = |a: &str, b: &str| (a.to_string(), b.to_string());

        // 新建：校验目录名、必须有 prompt.md、不能重名
        assert!(create(&d, "Rin", &[f("prompt.md", "x")]).is_err());
        assert!(create(&d, "../rin", &[f("prompt.md", "x")]).is_err());
        assert!(create(&d, "rin", &[f("role.json", "{}")]).is_err());
        create(&d, "rin", &[f("prompt.md", "# 凛"), f("role.json", r#"{"name":"凛"}"#), f("research/01_language.md", "a")]).unwrap();
        assert!(create(&d, "rin", &[f("prompt.md", "x")]).is_err());
        assert_eq!(files(&d, "rin").unwrap(), ["prompt.md", "research/01_language.md", "role.json"]);
        assert_eq!(load(&d, "rin").unwrap().name, "凛");

        // 读写
        save_files(&d, "rin", &[f("prompt.md", "新的"), f("research/02_x.md", "b")]).unwrap();
        assert_eq!(read_file(&d, "rin", "prompt.md").unwrap(), "新的".as_bytes());
        assert_eq!(files(&d, "rin").unwrap().len(), 4, "临时文件不留下");
        assert!(idle_reference(&d, "rin").is_err());
        let png = b"\x89PNG\r\n\x1a\n";
        set_avatar(&d, "rin", "skins/night/idle.png", png).unwrap();
        assert!(set_avatar(&d, "rin", "skins/../idle.png", png).is_err());
        assert!(set_avatar(&d, "rin", "skins/night/other.png", png).is_err());
        set_avatar(&d, "rin", "sprites/idle.png", b"\x89PNG\r\n\x1a\n").unwrap();
        assert!(idle_reference(&d, "rin").unwrap().ends_with("sprites/idle.png"));

        // 越界的路径一律拒绝，且同一批里合法的文件也不会被写
        for bad in ["../yori/prompt.md", "/etc/hosts", "a/../../x", ".hidden", "a/.b", ""] {
            assert!(read_file(&d, "rin", bad).is_err(), "{bad}");
            assert!(save_files(&d, "rin", &[f("ok.md", "1"), f(bad, "2")]).is_err(), "{bad}");
        }
        assert!(!d.join("roles/rin/ok.md").exists());
        // 符号链接指到外面：读、往里写都不行
        std::os::unix::fs::symlink(&d, d.join("roles/rin/out")).unwrap();
        assert!(read_file(&d, "rin", "out/roles/yori/prompt.md").is_err());
        assert!(save_files(&d, "rin", &[f("out/x.md", "1")]).is_err());
        std::os::unix::fs::symlink(d.join("nowhere"), d.join("roles/rin/dangling")).unwrap();
        assert!(save_files(&d, "rin", &[f("dangling", "1")]).is_err());
        assert!(!d.join("nowhere").exists());

        // role.json 写坏了，角色还在，能进去修
        save_files(&d, "rin", &[f("role.json", "{坏的")]).unwrap();
        assert_eq!(load(&d, "rin").unwrap().name, "rin");

        // 删除：移走而不是删掉，最后一个留着
        let trash = d.join("trash");
        std::fs::create_dir_all(&trash).unwrap();
        delete_to(&d, "rin", &trash).unwrap();
        assert!(!d.join("roles/rin").exists());
        assert_eq!(std::fs::read_dir(&trash).unwrap().count(), 1);
        assert!(delete_to(&d, "yori", &trash).is_err());
        assert!(delete_to(&d, "nope", &trash).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn seeds_default_and_rejects_traversal() {
        let d = std::env::temp_dir().join(format!("yori-role-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let roles = list(&d).unwrap();
        assert_eq!(roles.len(), 1);
        assert_eq!(roles[0].slug, "yori");
        assert!(roles[0].prompt.contains("Yori"));
        assert!(load(&d, "../yori").is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
