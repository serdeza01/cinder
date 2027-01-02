//! Local SQLite database: seen messages, previous versions and deletions.
//!
//! Only what Discord sent is stored (never the "decorated" content shown
//! in Phoenix).

use std::path::Path;
use std::sync::Mutex;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

use crate::util::{now_secs, snowflake};

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS messages (
    id          INTEGER PRIMARY KEY,
    channel_id  INTEGER NOT NULL,
    content     TEXT    NOT NULL,
    json        TEXT    NOT NULL,
    seen_at     INTEGER NOT NULL,
    deleted_at  INTEGER
);
CREATE INDEX IF NOT EXISTS messages_channel ON messages(channel_id, id);
CREATE TABLE IF NOT EXISTS edits (
    seq         INTEGER PRIMARY KEY AUTOINCREMENT,
    message_id  INTEGER NOT NULL,
    content     TEXT    NOT NULL,
    edited_at   INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS edits_message ON edits(message_id, seq);
CREATE TABLE IF NOT EXISTS renamed_groups (
    channel_id  INTEGER PRIMARY KEY
);
CREATE TABLE IF NOT EXISTS names (
    user_id     INTEGER NOT NULL,
    name        TEXT    NOT NULL,
    first_seen  INTEGER NOT NULL,
    PRIMARY KEY (user_id, name)
);
"#;

/// Which kept messages to list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    All,
    Deleted,
    Edited,
}

/// A search among the kept messages (see [`Store::find`]).
pub struct Find<'a> {
    pub query: &'a str,
    pub kind: Kind,
    /// Only messages older than this one (the next page).
    pub before: Option<u64>,
    pub limit: usize,
}

#[derive(Debug, Clone)]
pub struct Stored {
    pub id: u64,
    pub channel_id: u64,
    pub content: String,
    pub json: Value,
    pub deleted: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Observed {
    Inserted,
    Unchanged,
    Edited {
        old: String,
    },
    /// Unknown and incomplete message (e.g. partial update): nothing stored.
    Skipped,
    /// Already marked as deleted: left untouched.
    Deleted,
}

pub struct Store {
    conn: Mutex<Connection>,
}

impl Store {
    /// After a crash (safe mode): the database lock works again.
    pub fn clear_poison(&self) {
        self.conn.clear_poison();
    }

    pub fn open(path: &Path) -> Result<Self> {
        Self::init(Connection::open(path)?)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    pub fn get(&self, id: u64) -> Result<Option<Stored>> {
        let conn = self.conn.lock().unwrap();
        get_in(&conn, id)
    }

    /// Stores a received message (gateway or API) and detects edits.
    pub fn observe(&self, msg: &Value) -> Result<Observed> {
        let Some(id) = snowflake(&msg["id"]) else { return Ok(Observed::Skipped) };
        let content = msg.get("content").and_then(Value::as_str);
        let conn = self.conn.lock().unwrap();
        let now = now_secs();

        match get_in(&conn, id)? {
            Some(stored) if stored.deleted => Ok(Observed::Deleted),
            Some(stored) => {
                let merged = merge(&stored.json, msg);
                match content {
                    Some(new) if new != stored.content => {
                        conn.execute(
                            "INSERT INTO edits (message_id, content, edited_at) VALUES (?1, ?2, ?3)",
                            params![id as i64, stored.content, now],
                        )?;
                        conn.execute(
                            "UPDATE messages SET content = ?2, json = ?3 WHERE id = ?1",
                            params![id as i64, new, merged.to_string()],
                        )?;
                        Ok(Observed::Edited { old: stored.content })
                    }
                    _ => {
                        conn.execute(
                            "UPDATE messages SET json = ?2 WHERE id = ?1",
                            params![id as i64, merged.to_string()],
                        )?;
                        Ok(Observed::Unchanged)
                    }
                }
            }
            None => {
                let (Some(channel_id), Some(content)) = (snowflake(&msg["channel_id"]), content) else {
                    return Ok(Observed::Skipped);
                };
                if msg.get("author").is_none() {
                    return Ok(Observed::Skipped);
                }
                conn.execute(
                    "INSERT OR IGNORE INTO messages (id, channel_id, content, json, seen_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![id as i64, channel_id as i64, content, msg.to_string(), now],
                )?;
                Ok(Observed::Inserted)
            }
        }
    }

    /// Previous versions of the message, oldest first.
    pub fn history(&self, id: u64) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare_cached("SELECT content FROM edits WHERE message_id = ?1 ORDER BY seq")?;
        let rows = stmt.query_map(params![id as i64], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Previous versions of the message with when they were replaced (unix
    /// seconds), oldest first.
    pub fn history_times(&self, id: u64) -> Result<Vec<(String, i64)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt =
            conn.prepare_cached("SELECT content, edited_at FROM edits WHERE message_id = ?1 ORDER BY seq")?;
        let rows = stmt.query_map(params![id as i64], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Among these messages, those kept after a deletion or with previous
    /// versions: id → (deleted, number of previous versions). For the tags
    /// of the layer over Discord (Windows only for now).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn kept_among(&self, ids: &[u64]) -> Result<std::collections::HashMap<u64, (bool, usize)>> {
        let mut out = std::collections::HashMap::new();
        if ids.is_empty() {
            return Ok(out);
        }
        let conn = self.conn.lock().unwrap();
        let marks = vec!["?"; ids.len()].join(",");
        let sql = format!(
            "SELECT m.id, m.deleted_at IS NOT NULL, (SELECT COUNT(*) FROM edits e WHERE e.message_id = m.id) \
             FROM messages m WHERE m.id IN ({marks})"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(ids.iter().map(|id| *id as i64)), |r| {
            Ok((r.get::<_, i64>(0)? as u64, r.get::<_, bool>(1)?, r.get::<_, i64>(2)? as usize))
        })?;
        for row in rows {
            let (id, deleted, edits) = row?;
            if deleted || edits > 0 {
                out.insert(id, (deleted, edits));
            }
        }
        Ok(out)
    }

    /// Marks the message as deleted and returns it (if it was known).
    pub fn mark_deleted(&self, id: u64) -> Result<Option<Stored>> {
        let conn = self.conn.lock().unwrap();
        let Some(mut stored) = get_in(&conn, id)? else { return Ok(None) };
        if !stored.deleted {
            conn.execute("UPDATE messages SET deleted_at = ?2 WHERE id = ?1", params![id as i64, now_secs()])?;
            stored.deleted = true;
        }
        Ok(Some(stored))
    }

    /// Deleted messages of a channel whose id is in `[lo, hi]` (optional bounds).
    pub fn deleted_in_range(
        &self,
        channel_id: u64,
        lo: Option<u64>,
        hi: Option<u64>,
        limit: usize,
    ) -> Result<Vec<Stored>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare_cached(
            "SELECT id, channel_id, content, json, deleted_at FROM messages
             WHERE channel_id = ?1 AND deleted_at IS NOT NULL AND id >= ?2 AND id <= ?3
             ORDER BY id DESC LIMIT ?4",
        )?;
        let rows = stmt.query_map(
            params![
                channel_id as i64,
                lo.map(|v| v as i64).unwrap_or(0),
                hi.map(|v| v as i64).unwrap_or(i64::MAX),
                limit as i64
            ],
            row_to_stored,
        )?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Messages with a history (deleted or edited), optionally from one channel.
    /// Returns (message, has previous versions).
    pub fn logged(&self, channel_id: Option<u64>, limit: usize) -> Result<Vec<(Stored, bool)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare_cached(
            "SELECT m.id, m.channel_id, m.content, m.json, m.deleted_at,
                    EXISTS (SELECT 1 FROM edits e WHERE e.message_id = m.id)
             FROM messages m
             WHERE (?1 IS NULL OR m.channel_id = ?1)
               AND (m.deleted_at IS NOT NULL OR m.id IN (SELECT message_id FROM edits))
             ORDER BY m.id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![channel_id.map(|c| c as i64), limit as i64], |r| {
            Ok((row_to_stored(r)?, r.get::<_, bool>(5)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Deleted and edited messages, newest first: those whose text (or an
    /// earlier version) contains `query`, of one kind, older than `before`.
    /// Each comes with whether it was edited.
    pub fn find(&self, f: &Find<'_>) -> Result<Vec<(Stored, bool)>> {
        let conn = self.conn.lock().unwrap();
        let pattern = format!("%{}%", f.query.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
        let kind = match f.kind {
            Kind::All => 0,
            Kind::Deleted => 1,
            Kind::Edited => 2,
        };
        let mut stmt = conn.prepare_cached(
            "SELECT m.id, m.channel_id, m.content, m.json, m.deleted_at,
                    EXISTS (SELECT 1 FROM edits e WHERE e.message_id = m.id)
             FROM messages m
             WHERE (m.deleted_at IS NOT NULL OR m.id IN (SELECT message_id FROM edits))
               AND (?1 = '%%' OR m.content LIKE ?1 ESCAPE '\\'
                    OR m.id IN (SELECT message_id FROM edits WHERE content LIKE ?1 ESCAPE '\\'))
               AND (?3 = 0 OR (?3 = 1 AND m.deleted_at IS NOT NULL)
                    OR (?3 = 2 AND m.id IN (SELECT message_id FROM edits)))
               AND (?4 IS NULL OR m.id < ?4)
             ORDER BY m.id DESC LIMIT ?2",
        )?;
        let before = f.before.map(|b| b as i64);
        let rows = stmt.query_map(params![pattern, f.limit as i64, kind, before], |r| {
            Ok((row_to_stored(r)?, r.get::<_, bool>(5)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Forgets a message and its previous versions. Returns what it was.
    pub fn forget(&self, id: u64) -> Result<Option<(Stored, bool)>> {
        let conn = self.conn.lock().unwrap();
        let Some(stored) = get_in(&conn, id)? else { return Ok(None) };
        let had_edits = conn.execute("DELETE FROM edits WHERE message_id = ?1", params![id as i64])? > 0;
        conn.execute("DELETE FROM messages WHERE id = ?1", params![id as i64])?;
        Ok(Some((stored, had_edits)))
    }

    /// Messages kept for their history: (deleted, edited and not deleted).
    pub fn counts(&self) -> Result<(u64, u64)> {
        let conn = self.conn.lock().unwrap();
        let deleted: i64 =
            conn.query_row("SELECT COUNT(*) FROM messages WHERE deleted_at IS NOT NULL", [], |r| r.get(0))?;
        let edited: i64 = conn.query_row(
            "SELECT COUNT(DISTINCT e.message_id) FROM edits e JOIN messages m ON m.id = e.message_id \
             WHERE m.deleted_at IS NULL",
            [],
            |r| r.get(0),
        )?;
        Ok((deleted as u64, edited as u64))
    }

    /// Remembers a name someone uses (username or display name). Returns
    /// `true` when it is new for them.
    pub fn record_name(&self, user_id: u64, name: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let added = conn.execute(
            "INSERT OR IGNORE INTO names (user_id, name, first_seen) VALUES (?1, ?2, ?3)",
            params![user_id as i64, name, now_secs()],
        )?;
        Ok(added > 0)
    }

    /// Names someone used, oldest first.
    pub fn names(&self, user_id: u64) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare_cached("SELECT name FROM names WHERE user_id = ?1 ORDER BY first_seen, rowid")?;
        let rows = stmt.query_map(params![user_id as i64], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Group DMs whose name shown in Phoenix was changed (typing) and not yet
    /// restored: used to fix the display after a crash.
    pub fn set_group_renamed(&self, channel_id: u64, renamed: bool) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        if renamed {
            conn.execute("INSERT OR IGNORE INTO renamed_groups (channel_id) VALUES (?1)", params![channel_id as i64])?;
        } else {
            conn.execute("DELETE FROM renamed_groups WHERE channel_id = ?1", params![channel_id as i64])?;
        }
        Ok(())
    }

    pub fn renamed_groups(&self) -> Result<Vec<u64>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare_cached("SELECT channel_id FROM renamed_groups")?;
        let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
        Ok(rows.map(|r| r.map(|v| v as u64)).collect::<Result<_, _>>()?)
    }

    /// Deletes old messages. Returns the number of deleted rows.
    pub fn prune(&self, retention_days: u32, log_retention_days: u32) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let now = now_secs();
        let plain_cutoff = now - i64::from(retention_days) * 86_400;
        let log_cutoff = now - i64::from(log_retention_days) * 86_400;
        let mut n = conn.execute(
            "DELETE FROM messages WHERE deleted_at IS NULL AND seen_at < ?1
             AND id NOT IN (SELECT message_id FROM edits)",
            params![plain_cutoff],
        )?;
        n += conn.execute(
            "DELETE FROM edits WHERE message_id IN (SELECT id FROM messages WHERE seen_at < ?1)",
            params![log_cutoff],
        )?;
        n += conn.execute("DELETE FROM messages WHERE seen_at < ?1", params![log_cutoff])?;
        Ok(n)
    }
}

fn get_in(conn: &Connection, id: u64) -> Result<Option<Stored>> {
    let mut stmt =
        conn.prepare_cached("SELECT id, channel_id, content, json, deleted_at FROM messages WHERE id = ?1")?;
    Ok(stmt.query_row(params![id as i64], row_to_stored).optional()?)
}

fn row_to_stored(r: &rusqlite::Row<'_>) -> rusqlite::Result<Stored> {
    let json: String = r.get(3)?;
    Ok(Stored {
        id: r.get::<_, i64>(0)? as u64,
        channel_id: r.get::<_, i64>(1)? as u64,
        content: r.get(2)?,
        json: serde_json::from_str(&json).unwrap_or(Value::Null),
        deleted: r.get::<_, Option<i64>>(4)?.is_some(),
    })
}

/// Shallow merge: fields of `patch` replace those of `base`.
fn merge(base: &Value, patch: &Value) -> Value {
    match (base, patch) {
        (Value::Object(b), Value::Object(p)) => {
            let mut out = b.clone();
            for (k, v) in p {
                out.insert(k.clone(), v.clone());
            }
            Value::Object(out)
        }
        _ => patch.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn msg(id: &str, content: &str) -> Value {
        json!({"id": id, "channel_id": "10", "content": content, "author": {"id": "5", "username": "bob"}})
    }

    #[test]
    fn tells_which_messages_were_kept() {
        let store = Store::open_in_memory().unwrap();
        store.observe(&msg("100", "first")).unwrap();
        store.observe(&msg("100", "second")).unwrap();
        store.observe(&msg("101", "plain")).unwrap();
        store.observe(&msg("102", "gone")).unwrap();
        store.mark_deleted(102).unwrap();
        let kept = store.kept_among(&[100, 101, 102, 999]).unwrap();
        assert_eq!(kept.get(&100), Some(&(false, 1)));
        assert_eq!(kept.get(&102), Some(&(true, 0)));
        assert!(!kept.contains_key(&101) && !kept.contains_key(&999));
        assert!(store.kept_among(&[]).unwrap().is_empty());
        let times = store.history_times(100).unwrap();
        assert_eq!(times.len(), 1);
        assert_eq!(times[0].0, "first");
        assert!(times[0].1 > 1_700_000_000);
    }

    #[test]
    fn records_edits_and_deletes() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(store.observe(&msg("100", "salut")).unwrap(), Observed::Inserted);
        assert_eq!(store.observe(&msg("100", "salut")).unwrap(), Observed::Unchanged);
        assert_eq!(store.observe(&msg("100", "salut toi")).unwrap(), Observed::Edited { old: "salut".into() });
        store.observe(&msg("100", "bye")).unwrap();
        assert_eq!(store.history(100).unwrap(), vec!["salut".to_string(), "salut toi".to_string()]);

        // Partial update (embed): not an edit.
        assert_eq!(store.observe(&json!({"id": "100", "embeds": []})).unwrap(), Observed::Unchanged);

        let deleted = store.mark_deleted(100).unwrap().unwrap();
        assert!(deleted.deleted);
        assert_eq!(deleted.content, "bye");
        assert_eq!(store.observe(&msg("100", "zzz")).unwrap(), Observed::Deleted);

        store.observe(&msg("200", "autre")).unwrap();
        store.mark_deleted(200).unwrap();
        let all = store.deleted_in_range(10, None, None, 10).unwrap();
        assert_eq!(all.iter().map(|s| s.id).collect::<Vec<_>>(), vec![200, 100]);
        let some = store.deleted_in_range(10, Some(150), None, 10).unwrap();
        assert_eq!(some.len(), 1);
    }

    #[test]
    fn unknown_partial_update_is_skipped() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(store.observe(&json!({"id": "1", "channel_id": "2"})).unwrap(), Observed::Skipped);
        assert!(store.mark_deleted(1).unwrap().is_none());
    }
}
