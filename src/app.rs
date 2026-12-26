use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::Serialize;

use crate::claude::{
    ClaudeSessionIndexEntry, claude_root, parse_claude_thread_file, read_claude_session_index,
    scan_claude_source_files,
};
use crate::cli::{
    Cli, Command, EventsSubcommand, MessagesSubcommand, RawSubcommand, SourceSelection,
    ThreadsSubcommand,
};
use crate::index::ThreadIndex;
use crate::jsonl::archive_stem;
use crate::model::{
    AuthStatus, DoctorReport, EventsReport, IndexStatus, MessageContextReport, MessageSearchReport,
    ParsedThread, RawSessionReport, ResolveReport, SourceStatus, SyncReport, ThreadReadReport,
    ThreadSummary,
};
use crate::session::{
    SourceFile, TitleMap, codex_roots, load_raw_records, parse_thread_file, read_session_index,
    scan_source_files, summarize_thread,
};

pub struct AppPaths {
    pub codex_home: PathBuf,
    pub claude_home: PathBuf,
    pub index_path: PathBuf,
    pub source: SourceSelection,
}

#[derive(Debug)]
pub struct CliError {
    pub code: &'static str,
    pub message: String,
}

impl CliError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl From<anyhow::Error> for CliError {
    fn from(value: anyhow::Error) -> Self {
        Self::new("internal_error", format!("{value:#}"))
    }
}

pub fn run(cli: Cli) -> Result<(), CliError> {
    let paths = app_paths(&cli)?;
    match &cli.command {
        Command::Doctor => {
            let report = doctor(&paths)?;
            print_output(&cli, &report, Some(render_doctor(&report)))
        }
        Command::Sync(args) => {
            let report = sync(&paths, args.rebuild)?;
            print_output(&cli, &report, Some(render_sync(&report)))
        }
        Command::Threads(command) => match &command.command {
            ThreadsSubcommand::List(args) => {
                let index = open_index(&paths)?;
                let report = index.list_threads(
                    paths.source.provider_filter(),
                    (!args.all).then_some(args.limit),
                )?;
                let none = "No indexed threads found.".to_string();
                let text = render_threads(&report.threads, report.more_threads, none);
                print_output(&cli, &report.threads, text)?;
                if cli.json && report.more_threads > 0 {
                    let notice = serde_json::to_string(&report).map_err(anyhow::Error::from)?;
                    eprintln!("{notice}");
                }
                print_notice(&cli, report.hint.as_deref());
                Ok(())
            }
            ThreadsSubcommand::Resolve(args) => {
                let index = open_index(&paths)?;
                let report = resolve_thread_report(
                    &index,
                    paths.source,
                    &args.query,
                    (!args.all).then_some(args.limit),
                )?;
                let none = format!("No threads matched: {}", report.query);
                let text = render_threads(&report.matches, report.more_matches, none);
                print_output(&cli, &report, text)?;
                print_notice(&cli, report.hint.as_deref());
                Ok(())
            }
            ThreadsSubcommand::Read(args) => {
                let report = read_thread_report(&paths, &args.thread_id)?;
                print_output(&cli, &report, Some(render_thread(&report)))
            }
        },
        Command::Messages(command) => match &command.command {
            MessagesSubcommand::Search(args) => {
                let index = open_index(&paths)?;
                let report = index.search_messages(
                    paths.source.provider_filter(),
                    &args.query,
                    (!args.all).then_some(args.limit),
                )?;
                print_output(&cli, &report, render_search(&report))?;
                print_notice(&cli, report.hint.as_deref());
                Ok(())
            }
            MessagesSubcommand::Context(args) => {
                let index = open_index(&paths)?;
                let report = resolve_message_context(
                    &index,
                    paths.source,
                    &args.message_id,
                    args.before.unwrap_or(usize::MAX),
                    args.after.unwrap_or(usize::MAX),
                )?
                .ok_or_else(|| {
                    CliError::new(
                        "not_found",
                        format!("message not found: {}", args.message_id),
                    )
                })?;
                print_output(&cli, &report, Some(render_context(&report)))
            }
        },
        Command::Events(command) => match &command.command {
            EventsSubcommand::Read(args) => {
                let report = read_events_report(&paths, &args.thread_id, args.limit)?;
                print_output(&cli, &report, Some(render_events(&report)))
            }
        },
        Command::Raw(command) => match &command.command {
            RawSubcommand::Session(args) => {
                let report = raw_session_report(&paths, &args.thread_id, args.limit)?;
                print_output(&cli, &report, Some(render_raw_session(&report)))
            }
        },
    }
}

fn app_paths(cli: &Cli) -> Result<AppPaths, CliError> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| CliError::new("missing_home", "HOME is not set"))?;
    // Indexed paths must not depend on the working directory, and sync only prunes
    // threads under the homes it scanned.
    let source_home = |flag: &Option<PathBuf>, var, default| {
        let path = flag
            .clone()
            .or_else(|| std::env::var_os(var).map(PathBuf::from))
            .unwrap_or_else(|| home.join(default));
        std::path::absolute(path).map_err(anyhow::Error::from)
    };
    let codex_home = source_home(&cli.codex_home, "CODEX_HOME", ".codex")?;
    let claude_home = source_home(&cli.claude_home, "CLAUDE_HOME", ".claude")?;
    let cli_home = home.join(".codex-threads");
    let index_path = cli_home.join("index.sqlite");
    Ok(AppPaths {
        codex_home,
        claude_home,
        index_path,
        source: cli.source,
    })
}

fn doctor(paths: &AppPaths) -> Result<DoctorReport> {
    let exists = paths.index_path.try_exists()?;
    let ((thread_count, message_count), last_sync) = if exists {
        let index = ThreadIndex::open(&paths.index_path)?;
        (
            index.counts_for_provider(paths.source.provider_filter())?,
            index.get_metadata("last_sync")?,
        )
    } else {
        ((0, 0), None)
    };
    let sources = vec![
        SourceStatus {
            name: "sessions".to_string(),
            path: paths.codex_home.join("sessions").display().to_string(),
            exists: paths.codex_home.join("sessions").exists(),
        },
        SourceStatus {
            name: "archived_sessions".to_string(),
            path: paths
                .codex_home
                .join("archived_sessions")
                .display()
                .to_string(),
            exists: paths.codex_home.join("archived_sessions").exists(),
        },
        SourceStatus {
            name: "session_index".to_string(),
            path: paths
                .codex_home
                .join("session_index.jsonl")
                .display()
                .to_string(),
            exists: paths.codex_home.join("session_index.jsonl").exists(),
        },
        SourceStatus {
            name: "claude_projects".to_string(),
            path: paths.claude_home.join("projects").display().to_string(),
            exists: paths.claude_home.join("projects").exists(),
        },
    ];

    Ok(DoctorReport {
        ok: true,
        version: env!("CARGO_PKG_VERSION").to_string(),
        mode: "offline".to_string(),
        source: format!("{:?}", paths.source).to_lowercase(),
        codex_home: paths.codex_home.display().to_string(),
        claude_home: paths.claude_home.display().to_string(),
        auth: AuthStatus {
            required: false,
            source: "not_required".to_string(),
        },
        sources,
        index: IndexStatus {
            exists,
            path: paths.index_path.display().to_string(),
            thread_count,
            message_count,
            last_sync,
        },
    })
}

fn sync(paths: &AppPaths, rebuild: bool) -> Result<SyncReport> {
    // Snapshot before reading the filesystem. Sync only judges threads indexed before its
    // scan, because another process may index archives this scan does not see.
    let indexed_files = ThreadIndex::indexed_files(&paths.index_path)?;

    let mut source_files = Vec::new();
    let mut roots = Vec::new();
    let mut warnings = Vec::new();
    let mut titles = Titles::default();
    if paths.source.providers().contains(&"codex") {
        let (codex_titles, skipped) = read_session_index(&paths.codex_home)?;
        titles.codex = codex_titles;
        warnings.extend(skipped);
        source_files.extend(scan_source_files(&paths.codex_home)?);
        roots.extend(codex_roots(&paths.codex_home).map(|(root, _)| root));
    }
    if paths.source.providers().contains(&"claude") {
        let (claude_titles, skipped) = read_claude_session_index(&paths.claude_home)?;
        titles.claude = claude_titles;
        warnings.extend(skipped);
        source_files.extend(scan_claude_source_files(&paths.claude_home)?);
        roots.push(claude_root(&paths.claude_home));
    }
    source_files.sort_by(|a, b| a.path.cmp(&b.path));

    let index = ThreadIndex::open(&paths.index_path)?;
    let mut indexed_threads = 0;
    let mut indexed_messages = 0;
    let mut updated_threads = 0;
    let mut skipped_threads = 0;
    let mut live_paths = HashSet::new();

    // Each thread commits on its own, so other processes can read and write in between.
    // Pruning waits until every archive has been read; a failure leaves all threads in place.
    for source_file in &source_files {
        let path_str = source_file.path.display().to_string();

        let unchanged = !rebuild
            && indexed_files.get(&path_str).is_some_and(|state| {
                state.size == source_file.size && state.mtime_secs == source_file.mtime_secs
            });
        if unchanged {
            live_paths.insert(path_str);
            skipped_threads += 1;
            continue;
        }

        let mut parsed = parse_source_file(source_file, &titles)?;
        warnings.extend(parsed.skipped.take());
        if parsed.messages.is_empty() {
            skipped_threads += 1;
            continue;
        }
        live_paths.insert(path_str);
        indexed_messages += parsed.messages.len();
        index.upsert_thread(&parsed, source_file.size, source_file.mtime_secs)?;
        indexed_threads += 1;
        updated_threads += 1;
    }

    // Leave other homes alone. Relative paths predate absolute homes and cannot be read from
    // another directory, so any sync of their provider drops them.
    let stale_paths = indexed_files
        .iter()
        .filter(|(path, state)| {
            let archive = Path::new(path);
            !live_paths.contains(*path)
                && if archive.is_relative() {
                    paths.source.providers().contains(&state.provider.as_str())
                } else {
                    roots.iter().any(|root| archive.starts_with(root))
                }
        })
        .map(|(path, _)| path.as_str())
        .collect::<Vec<_>>();
    let last_sync = iso_timestamp();
    let removed_threads = index.finish_sync(&stale_paths, &last_sync)?;

    Ok(SyncReport {
        ok: true,
        rebuild,
        scanned_files: source_files.len(),
        indexed_threads,
        indexed_messages,
        updated_threads,
        skipped_threads,
        removed_threads,
        last_sync,
        index_path: paths.index_path.display().to_string(),
        warnings,
    })
}

#[derive(Default)]
struct Titles {
    codex: TitleMap,
    claude: HashMap<String, ClaudeSessionIndexEntry>,
}

fn parse_source_file(file: &SourceFile, titles: &Titles) -> Result<ParsedThread> {
    match file.provider {
        "codex" => parse_thread_file(
            &file.path,
            file.source_kind,
            titles.codex.get(&file.thread_id),
        ),
        "claude" => parse_claude_thread_file(
            &file.path,
            archive_stem(&file.path).and_then(|id| titles.claude.get(id)),
        ),
        provider => anyhow::bail!("unsupported source provider: {provider}"),
    }
}

fn resolve_thread_report(
    index: &ThreadIndex,
    source: SourceSelection,
    query: &str,
    limit: Option<usize>,
) -> Result<ResolveReport> {
    for candidate in thread_id_candidates(source, query.trim()) {
        if let Some(summary) = index.get_thread(source.provider_filter(), &candidate)? {
            return Ok(ResolveReport {
                query: query.to_string(),
                resolved: true,
                resolved_thread_id: Some(summary.thread_id.clone()),
                more_matches: 0,
                hint: None,
                matches: vec![summary],
            });
        }
    }
    index.resolve_threads(source.provider_filter(), query, limit)
}

fn resolve_message_context(
    index: &ThreadIndex,
    source: SourceSelection,
    message_id: &str,
    before: usize,
    after: usize,
) -> Result<Option<MessageContextReport>> {
    for candidate in message_id_candidates(source, message_id) {
        if let Some(report) =
            index.message_context(source.provider_filter(), &candidate, before, after)?
        {
            return Ok(Some(report));
        }
    }
    Ok(None)
}

fn read_thread_report(paths: &AppPaths, thread_id: &str) -> Result<ThreadReadReport, CliError> {
    let index = existing_index(paths)?;
    match find_thread(paths, index.as_ref(), thread_id)? {
        Found::Indexed(thread) => {
            let messages = index
                .as_ref()
                .map(|index| index.thread_messages(&thread.thread_id))
                .transpose()?
                .unwrap_or_default();
            Ok(ThreadReadReport { thread, messages })
        }
        Found::OnDisk(file) => {
            let mut titles = Titles::default();
            match file.provider {
                "codex" => titles.codex = read_session_index(&paths.codex_home)?.0,
                _ => titles.claude = read_claude_session_index(&paths.claude_home)?.0,
            }
            let parsed = parse_source_file(&file, &titles)?;
            Ok(ThreadReadReport {
                thread: summarize_thread(&parsed),
                messages: parsed.messages,
            })
        }
    }
}

fn read_events_report(
    paths: &AppPaths,
    thread_id: &str,
    limit: Option<usize>,
) -> Result<EventsReport, CliError> {
    let report = raw_session_report(paths, thread_id, limit)?;
    Ok(EventsReport {
        thread_id: report.thread_id,
        path: report.path,
        count: report.count,
        events: report.records,
    })
}

fn raw_session_report(
    paths: &AppPaths,
    thread_id: &str,
    limit: Option<usize>,
) -> Result<RawSessionReport, CliError> {
    let path = thread_path(paths, thread_id)?;
    let records = load_raw_records(&path, limit)?;
    Ok(RawSessionReport {
        thread_id: thread_id.to_string(),
        path: path.display().to_string(),
        count: records.len(),
        records,
    })
}

fn thread_path(paths: &AppPaths, thread_id: &str) -> Result<PathBuf, CliError> {
    let index = existing_index(paths)?;
    match find_thread(paths, index.as_ref(), thread_id)? {
        Found::OnDisk(file) => Ok(file.path),
        Found::Indexed(thread) => {
            let path = PathBuf::from(&thread.path);
            if path.try_exists().map_err(anyhow::Error::from)? {
                return Ok(path);
            }
            // Codex compresses and archives rollouts after they were indexed.
            source_files(paths)?
                .into_iter()
                .find(|file| file.thread_id == thread.thread_id)
                .map(|file| file.path)
                .ok_or_else(|| not_found(thread_id))
        }
    }
}

enum Found {
    Indexed(ThreadSummary),
    OnDisk(SourceFile),
}

/// Finds the one thread `query` names: an exact thread ID, or a prefix of exactly one.
/// Archives that have not been synced yet count too.
fn find_thread(
    paths: &AppPaths,
    index: Option<&ThreadIndex>,
    query: &str,
) -> Result<Found, CliError> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err(not_found(query));
    }
    let candidates = thread_id_candidates(paths.source, trimmed);
    let provider = paths.source.provider_filter();
    if let Some(index) = index {
        for candidate in &candidates {
            if let Some(thread) = index.get_thread(provider, candidate)? {
                return Ok(Found::Indexed(thread));
            }
        }
    }
    let mut files = source_files(paths)?;
    for candidate in &candidates {
        if let Some(position) = files.iter().position(|file| &file.thread_id == candidate) {
            return Ok(Found::OnDisk(files.swap_remove(position)));
        }
    }

    let mut indexed = match index {
        Some(index) => index.threads_with_id_prefix(provider, &candidates)?,
        None => Vec::new(),
    };
    files.retain(|file| {
        candidates
            .iter()
            .any(|candidate| file.thread_id.starts_with(candidate.as_str()))
            && !indexed
                .iter()
                .any(|thread| thread.thread_id == file.thread_id)
    });
    let count = indexed.len() + files.len();
    if count > 1 {
        return Err(ambiguous(query, count));
    }
    indexed
        .pop()
        .map(Found::Indexed)
        .or_else(|| files.pop().map(Found::OnDisk))
        .ok_or_else(|| not_found(query))
}

fn source_files(paths: &AppPaths) -> Result<Vec<SourceFile>> {
    let mut files = Vec::new();
    if paths.source.providers().contains(&"codex") {
        files.extend(scan_source_files(&paths.codex_home)?);
    }
    if paths.source.providers().contains(&"claude") {
        files.extend(scan_claude_source_files(&paths.claude_home)?);
    }
    Ok(files)
}

fn not_found(query: &str) -> CliError {
    CliError::new("not_found", format!("thread not found: {query}"))
}

fn ambiguous(query: &str, count: usize) -> CliError {
    CliError::new(
        "ambiguous_thread_id",
        format!(
            "thread ID prefix {query} matches {count} threads; use more characters or `threads resolve`"
        ),
    )
}

fn thread_id_candidates(source: SourceSelection, thread_id: &str) -> Vec<String> {
    if thread_id.contains(':') {
        return vec![thread_id.to_string()];
    }
    let mut candidates = vec![thread_id.to_string()];
    if source.providers().contains(&"claude") {
        candidates.push(format!("claude:{thread_id}"));
    }
    candidates
}

fn message_id_candidates(source: SourceSelection, message_id: &str) -> Vec<String> {
    let mut candidates = vec![message_id.to_string()];
    if !message_id.starts_with("claude:") && source.providers().contains(&"claude") {
        candidates.push(format!("claude:{message_id}"));
    }
    candidates
}

/// Opens the index only if a sync has created it.
fn existing_index(paths: &AppPaths) -> Result<Option<ThreadIndex>, CliError> {
    if !paths.index_path.try_exists().map_err(anyhow::Error::from)? {
        return Ok(None);
    }
    Ok(Some(ThreadIndex::open(&paths.index_path)?))
}

fn open_index(paths: &AppPaths) -> Result<ThreadIndex, CliError> {
    if !paths.index_path.try_exists().map_err(anyhow::Error::from)? {
        return Err(CliError::new(
            "index_missing",
            format!(
                "index not found at {}; run `codex-threads sync` first",
                paths.index_path.display()
            ),
        ));
    }
    ThreadIndex::open(&paths.index_path).map_err(Into::into)
}

fn print_output<T: Serialize>(cli: &Cli, value: &T, text: Option<String>) -> Result<(), CliError> {
    if cli.json {
        serde_json::to_writer_pretty(std::io::stdout(), value)
            .map_err(|error| CliError::new("json_output_failed", error.to_string()))?;
        println!();
    } else if let Some(text) = text {
        println!("{text}");
    }
    Ok(())
}

/// Says in text mode what was left out. Stdout is for results, which scripts count and
/// split by line.
fn print_notice(cli: &Cli, hint: Option<&str>) {
    if let Some(hint) = hint.filter(|_| !cli.json) {
        eprintln!("{hint}");
    }
}

pub fn print_error(json: bool, error: CliError) {
    if json {
        let payload = serde_json::json!({
            "ok": false,
            "error": {
                "code": error.code,
                "message": error.message,
            }
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{\"ok\":false}".to_string())
        );
    } else {
        eprintln!("{}", error.message);
    }
}

fn render_doctor(report: &DoctorReport) -> String {
    format!(
        "codex-threads {}\nmode: {}\nsource: {}\ncodex home: {}\nclaude home: {}\nindex: {} ({} threads, {} messages)\nlast sync: {}",
        report.version,
        report.mode,
        report.source,
        report.codex_home,
        report.claude_home,
        report.index.path,
        report.index.thread_count,
        report.index.message_count,
        report.index.last_sync.as_deref().unwrap_or("never"),
    )
}

fn render_sync(report: &SyncReport) -> String {
    let mut text = format!(
        "synced {} files: {} updated ({} messages), {} skipped, {} removed\nindex: {}",
        report.scanned_files,
        report.updated_threads,
        report.indexed_messages,
        report.skipped_threads,
        report.removed_threads,
        report.index_path,
    );
    for warning in &report.warnings {
        text.push_str(&format!(
            "\nwarning: skipped {} unreadable line(s) in {} (first at line {}: {})",
            warning.lines, warning.path, warning.first_line, warning.error
        ));
    }
    text
}

/// One line per result, or `none` if there are none. Nothing if `--limit 0` hid them all.
fn render_rows(rows: Vec<String>, more: usize, none: String) -> Option<String> {
    if rows.is_empty() {
        return (more == 0).then_some(none);
    }
    Some(rows.join("\n"))
}

fn render_threads(threads: &[ThreadSummary], more: usize, none: String) -> Option<String> {
    let rows = threads.iter().map(|thread| {
        format!(
            "{}  {}  {}  {}",
            thread.thread_id,
            thread.provider,
            thread.updated_at.as_deref().unwrap_or("unknown"),
            thread.title
        )
    });
    render_rows(rows.collect(), more, none)
}

fn render_thread(report: &ThreadReadReport) -> String {
    let mut lines = vec![format!(
        "{}  {}  {}",
        report.thread.thread_id, report.thread.provider, report.thread.title
    )];
    for message in &report.messages {
        match message.timestamp.as_deref() {
            Some(ts) => lines.push(format!(
                "\n{} [{}] {}",
                message.message_id, message.role, ts
            )),
            None => lines.push(format!("\n{} [{}]", message.message_id, message.role)),
        }
        lines.push(message.text.clone());
    }
    lines.join("\n")
}

fn render_search(report: &MessageSearchReport) -> Option<String> {
    let rows = report.hits.iter().map(|hit| {
        format!(
            "{}  {}  [{}] {}",
            hit.message.message_id, hit.thread_title, hit.message.role, hit.snippet
        )
    });
    let none = format!("No messages matched: {}", report.query);
    render_rows(rows.collect(), report.more_hits, none)
}

fn render_context(report: &MessageContextReport) -> String {
    let mut lines = vec![format!(
        "{}  {}  {}",
        report.thread.thread_id, report.thread.provider, report.thread.title
    )];
    for message in report
        .before
        .iter()
        .chain(std::iter::once(&report.anchor))
        .chain(report.after.iter())
    {
        let marker = if message.message_id == report.anchor.message_id {
            ">"
        } else {
            " "
        };
        match message.timestamp.as_deref() {
            Some(ts) => lines.push(format!(
                "\n{marker} {} [{}] {}",
                message.message_id, message.role, ts
            )),
            None => lines.push(format!(
                "\n{marker} {} [{}]",
                message.message_id, message.role
            )),
        }
        lines.push(message.text.clone());
    }
    lines.join("\n")
}

fn render_events(report: &EventsReport) -> String {
    let mut lines = vec![format!(
        "{}\npath: {}\nevents: {}",
        report.thread_id, report.path, report.count
    )];
    for event in &report.events {
        if let Ok(serialized) = serde_json::to_string(event) {
            lines.push(serialized);
        }
    }
    lines.join("\n")
}

fn render_raw_session(report: &RawSessionReport) -> String {
    let mut lines = vec![format!(
        "{}\npath: {}\nrecords: {}",
        report.thread_id, report.path, report.count
    )];
    for record in &report.records {
        if let Ok(serialized) = serde_json::to_string(record) {
            lines.push(serialized);
        }
    }
    lines.join("\n")
}

fn iso_timestamp() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};

    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}", duration.as_secs())
}
