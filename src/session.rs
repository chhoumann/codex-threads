use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;

use crate::jsonl::{Text, archive_stem, is_compressed, read_lines};
use crate::model::{NormalizedMessage, ParsedThread, SkippedLines, ThreadSummary};

#[derive(Debug, Clone)]
pub struct SourceFile {
    pub path: PathBuf,
    /// Derived from the file name, so it is known before the archive is read.
    pub thread_id: String,
    pub provider: &'static str,
    pub source_kind: &'static str,
    pub size: u64,
    pub mtime_secs: i64,
}

#[derive(Deserialize)]
struct SessionIndexEntry<'a> {
    #[serde(default, borrow)]
    id: Text<'a>,
    #[serde(default, borrow)]
    thread_name: Text<'a>,
    #[serde(default, borrow)]
    updated_at: Text<'a>,
}

pub type TitleMap = HashMap<String, (String, Option<String>)>;

pub fn read_session_index(codex_home: &Path) -> Result<(TitleMap, Option<SkippedLines>)> {
    let index_path = codex_home.join("session_index.jsonl");
    if !index_path.try_exists()? {
        return Ok(Default::default());
    }
    let mut titles = HashMap::new();
    let skipped = read_lines(&index_path, |line| {
        let entry: SessionIndexEntry = serde_json::from_slice(line)?;
        if let Some(id) = entry.id.into_owned() {
            let title = entry.thread_name.into_owned().unwrap_or_else(|| id.clone());
            titles.insert(id, (title, entry.updated_at.into_owned()));
        }
        Ok(())
    })?;
    Ok((titles, skipped))
}

pub fn codex_roots(codex_home: &Path) -> [(PathBuf, &'static str); 2] {
    [
        (codex_home.join("sessions"), "live"),
        (codex_home.join("archived_sessions"), "archived"),
    ]
}

pub fn scan_source_files(codex_home: &Path) -> Result<Vec<SourceFile>> {
    let mut files = Vec::new();
    for (root, source_kind) in codex_roots(codex_home) {
        scan_root(&root, "codex", source_kind, None, &mut files)?;
    }
    Ok(one_file_per_thread(files))
}

/// Keeps one archive per thread so duplicates cannot take turns replacing each other
/// in the index. Like Codex, prefer live over archived and plain over compressed files.
pub fn one_file_per_thread(mut files: Vec<SourceFile>) -> Vec<SourceFile> {
    fn rank(file: &SourceFile) -> (&str, bool, bool, &Path) {
        let archived = file.source_kind == "archived";
        (
            &file.thread_id,
            archived,
            is_compressed(&file.path),
            &file.path,
        )
    }
    files.sort_by(|a, b| rank(a).cmp(&rank(b)));
    files.dedup_by(|later, first| later.thread_id == first.thread_id);
    files
}

fn unresolved_link(err: &std::io::Error) -> bool {
    #[cfg(unix)]
    if err.raw_os_error() == Some(libc::ELOOP) {
        return true;
    }
    err.kind() == std::io::ErrorKind::NotFound
}

/// Visit each matching regular file once.
/// Only the root is optional. A failed descent must abort pruning.
pub fn walk_files(
    root: &Path,
    max_depth: Option<usize>,
    matches: impl Fn(&Path, usize) -> bool,
    mut visit: impl FnMut(&Path) -> Result<()>,
) -> Result<()> {
    match root.symlink_metadata() {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        result => result.with_context(|| format!("failed to inspect {}", root.display()))?,
    };
    let canonical_root = root
        .canonicalize()
        .with_context(|| format!("failed to resolve {}", root.display()))?;
    let mut visited_dirs = HashSet::from([canonical_root.clone()]);
    let mut visited_files = HashSet::new();
    let mut aliases = Vec::new();
    let mut pending = vec![(root.to_path_buf(), canonical_root, 1)];
    while let Some((dir, canonical_dir, depth)) = pending.pop() {
        let context = || format!("failed to read {}", dir.display());
        for entry in std::fs::read_dir(&dir).with_context(context)? {
            let entry = entry.with_context(context)?;
            let path = entry.path();
            let kind = entry.file_type().with_context(context)?;
            let (target, canonical) = if kind.is_symlink() {
                let inspect = || format!("failed to inspect {}", path.display());
                let canonical = match path.canonicalize() {
                    Err(err) if unresolved_link(&err) => continue,
                    result => result.with_context(inspect)?,
                };
                (
                    canonical.metadata().with_context(inspect)?.file_type(),
                    canonical,
                )
            } else {
                (kind, canonical_dir.join(entry.file_name()))
            };
            if target.is_dir() && max_depth.is_none_or(|max| depth < max) {
                if visited_dirs.insert(canonical.clone()) {
                    pending.push((path, canonical, depth + 1));
                }
            } else if target.is_file() && matches(&path, depth) {
                if kind.is_symlink() {
                    aliases.push((path, canonical));
                } else if visited_files.insert(canonical) {
                    visit(&path)?;
                }
            }
        }
    }

    // Filenames can determine thread IDs. Prefer the original, then a stable alias.
    aliases.sort_unstable();
    for (path, canonical) in aliases {
        if visited_files.insert(canonical) {
            visit(&path)?;
        }
    }
    Ok(())
}

pub fn scan_root(
    root: &Path,
    provider: &'static str,
    source_kind: &'static str,
    exact_depth: Option<usize>,
    files: &mut Vec<SourceFile>,
) -> Result<()> {
    let is_archive = |path: &Path, depth| {
        exact_depth.is_none_or(|expected| depth == expected) && archive_stem(path).is_some()
    };
    walk_files(root, exact_depth, is_archive, |path| {
        let metadata = path
            .metadata()
            .with_context(|| format!("failed to inspect {}", path.display()))?;
        let mtime_secs = metadata
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or_default();
        let stem = archive_stem(path).unwrap_or_default();
        let thread_id = match provider {
            "claude" => format!("claude:{stem}"),
            _ => infer_thread_id_from_path(path).unwrap_or_else(|| stem.to_string()),
        };
        files.push(SourceFile {
            path: path.to_path_buf(),
            thread_id,
            provider,
            source_kind,
            size: metadata.len(),
            mtime_secs,
        });
        Ok(())
    })
}

#[derive(Deserialize)]
struct CodexRecord<'a> {
    #[serde(default, borrow, rename = "type")]
    kind: Text<'a>,
    #[serde(default, borrow)]
    timestamp: Text<'a>,
    #[serde(default, borrow)]
    payload: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct SessionMeta<'a> {
    #[serde(default, borrow)]
    id: Text<'a>,
    #[serde(default, borrow)]
    timestamp: Text<'a>,
    #[serde(default, borrow)]
    cwd: Text<'a>,
    #[serde(default, borrow)]
    originator: Text<'a>,
    #[serde(default, borrow)]
    source: Text<'a>,
    #[serde(default, borrow)]
    cli_version: Text<'a>,
}

#[derive(Deserialize)]
struct ResponseItem<'a> {
    #[serde(default, borrow, rename = "type")]
    kind: Text<'a>,
    #[serde(default, borrow)]
    role: Text<'a>,
    #[serde(default, borrow)]
    content: Option<&'a RawValue>,
}

#[derive(Deserialize)]
pub struct ContentItem<'a> {
    #[serde(default, borrow, rename = "type")]
    pub kind: Text<'a>,
    #[serde(default, borrow)]
    pub text: Text<'a>,
}

pub fn parse_thread_file(
    path: &Path,
    source_kind: &str,
    title_override: Option<&(String, Option<String>)>,
) -> Result<ParsedThread> {
    let mut thread_id = infer_thread_id_from_path(path);
    let mut session_timestamp = None;
    let mut cwd = None;
    let mut originator = None;
    let mut source = None;
    let mut cli_version = None;
    let mut last_timestamp = None;
    let mut first_user_text = None;
    let mut messages = Vec::new();

    let skipped = read_lines(path, |line| {
        let record: CodexRecord = serde_json::from_slice(line)?;
        let timestamp = record.timestamp.get();
        if let Some(timestamp) = timestamp {
            timestamp.clone_into(last_timestamp.get_or_insert_default());
        }
        let Some(payload) = record.payload else {
            return Ok(());
        };
        match record.kind.get() {
            Some("session_meta") => {
                let meta: SessionMeta = serde_json::from_str(payload.get())?;
                if thread_id.is_none() {
                    thread_id = meta.id.get().map(ToOwned::to_owned);
                }
                if meta.id.get() != thread_id.as_deref() {
                    return Ok(());
                }
                meta.timestamp.fill(&mut session_timestamp);
                meta.cwd.fill(&mut cwd);
                meta.originator.fill(&mut originator);
                meta.source.fill(&mut source);
                meta.cli_version.fill(&mut cli_version);
            }
            Some("response_item") => {
                let item: ResponseItem = serde_json::from_str(payload.get())?;
                let role = match item.role.get() {
                    Some(role @ ("user" | "assistant")) => role,
                    _ => return Ok(()),
                };
                let (Some("message"), Some(content)) = (item.kind.get(), item.content) else {
                    return Ok(());
                };
                let content: Vec<ContentItem> = serde_json::from_str(content.get())?;
                let Some(text) = message_text(&content) else {
                    return Ok(());
                };
                if role == "user" && first_user_text.is_none() {
                    first_user_text = Some(text.clone());
                }
                // IDs are assigned once the thread ID is known.
                messages.push(NormalizedMessage {
                    message_id: String::new(),
                    thread_id: String::new(),
                    ordinal: messages.len() + 1,
                    role: role.to_string(),
                    timestamp: timestamp.map(ToOwned::to_owned),
                    preview: preview_text(&text),
                    text,
                });
            }
            _ => {}
        }
        Ok(())
    })?;

    let thread_id =
        thread_id.ok_or_else(|| anyhow!("failed to infer thread id from {}", path.display()))?;
    for message in &mut messages {
        message.message_id = format!("{thread_id}:m{}", message.ordinal);
        message.thread_id.clone_from(&thread_id);
    }

    let (title, updated_at) = match title_override {
        Some((title, updated_at)) => (title.clone(), updated_at.clone()),
        None => (
            infer_title(first_user_text.as_deref()).unwrap_or_else(|| thread_id.clone()),
            last_timestamp.clone(),
        ),
    };

    Ok(ParsedThread {
        thread_id,
        provider: "codex".to_string(),
        title,
        updated_at: updated_at.or(last_timestamp),
        source_kind: source_kind.to_string(),
        path: path.display().to_string(),
        cwd,
        messages,
        session_timestamp,
        originator,
        source,
        cli_version,
        skipped,
    })
}

fn message_text(content: &[ContentItem]) -> Option<String> {
    let parts = content
        .iter()
        .filter(|item| matches!(item.kind.get(), Some("input_text" | "output_text" | "text")))
        .filter_map(|item| item.text.get().map(str::trim))
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>();
    if parts.is_empty() {
        return None;
    }
    let cleaned = clean_message_text(&parts.join("\n\n"));
    (!cleaned.is_empty()).then_some(cleaned)
}

fn clean_message_text(text: &str) -> String {
    let mut lines = Vec::new();
    let mut skip_until: Option<&str> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim_end();
        let trimmed = line.trim();

        if skip_until.is_none() && trimmed.starts_with("# AGENTS.md instructions for ") {
            continue;
        }

        if let Some(end_tag) = skip_until {
            if trimmed == end_tag {
                skip_until = None;
            }
            continue;
        }

        match trimmed {
            "<INSTRUCTIONS>" => {
                skip_until = Some("</INSTRUCTIONS>");
                continue;
            }
            "<environment_context>" => {
                skip_until = Some("</environment_context>");
                continue;
            }
            "<skill>" => {
                skip_until = Some("</skill>");
                continue;
            }
            _ => {}
        }

        lines.push(line.to_string());
    }

    let mut cleaned = lines.join("\n");
    if let Some((_, suffix)) = cleaned.split_once("## My request for Codex:") {
        cleaned = suffix.trim().to_string();
    }
    collapse_blank_lines(&cleaned).trim().to_string()
}

pub fn collapse_blank_lines(text: &str) -> String {
    let mut out = String::new();
    let mut previous_blank = false;

    for line in text.lines() {
        let is_blank = line.trim().is_empty();
        if is_blank {
            if previous_blank {
                continue;
            }
            previous_blank = true;
            out.push('\n');
            continue;
        }

        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(line.trim_end());
        previous_blank = false;
    }

    out
}

pub fn infer_thread_id_from_path(path: &Path) -> Option<String> {
    let parts = archive_stem(path)?.split('-').collect::<Vec<_>>();
    if parts.len() < 5 {
        return None;
    }
    Some(parts[parts.len() - 5..].join("-"))
}

pub fn preview_text(text: &str) -> String {
    let single_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    truncate(single_line, 120)
}

fn infer_title(text: Option<&str>) -> Option<String> {
    let text = text?;
    let mut in_environment_block = false;
    for line in text.lines().map(str::trim) {
        if line.is_empty() {
            continue;
        }
        if line.starts_with("<environment_context>") {
            in_environment_block = true;
            continue;
        }
        if line.starts_with("</environment_context>") {
            in_environment_block = false;
            continue;
        }
        if in_environment_block
            || line.starts_with("# Context from my IDE setup:")
            || line.starts_with("## Active file:")
            || line.starts_with("## Open tabs:")
        {
            continue;
        }
        return Some(truncate(line, 80));
    }
    None
}

pub fn truncate(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut chars = text.chars();
    let mut prefix: String = chars.by_ref().take(max_chars.saturating_sub(1)).collect();
    match chars.next() {
        None => text.to_string(),
        Some(last) if chars.next().is_none() => {
            prefix.push(last);
            prefix
        }
        Some(_) => {
            prefix.push('…');
            prefix
        }
    }
}

pub fn summarize_thread(parsed: &ParsedThread) -> ThreadSummary {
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

    ThreadSummary {
        thread_id: parsed.thread_id.clone(),
        provider: parsed.provider.clone(),
        title: parsed.title.clone(),
        updated_at: parsed.updated_at.clone(),
        source_kind: parsed.source_kind.clone(),
        path: parsed.path.clone(),
        cwd: parsed.cwd.clone(),
        message_count: parsed.messages.len(),
        user_message_count,
        assistant_message_count,
    }
}

/// Loads the archive's records, or only the last `limit` of them without holding the rest.
pub fn load_raw_records(path: &Path, limit: Option<usize>) -> Result<Vec<Value>> {
    let mut records = VecDeque::new();
    let skipped = read_lines(path, |line| {
        if limit.is_some_and(|limit| records.len() == limit) {
            records.pop_front();
        }
        let record: Box<RawValue> = serde_json::from_slice(line)?;
        if limit != Some(0) {
            records.push_back(record);
        }
        Ok(())
    })?;
    if let Some(skipped) = skipped {
        bail!(
            "failed to parse {}:{}: {}",
            skipped.path,
            skipped.first_line,
            skipped.error
        );
    }
    records
        .into_iter()
        .map(|record| Ok(serde_json::from_str(record.get())?))
        .collect()
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::{
        clean_message_text, infer_title, load_raw_records, parse_thread_file, preview_text,
        truncate,
    };

    #[cfg(unix)]
    #[test]
    fn scan_skips_self_and_mutual_symlink_loops() {
        use std::os::unix::fs::symlink;

        let home = tempdir().unwrap();
        let root = home.path().join("sessions");
        std::fs::create_dir_all(root.join("month")).unwrap();
        let target = root.join("month/demo.jsonl");
        std::fs::write(&target, "").unwrap();
        symlink("loop", root.join("loop")).unwrap();
        symlink("b", root.join("a")).unwrap();
        symlink("a", root.join("b")).unwrap();
        let files = super::scan_source_files(home.path()).expect("symlink loops aborted the scan");
        assert_eq!(files.len(), 1);
        assert_eq!(
            (files[0].path.as_path(), files[0].thread_id.as_str()),
            (target.as_path(), "demo")
        );
    }

    #[test]
    fn scan_keeps_one_archive_per_thread() {
        let home = tempdir().unwrap();
        let id = "019e17c2-26fc-7991-b6f4-a74322c7d4e0";
        let name = format!("rollout-2026-05-11T17-57-40-{id}");
        let live = home.path().join("sessions/2026/05/11");
        let archived = home.path().join("archived_sessions");
        std::fs::create_dir_all(&live).unwrap();
        std::fs::create_dir_all(&archived).unwrap();
        for path in [
            archived.join(format!("{name}.jsonl")),
            live.join(format!("{name}.jsonl.zst")),
            live.join(format!("{name}.jsonl")),
        ] {
            std::fs::write(&path, "").unwrap();
            let files = super::scan_source_files(home.path()).unwrap();
            assert_eq!(files.len(), 1, "duplicate archives of one thread");
            assert_eq!(files[0].path, path, "live and plain archives win");
            assert_eq!(files[0].thread_id, id);
        }
    }

    #[test]
    fn parses_compressed_rollouts_and_skips_corrupt_lines() {
        let tempdir = tempdir().unwrap();
        let id = "019e17c2-26fc-7991-b6f4-a74322c7d4e0";
        let path = tempdir
            .path()
            .join(format!("rollout-2026-05-11T17-57-40-{id}.jsonl.zst"));
        let contents = format!(
            r#"{{"timestamp":"t1","type":"session_meta","payload":{{"id":"{id}","cwd":"/repo","source":{{"subagent":"review"}},"cli_version":"1.0"}}}}
{{"timestamp":"t2","type":"response_item","payload":{{"type":"message","role":"user","content":[{{"type":"input_text","text":"first"}}]}}}}
{{"timestamp":"t3","type":"response_item","payload":{{"type":"mess
{{"timestamp":"t4","type":"response_item","payload":{{"type":"function_call","name":"shell","arguments":"{{}}"}}}}
{{"timestamp":"t5","type":"response_item","payload":{{"type":"message","role":"assistant","content":[{{"type":"output_text","text":"second"}}]}}}}
"#
        );
        std::fs::write(&path, zstd::encode_all(contents.as_bytes(), 0).unwrap()).unwrap();

        let parsed = parse_thread_file(&path, "live", None).unwrap();

        assert_eq!(parsed.thread_id, id);
        assert_eq!(parsed.cwd.as_deref(), Some("/repo"));
        assert_eq!(parsed.source, None);
        assert_eq!(parsed.cli_version.as_deref(), Some("1.0"));
        let texts = parsed
            .messages
            .iter()
            .map(|m| m.text.as_str())
            .collect::<Vec<_>>();
        assert_eq!(texts, ["first", "second"]);
        assert_eq!(parsed.messages[1].message_id, format!("{id}:m2"));
        assert_eq!(parsed.updated_at.as_deref(), Some("t5"));
        let skipped = parsed.skipped.expect("corrupt line was not reported");
        assert_eq!((skipped.lines, skipped.first_line), (1, 3));
    }

    #[cfg(unix)]
    #[test]
    fn scan_prefers_original_filename_over_file_aliases() {
        use std::os::unix::fs::symlink;

        let home = tempdir().unwrap();
        let root = home.path().join("sessions");
        std::fs::create_dir_all(root.join("month")).unwrap();
        let target = root.join("month/demo.jsonl");
        std::fs::write(&target, "").unwrap();
        symlink("month/demo.jsonl", root.join("alias.jsonl")).unwrap();
        let files = super::scan_source_files(home.path()).unwrap();
        assert_eq!(files.len(), 1, "symlink alias duplicated a source file");
        assert_eq!(files[0].path, target);
    }

    #[test]
    fn preview_uses_first_non_empty_line() {
        let preview = preview_text("\n\nhello\nworld");
        assert_eq!(preview, "hello");
    }

    #[test]
    fn truncate_handles_exact_and_long_unicode_strings() {
        assert_eq!(truncate("hello", 5), "hello");
        assert_eq!(truncate("hello!", 5), "hell…");
        assert_eq!(truncate("héllo🌍!", 6), "héllo…");
        assert_eq!(truncate("abc", 0), "");
    }

    #[test]
    fn load_raw_records_skips_blank_lines_and_reports_line_number_on_error() {
        let tempdir = tempdir().unwrap();
        let valid_path = tempdir.path().join("valid.jsonl");
        std::fs::write(&valid_path, "\n{\"a\":1}\n   \n{\"b\":2}\n").unwrap();
        let records = load_raw_records(&valid_path, None).unwrap();
        assert_eq!(records.len(), 2);
        let records = load_raw_records(&valid_path, Some(1)).unwrap();
        assert_eq!(records, [serde_json::json!({"b": 2})]);
        assert!(load_raw_records(&valid_path, Some(0)).unwrap().is_empty());

        let broken_path = tempdir.path().join("broken.jsonl");
        std::fs::write(&broken_path, "{\"a\":1}\n{not json\n").unwrap();
        let err = load_raw_records(&broken_path, Some(1)).unwrap_err();
        assert!(
            format!("{err:#}").contains("broken.jsonl:2"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn title_skips_environment_context() {
        let input = "<environment_context>\nfoo\n</environment_context>\n\nBuild a CLI";
        let title = infer_title(Some(input));
        assert_eq!(title.as_deref(), Some("Build a CLI"));
    }

    #[test]
    fn clean_message_text_strips_scaffolding() {
        let input = "# AGENTS.md instructions for /tmp/x\n<INSTRUCTIONS>\nignore\n</INSTRUCTIONS>\n<environment_context>\nignore\n</environment_context>\n\n## My request for Codex:\nBuild a CLI";
        assert_eq!(clean_message_text(input), "Build a CLI");
    }

    #[test]
    fn parse_thread_file_uses_path_thread_id_as_canonical_thread() {
        let tempdir = tempdir().unwrap();
        let child_id = "019e17c2-26fc-7991-b6f4-a74322c7d4e0";
        let parent_id = "019e177b-9eea-7c90-900f-64be49852db6";
        let path = tempdir
            .path()
            .join(format!("rollout-2026-05-11T17-57-40-{child_id}.jsonl"));
        let contents = format!(
            r#"{{"timestamp":"2026-05-11T15:57:40.554Z","type":"session_meta","payload":{{"id":"{parent_id}","timestamp":"2026-05-11T14:40:38.123Z","cwd":"/parent"}}}}
{{"timestamp":"2026-05-11T15:57:40.554Z","type":"session_meta","payload":{{"id":"{child_id}","timestamp":"2026-05-11T15:57:40.476Z","cwd":"/child"}}}}
{{"timestamp":"2026-05-11T15:57:40.555Z","type":"response_item","payload":{{"type":"message","role":"user","content":[{{"type":"input_text","text":"hello"}}]}}}}
"#,
        );
        std::fs::write(&path, contents).unwrap();

        let parsed = parse_thread_file(&path, "live", None).unwrap();

        assert_eq!(parsed.thread_id, child_id);
        assert_eq!(parsed.cwd.as_deref(), Some("/child"));
        assert_eq!(parsed.messages[0].thread_id, child_id);
        assert_eq!(parsed.messages[0].message_id, format!("{child_id}:m1"));
    }
}
