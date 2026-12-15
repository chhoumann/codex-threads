use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use rusqlite::{Connection, OptionalExtension, Transaction, params};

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
    pub provider: String,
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
        let mut index = Self { conn };
        index.init()?;
        Ok(index)
    }

    fn init(&mut self) -> Result<()> {
        self.conn
            .execute_batch("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;")?;
        let version = |conn: &Connection| {
            conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
        };
        if version(&self.conn)? != 0 {
            return Ok(());
        }

        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // Another process may have upgraded while we waited for the writer lock.
        if version(&tx)? != 0 {
            return Ok(());
        }
        let upgrade = tx.table_exists(None, "messages")?;
        if upgrade {
            tx.execute_batch(
                "DROP TABLE IF EXISTS messages_fts;
                 ALTER TABLE messages RENAME TO old_messages;",
            )?;
        }
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS metadata (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS threads (
                thread_id TEXT PRIMARY KEY,
                provider TEXT NOT NULL DEFAULT 'codex',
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

            CREATE TABLE messages (
                id INTEGER PRIMARY KEY,
                message_id TEXT NOT NULL UNIQUE,
                thread_id TEXT NOT NULL,
                ordinal INTEGER NOT NULL,
                role TEXT NOT NULL,
                timestamp TEXT,
                text TEXT NOT NULL,
                preview TEXT NOT NULL,
                FOREIGN KEY(thread_id) REFERENCES threads(thread_id) ON DELETE CASCADE
            );
            "#,
        )?;
        if !tx.column_exists(None, "threads", "provider")? {
            tx.execute_batch(
                "ALTER TABLE threads ADD COLUMN provider TEXT NOT NULL DEFAULT 'codex'",
            )?;
        }
        if upgrade {
            tx.execute_batch(
                "INSERT INTO messages
                 SELECT rowid, message_id, thread_id, ordinal, role, timestamp, text, preview
                 FROM old_messages;
                 DROP TABLE old_messages;",
            )?;
        }
        tx.execute_batch(
            r#"
            DROP INDEX IF EXISTS idx_threads_updated_at;
            DROP INDEX IF EXISTS idx_threads_provider_updated_at;
            DROP INDEX IF EXISTS idx_threads_recency;
            DROP INDEX IF EXISTS idx_threads_provider_recency;
            CREATE INDEX idx_threads_recency
                ON threads(COALESCE(updated_at, session_timestamp) DESC, thread_id DESC,
                           provider, title, updated_at, session_timestamp, source_kind, path, cwd,
                           message_count, user_message_count, assistant_message_count);
            CREATE INDEX idx_threads_provider_recency
                ON threads(provider, COALESCE(updated_at, session_timestamp) DESC, thread_id DESC,
                           title, updated_at, session_timestamp, source_kind, path, cwd,
                           message_count, user_message_count, assistant_message_count);
            CREATE INDEX idx_messages_thread_ordinal ON messages(thread_id, ordinal);

            -- The explicit integer key keeps FTS rowids stable across VACUUM.
            CREATE VIEW message_content AS
                SELECT m.id, t.title, m.text
                FROM messages m JOIN threads t ON t.thread_id = m.thread_id;
            CREATE VIRTUAL TABLE messages_fts USING fts5(
                title, text,
                content='message_content', content_rowid='id',
                tokenize='unicode61', columnsize=0
            );
            INSERT INTO messages_fts(messages_fts) VALUES('rebuild');

            CREATE TRIGGER index_message AFTER INSERT ON messages BEGIN
                INSERT INTO messages_fts(rowid, title, text)
                SELECT new.id, title, new.text FROM threads WHERE thread_id = new.thread_id;
            END;
            -- FTS needs the old title and text before the foreign key cascade.
            CREATE TRIGGER unindex_thread BEFORE DELETE ON threads BEGIN
                INSERT INTO messages_fts(messages_fts, rowid, title, text)
                SELECT 'delete', id, old.title, text FROM messages WHERE thread_id = old.thread_id;
            END;
            PRAGMA user_version = 1;
            "#,
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn begin_sync(&self, rebuild: bool, provider: Option<&str>) -> Result<Transaction<'_>> {
        let tx = self.conn.unchecked_transaction()?;
        if rebuild {
            if let Some(provider) = provider {
                tx.execute("DELETE FROM threads WHERE provider = ?1", [provider])?;
            } else {
                tx.execute_batch("DELETE FROM threads;")?;
            }
        }
        Ok(tx)
    }

    pub fn indexed_files(
        &self,
        provider_filter: Option<&str>,
    ) -> Result<HashMap<String, IndexedFileState>> {
        let (sql, provider) = match provider_filter {
            Some(provider) => (
                "SELECT path, provider, file_size, file_mtime_secs FROM threads WHERE provider = ?1",
                Some(provider),
            ),
            None => (
                "SELECT path, provider, file_size, file_mtime_secs FROM threads",
                None,
            ),
        };
        let mut files = HashMap::new();
        let mut stmt = self.conn.prepare(sql)?;
        if let Some(provider) = provider {
            let rows = stmt.query_map(params![provider], map_indexed_file_state)?;
            for row in rows {
                let state = row?;
                files.insert(state.path.clone(), state);
            }
        } else {
            let rows = stmt.query_map([], map_indexed_file_state)?;
            for row in rows {
                let state = row?;
                files.insert(state.path.clone(), state);
            }
        }
        Ok(files)
    }

    pub fn indexed_files_for_providers(
        &self,
        providers: &[&str],
    ) -> Result<HashMap<String, IndexedFileState>> {
        if providers.len() == 1 {
            return self.indexed_files(Some(providers[0]));
        }
        self.indexed_files(None)
    }

    fn remove_threads(&self, path: &str, thread_id: Option<&str>) -> Result<usize> {
        Ok(self.conn.execute(
            "DELETE FROM threads WHERE path = ?1 OR thread_id = ?2",
            params![path, thread_id],
        )?)
    }

    pub fn upsert_thread(
        &self,
        parsed: &ParsedThread,
        file_size: u64,
        file_mtime_secs: i64,
    ) -> Result<()> {
        self.remove_threads(&parsed.path, Some(&parsed.thread_id))?;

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

        self.conn.execute(
            r#"
            INSERT INTO threads (
                thread_id, provider, title, updated_at, source_kind, path, cwd, session_timestamp,
                originator, source, cli_version, message_count, user_message_count,
                assistant_message_count, file_size, file_mtime_secs
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
            "#,
            params![
                parsed.thread_id,
                parsed.provider,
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

        let mut insert_message = self.conn.prepare(
            "INSERT INTO messages (message_id, thread_id, ordinal, role, timestamp, text, preview)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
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
        }
        Ok(())
    }

    pub fn remove_missing_paths(
        &self,
        live_paths: &HashSet<String>,
        providers: &[&str],
    ) -> Result<usize> {
        let indexed = self.indexed_files_for_providers(providers)?;
        let mut removed = 0;
        for state in indexed.values().filter(|state| {
            providers.contains(&state.provider.as_str()) && !live_paths.contains(&state.path)
        }) {
            removed += self.remove_threads(&state.path, None)?;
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

    pub fn counts_for_provider(&self, provider_filter: Option<&str>) -> Result<(usize, usize)> {
        if let Some(provider) = provider_filter {
            let thread_count = self.conn.query_row(
                "SELECT COUNT(*) FROM threads WHERE provider = ?1",
                params![provider],
                |row| row.get::<_, i64>(0),
            )? as usize;
            let message_count = self.conn.query_row(
                r#"
                SELECT COUNT(*)
                FROM messages m
                JOIN threads t ON t.thread_id = m.thread_id
                WHERE t.provider = ?1
                "#,
                params![provider],
                |row| row.get::<_, i64>(0),
            )? as usize;
            Ok((thread_count, message_count))
        } else {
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
    }

    pub fn list_threads(
        &self,
        provider_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ThreadSummary>> {
        if let Some(provider) = provider_filter {
            let mut stmt = self.conn.prepare(
                r#"
                SELECT thread_id, provider, title, updated_at, source_kind, path, cwd,
                       message_count, user_message_count, assistant_message_count
                FROM threads
                WHERE provider = ?1
                ORDER BY COALESCE(updated_at, session_timestamp) DESC, thread_id DESC
                LIMIT ?2
                "#,
            )?;
            map_thread_rows(&mut stmt, params![provider, limit as i64])
        } else {
            let mut stmt = self.conn.prepare(
                r#"
                SELECT thread_id, provider, title, updated_at, source_kind, path, cwd,
                       message_count, user_message_count, assistant_message_count
                FROM threads
                ORDER BY COALESCE(updated_at, session_timestamp) DESC, thread_id DESC
                LIMIT ?1
                "#,
            )?;
            map_thread_rows(&mut stmt, params![limit as i64])
        }
    }

    pub fn resolve_threads(
        &self,
        provider_filter: Option<&str>,
        query: &str,
        limit: usize,
    ) -> Result<ResolveReport> {
        if let Some(summary) = self.get_thread(provider_filter, query)? {
            return Ok(ResolveReport {
                query: query.to_string(),
                resolved: true,
                resolved_thread_id: Some(summary.thread_id.clone()),
                matches: vec![summary],
            });
        }

        let like = format!("%{}%", query.to_lowercase());
        let mut matches = if let Some(provider) = provider_filter {
            let mut stmt = self.conn.prepare(
                r#"
                SELECT thread_id, provider, title, updated_at, source_kind, path, cwd,
                       message_count, user_message_count, assistant_message_count
                FROM threads
                WHERE provider = ?1 AND LOWER(title) LIKE ?2
                ORDER BY COALESCE(updated_at, session_timestamp) DESC, thread_id DESC
                LIMIT ?3
                "#,
            )?;
            map_thread_rows(&mut stmt, params![provider, like, limit as i64])?
        } else {
            let mut stmt = self.conn.prepare(
                r#"
                SELECT thread_id, provider, title, updated_at, source_kind, path, cwd,
                       message_count, user_message_count, assistant_message_count
                FROM threads
                WHERE LOWER(title) LIKE ?1
                ORDER BY COALESCE(updated_at, session_timestamp) DESC, thread_id DESC
                LIMIT ?2
                "#,
            )?;
            map_thread_rows(&mut stmt, params![like, limit as i64])?
        };

        if matches.is_empty() {
            let query_expr = build_match_query(query);
            if let Some(query_expr) = query_expr {
                matches = if let Some(provider) = provider_filter {
                    let mut stmt = self.conn.prepare(
                        r#"
                        SELECT t.thread_id, t.provider, t.title, t.updated_at, t.source_kind, t.path, t.cwd,
                               t.message_count, t.user_message_count, t.assistant_message_count
                        FROM threads t
                        WHERE t.provider = ?1 AND t.thread_id IN (
                            SELECT m.thread_id FROM messages_fts f
                            JOIN messages m ON m.id = f.rowid WHERE messages_fts MATCH ?2
                        )
                        ORDER BY COALESCE(t.updated_at, t.session_timestamp) DESC, t.thread_id DESC
                        LIMIT ?3
                        "#,
                    )?;
                    map_thread_rows(&mut stmt, params![provider, query_expr, limit as i64])?
                } else {
                    let mut stmt = self.conn.prepare(
                        r#"
                        SELECT t.thread_id, t.provider, t.title, t.updated_at, t.source_kind, t.path, t.cwd,
                               t.message_count, t.user_message_count, t.assistant_message_count
                        FROM threads t
                        WHERE t.thread_id IN (
                            SELECT m.thread_id FROM messages_fts f
                            JOIN messages m ON m.id = f.rowid WHERE messages_fts MATCH ?1
                        )
                        ORDER BY COALESCE(t.updated_at, t.session_timestamp) DESC, t.thread_id DESC
                        LIMIT ?2
                        "#,
                    )?;
                    map_thread_rows(&mut stmt, params![query_expr, limit as i64])?
                };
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

    pub fn get_thread(
        &self,
        provider_filter: Option<&str>,
        thread_id: &str,
    ) -> Result<Option<ThreadSummary>> {
        if let Some(provider) = provider_filter {
            self.conn
                .query_row(
                    r#"
                    SELECT thread_id, provider, title, updated_at, source_kind, path, cwd,
                           message_count, user_message_count, assistant_message_count
                    FROM threads
                    WHERE provider = ?1 AND thread_id = ?2
                    "#,
                    params![provider, thread_id],
                    map_thread_row,
                )
                .optional()
                .map_err(Into::into)
        } else {
            self.conn
                .query_row(
                    r#"
                    SELECT thread_id, provider, title, updated_at, source_kind, path, cwd,
                           message_count, user_message_count, assistant_message_count
                    FROM threads
                    WHERE thread_id = ?1
                    "#,
                    params![thread_id],
                    map_thread_row,
                )
                .optional()
                .map_err(Into::into)
        }
    }

    pub fn read_thread(
        &self,
        provider_filter: Option<&str>,
        thread_id: &str,
    ) -> Result<Option<ThreadReadReport>> {
        let Some(thread) = self.get_thread(provider_filter, thread_id)? else {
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

    pub fn search_messages(
        &self,
        provider_filter: Option<&str>,
        query: &str,
        limit: usize,
    ) -> Result<MessageSearchReport> {
        let Some(query_expr) = build_match_query(query) else {
            return Ok(MessageSearchReport {
                query: query.to_string(),
                count: 0,
                hits: Vec::new(),
            });
        };

        let hits = if let Some(provider) = provider_filter {
            let mut stmt = self.conn.prepare(
                r#"
                SELECT m.message_id, m.thread_id, m.ordinal, m.role, m.timestamp, m.text, m.preview,
                       t.title, t.updated_at
                FROM messages_fts f
                JOIN messages m ON m.id = f.rowid
                JOIN threads t ON t.thread_id = m.thread_id
                WHERE t.provider = ?1 AND messages_fts MATCH ?2
                ORDER BY COALESCE(t.updated_at, t.session_timestamp) DESC, m.ordinal ASC
                LIMIT ?3
                "#,
            )?;
            let rows =
                stmt.query_map(params![provider, query_expr, limit as i64], map_search_hit)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            let mut stmt = self.conn.prepare(
                r#"
                SELECT m.message_id, m.thread_id, m.ordinal, m.role, m.timestamp, m.text, m.preview,
                       t.title, t.updated_at
                FROM messages_fts f
                JOIN messages m ON m.id = f.rowid
                JOIN threads t ON t.thread_id = m.thread_id
                WHERE messages_fts MATCH ?1
                ORDER BY COALESCE(t.updated_at, t.session_timestamp) DESC, m.ordinal ASC
                LIMIT ?2
                "#,
            )?;
            let rows = stmt.query_map(params![query_expr, limit as i64], map_search_hit)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };

        Ok(MessageSearchReport {
            query: query.to_string(),
            count: hits.len(),
            hits,
        })
    }

    pub fn message_context(
        &self,
        provider_filter: Option<&str>,
        message_id: &str,
        before: usize,
        after: usize,
    ) -> Result<Option<MessageContextReport>> {
        let anchor = if let Some(provider) = provider_filter {
            self.conn
                .query_row(
                    r#"
                    SELECT m.message_id, m.thread_id, m.ordinal, m.role, m.timestamp, m.text, m.preview
                    FROM messages m
                    JOIN threads t ON t.thread_id = m.thread_id
                    WHERE t.provider = ?1 AND m.message_id = ?2
                    "#,
                    params![provider, message_id],
                    map_normalized_message,
                )
                .optional()?
        } else {
            self.conn
                .query_row(
                    r#"
                    SELECT message_id, thread_id, ordinal, role, timestamp, text, preview
                    FROM messages
                    WHERE message_id = ?1
                    "#,
                    params![message_id],
                    map_normalized_message,
                )
                .optional()?
        };

        let Some(anchor) = anchor else {
            return Ok(None);
        };
        let thread = self
            .get_thread(provider_filter, &anchor.thread_id)?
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
    let rows = stmt.query_map(params, map_thread_row)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

fn map_thread_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ThreadSummary> {
    Ok(ThreadSummary {
        thread_id: row.get(0)?,
        provider: row.get(1)?,
        title: row.get(2)?,
        updated_at: row.get(3)?,
        source_kind: row.get(4)?,
        path: row.get(5)?,
        cwd: row.get(6)?,
        message_count: row.get::<_, i64>(7)? as usize,
        user_message_count: row.get::<_, i64>(8)? as usize,
        assistant_message_count: row.get::<_, i64>(9)? as usize,
    })
}

fn map_search_hit(row: &rusqlite::Row<'_>) -> rusqlite::Result<MessageSearchHit> {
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
}

fn map_normalized_message(row: &rusqlite::Row<'_>) -> rusqlite::Result<NormalizedMessage> {
    Ok(NormalizedMessage {
        message_id: row.get(0)?,
        thread_id: row.get(1)?,
        ordinal: row.get::<_, i64>(2)? as usize,
        role: row.get(3)?,
        timestamp: row.get(4)?,
        text: row.get(5)?,
        preview: row.get(6)?,
    })
}

fn map_indexed_file_state(row: &rusqlite::Row<'_>) -> rusqlite::Result<IndexedFileState> {
    Ok(IndexedFileState {
        path: row.get(0)?,
        provider: row.get(1)?,
        size: row.get::<_, i64>(2)? as u64,
        mtime_secs: row.get(3)?,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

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
        let index = ThreadIndex::open(&db_path).unwrap();
        let path = "/tmp/rollout-2026-05-11T17-57-40-child.jsonl";

        index
            .upsert_thread(&parsed_thread("codex", "old-thread", path), 10, 1)
            .unwrap();
        index
            .upsert_thread(&parsed_thread("codex", "new-thread", path), 20, 2)
            .unwrap();

        assert_eq!(index.counts_for_provider(None).unwrap(), (1, 1));
        let message_id = index
            .conn
            .query_row("SELECT message_id FROM messages", [], |row| {
                row.get::<_, String>(0)
            })
            .unwrap();
        assert_eq!(message_id, "new-thread:m1");
        index
            .conn
            .execute_batch(
                "INSERT INTO messages_fts(messages_fts, rank) VALUES('integrity-check', 1)",
            )
            .unwrap();
    }

    #[test]
    fn provider_filtering_keeps_other_sources_when_pruning() {
        let tempdir = tempdir().unwrap();
        let db_path = tempdir.path().join("index.sqlite");
        let index = ThreadIndex::open(&db_path).unwrap();

        index
            .upsert_thread(
                &parsed_thread("codex", "codex-thread", "/tmp/codex.jsonl"),
                10,
                1,
            )
            .unwrap();
        index
            .upsert_thread(
                &parsed_thread("claude", "claude:claude-thread", "/tmp/claude.jsonl"),
                10,
                1,
            )
            .unwrap();

        let removed = index
            .remove_missing_paths(&HashSet::new(), &["codex"])
            .unwrap();

        assert_eq!(removed, 1);
        assert!(index.get_thread(None, "codex-thread").unwrap().is_none());
        assert!(
            index
                .get_thread(None, "claude:claude-thread")
                .unwrap()
                .is_some()
        );
        assert_eq!(
            index.list_threads(Some("claude"), 10).unwrap()[0].provider,
            "claude"
        );
    }

    #[test]
    fn opening_old_index_adds_provider_column() {
        let tempdir = tempdir().unwrap();
        let db_path = tempdir.path().join("index.sqlite");
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                r#"
                CREATE TABLE threads (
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
                "#,
            )
            .unwrap();
        }

        let index = ThreadIndex::open(&db_path).unwrap();
        let provider_count = index
            .conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('threads') WHERE name = 'provider'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap();

        assert_eq!(provider_count, 1);
    }

    fn parsed_thread(provider: &str, thread_id: &str, path: &str) -> ParsedThread {
        ParsedThread {
            thread_id: thread_id.to_string(),
            provider: provider.to_string(),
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
