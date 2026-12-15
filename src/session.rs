use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use serde_json::Value;

use crate::model::{NormalizedMessage, ParsedThread, ThreadSummary};

#[derive(Debug, Clone)]
pub struct SourceFile {
    pub path: PathBuf,
    pub provider: &'static str,
    pub source_kind: &'static str,
    pub size: u64,
    pub mtime_secs: i64,
}

pub fn read_session_index(codex_home: &Path) -> Result<HashMap<String, (String, Option<String>)>> {
    let index_path = codex_home.join("session_index.jsonl");
    if !index_path.try_exists()? {
        return Ok(HashMap::new());
    }

    let file = File::open(&index_path)
        .with_context(|| format!("failed to open {}", index_path.display()))?;
    let reader = BufReader::new(file);
    let mut titles = HashMap::new();

    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(&line)
            .with_context(|| format!("failed to parse {}", index_path.display()))?;
        if let Some(id) = value.get("id").and_then(Value::as_str) {
            let title = value
                .get("thread_name")
                .and_then(Value::as_str)
                .unwrap_or(id)
                .to_string();
            let updated_at = value
                .get("updated_at")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            titles.insert(id.to_string(), (title, updated_at));
        }
    }

    Ok(titles)
}

pub fn scan_source_files(codex_home: &Path) -> Result<Vec<SourceFile>> {
    let mut files = Vec::new();
    scan_root(
        &codex_home.join("sessions"),
        "codex",
        "live",
        None,
        &mut files,
    )?;
    scan_root(
        &codex_home.join("archived_sessions"),
        "codex",
        "archived",
        None,
        &mut files,
    )?;
    Ok(files)
}

/// Visit regular files until the callback returns true, then return that path.
/// Only the root is optional. A failed descent must abort pruning.
pub fn walk_files(
    root: &Path,
    max_depth: Option<usize>,
    mut visit: impl FnMut(&Path, usize) -> Result<bool>,
) -> Result<Option<PathBuf>> {
    match root.symlink_metadata() {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        result => result.with_context(|| format!("failed to inspect {}", root.display()))?,
    };
    let mut pending = vec![(root.to_path_buf(), 1)];
    while let Some((dir, depth)) = pending.pop() {
        let context = || format!("failed to read {}", dir.display());
        for entry in std::fs::read_dir(&dir).with_context(context)? {
            let entry = entry.with_context(context)?;
            let kind = entry.file_type().with_context(context)?;
            if kind.is_dir() && max_depth.is_none_or(|max| depth < max) {
                pending.push((entry.path(), depth + 1));
            } else if kind.is_file() && visit(&entry.path(), depth)? {
                return Ok(Some(entry.path()));
            }
        }
    }
    Ok(None)
}

pub fn scan_root(
    root: &Path,
    provider: &'static str,
    source_kind: &'static str,
    exact_depth: Option<usize>,
    files: &mut Vec<SourceFile>,
) -> Result<()> {
    walk_files(root, exact_depth, |path, depth| {
        if exact_depth.is_some_and(|expected| depth != expected)
            || path.extension().is_none_or(|ext| ext != "jsonl")
        {
            return Ok(false);
        }
        let metadata = path
            .metadata()
            .with_context(|| format!("failed to inspect {}", path.display()))?;
        let mtime_secs = metadata
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or_default();
        files.push(SourceFile {
            path: path.to_path_buf(),
            provider,
            source_kind,
            size: metadata.len(),
            mtime_secs,
        });
        Ok(false)
    })?;
    Ok(())
}

pub fn parse_thread_file(
    path: &Path,
    source_kind: &str,
    title_override: Option<&(String, Option<String>)>,
) -> Result<ParsedThread> {
    let file = File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    let reader = BufReader::new(file);
    let mut thread_id = infer_thread_id_from_path(path);
    let mut session_timestamp = None;
    let mut cwd = None;
    let mut originator = None;
    let mut source = None;
    let mut cli_version = None;
    let mut last_timestamp = None;
    let mut first_user_text = None;
    let mut messages = Vec::new();

    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(&line)
            .with_context(|| format!("failed to parse {}", path.display()))?;
        let record_type = value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let timestamp = value
            .get("timestamp")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        if let Some(ts) = &timestamp {
            last_timestamp = Some(ts.clone());
        }

        match record_type {
            "session_meta" => {
                let payload = value.get("payload").and_then(Value::as_object);
                if let Some(payload) = payload {
                    let payload_thread_id = payload.get("id").and_then(Value::as_str);
                    if thread_id.is_none() {
                        thread_id = payload_thread_id.map(ToOwned::to_owned);
                    }
                    if payload_thread_id != thread_id.as_deref() {
                        continue;
                    }
                    if session_timestamp.is_none() {
                        session_timestamp = payload
                            .get("timestamp")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned);
                    }
                    if cwd.is_none() {
                        cwd = payload
                            .get("cwd")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned);
                    }
                    if originator.is_none() {
                        originator = payload
                            .get("originator")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned);
                    }
                    if source.is_none() {
                        source = payload
                            .get("source")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned);
                    }
                    if cli_version.is_none() {
                        cli_version = payload
                            .get("cli_version")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned);
                    }
                }
            }
            "response_item" => {
                if let Some((role, text)) = parse_message_record(&value) {
                    if role == "user" && first_user_text.is_none() {
                        first_user_text = Some(text.clone());
                    }
                    let current_thread_id = thread_id
                        .as_deref()
                        .ok_or_else(|| anyhow!("missing thread id in {}", path.display()))?;
                    let ordinal = messages.len() + 1;
                    messages.push(NormalizedMessage {
                        message_id: format!("{current_thread_id}:m{ordinal}"),
                        thread_id: current_thread_id.to_string(),
                        ordinal,
                        role: role.to_string(),
                        timestamp: timestamp.clone(),
                        preview: preview_text(&text),
                        text,
                    });
                }
            }
            _ => {}
        }
    }

    let thread_id = thread_id
        .or_else(|| infer_thread_id_from_path(path))
        .ok_or_else(|| anyhow!("failed to infer thread id from {}", path.display()))?;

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
    })
}

fn parse_message_record(value: &Value) -> Option<(&str, String)> {
    let payload = value.get("payload")?.as_object()?;
    if payload.get("type")?.as_str()? != "message" {
        return None;
    }

    let role = payload.get("role")?.as_str()?;
    if role != "user" && role != "assistant" {
        return None;
    }

    let content = payload.get("content")?.as_array()?;
    let mut parts = Vec::new();
    for item in content {
        let item_type = item.get("type").and_then(Value::as_str).unwrap_or_default();
        let text = match item_type {
            "input_text" | "output_text" | "text" => item.get("text").and_then(Value::as_str),
            _ => None,
        };
        if let Some(text) = text {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed.to_string());
            }
        }
    }

    if parts.is_empty() {
        None
    } else {
        let cleaned = clean_message_text(&parts.join("\n\n"));
        if cleaned.is_empty() {
            None
        } else {
            Some((role, cleaned))
        }
    }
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

fn collapse_blank_lines(text: &str) -> String {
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
    let stem = path.file_stem()?.to_str()?;
    let parts = stem.split('-').collect::<Vec<_>>();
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

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut truncated = text
        .chars()
        .take(max_chars.saturating_sub(1))
        .collect::<String>();
    truncated.push('…');
    truncated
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

pub fn load_raw_records(path: &Path) -> Result<Vec<Value>> {
    let file = File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    let reader = BufReader::new(file);
    reader
        .lines()
        .map(|line| -> Result<Value> {
            let line = line?;
            let value: Value = serde_json::from_str(&line)
                .with_context(|| format!("failed to parse {}", path.display()))?;
            Ok(value)
        })
        .collect()
}

pub fn locate_thread_file(
    codex_home: &Path,
    thread_id: &str,
) -> Result<Option<(PathBuf, &'static str)>> {
    for (root, source_kind) in [
        (codex_home.join("sessions"), "live"),
        (codex_home.join("archived_sessions"), "archived"),
    ] {
        let found = walk_files(&root, None, |path, _| {
            Ok(path.extension().is_some_and(|ext| ext == "jsonl")
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.contains(thread_id)))
        })?;
        if let Some(path) = found {
            return Ok(Some((path, source_kind)));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::{clean_message_text, infer_title, parse_thread_file, preview_text};

    #[test]
    fn preview_uses_first_non_empty_line() {
        let preview = preview_text("\n\nhello\nworld");
        assert_eq!(preview, "hello");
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
