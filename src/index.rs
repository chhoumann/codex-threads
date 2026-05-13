use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use rusqlite::{Connection, OptionalExtension, params};

use crate::model::{
    MessageContextReport, MessageSearchHit, MessageSearchReport, NormalizedMessage, ParsedThread,
    ResolveReport, ThreadReadReport, ThreadSummary,
};

pub struct ThreadIndex {
    conn: Connection,
}

#[derive(Debug, Clone)]
pub struct IndexedFileState {
    pub path: String,
    pub size: u64,
    pub mtime_secs: i64,
}

impl ThreadIndex {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let conn =
            Connection::open(path).with_context(|| format!("failed to open {}", path.display()))?;
        let index = Self { conn };
        index.init()?;
        Ok(index)
    }

    fn init(&self) -> Result<()> {
        self.conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA foreign_keys = ON;

            CREATE TABLE IF NOT EXISTS metadata (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS threads (
                thread_id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                updated_at TEXT,
                source_kind TEXT NOT NULL,
                path TEXT NOT NULL UNIQUE,
                cwd TEXT,
                session_timestamp TEXT,
                originator TEXT,
                source TEXT,
                cli_version TEXT,
                message_count INTEGER NOT NULL,
                user_message_count INTEGER NOT NULL,
                assistant_message_count INTEGER NOT NULL,
                file_size INTEGER NOT NULL,
                file_mtime_secs INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS messages (
                message_id TEXT PRIMARY KEY,
                thread_id TEXT NOT NULL,
                ordinal INTEGER NOT NULL,
                role TEXT NOT NULL,
                timestamp TEXT,
                text TEXT NOT NULL,
                preview TEXT NOT NULL,
                FOREIGN KEY(thread_id) REFERENCES threads(thread_id) ON DELETE CASCADE
            );

            CREATE INDEX IF NOT EXISTS idx_threads_updated_at ON threads(updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_messages_thread_ordinal ON messages(thread_id, ordinal);

            CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts
            USING fts5(
                message_id UNINDEXED,
                thread_id UNINDEXED,
                role UNINDEXED,
                title,
                text,
                tokenize = 'unicode61'
            );
            "#,
        )?;
        Ok(())
    }

    pub fn rebuild(&self) -> Result<()> {
        self.conn.execute_batch(
            r#"
            DELETE FROM messages_fts;
            DELETE FROM messages;
            DELETE FROM threads;
            DELETE FROM metadata;
            "#,
        )?;
        Ok(())
    }

    pub fn indexed_files(&self) -> Result<HashMap<String, IndexedFileState>> {
        let mut stmt = self
            .conn
            .prepare("SELECT path, file_size, file_mtime_secs FROM threads")?;
        let rows = stmt.query_map([], |row| {
            Ok(IndexedFileState {
                path: row.get(0)?,
                size: row.get::<_, i64>(1)? as u64,
                mtime_secs: row.get(2)?,
            })
        })?;

        let mut files = HashMap::new();
        for row in rows {
            let state = row?;
            files.insert(state.path.clone(), state);
        }
        Ok(files)
    }

    pub fn upsert_thread(
        &mut self,
        parsed: &ParsedThread,
        file_size: u64,
        file_mtime_secs: i64,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        let existing_thread_id_for_path = tx
            .query_row(
                "SELECT thread_id FROM threads WHERE path = ?1",
                params![parsed.path],
                |row| row.get::<_, String>(0),
            )
            .optional()?;

        if let Some(existing_thread_id) = existing_thread_id_for_path {
            if existing_thread_id != parsed.thread_id {
                tx.execute(
                    "DELETE FROM messages_fts WHERE thread_id = ?1",
                    params![existing_thread_id],
                )?;
                tx.execute(
                    "DELETE FROM threads WHERE thread_id = ?1",
                    params![existing_thread_id],
                )?;
            }
        }

        let user_message_count = parsed
            .messages
            .iter()
            .filter(|msg| msg.role == "user")
            .count();
        let assistant_message_count = parsed
            .messages
            .iter()
            .filter(|msg| msg.role == "assistant")
            .count();

        tx.execute(
            r#"
            INSERT INTO threads (
                thread_id, title, updated_at, source_kind, path, cwd, session_timestamp,
                originator, source, cli_version, message_count, user_message_count,
                assistant_message_count, file_size, file_mtime_secs
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
            ON CONFLICT(thread_id) DO UPDATE SET
                title = excluded.title,
                updated_at = excluded.updated_at,
                source_kind = excluded.source_kind,
                path = excluded.path,
                cwd = excluded.cwd,
                session_timestamp = excluded.session_timestamp,
                originator = excluded.originator,
                source = excluded.source,
                cli_version = excluded.cli_version,
                message_count = excluded.message_count,
                user_message_count = excluded.user_message_count,
                assistant_message_count = excluded.assistant_message_count,
                file_size = excluded.file_size,
                file_mtime_secs = excluded.file_mtime_secs
            "#,
            params![
                parsed.thread_id,
                parsed.title,
                parsed.updated_at,
                parsed.source_kind,
                parsed.path,
                parsed.cwd,
                parsed.session_timestamp,
                parsed.originator,
                parsed.source,
                parsed.cli_version,
                parsed.messages.len() as i64,
                user_message_count as i64,
                assistant_message_count as i64,
                file_size as i64,
                file_mtime_secs,
            ],
        )?;

        tx.execute(
            "DELETE FROM messages WHERE thread_id = ?1",
            params![parsed.thread_id],
        )?;
        tx.execute(
            "DELETE FROM messages_fts WHERE thread_id = ?1",
            params![parsed.thread_id],
        )?;

        {
            let mut insert_message = tx.prepare(
                r#"
                INSERT INTO messages (message_id, thread_id, ordinal, role, timestamp, text, preview)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                "#,
            )?;
            let mut insert_message_fts = tx.prepare(
                r#"
                INSERT INTO messages_fts (message_id, thread_id, role, title, text)
                VALUES (?1, ?2, ?3, ?4, ?5)
                "#,
            )?;

            for message in &parsed.messages {
                insert_message
                    .execute(params![
                        message.message_id,
                        message.thread_id,
                        message.ordinal as i64,
                        message.role,
                        message.timestamp,
                        message.text,
                        message.preview,
                    ])
                    .with_context(|| {
                        format!(
                            "failed to index message {} from {}",
                            message.message_id, parsed.path
                        )
                    })?;
                insert_message_fts
                    .execute(params![
                        message.message_id,
                        message.thread_id,
                        message.role,
                        parsed.title,
                        message.text,
                    ])
                    .with_context(|| {
                        format!(
                            "failed to index message FTS row {} from {}",
                            message.message_id, parsed.path
                        )
                    })?;
            }
        }

        tx.commit()?;
        Ok(())
    }

    pub fn remove_missing_paths(&self, live_paths: &HashSet<String>) -> Result<usize> {
        let indexed = self.indexed_files()?;
        let mut removed = 0;
        for path in indexed.keys().filter(|path| !live_paths.contains(*path)) {
            removed += self
                .conn
                .execute("DELETE FROM threads WHERE path = ?1", params![path])?;
        }
        Ok(removed)
    }

    pub fn set_metadata(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            r#"
            INSERT INTO metadata (key, value) VALUES (?1, ?2)
            ON CONFLICT(key) DO UPDATE SET value = excluded.value
            "#,
            params![key, value],
        )?;
        Ok(())
    }

    pub fn get_metadata(&self, key: &str) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT value FROM metadata WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn counts(&self) -> Result<(usize, usize)> {
        let thread_count = self
            .conn
            .query_row("SELECT COUNT(*) FROM threads", [], |row| {
                row.get::<_, i64>(0)
            })? as usize;
        let message_count = self
            .conn
            .query_row("SELECT COUNT(*) FROM messages", [], |row| {
                row.get::<_, i64>(0)
            })? as usize;
        Ok((thread_count, message_count))
    }

    pub fn list_threads(&self, limit: usize) -> Result<Vec<ThreadSummary>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT thread_id, title, updated_at, source_kind, path, cwd,
                   message_count, user_message_count, assistant_message_count
            FROM threads
            ORDER BY COALESCE(updated_at, session_timestamp) DESC, thread_id DESC
            LIMIT ?1
            "#,
        )?;
        map_thread_rows(&mut stmt, params![limit as i64])
    }

    pub fn resolve_threads(&self, query: &str, limit: usize) -> Result<ResolveReport> {
        if let Some(summary) = self.get_thread(query)? {
            return Ok(ResolveReport {
                query: query.to_string(),
                resolved: true,
                resolved_thread_id: Some(summary.thread_id.clone()),
                matches: vec![summary],
            });
        }

        let like = format!("%{}%", query.to_lowercase());
        let mut stmt = self.conn.prepare(
            r#"
            SELECT thread_id, title, updated_at, source_kind, path, cwd,
                   message_count, user_message_count, assistant_message_count
            FROM threads
            WHERE LOWER(title) LIKE ?1
            ORDER BY COALESCE(updated_at, session_timestamp) DESC, thread_id DESC
            LIMIT ?2
            "#,
        )?;
        let mut matches = map_thread_rows(&mut stmt, params![like, limit as i64])?;

        if matches.is_empty() {
            let query_expr = build_match_query(query);
            if let Some(query_expr) = query_expr {
                let mut stmt = self.conn.prepare(
                    r#"
                    SELECT DISTINCT t.thread_id, t.title, t.updated_at, t.source_kind, t.path, t.cwd,
                                    t.message_count, t.user_message_count, t.assistant_message_count
                    FROM messages_fts f
                    JOIN threads t ON t.thread_id = f.thread_id
                    WHERE messages_fts MATCH ?1
                    ORDER BY COALESCE(t.updated_at, t.session_timestamp) DESC, t.thread_id DESC
                    LIMIT ?2
                    "#,
                )?;
                matches = map_thread_rows(&mut stmt, params![query_expr, limit as i64])?;
            }
        }

        let resolved = matches.len() == 1;
        let resolved_thread_id = matches.first().map(|thread| thread.thread_id.clone());

        Ok(ResolveReport {
            query: query.to_string(),
            resolved,
            resolved_thread_id,
            matches,
        })
    }

    pub fn get_thread(&self, thread_id: &str) -> Result<Option<ThreadSummary>> {
        self.conn
            .query_row(
                r#"
                SELECT thread_id, title, updated_at, source_kind, path, cwd,
                       message_count, user_message_count, assistant_message_count
                FROM threads
                WHERE thread_id = ?1
                "#,
                params![thread_id],
                |row| {
                    Ok(ThreadSummary {
                        thread_id: row.get(0)?,
                        title: row.get(1)?,
                        updated_at: row.get(2)?,
                        source_kind: row.get(3)?,
                        path: row.get(4)?,
                        cwd: row.get(5)?,
                        message_count: row.get::<_, i64>(6)? as usize,
                        user_message_count: row.get::<_, i64>(7)? as usize,
                        assistant_message_count: row.get::<_, i64>(8)? as usize,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn read_thread(&self, thread_id: &str) -> Result<Option<ThreadReadReport>> {
        let Some(thread) = self.get_thread(thread_id)? else {
            return Ok(None);
        };
        let messages = self.thread_messages(thread_id)?;
        Ok(Some(ThreadReadReport { thread, messages }))
    }

    pub fn thread_messages(&self, thread_id: &str) -> Result<Vec<NormalizedMessage>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT message_id, thread_id, ordinal, role, timestamp, text, preview
            FROM messages
            WHERE thread_id = ?1
            ORDER BY ordinal ASC
            "#,
        )?;
        let rows = stmt.query_map(params![thread_id], |row| {
            Ok(NormalizedMessage {
                message_id: row.get(0)?,
                thread_id: row.get(1)?,
                ordinal: row.get::<_, i64>(2)? as usize,
                role: row.get(3)?,
                timestamp: row.get(4)?,
                text: row.get(5)?,
                preview: row.get(6)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn search_messages(&self, query: &str, limit: usize) -> Result<MessageSearchReport> {
        let Some(query_expr) = build_match_query(query) else {
            return Ok(MessageSearchReport {
                query: query.to_string(),
                count: 0,
                hits: Vec::new(),
            });
        };

        let mut stmt = self.conn.prepare(
            r#"
            SELECT m.message_id, m.thread_id, m.ordinal, m.role, m.timestamp, m.text, m.preview,
                   t.title, t.updated_at
            FROM messages_fts f
            JOIN messages m ON m.message_id = f.message_id
            JOIN threads t ON t.thread_id = m.thread_id
            WHERE messages_fts MATCH ?1
            ORDER BY COALESCE(t.updated_at, t.session_timestamp) DESC, m.ordinal ASC
            LIMIT ?2
            "#,
        )?;

        let rows = stmt.query_map(params![query_expr, limit as i64], |row| {
            Ok(MessageSearchHit {
                message: NormalizedMessage {
                    message_id: row.get(0)?,
                    thread_id: row.get(1)?,
                    ordinal: row.get::<_, i64>(2)? as usize,
                    role: row.get(3)?,
                    timestamp: row.get(4)?,
                    text: row.get(5)?,
                    preview: row.get(6)?,
                },
                thread_title: row.get(7)?,
                thread_updated_at: row.get(8)?,
            })
        })?;
        let hits = rows.collect::<rusqlite::Result<Vec<_>>>()?;

        Ok(MessageSearchReport {
            query: query.to_string(),
            count: hits.len(),
            hits,
        })
    }

    pub fn message_context(
        &self,
        message_id: &str,
        before: usize,
        after: usize,
    ) -> Result<Option<MessageContextReport>> {
        let anchor = self
            .conn
            .query_row(
                r#"
                SELECT message_id, thread_id, ordinal, role, timestamp, text, preview
                FROM messages
                WHERE message_id = ?1
                "#,
                params![message_id],
                |row| {
                    Ok(NormalizedMessage {
                        message_id: row.get(0)?,
                        thread_id: row.get(1)?,
                        ordinal: row.get::<_, i64>(2)? as usize,
                        role: row.get(3)?,
                        timestamp: row.get(4)?,
                        text: row.get(5)?,
                        preview: row.get(6)?,
                    })
                },
            )
            .optional()?;

        let Some(anchor) = anchor else {
            return Ok(None);
        };
        let thread = self
            .get_thread(&anchor.thread_id)?
            .ok_or_else(|| anyhow!("missing thread for {}", anchor.thread_id))?;

        let before_messages = self.ordinal_slice(
            &anchor.thread_id,
            anchor.ordinal.saturating_sub(before),
            anchor.ordinal.saturating_sub(1),
        )?;
        let after_messages = self.ordinal_slice(
            &anchor.thread_id,
            anchor.ordinal + 1,
            anchor.ordinal + after,
        )?;

        Ok(Some(MessageContextReport {
            anchor,
            thread,
            before: before_messages,
            after: after_messages,
        }))
    }

    fn ordinal_slice(
        &self,
        thread_id: &str,
        start: usize,
        end: usize,
    ) -> Result<Vec<NormalizedMessage>> {
        if start == 0 || end < start {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare(
            r#"
            SELECT message_id, thread_id, ordinal, role, timestamp, text, preview
            FROM messages
            WHERE thread_id = ?1 AND ordinal BETWEEN ?2 AND ?3
            ORDER BY ordinal ASC
            "#,
        )?;
        let rows = stmt.query_map(params![thread_id, start as i64, end as i64], |row| {
            Ok(NormalizedMessage {
                message_id: row.get(0)?,
                thread_id: row.get(1)?,
                ordinal: row.get::<_, i64>(2)? as usize,
                role: row.get(3)?,
                timestamp: row.get(4)?,
                text: row.get(5)?,
                preview: row.get(6)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }
}

fn build_match_query(query: &str) -> Option<String> {
    let tokens = query
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(|token| format!("\"{}\"", token.to_lowercase()))
        .collect::<Vec<_>>();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" AND "))
    }
}

fn map_thread_rows<P>(stmt: &mut rusqlite::Statement<'_>, params: P) -> Result<Vec<ThreadSummary>>
where
    P: rusqlite::Params,
{
    let rows = stmt.query_map(params, |row| {
        Ok(ThreadSummary {
            thread_id: row.get(0)?,
            title: row.get(1)?,
            updated_at: row.get(2)?,
            source_kind: row.get(3)?,
            path: row.get(4)?,
            cwd: row.get(5)?,
            message_count: row.get::<_, i64>(6)? as usize,
            user_message_count: row.get::<_, i64>(7)? as usize,
            assistant_message_count: row.get::<_, i64>(8)? as usize,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::{ThreadIndex, build_match_query};
    use crate::model::{NormalizedMessage, ParsedThread};

    #[test]
    fn builds_match_query_from_words() {
        assert_eq!(
            build_match_query("build a CLI"),
            Some("\"build\" AND \"a\" AND \"cli\"".to_string())
        );
    }

    #[test]
    fn upsert_replaces_thread_indexed_at_same_path() {
        let tempdir = tempdir().unwrap();
        let db_path = tempdir.path().join("index.sqlite");
        let mut index = ThreadIndex::open(&db_path).unwrap();
        let path = "/tmp/rollout-2026-05-11T17-57-40-child.jsonl";

        index
            .upsert_thread(&parsed_thread("old-thread", path), 10, 1)
            .unwrap();
        index
            .upsert_thread(&parsed_thread("new-thread", path), 20, 2)
            .unwrap();

        assert_eq!(index.counts().unwrap(), (1, 1));
        let message_id = index
            .conn
            .query_row("SELECT message_id FROM messages", [], |row| {
                row.get::<_, String>(0)
            })
            .unwrap();
        assert_eq!(message_id, "new-thread:m1");
        let old_fts_count = index
            .conn
            .query_row(
                "SELECT COUNT(*) FROM messages_fts WHERE thread_id = 'old-thread'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap();
        assert_eq!(old_fts_count, 0);
    }

    fn parsed_thread(thread_id: &str, path: &str) -> ParsedThread {
        ParsedThread {
            thread_id: thread_id.to_string(),
            title: "title".to_string(),
            updated_at: None,
            source_kind: "live".to_string(),
            path: path.to_string(),
            cwd: None,
            messages: vec![NormalizedMessage {
                message_id: format!("{thread_id}:m1"),
                thread_id: thread_id.to_string(),
                ordinal: 1,
                role: "user".to_string(),
                timestamp: None,
                text: "hello".to_string(),
                preview: "hello".to_string(),
            }],
            session_timestamp: None,
            originator: None,
            source: None,
            cli_version: None,
        }
    }
}
