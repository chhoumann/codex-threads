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
    Doctor,
    Sync(SyncArgs),
    Threads(ThreadsCommand),
    Messages(MessagesCommand),
    Events(EventsCommand),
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
    List(ListArgs),
    Resolve(ResolveArgs),
    Read(ReadThreadArgs),
}

#[derive(Debug, Args)]
pub struct MessagesCommand {
    #[command(subcommand)]
    pub command: MessagesSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum MessagesSubcommand {
    Search(SearchArgs),
    Context(ContextArgs),
}

#[derive(Debug, Args)]
pub struct EventsCommand {
    #[command(subcommand)]
    pub command: EventsSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum EventsSubcommand {
    Read(ReadEventsArgs),
}

#[derive(Debug, Args)]
pub struct RawCommand {
    #[command(subcommand)]
    pub command: RawSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum RawSubcommand {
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
}

#[derive(Debug, Args)]
pub struct ResolveArgs {
    pub query: String,

    #[arg(
        long,
        default_value_t = 10,
        help = "Maximum number of candidate matches"
    )]
    pub limit: usize,
}

#[derive(Debug, Args)]
pub struct ReadThreadArgs {
    pub thread_id: String,
}

#[derive(Debug, Args)]
pub struct SearchArgs {
    pub query: String,

    #[arg(
        long,
        default_value_t = 20,
        help = "Maximum number of messages to return"
    )]
    pub limit: usize,
}

#[derive(Debug, Args)]
pub struct ContextArgs {
    pub message_id: String,

    #[arg(
        long,
        default_value_t = 3,
        help = "Messages to include before the anchor"
    )]
    pub before: usize,

    #[arg(
        long,
        default_value_t = 3,
        help = "Messages to include after the anchor"
    )]
    pub after: usize,
}

#[derive(Debug, Args)]
pub struct ReadEventsArgs {
    pub thread_id: String,

    #[arg(
        long,
        default_value_t = 50,
        help = "Maximum number of events to return"
    )]
    pub limit: usize,
}

#[derive(Debug, Args)]
pub struct RawSessionArgs {
    pub thread_id: String,

    #[arg(long, help = "Return only the most recent N raw records")]
    pub limit: Option<usize>,
}
