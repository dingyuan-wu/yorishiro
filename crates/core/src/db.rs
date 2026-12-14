//! 对话存储。原始消息永久保存；摘要、记忆等以后都是它的视图。

use crate::Result;
use rusqlite::{params, Connection};
use serde::Serialize;
use std::path::Path;

/// 按顺序执行的迁移，`PRAGMA user_version` 记录做到第几条。只追加，不改已有的。
const MIGRATIONS: &[&str] = &[
    "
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
",
    "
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
",
    "
-- 每条对话线一份滚动摘要：upto 及之前的消息已经概括进 content
CREATE TABLE summary(
  thread_id  INTEGER PRIMARY KEY REFERENCES thread(id),
  upto       INTEGER NOT NULL,
  content    TEXT    NOT NULL,
  updated_at INTEGER NOT NULL DEFAULT (unixepoch())
);
",
    "
-- 用户随消息发来的图片：本机路径，一行一个
ALTER TABLE message ADD COLUMN images TEXT NOT NULL DEFAULT '';
",
    "
-- 这条回复的思考过程。只给人看，不发给模型
ALTER TABLE message ADD COLUMN thinking TEXT NOT NULL DEFAULT '';
",
    "
-- 这次调用执行前问过用户、用户点了确认
ALTER TABLE tool_call ADD COLUMN confirmed INTEGER NOT NULL DEFAULT 0;
",
    "
-- 说这条回复的模型（配置里的名字）。用户的消息和加这一列之前的回复为空
ALTER TABLE message ADD COLUMN model TEXT NOT NULL DEFAULT '';
",
    "
-- 整理进长期记忆整理到了哪条消息（见 life::digest）
CREATE TABLE digest(
  thread_id INTEGER PRIMARY KEY REFERENCES thread(id),
  upto      INTEGER NOT NULL
);
",
    "
-- 这条回复背后编排者派了哪几步活、给了谁、结果如何。只给人看，不发给模型
ALTER TABLE message ADD COLUMN steps TEXT NOT NULL DEFAULT '';
",
    "
-- 消息所属通道：role（跟当前角色对话） / narrator（@旁白 通道，默认 in_context=0 对角色无感）
ALTER TABLE message ADD COLUMN channel TEXT NOT NULL DEFAULT 'role' CHECK (channel IN ('role', 'narrator'));
",
    "
CREATE TABLE pending_job(
  id TEXT PRIMARY KEY,
  thread_id INTEGER NOT NULL REFERENCES thread(id),
  anchor INTEGER REFERENCES message(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  args TEXT NOT NULL,
  running INTEGER NOT NULL
);
",
    "
ALTER TABLE pending_job ADD COLUMN remote_id TEXT;
ALTER TABLE pending_job ADD COLUMN endpoint TEXT;
ALTER TABLE pending_job ADD COLUMN model TEXT;
",
    "
CREATE TABLE tool_intent(id TEXT PRIMARY KEY, thread_id INTEGER NOT NULL REFERENCES thread(id), name TEXT NOT NULL, args TEXT NOT NULL);
ALTER TABLE pending_job ADD COLUMN source_id INTEGER;
ALTER TABLE pending_job ADD COLUMN submitting INTEGER NOT NULL DEFAULT 0;
",
];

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

pub struct CloudJob {
    pub id: String,
    pub role: String,
    pub remote_id: String,
    pub endpoint: String,
    pub model: String,
    pub args: String,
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
        self.0.execute("INSERT OR IGNORE INTO thread(role) VALUES (?1)", [role])?;
        Ok(self.0.query_row("SELECT id FROM thread WHERE role = ?1 AND kind = 'main'", [role], |r| r.get(0))?)
    }

    pub fn has_role(&self, slug: &str) -> Result<bool> {
        Ok(self.0.query_row("SELECT EXISTS(SELECT 1 FROM thread WHERE role=?1)", [slug], |r| r.get(0))?)
    }

    pub fn owns_cloud_job(&self, job: &CloudJob) -> Result<bool> {
        Ok(self.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM pending_job j JOIN thread t ON t.id=j.thread_id
            WHERE j.id=?1 AND j.remote_id=?2 AND t.role=?3 AND j.running=1)",
            params![job.id, job.remote_id, job.role],
            |r| r.get(0),
        )?)
    }

    pub fn has_running_jobs(&self, thread: i64) -> Result<bool> {
        Ok(self.0.query_row("SELECT EXISTS(SELECT 1 FROM pending_job WHERE thread_id=?1 AND running=1 AND remote_id IS NULL)", [thread], |r| r.get(0))?)
    }

    pub fn record_intent(&self, thread: i64, name: &str, args: &str) -> Result<String> {
        let id = uuid::Uuid::new_v4().to_string();
        self.0.execute("INSERT INTO tool_intent VALUES (?1,?2,?3,?4)", params![id, thread, name, args])?;
        Ok(id)
    }

    pub fn mark_submitting(&self, id: &str) -> Result<()> {
        if self.0.execute("UPDATE pending_job SET submitting=1 WHERE id=?1 AND running=1 AND submitting=0 AND remote_id IS NULL", [id])? != 1 {
            return Err(crate::Error::Msg("任务已提交或失效".into()));
        }
        Ok(())
    }

    pub fn track_job(&self, role: &str, job: &crate::background::Job, running: bool) -> Result<()> {
        let thread = self.main_thread(role)?;
        if let Some(id) = job.anchor_message_id() {
            let valid: bool = self.0.query_row("SELECT EXISTS(SELECT 1 FROM message WHERE id=?1 AND thread_id=?2)", params![id, thread], |r| r.get(0))?;
            if !valid {
                return Err(crate::Error::Msg("发起任务的消息已失效".into()));
            }
        }
        let record = job.record(&Ok(String::new()), None);
        self.0.execute(
            "INSERT INTO pending_job(id, thread_id, anchor, name, args, running, source_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, (SELECT max(id) FROM message WHERE thread_id=?2))",
            params![job.id(), thread, job.anchor_message_id(), record.name, record.args, running],
        )?;
        Ok(())
    }

    pub fn begin_job(&self, job: &crate::background::Job) -> Result<bool> {
        let record = job.record(&Ok(String::new()), None);
        Ok(self.0.execute("UPDATE pending_job SET running=1, args=?2 WHERE id=?1 AND running=0", params![job.id(), record.args])? == 1)
    }

    pub fn checkpoint_image(&self, id: &str, remote: &str, cfg: &crate::image::ImageConfig) -> Result<()> {
        let n = self.0.execute(
            "UPDATE pending_job SET remote_id=?2, endpoint=?3, model=?4
            WHERE id=?1 AND name='generate_image' AND running=1 AND remote_id IS NULL",
            params![id, remote, cfg.api_url, cfg.model],
        )?;
        if n != 1 {
            return Err(crate::Error::Msg("无法保存云端任务号，请先核实服务端状态".into()));
        }
        Ok(())
    }

    pub fn cloud_jobs(&self) -> Result<Vec<CloudJob>> {
        let mut stmt = self.0.prepare(
            "SELECT j.id,t.role,j.remote_id,j.endpoint,j.model,j.args
            FROM pending_job j JOIN thread t ON j.thread_id=t.id WHERE j.remote_id IS NOT NULL",
        )?;
        let rows = stmt
            .query_map([], |r| Ok(CloudJob { id: r.get(0)?, role: r.get(1)?, remote_id: r.get(2)?, endpoint: r.get(3)?, model: r.get(4)?, args: r.get(5)? }))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn cloud_for_tool(&self, role: &str, message: i64, index: usize) -> Result<Option<CloudJob>> {
        use rusqlite::OptionalExtension;
        let id: Option<Option<String>> = self
            .0
            .query_row(
                "SELECT CASE WHEN t.name='generate_image' AND t.status='error' AND t.result NOT LIKE '%结果未知%' AND json_valid(t.args)
                    THEN coalesce(json_extract(t.args,'$._job_id'),'') END
             FROM tool_call t JOIN message m ON m.id=t.message_id JOIN thread h ON h.id=m.thread_id
             WHERE m.id=?1 AND h.role=?2 ORDER BY t.id LIMIT 1 OFFSET ?3",
                params![message, role, index],
                |r| r.get(0),
            )
            .optional()?;
        let id = id.flatten().ok_or_else(|| crate::Error::Msg("原任务状态已变化，请刷新记录".into()))?;
        Ok(self.cloud_jobs()?.into_iter().find(|j| j.id == id && j.role == role))
    }

    pub fn restart_query(&self, job: &CloudJob) -> Result<bool> {
        Ok(self.0.execute(
            "UPDATE tool_call SET status='ok',result='Started in the background. Recovering cloud task.'
             WHERE name='generate_image' AND status='error' AND image IS NULL
             AND CASE WHEN json_valid(args) THEN json_extract(args,'$._job_id') END=?1
             AND message_id IN (SELECT m.id FROM message m JOIN pending_job j ON j.thread_id=m.thread_id WHERE j.id=?1 AND j.remote_id IS NOT NULL)",
            [&job.id],
        )? == 1)
    }

    pub fn finish_job(&self, id: &str) -> Result<()> {
        self.0.execute("DELETE FROM pending_job WHERE id=?1", [id])?;
        Ok(())
    }

    /// 只恢复记录，不重发上次可能已提交的请求。
    pub fn recover_jobs(&mut self) -> Result<usize> {
        let tx = self.0.transaction()?;
        let interrupted = "上次运行中断，执行结果未知。请核实后再手动重试，避免重复执行或计费。";
        let declined = "上次退出时尚未确认，任务已取消。";
        let intents = {
            let mut stmt = tx.prepare("SELECT id,thread_id,name,args FROM tool_intent")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (id, thread, name, args) in &intents {
            tx.execute("INSERT INTO message(thread_id,sender,content,in_context) VALUES (?1,'assistant',?2,0)", params![thread, interrupted])?;
            tx.execute(
                "INSERT INTO tool_call(message_id,name,args,result,status) VALUES (?1,?2,?3,?4,'error')",
                params![tx.last_insert_rowid(), name, args, format!("{interrupted} 调用编号 {id}")],
            )?;
        }
        tx.execute("DELETE FROM tool_intent", [])?;
        let missing = {
            let mut stmt = tx.prepare("SELECT id,thread_id FROM pending_job WHERE anchor IS NULL AND source_id IS NULL")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (id, thread) in missing {
            tx.execute("INSERT INTO message(thread_id,sender,content,in_context) VALUES (?1,'assistant','上次退出前有未完成的后台任务。',0)", [thread])?;
            tx.execute("UPDATE pending_job SET source_id=?1 WHERE id=?2", params![tx.last_insert_rowid(), id])?;
        }
        let inserted = tx.execute(
            "INSERT INTO tool_call(message_id,name,args,result,status)
             SELECT coalesce(j.anchor,j.source_id), j.name,
                    json_set(j.args,'$._job_id',j.id), CASE WHEN j.running THEN ?1 ELSE ?2 END,
                    CASE WHEN j.running THEN 'error' ELSE 'cancelled' END
             FROM pending_job j WHERE EXISTS (SELECT 1 FROM message WHERE thread_id=j.thread_id)
               AND NOT EXISTS (SELECT 1 FROM tool_call WHERE CASE WHEN json_valid(args) THEN json_extract(args,'$._job_id') END=j.id)",
            params![interrupted, declined],
        )?;
        let updated = tx.execute(
            "UPDATE tool_call SET status=CASE WHEN EXISTS (SELECT 1 FROM pending_job WHERE id=json_extract(tool_call.args,'$._job_id') AND running=0)
               THEN 'cancelled' ELSE 'error' END,
             result=CASE WHEN EXISTS (SELECT 1 FROM pending_job WHERE id=json_extract(tool_call.args,'$._job_id') AND running=0)
               THEN ?2 ELSE ?1 END
             WHERE name IN ('generate_image','delegate') AND status='ok' AND image IS NULL AND json_valid(args)
               AND (result LIKE 'Started in the background%' OR result LIKE 'Sent to the user for confirmation%')
               AND result NOT LIKE '%[Finished later:%'",
            params![interrupted, declined],
        )?;
        // 已有终态的任务可能在清理检查点前退出，不能重复回收。
        tx.execute(
            "DELETE FROM pending_job WHERE remote_id IS NULL OR EXISTS (
            SELECT 1 FROM tool_call WHERE (image IS NOT NULL OR status='cancelled')
            AND CASE WHEN json_valid(args) THEN json_extract(args,'$._job_id') END=pending_job.id)",
            [],
        )?;
        tx.execute(
            "UPDATE tool_call SET status='ok',result='Started in the background. Recovering cloud task.'
            WHERE name='generate_image' AND image IS NULL AND CASE WHEN json_valid(args) THEN json_extract(args,'$._job_id') END
            IN (SELECT id FROM pending_job WHERE remote_id IS NOT NULL)",
            [],
        )?;
        tx.commit()?;
        Ok(inserted + updated + intents.len())
    }

    /// 清空一条对话线：消息、工具调用记录、摘要和整理进度都删掉，线本身留着。返回删了几条消息。
    /// 完整记录是文件（见 `chronicle`），不在这里，清空对话时留着。
    pub fn clear(&self, thread: i64) -> Result<usize> {
        self.0.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| -> Result<usize> {
            self.0.execute("DELETE FROM tool_intent WHERE thread_id=?1", [thread])?;
            self.0.execute("DELETE FROM pending_job WHERE thread_id = ?1", [thread])?;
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

    pub fn replace_reply(&mut self, thread: i64, id: i64, text: &str, model: &str) -> Result<Message> {
        let tx = self.0.transaction()?;
        let changed = tx.execute(
            "UPDATE message SET in_context = 0 WHERE thread_id = ?1 AND id = ?2 AND sender = 'assistant'
             AND in_context = 1 AND id = (SELECT max(id) FROM message WHERE thread_id = ?1)
             AND NOT EXISTS (SELECT 1 FROM digest WHERE thread_id = ?1 AND upto >= ?2)
             AND NOT EXISTS (SELECT 1 FROM summary WHERE thread_id = ?1 AND upto >= ?2)
             AND NOT EXISTS (SELECT 1 FROM tool_call WHERE message_id = ?2)",
            params![thread, id],
        )?;
        if changed != 1 {
            return Err(crate::Error::Msg("对话已变化，请刷新后重试".into()));
        }
        let msg = tx.query_row(
            "INSERT INTO message(thread_id, sender, content, model) VALUES (?1, 'assistant', ?2, ?3)
             RETURNING id, sender, content, in_context, created_at, images, thinking, model, steps, channel",
            params![thread, text, model],
            row,
        )?;
        tx.commit()?;
        Ok(msg)
    }

    /// 判定异步返回，只排除原文未变的普通回复，保留工具执行记录和用户可见的历史。
    pub(crate) fn exclude_reviewed(&self, id: i64, text: &str) -> Result<bool> {
        Ok(self.0.execute(
            "UPDATE message SET in_context=0 WHERE id=?1 AND content=?2 AND sender='assistant'
             AND channel='role' AND in_context=1 AND steps='' AND NOT EXISTS (SELECT 1 FROM tool_call WHERE message_id=?1)",
            params![id, text],
        )? == 1)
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
        self.history_page(thread, None, "", -1)
    }

    /// 从最新消息往前取，保留窗口外一条和至少六条可见消息，供整理与工具风险判断。
    pub fn context_history(&self, thread: i64, before: i64, budget: usize) -> Result<Vec<Message>> {
        let mut stmt = self.0.prepare(
            "SELECT id, sender, content, in_context, created_at, images, '', '', '', channel
             FROM message WHERE thread_id = ?1 AND id < ?2 AND in_context = 1 ORDER BY id DESC",
        )?;
        let rows = stmt.query_map(params![thread, before], row)?;
        let mut history = Vec::new();
        let mut used = 0;
        for m in rows {
            let m = m?;
            used += crate::context::estimate_tokens(&m.content).max(1);
            history.push(m);
            if used > budget && history.len() >= 6 {
                break;
            }
        }
        history.reverse();
        self.with_calls(history, true)
    }

    pub fn latest_upload(&self, thread: i64, narrator: bool, through: Option<i64>) -> Result<Vec<String>> {
        use rusqlite::OptionalExtension;
        let paths: Option<String> = self
            .0
            .query_row(
                "SELECT images FROM message WHERE thread_id = ?1 AND id <= ?2 AND sender = 'user'
             AND images != '' AND (in_context = 1 OR (?3 AND channel = 'narrator')) ORDER BY id DESC LIMIT 1",
                params![thread, through.unwrap_or(i64::MAX), narrator],
                |r| r.get(0),
            )
            .optional()?;
        Ok(paths.unwrap_or_default().lines().map(str::to_owned).collect())
    }

    pub fn scene_history(&self, thread: i64, through: Option<i64>, narrator: bool) -> Result<Vec<Message>> {
        // 旁白预算最多 6000，每条至少计 16。另保留最近六条用于工具判断。
        let mut stmt = self.0.prepare(
            "SELECT id, sender, content, in_context, created_at, images, '', '', '', channel
             FROM message WHERE thread_id = ?1 AND id <= ?2 AND (in_context = 1 OR (?3 AND channel = 'narrator') OR id = ?4)
             ORDER BY id DESC LIMIT 376",
        )?;
        let mut rows = stmt.query_map(params![thread, through.unwrap_or(i64::MAX), narrator, through], row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        rows.reverse();
        self.with_calls(rows, true)
    }

    pub fn context_counts(&self, thread: i64, upto: i64) -> Result<(usize, usize, usize)> {
        Ok(self.0.query_row(
            "SELECT count(*), count(*) FILTER (WHERE id > ?2), count(*) FILTER (WHERE sender = 'user')
             FROM message WHERE thread_id = ?1 AND in_context = 1",
            params![thread, upto],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?)
    }

    pub fn digest_batch(&self, thread: i64) -> Result<Vec<Message>> {
        let mut stmt = self.0.prepare(
            "SELECT id, sender, content, in_context, created_at, images, '', '', '', channel
             FROM message WHERE thread_id = ?1 AND id > ?2 ORDER BY id LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![thread, self.digested(thread)?, crate::life::DIGEST_BATCH], row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        self.with_calls(crate::life::stretch(&rows, 0).to_vec(), true)
    }

    pub fn latest_time(&self, thread: i64) -> Result<i64> {
        Ok(self.0.query_row("SELECT coalesce((SELECT created_at FROM message WHERE thread_id = ?1 ORDER BY id DESC LIMIT 1), 0)", [thread], |r| r.get(0))?)
    }

    pub fn suggestion_history(&self, thread: i64) -> Result<Vec<Message>> {
        let mut stmt = self.0.prepare(
            "SELECT id, sender, content, in_context, created_at, '', '', '', '', channel
             FROM message WHERE thread_id = ?1 AND in_context = 1 ORDER BY id DESC LIMIT ?2",
        )?;
        let mut rows = stmt.query_map(params![thread, crate::suggest::RECENT], row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        rows.reverse();
        Ok(rows)
    }

    pub fn history_page(&self, thread: i64, before: Option<i64>, query: &str, limit: i64) -> Result<Vec<Message>> {
        let mut stmt = self.0.prepare(
            "SELECT id, sender, content, in_context, created_at, images, thinking, model, steps, channel
             FROM message WHERE thread_id = ?1 AND id < ?2 AND (?3 = '' OR instr(lower(content), lower(?3)) > 0)
             ORDER BY id DESC LIMIT ?4",
        )?;
        let args = params![thread, before.unwrap_or(i64::MAX), query, limit];
        let mut messages = stmt.query_map(args, row)?.collect::<rusqlite::Result<Vec<Message>>>()?;
        messages.reverse();
        self.with_calls(messages, false)
    }

    fn with_calls(&self, mut messages: Vec<Message>, context_only: bool) -> Result<Vec<Message>> {
        if messages.is_empty() {
            return Ok(messages);
        }
        let mut stmt = self.0.prepare(
            "SELECT t.message_id, t.name, t.args, CASE WHEN ?2 THEN substr(t.result,1,4096) ELSE t.result END, t.status, t.image, t.confirmed
             FROM tool_call t WHERE t.message_id IN (SELECT value FROM json_each(?1)) ORDER BY t.id",
        )?;
        let ids = serde_json::to_string(&messages.iter().map(|m| m.id).collect::<Vec<_>>())?;
        let calls = stmt.query_map(params![ids, context_only], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                ToolRecord { name: r.get(1)?, args: r.get(2)?, result: r.get(3)?, status: r.get(4)?, image: r.get(5)?, confirmed: r.get(6)? },
            ))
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
        let steps: Option<String> =
            rusqlite::OptionalExtension::optional(self.0.query_row("SELECT steps FROM message WHERE id = ?1", [message_id], |r| r.get(0)))?;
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

    /// 同一对话可并发多个帮手，只结算指定的任务。
    pub fn settle_delegate(&self, thread: i64, job_id: &str, outcome: &str) -> Result<Option<i64>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .0
            .query_row(
                "UPDATE tool_call SET result = result || ?3, status = ?4
             WHERE name = 'delegate' AND message_id IN (SELECT id FROM message WHERE thread_id = ?1)
               AND result LIKE 'Started in the background%' AND result NOT LIKE '%[Finished later:%'
               AND CASE WHEN json_valid(args) THEN json_extract(args, '$._job_id') END = ?2
             RETURNING message_id",
                params![
                    thread,
                    job_id,
                    format!("\n[Finished later: {outcome}]"),
                    match outcome {
                        "cancelled" => "cancelled",
                        "done" => "ok",
                        _ => "error",
                    }
                ],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// 后台画图完成（或失败）：把结果原地回挂到发起它的原消息上，不新建聊天消息。
    /// - 指定了 `anchor_message_id`（跳过模型直画 / 失败重画）时，若该消息仍在当前对话线里，直接追加一条工具记录到它下面；
    /// - 否则按 `job_id` 精准匹配原消息上未完成的 `generate_image` 占位记录并原地更新。
    ///
    /// 返回被更新/挂载的 `message_id`；未找到对应记录（例如原轮还没落库，或对话已被清空）返回 `Ok(None)`。
    pub fn settle_image(&self, thread: i64, job_id: Option<&str>, anchor_message_id: Option<i64>, record: &ToolRecord) -> Result<Option<i64>> {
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
        let Some((tool_id, message_id)) = self.find_pending_image(thread, job_id)? else {
            return Ok(None);
        };
        self.0.execute(
            "UPDATE tool_call SET args = ?2, result = ?3, status = ?4, image = ?5, confirmed = ?6 WHERE id = ?1",
            params![tool_id, record.args, record.result, record.status, record.image, record.confirmed as i64],
        )?;
        Ok(Some(message_id))
    }

    /// 用户在后台画图确认卡片上点了取消：原地把对应的占位记录改为 `cancelled`，返回所属 `message_id`。
    pub fn settle_image_declined(&self, thread: i64, job_id: Option<&str>) -> Result<Option<i64>> {
        let Some((tool_id, message_id)) = self.find_pending_image(thread, job_id)? else {
            return Ok(None);
        };
        self.0.execute("UPDATE tool_call SET status = 'cancelled', result = 'Cancelled by the user.' WHERE id = ?1", params![tool_id])?;
        Ok(Some(message_id))
    }

    /// 只更新同一任务的占位记录，未落库时由调用方等待后重试。
    fn find_pending_image(&self, thread: i64, job_id: Option<&str>) -> Result<Option<(i64, i64)>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .0
            .query_row(
                "SELECT t.id, t.message_id FROM tool_call t JOIN message m ON m.id = t.message_id
             WHERE m.thread_id = ?1 AND t.name = 'generate_image' AND t.image IS NULL
               AND (t.result LIKE 'Started in the background%' OR t.result LIKE 'Sent to the user for confirmation%')
               AND CASE WHEN json_valid(t.args) THEN json_extract(t.args, '$._job_id') END = ?2",
                params![thread, job_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// 整理进长期记忆整理到了哪条消息，没整理过是 0。
    pub fn digested(&self, thread: i64) -> Result<i64> {
        Ok(rusqlite::OptionalExtension::optional(self.0.query_row("SELECT upto FROM digest WHERE thread_id = ?1", [thread], |r| r.get(0)))?.unwrap_or(0))
    }

    pub fn set_digested(&self, thread: i64, upto: i64) -> Result<()> {
        self.0
            .execute("INSERT INTO digest(thread_id, upto) VALUES (?1, ?2) ON CONFLICT(thread_id) DO UPDATE SET upto = max(upto, ?2)", params![thread, upto])?;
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

    pub fn thread_counts(&self, thread: i64, after: i64, through: i64) -> Result<(usize, usize)> {
        Ok(self.0.query_row(
            "SELECT count(*), count(*) FILTER (WHERE id <= ?3) FROM message WHERE thread_id=?1 AND id>?2",
            params![thread, after, through],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    pub fn compact_target(&self, thread: i64, after: i64) -> Result<Option<i64>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .0
            .query_row(
                "SELECT id FROM message WHERE thread_id=?1 AND id>?2 AND in_context=1
             ORDER BY id DESC LIMIT 1 OFFSET ?3",
                params![thread, after, crate::memory::KEEP],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn uploads(&self, thread: i64) -> Result<Vec<Message>> {
        let mut stmt = self.0.prepare(
            "SELECT id, sender, '', in_context, created_at, images, '', '', '', channel
            FROM message WHERE thread_id=?1 AND images != '' ORDER BY id",
        )?;
        let rows = stmt.query_map([thread], row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 一共多少条消息（所有角色）。
    pub fn message_count(&self) -> Result<i64> {
        Ok(self.0.query_row("SELECT count(*) FROM message", [], |r| r.get(0))?)
    }

    /// 资料库只关心成功的产物，不加载工具结果正文。
    pub fn tool_calls(&self, thread: i64) -> Result<Vec<(i64, i64, ToolRecord)>> {
        let mut stmt = self.0.prepare(
            "SELECT t.message_id, t.created_at, t.name, t.args, '', t.status, t.image, t.confirmed
             FROM tool_call t JOIN message m ON m.id = t.message_id
             WHERE m.thread_id = ?1 AND t.status='ok' AND t.name IN ('generate_image','write_file','write_document','fetch_url') ORDER BY t.id",
        )?;
        let rows = stmt.query_map([thread], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                ToolRecord { name: r.get(2)?, args: r.get(3)?, result: r.get(4)?, status: r.get(5)?, image: r.get(6)?, confirmed: r.get(7)? },
            ))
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
        let tx = self.0.unchecked_transaction()?;
        self.insert_calls(message, calls)?;
        Ok(tx.commit()?)
    }

    fn insert_calls(&self, message: i64, calls: &[ToolRecord]) -> Result<()> {
        let mut stmt = self.0.prepare("INSERT INTO tool_call(message_id, name, args, result, status, image, confirmed) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")?;
        for c in calls {
            stmt.execute(params![message, c.name, c.args, c.result, c.status, c.image, c.confirmed])?;
        }
        Ok(())
    }

    pub fn save_reply(
        &self,
        thread: i64,
        channel: &str,
        model: String,
        outcome: crate::agent::Outcome,
        resolved: Option<(i64, usize, String)>,
    ) -> Result<Message> {
        let tx = self.0.unchecked_transaction()?;
        let text = if outcome.text.is_empty() { "（停止了）" } else { &outcome.text };
        let mut m = self.append_with(thread, "assistant", text, channel, channel == "role")?;
        self.insert_calls(m.id, &outcome.calls)?;
        for call in &outcome.calls {
            if let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.args) {
                if let Some(id) = args["_job_id"].as_str() {
                    tx.execute("DELETE FROM tool_intent WHERE id=?1 AND thread_id=?2 AND name=?3", params![id, thread, call.name])?;
                }
            }
        }
        self.set_model(m.id, &model)?;
        self.set_steps(m.id, &outcome.steps)?;
        self.set_thinking(m.id, &outcome.thinking)?;
        if let Some((mid, idx, note)) = resolved {
            self.resolve_step(mid, idx, &note)?;
        }
        tx.commit()?;
        m.model = model;
        m.steps = outcome.steps;
        m.thinking = outcome.thinking;
        m.tools = outcome.calls;
        Ok(m)
    }

    pub fn commit_digest(&self, thread: i64, last: i64, summary: Option<&str>) -> Result<()> {
        let tx = self.0.unchecked_transaction()?;
        self.set_digested(thread, last)?;
        if let Some(text) = summary {
            self.set_summary_text(thread, text)?;
        }
        Ok(tx.commit()?)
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

        db.add_tool_calls(
            m.id,
            &[ToolRecord { name: "generate_image".into(), args: "{}".into(), result: "boom".into(), status: "error".into(), image: None, confirmed: true }],
        )
        .unwrap();
        let res = db.resolve_tool_error(m.id, 0, "已重新发起画图").unwrap().unwrap();
        assert_eq!(res, "boom\n[已处理：已重新发起画图]");
        let h = db.history(t).unwrap();
        assert_eq!(h[0].steps, second);
        assert_eq!(h[0].tools[0].result, res);
    }

    #[test]
    fn failed_writes_roll_back_reply_and_digest() {
        let db = Db::memory().unwrap();
        let t = db.main_thread("r").unwrap();
        let call = ToolRecord { name: "write_file".into(), args: "{}".into(), result: "ok".into(), status: "invalid".into(), image: None, confirmed: true };
        let outcome = crate::agent::Outcome { text: "done".into(), calls: vec![call], ..Default::default() };
        assert!(db.save_reply(t, "role", "m".into(), outcome, None).is_err());
        assert!(db.history(t).unwrap().is_empty());
        db.0.execute_batch("CREATE TRIGGER fault BEFORE INSERT ON summary BEGIN SELECT RAISE(ABORT,'fault'); END;").unwrap();
        assert!(db.commit_digest(t, 5, Some("new")).is_err());
        assert_eq!(db.digested(t).unwrap(), 0);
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
    fn regenerated_reply_keeps_the_original_and_rejects_stale_requests() {
        let mut db = Db::memory().unwrap();
        let thread = db.main_thread("r").unwrap();
        let old = db.append(thread, "assistant", "旧回答").unwrap();
        let new = db.replace_reply(thread, old.id, "新回答", "m").unwrap();
        assert!(db.replace_reply(thread, old.id, "过期", "m").is_err());
        let rows = db.history(thread).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(!rows[0].in_context && new.in_context);
        assert_eq!(rows[0].content, "旧回答");
    }

    #[test]
    fn bounded_history_keeps_visible_context_and_digest_order() {
        let db = Db::memory().unwrap();
        let t = db.main_thread("a").unwrap();
        for _ in 0..20 {
            db.append(t, "user", "甲乙丙").unwrap();
            db.append_with(t, "user", "旁白", "narrator", false).unwrap();
        }
        let recent = db.context_history(t, i64::MAX, 4).unwrap();
        assert_eq!(recent.len(), 6);
        assert_eq!(db.context_counts(t, 20).unwrap(), (20, 10, 20));
        assert_eq!(recent.last().unwrap().id, 39);
        db.set_images(1, &["old.png".into()]).unwrap();
        db.set_images(40, &["narrator.png".into()]).unwrap();
        assert_eq!(db.uploads(t).unwrap().len(), 2);
        assert_eq!(db.thread_counts(t, 10, 20).unwrap(), (30, 10));
        assert_eq!(db.compact_target(t, 0).unwrap(), Some(31));
        assert_eq!(db.latest_upload(t, false, None).unwrap(), ["old.png"]);
        assert_eq!(db.latest_upload(t, true, None).unwrap(), ["narrator.png"]);
        assert_eq!(db.scene_history(t, Some(10), false).unwrap().last().unwrap().id, 10);
        db.set_digested(t, 35).unwrap();
        assert_eq!(db.digest_batch(t).unwrap()[0].id, 36);
        assert_eq!(db.latest_time(t).unwrap(), db.history(t).unwrap().last().unwrap().created_at);
    }

    #[test]
    #[ignore = "manual synthetic history benchmark"]
    fn synthetic_history_benchmark() {
        let db = Db::memory().unwrap();
        let thread = db.main_thread("bench").unwrap();
        let tx = db.0.unchecked_transaction().unwrap();
        for n in 0..10000 {
            db.append(thread, "user", &format!("合成消息 {n}")).unwrap();
        }
        tx.commit().unwrap();
        let start = std::time::Instant::now();
        let page = db.history_page(thread, None, "", 100).unwrap();
        assert_eq!(page.len(), 100);
        let first = start.elapsed();
        let start = std::time::Instant::now();
        assert_eq!(db.history_page(thread, None, "消息 1212", 100).unwrap().len(), 1);
        eprintln!("10k in-memory rows: page {first:?}, search {:?}", start.elapsed());
    }

    #[test]
    fn pages_preserve_order_and_search_across_boundaries() {
        let db = Db::memory().unwrap();
        let t = db.main_thread("a").unwrap();
        let first = db.append(t, "user", "茶 A%").unwrap();
        let second = db.append(t, "assistant", "茶 B").unwrap();
        db.append(t, "user", "C").unwrap();
        let page = db.history_page(t, None, "", 2).unwrap();
        assert_eq!(page.len(), 2);
        assert_eq!(page[0].id, second.id);
        assert_eq!(db.history_page(t, Some(second.id), "", 2).unwrap()[0].id, first.id);
        assert_eq!(db.history_page(t, None, "茶 a%", 1).unwrap()[0].id, first.id);
        assert!(db.history_page(t, Some(first.id), "", 2).unwrap().is_empty());
        db.set_in_context(second.id, false).unwrap();
        let recent = db.suggestion_history(t).unwrap();
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].id, first.id);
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
        let rec = |name: &str, status: &str| ToolRecord {
            name: name.into(),
            args: "{}".into(),
            result: "r".into(),
            status: status.into(),
            image: None,
            confirmed: name == "read_file",
        };
        db.add_tool_calls(h[1].id, &[rec("read_file", "ok"), rec("fetch_url", "error")]).unwrap();
        let h = db.history(a).unwrap();
        assert!(h[0].tools.is_empty());
        assert_eq!(h[1].tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["read_file", "fetch_url"]);
        assert!(db.add_tool_calls(h[1].id, &[rec("x", "weird")]).is_err());
    }

    #[test]
    fn unfinished_tool_intent_is_visible_once() {
        let mut db = Db::memory().unwrap();
        let t = db.main_thread("r").unwrap();
        db.record_intent(t, "write_file", "{}").unwrap();
        assert_eq!(db.recover_jobs().unwrap(), 1);
        assert_eq!(db.recover_jobs().unwrap(), 0);
        assert!(db.history(t).unwrap()[0].tools[0].result.contains("结果未知"));
    }

    #[test]
    fn interrupted_jobs_are_reconciled_once_without_replay() {
        let path = std::env::temp_dir().join(format!("{}.sqlite", uuid::Uuid::new_v4()));
        let db = Db::open(&path).unwrap();
        let t = db.main_thread("a").unwrap();
        let m = db.append(t, "assistant", "working").unwrap();
        let job = crate::background::Job::Task { local_only: false, task: "test".into(), job_id: "a".into() };
        db.track_job("a", &job, false).unwrap();
        assert!(db.begin_job(&job).unwrap());
        assert!(!db.begin_job(&job).unwrap());
        let waiting = crate::background::Job::Task { local_only: false, task: "wait".into(), job_id: "b".into() };
        db.track_job("a", &waiting, false).unwrap();
        db.add_tool_calls(
            m.id,
            &[ToolRecord {
                name: "delegate".into(),
                args: r#"{"_job_id":"b"}"#.into(),
                result: "Started in the background.".into(),
                status: "ok".into(),
                image: None,
                confirmed: false,
            }],
        )
        .unwrap();
        db.append(t, "user", "later").unwrap();
        drop(db);
        let mut db = Db::open(&path).unwrap();
        assert_eq!(db.recover_jobs().unwrap(), 2);
        assert_eq!(db.recover_jobs().unwrap(), 0);
        let h = db.history(t).unwrap();
        assert_eq!(h[0].tools[0].status, "cancelled");
        assert_eq!(h[0].tools[1].status, "error");
        assert!(h[1].tools.is_empty());
        drop(db);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn delegate_cancellation_is_scoped_and_final() {
        let db = Db::memory().unwrap();
        let t = db.main_thread("a").unwrap();
        let m = db.append(t, "assistant", "正在查").unwrap();
        for id in ["a", "b"] {
            db.add_tool_calls(
                m.id,
                &[ToolRecord {
                    name: "delegate".into(),
                    args: serde_json::json!({"_job_id": id}).to_string(),
                    result: "Started in the background.".into(),
                    status: "ok".into(),
                    image: None,
                    confirmed: true,
                }],
            )
            .unwrap();
        }
        assert_eq!(db.settle_delegate(t, "a", "cancelled").unwrap(), Some(m.id));
        assert_eq!(db.settle_delegate(t, "a", "done").unwrap(), None);
        let history = db.history(t).unwrap();
        assert_eq!(history[0].tools[0].status, "cancelled");
        assert_eq!(history[0].tools[1].status, "ok");
    }

    #[test]
    fn settle_image_updates_original_message_or_anchor_without_inserting_chat() {
        let db = Db::memory().unwrap();
        let t = db.main_thread("2b").unwrap();
        let m1 = db.append(t, "assistant", "我先去画这张。").unwrap();
        let make = |prompt: &str| ToolRecord {
            name: "generate_image".into(),
            args: serde_json::json!({"prompt": "same", "_job_id": prompt, "prompt_zh": "旧图"}).to_string(),
            result: "Sent to the user for confirmation; it will be drawn in the background.".into(),
            status: "ok".into(),
            image: None,
            confirmed: false,
        };
        db.add_tool_calls(m1.id, &[make("prompt A"), make("prompt B")]).unwrap();
        // 中途又聊了新消息
        let m2 = db.append(t, "user", "继续聊别的").unwrap();
        let m3 = db.append(t, "assistant", "嗯，你说。").unwrap();

        assert_eq!(db.settle_image_declined(t, Some("missing")).unwrap(), None);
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
