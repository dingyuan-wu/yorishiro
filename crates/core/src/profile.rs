//! 用户档案：数据目录下的 `user.md`，用户自己写的关于自己的事，所有角色共用。
//! 怎么拼进上下文见 `context::with_user`。

use std::path::{Path, PathBuf};

/// 用户档案最多多少个字：每轮都整份发给模型，不能太长
pub const MAX_CHARS: usize = 4000;

fn file(home: &Path) -> PathBuf {
    home.join("user.md")
}

/// 用户档案的内容，没有就是空串。
pub fn load(home: &Path) -> String {
    std::fs::read_to_string(file(home)).unwrap_or_default().trim().to_string()
}

/// 可选的本机自定义平台补充规则（数据目录下的 `rules.md`），不入库，由用户按需在本地自行编写；没有就是空串。
pub fn load_rules(home: &Path) -> String {
    let raw = std::fs::read_to_string(home.join("rules.md")).unwrap_or_default();
    raw.trim().chars().take(MAX_CHARS).collect()
}

pub fn read_rules(home: &Path) -> crate::Result<String> {
    match std::fs::read_to_string(home.join("rules.md")) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e.into()),
    }
}

pub fn save_rules(home: &Path, previous: &str, text: &str) -> crate::Result<()> {
    if text.chars().count() > MAX_CHARS {
        return Err(crate::Error::Msg(format!("规则上限 {MAX_CHARS} 字")));
    }
    let path = home.join("rules.md");
    if path.is_symlink() || read_rules(home)? != previous {
        return Err(crate::Error::Msg("规则文件已变化或为符号链接，请检查文件后重新打开设置".into()));
    }
    let tmp = home.join(uuid::Uuid::new_v4().to_string());
    std::fs::write(&tmp, text)?;
    Ok(std::fs::rename(tmp, path)?)
}

pub fn save(home: &Path, text: &str) -> crate::Result<()> {
    if text.chars().count() > MAX_CHARS {
        return Err(crate::Error::Msg(format!("太长了，上限 {MAX_CHARS} 个字")));
    }
    Ok(std::fs::write(file(home), text.trim())?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_trimmed_and_limits_length() {
        let home = std::env::temp_dir().join(format!("yori-user-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        assert_eq!(load(&home), "");
        assert_eq!(load_rules(&home), "");
        save(&home, "  男  ").unwrap();
        assert_eq!(load(&home), "男");
        std::fs::write(home.join("rules.md"), "  4. Custom local rule.  \n").unwrap();
        assert_eq!(load_rules(&home), "4. Custom local rule.");
        assert!(save_rules(&home, "", "过期").is_err());
        save_rules(&home, &read_rules(&home).unwrap(), "简洁").unwrap();
        assert_eq!(load_rules(&home), "简洁");
        assert!(save(&home, &"字".repeat(MAX_CHARS + 1)).is_err());
        std::fs::remove_dir_all(home).unwrap();
    }
}
