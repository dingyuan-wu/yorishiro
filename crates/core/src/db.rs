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
"];

#[derive(Debug, Clone, Serialize)]
pub struct Message {
    pub id: i64,
    pub sender: String,
    pub content: String,
    pub in_context: bool,
    pub created_at: i64,
}

pub struct Db(Connection);

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        Self::init(Connection::open(path)?)
    }

    pub fn memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        let done: usize = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(done) {
            conn.execute_batch(&format!("BEGIN; {sql} PRAGMA user_version = {}; COMMIT;", i + 1))?;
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

    pub fn append(&self, thread: i64, sender: &str, content: &str) -> Result<Message> {
        Ok(self.0.query_row(
            "INSERT INTO message(thread_id, sender, content) VALUES (?1, ?2, ?3)
             RETURNING id, sender, content, in_context, created_at",
            params![thread, sender, content],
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
            "SELECT id, sender, content, in_context, created_at
             FROM message WHERE thread_id = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map([thread], row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<Message> {
    Ok(Message {
        id: r.get(0)?,
        sender: r.get(1)?,
        content: r.get(2)?,
        in_context: r.get(3)?,
        created_at: r.get(4)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(h[0].in_context && h[0].created_at > 0);
        assert!(db.append(a, "system", "x").is_err(), "sender 受约束");

        db.set_in_context(h[1].id, false).unwrap();
        assert!(!db.history(a).unwrap()[1].in_context);
        assert!(db.set_in_context(9999, false).is_err());
    }
}
