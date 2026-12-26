use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SourceSelection {
    All,
    Codex,
    Claude,
}

impl SourceSelection {
    pub fn provider_filter(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Codex => Some("codex"),
            Self::Claude => Some("claude"),
        }
    }

    pub fn providers(self) -> &'static [&'static str] {
        match self {
            Self::All => &["codex", "claude"],
            Self::Codex => &["codex"],
            Self::Claude => &["claude"],
        }
    }
}

#[derive(Debug, Parser)]
#[command(name = "codex-threads")]
#[command(version)]
#[command(about = "Search and read local Codex and Claude Code thread archives")]
pub struct Cli {
    #[arg(long, global = true, help = "Emit machine-readable JSON")]
    pub json: bool,

    #[arg(
        long,
        global = true,
        value_name = "PATH",
        help = "Override the Codex home directory"
    )]
    pub codex_home: Option<PathBuf>,

    #[arg(
        long,
        global = true,
        value_name = "PATH",
        help = "Override the Claude home directory"
    )]
    pub claude_home: Option<PathBuf>,

    #[arg(
        long,
        global = true,
        value_enum,
        default_value_t = SourceSelection::All,
        help = "Thread source to read or sync"
    )]
    pub source: SourceSelection,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Inspect local source directories and index status
    Doctor,
    /// Scan local archives and update the SQLite search index
    Sync(SyncArgs),
    /// List, resolve, and read indexed threads
    Threads(ThreadsCommand),
    /// Search messages and inspect surrounding context
    Messages(MessagesCommand),
    /// Read raw JSONL events from a thread archive
    Events(EventsCommand),
    /// Inspect unprocessed session archive records
    Raw(RawCommand),
}

#[derive(Debug, Args)]
pub struct SyncArgs {
    #[arg(long, help = "Rebuild the index for the selected sources")]
    pub rebuild: bool,
}

#[derive(Debug, Args)]
pub struct ThreadsCommand {
    #[command(subcommand)]
    pub command: ThreadsSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum ThreadsSubcommand {
    /// List indexed threads ordered by most recently updated
    List(ListArgs),
    /// Resolve a thread ID, title fragment, or topic to matching threads
    Resolve(ResolveArgs),
    /// Read cleaned user and assistant messages for a thread
    Read(ReadThreadArgs),
}

#[derive(Debug, Args)]
pub struct MessagesCommand {
    #[command(subcommand)]
    pub command: MessagesSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum MessagesSubcommand {
    /// Full-text search across indexed thread titles and messages
    Search(SearchArgs),
    /// Show messages before and after an anchor message ID
    Context(ContextArgs),
}

#[derive(Debug, Args)]
pub struct EventsCommand {
    #[command(subcommand)]
    pub command: EventsSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum EventsSubcommand {
    /// Read the most recent JSONL events from a thread archive
    Read(ReadEventsArgs),
}

#[derive(Debug, Args)]
pub struct RawCommand {
    #[command(subcommand)]
    pub command: RawSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum RawSubcommand {
    /// Dump raw JSONL records from a thread archive
    Session(RawSessionArgs),
}

#[derive(Debug, Args)]
pub struct ListArgs {
    #[arg(
        long,
        default_value_t = 20,
        help = "Maximum number of threads to return"
    )]
    pub limit: usize,

    #[arg(long, conflicts_with = "limit", help = "Return every thread")]
    pub all: bool,
}

#[derive(Debug, Args)]
pub struct ResolveArgs {
    #[arg(help = "Thread ID, title fragment, or search keywords")]
    pub query: String,

    #[arg(
        long,
        default_value_t = 10,
        help = "Maximum number of candidate matches to return"
    )]
    pub limit: usize,

    #[arg(long, conflicts_with = "limit", help = "Return every match")]
    pub all: bool,
}

#[derive(Debug, Args)]
pub struct ReadThreadArgs {
    #[arg(help = "Thread ID (or bare Claude session UUID)")]
    pub thread_id: String,
}

#[derive(Debug, Args)]
pub struct SearchArgs {
    #[arg(help = "Search query terms")]
    pub query: String,

    #[arg(
        long,
        default_value_t = 20,
        help = "Maximum number of hits to return, as short excerpts"
    )]
    pub limit: usize,

    #[arg(
        long,
        conflicts_with = "limit",
        help = "Return every hit with its full text"
    )]
    pub all: bool,
}

#[derive(Debug, Args)]
pub struct ContextArgs {
    #[arg(help = "Anchor message ID (for example <thread-id>:m4)")]
    pub message_id: String,

    #[arg(long, help = "Messages to include before the anchor (default: all)")]
    pub before: Option<usize>,

    #[arg(long, help = "Messages to include after the anchor (default: all)")]
    pub after: Option<usize>,
}

#[derive(Debug, Args)]
pub struct ReadEventsArgs {
    #[arg(help = "Thread ID (or bare Claude session UUID)")]
    pub thread_id: String,

    #[arg(long, help = "Return only the most recent N events (default: all)")]
    pub limit: Option<usize>,
}

#[derive(Debug, Args)]
pub struct RawSessionArgs {
    #[arg(help = "Thread ID (or bare Claude session UUID)")]
    pub thread_id: String,

    #[arg(long, help = "Return only the most recent N raw records")]
    pub limit: Option<usize>,
}
