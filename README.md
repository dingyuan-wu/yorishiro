# Yorishiro

依り代（よりしろ）：神灵降临时依附的载体。这里是一个住着不同角色的本地个人助手——应用是载体，角色是住进来的人。

**怎么读**：yo-ri-shi-ro，四个音节，每个一样长，没有重音。中文近似“哟-哩-西-洛”。`ri` 的 r 是轻轻弹一下舌，介于 l 和 r 之间；`shi` 接近“西”，不是“史”。

macOS 桌面应用，Tauri 2 + Rust 内核 + React 前端，数据都留在本机。

## 现状

- 以角色为中心：每个角色一条永久的主线对话，没有会话列表
- 流式回复，对话存 SQLite，原始消息永久保留
- 上下文拼装是纯函数：人设 + 平台规则固定在最前，历史原文按 token 预算从新往旧截取
- 接任何 OpenAI 兼容接口（Ollama / LiteLLM / OpenAI …）
- 本地生图：应用把 `mflux-server` 作为后台进程管理，侧栏底部看状态、启动/停止、试画；退出应用时自动停掉

还没做：角色在对话中自己调用生图（需要模型工具调用）、快捷面板与全局快捷键、记忆、滚动摘要、出戏反馈与底线判定。

## 运行

需要 Rust、Node 20+、pnpm，以及 [Tauri 2 的系统依赖](https://tauri.app/start/prerequisites/)。

```bash
pnpm install
pnpm tauri dev
```

首次启动会在 `~/.yorishiro/` 生成 `config.toml` 和一个默认角色。先把模型填上，在应用的设置里填或者直接改文件都行：

```toml
default_model = "local"      # 默认的主模型，对话时可以在顶栏临时换
history_budget = 24000       # 历史原文的 token 上限，越小越不容易漂

[[models]]                   # 可以配多个；顶层的键要写在它前面
name     = "local"           # 自己起的名字
base_url = "http://localhost:11434/v1"
model    = "你的模型名"
api_key  = ""

[[models]]
name     = "deepseek"
base_url = "https://api.deepseek.com/v1"
model    = "deepseek-chat"
api_key  = "sk-..."

[agent]
model        = "deepseek"    # 可选：办事（调用工具）单独用哪个模型
allowed_dirs = ["~/Documents/notes"]   # 角色能读的目录，不写就不能读文件
```

模型还可以带一项 `extra`，里面的参数会原样并进请求。各家服务不一样的开关放这里，比如本地的思考型模型默认会先推理再回复，很慢，可以关掉：

```toml
extra = { chat_template_kwargs = { enable_thinking = false } }
```

旧版把唯一的模型直接写在顶层（`base_url` / `model` / `api_key`），仍然能读，在设置里保存一次后会转成上面的格式。

配置每次发消息时重新读取，改完不用重启。数据目录可用环境变量 `YORISHIRO_HOME` 覆盖。

### 生图（可选）

先按 [mflux-server/README.md](mflux-server/README.md) 准备好模型。默认配置就能用：应用会用 `uv` 拉起仓库里的 `mflux-server`（端口 8188），日志在数据目录的 `logs/mflux-server.log`。需要改的话在 `config.toml` 里加：

```toml
[image]
url       = "http://127.0.0.1:8188"
command   = ["/opt/homebrew/bin/uv", "run", "--project", "<仓库>/mflux-server", "<仓库>/mflux-server/server.py", "--port", "8188"]
autostart = true   # 生图时服务没在跑就自动拉起
```

- 应用拉起的进程记在数据目录的 `mflux-server.pid`，应用崩溃或 `tauri dev` 重启后能认回来继续管理。
- 服务若已由别处拉起（如 launchd），侧栏显示「外部运行」，只用不停。`command = []` 表示应用从不拉起服务。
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
  config.rs      数据目录与 config.toml
  role.rs        读取角色目录
  db.rs          SQLite：thread / message，带迁移
  context.rs     上下文拼装（纯函数）
  llm.rs         流式调用模型
  image.rs       生图服务的拉起 / 停止 / 状态 / 生图
src-tauri/       Tauri 外壳，只做转发
src/             React 前端
mflux-server/    本地图像生成服务（Python + mflux），兼容 OpenAI 图像接口，见其 README
```

```bash
cargo test --workspace   # 内核测试
cargo test -p yorishiro-core -- --ignored   # 真实拉起 mflux-server 走一遍生命周期（需要模型，约 10 秒）
```
