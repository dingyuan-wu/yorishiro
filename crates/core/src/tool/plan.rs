//! 任务清单：多步的事列成清单，做完一步勾一步。每个角色一份。

use std::path::{Path, PathBuf};

/// 任务清单的文件。每个角色一份
pub fn plan_file(home: &Path, role: &str) -> PathBuf {
    home.join("plans").join(format!("{}.md", if role.is_empty() { "default" } else { role }))
}

/// 还没做完的任务清单；没有清单或者都做完了就是空串。
pub fn open_plan(home: &Path, role: &str) -> String {
    let text = std::fs::read_to_string(plan_file(home, role)).unwrap_or_default();
    if text.lines().any(|l| l.starts_with("[ ]")) {
        text.trim().to_string()
    } else {
        String::new()
    }
}

/// 清掉任务清单（用户放弃了、在别处做完了，或者在界面上关掉）。本来就没有也算清掉
pub fn clear_plan(home: &Path, role: &str) -> std::io::Result<()> {
    match std::fs::remove_file(plan_file(home, role)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// 整份替换任务清单。每行要以 `[ ]` 或 `[x]` 开头，其余的行丢掉。传空的就清掉清单
pub(super) fn write_plan(home: &Path, role: &str, steps: &str) -> Result<String, String> {
    if steps.trim().is_empty() {
        clear_plan(home, role).map_err(|e| e.to_string())?;
        return Ok("The to-do list is cleared.".into());
    }
    let lines: Vec<String> = steps
        .lines()
        .map(|l| {
            let t = l.trim().trim_start_matches("- ");
            let norm = t.strip_prefix("[X]").map_or_else(|| t.to_string(), |r| format!("[x]{r}"));
            norm.chars().take(200).collect::<String>()
        })
        .filter(|l| l.starts_with("[ ]") || l.starts_with("[x]"))
        .take(20)
        .collect();
    if lines.is_empty() {
        return Err("no steps found. Write one step per line, each starting with [ ] or [x].".into());
    }
    let file = plan_file(home, role);
    std::fs::create_dir_all(file.parent().unwrap_or(home)).map_err(|e| e.to_string())?;
    std::fs::write(&file, lines.join("\n")).map_err(|e| e.to_string())?;
    let left = lines.iter().filter(|l| l.starts_with("[ ]")).count();
    Ok(if left == 0 {
        prompt!("responses", "Plan complete").into()
    } else {
        format!("Saved. {left} of {} steps left. Next: {}", lines.len(), lines.iter().find(|l| l.starts_with("[ ]")).map_or("", |l| l[3..].trim()))
    })
}
