//! 对话存储。原始消息永久保存；摘要、记忆等以后都是它的视图。

use crate::Result;
use rusqlite::{params, Connection};
use serde::Serialize;
use std::path::Path;

/// 按顺序执行的迁移，`PRAGMA user_version` 记录做到第几条。只追加，不改已有的。
const MIGRATIONS: &[&str] = &["
CREATE TABLE thread(
  id         INTEGER PRIMARY KEY,
  role       TEXT    NOT NULL,
  kind       TEXT    NOT NULL DEFAULT 'main',
  archived   INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL DEFAULT (unixepoch())
);
-- 每个角色只有一条主线
CREATE UNIQUE INDEX thread_main ON thread(role) WHERE kind = 'main';
CREATE TABLE message(
  id         INTEGER PRIMARY KEY,
  thread_id  INTEGER NOT NULL REFERENCES thread(id),
  sender     TEXT    NOT NULL CHECK (sender IN ('user', 'assistant')),
  content    TEXT    NOT NULL,
  -- 0 = 不再进入上下文（比如出戏的回复），但记录保留
  in_context INTEGER NOT NULL DEFAULT 1,
  created_at INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE INDEX message_thread ON message(thread_id, id);
", "
-- 一条回复在生成过程中调用过的工具。只给人看和排查用，不再发给模型
CREATE TABLE tool_call(
  id         INTEGER PRIMARY KEY,
  message_id INTEGER NOT NULL REFERENCES message(id),
  name       TEXT    NOT NULL,
  args       TEXT    NOT NULL,
  result     TEXT    NOT NULL,
  status     TEXT    NOT NULL CHECK (status IN ('ok', 'error', 'cancelled')),
  -- 工具产出的图片的路径
  image      TEXT,
  created_at INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE INDEX tool_call_message ON tool_call(message_id, id);
", "
-- 每条对话线一份滚动摘要：upto 及之前的消息已经概括进 content
CREATE TABLE summary(
  thread_id  INTEGER PRIMARY KEY REFERENCES thread(id),
  upto       INTEGER NOT NULL,
  content    TEXT    NOT NULL,
  updated_at INTEGER NOT NULL DEFAULT (unixepoch())
);
", "
-- 用户随消息发来的图片：本机路径，一行一个
ALTER TABLE message ADD COLUMN images TEXT NOT NULL DEFAULT '';
", "
-- 这条回复的思考过程。只给人看，不发给模型
ALTER TABLE message ADD COLUMN thinking TEXT NOT NULL DEFAULT '';
", "
-- 这次调用执行前问过用户、用户点了确认
ALTER TABLE tool_call ADD COLUMN confirmed INTEGER NOT NULL DEFAULT 0;
", "
-- 说这条回复的模型（配置里的名字）。用户的消息和加这一列之前的回复为空
ALTER TABLE message ADD COLUMN model TEXT NOT NULL DEFAULT '';
", "
-- 整理进长期记忆整理到了哪条消息（见 life::digest）
CREATE TABLE digest(
  thread_id INTEGER PRIMARY KEY REFERENCES thread(id),
  upto      INTEGER NOT NULL
);
", "
-- 这条回复背后编排者派了哪几步活、给了谁、结果如何。只给人看，不发给模型
ALTER TABLE message ADD COLUMN steps TEXT NOT NULL DEFAULT '';
", "
-- 消息所属通道：role（跟当前角色对话） / narrator（@旁白 通道，默认 in_context=0 对角色无感）
ALTER TABLE message ADD COLUMN channel TEXT NOT NULL DEFAULT 'role' CHECK (channel IN ('role', 'narrator'));
"];

/// 一次工具调用的记录
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolRecord {
    pub name: String,
    pub args: String,
    pub result: String,
    /// ok / error / cancelled
    pub status: String,
    pub image: Option<String>,
    /// 执行前问过用户，用户点了确认
    pub confirmed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Message {
    pub id: i64,
    pub sender: String,
    pub content: String,
    pub in_context: bool,
    pub created_at: i64,
    /// 这条回复调用过的工具，按先后顺序
    pub tools: Vec<ToolRecord>,
    /// 用户随这条消息发来的图片的路径
    pub images: Vec<String>,
    /// 这条回复的思考过程。只给人看，不发给模型
    pub thinking: String,
    /// 说这条回复的模型（配置里的名字），没记的为空
    pub model: String,
    /// 编排过程（`agent::Outcome::steps`）。只给人看，不发给模型
    pub steps: String,
    /// 消息所属通道：`role`（正常对话）或 `narrator`（@旁白，角色默认无感）
    pub channel: String,
}

pub struct Db(Connection);

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        // 文件库启用 WAL 和忙等待，避免外部只读查询或并发切换立刻 SQLITE_BUSY
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 5000;")?;
        Self::init(conn)
    }

    pub fn memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        let done: usize = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if done > MIGRATIONS.len() {
            return Err(crate::Error::Msg(format!("数据库版本（{done}）高于当前程序支持的版本（{}），请升级应用", MIGRATIONS.len())));
        }
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(done) {
            conn.execute_batch(&format!("BEGIN IMMEDIATE; {sql} PRAGMA user_version = {}; COMMIT;", i + 1))?;
        }
        Ok(Self(conn))
    }

    /// 角色的主线对话，没有就建。
    pub fn main_thread(&self, role: &str) -> Result<i64> {
        self.0
            .execute("INSERT OR IGNORE INTO thread(role) VALUES (?1)", [role])?;
        Ok(self.0.query_row(
            "SELECT id FROM thread WHERE role = ?1 AND kind = 'main'",
            [role],
            |r| r.get(0),
        )?)
    }

    /// 清空一条对话线：消息、工具调用记录、摘要和整理进度都删掉，线本身留着。返回删了几条消息。
    /// 完整记录是文件（见 `chronicle`），不在这里，清空对话时留着。
    pub fn clear(&self, thread: i64) -> Result<usize> {
        self.0.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| -> Result<usize> {
            self.0.execute("DELETE FROM tool_call WHERE message_id IN (SELECT id FROM message WHERE thread_id = ?1)", [thread])?;
            self.0.execute("DELETE FROM summary WHERE thread_id = ?1", [thread])?;
            self.0.execute("DELETE FROM digest WHERE thread_id = ?1", [thread])?;
            Ok(self.0.execute("DELETE FROM message WHERE thread_id = ?1", [thread])?)
        })();
        match res {
            Ok(n) => {
                self.0.execute_batch("COMMIT")?;
                Ok(n)
            }
            Err(e) => {
                let _ = self.0.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    pub fn append(&self, thread: i64, sender: &str, content: &str) -> Result<Message> {
        self.append_with(thread, sender, content, "role", true)
    }

    /// 写入指定通道和上下文可见性的消息（`@旁白` 通道使用 `channel = "narrator", in_context = false`）
    pub fn append_with(&self, thread: i64, sender: &str, content: &str, channel: &str, in_context: bool) -> Result<Message> {
        Ok(self.0.query_row(
            "INSERT INTO message(thread_id, sender, content, channel, in_context) VALUES (?1, ?2, ?3, ?4, ?5)
             RETURNING id, sender, content, in_context, created_at, images, thinking, model, steps, channel",
            params![thread, sender, content, channel, in_context],
            row,
        )?)
    }

    /// 用户标记「不像她」或底线判定不过时置 false：记录保留，但不再发给模型。
    pub fn set_in_context(&self, id: i64, on: bool) -> Result<()> {
        let n = self.0.execute("UPDATE message SET in_context = ?2 WHERE id = ?1", params![id, on])?;
        if n == 0 {
            return Err(crate::Error::Msg(format!("找不到消息 {id}")));
        }
        Ok(())
    }

    pub fn history(&self, thread: i64) -> Result<Vec<Message>> {
        let mut stmt = self.0.prepare(
            "SELECT id, sender, content, in_context, created_at, images, thinking, model, steps, channel
             FROM message WHERE thread_id = ?1 ORDER BY id",
        )?;
        let mut messages = stmt.query_map([thread], row)?.collect::<rusqlite::Result<Vec<Message>>>()?;
        let mut stmt = self.0.prepare(
            "SELECT t.message_id, t.name, t.args, t.result, t.status, t.image, t.confirmed
             FROM tool_call t JOIN message m ON m.id = t.message_id
             WHERE m.thread_id = ?1 ORDER BY t.id",
        )?;
        let calls = stmt.query_map([thread], |r| {
            Ok((r.get::<_, i64>(0)?, ToolRecord { name: r.get(1)?, args: r.get(2)?, result: r.get(3)?, status: r.get(4)?, image: r.get(5)?, confirmed: r.get(6)? }))
        })?;
        for call in calls {
            let (id, record) = call?;
            if let Ok(pos) = messages.binary_search_by_key(&id, |m| m.id) {
                messages[pos].tools.push(record);
            }
        }
        Ok(messages)
    }

    /// 这条对话线的摘要：（原文从哪条之后才带，带给模型的摘要）。
    /// 前一项只有手动压缩会往后推（见 `context::live`）；摘要由后台整理时重新梳理（见 `life::digest`）。
    /// 表是早先「滚动摘要」时建的，列名沿用。
    pub fn summary(&self, thread: i64) -> Result<Option<(i64, String)>> {
        let mut stmt = self.0.prepare("SELECT upto, content FROM summary WHERE thread_id = ?1")?;
        let mut rows = stmt.query_map([thread], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.next().transpose()?)
    }

    pub fn set_summary(&self, thread: i64, upto: i64, content: &str) -> Result<()> {
        self.0.execute(
            "INSERT INTO summary(thread_id, upto, content) VALUES (?1, ?2, ?3)
             ON CONFLICT(thread_id) DO UPDATE SET upto = ?2, content = ?3, updated_at = unixepoch()",
            params![thread, upto, content],
        )?;
        Ok(())
    }

    /// 只换带给模型的摘要，原文从哪带起不动
    pub fn set_summary_text(&self, thread: i64, content: &str) -> Result<()> {
        self.0.execute(
            "INSERT INTO summary(thread_id, upto, content) VALUES (?1, 0, ?2)
             ON CONFLICT(thread_id) DO UPDATE SET content = ?2, updated_at = unixepoch()",
            params![thread, content],
        )?;
        Ok(())
    }

    /// 记下一条回复的思考过程。
    pub fn set_steps(&self, id: i64, steps: &str) -> Result<()> {
        self.0.execute("UPDATE message SET steps = ?2 WHERE id = ?1", params![id, steps])?;
        Ok(())
    }

    /// 把某条历史消息的编排步骤里第 `step_index` 步标为已处理（重试、跳过模型直接画图或忽略），持久化回 `message.steps`。
    /// 返回更新后的完整 `steps` 文本；消息不存在或索引越界时返回 `Ok(None)`。
    pub fn resolve_step(&self, message_id: i64, step_index: usize, note: &str) -> Result<Option<String>> {
        let clean = note.replace(['\r', '\n'], " ").trim().to_string();
        if clean.is_empty() {
            return Ok(None);
        }
        let steps: Option<String> = rusqlite::OptionalExtension::optional(self.0.query_row(
            "SELECT steps FROM message WHERE id = ?1",
            [message_id],
            |r| r.get(0),
        ))?;
        let Some(steps) = steps.filter(|s| !s.is_empty()) else { return Ok(None) };
        let mut blocks: Vec<String> = split_step_blocks(&steps).into_iter().map(String::from).collect();
        let Some(block) = blocks.get_mut(step_index) else { return Ok(None) };
        // 再次重试时替换上一条 [已处理：...] 标记，避免堆叠多行
        let trimmed = strip_resolved_footer(block);
        *block = format!("{trimmed}\n[已处理：{clean}]");
        let updated = blocks.join("\n\n");
        self.0.execute("UPDATE message SET steps = ?2 WHERE id = ?1", params![message_id, updated])?;
        Ok(Some(updated))
    }

    /// 把某条历史消息里第 `tool_index` 条失败工具记录标为已处理（如已重新发起画图），持久化回 `tool_call.result`。
    pub fn resolve_tool_error(&self, message_id: i64, tool_index: usize, note: &str) -> Result<Option<String>> {
        let clean = note.replace(['\r', '\n'], " ").trim().to_string();
        if clean.is_empty() {
            return Ok(None);
        }
        let mut stmt = self.0.prepare("SELECT id, result FROM tool_call WHERE message_id = ?1 ORDER BY id")?;
        let rows: Vec<(i64, String)> = stmt.query_map([message_id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        let Some((id, result)) = rows.get(tool_index) else { return Ok(None) };
        let updated = format!("{}\n[已处理：{clean}]", strip_resolved_footer(result));
        self.0.execute("UPDATE tool_call SET result = ?2 WHERE id = ?1", params![id, updated])?;
        Ok(Some(updated))
    }

    pub fn set_thinking(&self, id: i64, thinking: &str) -> Result<()> {
        self.0.execute("UPDATE message SET thinking = ?2 WHERE id = ?1", params![id, thinking])?;
        Ok(())
    }

    /// 后台任务做完了（或用户拒绝了卡片）：把这条对话线里对应那条还写着「已在后台开始 / 已发给用户确认」的同名工具记录补上结局。
    /// 给了 `match_prompt` 时优先按原始 `args.prompt` 精准对上（同一轮多张图乱序确认/拒绝不会串位），找不到再回退最新一条。
    /// 不补的话，历史里那条记录永远是「还没做完」，她会以为还有一张图在画或在等
    pub fn settle_started(&self, thread: i64, tool: &str, match_prompt: Option<&str>, outcome: &str) -> Result<()> {
        let mut stmt = self.0.prepare(
            "SELECT t.id, t.args FROM tool_call t JOIN message m ON m.id = t.message_id
             WHERE m.thread_id = ?1 AND t.name = ?2
               AND (t.result LIKE 'Started in the background%' OR t.result LIKE 'Sent to the user for confirmation%')
               AND t.result NOT LIKE '%[Finished later:%'
             ORDER BY t.id DESC",
        )?;
        let rows: Vec<(i64, String)> = stmt.query_map(params![thread, tool], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        let target = match_prompt
            .filter(|p| !p.is_empty())
            .and_then(|want| {
                rows.iter().find(|(_, args)| {
                    serde_json::from_str::<serde_json::Value>(args)
                        .ok()
                        .and_then(|v| v["prompt"].as_str().map(|p| p == want))
                        .unwrap_or(false)
                })
            })
            .or_else(|| rows.first())
            .map(|(id, _)| *id);
        if let Some(id) = target {
            self.0.execute("UPDATE tool_call SET result = result || ?2 WHERE id = ?1", params![id, format!("\n[Finished later: {outcome}]")])?;
        }
        Ok(())
    }

    /// 后台画图完成（或失败）：把结果原地回挂到发起它的原消息上，不新建聊天消息。
    /// - 指定了 `anchor_message_id`（跳过模型直画 / 失败重画）时，若该消息仍在当前对话线里，直接追加一条工具记录到它下面；
    /// - 否则按 `orig_prompt` 精准匹配原消息上未完成的 `generate_image` 占位记录并原地更新。
    /// 返回被更新/挂载的 `message_id`；未找到对应记录（例如原轮还没落库，或对话已被清空）返回 `Ok(None)`。
    pub fn settle_image(&self, thread: i64, orig_prompt: Option<&str>, anchor_message_id: Option<i64>, record: &ToolRecord) -> Result<Option<i64>> {
        if let Some(mid) = anchor_message_id {
            let exists: Option<i64> = rusqlite::OptionalExtension::optional(self.0.query_row(
                "SELECT id FROM message WHERE id = ?1 AND thread_id = ?2",
                params![mid, thread],
                |r| r.get(0),
            ))?;
            if exists.is_some() {
                self.add_tool_calls(mid, std::slice::from_ref(record))?;
                return Ok(Some(mid));
            }
            return Ok(None);
        }
        let Some((tool_id, message_id)) = self.find_pending_image(thread, orig_prompt)? else {
            return Ok(None);
        };
        self.0.execute(
            "UPDATE tool_call SET args = ?2, result = ?3, status = ?4, image = ?5, confirmed = ?6 WHERE id = ?1",
            params![tool_id, record.args, record.result, record.status, record.image, record.confirmed as i64],
        )?;
        Ok(Some(message_id))
    }

    /// 用户在后台画图确认卡片上点了取消：原地把对应的占位记录改为 `cancelled`，返回所属 `message_id`。
    pub fn settle_image_declined(&self, thread: i64, orig_prompt: Option<&str>) -> Result<Option<i64>> {
        let Some((tool_id, message_id)) = self.find_pending_image(thread, orig_prompt)? else {
            return Ok(None);
        };
        self.0.execute(
            "UPDATE tool_call SET status = 'cancelled', result = 'Cancelled by the user.' WHERE id = ?1",
            params![tool_id],
        )?;
        Ok(Some(message_id))
    }

    /// 查找当前对话线里等待完成的 `generate_image` 占位记录（优先按原始 `args.prompt` 匹配）。
    fn find_pending_image(&self, thread: i64, match_prompt: Option<&str>) -> Result<Option<(i64, i64)>> {
        let mut stmt = self.0.prepare(
            "SELECT t.id, t.message_id, t.args FROM tool_call t JOIN message m ON m.id = t.message_id
             WHERE m.thread_id = ?1 AND t.name = 'generate_image'
               AND t.image IS NULL
               AND (t.result LIKE 'Started in the background%' OR t.result LIKE 'Sent to the user for confirmation%')
               AND t.result NOT LIKE '%[Finished later:%'
             ORDER BY t.id DESC",
        )?;
        let rows: Vec<(i64, i64, String)> = stmt.query_map([thread], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
        let found = match_prompt
            .filter(|p| !p.is_empty())
            .and_then(|want| {
                rows.iter().find(|(_, _, args)| {
                    serde_json::from_str::<serde_json::Value>(args)
                        .ok()
                        .and_then(|v| v["prompt"].as_str().map(|p| p == want))
                        .unwrap_or(false)
                })
            })
            .or_else(|| rows.first())
            .map(|(id, mid, _)| (*id, *mid));
        Ok(found)
    }

    /// 整理进长期记忆整理到了哪条消息，没整理过是 0。
    pub fn digested(&self, thread: i64) -> Result<i64> {
        Ok(rusqlite::OptionalExtension::optional(self.0.query_row("SELECT upto FROM digest WHERE thread_id = ?1", [thread], |r| r.get(0)))?.unwrap_or(0))
    }

    pub fn set_digested(&self, thread: i64, upto: i64) -> Result<()> {
        self.0.execute("INSERT INTO digest(thread_id, upto) VALUES (?1, ?2) ON CONFLICT(thread_id) DO UPDATE SET upto = max(upto, ?2)", params![thread, upto])?;
        Ok(())
    }

    /// 记下这条回复是哪个模型说的。
    pub fn set_model(&self, id: i64, model: &str) -> Result<()> {
        self.0.execute("UPDATE message SET model = ?2 WHERE id = ?1", params![id, model])?;
        Ok(())
    }

    /// 给一条消息挂上图片。
    pub fn set_images(&self, id: i64, images: &[String]) -> Result<()> {
        self.0.execute("UPDATE message SET images = ?2 WHERE id = ?1", params![id, images.join("\n")])?;
        Ok(())
    }

    /// 哪些角色的记录里用到了这张图（她画的或用户发的）。
    pub fn image_roles(&self, path: &str) -> Result<Vec<String>> {
        let mut stmt = self.0.prepare(
            "SELECT DISTINCT t.role FROM thread t JOIN message m ON m.thread_id = t.id
             WHERE instr(char(10) || m.images || char(10), char(10) || ?1 || char(10)) > 0
                OR EXISTS (SELECT 1 FROM tool_call c WHERE c.message_id = m.id AND c.image = ?1)
             ORDER BY t.role",
        )?;
        let rows = stmt.query_map([path], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 把一个角色记录里的图片路径从 `from` 换成 `to`。
    pub fn rename_image(&self, role: &str, from: &str, to: &str) -> Result<()> {
        let mine = "SELECT m.id FROM message m JOIN thread t ON t.id = m.thread_id WHERE t.role = ?1";
        self.0.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| -> Result<()> {
            self.0.execute(&format!("UPDATE tool_call SET image = ?3 WHERE image = ?2 AND message_id IN ({mine})"), params![role, from, to])?;
            self.0.execute(
                &format!("UPDATE message SET images = trim(replace(char(10) || images || char(10), char(10) || ?2 || char(10), char(10) || ?3 || char(10)), char(10)) WHERE id IN ({mine})"),
                params![role, from, to],
            )?;
            Ok(())
        })();
        match res {
            Ok(()) => {
                self.0.execute_batch("COMMIT")?;
                Ok(())
            }
            Err(e) => {
                let _ = self.0.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    /// 一条对话线里最后一条角色对话消息：（谁发的，内容，时间）。会话列表的预览用（忽略旁白通道消息）。
    pub fn last_message(&self, thread: i64) -> Result<Option<(String, String, i64)>> {
        let mut stmt = self.0.prepare("SELECT sender, content, created_at FROM message WHERE thread_id = ?1 AND channel = 'role' ORDER BY id DESC LIMIT 1")?;
        let mut rows = stmt.query_map([thread], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.next().transpose()?)
    }

    /// 一共多少条消息（所有角色）。
    pub fn message_count(&self) -> Result<i64> {
        Ok(self.0.query_row("SELECT count(*) FROM message", [], |r| r.get(0))?)
    }

    /// 一条对话线里的全部工具调用：（哪条回复，什么时候，记录），按时间先后。资料库从这里算。
    pub fn tool_calls(&self, thread: i64) -> Result<Vec<(i64, i64, ToolRecord)>> {
        let mut stmt = self.0.prepare(
            "SELECT t.message_id, t.created_at, t.name, t.args, t.result, t.status, t.image, t.confirmed
             FROM tool_call t JOIN message m ON m.id = t.message_id
             WHERE m.thread_id = ?1 ORDER BY t.id",
        )?;
        let rows = stmt.query_map([thread], |r| {
            Ok((r.get(0)?, r.get(1)?, ToolRecord { name: r.get(2)?, args: r.get(3)?, result: r.get(4)?, status: r.get(5)?, image: r.get(6)?, confirmed: r.get(7)? }))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 用户最近一次对角色说话：（对哪个角色，消息编号，什么时候）。旁白通道消息不计入，避免打乱主动开口时机。
    pub fn last_user_message(&self) -> Result<Option<(String, i64, i64)>> {
        let sql = "SELECT t.role, m.id, m.created_at FROM message m JOIN thread t ON t.id = m.thread_id WHERE m.sender = 'user' AND m.channel = 'role' ORDER BY m.id DESC LIMIT 1";
        Ok(rusqlite::OptionalExtension::optional(self.0.query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?)
    }

    /// 把一轮里的工具调用挂到刚保存的那条回复上。
    pub fn add_tool_calls(&self, message: i64, calls: &[ToolRecord]) -> Result<()> {
        if calls.is_empty() {
            return Ok(());
        }
        self.0.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| -> Result<()> {
            let mut stmt = self.0.prepare("INSERT INTO tool_call(message_id, name, args, result, status, image, confirmed) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")?;
            for c in calls {
                stmt.execute(params![message, c.name, c.args, c.result, c.status, c.image, c.confirmed])?;
            }
            Ok(())
        })();
        match res {
            Ok(()) => {
                self.0.execute_batch("COMMIT")?;
                Ok(())
            }
            Err(e) => {
                let _ = self.0.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }
}

fn split_step_blocks(steps: &str) -> Vec<&str> {
    let mut starts = vec![0usize];
    let bytes = steps.as_bytes();
    let mut i = 0;
    while i + 2 < bytes.len() {
        if &bytes[i..i + 2] == b"\n\n" {
            let rest = &steps[i + 2..];
            let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
            if digits > 0 && rest[digits..].starts_with(". 交给") {
                starts.push(i + 2);
            }
        }
        i += 1;
    }
    let mut out = Vec::with_capacity(starts.len());
    for (idx, &s) in starts.iter().enumerate() {
        let e = starts.get(idx + 1).map_or(steps.len(), |&next| next - 2);
        out.push(&steps[s..e]);
    }
    out
}

fn strip_resolved_footer(s: &str) -> &str {
    let trimmed = s.trim_end_matches(['\r', '\n']);
    if let Some((head, tail)) = trimmed.rsplit_once('\n') {
        if tail.starts_with("[已处理：") && tail.ends_with(']') {
            return head;
        }
    }
    trimmed
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<Message> {
    Ok(Message {
        id: r.get(0)?,
        sender: r.get(1)?,
        content: r.get(2)?,
        in_context: r.get(3)?,
        created_at: r.get(4)?,
        tools: vec![],
        images: r.get::<_, String>(5)?.lines().map(Into::into).collect(),
        thinking: r.get(6)?,
        model: r.get(7)?,
        steps: r.get(8)?,
        channel: r.get(9)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_message_is_the_newest_or_none() {
        let db = Db::memory().unwrap();
        let t = db.main_thread("yori").unwrap();
        assert!(db.last_message(t).unwrap().is_none());
        db.append(t, "user", "早").unwrap();
        db.append(t, "assistant", "早上好").unwrap();
        let (sender, content, _) = db.last_message(t).unwrap().unwrap();
        assert_eq!((sender.as_str(), content.as_str()), ("assistant", "早上好"));
    }

    #[test]
    fn resolve_step_and_tool_error_persist_and_replace_previous_note() {
        let db = Db::memory().unwrap();
        let t = db.main_thread("2b").unwrap();
        let m = db.append(t, "assistant", "抱歉").unwrap();
        let steps = "1. 交给本机 gemma，调了 1 次工具\n任务：A\n结果：ok\n\n2. 交给本机 gemma，调了 0 次工具\n任务：Draw 2B\n\nSecond paragraph\n结果：refused";
        db.set_steps(m.id, steps).unwrap();
        let first = db.resolve_step(m.id, 1, "已跳过模型直接送画图").unwrap().unwrap();
        assert!(first.ends_with("结果：refused\n[已处理：已跳过模型直接送画图]"), "{first}");
        // 再次处理时替换上一条标记而不堆叠
        let second = db.resolve_step(m.id, 1, "已用 本机 qwen 重试并执行").unwrap().unwrap();
        assert_eq!(second.matches("[已处理：").count(), 1, "{second}");
        assert!(second.ends_with("结果：refused\n[已处理：已用 本机 qwen 重试并执行]"));
        assert!(db.resolve_step(m.id, 5, "x").unwrap().is_none(), "越界索引返回 None");

        db.add_tool_calls(m.id, &[ToolRecord { name: "generate_image".into(), args: "{}".into(), result: "boom".into(), status: "error".into(), image: None, confirmed: true }]).unwrap();
        let res = db.resolve_tool_error(m.id, 0, "已重新发起画图").unwrap().unwrap();
        assert_eq!(res, "boom\n[已处理：已重新发起画图]");
        let h = db.history(t).unwrap();
        assert_eq!(h[0].steps, second);
        assert_eq!(h[0].tools[0].result, res);
    }

    #[test]
    fn summary_is_replaced() {
        let db = Db::memory().unwrap();
        let t = db.main_thread("2b").unwrap();
        assert_eq!(db.summary(t).unwrap(), None);
        db.set_summary(t, 4, "第一版").unwrap();
        db.set_summary(t, 9, "第二版").unwrap();
        assert_eq!(db.summary(t).unwrap(), Some((9, "第二版".into())));
        db.set_summary_text(t, "第三版").unwrap();
        assert_eq!(db.summary(t).unwrap(), Some((9, "第三版".into())), "只换内容，切点不动");
        let u = db.main_thread("别人").unwrap();
        db.set_summary_text(u, "从没有到有").unwrap();
        assert_eq!(db.summary(u).unwrap(), Some((0, "从没有到有".into())));
    }

    #[test]
    fn clear_empties_one_thread_only() {
        let db = Db::memory().unwrap();
        let (a, b) = (db.main_thread("2b").unwrap(), db.main_thread("columbina").unwrap());
        db.append(a, "user", "早").unwrap();
        db.append(a, "assistant", "早。").unwrap();
        db.set_summary(a, 2, "打过招呼").unwrap();
        db.append(b, "user", "晚安").unwrap();
        assert_eq!(db.clear(a).unwrap(), 2);
        assert!(db.history(a).unwrap().is_empty());
        assert_eq!(db.summary(a).unwrap(), None);
        assert_eq!(db.history(b).unwrap().len(), 1, "别的角色的对话不动");
        assert_eq!(db.main_thread("2b").unwrap(), a, "线还在，接着用");

    }

    #[test]
    fn upgrades_existing_database() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&format!("{} PRAGMA user_version = 1;", MIGRATIONS[0])).unwrap();
        conn.execute("INSERT INTO thread(role) VALUES ('rem')", []).unwrap();
        conn.execute("INSERT INTO message(thread_id, sender, content) VALUES (1, 'user', '旧消息')", []).unwrap();
        let db = Db::init(conn).unwrap();
        let h = db.history(1).unwrap();
        assert_eq!(h[0].content, "旧消息");
        db.add_tool_calls(h[0].id, &[]).unwrap();
    }

    #[test]
    fn one_main_thread_per_role_and_ordered_history() {
        let db = Db::memory().unwrap();
        let a = db.main_thread("rem").unwrap();
        assert_eq!(a, db.main_thread("rem").unwrap(), "重复取是同一条");
        assert_ne!(a, db.main_thread("anya").unwrap());

        db.append(a, "user", "早").unwrap();
        db.append(a, "assistant", "早上好").unwrap();
        let h = db.history(a).unwrap();
        assert_eq!(h.len(), 2);
        assert_eq!((h[0].sender.as_str(), h[1].content.as_str()), ("user", "早上好"));
        assert!(h[0].in_context && h[0].created_at > 0 && h[0].images.is_empty());
        db.set_images(h[0].id, &["/a/1.png".into(), "/a/2.jpg".into()]).unwrap();
        assert_eq!(db.history(a).unwrap()[0].images, ["/a/1.png", "/a/2.jpg"]);
        assert_eq!(db.message_count().unwrap(), 2);
        db.set_thinking(h[1].id, "先想一下").unwrap();
        assert_eq!(db.history(a).unwrap()[1].thinking, "先想一下");
        db.set_steps(h[1].id, "1. 交给本机").unwrap();
        assert_eq!(db.history(a).unwrap()[1].steps, "1. 交给本机");
        assert!(db.append(a, "system", "x").is_err(), "sender 受约束");

        db.set_in_context(h[1].id, false).unwrap();
        assert!(!db.history(a).unwrap()[1].in_context);
        assert!(db.set_in_context(9999, false).is_err());

        // 调用记录挂在回复上，按顺序取回；status 受约束
        let rec = |name: &str, status: &str| ToolRecord { name: name.into(), args: "{}".into(), result: "r".into(), status: status.into(), image: None, confirmed: name == "read_file" };
        db.add_tool_calls(h[1].id, &[rec("read_file", "ok"), rec("fetch_url", "error")]).unwrap();
        let h = db.history(a).unwrap();
        assert!(h[0].tools.is_empty());
        assert_eq!(h[1].tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["read_file", "fetch_url"]);
        assert!(db.add_tool_calls(h[1].id, &[rec("x", "weird")]).is_err());
    }

    #[test]
    fn settle_started_matches_each_image_by_original_prompt() {
        let db = Db::memory().unwrap();
        let t = db.main_thread("2b").unwrap();
        let m = db.append(t, "assistant", "卡片在等。").unwrap();
        let make = |prompt: &str, result: &str| ToolRecord {
            name: "generate_image".into(),
            args: serde_json::json!({"prompt": prompt, "prompt_zh": "图"}).to_string(),
            result: result.into(),
            status: "ok".into(),
            image: None,
            confirmed: false,
        };
        db.add_tool_calls(
            m.id,
            &[
                make("first \"quoted\" prompt", "Sent to the user for confirmation; it will be drawn in the background."),
                make("second prompt", "Sent to the user for confirmation; it will be drawn in the background."),
                make("proactive prompt", "Started in the background."),
            ],
        )
        .unwrap();

        // 乱序回填：先完成第一张，再拒绝第二张，再完成主动发图
        db.settle_started(t, "generate_image", Some("first \"quoted\" prompt"), "done").unwrap();
        db.settle_started(t, "generate_image", Some("second prompt"), "declined by the user").unwrap();
        db.settle_started(t, "generate_image", None, "done").unwrap();

        let tools = &db.history(t).unwrap()[0].tools;
        assert!(tools[0].result.ends_with("[Finished later: done]"), "{}", tools[0].result);
        assert!(tools[1].result.ends_with("[Finished later: declined by the user]"), "{}", tools[1].result);
        assert!(tools[2].result.ends_with("[Finished later: done]"), "{}", tools[2].result);
    }

    #[test]
    fn settle_image_updates_original_message_or_anchor_without_inserting_chat() {
        let db = Db::memory().unwrap();
        let t = db.main_thread("2b").unwrap();
        let m1 = db.append(t, "assistant", "我先去画这张。").unwrap();
        let make = |prompt: &str| ToolRecord {
            name: "generate_image".into(),
            args: serde_json::json!({"prompt": prompt, "prompt_zh": "旧图"}).to_string(),
            result: "Sent to the user for confirmation; it will be drawn in the background.".into(),
            status: "ok".into(),
            image: None,
            confirmed: false,
        };
        db.add_tool_calls(m1.id, &[make("prompt A"), make("prompt B")]).unwrap();
        // 中途又聊了新消息
        let m2 = db.append(t, "user", "继续聊别的").unwrap();
        let m3 = db.append(t, "assistant", "嗯，你说。").unwrap();

        // 回挂第一张：原地更新 m1 上的 tool_call，不新建消息
        let done = ToolRecord {
            name: "generate_image".into(),
            args: serde_json::json!({"prompt": "prompt A edited"}).to_string(),
            result: "The image was generated.".into(),
            status: "ok".into(),
            image: Some("/imgs/2b/a.png".into()),
            confirmed: true,
        };
        assert_eq!(db.settle_image(t, Some("prompt A"), None, &done).unwrap(), Some(m1.id));
        // 第二张被取消：原地改为 cancelled
        assert_eq!(db.settle_image_declined(t, Some("prompt B")).unwrap(), Some(m1.id));
        // 指定 anchor_message_id（跳过模型直画/重画）：直接挂到指定历史消息 m3 下
        let direct = ToolRecord {
            name: "generate_image".into(),
            args: serde_json::json!({"prompt": "direct"}).to_string(),
            result: "The image was generated.".into(),
            status: "ok".into(),
            image: Some("/imgs/2b/c.png".into()),
            confirmed: true,
        };
        assert_eq!(db.settle_image(t, Some("direct"), Some(m3.id), &direct).unwrap(), Some(m3.id));

        let h = db.history(t).unwrap();
        assert_eq!(h.len(), 3, "不新增任何聊天消息");
        assert_eq!(h[0].tools[0].image.as_deref(), Some("/imgs/2b/a.png"));
        assert!(h[0].tools[0].confirmed && h[0].tools[0].result == "The image was generated.");
        assert_eq!((h[0].tools[1].status.as_str(), h[0].tools[1].image.as_deref()), ("cancelled", None));
        assert_eq!(h[1].id, m2.id);
        assert_eq!(h[2].tools.len(), 1);
        assert_eq!(h[2].tools[0].image.as_deref(), Some("/imgs/2b/c.png"));
    }

    #[test]
    fn narrator_channel_is_isolated_from_last_message_and_user_timing() {
        let db = Db::memory().unwrap();
        let t = db.main_thread("2b").unwrap();
        let u1 = db.append(t, "user", "你在干嘛").unwrap();
        let a1 = db.append(t, "assistant", "在看海。").unwrap();
        let nu = db.append_with(t, "user", "画一张特写", "narrator", false).unwrap();
        let na = db.append_with(t, "assistant", "已发出画图确认卡片。", "narrator", false).unwrap();
        assert_eq!((nu.channel.as_str(), nu.in_context), ("narrator", false));
        assert_eq!((na.channel.as_str(), na.in_context), ("narrator", false));
        assert!(db.append_with(t, "user", "x", "invalid", false).is_err(), "channel 受 CHECK 约束");

        let h = db.history(t).unwrap();
        assert_eq!(h.len(), 4);
        assert_eq!(h.iter().map(|m| m.channel.as_str()).collect::<Vec<_>>(), ["role", "role", "narrator", "narrator"]);
        // 会话预览与主动开口计时只看 role 通道，忽略旁白消息
        let (sender, content, _) = db.last_message(t).unwrap().unwrap();
        assert_eq!((sender.as_str(), content.as_str()), ("assistant", a1.content.as_str()));
        let (role, uid, _) = db.last_user_message().unwrap().unwrap();
        assert_eq!((role.as_str(), uid), ("2b", u1.id));
    }
}
