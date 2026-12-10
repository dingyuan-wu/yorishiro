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
        save(&home, "  男  ").unwrap();
        assert_eq!(load(&home), "男");
        assert!(save(&home, &"字".repeat(MAX_CHARS + 1)).is_err());
        std::fs::remove_dir_all(home).unwrap();
    }
}
