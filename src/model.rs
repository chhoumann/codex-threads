use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct SourceStatus {
    pub name: String,
    pub path: String,
    pub exists: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuthStatus {
    pub required: bool,
    pub source: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct IndexStatus {
    pub exists: bool,
    pub path: String,
    pub thread_count: usize,
    pub message_count: usize,
    pub last_sync: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub version: String,
    pub mode: String,
    pub source: String,
    pub codex_home: String,
    pub claude_home: String,
    pub auth: AuthStatus,
    pub sources: Vec<SourceStatus>,
    pub index: IndexStatus,
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncReport {
    pub ok: bool,
    pub rebuild: bool,
    pub scanned_files: usize,
    pub indexed_threads: usize,
    pub indexed_messages: usize,
    pub updated_threads: usize,
    pub skipped_threads: usize,
    pub removed_threads: usize,
    pub last_sync: String,
    pub index_path: String,
    pub warnings: Vec<SkippedLines>,
}

/// Records skipped in one archive because they could not be parsed.
#[derive(Debug, Clone, Serialize)]
pub struct SkippedLines {
    pub path: String,
    pub lines: usize,
    pub first_line: usize,
    pub error: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ThreadSummary {
    pub thread_id: String,
    pub provider: String,
    pub title: String,
    pub updated_at: Option<String>,
    pub source_kind: String,
    pub path: String,
    pub cwd: Option<String>,
    pub message_count: usize,
    pub user_message_count: usize,
    pub assistant_message_count: usize,
}

/// `--json` prints `threads` on stdout as the bare array that scripts have read since the
/// first release, and the other fields on stderr.
#[derive(Debug, Clone, Serialize)]
pub struct ThreadListReport {
    #[serde(skip)]
    pub threads: Vec<ThreadSummary>,
    pub more_threads: usize,
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResolveReport {
    pub query: String,
    pub resolved: bool,
    pub resolved_thread_id: Option<String>,
    pub more_matches: usize,
    pub hint: Option<String>,
    pub matches: Vec<ThreadSummary>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NormalizedMessage {
    pub message_id: String,
    pub thread_id: String,
    pub ordinal: usize,
    pub role: String,
    pub timestamp: Option<String>,
    pub text: String,
    pub preview: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ThreadReadReport {
    pub thread: ThreadSummary,
    pub messages: Vec<NormalizedMessage>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MessageSearchHit {
    pub message: NormalizedMessage,
    pub thread_title: String,
    pub thread_title_truncated: bool,
    pub thread_updated_at: Option<String>,
    pub snippet: String,
    pub snippet_truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct MessageSearchReport {
    pub query: String,
    pub count: usize,
    pub more_hits: usize,
    pub hint: Option<String>,
    pub hits: Vec<MessageSearchHit>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MessageContextReport {
    pub anchor: NormalizedMessage,
    pub thread: ThreadSummary,
    pub before: Vec<NormalizedMessage>,
    pub after: Vec<NormalizedMessage>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EventsReport {
    pub thread_id: String,
    pub path: String,
    pub count: usize,
    pub events: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RawSessionReport {
    pub thread_id: String,
    pub path: String,
    pub count: usize,
    pub records: Vec<serde_json::Value>,
}

#[derive(Debug, Clone)]
pub struct ParsedThread {
    pub thread_id: String,
    pub provider: String,
    pub title: String,
    pub updated_at: Option<String>,
    pub source_kind: String,
    pub path: String,
    pub cwd: Option<String>,
    pub messages: Vec<NormalizedMessage>,
    pub session_timestamp: Option<String>,
    pub originator: Option<String>,
    pub source: Option<String>,
    pub cli_version: Option<String>,
    pub skipped: Option<SkippedLines>,
}
