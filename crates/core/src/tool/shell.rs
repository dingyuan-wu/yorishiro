//! 执行命令：只读而且只碰可以直接读的地方的命令不用问，其余的都要用户确认。

use super::files::{expand, resolve, trusted};
use crate::config::Config;
use std::path::{Path, PathBuf};

/// 以 `cd <完全放手的目录> &&` 开头的命令：不用问，但放进沙箱跑（见 `run_shell_sandboxed`）。
/// 「在这个目录里」由沙箱保证，不靠看命令：能夹带执行别的东西的程序太多（awk 的 system、git 的别名、find -exec），
/// 列名单永远列不全
pub(super) fn shell_in_trusted(cfg: &Config, command: &str) -> bool {
    let Some((dir, rest)) = command.trim_start().strip_prefix("cd ").and_then(|c| c.trim_start().split_once(char::is_whitespace)) else { return false };
    rest.trim_start().starts_with("&&") && Path::new(&expand(dir)).is_dir() && trusted(cfg, dir)
}

/// 沙箱的规则：不能联网；不能借别的进程做事：打开应用和网址（`open` 走 LaunchServices）、给别的应用发 Apple 事件、
/// 改偏好设置（`defaults write` 经 cfprefsd 写，不受写文件规则管）都会被替它在沙箱外完成。
/// 写文件：`trusted` 为真时可以写完全放手的目录、临时目录和缓存目录；为假（只读命令）时只能写临时目录。
/// 读不限制：读到的东西出不去，跑过之后这一轮再联网也要问（`read_local`）
pub(super) fn sandbox_profile(cfg: &Config, trusted: bool) -> String {
    let home = dirs::home_dir().unwrap_or_default();
    let mut dirs: Vec<PathBuf> = vec![std::env::temp_dir(), PathBuf::from("/private/tmp")];
    if trusted {
        dirs.extend(cfg.agent.trusted_dirs.iter().map(|d| expand(d)));
        // 编译、装依赖要写缓存，不然几乎什么都跑不了
        dirs.extend([home.join("Library/Caches"), home.join(".cache")]);
    }
    // SBPL 的字符串里只有反斜杠和双引号要转义
    let quote = |p: &Path| format!("\"{}\"", p.display().to_string().replace('\\', "\\\\").replace('"', "\\\""));
    let allowed: Vec<String> = dirs.iter().filter_map(|d| d.canonicalize().ok()).map(|d| format!("(subpath {})", quote(&d))).collect();
    // 敏感路径禁止在沙箱里直接读（防经 stdout 传给模型或放手目录命令读取密钥）
    let mut secret_paths: Vec<PathBuf> = vec![];
    for rel in [".ssh", ".aws", ".gnupg", ".yorishiro", "Library/Keychains"] {
        let p = home.join(rel);
        if !secret_paths.contains(&p) {
            secret_paths.push(p.clone());
        }
        if let Ok(real) = p.canonicalize() {
            if !secret_paths.contains(&real) {
                secret_paths.push(real);
            }
        }
    }
    let deny_read: String = secret_paths.iter().map(|p| format!("(subpath {})", quote(p))).collect::<Vec<_>>().join(" ");
    format!(
        "(version 1)(allow default)(deny network*)(deny lsopen)(deny appleevent-send)(deny user-preference-write)\
         (deny job-creation)(deny mach-register)(deny distributed-notification-post)\
         (deny file-read* {deny_read})\
         (deny file-write*)(allow file-write* {} (literal \"/dev/null\") (literal \"/dev/tty\") (regex #\"^/dev/fd/\"))",
        allowed.join(" ")
    )
}

/// 在沙箱里跑。`trusted` 见 `sandbox_profile`：完全放手目录里的命令为真，不用问的只读命令为假。
/// 只读命令也进沙箱：参数和路径的检查只是第一道，万一漏了（git 的 `--output`、仓库配置里的 filter），也写不了、发不出去。
/// 传 `-f` 跳过 `/etc/zshenv` 与 `~/.zshenv`，免得用户环境改变静态检查看到的语义
pub(super) async fn run_shell_sandboxed(cfg: &Config, command: &str, trusted: bool) -> Result<String, String> {
    let profile = sandbox_profile(cfg, trusted);
    let out = run(tokio::process::Command::new("/usr/bin/sandbox-exec").args(["-p", &profile, "/bin/zsh", "-f", "-c", command])).await?;
    Ok(if !trusted || out.starts_with("exit code: 0") { out } else { format!("{out}\n{}", prompt!("tools", "Sandbox restrictions")) })
}

pub(super) async fn run_shell(command: &str) -> Result<String, String> {
    run(tokio::process::Command::new("/bin/zsh").arg("-c").arg(command)).await
}

/// 单次命令 stdout / stderr 各自最多读入这么多字节，防 `yes` 这类输出在超时前把内存打爆
const MAX_STREAM_BYTES: usize = 256 * 1024;

/// 进程组守卫：超时或取消丢弃 future 时杀掉整个进程组，不留孤儿孙进程
struct GroupGuard(Option<i32>);
impl Drop for GroupGuard {
    fn drop(&mut self) {
        if let Some(pgid) = self.0.take().filter(|&p| p > 0) {
            unsafe {
                libc::killpg(pgid, libc::SIGKILL);
            }
        }
    }
}

async fn read_capped<R: tokio::io::AsyncRead + Unpin>(mut r: R) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let mut buf = vec![];
    let mut chunk = [0u8; 8192];
    loop {
        match r.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let left = MAX_STREAM_BYTES.saturating_sub(buf.len());
                if left > 0 {
                    buf.extend_from_slice(&chunk[..n.min(left)]);
                }
                if buf.len() >= MAX_STREAM_BYTES {
                    break;
                }
            }
        }
    }
    buf
}

async fn run(cmd: &mut tokio::process::Command) -> Result<String, String> {
    let mut child = cmd
        .current_dir(dirs::home_dir().unwrap_or_default())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        // 只读的 git 不执行仓库自带配置里的程序（core.fsmonitor、diff.external），免得解压来的仓库借 git status 跑东西。
        // 这和命令行上的 -c 同级，比仓库里的配置优先
        // textconv 这类按驱动名配的关不掉，由 `runs_programs` 在判断只读时看仓库配置，有就去问
        .envs([
            ("GIT_CONFIG_COUNT", "2"),
            ("GIT_CONFIG_KEY_0", "core.fsmonitor"),
            ("GIT_CONFIG_VALUE_0", "false"),
            ("GIT_CONFIG_KEY_1", "diff.external"),
            ("GIT_CONFIG_VALUE_1", ""),
        ])
        // 自成进程组，超时或取消时整组一起停
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut guard = GroupGuard(child.id().map(|id| id as i32));
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (out_bytes, err_bytes) = futures_util::future::join(read_capped(stdout), read_capped(stderr)).await;
    let status = child.wait().await.map_err(|e| e.to_string())?;
    guard.0 = None;
    let text = |b: &[u8]| String::from_utf8_lossy(b).trim_end().to_string();
    let mut report = format!("exit code: {}", status.code().map_or("killed".into(), |c| c.to_string()));
    for (label, body) in [("stdout", text(&out_bytes)), ("stderr", text(&err_bytes))] {
        if !body.is_empty() {
            report.push_str(&format!("\n{label}:\n{body}"));
        }
    }
    Ok(report)
}

pub(super) enum Tok {
    /// 去掉引号之后的词；`glob` 是说里面有没加引号的通配符
    Word {
        text: String,
        glob: bool,
    },
    Op(&'static str),
}

/// 把命令行切成词和连接符。只认引号、通配符、`|`、`&&`、`||`、`;`，
/// 遇到变量、命令替换、反斜杠、重定向这些说不准的写法就返回 None。
/// `2>/dev/null` 与 `2>&1` 只在引号外且作为独立词元出现时忽略，不做整串替换，防止嵌套或贴字绕过
pub(super) fn shell_tokens(command: &str) -> Option<Vec<Tok>> {
    let mut out = vec![];
    let mut cur: Option<(String, bool)> = None;
    let mut rest = command;
    fn flush(cur: &mut Option<(String, bool)>, out: &mut Vec<Tok>) {
        if let Some((text, glob)) = cur.take() {
            out.push(Tok::Word { text, glob });
        }
    }
    while !rest.is_empty() {
        // 丢掉独立出现的 stderr 重定向，不改变命令做什么
        if cur.is_none() {
            let skipped = ["2>/dev/null", "2>&1"].iter().find_map(|red| {
                let after = rest.strip_prefix(red)?;
                after.is_empty().then_some(after).or_else(|| after.starts_with([' ', '\t', '|', '&', ';']).then_some(after))
            });
            if let Some(after) = skipped {
                rest = after;
                continue;
            }
        }
        let mut chars = rest.chars();
        let c = chars.next()?;
        rest = chars.as_str();
        match c {
            ' ' | '\t' => flush(&mut cur, &mut out),
            '\'' => {
                let word = cur.get_or_insert_with(Default::default);
                let end = rest.find('\'')?;
                word.0.push_str(&rest[..end]);
                rest = &rest[end + 1..];
            }
            '"' => {
                let word = cur.get_or_insert_with(Default::default);
                let mut cs = rest.chars();
                loop {
                    match cs.next()? {
                        '"' => {
                            rest = cs.as_str();
                            break;
                        }
                        '$' | '`' => return None,
                        '\\' => match cs.next()? {
                            c @ ('$' | '`' | '"' | '\\') => word.0.push(c),
                            c => word.0.extend(['\\', c]),
                        },
                        c => word.0.push(c),
                    }
                }
            }
            '|' | '&' | ';' => {
                flush(&mut cur, &mut out);
                let double = rest.starts_with(c);
                if double {
                    rest = &rest[c.len_utf8()..];
                }
                out.push(Tok::Op(match (c, double) {
                    ('|', false) => "|",
                    ('|', true) => "||",
                    ('&', true) => "&&",
                    (';', false) => ";",
                    _ => return None,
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
            '~' if cur.is_none() && !rest.chars().next().is_none_or(|n| "/ \t|&;".contains(n)) => return None,
            c => cur.get_or_insert_with(Default::default).0.push(c),
        }
    }
    flush(&mut cur, &mut out);
    Some(out)
}

/// 只读命令认得的参数：（能合写在一起的短参数字母，要带一个值的短参数字母，长参数 `=` 前面的部分）。
/// 不在这里的一律去问。有的参数会执行别的程序（sort --compress-program、rg --pre、find -exec），
/// 有的会写文件（sort -o、--output），有的会跟着符号链接出去（-L），列不全的不能放
fn known_flags(cmd: &str) -> Option<(&'static str, &'static str, &'static [&'static str])> {
    Some(match cmd {
        "ls" => ("lahAR1trSdFGfion", "", &[]),
        "cat" => ("nbsvet", "", &[]),
        "head" => ("", "nc", &[]),
        "tail" => ("r", "nc", &[]),
        "wc" => ("lwcm", "", &[]),
        "grep" => (
            "iInrlLcvwxEFoshHqz",
            "ABCme",
            &[
                "--include",
                "--exclude",
                "--exclude-dir",
                "--color",
                "--colour",
                "--line-number",
                "--ignore-case",
                "--count",
                "--files-with-matches",
                "--recursive",
                "--max-count",
                "--context",
                "--after-context",
                "--before-context",
                "--fixed-strings",
                "--extended-regexp",
                "--word-regexp",
                "--invert-match",
                "--only-matching",
                "--no-filename",
                "--with-filename",
                "--regexp",
            ],
        ),
        "rg" => (
            "inlcvwFsSoHN",
            "gtTABCme",
            &[
                "--glob",
                "--type",
                "--type-not",
                "--ignore-case",
                "--smart-case",
                "--line-number",
                "--count",
                "--files",
                "--files-with-matches",
                "--fixed-strings",
                "--word-regexp",
                "--invert-match",
                "--max-count",
                "--context",
                "--after-context",
                "--before-context",
                "--only-matching",
                "--no-heading",
                "--heading",
                "--color",
                "--json",
                "--regexp",
                "--max-depth",
            ],
        ),
        "stat" => ("xsnq", "ft", &[]),
        "du" => ("shkcax", "d", &[]),
        "diff" => {
            ("uqrNwbiyBEcta", "U", &["--brief", "--recursive", "--unified", "--ignore-all-space", "--ignore-case", "--new-file", "--side-by-side", "--color"])
        }
        "sort" => (
            "nrufhbdMVsRmc",
            "kt",
            &["--numeric-sort", "--reverse", "--unique", "--ignore-case", "--human-numeric-sort", "--key", "--field-separator", "--stable", "--version-sort"],
        ),
        "uniq" => ("cdui", "fs", &[]),
        "cut" => ("sn", "dfcb", &["--delimiter", "--fields", "--characters", "--bytes"]),
        "basename" | "dirname" => ("a", "s", &[]),
        "git" => (
            "pnsuqbzw",
            "",
            &[
                "--oneline",
                "--stat",
                "--shortstat",
                "--numstat",
                "--name-only",
                "--name-status",
                "--graph",
                "--all",
                "--cached",
                "--staged",
                "--since",
                "--until",
                "--after",
                "--before",
                "--author",
                "--grep",
                "--format",
                "--pretty",
                "--max-count",
                "--short",
                "--porcelain",
                "--branch",
                "--decorate",
                "--abbrev-ref",
                "--show-toplevel",
                "--abbrev-commit",
                "--date",
                "--reverse",
                "--no-merges",
                "--merges",
                "--first-parent",
                "--follow",
                "--patch",
                "--unified",
                "--word-diff",
                "--color",
                "--no-color",
                "--others",
                "--modified",
                "--deleted",
                "--ignored",
                "--exclude-standard",
                "--untracked-files",
                "--no-ext-diff",
                "--no-textconv",
            ],
        ),
        _ => return None,
    })
}

/// find 认得的条件。-exec、-delete、-fprint、-L 这类都不在里面
const FIND: &[&str] = &[
    "-name",
    "-iname",
    "-path",
    "-ipath",
    "-type",
    "-maxdepth",
    "-mindepth",
    "-mtime",
    "-mmin",
    "-size",
    "-newer",
    "-empty",
    "-print",
    "-print0",
    "-not",
    "-and",
    "-or",
    "-o",
    "-a",
    "!",
    "-prune",
    "-depth",
    "-regex",
    "-iregex",
    "-user",
    "-group",
    "-perm",
    "-links",
];

/// 这条只读命令的参数是不是都认得
fn flags_ok(cmd: &str, args: &[&str]) -> bool {
    if cmd == "find" {
        return args.iter().all(|a| !a.starts_with('-') && *a != "!" || FIND.contains(a));
    }
    let Some((short, valued, long)) = known_flags(cmd) else { return false };
    let mut args = args;
    if cmd == "git" {
        // 子命令前面只认 -C <目录>；-c 能改配置、定义别名去执行东西
        if let ["-C", _, rest @ ..] = args {
            args = rest;
        }
        args = args.get(1..).unwrap_or_default();
    }
    let mut value_next = false;
    for a in args {
        // 带值参数的值不能像参数（git 的 `-U --output=x`：-U 的值可以省，--output 就被当成了参数）
        if std::mem::take(&mut value_next) {
            if a.starts_with('-') {
                return false;
            }
            continue;
        }
        if !a.starts_with('-') || *a == "-" || *a == "--" {
            continue;
        }
        // head -20、git log -5、git diff -U5
        let digits = |t: &str| !t.is_empty() && t.chars().all(|c| c.is_ascii_digit());
        if (matches!(cmd, "head" | "tail" | "git") && digits(&a[1..])) || (cmd == "git" && a.strip_prefix("-U").is_some_and(digits)) {
            continue;
        }
        if let Some(name) = a.strip_prefix("--") {
            if !long.contains(&format!("--{}", name.split('=').next().unwrap_or_default()).as_str()) {
                return false;
            }
            continue;
        }
        for (i, c) in a[1..].char_indices() {
            if valued.contains(c) {
                // 值贴在后面（-n20、-d,），或者是下一个词
                value_next = a[1 + i + c.len_utf8()..].is_empty();
                break;
            }
            if !short.contains(c) {
                return false;
            }
        }
    }
    true
}

/// 这个仓库自己的配置里有没有可能让只读的 git 也去执行程序的设置。解压来的、别人给的仓库可以带着这样的配置：
/// filter 的 clean、diff 驱动的 command 和 textconv、core.fsmonitor、gpg.program，还能 include 别的文件。
/// 按白名单看：只认常见的几节，core 里再排除会执行程序的几项；别的节、`config.worktree`、
/// `.git` 是个文件（工作树、子模块）、裸仓库，都当作会执行程序，去问。根本不是仓库的，git 什么也不会做
fn runs_programs(dir: &Path) -> bool {
    const SECTIONS: &[&str] =
        &["core", "remote", "branch", "user", "init", "color", "advice", "gc", "pack", "fetch", "pull", "push", "http", "submodule", "lfs"];
    const CORE_RUNS: &[&str] = &["fsmonitor", "pager", "sshcommand", "hookspath", "editor", "askpass", "gitproxy", "attributesfile"];
    let Ok(start) = dir.canonicalize() else { return true };
    // 裸仓库：目录本身有 HEAD、objects、config，git 会把它当仓库
    let bare = |d: &Path| d.join("HEAD").is_file() && d.join("objects").is_dir() && d.join("config").is_file();
    let Some(git) = start.ancestors().find_map(|d| {
        if d.join(".git").exists() {
            Some(d.join(".git"))
        } else if bare(d) {
            Some(d.to_path_buf())
        } else {
            None
        }
    }) else {
        return false;
    };
    if !git.is_dir() || git.join("config.worktree").exists() || git.file_name().is_some_and(|n| n != ".git") {
        return true;
    }
    // 读不到或含非 UTF-8 字节一律按会执行程序处理（fail-closed）
    let Ok(config) = std::fs::read_to_string(git.join("config")) else { return true };
    let config = config.to_lowercase();
    let mut section = String::new();
    let bad_entry = |sec: &str, text: &str| {
        let t = text.trim();
        !t.is_empty() && sec == "core" && CORE_RUNS.iter().any(|k| t.starts_with(k))
    };
    for raw in config.lines() {
        // 去掉未加引号的注释（简化：遇到 # 或 ; 截断；节内引号里通常不含注释符，保守起见按原串扫描节头）
        let mut line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        // Git 允许同行写 `[core] pager = ...` 或 `[core] [filter "x"] clean = ...`
        while !line.is_empty() {
            if let Some(after_open) = line.strip_prefix('[') {
                let Some((head, rest)) = after_open.split_once(']') else { return true };
                section = head.split([' ', '\t', '"', '.']).next().unwrap_or_default().to_string();
                if !SECTIONS.contains(&section.as_str()) {
                    return true;
                }
                line = rest.trim_start();
            } else {
                let (part, rest) = match line.find('[') {
                    Some(i) => (&line[..i], &line[i..]),
                    None => (line, ""),
                };
                if bad_entry(&section, part) {
                    return true;
                }
                line = rest;
            }
        }
    }
    false
}

/// 简单的文件名通配符匹配（支持 `*`、`?` 和 `[...]`），用于判断父目录里的外部符号链接是否会被该通配符命中
fn glob_match(pat: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pat.chars().collect(), name.chars().collect());
    fn m(p: &[char], n: &[char]) -> bool {
        match (p.first(), n.first()) {
            (None, None) => true,
            (Some('*'), _) => m(&p[1..], n) || (!n.is_empty() && m(p, &n[1..])),
            (Some('?'), Some(_)) => m(&p[1..], &n[1..]),
            (Some('['), Some(&nc)) => {
                // 字符类 `[...]`：只要能闭合就检查是否命中，闭合不了就保守算命中
                let Some(end) = p[1..].iter().position(|&c| c == ']') else { return true };
                let body = &p[1..1 + end];
                let neg = matches!(body.first(), Some('!' | '^'));
                let chars = if neg { &body[1..] } else { body };
                let hit = chars.contains(&nc) || chars.windows(3).any(|w| w[1] == '-' && (w[0]..=w[2]).contains(&nc));
                (hit != neg) && m(&p[2 + end..], &n[1..])
            }
            (Some(&pc), Some(&nc)) if pc == nc => m(&p[1..], &n[1..]),
            _ => false,
        }
    }
    m(&p, &n)
}

/// 这条命令是不是只读、而且只碰可以直接读的地方。是的话不用问用户。拿不准的一律去问。
// ponytail: 只看命令里写出来的路径。递归的命令（grep -r、find）会读到目录里的 .env 这类文件，
// 加上 -L 还会跟着符号链接出去。要堵就得按命令解析每个参数的含义。
pub(super) fn shell_read_only(cfg: &Config, command: &str) -> bool {
    const INFO: &[&str] = &["pwd", "date", "whoami", "uname", "which", "echo"];
    const READ: &[&str] = &["ls", "cat", "head", "tail", "wc", "grep", "rg", "find", "stat", "du", "diff", "git", "sort", "uniq", "cut", "basename", "dirname"];
    const GIT: &[&str] = &["status", "log", "diff", "show", "blame", "ls-files", "rev-parse"];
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
            if plain {
                Ok(real)
            } else {
                Err(e)
            }
        })
    };
    let segments: Vec<&[Tok]> = tokens.split(|t| matches!(t, Tok::Op(_))).collect();
    let ops: Vec<&str> = tokens.iter().filter_map(|t| if let Tok::Op(op) = t { Some(*op) } else { None }).collect();
    for (i, segment) in segments.iter().enumerate() {
        let words: Vec<(&str, bool)> =
            segment.iter().filter_map(|t| if let Tok::Word { text, glob } = t { Some((text.as_str(), *glob)) } else { None }).collect();
        let Some((&(cmd, false), args)) = words.split_first() else { return false };
        let piped_in = i > 0 && ops[i - 1] == "|";
        let next = ops.get(i).copied();
        let at = |cwd: &Path, v: &str| if v.starts_with(['/', '~']) { expand(v) } else { cwd.join(v) };
        if cmd == "cd" {
            // 后面必须是 &&：cd 没成功的话后面的命令不会在原来的目录里跑。前面也只能是开头或 &&：
            // `ls || cd 别处 && cat x` 里 ls 成功时 cd 根本不跑，cat 读的还是原来的目录
            let [(dir, false)] = args else { return false };
            if i > 0 && (ops[i - 1] != "&&" || ops[..i].contains(&"||")) {
                return false;
            }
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
            || !flags_ok(cmd, &texts)
            // uniq 的第二个参数是输出文件
            || (cmd == "uniq" && texts.iter().any(|a| !a.starts_with('-')))
        {
            return false;
        }
        if cmd == "git" {
            let sub = if let ["-C", _, sub, ..] = texts[..] { Some(sub) } else { texts.first().copied() };
            let repo = if let ["-C", dir, ..] = texts[..] { at(&cwd, dir) } else { cwd.clone() };
            if !sub.is_some_and(|s| GIT.contains(&s)) || runs_programs(&repo) {
                return false;
            }
        }
        // 递归扫描命令不能直接对着家目录 ~ 跑，否则会顺路扫进 ~/.ssh、~/.yorishiro、~/Library
        let recursive = matches!(cmd, "find" | "rg")
            || (cmd == "grep"
                && texts.iter().any(|a| *a == "--recursive" || (a.starts_with('-') && !a.starts_with("--") && (a.contains('r') || a.contains('R')))))
            || (cmd == "diff" && texts.iter().any(|a| *a == "--recursive" || (a.starts_with('-') && !a.starts_with("--") && a.contains('r'))));
        // 每个指到真实文件的参数都得在允许的目录里
        let mut paths = 0;
        for &(arg, glob) in args {
            // 只有参数（--include=*.md）的值在 = 后面；别的词里的 = 就是名字的一部分，
            // 按 = 拆开会让 `/tmp/a=b/../../etc/hosts` 只检查后半截
            let (flag, value) = match arg.split_once('=').filter(|_| arg.starts_with('-')) {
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
            // --include=*.md 这种参数里的通配符是文件名的样式，不是要读的路径
            if glob && arg.starts_with('-') {
                continue;
            }
            let wild = if glob { value.find(['*', '?', '[']) } else { None };
            // 通配符只检查它前面那一层目录，展开出来的名字不经过检查：`~/.aw[s]`、`~/Librar[y]`、`ok/lin*/key.txt` 就进去了。
            // 所以带通配符的路径里不许有点开头的一段、不许在家目录下展开、不许在通配符后面再跟子路径，
            // 且父目录里若有指向允许范围外的符号链接也一律去问
            if let Some(w) = wild {
                let dotted = value.split('/').any(|c| c.starts_with('.') && c != ".");
                if dotted || value[w..].contains('/') {
                    return false;
                }
                let (parent, pat) = match value[..w].rfind('/') {
                    Some(slash) => (at(&cwd, &value[..=slash]), &value[slash + 1..]),
                    None => (cwd.clone(), value),
                };
                if parent.canonicalize().is_ok_and(|p| p == home) {
                    return false;
                }
                let bad_link = std::fs::read_dir(&parent).ok().is_some_and(|entries| {
                    entries.flatten().any(|e| {
                        e.file_type().is_ok_and(|ft| ft.is_symlink()) && glob_match(pat, &e.file_name().to_string_lossy()) && inside(&e.path()).is_err()
                    })
                });
                if bad_link {
                    return false;
                }
            }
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
                let Ok(real) = inside(&target) else { return false };
                if recursive && real == home {
                    return false;
                }
                paths += 1;
            }
        }
        // 没给路径、也没有上一段的输出可读，读的就是当前目录（ls、grep -r）
        if !piped_in && paths == 0 {
            let Ok(real) = inside(&cwd) else { return false };
            if recursive && real == home {
                return false;
            }
        }
    }
    !segments.is_empty()
}
