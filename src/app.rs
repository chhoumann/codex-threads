use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::Serialize;

use crate::cli::{
    Cli, Command, EventsSubcommand, MessagesSubcommand, RawSubcommand, ThreadsSubcommand,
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
    pub index_path: PathBuf,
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
        Self::new("internal_error", value.to_string())
    }
}

pub fn run(cli: Cli) -> Result<(), CliError> {
    let paths = app_paths(cli.codex_home.as_deref())?;
    match &cli.command {
        Command::Doctor => print_output(&cli, &doctor(&paths)?, Some(render_doctor(&paths)?)),
        Command::Sync(args) => print_output(&cli, &sync(&paths, args.rebuild)?, None),
        Command::Threads(command) => match &command.command {
            ThreadsSubcommand::List(args) => {
                let index = open_index(&paths)?;
                let threads = index.list_threads(args.limit)?;
                print_output(&cli, &threads, Some(render_threads_list(&threads)))
            }
            ThreadsSubcommand::Resolve(args) => {
                let index = open_index(&paths)?;
                let report = index.resolve_threads(&args.query, args.limit)?;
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
                let report = index.search_messages(&args.query, args.limit)?;
                print_output(&cli, &report, Some(render_search(&report)))
            }
            MessagesSubcommand::Context(args) => {
                let index = open_index(&paths)?;
                let report = index
                    .message_context(&args.message_id, args.before, args.after)?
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

fn app_paths(codex_home_override: Option<&Path>) -> Result<AppPaths, CliError> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| CliError::new("missing_home", "HOME is not set"))?;
    let codex_home = codex_home_override
        .map(ToOwned::to_owned)
        .or_else(|| std::env::var_os("CODEX_HOME").map(PathBuf::from))
        .unwrap_or_else(|| home.join(".codex"));
    let cli_home = home.join(".codex-threads");
    let index_path = cli_home.join("index.sqlite");
    Ok(AppPaths {
        codex_home,
        index_path,
    })
}

fn doctor(paths: &AppPaths) -> Result<DoctorReport> {
    let index = ThreadIndex::open(&paths.index_path)?;
    let (thread_count, message_count) = index.counts()?;
    let last_sync = index.get_metadata("last_sync")?;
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
    ];

    Ok(DoctorReport {
        ok: true,
        version: env!("CARGO_PKG_VERSION").to_string(),
        mode: "offline".to_string(),
        codex_home: paths.codex_home.display().to_string(),
        auth: AuthStatus {
            required: false,
            source: "not_required".to_string(),
        },
        sources,
        index: IndexStatus {
            exists: paths.index_path.exists(),
            path: paths.index_path.display().to_string(),
            thread_count,
            message_count,
            last_sync,
        },
    })
}

fn sync(paths: &AppPaths, rebuild: bool) -> Result<SyncReport> {
    let mut index = ThreadIndex::open(&paths.index_path)?;
    if rebuild {
        index.rebuild()?;
    }

    let title_map = read_session_index(&paths.codex_home)?;
    let source_files = scan_source_files(&paths.codex_home)?;
    let indexed_files = index.indexed_files()?;
    let mut indexed_threads = 0;
    let mut indexed_messages = 0;
    let mut updated_threads = 0;
    let mut skipped_threads = 0;
    let mut live_paths = HashSet::new();

    for source_file in &source_files {
        let path_str = source_file.path.display().to_string();
        live_paths.insert(path_str.clone());

        let should_skip = indexed_files
            .get(&path_str)
            .map(|state| {
                state.size == source_file.size && state.mtime_secs == source_file.mtime_secs
            })
            .unwrap_or(false);
        if should_skip {
            skipped_threads += 1;
            continue;
        }

        let parsed = parse_thread_file(
            &source_file.path,
            source_file.source_kind,
            infer_title_override(&title_map, &source_file.path),
        )?;
        indexed_messages += parsed.messages.len();
        index.upsert_thread(&parsed, source_file.size, source_file.mtime_secs)?;
        indexed_threads += 1;
        updated_threads += 1;
    }

    let removed_threads = index.remove_missing_paths(&live_paths)?;
    let last_sync = iso_timestamp();
    index.set_metadata("last_sync", &last_sync)?;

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

fn read_thread_report(paths: &AppPaths, thread_id: &str) -> Result<ThreadReadReport, CliError> {
    let index = ThreadIndex::open(&paths.index_path)?;
    if let Some(report) = index.read_thread(thread_id)? {
        return Ok(report);
    }

    let Some((path, source_kind)) = locate_thread_file(&paths.codex_home, thread_id)? else {
        return Err(CliError::new(
            "not_found",
            format!("thread not found: {thread_id}"),
        ));
    };
    let title_map = read_session_index(&paths.codex_home)?;
    let parsed = parse_thread_file(&path, source_kind, title_map.get(thread_id))?;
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
    if let Some(limit) = limit {
        if records.len() > limit {
            records = records.split_off(records.len() - limit);
        }
    }
    Ok(RawSessionReport {
        thread_id: thread_id.to_string(),
        path: path.display().to_string(),
        count: records.len(),
        records,
    })
}

fn thread_path(paths: &AppPaths, thread_id: &str) -> Result<PathBuf, CliError> {
    let index = ThreadIndex::open(&paths.index_path)?;
    if let Some(thread) = index.get_thread(thread_id)? {
        return Ok(PathBuf::from(thread.path));
    }
    let Some((path, _)) = locate_thread_file(&paths.codex_home, thread_id)? else {
        return Err(CliError::new(
            "not_found",
            format!("thread not found: {thread_id}"),
        ));
    };
    Ok(path)
}

fn open_index(paths: &AppPaths) -> Result<ThreadIndex, CliError> {
    if !paths.index_path.exists() {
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

fn render_doctor(paths: &AppPaths) -> Result<String> {
    let report = doctor(paths)?;
    Ok(format!(
        "codex-threads {}\nmode: {}\ncodex home: {}\nindex: {} ({}, {} messages)\nlast sync: {}",
        report.version,
        report.mode,
        report.codex_home,
        report.index.path,
        report.index.thread_count,
        report.index.message_count,
        report
            .index
            .last_sync
            .unwrap_or_else(|| "never".to_string()),
    ))
}

fn render_threads_list(threads: &[crate::model::ThreadSummary]) -> String {
    if threads.is_empty() {
        return "No indexed threads found.".to_string();
    }
    threads
        .iter()
        .map(|thread| {
            format!(
                "{}  {}  {}",
                thread.thread_id,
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
                "{}  {}  {}",
                thread.thread_id,
                thread.updated_at.as_deref().unwrap_or("unknown"),
                thread.title
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_thread(report: &ThreadReadReport) -> String {
    let mut lines = vec![format!(
        "{}  {}",
        report.thread.thread_id, report.thread.title
    )];
    for message in &report.messages {
        lines.push(format!("\n[{}] {}", message.role, message.preview));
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
                hit.message.message_id, hit.thread_title, hit.message.role, hit.message.preview
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_context(report: &MessageContextReport) -> String {
    let mut lines = vec![format!(
        "{}  {}",
        report.thread.thread_id, report.thread.title
    )];
    for message in report
        .before
        .iter()
        .chain(std::iter::once(&report.anchor))
        .chain(report.after.iter())
    {
        lines.push(format!(
            "\n{} [{}] {}",
            message.message_id, message.role, message.preview
        ));
        lines.push(message.text.clone());
    }
    lines.join("\n")
}

fn render_events(report: &EventsReport) -> String {
    format!(
        "{}\npath: {}\nevents: {}",
        report.thread_id, report.path, report.count
    )
}

fn render_raw_session(report: &RawSessionReport) -> String {
    format!(
        "{}\npath: {}\nrecords: {}",
        report.thread_id, report.path, report.count
    )
}

fn iso_timestamp() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};

    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}", duration.as_secs())
}
