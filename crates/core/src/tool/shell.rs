//! 执行命令：只读而且只碰可以直接读的地方的命令不用问，其余的都要用户确认。

use super::files::{expand, resolve, trusted};
use crate::config::Config;
use std::path::{Path, PathBuf};

/// 以 `cd <完全放手的目录> &&` 开头、而且整条命令都留在完全放手的目录里的命令：不用问。
/// 「都留在里面」是说：命令里写出来的每个路径（参数、`=` 后面的值、重定向的文件、再 cd 去的地方）
/// 都在完全放手的目录里；不提权、不起新的 shell、不联网收发、不跑写在命令行里的代码。拿不准的一律去问。
// ponytail: 跑的程序自己会做什么（make、go test、npm install 里的脚本）不在检查范围内，
// 这正是用户对这个目录说「都不用问」的意思；要连这些也管住，得给命令套沙箱。
pub(super) fn shell_in_trusted(cfg: &Config, command: &str) -> bool {
    let Some((dir, rest)) = command.trim_start().strip_prefix("cd ").and_then(|c| c.trim_start().split_once(char::is_whitespace)) else { return false };
    let Ok(start) = expand(dir).canonicalize() else { return false };
    if !rest.trim_start().starts_with("&&") || !start.is_dir() || !trusted(cfg, dir) {
        return false;
    }
    let Some(tokens) = tokens(command, true) else { return false };
    let mut cwd = start;
    let (mut words, mut redirect) = (vec![], false);
    for tok in &tokens {
        match tok {
            Tok::Op(">" | ">>" | "<") if !words.is_empty() && !redirect => redirect = true,
            Tok::Op(op) if !redirect => {
                if !trusted_segment(cfg, &words, &mut cwd, Some(op)) {
                    return false;
                }
                words.clear();
            }
            Tok::Op(_) => return false,
            // 重定向到的文件也得在里面
            Tok::Word { text, glob } if redirect => {
                if *glob || !trusted(cfg, &at(&cwd, text).display().to_string()) {
                    return false;
                }
                redirect = false;
            }
            Tok::Word { text, glob } => words.push((text.as_str(), *glob)),
        }
    }
    !redirect && trusted_segment(cfg, &words, &mut cwd, None)
}

/// 相对 `cwd` 的路径；`/` 和 `~` 开头的照原样
fn at(cwd: &Path, v: &str) -> PathBuf {
    if v.starts_with(['/', '~']) { expand(v) } else { cwd.join(v) }
}

/// 完全放手的目录里的一段命令（两个连接符之间）是不是留在里面。`cd` 会改 `cwd`，`next` 是这一段后面的连接符
fn trusted_segment(cfg: &Config, words: &[(&str, bool)], cwd: &mut PathBuf, next: Option<&str>) -> bool {
    // 提权、起新的 shell 或解释器去跑一段字符串、联网收发、动别的进程和系统
    const DENY: &[&str] = &[
        "sudo", "su", "doas", "sh", "bash", "zsh", "fish", "dash", "ksh", "eval", "exec", "source", ".", "xargs", "env", "nohup", "command", "builtin",
        "osascript", "open", "curl", "wget", "nc", "ncat", "telnet", "ssh", "scp", "sftp", "rsync", "ftp", "launchctl", "crontab", "kill", "pkill", "killall",
        "shutdown", "reboot", "defaults", "security", "chown",
    ];
    // 这些解释器带上 -c / -e 就是在跑命令行里现写的代码
    const INLINE: &[&str] = &["python", "python3", "node", "perl", "ruby", "deno", "bun", "php", "lua"];
    let inside = |cwd: &Path, v: &str| trusted(cfg, &at(cwd, v).display().to_string());
    let Some((&(cmd, false), args)) = words.split_first() else { return false };
    if cmd == "cd" {
        // 后面必须是 &&：cd 没成功的话后面的命令不会在原来的目录里跑
        let [(dir, false)] = args else { return false };
        let target = at(cwd, dir);
        return match target.canonicalize() {
            Ok(real) if real.is_dir() && next == Some("&&") && inside(cwd, dir) => {
                *cwd = real;
                true
            }
            _ => false,
        };
    }
    // 带路径的程序（./build.sh、/bin/rm）本身也得在里面
    if DENY.contains(&cmd) || (cmd.contains('/') && !inside(cwd, cmd)) {
        return false;
    }
    if INLINE.contains(&cmd.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.')) && args.iter().any(|(a, _)| matches!(*a, "-c" | "-e" | "--eval" | "-p" | "--print") || a.starts_with("-c") || a.starts_with("-e")) {
        return false;
    }
    for &(arg, glob) in args {
        let value = match arg.split_once('=') {
            Some((_, v)) => v,
            // -f/etc/passwd 这种贴在一起的写法分不清，去问
            None if arg.starts_with('-') => {
                if arg.contains('/') {
                    return false;
                }
                continue;
            }
            None => arg,
        };
        // 不像路径的词（go test 的 test）就算是文件，也在当前目录里，而当前目录在里面
        let path_like = value.starts_with(['/', '~', '.']) || value.contains('/');
        if !path_like {
            continue;
        }
        // 通配符展开出来的东西都在它前面那一层目录底下，只要中间没有 ..
        let checked = match glob.then(|| value.find(['*', '?', '['])).flatten() {
            Some(_) if value.contains("..") => return false,
            Some(n) => value[..n].rfind('/').map_or(".", |slash| &value[..=slash]),
            None => value,
        };
        if !inside(cwd, checked) {
            return false;
        }
    }
    true
}

pub(super) async fn run_shell(command: &str) -> Result<String, String> {
    let out = tokio::process::Command::new("/bin/zsh")
        .arg("-c")
        .arg(command)
        .current_dir(dirs::home_dir().unwrap_or_default())
        .stdin(std::process::Stdio::null())
        // 超时或这一轮被停止时，future 被丢弃，进程跟着结束
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| e.to_string())?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).trim_end().to_string();
    let mut report = format!("exit code: {}", out.status.code().map_or("killed".into(), |c| c.to_string()));
    for (label, body) in [("stdout", text(&out.stdout)), ("stderr", text(&out.stderr))] {
        if !body.is_empty() {
            report.push_str(&format!("\n{label}:\n{body}"));
        }
    }
    Ok(report)
}

pub(super) enum Tok {
    /// 去掉引号之后的词；`glob` 是说里面有没加引号的通配符
    Word { text: String, glob: bool },
    Op(&'static str),
}

/// 把命令行切成词和连接符。只认引号、通配符、`|`、`&&`、`||`、`;`，
/// 遇到变量、命令替换、反斜杠、重定向这些说不准的写法就返回 None。
pub(super) fn shell_tokens(command: &str) -> Option<Vec<Tok>> {
    tokens(command, false)
}

/// `redirects` 为真时还认 `>`、`>>`、`<`，各算一个连接符，后面跟的词是文件
fn tokens(command: &str, redirects: bool) -> Option<Vec<Tok>> {
    // 丢掉报错信息不改变命令做什么
    let src = command.replace("2>/dev/null", "").replace("2>&1", "");
    let mut out = vec![];
    let mut cur: Option<(String, bool)> = None;
    let mut chars = src.chars().peekable();
    fn flush(cur: &mut Option<(String, bool)>, out: &mut Vec<Tok>) {
        if let Some((text, glob)) = cur.take() {
            out.push(Tok::Word { text, glob });
        }
    }
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' => flush(&mut cur, &mut out),
            '\'' => {
                let word = cur.get_or_insert_with(Default::default);
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => word.0.push(c),
                    }
                }
            }
            '"' => {
                let word = cur.get_or_insert_with(Default::default);
                loop {
                    match chars.next()? {
                        '"' => break,
                        '$' | '`' => return None,
                        '\\' => match chars.next()? {
                            c @ ('$' | '`' | '"' | '\\') => word.0.push(c),
                            c => word.0.extend(['\\', c]),
                        },
                        c => word.0.push(c),
                    }
                }
            }
            '|' | '&' | ';' => {
                flush(&mut cur, &mut out);
                let double = chars.next_if_eq(&c).is_some();
                out.push(Tok::Op(match (c, double) {
                    ('|', false) => "|",
                    ('|', true) => "||",
                    ('&', true) => "&&",
                    (';', false) => ";",
                    _ => return None,
                }));
            }
            '>' | '<' if redirects => {
                flush(&mut cur, &mut out);
                out.push(Tok::Op(match (c, chars.next_if_eq(&'>').is_some()) {
                    ('>', false) => ">",
                    ('>', true) => ">>",
                    _ => "<",
                }));
            }
            '*' | '?' | '[' | ']' => {
                let word = cur.get_or_insert_with(Default::default);
                word.0.push(c);
                word.1 = true;
            }
            '$' | '`' | '\\' | '(' | ')' | '{' | '}' | '<' | '>' | '!' | '#' | '\n' => return None,
            // 词首的 = 和 ~用户名 会被 zsh 展开成别的路径
            '=' if cur.is_none() => return None,
            '~' if cur.is_none() && !chars.peek().is_none_or(|n| "/ \t|&;".contains(*n)) => return None,
            c => cur.get_or_insert_with(Default::default).0.push(c),
        }
    }
    flush(&mut cur, &mut out);
    Some(out)
}

/// 这条命令是不是只读、而且只碰可以直接读的地方。是的话不用问用户。拿不准的一律去问。
// ponytail: 只看命令里写出来的路径。递归的命令（grep -r、find）会读到目录里的 .env 这类文件，
// 加上 -L 还会跟着符号链接出去。要堵就得按命令解析每个参数的含义。
pub(super) fn shell_read_only(cfg: &Config, command: &str) -> bool {
    const INFO: &[&str] = &["pwd", "date", "whoami", "uname", "which", "echo"];
    const READ: &[&str] = &["ls", "cat", "head", "tail", "wc", "grep", "rg", "find", "stat", "du", "diff", "git", "sort", "uniq", "cut", "basename", "dirname"];
    const GIT: &[&str] = &["status", "log", "diff", "show", "blame", "ls-files", "rev-parse"];
    // 会写文件或者执行别的程序的参数
    const WRITES: &[&str] = &["-delete", "-exec", "-execdir", "-ok", "-okdir", "-fls"];
    const WRITE_PREFIXES: &[&str] = &["--output", "--pre", "-fprint", "--hostname-bin"];
    let Some(tokens) = shell_tokens(command) else { return false };
    let mut cwd = dirs::home_dir().unwrap_or_default();
    // 能直接读的地方：允许的目录，加上家目录里不带点开头、也不在 Library 底下的部分。
    // 点开头的多半是配置和密钥（.ssh、.aws、.env），Library 里是别的应用的数据
    let home = cwd.canonicalize().unwrap_or_default();
    let inside = |p: &Path| -> Result<PathBuf, String> {
        resolve(cfg, &p.display().to_string()).or_else(|e| {
            let real = p.canonicalize().map_err(|_| e.clone())?;
            let mut rest = real.strip_prefix(&home).map_err(|_| e.clone())?.components().map(|c| c.as_os_str().to_string_lossy().into_owned());
            let plain = rest.clone().all(|c| !c.starts_with('.')) && rest.next().as_deref() != Some("Library");
            if plain { Ok(real) } else { Err(e) }
        })
    };
    let segments: Vec<&[Tok]> = tokens.split(|t| matches!(t, Tok::Op(_))).collect();
    let ops: Vec<&str> = tokens.iter().filter_map(|t| if let Tok::Op(op) = t { Some(*op) } else { None }).collect();
    for (i, segment) in segments.iter().enumerate() {
        let words: Vec<(&str, bool)> = segment.iter().filter_map(|t| if let Tok::Word { text, glob } = t { Some((text.as_str(), *glob)) } else { None }).collect();
        let Some((&(cmd, false), args)) = words.split_first() else { return false };
        let piped_in = i > 0 && ops[i - 1] == "|";
        let next = ops.get(i).copied();
        let at = |cwd: &Path, v: &str| if v.starts_with(['/', '~']) { expand(v) } else { cwd.join(v) };
        if cmd == "cd" {
            // 后面必须是 &&：cd 没成功的话后面的命令不会在原来的目录里跑
            let [(dir, false)] = args else { return false };
            match inside(&at(&cwd, dir)) {
                Ok(dir) if dir.is_dir() && !piped_in && next == Some("&&") => cwd = dir,
                _ => return false,
            }
            continue;
        }
        if INFO.contains(&cmd) {
            if args.iter().any(|a| a.1) {
                return false;
            }
            continue;
        }
        let texts: Vec<&str> = args.iter().map(|a| a.0).collect();
        if !READ.contains(&cmd)
            || texts.iter().any(|a| WRITES.contains(a) || WRITE_PREFIXES.iter().any(|p| a.starts_with(p)))
            || (cmd == "sort" && texts.contains(&"-o"))
            // uniq 的第二个参数是输出文件
            || (cmd == "uniq" && texts.iter().any(|a| !a.starts_with('-')))
        {
            return false;
        }
        if cmd == "git" {
            let sub = if let ["-C", _, sub, ..] = texts[..] { Some(sub) } else { texts.first().copied() };
            if !sub.is_some_and(|s| GIT.contains(&s)) {
                return false;
            }
        }
        // 每个指到真实文件的参数都得在允许的目录里
        let mut paths = 0;
        for &(arg, glob) in args {
            let (flag, value) = match arg.split_once('=') {
                Some((_, v)) => (false, v),
                None => (arg.starts_with('-'), arg),
            };
            if flag {
                // -f/etc/passwd 这种贴在一起的写法分不清，去问
                if value.contains('/') {
                    return false;
                }
                continue;
            }
            let wild = if glob { value.find(['*', '?', '[']) } else { None };
            let target = match wild {
                // 通配符展开出来的东西都在它前面那一层目录底下，只要中间没有 ..
                Some(_) if value.contains("..") => return false,
                Some(n) => match value[..n].rfind('/') {
                    Some(slash) => at(&cwd, &value[..=slash]),
                    None => cwd.clone(),
                },
                None => at(&cwd, value),
            };
            if wild.is_some() || target.symlink_metadata().is_ok() {
                if inside(&target).is_err() {
                    return false;
                }
                paths += 1;
            }
        }
        // 没给路径、也没有上一段的输出可读，读的就是当前目录（ls、grep -r）
        if !piped_in && paths == 0 && inside(&cwd).is_err() {
            return false;
        }
    }
    !segments.is_empty()
}
