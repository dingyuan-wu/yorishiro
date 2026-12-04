//! 角色资产：`<data_dir>/roles/<slug>/` 下的 `role.json` + `prompt.md`。
//! 目录结构沿用角色还原 skill，可以直接用编辑器改。

use crate::Result;
use serde::{Deserialize, Serialize};
use crate::Error;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Role {
    /// 目录名，不取 role.json 里的值
    #[serde(skip_deserializing)]
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(skip)]
    pub prompt: String,
}

const DEFAULT_SLUG: &str = "yori";
const DEFAULT_JSON: &str = r#"{ "name": "Yori", "description": "默认角色，换成你想要的人" }"#;
const DEFAULT_PROMPT: &str = "# Yori\n\n## Language\n- Always reply in **Chinese (中文)**. The instructions below are in English; your replies never are.\n\n## 1. Who you are\nYou are Yori, an assistant who lives on this computer. You talk like someone the user already knows: short, direct, no pleasantries. You don't end by asking whether there is anything else you can do. When something is done, you say it is done.\n";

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
            _ => Role {
                slug: String::new(),
                name: slug.clone(),
                description: String::new(),
                prompt: String::new(),
            },
        };
        role.slug = slug;
        role.prompt = prompt;
        out.push(role);
    }
    out.sort_by(|a, b| a.slug.cmp(&b.slug));
    Ok(out)
}

/// 只从 `list` 的结果里找，slug 不会被拼进路径，前端传什么都越不了界。
pub fn load(dir: &Path, slug: &str) -> Result<Role> {
    list(dir)?
        .into_iter()
        .find(|r| r.slug == slug)
        .ok_or_else(|| crate::Error::Msg(format!("找不到角色 {slug}")))
}

fn role_dir(dir: &Path, slug: &str) -> Result<PathBuf> {
    let ok = !slug.is_empty()
        && slug.len() <= 64
        && slug.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !ok {
        return Err(Error::Msg("目录名只能用小写字母、数字和连字符".into()));
    }
    Ok(dir.join("roles").join(slug))
}

/// 角色目录内的相对路径 → 真实路径。所有文件读写都走这里，前端传什么都出不了 `roles/<slug>/`。
fn resolve(dir: &Path, slug: &str, rel: &str) -> Result<PathBuf> {
    let base = role_dir(dir, slug)?
        .canonicalize()
        .map_err(|_| Error::Msg(format!("找不到角色 {slug}")))?;
    // 每一段都得是普通名字：挡掉 ..、绝对路径、隐藏文件
    let plain = !rel.is_empty()
        && Path::new(rel)
            .components()
            .all(|c| matches!(c, Component::Normal(n) if !n.to_string_lossy().starts_with('.')));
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
    let targets = files
        .iter()
        .map(|(rel, _)| resolve(dir, slug, rel))
        .collect::<Result<Vec<_>>>()?;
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
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|t| t.as_secs())
        .unwrap_or_default();
    // 加时间戳，废纸篓里已有同名目录也不会冲突
    std::fs::rename(d, trash.join(format!("yorishiro-{slug}-{stamp}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
