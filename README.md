# Yorishiro

依り代（よりしろ）：神灵降临时依附的载体。这里是一个住着不同角色的本地个人助手——应用是载体，角色是住进来的人。

**怎么读**：yo-ri-shi-ro，四个音节，每个一样长，没有重音。中文近似“哟-哩-西-洛”。`ri` 的 r 是轻轻弹一下舌，介于 l 和 r 之间；`shi` 接近“西”，不是“史”。

macOS 桌面应用，Tauri 2 + Rust 内核 + React 前端，数据都留在本机。

## 现状

- **以角色为中心**：每个角色一条永久的主线对话，没有会话列表。角色是数据目录里的一个文件夹，可以在应用里直接编辑。
- **保持人格**：人设和平台规则固定在上下文最前；对话变长后定期提醒说话方式；哪句不像她，可以手动标出来，那句不再发给模型。
- **能办事**：角色可以读写指定目录里的文件、联网搜索、抓网页、打开网址和应用、执行命令（默认关闭）、用本地模型画图。有后果的操作先弹确认卡片，卡片内容取自真实参数。
- **做得完多步的事**：她会列任务清单、做完一步勾一步；知道自己上一轮查到了什么，说“继续”能接着做。要读好几个网页或文件的事她会派给一个只读的帮手（子代理）；画图和派出去的事在后台做，做完她再来告诉你，期间可以照常聊。
- **能管时间**：跟她说“明早九点提醒我……”，到点她会主动开口并发系统通知；她能看和加系统的日历、提醒事项；配了飞书命令行工具还能看飞书的会话和消息（只读）。
- **有记忆**：关于你的事存成 `~/.yorishiro/memory/<角色>/` 里的 md 文件，每个角色各有各的。记什么、什么时候翻出来看，由角色自己决定；文件你可以直接改。旧对话挤出窗口时另有一份自动更新的摘要。
- **有技能**：写给角色的做事说明，放在 `~/.yorishiro/skills/<名字>/SKILL.md`，格式和 Claude 的 skill 一样。她觉得用得上时自己打开；对话里以 `/名字` 开头是指定用它。自带一份角色还原的技能（[skills/](skills/)）。
- **能看图**：在输入框里粘贴图片（截图、复制的图），随下一句话一起发给她。需要模型支持图片输入。
- **资料库**：每个角色的对话里画的图、她写了存下来的文档、看过的网页，汇总在右侧栏的“资料库”一页里（⌘L），可以搜索、按类型筛选，点一下打开，也能跳回产出它的那条回复。
- **能接外部的工具服务（MCP）**：在设置的“外部工具”里添加，或者在配置里加一段 `[[mcp]]`，那个服务的工具她就能用，不用改程序。每个服务可以单独开关。
- **多个模型**：任何 OpenAI 兼容接口（oMLX / Ollama / LM Studio / DeepSeek …），可以配多个，对话时随时切换；办事可以单独指定一个模型。
- **都在本机**：对话存 SQLite，原始消息永久保留。会发到外面的只有三样：发给模型的内容（模型配在别处时）、她抓的网页地址、搜索词（发给 Exa，可以在配置里关掉）。

还没做：快捷面板与全局快捷键、应用关着时也能触发的定时任务。

进度和设计见 [docs/](docs/)：[界面](docs/ui-design.md)、[内核](docs/rust-architecture.md)、[工具调用的计划](docs/agent-plan.md)和[任务](docs/agent-tasks.md)、[角色待办](docs/roles-todo.md)、[代码与架构审查](docs/code-review.md)。

## 运行

需要 Rust、Node 20+、pnpm，以及 [Tauri 2 的系统依赖](https://tauri.app/start/prerequisites/)。

```bash
make dev       # 开发：改前端即时生效，改 Rust 自动重编重启
make install   # 打包成 .app 并装到 /Applications，替换旧版本
make build     # 只打包，产物在 target/release/bundle/macos/
make test      # 内核测试 + 前端类型检查
```

开发版和装好的版本用的是同一个数据目录。想分开就给开发版另指一个：`YORISHIRO_HOME=~/.yorishiro-dev make dev`。

首次启动会在 `~/.yorishiro/` 生成 `config.yaml` 和一个默认角色。先把模型填上，在应用的设置里填或者直接改文件都行：

```yaml
default_model: local        # 默认的主模型，对话时可以在顶栏临时换
history_budget: 24000       # 历史原文的 token 上限，越小越不容易漂
context_limit: 64000        # 一次发给模型的全部内容的上限，按模型能装下多少来设

models:                     # 可以配多个，每个以「- name:」开头
  - name: local             # 自己起的名字
    base_url: http://localhost:11434/v1
    model: 你的模型名
    api_key: ""
  - name: deepseek
    base_url: https://api.deepseek.com/v1
    model: deepseek-chat
    api_key: sk-...

agent:
  model: deepseek           # 可选：办事（调用工具）单独用哪个模型
  allowed_dirs:             # 角色能读写的目录，不写就不能读写文件
    - ~/Documents/notes
  search_url: https://mcp.exa.ai/mcp   # 搜索服务，默认就是它；设成 "" 关掉搜索
  search_key: ""            # 可选：Exa 的 key。不填用公开接口，用多了会被限流
  calendar: true            # 看和加系统的日历、提醒事项，默认开；第一次用时系统会弹授权框
  feishu_cli: /完整路径/lark-cli   # 可选：填了才有飞书的工具（只读）。要写完整路径
```

用缩进表示层级，缩进用空格。密钥、以及 `no`、`on`、`1.10` 这类容易被当成别的类型的值，加上引号。

本地的思考型模型可以给它加一行 `thinking: true`（设置里也有开关）：对话里选中它时，模型下拉旁边会多一个“思考”开关，不用为此配两个模型。

接外部的工具服务（MCP），可以在设置的“外部工具”里加，也可以写在文件里。每个服务 `url` 和 `command` 二选一：

```yaml
mcp:
  - name: exa                       # 自己起的名字：小写字母、数字、连字符
    url: https://mcp.exa.ai/mcp     # HTTP 的服务
    # headers:                      # 需要密钥时
    #   Authorization: Bearer xxx
    # tools: [web_search_exa]       # 只接这几个工具，不写就全接（一个服务最多 30 个）
  - name: files
    command: [npx, -y, "@modelcontextprotocol/server-filesystem", /某个目录]   # 在本机启动的服务
```

模型还可以带一项 `extra`，里面的参数会原样并进请求。各家服务不一样的开关放这里：

```yaml
    extra:
      chat_template_kwargs:
        enable_thinking: false
```

配置每次发消息时重新读取，改完不用重启。在设置里保存会重写这个文件，手写的注释不会保留。数据目录可用环境变量 `YORISHIRO_HOME` 覆盖。

早先的版本用的是 `config.toml`。升级后第一次启动会自动转成 `config.yaml`，旧文件改名成 `config.toml.bak` 留着。

### 生图（可选）

本机模型和 APIMart 云端可以同时配好，`image.model`（设置 → 生图 → 默认模型）决定画图时用哪个：

| 默认模型 | 走哪里 |
|---|---|
| `z-image-turbo` / `flux3-klein` / `qwen-image-edit` | 本机 `mflux-server` |
| `gemini-nano-banana-2.1-ext` / `gpt-image-2-ext` / `seedream-5-5` | APIMart 云端，都能用参考图 |

```yaml
image:
  model: flux3-klein        # 默认模型
  size: 832x1216            # 默认规格，确认卡片上可临时换
  resolution: 2K            # 清晰度 1K/2K/4K，只对云端模型生效
  # 本机服务
  url: http://127.0.0.1:8188
  command: [/opt/homebrew/bin/uv, run, --project, <仓库>/mflux-server, <仓库>/mflux-server/server.py, --port, "8188"]
  autostart: true           # 用本机模型时服务没在跑就自动拉起
  # APIMart 云端
  api_key: sk-...           # 在 https://apimart.ai/keys 创建
  api_url: https://api.apimart.ai/v1
```

**本机**：先按 [mflux-server/README.md](mflux-server/README.md) 准备好模型。默认配置就能用：应用会用 `uv` 拉起仓库里的 `mflux-server`（端口 8188），日志在数据目录的 `logs/mflux-server.log`。

**APIMart 云端**：
- 填好 `api_key` 就能用，不需要本机服务。异步提交后轮询，画好的图下载到数据目录的 `images/<角色>/`。
- 按张计费，各模型的价格写在设置页默认模型的说明里，以 APIMart 实际扣费为准。
- 提示词、用户发的图和角色参考图（`refs/`）会发给 APIMart 和模型厂商。
- Key 只存在本机的 `config.yaml`。Key 不对会提示 401，余额不足提示 402。

- 应用拉起的进程记在数据目录的 `mflux-server.pid`，应用崩溃或 `tauri dev` 重启后能认回来继续管理。
- 服务若已由别处拉起（如 launchd），侧栏显示「外部运行」，只用不停。`command: []` 表示应用从不拉起服务。
- 前端调用：`api.generateImage(prompt, size?, seed?)`，返回本地路径、seed 和 PNG 的 base64。

## 角色

一个角色就是 `roles/<slug>/` 下的两个文件，用编辑器直接改：

```
roles/rem/
├── role.json    # { "name": "雷姆", "description": "..." }
└── prompt.md    # 人设
```

平台规则（如实承认是 AI、真实后果优先于人设、角色的恶意不作用于真实用户）由代码统一拼在每个角色的 prompt 后面，不需要在 `prompt.md` 里写。

## 结构

```
crates/core/     内核，不依赖界面框架，可单独测试
  config.rs      数据目录与 config.yaml
  role.rs        读取角色目录
  db.rs          SQLite：thread / message，带迁移
  context.rs     上下文拼装（纯函数）
  llm.rs         流式调用模型
  mcp.rs         MCP 客户端：接外部的工具服务
  image.rs       生图服务的拉起 / 停止 / 状态 / 生图
  agent.rs       工具循环
  subagent.rs    子代理：另起一轮工具循环做一件交出来的事
  background.rs  后台任务的调度
  tool.rs        工具表、确认
  judge.rs       底线判定和情绪
  memory.rs      长期记忆（md 文件）、对话摘要
  skill.rs       技能
skills/          随应用带的技能，第一次启动时放进数据目录
src-tauri/       Tauri 外壳，只做转发
src/             React 前端
mflux-server/    本地图像生成服务（Python + mflux），兼容 OpenAI 图像接口，见其 README
```

```bash
cargo test --workspace   # 内核测试
cargo test -p yorishiro-core -- --ignored   # 真实拉起 mflux-server 走一遍生命周期（需要模型，约 10 秒）
```
