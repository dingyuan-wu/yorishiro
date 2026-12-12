# 画图改造方案

2026-12-12 起草并完成实施。背景和问题复盘见 [rust-architecture.md](rust-architecture.md)「画图：确认不卡住开口、失败不自动重画、写明是谁」。

解决三件事：
1. **画图确认不卡住开口**：有后台且非 `unattended` 时，确认延迟到后台走全局卡片，编排者同主体多图合一步。
2. **后台画图失败不自动重画**：去掉 `run_job` 的 `retry`，只通知失败原因并询问是否重画。
3. **提示词写明角色名，并由代码强制带参考图**：编排者读角色名和记忆索引，输出 `her` 字段并由代码补齐 `with_me: true`。

---

## 核心链路

```mermaid
sequenceDiagram
    participant U as 用户 / App.tsx
    participant T as Tauri (lib.rs)
    participant E as Engine / Agent / Tools
    participant B as 后台 Spawner Task

    rect rgb(240, 248, 255)
    note right of U: 路径 A：正常对话画图 (!unattended && background.is_some())
    U->>T: send(text)
    T->>E: Engine::reply → agent::respond(role_name)
    E->>E: decide() 读角色名 + Pictures + 记忆索引 → {task, private, refs, her}
    E->>E: her==true 时自动给 generate_image 注入 with_me: true
    E->>E: Tools::run → card() 校验词数/prompt_zh → 跳过 ask()
    E-->>B: spawner.spawn(Job::Image { ..., confirm: Some(card) })
    E-->>U: 返回 STARTED_CONFIRM → 她立刻开口说卡片在等 → Done
    B-->>U: emit("background", state="waiting") + emit("confirm", {id, role, card})
    alt 用户点确认（可改 prompt/size/resolution）
        U->>T: resolve_confirm(id, Approve, edit)
        T-->>U: emit("confirm_resolved", id)（多窗口同步收起）
        B->>B: 应用 edit，刷新 title/detail，emit("background", state="running")
        B->>E: Engine::run_job（成图 / 失败，均不给 retry 工具）
        E->>E: db::settle_started 按原始 prompt 精确补结局
        E-->>U: emit("spoke", message)（成功附 confirmed=true 记录；失败询问是否重画）
        B-->>U: emit("background", state="done"|"failed")
    else 用户点取消 / reset_role / delete_role
        U->>T: resolve_confirm(id, Deny) 或 cancel_role(slug)
        T-->>U: emit("confirm_resolved", id)
        B->>E: db::settle_started 补 "declined by the user"
        B-->>U: emit("background", state="cancelled")（不画、不开口、不弹失败 toast）
    end
    end

    rect rgb(245, 250, 245)
    note right of U: 路径 B：主动开口顺手发图 (unattended == true)
    E->>E: Tools::run → Allow(&["generate_image"]).ask() 自动通过
    E-->>B: spawner.spawn(Job::Image { ..., confirm: None })
    B-->>U: 直接 emit("background", state="running") → run_job（不弹卡片）
    end
```

---

## 数据结构与协议变更

### Rust Core

- **`Job::Image`**（[`crates/core/src/background.rs`](../crates/core/src/background.rs)）
  ```rust
  pub enum Job {
      Image {
          prompt: String,
          prompt_zh: String,
          size: Option<String>,
          resolution: Option<String>,
          refs: Vec<String>,
          /// Some 表示后台先发卡片确认再画；None 表示免确认直接画（主动开口顺手发图）
          confirm: Option<Card>,
          /// 发起时的原始英文提示词：用户改写 prompt 后仍用于精确匹配 db::settle_started
          orig_prompt: String,
      },
      Task { task: String },
  }
  ```
  - 新增 `Job::apply_edit(&mut self, edit: Option<&Value>, default_size: &str)`，统一处理卡片编辑后的 `prompt`、`prompt_zh`（改了英文就清空）、`size`、`resolution`。
  - `Job::record` 中 `confirmed` 由写死 `false` 改为 `matches!(self, Job::Image { confirm: Some(_), .. })`。

- **`Pending`**（[`crates/core/src/tool/mod.rs`](../crates/core/src/tool/mod.rs)）
  - 增加 `roles: Mutex<HashMap<u64, String>>` 记录后台待确认卡片归属的角色。
  - 新增 `register_for(&self, role: Option<&str>) -> (u64, oneshot::Receiver<Decision>)`（原有 `register()` 内部调 `register_for(None)`）。
  - 新增 `cancel_role(&self, role: &str) -> Vec<u64>`：找出该角色所有挂起的 `id`，移除并发送 `Decision::Deny`，返回被取消的 `id` 列表供 Tauri 广播收起。
  - `resolve` / `resolve_with` 同步清理 `roles` 映射。

- **`agent::respond`**（[`crates/core/src/agent.rs`](../crates/core/src/agent.rs)）
  - 签名新增 `role_name: &str`（全仓调用点 4 处：`engine.rs` ×2、`examples/eval.rs` ×2）。
  - `Order` 结构体新增 `her: bool`。

### Tauri 事件与前端类型

- 新增全局事件（[`src-tauri/src/lib.rs`](../src-tauri/src/lib.rs)、[`src/api.ts`](../src/api.ts)）：
  - `"confirm"`：`{ id: number; role: string; card: Card }`（后台待确认卡片）
  - `"confirm_resolved"`：`number`（卡片 `id`，多窗口/清空角色时同步移除）
- `Background` / `BackgroundJob`：
  - `state` 扩展为 `"waiting" | "running" | "done" | "failed" | "cancelled"`。

---

## 逐文件修改清单

### 1. [`crates/core/src/background.rs`](../crates/core/src/background.rs)
- `Job::Image` 增加 `confirm: Option<Card>` 与 `orig_prompt: String`。
- 新增 `Job::apply_edit(&mut self, edit: Option<&Value>, default_size: &str)`（复用 `image::known_size`、`image::RESOLUTIONS`）。
- `Job::record` 的 `confirmed` 改为 `matches!(self, Job::Image { confirm: Some(_), .. })`。
- 失败通知文案补上询问是否重画：
  ```text
  The picture you started drawing earlier could not be drawn: {e}
  Tell the user briefly that it did not work and why, and ask if they want to try drawing it again.
  ```
- 同步更新模块内单测。

### 2. [`crates/core/src/db.rs`](../crates/core/src/db.rs)
- 升级 `settle_started`：
  ```rust
  pub fn settle_started(&self, thread: i64, tool: &str, match_prompt: Option<&str>, outcome: &str) -> Result<()>
  ```
  1. 查询该 `thread` 下 `t.name = ?2`、`(t.result LIKE 'Started in the background%' OR t.result LIKE 'Sent to the user for confirmation%')` 且 `t.result NOT LIKE '%[Finished later:%'` 的候选 `(t.id, t.args)`，按 `t.id DESC` 排。
  2. 提供 `match_prompt` 时，在 Rust 中解析每条 `args` 的 JSON，优先匹配 `args["prompt"] == match_prompt`（规避 JSON 转义失配）；找不到时回退最新一条。
  3. 对命中的 `id` 执行 `UPDATE tool_call SET result = result || ?2 WHERE id = ?1`。

### 3. [`crates/core/src/tool/drawing.rs`](../crates/core/src/tool/drawing.rs) & [`crates/core/src/tool/mod.rs`](../crates/core/src/tool/mod.rs)
- **`drawing.rs`**：
  - 新增常量 `STARTED_CONFIRM`：
    ```rust
    pub(super) const STARTED_CONFIRM: &str = "Sent to the user for confirmation; it will be drawn in the background once they confirm. \
        It is NOT drawn yet, so do not describe a result. Answer the user naturally in your own voice, mentioning that the confirmation card is waiting for them.";
    ```
  - `generate_image` 接收 `confirm: Option<Card>`、`orig_prompt: String`：有 `self.background` 时 `spawn` 对应 `Job::Image`，`confirm.is_some()` 返回 `STARTED_CONFIRM`，否则返回 `STARTED`。
- **`tool/mod.rs`**：
  - `let deferred_image = name == "generate_image" && self.background.is_some() && !self.unattended;`
  - 需确认分支中：始终先调用 `self.card(name, &args, risk)?` 保留词数和 `prompt_zh` 校验；`deferred_image` 为真时跳过 `approver.ask(card)` 并暂存 `deferred_card = Some(card)`；为假时照常 `ask`（`unattended` 下的定时任务仍被 `Allow(&[])` 拒绝，主动发图仍被 `Allow(&["generate_image"])` 自动通过）。
  - `"generate_image"` 执行分支：
    - `deferred_card` 为 `Some(card)`：直接以原始参数 + `Some(card)` 调 `self.generate_image(...)`，返回 `out`（`out.confirmed = false`）。
    - 否则：读 `approver.edited()` 应用修改后以 `confirm: None` 调 `self.generate_image(...)`，`out.confirmed = !self.unattended`。
  - 扩展 `Pending` 实现 `register_for` 与 `cancel_role`。

### 4. [`crates/core/src/tool/specs.rs`](../crates/core/src/tool/specs.rs)
- 修改 `generate_image` 的 `prompt` 说明（原句会诱导办事模型删掉角色名改写为 `"the character in the reference image"`）：
  - 改为：`With reference pictures, still name the character clearly at the start (if the task names them) and say how to use the reference pictures instead of repeating conflicting facial/body details.`

### 5. [`crates/core/src/agent.rs`](../crates/core/src/agent.rs)
- **`DECIDE_PROMPT`**：
  - 删掉「对失败通知换个写法再试」那句。
  - JSON 格式更新为 `{"task": "...", "private": true|false, "her": true|false, "refs": [message numbers]}`。
  - 补充规则：
    - `her`：图里含角色本人时为 `true`，否则 `false`。
    - 图里有她时，任务开头先写明她的名字，并遵守记忆索引中关于画图的规则。
    - 多张图且主体一致（都含她或都不含她）时写进同一个任务（注明几张及每张区别），不拆成几步；既有她又有不含她的图时分开派。
- 新增 `memory_index(persona: &[ChatMessage]) -> String`，从第 2 条 system 消息中提取记忆索引行。
- `decide(...)` 传入 `role_name: &str`，在 user 消息前拼上 `Character name`、`Pictures` 外貌小节、以及非空时的 `Memory index`；解析 `her`。
- 新增内部 `Exec` 包装器 `ForceWithMe(&mut exec, order.her)`：当 `order.her` 为真且工具为 `"generate_image"` 时，解析 JSON 参数并注入 `"with_me": true` 后转发底层 `exec`（同步联动 `cards.rs` 显示参考图张数与 `drawing.rs` 加载 `own_refs`，仍保持 `use_attached` 优先）。

### 6. [`crates/core/src/life.rs`](../crates/core/src/life.rs)
- `digest_prompt` 的 Memory rules 补一条：更新已有记忆文件时，若其 `description` 写着具体规则（如画图提示词规则），保留该规则，不要改写成笼统简介。

### 7. [`crates/core/src/engine.rs`](../crates/core/src/engine.rs) & [`crates/core/examples/eval.rs`](../crates/core/examples/eval.rs)
- `engine.rs` 两处与 `eval.rs` 两处调用 `agent::respond` 均补传 `&persona.role.name`。
- `Engine::run_job`：
  - 删除 `retry` 逻辑，`self.speak(...)` 固定传 `None`（不给工具）。
  - `settle_started` 传入 `Job::Image.orig_prompt` 精确匹配。
- 新增 `Engine::settle_declined(&self, slug: &str, job: &Job)`：用户拒绝后台确认卡片时向 `db::settle_started` 补写 `"declined by the user"`。

### 8. [`src-tauri/src/lib.rs`](../src-tauri/src/lib.rs)
- 新增 `ConfirmEvent { id: u64, role: String, card: Card }`。
- `resolve_confirm` 接收 `handle: AppHandle`，处理后广播 `handle.emit("confirm_resolved", id)`。
- `reset_role`、`delete_role` 成功后对 `app.pending.cancel_role(&slug)` 返回的每个 `id` 广播 `confirm_resolved`。
- `Spawner::spawn`：
  1. 若 `job` 含 `confirm: Some(card)`：
     - `pending.register_for(Some(&role))` 获取 `(cid, rx)`；
     - emit `"background"`（`state: "waiting"`）+ emit `"confirm"`（`ConfirmEvent`）；
     - 等待 `rx.await`：若为 `Deny`，调用 `app.settle_declined(&role, &job)`，emit `"background"`（`state: "cancelled"`），直接返回；
     - 若为 `Approve`，取 `pending.take_edit(cid)`，调用 `job.apply_edit(...)` 更新参数。
  2. emit `"background"`（`state: "running"`，此时 `title`/`detail` 已为改后参数）→ 调用 `run_job` → emit `"done"` 或 `"failed"`。

### 9. [`src/api.ts`](../src/api.ts) & [`src/App.tsx`](../src/App.tsx)
- **`src/api.ts`**：
  - `BackgroundJob.state` 扩展 `"waiting" | "running" | "done" | "failed" | "cancelled"`。
  - 新增 `onConfirm` 与 `onConfirmResolved` 事件监听。
- **`src/App.tsx`**：
  - `confirms` 条目增加 `role?: string; bg?: boolean`。
  - 订阅 `onConfirm`（非当前角色时 `flash` 提醒）和 `onConfirmResolved`（按 `id` 移除）。
  - `send` 的 `finally` 改为 `setConfirms((l) => l.filter((c) => c.bg))`。
  - 拆出 `visibleConfirms = confirms.filter((c) => !c.decision && (c.bg ? c.role === slug : live))` 与 `blockingConfirm = confirms.some((c) => !c.decision && !c.bg)`；打字气泡和工具进度只看 `!blockingConfirm`。
  - `onBackground`：`waiting` / `running` 留在 `jobs`（切到 `running` 时更新内容并重置 `since`）；`cancelled` 移除且不弹 `flash`。
  - 横幅文案：`waiting` 显示「等你确认」，`running` 显示「正在画 / 正在办」并计时。

---

## 测试与验证计划

### 调整现有单测
- [`crates/core/src/tool/tests.rs`](../crates/core/src/tool/tests.rs)（`slow_tools_are_handed_to_the_background`）：
  - 有后台且非 `unattended` 时，验证词数/`prompt_zh` 仍当场拦截；通过后直接 `spawn` 含 `confirm: Some(card)` 的 `Job::Image`、`out.confirmed == false`、返回文案含等待确认。
  - 补测 `unattended` 路径：`NoApprover` 拒绝，`Approve` 后 `confirm: None` 直接 `spawn`。
- [`crates/core/src/agent.rs`](../crates/core/src/agent.rs)：各 `respond` 单测补传角色名 `"2B"`。

### 新增单测
1. **`background.rs`**：`Job::apply_edit` 改 `prompt` 后清空 `prompt_zh`、保留 `orig_prompt`、更新 `size`/`resolution`。
2. **`agent.rs`**：
   - `decide` 收到角色名和记忆索引；
   - `her: true` 时联调真实 `Tools` + 临时 `roles/2b/refs/`，断言 `Job::Image.refs` 带上参考图；`her: false` 时不注入。
3. **`db.rs`**：`settle_started` 匹配新待确认前缀；同条消息下两张不同 `prompt` 的图按乱序分别 settle `done` 与 `declined`，验证互不串位。
4. **`tool/mod.rs`**：`Pending::cancel_role("2b")` 只取消 `2b` 的挂起卡片，不影响其他角色。

### 构建检查
- `cargo test --workspace`
- `cargo check --manifest-path src-tauri/Cargo.toml`
- 前端 `npm run build`

---

## 已确认决策（2026-12-12）

1. **未点卡片时的展示**：后台画图卡片按角色固定留在对话流底部，未点前继续发消息也一直可见（直到确认或取消）。
2. **规则留存双保险**：代码同时支持「记忆索引 + `life::digest` 保护规则类 `description`」，同时将 2B 的 `image-prompts` 规则同步补进 `~/.yorishiro/roles/2b/` 人设的 `Pictures` 小节。
