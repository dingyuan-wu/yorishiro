# Yorishiro 全项目 Code Review 报告（2026-12-12）

**审查日期**：2026-12-12  
**修复进度**：**P0（S1–S6）、P1（C1–C7）、P2（F1–F5 及前端中危 17–22）与大部分后端中危已修复并通过验证**（`cargo test -p yorishiro-core` 115/115、`cargo check --workspace --examples --tests`、`python3 mflux-server/test_server.py`、`pnpm build:frontend` 全部通过）。剩余架构卫生项列入 P3 后续迭代。  
**审查范围**：全仓库约 14,372 行源码（`crates/core`、`src-tauri`、`src`、`mflux-server`）。已排除 [rust-architecture.md](rust-architecture.md) 明确标注「不做」的项，以及 [drawing-plan.md](drawing-plan.md) 已规划待做的三项画图改造。上一轮审查见 [code-review.md](code-review.md)。

**整体评价**：架构分层清晰（`crates/core` 与 Tauri 解耦、`context::assemble` 保持纯函数），前几轮已补齐沙箱、SSRF、污点跟踪和大部分路径校验。本轮深入审查发现的主要问题集中在四个方面：**① 沙箱/污点/外部进程边界的深层绕过**、**② 核心运行时的并发锁与时序竞态**、**③ 编排者/流式解析/生图服务的可靠性缺陷**、**④ 前端竞态、Blob 泄漏与高频整树重渲染**。

---

## 一、高危问题（安全边界）

### S1. `osascript` 系统通知缺少 `--` 参数分隔符，可致选项/脚本注入与僵尸进程泄漏 ✅ 已修复
- **位置**：[`src-tauri/src/lib.rs:482-485`](../src-tauri/src/lib.rs#L482-L485)
- **根因**：`Command::new("/usr/bin/osascript").args(script).arg(body).arg(title).spawn()` 在 `-e` 选项与位置参数之间缺少 `"--"`。`osascript` 用 `getopt` 解析参数，而 `body` 来自模型回复、定时任务或外部日历事件标题。同时 `.spawn()` 丢弃 `Child` 未 `wait()`，每次通知都泄漏僵尸进程。
- **后果**：`body` 以 `- `（Markdown 列表）开头时通知静默失败；以 `-e...` 开头时会被当作额外 AppleScript 语句送入编译执行；以 `-i` 开头且未关闭 stdin 会挂起进程。
- **修复**：在 `.args(script)` 后显式加 `.arg("--")`、过滤控制字符、置 `Stdio::null()`，并改用 `tokio::process::Command` 异步回收（或迁移至 `tauri-plugin-notification`）。

### S2. `sandbox-exec` 沙箱使用 `(allow default)` 黑名单，未限制 Mach IPC / `job-creation` 与敏感文件读 ✅ 已修复
- **位置**：[`crates/core/src/tool/shell.rs:19-35`](../crates/core/src/tool/shell.rs#L19-L35)
- **根因**：仅拒了 `network*`、`lsopen`、`appleevent-send`、`user-preference-write` 和 `file-write*`，放行了 `mach-lookup`、`job-creation`、`file-read*` 及 `/private/tmp` 写权限。
- **后果**：免确认的沙箱命令（如放手目录内命令）可通过 `launchctl` 借沙箱外的 `launchd` 启动无沙箱进程绕过联网与写限制；可通过 `pbcopy`/`pbpaste`、`security` 碰剪贴板/钥匙串；可直接读取 `~/.yorishiro/config.yaml`（含明文 API Key）与 `~/.ssh/id_rsa` 并回传给云端 worker 模型。
- **修复**：补充 `(deny job-creation)`、`(deny mach-register)`、`(deny distributed-notification-post)` 并收紧 `mach-lookup`；显式 `(deny file-read* ...)` 屏蔽 `~/.ssh`、`~/.aws`、`~/.gnupg`、`~/.yorishiro`、`~/Library/Keychains`；只读命令改用独立临时目录而非全局 `/private/tmp`。

### S3. `shell_read_only` 静态校验存在四处绕过 ✅ 已修复
- **位置**：[`crates/core/src/tool/shell.rs:45-51`](../crates/core/src/tool/shell.rs#L45-L51)、[`L86`](../crates/core/src/tool/shell.rs#L86)、[`L246-L271`](../crates/core/src/tool/shell.rs#L246-L271)、[`L285-L292`](../crates/core/src/tool/shell.rs#L285-L292)、[`L355-L385`](../crates/core/src/tool/shell.rs#L355-L385)
- **根因**：
  1. **家目录 `~` 递归读敏感目录**：`~` 满足 `inside(&home)`，导致 `grep -r --include=config.yaml "" ~` 或省略路径（默认 `cwd=~`）免确认直读 `~/.ssh`、`~/.yorishiro`、`~/Library`。
  2. **通配符符号链接穿越**：通配符仅校验父目录，允许 `cat ok/lin*/key.txt` 沿符号链接读出允许目录外文件。
  3. **前置字符串替换造成词法偏差**：`shell_tokens` 先 `.replace("2>/dev/null", "").replace("2>&1", "")`，但执行原串：`echo hi a2>&1out` 或 `echo hi 2>2>/dev/null&1` 可绕过重定向与后台 `&` 拦截。
  4. **`git` 配置检查失败开放 + 未禁 `~/.zshenv`**：`.git/config` 含非 UTF-8 字节时 `read_to_string().unwrap_or_default()` 判安全，同行 `[core] [filter "x"] clean = ...` 绕过按行解析；`/bin/zsh -c` 缺 `-f`。
- **修复**：禁止递归命令以 `~` 为目标；在 tokenizer 中仅忽略引号外独立词元 `2>/dev/null`/`2>&1`；含通配符路径展开校验或拒绝中间符号链接；`runs_programs` 改为 fail-closed 且支持同行语法；沙箱 `zsh` 加 `-f`。

### S4. 污点跟踪与 Prompt Injection 防护存在多处绕过 ✅ 已修复
- **位置**：[`crates/core/src/tool/mod.rs:238-246`](../crates/core/src/tool/mod.rs#L238-L246)、[`L362-L366`](../crates/core/src/tool/mod.rs#L362-L366)、[`L471-L475`](../crates/core/src/tool/mod.rs#L471-L475)、[`L534-L558`](../crates/core/src/tool/mod.rs#L534-L558)、[`L646-L653`](../crates/core/src/tool/mod.rs#L646-L653)、[`crates/core/src/life.rs:158-171`](../crates/core/src/life.rs#L158-L171)
- **根因**：
  1. **`delegate` 漏传 `read_local` 且反写 `seen_urls`**：子代理可读本地文件，但主流程只把它记为 `read_web` 且把其报告中的 URL 加进 `seen_urls` 白名单，间接注入可借子代理把本地敏感数据拼入 URL 后由主代理免确认外发。
  2. **`open` 前导空格与 `#fragment` 绕过**：`tool/mod.rs:536` 判断 `is_url` 未 `.trim()`（执行前会 `.trim()`），前导空格绕过污点升级；`seen()` 剥掉 `#fragment`，允许经浏览器 `location.hash` 外泄隐私。
  3. **`run_mcp` 忽略 `read_web`**：读完恶意网页后仍可直接调只读或 `auto_approve` 的 MCP 工具外发数据。
  4. **放手目录、`auto_approve` 与 `plan` 未随 `read_web` 升级**：恶意网页可借 Prompt Injection 直接改写放手目录源码/钩子，或往每轮必注入的 `plan` 写入持久指令。
  5. **`life::digest` 信任飞书/日历/文件/命令输出**：`life.rs:158` 只排除了网页/搜索/MCP/帮手，却把飞书消息、日历邀请等不可信外部文本作为 `[tool ...]` 事实自动写入长期记忆与 `chronicle`。
- **修复**：`delegate` 同步传播 `read_local`（且读过本地文件时其 URL 不进 `seen_urls`）；`open` 先 `.trim()` 且检查 `seen` 时保留 fragment；`read_web` 为真时升级 `run_mcp`、`plan`、放手目录写/命令及所有 `auto_approve`；`life.rs:158` 剔除外部来源的工具输出。

### S5. 云端生图存在任意文件外发（`req.refs`）与下载 URL SSRF / OOM ✅ 已修复
- **位置**：[`src-tauri/src/lib.rs:601-605`](../src-tauri/src/lib.rs#L601-L605)、[`crates/core/src/image/apimart.rs:44-48`](../crates/core/src/image/apimart.rs#L44-L48)、[`L119-L125`](../crates/core/src/image/apimart.rs#L119-L125)
- **根因**：
  1. Tauri `generate_image` 命令直接接受前端任意 `req.refs` 路径，`apimart::data_uri` 无白名单/大小/图片魔数校验直接 `std::fs::read` 并 base64 发往 `api_url`。
  2. `apimart::generate` 下载远端返回的图片 URL 时，未走 `tool/web.rs::check_public`（允许私网/回环地址和自动 10 跳重定向），且 `.bytes().await?` 无字节上限。
- **修复**：限制 `req.refs` 最多 4 张且 `canonicalize()` 必须落在 `images/` 或 `roles/*/refs/` 内、校验图片魔数与 10 MB 上限；下载结果 URL 复用公网与逐跳重定向校验、流式限长（如 50 MB）并校验 PNG/JPEG/RIFF+WEBP 魔数。

### S6. `mflux-server` 无 `Content-Length` 校验、无 `Host`/`Content-Type` 防护，暴露零预检 CSRF 与 DNS Rebinding ✅ 已修复
- **位置**：[`mflux-server/server.py:110-112`](../mflux-server/server.py#L110-L112)、[`L236-L246`](../mflux-server/server.py#L236-L246)、[`L281`](../mflux-server/server.py#L281)
- **根因**：`Content-Length` 可为负（`rfile.read(-1)` 挂死）或超大（直接 OOM）；不检 `Content-Type: application/json` 与 `Host`/`Origin`，恶意网页可用 `text/plain` 发起零预检跨站 POST 静默占满本机 GPU 写盘，或通过 DNS Rebinding 配合无白名单的 `reference_images` 探测/间接读取本机图片。
- **修复**：限制 `0 <= Content-Length <= 1 MB`；校验 `Host` 为 `127.0.0.1:{port}`/`localhost:{port}`、要求 `Content-Type: application/json` 并拒绝跨站 `Origin`（或由主进程注入随机 Bearer Token）；`reference_images` 限制在 `YORISHIRO_HOME/{images,roles}` 内。

---

## 二、高危问题（核心引擎、并发与数据可靠性）

### C1. `Engine::running` TOCTOU 竞态与非唯一 `key` 误删守卫 + `AfterReply` 过期快照复活已删数据 ✅ 已修复
- **位置**：[`crates/core/src/engine.rs:153-160`](../crates/core/src/engine.rs#L153-L160)、[`L204-L212`](../crates/core/src/engine.rs#L204-L212)、[`L422-L425`](../crates/core/src/engine.rs#L422-L425)、[`L472-L486`](../crates/core/src/engine.rs#L472-L486)、[`L497-L506`](../crates/core/src/engine.rs#L497-L506)、[`L561-L566`](../crates/core/src/engine.rs#L561-L566)、[`L877-L915`](../crates/core/src/engine.rs#L877-L915)
- **根因**：
  1. `busy(&slug)` 与 `hold(&slug, key)` 分两次加锁，`AfterReply`/`compact`/`tend` 可并发进入同一角色的 `life::digest`；`reset_role` 根本不 `hold` 就删库删目录。
  2. 多个并发任务共用固定 key `tend:{slug}` / `speak:{slug}`，`Running::drop` 按 `key` `retain` 会一次性把仍在运行的同 key 守卫也清掉。
  3. `AfterReply` 在回复前就克隆了旧 `stretch`，若回复刚完用户就执行 `reset_role`（或已被其他整理处理），异步 `AfterReply::run` 仍会拿旧快照把已清空对话复活回 `memory/`、`chronicle/`、`summary` 并倒退 `digest.upto`。
- **修复**：给每次 `hold` 分配唯一递增 `u64` id，按 id `Drop`；新增原子 `try_hold_exclusive` 供 `AfterReply`/`compact`/`tend`/`reset_role` 使用；`AfterReply` 拿到排他守卫后再查库算 `stretch`；`set_digested` 用 `max(upto, ?2)`。

### C2. `agent::decide` 截断 `load_tools` 描述，编排者看不到所有按需加载工具组 ✅ 已修复
- **位置**：[`crates/core/src/agent.rs:155`](../crates/core/src/agent.rs#L155)、[`L274-L281`](../crates/core/src/agent.rs#L274-L281)、[`crates/core/src/tool/mod.rs:308-313`](../crates/core/src/tool/mod.rs#L308-L313)
- **根因**：`decide()` 对每个工具描述取 `split(". ").next()`，在第一个句号处直接切掉了 `load_tools` 里的 `Groups — files: ...; web: ...; shell: ...; calendar: ...; feishu: ...; tasks: ...; mcp: ...`。新会话或闲聊超 6 轮后，编排者完全不知道应用能读写文件、搜网页、看日历/飞书、执行命令或调用 MCP。
- **修复**：`decide()` 对 `load_tools` 保留完整描述（或直接传完整可用分组摘要），且第 2/3 步刷新 `exec.tools()`。

### C3. `llm::stream_pieces` 无读超时 + `run_job(Job::Task)` 持 `Engine::turn` 无超时可致全局永久死锁 ✅ 已修复
- **位置**：[`crates/core/src/llm.rs:95-100`](../crates/core/src/llm.rs#L95-L100)、[`L186-L206`](../crates/core/src/llm.rs#L186-L206)、[`crates/core/src/engine.rs:630-635`](../crates/core/src/engine.rs#L630-L635)、[`crates/core/src/subagent.rs:24-31`](../crates/core/src/subagent.rs#L24-L31)
- **根因**：`llm::request` 只有 `connect_timeout(10s)` 无 `read_timeout`；`run_job(Job::Task)` 在本地模式下持有全局 `Engine::turn` 调用 `subagent::run` 且外层无 `timeout`、内层硬编码永不触发的 `&Cancel::default()`。连接半开/推理假死会永久锁死全应用所有对话、提醒和整理。
- **修复**：为 `reqwest::Client` 配 `read_timeout`（如 180–300s）；`run_job` 对 `subagent::run` 加 `tokio::time::timeout` 并透传取消信号；`check(resp?)` 纳入 `select(..., cancel)` 并限制错误体大小。

### C4. `run_job` 调 `settle_started` 早于 `reply()` 落库，且 `Engine::speak` 出错时丢失成品图与报告 ✅ 已修复
- **位置**：[`crates/core/src/engine.rs:576-596`](../crates/core/src/engine.rs#L576-L596)、[`L644-L656`](../crates/core/src/engine.rs#L644-L656)、[`L682-L717`](../crates/core/src/engine.rs#L682-L717)
- **根因**：
  1. `run_job` 未拿 `self.turn` 就调 `settle_started`，若后台任务/生图（尤其快速报错或云端 worker）在 `reply()` 落库前完成，命中 0 行，随后 `reply()` 写入的新记录永久卡在「后台进行中」。
  2. `speak()` 在 `agent::respond` 报错/超时（或主模型不支持看图导致 `notice.images` 报 400）时直接 `?` 返回，跳过了 `fallback` 落库与 `Event::Spoke`，已扣费的成品图片沦为孤儿文件，子代理报告直接丢失。
- **修复**：将 `settle_started` 移到 `speak()` 获取 `self.turn` 后、`prepare()` 之前；`speak()` 有 `records` 或 `fallback` 时，LLM 失败应先去图重试或降级用 `fallback` 照常落库并推送 `Spoke`。

### C5. `agent::respond` 取消丢前序记录，且外部 worker 中途报错导致本机重跑有副作用工具 ✅ 已修复
- **位置**：[`crates/core/src/agent.rs:156-158`](../crates/core/src/agent.rs#L156-L158)、[`L167-L172`](../crates/core/src/agent.rs#L167-L172)、[`L199`](../crates/core/src/agent.rs#L199)、[`L442`](../crates/core/src/agent.rs#L442)
- **根因**：`decide` 后取消返回 `Default` 清空前序 `calls`/`steps`；外部 worker 第 1 步执行了有副作用工具、第 2 步模型报错返回 `Err` 时，不仅丢弃已执行记录，`168` 行还会用原始 `brief` 回退到本机**重跑一遍**，导致重复写文件/加定时任务。
- **修复**：取消路径保留已累积 `calls`/`steps`；通过外部 `&mut Vec<ToolRecord>` 收集调用记录，仅当确实未执行过任何工具时才允许回退本机重跑。

### C6. SQLite 缺 WAL / `busy_timeout` / `foreign_keys` 及多步写事务 ✅ 已修复
- **位置**：[`crates/core/src/db.rs:109-123`](../crates/core/src/db.rs#L109-L123)、[`L138-L143`](../crates/core/src/db.rs#L138-L143)、[`crates/core/src/engine.rs:590-604`](../crates/core/src/engine.rs#L590-L604)
- **根因**：未设 `journal_mode=WAL`、`busy_timeout`、`foreign_keys=ON`；迁移未检查降级（`done > MIGRATIONS.len()`）；`clear`、`add_tool_calls`、`rename_image` 与单轮消息 5+ 条写操作均无事务包装。
- **修复**：初始化时启用 `WAL`、`synchronous=NORMAL`、`busy_timeout=5000`、`foreign_keys=ON`；迁移改用 `IMMEDIATE` 事务并校验版本上限；多步写操作封装进显式事务。

### C7. `ImageServer::start()` 并发竞态、`stop()` 漏杀 Python 子进程且存在 PID 复用误杀；`data_overview` 循环符号链接致主线程栈溢出 ✅ 已修复
- **位置**：[`crates/core/src/image/mod.rs:239-339`](../crates/core/src/image/mod.rs#L239-L339)、[`L368-L376`](../crates/core/src/image/mod.rs#L368-L376)、[`src-tauri/src/lib.rs:284-289`](../src-tauri/src/lib.rs#L284-L289)
- **根因**：
  1. `start()` 无互斥锁保护，并发调用会拉起两个 `mflux-server` 留孤儿进程；`stop()` 用 `alive(pid)` 只看组长 `uv` 存活，一旦 `uv` 先退而 `python` 仍在推理就会跳过 `SIGKILL`；回收线程结束不清理 `self.pid`，且 `stop()` 不复验 `is_server_process` 也不防 `pid <= 0`，长时间运行 PID 复用可能误杀无关进程组。
  2. `lib.rs:284` `usage()` 同步在主线程递归遍历目录且跟随符号链接，遇循环符号链接直接 Stack Overflow 崩溃。
- **修复**：串行化 `ImageServer` 生命周期；`alive` 守卫 `pid > 0` 并用 `kill(-pid, 0)` 检查整个进程组；回收线程自动清 `pid` 并记退出码；`stop()` 前收紧并复验 `is_server_process`；`usage()` 用 `file_type()` 跳过符号链接并改 `async + spawn_blocking`。

---

## 三、高危问题（前端正确性、内存泄漏与性能）

### F1. 队列连发时未等待 `api.history` 导致下一条乐观消息被旧快照冲掉 ✅ 已修复
- **位置**：[`src/App.tsx:448-469`](../src/App.tsx#L448-L469)、[`L511-L522`](../src/App.tsx#L511-L522)
- **根因**：`run()` 的 `finally` 异步发起 `api.history(target)` 未 `await` 就 `setStreaming(null)` 释放 `busy`，队列 `useEffect` 立刻启动下一轮并插入乐观用户消息，随后旧 `api.history` 返回将其覆盖清空。
- **修复**：引入自增 `historySeqRef` 守卫所有 `setMessages`（启动新 `run` 或收到 `onSpoke` 时递增使旧请求失效），或在 `finally` 中 `await api.history` 后再释放 `busy`。

### F2. `useImage` 缺取消守卫致 Blob URL 永久泄漏 + 折叠模式下仍全量 IPC 预加载 ✅ 已修复
- **位置**：[`src/Library.tsx:5-15`](../src/Library.tsx#L5-L15)、[`src/App.tsx:1039-1066`](../src/App.tsx#L1039-L1066)
- **根因**：`useImage` 异步创建 `URL.createObjectURL` 前无 `active` 检查，卸载或切图后永久泄漏二进制内存（`StrictMode` 下必现）；`ToolImage` 在 `<Fold>` 折叠关闭时仍无条件拉取全部历史原图，且聊天/资料库/放大层无缓存共享。
- **修复**：为 `useImage` 加 `active` 守卫与带引用计数的模块级缓存（按后缀设正确 MIME）；把 `Fold` 提至 `useImage` 外层，折叠时不发 IPC；消息流和资料库增加 `IntersectionObserver` 懒加载。

### F3. `Rich.tsx` 解析缺陷：流式吃字、普通括号误变灰、小数/日期变列表、`旁白：` 切碎代码块 ✅ 已修复
- **位置**：[`src/Rich.tsx:16-28`](../src/Rich.tsx#L16-L28)、[`L51-L65`](../src/Rich.tsx#L51-L65)、[`L93`](../src/Rich.tsx#L93)
- **根因**：
  1. `inline()` 未校验 `i % 2 === 1` 且未检尾标记：流式未闭合的 `**重要内容` / `` `foo `` 会吃掉末尾 1–2 字；普通注释如 `（含鞋跟）` 误染 `.thought`；`$...$` 排在 `` `...` `` 前会把 `` `$HOME` 与 `$PATH` `` 错切为公式。
  2. `/^\s*\d+[.)、]\s*/` 把行首 `3.14` / `2026.12.12` 吞掉前缀变成 `<ol><li>14...</li></ol>`。
  3. `splitNarration` 在切围栏代码块前执行，代码/示例里的 `旁白：` 会腰斩 ```` ``` ```` 代码块。
- **修复**：`inline()` 仅处理奇数匹配段并将反引号规则提前；有序列表英文 `.` / `)` 后要求至少 1 个空白；`splitNarration` 跟踪并跳过围栏代码块。

### F4. 图片粘贴缺体积校验与 `onerror` 致发送死锁；发送失败丢失用户草稿与图片 ✅ 已修复
- **位置**：[`src/App.tsx:399-445`](../src/App.tsx#L399-L445)、[`L507-L513`](../src/App.tsx#L507-L513)
- **根因**：`FileReader` 无 `onerror`/`onabort`，读图失败后空 `src` 占位永久卡死发送；未前置校验 10 MB 限制；`send()` 重置 `pasteNo = 0` 会让慢图回填撞号串入新图；入队即清 `draft`/`pasted`，发送失败后用户输入永久丢失。
- **修复**：前置校验 10 MB；补 `onerror`/`onabort` 清理占位；粘贴内部 `id` 全局递增不复位；发送失败且草稿为空时恢复文本/图片。

### F5. 前端高频重渲染：顶层每秒 `setTick` + 每次渲染重绑全局监听 + 全树零 `React.memo` ✅ 已修复
- **位置**：[`src/App.tsx:116`](../src/App.tsx#L116)、[`L198-L204`](../src/App.tsx#L198-L204)、[`L304-L308`](../src/App.tsx#L304-L308)、[`L343-L373`](../src/App.tsx#L343-L373)、[`src/RoleEditor.tsx:292`](../src/RoleEditor.tsx#L292)
- **根因**：后台任务运行时顶层 `App` 每秒 `setTick`；无依赖 `useEffect` 在每次按键/流式 token/tick 时重绑 3 个全局事件；`pointermove` 同步调 `getBoundingClientRect()`；隐藏挂载的 `Settings`/`RoleEditor` 与所有历史消息的 KaTeX 渲染全部跟着重跑。
- **修复**：计时下沉到叶组件 `<Elapsed />`；拆分并用 ref/rAF 稳定全局事件与视线计算；消息项、`Rich`、`Settings`、`RoleEditor` 检查结果加 `React.memo` / `useMemo`。

---

## 四、中危问题汇总（按模块）

### 核心运行时与 LLM
1. **`llm.rs` SSE 解析缺陷**（[`llm.rs:46-85`](../crates/core/src/llm.rs#L46-L85)、[`L196-L206`](../crates/core/src/llm.rs#L196-L206)）：异常 `tool_calls[].index` 可致 `index + 1` 溢出 panic/OOM；缺失 `index` 拼坏多工具调用；吞掉 SSE 流内 `{"error": ...}`；EOF 后二次 poll 非 `FusedStream`。
2. **`LOCAL_BUSY` 释放过早**（[`llm.rs:178-184`](../crates/core/src/llm.rs#L178-L184)）：在 `req.send().await` 前就 `drop` 锁，挡不住本地 LLM 推理中途被后台生图抢占统一内存。建议改为 `RwLock`（LLM 推理全程读锁、生图写锁）。
3. **`agent::shrink` 与 `context::with_tools` 上下文估算/截断缺陷**（[`agent.rs:360-373`](../crates/core/src/agent.rs#L360-L373)、[`context.rs:135-183`](../crates/core/src/context.rs#L135-L183)）：`shrink` 混算 token 与字节且用更长 `ELIDED` 替换短结果导致反向膨胀；`with_tools` 未截断历史 `t.args`（写完大文档后连续 4 轮整篇重发）；`window_start` 对全量而非仅最近 `TOOL_REPLIES=4` 条计工具成本。
4. **`agent::transcript` 漏传当前时间与用户附图标记**（[`agent.rs:271-321`](../crates/core/src/agent.rs#L271-L321)）：无任务清单时编排者不知今天日期，且看不到 `m.images`，影响日期任务与参考图任务。
5. **`Engine::reply` 在 `turn` 锁内等 `mcp::catalog` 无法取消**（[`engine.rs:538-559`](../crates/core/src/engine.rs#L538-L559)）：失效 MCP 服务可卡死全局 `turn` 达 120s/个，且结束后未复检 `cancel` 仍落库用户消息。
6. **`Config` 按 `(model, base_url)` 反查错乱**（[`config.rs:233-251`](../crates/core/src/config.rs#L233-L251)、[`engine.rs:104-106`](../crates/core/src/engine.rs#L104-L106)、[`L544`](../crates/core/src/engine.rs#L544)、[`subagent.rs:25`](../crates/core/src/subagent.rs#L25)）：同端点配多个模型名时 `thinking` 开关、`model_name`、`worker()` 错位；同步 `delegate` 继承本轮思考开关。
7. **`context::fit_budget` 覆盖低预算 + `compact` 越界整理**（[`context.rs:158-160`](../crates/core/src/context.rs#L158-L160)、[`engine.rs:414-449`](../crates/core/src/engine.rs#L414-L449)）：`budget < 1000` 时 `fit_budget` 强制拉到 `1000`；`compact` 未按 `in_context` 算留存且 `stretch` 未截断到 `target`，会把保留的同日最新消息提前写进永久 `chronicle`。

### 工具、外部集成与持久化
8. **`mcp.rs` `HashMap` 随机缓存键与安全/超时问题**（[`mcp.rs:37-40`](../crates/core/src/mcp.rs#L37-L40)、[`L105-L179`](../crates/core/src/mcp.rs#L105-L179)、[`L228-L258`](../crates/core/src/mcp.rs#L228-L258)）：含 ≥2 个 `headers`/`env` 时随机序列化顺序令缓存反复失效并泄漏静态 `CACHE`（改 `BTreeMap`）；HTTP 重定向可能泄露自定义认证头；报错漏 `without_url()`；响应体无上限；`stdio` 缺独立进程组清理孙进程。
9. **`calendar_helper` 编译竞态 + 脆弱文本协议**（[`tool/desktop.rs:37-88`](../crates/core/src/tool/desktop.rs#L37-L88)、[`helpers/calendar.swift:50-86`](../crates/core/helpers/calendar.swift#L50-L86)）：并发编译覆写同一产物，中途超时留损坏二进制致永久失败；`desktop::calendar` 不看退出码仅认 `"ERR "` 前缀，且日程标题含换行/` | ` 可注入伪造日程提醒（改 JSON 输出 + 非零退出码 + 原子编译）。
10. **多处持久化缺原子写与并发锁**（[`config.rs:292-319`](../crates/core/src/config.rs#L292-L319)、[`schedule.rs:32-38`](../crates/core/src/schedule.rs#L32-L38)、[`life.rs:50-55`](../crates/core/src/life.rs#L50-L55)、[`L304-L333`](../crates/core/src/life.rs#L304-L333)、[`chronicle.rs:94-98`](../crates/core/src/chronicle.rs#L94-L98)、[`role.rs:235`](../crates/core/src/role.rs#L235)）：固定临时文件 `config.yaml.tmp`/`.{name}.tmp` 并发踩踏且首次建 `config.yaml` 未设 `0600`；`life::plan_day` 跨 LLM 写回覆盖并发修改的 `state.json`；`schedule::take_due` 忽略保存失败会每 20s 无限触发。
11. **`schedule.rs` 跨角色越权取消与时间计算 Bug**（[`schedule.rs:50-85`](../crates/core/src/schedule.rs#L50-L85)、[`L138-L148`](../crates/core/src/schedule.rs#L138-L148)）：`cancel` 不校验 `role` 且报错泄露全角色日程；`spoken()` 算分钟漏加 `offset(ts)` 在半小时时区错 30/45 分；`parse_local` 未回验日期允许 `2026-02-31` 静默顺延。
12. **`files.rs` 写 TOCTOU 与 FIFO 阻塞 + `web.rs` IPv6 SSRF 补洞**（[`tool/files.rs:81-116`](../crates/core/src/tool/files.rs#L81-L116)、[`tool/web.rs:12-46`](../crates/core/src/tool/web.rs#L12-L46)、[`L125`](../crates/core/src/tool/web.rs#L125)）：`write_file` 需用同目录 `create_new` 临时文件 + 原子 `rename` 杜绝符号链接 TOCTOU；`read_file` 需 `is_file()` 防 FIFO 永久阻塞 Tokio 线程；`web.rs` 补全 `::/96`、`64:ff9b:1::/48`、`::ffff:0:0:0/96` 等 IPv6 保留段，`resolve_to_addrs` 支持双栈回退，`web_search` 125 行补 `without_url()`。
13. **`run_shell` 孙进程残留与输出无上限 OOM**（[`tool/shell.rs:53-65`](../crates/core/src/tool/shell.rs#L53-L65)）：加 `process_group(0)` 整组强杀 + 管道增量限长读取。

### 生图服务与 Tauri 桥接
14. **`mflux-server` 模型管理、输入校验与文件碰撞缺陷**（[`mflux-server/server.py:82-118`](../mflux-server/server.py#L82-L118)、[`L148-L212`](../mflux-server/server.py#L148-L212)、[`L281-L286`](../mflux-server/server.py#L281-L286)）：`_load` 先卸载再查目录；`_last_used` 加载后异常不更新；`_idle_watch` 无 `try/except` 异常即死；`bool` 绕过 `int`、`seed` 无上限；同名文件碰撞时 `mflux` 自动改存 `_1.png` 但返回旧路径导致 `move_into` 搬错图；无请求超时与 `SIGTERM` 清理。
15. **`image::generate` 路径校验与 `apimart` 轮询缺陷**（[`image/mod.rs:360-407`](../crates/core/src/image/mod.rs#L360-L407)、[`image/apimart.rs:85-117`](../crates/core/src/image/apimart.rs#L85-L117)）：`image::generate` 未校验 `role`，`move_into` 盲信服务端返回 `img.path`；`apimart` 轮询对永久性 400/402/403/404 不早停白等 8 分钟，且未校验 `task_id` 字符集。
16. **Tauri 同步命令阻塞主线程、权限与清理缺陷**（[`src-tauri/src/lib.rs:125-180`](../src-tauri/src/lib.rs#L125-L180)、[`L213-L278`](../src-tauri/src/lib.rs#L213-L278)、[`L433-L437`](../src-tauri/src/lib.rs#L433-L437)、[`L596-L599`](../src-tauri/src/lib.rs#L596-L599)、[`L703-L737`](../src-tauri/src/lib.rs#L703-L737)、[`tauri.conf.json:24-38`](../src-tauri/tauri.conf.json#L24-L38)）：
    - `image_stop` 最多阻塞 UI 主线程 3s，`tool_image` 缺 `is_file()` 与体积上限；
    - `open_library_item` 未先 `canonicalize()` 查扩展名可被符号链接绕过 `-R` 防护，且 `open` 缺 `--` 和子进程回收；
    - `history` 未校验 `role` 隐式 `INSERT` 污染 `thread` 表；`slug()` 与 `role::role_dir()` 规则不一致；
    - `Pending` 取消时泄漏 `waiting`/`edits`；后台 `tick`/`tidy` 无退出协同，`Spawner::spawn` 吞掉 `Err(e)` 且 panic 时横幅永久卡住；
    - `tauri.conf.json` CSP 引入外部 `fonts.googleapis.com`（高权限 WebView 加载无 SRI 远程 CSS，建议本地打包字体）。

### 前端状态、样式与边界
17. **`useAvatars` / `useSprites` 过早 revoke 破图与开关设置重复重载**（[`src/avatars.ts:5-27`](../src/avatars.ts#L5-L27)、[`src/App.tsx:168-181`](../src/App.tsx#L168-L181)、[`L1082-L1122`](../src/App.tsx#L1082-L1122)）：应在新图就绪后 revoke 旧批，且用 `roleAssetVersion` 替代 `settings` 布尔依赖并改为并发读。
18. **跨角色切换竞态与残留**（[`src/App.tsx:240-250`](../src/App.tsx#L240-L250)、[`L310-L312`](../src/App.tsx#L310-L312)、[`L639-L651`](../src/App.tsx#L639-L651)、[`src/Library.tsx:64-66`](../src/Library.tsx#L64-L66)）：`onCompact` 未验 `slugRef` 覆写目标角色侧栏；`history`/`plan`/`Library` 缺少 `active` 卸载取消标记，A→B→A 往返竞态或切角色瞬间误删旧角色数据。
19. **`Settings.tsx` 与 `RoleEditor.tsx` 表单失步与异步竞态**（[`src/Settings.tsx:200-325`](../src/Settings.tsx#L200-L325)、[`L415-L677`](../src/Settings.tsx#L415-L677)、[`L744-L969`](../src/Settings.tsx#L744-L969)、[`src/RoleEditor.tsx:76-167`](../src/RoleEditor.tsx#L76-L167)）：
    - `ModelPane` 缺 `open` 依赖致删除/保存后 `draft` 永久失步、「添加模型」按钮消失；
    - 常驻 `hidden={!open}` 导致 5 个 `defaultValue` 输入框和 `budget` 过时、按 `Esc` 丢改动，`DataPane`/`MePane`/`McpPane` 重开设置不刷新；
    - `RoleDetail` 的 `disabled={busy && isCurrent}` 判错角色、`reset` 后顶部计数不刷新；`ImagePane` `setInterval` 堆积请求且不清除旧 `error`；`RoleEditor` `draw`/`openRole`/`save` 缺请求序号与防重入锁。
20. **Tauri 事件清理窗口、未清理定时器与 `onSpoke` 跨角色漏通知**（[`src/App.tsx:151`](../src/App.tsx#L151)、[`L286-L322`](../src/App.tsx#L286-L322)、[`src/RoleEditor.tsx:19-33`](../src/RoleEditor.tsx#L19-L33)）：`listen()` 回调加 `active` 标记；`useArmed` 与 `timers` 补卸载清理；`onSpoke` 非当前角色标 `unread` + 刷 `previews`，全部 `spoke` 刷 `libVersion`。
21. **CSS 语法错误与选择器 Bug**（[`src/styles.css:412`](../src/styles.css#L412)、[`L513`](../src/styles.css#L513)、[`L560`](../src/styles.css#L560)）：`font: 13px inherit;` 与 `font: 13px/1.6 inherit;` 为无效简写被丢弃；`.msg.out + .unlike` 在含工具调用时失效隐藏「撤销」按钮（应改为 `~`）；多处聚焦/悬停红值未跟随 `--red`。
22. **前端空值与大图崩溃点**（[`src/RoleEditor.tsx:124`](../src/RoleEditor.tsx#L124)、[`L291`](../src/RoleEditor.tsx#L291)、[`L507`](../src/RoleEditor.tsx#L507)、[`src/App.tsx:737`](../src/App.tsx#L737)、[`L969`](../src/App.tsx#L969)）：空角色目录/空 `usage.parts` 抛 `TypeError`；上传超大立绘经 `Array.from(png)` JSON 化易 OOM（应前置校验 10 MB）；同消息重复粘贴相同图致 React duplicate key。

---

## 五、低危问题精选

- **后端边界**：`chronicle.rs` `list()` 未校验 `.md` 且 3 位序号字典序排错；`life.rs` `past_days` 匹配过宽、`apply_digest` 允许 `99-99` 且 `tend` 统计 `users` 漏滤 `in_context`；`memory::split` 不兼容 CRLF 且 `\n---` 误匹配 `----`；`skill::read` 无大小上限；`library::migrate_images` DB 报错会误挪全库图片；`role::delete_to` 不检 `busy` 且跨分区失败；`agent::flatten_tools` 在空/重复 `tool_call_id` 时结果互相覆盖；`proactive` 删角后白耗当日问候/提醒配额；`local` LLM/生图请求未配 `.no_proxy()`；`apimart` 返回 JPEG/WebP 时前端硬编码 `image/png`；`capabilities/default.json` 权限过宽（`core:default`）。
- **前端细节**：CapsLock 下快捷键失效；设置弹窗打开时未屏蔽底层 `⌘K`/`⌘L`/`⌘\`/`⌘N` 且缺少 Focus Trap；`RoleEditor` 下拉键盘导航未 `scrollIntoView` 且 Enter 漏检输入法选字（`isComposing`/`keyCode === 229`）；多开窗口覆盖主窗口 `yori.role`；`styles.css` 存在大量原型遗留重复与死规则。

---

## 六、高价值性能与架构优化项

1. **统一复用 `reqwest::Client`（远端 + 本地 `.no_proxy()`）**：消除 [`llm.rs:95`](../crates/core/src/llm.rs#L95)、[`image/mod.rs:343`](../crates/core/src/image/mod.rs#L343)、[`apimart.rs:86`](../crates/core/src/image/apimart.rs#L86)、[`web.rs:62`](../crates/core/src/tool/web.rs#L62)、[`mcp.rs:113`](../crates/core/src/mcp.rs#L113) 每请求重建 TLS 与连接池的开销。
2. **优化 SQLite 查询与减锁**：[`db.rs:179`](../crates/core/src/db.rs#L179) `history()` 改 `O(M × T)` 线性拼接为二分/Map；新增轻量查询替代 `tend`（每 20s 全角色拉全史）、`suggest`、`compact` 的全量扫库；把 `save_upload`（最大 40 MB 解码写盘）和 `prepare` 磁盘读移出 `db.lock()`，且只读查询不顺带写 `MEMORY.md`。
3. **公共原子写与进程回收工具**：在 `core` 层封装 `atomic_write` 与带 `process_group(0)` 的子进程托管，统一消灭 10+ 处非原子覆写与僵尸/孤儿进程。
4. **减少冗余 IO 与模型输入**：`Tools::definitions()` 复用同一次 `offered()` 减半磁盘扫描；`mflux-server` 直接读取已落盘 PNG 做 base64 避免重复编码；`judge` / `suggest` 截断超长单条消息；清理 `agent::run` 中已永久不可达的 `claims_action` 死代码。
5. **前端大文件拆分**：
   - 拆 [`src/App.tsx`](../src/App.tsx)（1,197 行）→ `useChatTurn`、`useTauriEvents`、`useImage`、`MessageList`、`Composer`、`PortraitStage`、`BackgroundJobs`；
   - 拆 [`src/Settings.tsx`](../src/Settings.tsx)（1,066 行）→ `src/settings/{ModelPane,ImagePane,McpPane,MePane,DataPane}.tsx` + 公共控件；
   - 清理并拆分 [`src/styles.css`](../src/styles.css)（758 行），用后端元数据替代前后端双写的生图模型/尺寸常量。

---

## 七、建议修复优先级（分批落地）

| 批次 | 状态 | 重点 | 收益 |
|---|---|---|---|
| **P0（安全止血）** | ✅ 已完成 | `osascript` 加 `--` 与进程回收；`sandbox-exec` 补 `job-creation`/敏感路径读拒；`shell_read_only` 堵 4 处绕过；污点传播加固；`apimart` `refs` 白名单与下载 SSRF；`mflux-server` `Content-Length`/`Host` 校验；`usage()` 防符号链接栈溢出 | 堵住所有可利用的命令/脚本注入、沙箱逃逸、SSRF 与崩溃漏洞 |
| **P1（稳定性核心）** | ✅ 已完成 | `agent::decide` 不截断 `load_tools`；`Engine::running` 原子化 + 唯一 id + `AfterReply` 重查库；`llm` 读超时 + `subagent` 超时；`run_job` `settle_started` 移至拿 `turn` 后 + `speak` 失败保底落库；SQLite 开 WAL/`busy_timeout`/事务；`mcp.rs` 改 `BTreeMap` 缓存键；`ImageServer` 并发与进程组强杀；`schedule` 越权与时区修复 | 解决日常高频遇到的话术/工具失灵、死锁、丢图与数据竞态 |
| **P2（前端体验）** | ✅ 已完成 | 修 `App.tsx` 队列吞消息、粘贴图报错/丢草稿；修 `Rich.tsx` 吃字/小数变列表/代码块被旁白切碎；修 `useImage` Blob 泄漏、折叠预加载与懒加载；下沉 `<Elapsed />` 与 `React.memo`/rAF 消除高频整树重渲染；修 `Settings`/`RoleEditor`/`avatars` 失步与竞态；修 `styles.css` 失效字体、撤销按钮隐身与动态强调色 | 明显提升聊天流畅度、内存占用与渲染准确度 |
| **P3（架构与卫生）** | ⏳ 待后续 | `atomic_write` 统一封装；`reqwest::Client` 复用；`LOCAL_BUSY` 改 `RwLock`；`files.rs` 原子写/`is_file()`；`calendar.swift` 改 JSON；`Config` 按名称查找；`context::with_tools` 历史参数截断；`App.tsx`/`Settings.tsx` 拆分与本地字体打包 | 降低长期维护成本与偶发边角故障 |
