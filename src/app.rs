use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::Serialize;

use crate::claude::{
    locate_claude_thread_file, parse_claude_thread_file, read_claude_session_index,
    scan_claude_source_files,
};
use crate::cli::{
    Cli, Command, EventsSubcommand, MessagesSubcommand, RawSubcommand, SourceSelection,
    ThreadsSubcommand,
};
use crate::index::ThreadIndex;
use crate::model::{
    AuthStatus, DoctorReport, EventsReport, IndexStatus, MessageContextReport, MessageSearchReport,
    RawSessionReport, ResolveReport, SourceStatus, SyncReport, ThreadReadReport,
};
use crate::session::{
    infer_thread_id_from_path, load_raw_records, locate_thread_file, parse_thread_file,
    read_session_index, scan_source_files, summarize_thread,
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
                let threads = index.list_threads(paths.source.provider_filter(), args.limit)?;
                print_output(&cli, &threads, Some(render_threads_list(&threads)))
            }
            ThreadsSubcommand::Resolve(args) => {
                let index = open_index(&paths)?;
                let report = resolve_thread_report(&index, paths.source, &args.query, args.limit)?;
                print_output(&cli, &report, Some(render_resolve(&report)))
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
                    args.limit,
                )?;
                print_output(&cli, &report, Some(render_search(&report)))
            }
            MessagesSubcommand::Context(args) => {
                let index = open_index(&paths)?;
                let report = resolve_message_context(
                    &index,
                    paths.source,
                    &args.message_id,
                    args.before,
                    args.after,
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
    let codex_home = cli
        .codex_home
        .as_deref()
        .map(ToOwned::to_owned)
        .or_else(|| std::env::var_os("CODEX_HOME").map(PathBuf::from))
        .unwrap_or_else(|| home.join(".codex"));
    let claude_home = cli
        .claude_home
        .as_deref()
        .map(ToOwned::to_owned)
        .or_else(|| std::env::var_os("CLAUDE_HOME").map(PathBuf::from))
        .unwrap_or_else(|| home.join(".claude"));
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
    let mut source_files = Vec::new();
    let mut title_map = Default::default();
    let mut claude_title_map = Default::default();
    if paths.source.providers().contains(&"codex") {
        title_map = read_session_index(&paths.codex_home)?;
        source_files.extend(scan_source_files(&paths.codex_home)?);
    }
    if paths.source.providers().contains(&"claude") {
        claude_title_map = read_claude_session_index(&paths.claude_home)?;
        source_files.extend(scan_claude_source_files(&paths.claude_home)?);
    }
    source_files.sort_by(|a, b| a.path.cmp(&b.path));

    let index = ThreadIndex::open(&paths.index_path)?;
    let tx = index.begin_sync(rebuild, paths.source.provider_filter())?;
    let indexed_files = index.indexed_files_for_providers(paths.source.providers())?;
    let mut indexed_threads = 0;
    let mut indexed_messages = 0;
    let mut updated_threads = 0;
    let mut skipped_threads = 0;
    let mut live_paths = HashSet::new();

    for source_file in &source_files {
        let path_str = source_file.path.display().to_string();

        let should_skip = indexed_files
            .get(&path_str)
            .map(|state| {
                state.size == source_file.size && state.mtime_secs == source_file.mtime_secs
            })
            .unwrap_or(false);
        if should_skip {
            live_paths.insert(path_str.clone());
            skipped_threads += 1;
            continue;
        }

        let parsed = match source_file.provider {
            "codex" => parse_thread_file(
                &source_file.path,
                source_file.source_kind,
                infer_title_override(&title_map, &source_file.path),
            )?,
            "claude" => parse_claude_thread_file(
                &source_file.path,
                infer_claude_title_override(&claude_title_map, &source_file.path),
            )?,
            provider => {
                anyhow::bail!("unsupported source provider: {provider}");
            }
        };
        if parsed.messages.is_empty() {
            skipped_threads += 1;
            continue;
        }
        live_paths.insert(path_str.clone());
        indexed_messages += parsed.messages.len();
        index.upsert_thread(&parsed, source_file.size, source_file.mtime_secs)?;
        indexed_threads += 1;
        updated_threads += 1;
    }

    let removed_threads = index.remove_missing_paths(&live_paths, paths.source.providers())?;
    let last_sync = iso_timestamp();
    index.set_metadata("last_sync", &last_sync)?;
    tx.commit()?;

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
    })
}

fn infer_title_override<'a>(
    title_map: &'a std::collections::HashMap<String, (String, Option<String>)>,
    path: &Path,
) -> Option<&'a (String, Option<String>)> {
    let file_name = path.file_name()?.to_str()?;
    let thread_id = infer_thread_id_from_path(Path::new(file_name))?;
    title_map.get(thread_id.as_str())
}

fn infer_claude_title_override<'a>(
    title_map: &'a std::collections::HashMap<String, crate::claude::ClaudeSessionIndexEntry>,
    path: &Path,
) -> Option<&'a crate::claude::ClaudeSessionIndexEntry> {
    let session_id = path.file_stem()?.to_str()?;
    title_map.get(session_id)
}

fn resolve_thread_report(
    index: &ThreadIndex,
    source: SourceSelection,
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
    for candidate in thread_id_candidates(source, trimmed) {
        if let Some(summary) = index.get_thread(source.provider_filter(), &candidate)? {
            return Ok(ResolveReport {
                query: query.to_string(),
                resolved: true,
                resolved_thread_id: Some(summary.thread_id.clone()),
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
    let trimmed = thread_id.trim();
    if trimmed.is_empty() {
        return Err(CliError::new(
            "not_found",
            format!("thread not found: {thread_id}"),
        ));
    }
    if paths.index_path.try_exists().map_err(anyhow::Error::from)? {
        let index = ThreadIndex::open(&paths.index_path)?;
        for candidate in thread_id_candidates(paths.source, trimmed) {
            if let Some(report) = index.read_thread(paths.source.provider_filter(), &candidate)? {
                return Ok(report);
            }
        }
    }

    let parsed = locate_and_parse_thread(paths, trimmed)?
        .ok_or_else(|| CliError::new("not_found", format!("thread not found: {thread_id}")))?;
    Ok(ThreadReadReport {
        thread: summarize_thread(&parsed),
        messages: parsed.messages,
    })
}

fn read_events_report(
    paths: &AppPaths,
    thread_id: &str,
    limit: usize,
) -> Result<EventsReport, CliError> {
    let report = raw_session_report(paths, thread_id, Some(limit))?;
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
    let mut records = load_raw_records(&path)?;
    if let Some(limit) = limit
        && records.len() > limit
    {
        records = records.split_off(records.len() - limit);
    }
    Ok(RawSessionReport {
        thread_id: thread_id.to_string(),
        path: path.display().to_string(),
        count: records.len(),
        records,
    })
}

fn locate_and_parse_thread(
    paths: &AppPaths,
    thread_id: &str,
) -> Result<Option<crate::model::ParsedThread>> {
    if paths.source.providers().contains(&"codex")
        && let Some((path, source_kind)) = locate_thread_file(&paths.codex_home, thread_id)?
    {
        let title_map = read_session_index(&paths.codex_home)?;
        let canonical_id = infer_thread_id_from_path(&path);
        let parsed = parse_thread_file(
            &path,
            source_kind,
            canonical_id.as_deref().and_then(|id| title_map.get(id)),
        )?;
        return Ok(Some(parsed));
    }

    if paths.source.providers().contains(&"claude")
        && let Some(path) = locate_claude_thread_file(&paths.claude_home, thread_id)?
    {
        let title_map = read_claude_session_index(&paths.claude_home)?;
        let parsed =
            parse_claude_thread_file(&path, infer_claude_title_override(&title_map, &path))?;
        return Ok(Some(parsed));
    }

    Ok(None)
}

fn thread_path(paths: &AppPaths, thread_id: &str) -> Result<PathBuf, CliError> {
    let trimmed = thread_id.trim();
    if trimmed.is_empty() {
        return Err(CliError::new(
            "not_found",
            format!("thread not found: {thread_id}"),
        ));
    }
    if paths.index_path.try_exists().map_err(anyhow::Error::from)? {
        let index = ThreadIndex::open(&paths.index_path)?;
        for candidate in thread_id_candidates(paths.source, trimmed) {
            if let Some(thread) = index.get_thread(paths.source.provider_filter(), &candidate)? {
                let path = PathBuf::from(thread.path);
                if path.try_exists().map_err(anyhow::Error::from)? {
                    return Ok(path);
                }
            }
        }
    }
    locate_thread_path(paths, trimmed)?
        .ok_or_else(|| CliError::new("not_found", format!("thread not found: {thread_id}")))
}

fn locate_thread_path(paths: &AppPaths, thread_id: &str) -> Result<Option<PathBuf>> {
    if paths.source.providers().contains(&"codex")
        && let Some((path, _)) = locate_thread_file(&paths.codex_home, thread_id)?
    {
        return Ok(Some(path));
    }
    if paths.source.providers().contains(&"claude")
        && let Some(path) = locate_claude_thread_file(&paths.claude_home, thread_id)?
    {
        return Ok(Some(path));
    }
    Ok(None)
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
    format!(
        "synced {} files: {} updated ({} messages), {} skipped, {} removed\nindex: {}",
        report.scanned_files,
        report.updated_threads,
        report.indexed_messages,
        report.skipped_threads,
        report.removed_threads,
        report.index_path,
    )
}

fn render_threads_list(threads: &[crate::model::ThreadSummary]) -> String {
    if threads.is_empty() {
        return "No indexed threads found.".to_string();
    }
    threads
        .iter()
        .map(|thread| {
            format!(
                "{}  {}  {}  {}",
                thread.thread_id,
                thread.provider,
                thread.updated_at.as_deref().unwrap_or("unknown"),
                thread.title
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_resolve(report: &ResolveReport) -> String {
    if report.matches.is_empty() {
        return format!("No threads matched: {}", report.query);
    }
    report
        .matches
        .iter()
        .map(|thread| {
            format!(
                "{}  {}  {}  {}",
                thread.thread_id,
                thread.provider,
                thread.updated_at.as_deref().unwrap_or("unknown"),
                thread.title
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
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

fn render_search(report: &MessageSearchReport) -> String {
    if report.hits.is_empty() {
        return format!("No messages matched: {}", report.query);
    }
    report
        .hits
        .iter()
        .map(|hit| {
            format!(
                "{}  {}  [{}] {}",
                hit.message.message_id, hit.thread_title, hit.message.role, hit.snippet
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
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
