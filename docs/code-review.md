# 代码与架构审查

2026-12-10。针对当时仓库里的内核和界面层，不是某一笔改动的 diff。后续 2026-12-12 全项目审查见 [code-review-2026-12-12.md](code-review-2026-12-12.md)。

分层本身是对的：界面不该懂业务，`context::assemble` 仍然是纯函数，工具的确认策略有测试兜着。要处理的是下面三件事。

## 完全放手的目录，放行的不是「在这个目录里」

`agent.trusted_dirs` 在 `crates/core/src/config.rs` 里的说明是：在这个目录里读写文件、执行命令都不再问。写文件确实按路径判断，落在目录里才跳过确认（`crates/core/src/tool/files.rs` 的 `trusted`）。命令不是。

`shell_in_trusted`（`crates/core/src/tool/shell.rs`）只看命令是不是以 `cd <这个目录> &&` 开头。后面整段不再解析，`tool/mod.rs` 里据此把风险当成只读，确认直接跳过。所以下面两条都会直接执行：

```
cd ~/notes && rm -rf ~
cd ~/notes && curl … | sh
```

函数上方的注释写了这一点：只看命令从哪个目录起跑，不管后面碰了哪里。测试只保证分号写法（`cd dir; rm`）和不以 `cd` 开头的 `rm` 仍会问，没有挡住 `&&` 后面跑出目录的命令。

要和「在这个目录里」一致：`cd` 进完全放手的目录之后，其余部分仍走 `shell_read_only` 那套词法分析；分析不了、或参数落到目录外，就继续弹确认。真要整段不问，配置说明得改成「以 `cd 该目录 &&` 开头的命令整段不再询问」。

## 转发层和工具表都已经装不下

`docs/rust-architecture.md` 写的是 `src-tauri` 只转发，逻辑全在 `crates/core`。现在 `src-tauri/src/lib.rs` 有一千二百行左右，一轮对话的 `prepare`、办事模型转述的 `speak`、压缩、后台任务都写在这里，内核测不到。

`crates/core/src/tool/mod.rs` 有一千五百行左右：工具清单、确认卡片、执行分发、生图、日历、计划全在一个 `match` 里。`files.rs`、`shell.rs`、`web.rs`、`desktop.rs`、`feishu.rs` 已经拆出去了，分发和卡片还留在原处。

把一轮对话（拼上下文、跑 `agent::respond`、落库、判定）收成 `core` 里的一个函数，Tauri 只负责 Channel 和确认卡片的往返。每加一个工具，只改该工具自己的模块，`mod.rs` 只留一张表。

`docs/rust-architecture.md` 还写着「现在没有任何工具」，目录一览里也没有 `life.rs`、`suggest.rs`。这份文档现在会把人带偏，需要按现状改一版。

## 其余

只读命令的放行是刻意收窄的：`shell_tokens` 解析不了的写法一律去问。`grep -r`、`find -L` 可能读到允许目录里的密钥，或顺着符号链接出去。`shell.rs` 里的注释已经写了，要堵就得按每个参数的含义再解析一层。

MCP 工具是否免确认，信的是服务自己报的 `readOnlyHint`（`crates/core/src/mcp.rs`）。一个本机 `command` 服务只要把工具标成只读，调用就不会弹卡片。

工具结果不进历史（`crates/core/src/agent.rs` 开头的说明）。角色自己用 `skill` 打开的技能只在当轮有效；多轮任务要用 `/名字` 指定。这是设计，不是漏写。

密钥仍是明文写在 `config.yaml`。`rust-architecture.md` 的「不做」里写了不做钥匙串。

`context::assemble` 没有碰 IO，测试可以不准备文件。用户档案的读写（`user_profile`、`save_user_profile`）也放在 `context.rs` 里，这个模块不再是纯的，拼装函数本身还是。
