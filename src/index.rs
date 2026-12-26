use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use rusqlite::functions::FunctionFlags;
use rusqlite::{
    Connection, OptionalExtension, Statement, Transaction, TransactionBehavior, params,
};

use crate::excerpt::{Match, excerpt};
use crate::model::{
    MessageContextReport, MessageSearchHit, MessageSearchReport, NormalizedMessage, ParsedThread,
    ResolveReport, ThreadSummary,
};

pub struct ThreadIndex {
    conn: Connection,
}

#[derive(Debug, Clone)]
pub struct IndexedFileState {
    pub provider: String,
    pub size: u64,
    pub mtime_secs: i64,
}

fn open_connection(path: &Path) -> Result<Connection> {
    let mut conn =
        Connection::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    // Replace rusqlite's default timeout. Back off between retries while leaving
    // Ctrl-C to the CLI's normal process signal handling.
    conn.busy_handler(Some(|attempt: i32| {
        std::thread::sleep(Duration::from_millis(1 << attempt.min(6)));
        true
    }))?;
    Ok(conn)
}

impl ThreadIndex {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let conn = open_connection(path)?;
        // SQLite's LOWER only folds ASCII, so title matching uses Rust's Unicode folding.
        conn.create_scalar_function(
            "unicode_lower",
            1,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |ctx| Ok(ctx.get::<String>(0)?.to_lowercase()),
        )?;
        let mut index = Self { conn };
        index.init()?;
        Ok(index)
    }

    fn init(&mut self) -> Result<()> {
        self.conn
            .execute_batch("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;")?;
        // The index is a rebuildable cache. In WAL mode this only risks the latest commits on
        // power loss, and it keeps one commit per thread cheap.
        self.conn.execute_batch("PRAGMA synchronous = NORMAL;")?;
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

    /// Provider, size and mtime of every archive indexed at `path`, keyed by path. Reads
    /// without creating or upgrading the index, so it never waits on another process's
    /// upgrade. Upgrades keep the threads table, so an older schema reads the same way.
    pub fn indexed_files(path: &Path) -> Result<HashMap<String, IndexedFileState>> {
        if !path.try_exists()? {
            return Ok(HashMap::new());
        }
        let conn = open_connection(path)?;
        if !conn.table_exists(None, "threads")? {
            return Ok(HashMap::new());
        }
        // Indexes from before Claude support only held Codex threads.
        let provider = if conn.column_exists(None, "threads", "provider")? {
            "provider"
        } else {
            "'codex'"
        };
        let mut stmt = conn.prepare(&format!(
            "SELECT path, {provider}, file_size, file_mtime_secs FROM threads"
        ))?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get(0)?,
                IndexedFileState {
                    provider: row.get(1)?,
                    size: row.get::<_, i64>(2)? as u64,
                    mtime_secs: row.get(3)?,
                },
            ))
        })?;
        rows.collect::<rusqlite::Result<_>>().map_err(Into::into)
    }

    /// Writers take the lock up front. A deferred transaction that reads before writing can
    /// fail with SQLITE_BUSY without waiting when another process commits in between.
    fn write(&self) -> Result<Transaction<'_>> {
        Ok(Transaction::new_unchecked(
            &self.conn,
            TransactionBehavior::Immediate,
        )?)
    }

    /// Replaces the thread and any other thread indexed from the same path, atomically.
    pub fn upsert_thread(
        &self,
        parsed: &ParsedThread,
        file_size: u64,
        file_mtime_secs: i64,
    ) -> Result<()> {
        let tx = self.write()?;
        tx.execute(
            "DELETE FROM threads WHERE path = ?1 OR thread_id = ?2",
            params![parsed.path, parsed.thread_id],
        )?;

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

        {
            let mut insert_message = tx.prepare(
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
        }
        tx.commit()?;
        Ok(())
    }

    /// Removes the threads indexed from `stale_paths` and records the sync time.
    pub fn finish_sync(&self, stale_paths: &[&str], last_sync: &str) -> Result<usize> {
        let tx = self.write()?;
        let mut removed = 0;
        for path in stale_paths {
            removed += tx.execute("DELETE FROM threads WHERE path = ?1", [path])?;
        }
        tx.execute(
            r#"
            INSERT INTO metadata (key, value) VALUES ('last_sync', ?1)
            ON CONFLICT(key) DO UPDATE SET value = excluded.value
            "#,
            [last_sync],
        )?;
        tx.commit()?;
        Ok(removed)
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
            map_thread_rows(&mut stmt, params![provider, clamp_limit(limit)])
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
            map_thread_rows(&mut stmt, params![clamp_limit(limit)])
        }
    }

    pub fn resolve_threads(
        &self,
        provider_filter: Option<&str>,
        query: &str,
        limit: usize,
    ) -> Result<ResolveReport> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(ResolveReport {
                query: query.to_string(),
                resolved: false,
                resolved_thread_id: None,
                matches: Vec::new(),
            });
        }

        let fragment = trimmed.to_lowercase();
        // Fetch one extra row so a truncated list never looks like a unique match.
        let limit_i64 = clamp_limit(limit.max(2));
        let mut matches = if let Some(provider) = provider_filter {
            let mut stmt = self.conn.prepare(
                r#"
                SELECT thread_id, provider, title, updated_at, source_kind, path, cwd,
                       message_count, user_message_count, assistant_message_count
                FROM threads
                WHERE provider = ?1 AND instr(unicode_lower(title), ?2) > 0
                ORDER BY COALESCE(updated_at, session_timestamp) DESC, thread_id DESC
                LIMIT ?3
                "#,
            )?;
            map_thread_rows(&mut stmt, params![provider, fragment, limit_i64])?
        } else {
            let mut stmt = self.conn.prepare(
                r#"
                SELECT thread_id, provider, title, updated_at, source_kind, path, cwd,
                       message_count, user_message_count, assistant_message_count
                FROM threads
                WHERE instr(unicode_lower(title), ?1) > 0
                ORDER BY COALESCE(updated_at, session_timestamp) DESC, thread_id DESC
                LIMIT ?2
                "#,
            )?;
            map_thread_rows(&mut stmt, params![fragment, limit_i64])?
        };

        if matches.is_empty() {
            let query_expr = build_match_query(&query_terms(trimmed));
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
                    map_thread_rows(&mut stmt, params![provider, query_expr, limit_i64])?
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
                    map_thread_rows(&mut stmt, params![query_expr, limit_i64])?
                };
            }
        }

        let resolved = matches.len() == 1;
        let resolved_thread_id = resolved.then(|| matches[0].thread_id.clone());
        matches.truncate(limit.max(usize::from(resolved)));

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

    /// Threads whose ID starts with any of `prefixes`.
    pub fn threads_with_id_prefix(
        &self,
        provider_filter: Option<&str>,
        prefixes: &[String],
    ) -> Result<Vec<ThreadSummary>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT thread_id, provider, title, updated_at, source_kind, path, cwd,
                   message_count, user_message_count, assistant_message_count
            FROM threads
            WHERE (?1 IS NULL OR provider = ?1) AND substr(thread_id, 1, length(?2)) = ?2
            "#,
        )?;
        let mut threads = Vec::new();
        for prefix in prefixes {
            threads.extend(map_thread_rows(
                &mut stmt,
                params![provider_filter, prefix],
            )?);
        }
        threads.sort_unstable_by(|a, b| a.thread_id.cmp(&b.thread_id));
        threads.dedup_by(|a, b| a.thread_id == b.thread_id);
        Ok(threads)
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

    /// Without a limit, returns every hit with its full text. With one, titles and snippets
    /// are excerpts, and the report counts the hits beyond the limit.
    pub fn search_messages(
        &self,
        provider_filter: Option<&str>,
        query: &str,
        limit: Option<usize>,
    ) -> Result<MessageSearchReport> {
        let terms = query_terms(query);
        let mut report = MessageSearchReport {
            query: query.to_string(),
            count: 0,
            more_hits: 0,
            hint: None,
            hits: Vec::new(),
        };
        let Some(query_expr) = build_match_query(&terms) else {
            return Ok(report);
        };

        // One snapshot, so a concurrent sync cannot make the hits and their count disagree.
        let snapshot = self.conn.unchecked_transaction()?;
        const MATCHING: &str = "FROM messages_fts f
            JOIN messages m ON m.id = f.rowid
            JOIN threads t ON t.thread_id = m.thread_id
            WHERE messages_fts MATCH ?1 AND (?2 IS NULL OR t.provider = ?2)";
        let mut stmt = snapshot.prepare(&format!(
            "SELECT m.message_id, m.thread_id, m.ordinal, m.role, m.timestamp, m.text, m.preview,
                    t.title, t.updated_at, m.id
             {MATCHING}
             ORDER BY COALESCE(t.updated_at, t.session_timestamp) DESC, m.ordinal ASC
             LIMIT ?3"
        ))?;
        let mut highlight = snapshot.prepare(
            "SELECT highlight(messages_fts, 0, ?1, ?1), highlight(messages_fts, 1, ?1, ?1)
             FROM messages_fts WHERE rowid = ?2 AND messages_fts MATCH ?3",
        )?;
        let rows = stmt.query_map(
            params![
                query_expr,
                provider_filter,
                clamp_limit(limit.unwrap_or(usize::MAX))
            ],
            |row| Ok((row.get(9)?, map_search_hit(row)?)),
        )?;
        for row in rows {
            let (rowid, mut hit): (i64, _) = row?;
            if limit.is_some() {
                shorten_hit(&mut highlight, rowid, &terms, &mut hit)?;
            }
            report.hits.push(hit);
        }
        report.count = report.hits.len();
        if limit == Some(report.count) {
            let total: i64 = snapshot.query_row(
                &format!("SELECT COUNT(*) {MATCHING}"),
                params![query_expr, provider_filter],
                |row| row.get(0),
            )?;
            report.more_hits = total as usize - report.count;
        }
        report.hint = search_hint(&report);
        Ok(report)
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

        let before_messages = if before == 0 || anchor.ordinal <= 1 {
            Vec::new()
        } else {
            self.ordinal_slice(
                &anchor.thread_id,
                anchor.ordinal.saturating_sub(before).max(1),
                anchor.ordinal - 1,
            )?
        };
        let after_messages = if after == 0 {
            Vec::new()
        } else {
            self.ordinal_slice(
                &anchor.thread_id,
                anchor.ordinal.saturating_add(1),
                anchor.ordinal.saturating_add(after),
            )?
        };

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
        let rows = stmt.query_map(
            params![thread_id, clamp_limit(start), clamp_limit(end)],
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
        )?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }
}

fn clamp_limit(limit: usize) -> i64 {
    limit.min(i64::MAX as usize) as i64
}

/// Quotes each word so FTS5 reads the query as plain text and splits it with the same
/// tokenizer as the index. Words without letters or digits would be empty phrases, which
/// match nothing.
fn query_terms(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .filter(|word| word.chars().any(char::is_alphanumeric))
        .map(|word| format!("\"{}\"", word.replace('"', "\"\"")))
        .collect()
}

fn build_match_query(terms: &[String]) -> Option<String> {
    (!terms.is_empty()).then(|| terms.join(" AND "))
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

/// Names the option that shows whatever the report left out.
fn search_hint(report: &MessageSearchReport) -> Option<String> {
    let shortened = report
        .hits
        .iter()
        .any(|hit| hit.thread_title_truncated || hit.snippet_truncated);
    match report.more_hits {
        0 if shortened => {
            Some("Text marked with … is shortened. Use --all for the full text.".into())
        }
        0 => None,
        more => Some(format!(
            "{more} more hit{}. Add words to narrow the search, raise --limit, or use --all for full text.",
            if more == 1 { "" } else { "s" }
        )),
    }
}

/// Replaces the title and snippet with excerpts around the search terms.
fn shorten_hit(
    highlight: &mut Statement<'_>,
    rowid: i64,
    terms: &[String],
    hit: &mut MessageSearchHit,
) -> Result<()> {
    // FTS5 finds the matches, so folding and word splitting are the same as in the search.
    let mut marker = "<hit>".to_string();
    while hit.thread_title.contains(&marker) || hit.snippet.contains(&marker) {
        marker.push('>');
    }
    let (mut in_title, mut in_text) = (Vec::new(), Vec::new());
    for (term, expression) in terms.iter().enumerate() {
        let (title, text): (String, String) = highlight
            .query_row(params![marker, rowid, expression], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?;
        for (marked, matches) in [(title, &mut in_title), (text, &mut in_text)] {
            let mut offset = 0;
            for (i, part) in marked.split(&marker).enumerate() {
                let end = offset + part.chars().count();
                if i % 2 == 1 {
                    matches.push(Match {
                        term,
                        chars: offset..end,
                    });
                }
                offset = end;
            }
        }
    }
    (hit.thread_title, hit.thread_title_truncated) = excerpt(&hit.thread_title, in_title);
    (hit.snippet, hit.snippet_truncated) = excerpt(&hit.snippet, in_text);
    Ok(())
}

fn map_search_hit(row: &rusqlite::Row<'_>) -> rusqlite::Result<MessageSearchHit> {
    let message = map_normalized_message(row)?;
    Ok(MessageSearchHit {
        snippet: message.text.clone(),
        snippet_truncated: false,
        message,
        thread_title: row.get(7)?,
        thread_title_truncated: false,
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

#[cfg(test)]
mod tests {
    use std::path::Path;

    use tempfile::tempdir;

    use super::{ThreadIndex, build_match_query, query_terms};
    use crate::model::{NormalizedMessage, ParsedThread};

    #[test]
    fn builds_match_query_from_words() {
        assert_eq!(
            build_match_query(&query_terms("build a CLI")),
            Some("\"build\" AND \"a\" AND \"CLI\"".to_string())
        );
        assert_eq!(
            build_match_query(&query_terms("say \"hi\" -- now")),
            Some("\"say\" AND \"\"\"hi\"\"\" AND \"now\"".to_string())
        );
        assert_eq!(build_match_query(&query_terms("   ---  🚀")), None);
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
    fn resolve_counts_matches_beyond_the_limit() {
        let index = ThreadIndex::open(Path::new(":memory:")).unwrap();
        for id in ["one", "two"] {
            index
                .upsert_thread(&parsed_thread("codex", id, &format!("/{id}.jsonl")), 10, 1)
                .unwrap();
        }
        let report = index.resolve_threads(None, "title", 1).unwrap();
        assert_eq!(report.matches.len(), 1);
        assert!(!report.resolved, "a truncated list resolved");
        assert_eq!(report.resolved_thread_id, None);

        index
            .upsert_thread(&parsed_thread("codex", "three", "/three.jsonl"), 10, 1)
            .unwrap();
        index
            .conn
            .execute(
                "UPDATE threads SET title = 'unique' WHERE thread_id = 'three'",
                [],
            )
            .unwrap();
        let report = index.resolve_threads(None, "uniq", 0).unwrap();
        assert!(report.resolved);
        assert_eq!(report.matches.len(), 1, "a resolved report hid its thread");

        let report = index.resolve_threads(None, "title", 5).unwrap();
        assert_eq!((report.matches.len(), report.resolved), (2, false));
        assert_eq!(report.resolved_thread_id, None);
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
            skipped: None,
        }
    }
}
