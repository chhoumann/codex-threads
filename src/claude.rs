use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use serde_json::Value;
use walkdir::WalkDir;

use crate::model::{NormalizedMessage, ParsedThread};
use crate::session::{SourceFile, preview_text};

#[derive(Debug, Clone)]
pub struct ClaudeSessionIndexEntry {
    pub title: Option<String>,
    pub updated_at: Option<String>,
    pub cwd: Option<String>,
}

pub fn read_claude_session_index(
    claude_home: &Path,
) -> Result<HashMap<String, ClaudeSessionIndexEntry>> {
    let mut entries = HashMap::new();
    let projects = claude_home.join("projects");
    if !projects.exists() {
        return Ok(entries);
    }

    for entry in WalkDir::new(&projects)
        .max_depth(2)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_file())
    {
        let path = entry.path();
        if path.file_name().and_then(|name| name.to_str()) != Some("sessions-index.json") {
            continue;
        }
        let value: Value = serde_json::from_reader(
            File::open(path).with_context(|| format!("failed to open {}", path.display()))?,
        )
        .with_context(|| format!("failed to parse {}", path.display()))?;
        let Some(index_entries) = value.get("entries").and_then(Value::as_array) else {
            continue;
        };
        for item in index_entries {
            let Some(session_id) = item.get("sessionId").and_then(Value::as_str) else {
                continue;
            };
            let title = first_non_empty([
                item.get("summary").and_then(Value::as_str),
                item.get("firstPrompt").and_then(Value::as_str),
            ]);
            let updated_at = first_non_empty([
                item.get("modified").and_then(Value::as_str),
                item.get("created").and_then(Value::as_str),
            ]);
            let cwd = item
                .get("projectPath")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            entries.insert(
                session_id.to_string(),
                ClaudeSessionIndexEntry {
                    title: title.map(ToOwned::to_owned),
                    updated_at: updated_at.map(ToOwned::to_owned),
                    cwd,
                },
            );
        }
    }

    Ok(entries)
}

pub fn scan_claude_source_files(claude_home: &Path) -> Result<Vec<SourceFile>> {
    let mut files = Vec::new();
    let projects = claude_home.join("projects");
    if !projects.exists() {
        return Ok(files);
    }

    for entry in WalkDir::new(projects)
        .min_depth(2)
        .max_depth(2)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_file())
    {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }
        let metadata = entry.metadata()?;
        let modified = metadata.modified()?;
        let mtime_secs = modified
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or_default();
        files.push(SourceFile {
            path: path.to_path_buf(),
            provider: "claude",
            source_kind: "project",
            size: metadata.len(),
            mtime_secs,
        });
    }

    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

pub fn parse_claude_thread_file(
    path: &Path,
    title_override: Option<&ClaudeSessionIndexEntry>,
) -> Result<ParsedThread> {
    let file = File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    let reader = BufReader::new(file);
    let raw_session_id = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(ToOwned::to_owned)
        .ok_or_else(|| anyhow!("failed to infer Claude session id from {}", path.display()))?;
    let thread_id = format!("claude:{raw_session_id}");

    let mut cwd = title_override.and_then(|entry| entry.cwd.clone());
    let mut originator = None;
    let mut source = None;
    let mut cli_version = None;
    let mut last_timestamp = None;
    let mut first_user_text = None;
    let mut custom_title = None;
    let mut ai_title = None;
    let mut messages: Vec<NormalizedMessage> = Vec::new();
    let mut last_assistant_record_id: Option<String> = None;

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

        if cwd.is_none() {
            cwd = value
                .get("cwd")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
        }
        if originator.is_none() {
            originator = value
                .get("userType")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
        }
        if source.is_none() {
            source = value
                .get("entrypoint")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
        }
        if cli_version.is_none() {
            cli_version = value
                .get("version")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
        }

        match record_type {
            "custom-title" => {
                if let Some(title) = value.get("customTitle").and_then(Value::as_str) {
                    if !title.trim().is_empty() {
                        custom_title = Some(title.trim().to_string());
                    }
                }
            }
            "ai-title" => {
                if let Some(title) = value.get("aiTitle").and_then(Value::as_str) {
                    if !title.trim().is_empty() {
                        ai_title = Some(title.trim().to_string());
                    }
                }
            }
            "user" | "assistant" => {
                let Some((role, text)) = parse_claude_message_record(&value) else {
                    continue;
                };
                if role == "user" && first_user_text.is_none() {
                    first_user_text = Some(text.clone());
                }

                if role == "assistant" {
                    let current_record_id = value
                        .get("message")
                        .and_then(|message| message.get("id"))
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned);
                    if current_record_id.is_some()
                        && current_record_id == last_assistant_record_id
                        && let Some(last) = messages.last_mut()
                        && last.role == "assistant"
                    {
                        last.text.push_str("\n\n");
                        last.text.push_str(&text);
                        last.preview = preview_text(&last.text);
                        continue;
                    }
                    last_assistant_record_id = current_record_id;
                } else {
                    last_assistant_record_id = None;
                }

                let ordinal = messages.len() + 1;
                messages.push(NormalizedMessage {
                    message_id: format!("{thread_id}:m{ordinal}"),
                    thread_id: thread_id.clone(),
                    ordinal,
                    role: role.to_string(),
                    timestamp: timestamp.clone(),
                    preview: preview_text(&text),
                    text,
                });
            }
            _ => {
                last_assistant_record_id = None;
            }
        }
    }

    let title = custom_title
        .or(ai_title)
        .or_else(|| title_override.and_then(|entry| entry.title.clone()))
        .or_else(|| infer_title(first_user_text.as_deref()))
        .unwrap_or_else(|| raw_session_id.clone());
    let updated_at = title_override
        .and_then(|entry| entry.updated_at.clone())
        .or_else(|| last_timestamp.clone());

    Ok(ParsedThread {
        thread_id,
        provider: "claude".to_string(),
        title,
        updated_at,
        source_kind: "project".to_string(),
        path: path.display().to_string(),
        cwd,
        messages,
        session_timestamp: None,
        originator,
        source,
        cli_version,
    })
}

pub fn locate_claude_thread_file(claude_home: &Path, thread_id: &str) -> Result<Option<PathBuf>> {
    let needle = thread_id.strip_prefix("claude:").unwrap_or(thread_id);
    let projects = claude_home.join("projects");
    if !projects.exists() {
        return Ok(None);
    }

    for entry in WalkDir::new(projects)
        .min_depth(2)
        .max_depth(2)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_file())
    {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }
        let matches = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(|stem| stem == needle)
            .unwrap_or(false);
        if matches {
            return Ok(Some(path.to_path_buf()));
        }
    }
    Ok(None)
}

fn parse_claude_message_record(value: &Value) -> Option<(&str, String)> {
    if value
        .get("isMeta")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return None;
    }
    let message = value.get("message")?.as_object()?;
    let role = message.get("role")?.as_str()?;
    if role != "user" && role != "assistant" {
        return None;
    }

    let text = extract_content_text(message.get("content")?, role)?;
    let cleaned = clean_claude_message_text(&text);
    if cleaned.is_empty() {
        None
    } else {
        Some((role, cleaned))
    }
}

fn extract_content_text(content: &Value, role: &str) -> Option<String> {
    if let Some(text) = content.as_str() {
        return Some(text.to_string());
    }
    let items = content.as_array()?;
    if role == "user"
        && items
            .iter()
            .any(|item| item.get("type").and_then(Value::as_str) == Some("tool_result"))
    {
        return None;
    }

    let mut parts = Vec::new();
    for item in items {
        match item.get("type").and_then(Value::as_str).unwrap_or_default() {
            "text" => {
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    parts.push(text.to_string());
                }
            }
            "image" if role == "user" => {
                parts.push("[Image]".to_string());
            }
            _ => {}
        }
    }

    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}

fn clean_claude_message_text(text: &str) -> String {
    let trimmed = text.trim();
    if is_claude_scaffolding(trimmed) {
        return String::new();
    }
    collapse_blank_lines(trimmed)
}

fn is_claude_scaffolding(text: &str) -> bool {
    [
        "<bash-input>",
        "<bash-stdout>",
        "<ci-monitor-event>",
        "<command-message>",
        "<command-name>",
        "<local-command-caveat>",
        "<local-command-stdout>",
        "<task-notification>",
    ]
    .iter()
    .any(|prefix| text.starts_with(prefix))
}

fn infer_title(text: Option<&str>) -> Option<String> {
    let text = text?;
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line == "[Image]" {
            continue;
        }
        return Some(truncate(line, 80));
    }
    None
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

    out.trim().to_string()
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

fn first_non_empty<'a>(items: impl IntoIterator<Item = Option<&'a str>>) -> Option<&'a str> {
    items
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|item| !item.is_empty())
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::{ClaudeSessionIndexEntry, parse_claude_thread_file};

    #[test]
    fn parses_claude_jsonl_into_clean_thread() {
        let tempdir = tempdir().unwrap();
        let session_id = "4bd89fa6-4510-42e3-950b-a7ad64a8b76d";
        let path = tempdir.path().join(format!("{session_id}.jsonl"));
        let contents = r#"{"type":"mode","mode":"normal","sessionId":"4bd89fa6-4510-42e3-950b-a7ad64a8b76d"}
{"parentUuid":null,"isSidechain":false,"type":"user","message":{"role":"user","content":"<command-name>/effort</command-name>"},"uuid":"u0","timestamp":"2026-05-28T17:48:35.029Z","cwd":"/tmp/project","userType":"external","version":"2.1.153","entrypoint":"cli","sessionId":"4bd89fa6-4510-42e3-950b-a7ad64a8b76d"}
{"parentUuid":"u0","isSidechain":false,"type":"user","message":{"role":"user","content":"Build me a CLI"},"uuid":"u1","timestamp":"2026-05-28T17:49:33.457Z","cwd":"/tmp/project","userType":"external","version":"2.1.153","entrypoint":"cli","sessionId":"4bd89fa6-4510-42e3-950b-a7ad64a8b76d"}
{"type":"ai-title","aiTitle":"Build CLI tool","sessionId":"4bd89fa6-4510-42e3-950b-a7ad64a8b76d"}
{"parentUuid":"u1","type":"assistant","message":{"id":"msg_1","role":"assistant","content":[{"type":"thinking","thinking":"hidden"}]},"uuid":"a0","timestamp":"2026-05-28T17:49:34.000Z","sessionId":"4bd89fa6-4510-42e3-950b-a7ad64a8b76d"}
{"parentUuid":"a0","type":"assistant","message":{"id":"msg_1","role":"assistant","content":[{"type":"text","text":"I'll inspect the repo."}]},"uuid":"a1","timestamp":"2026-05-28T17:49:35.000Z","sessionId":"4bd89fa6-4510-42e3-950b-a7ad64a8b76d"}
{"parentUuid":"a1","type":"assistant","message":{"id":"msg_1","role":"assistant","content":[{"type":"text","text":"Then implement it."}]},"uuid":"a2","timestamp":"2026-05-28T17:49:36.000Z","sessionId":"4bd89fa6-4510-42e3-950b-a7ad64a8b76d"}
{"parentUuid":"a2","type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"noisy output","tool_use_id":"toolu_1"}]},"uuid":"u2","timestamp":"2026-05-28T17:49:37.000Z","sessionId":"4bd89fa6-4510-42e3-950b-a7ad64a8b76d"}
"#;
        std::fs::write(&path, contents).unwrap();

        let parsed = parse_claude_thread_file(
            &path,
            Some(&ClaudeSessionIndexEntry {
                title: Some("Index title".to_string()),
                updated_at: Some("2026-05-28T18:00:00.000Z".to_string()),
                cwd: Some("/tmp/project".to_string()),
            }),
        )
        .unwrap();

        assert_eq!(parsed.thread_id, format!("claude:{session_id}"));
        assert_eq!(parsed.provider, "claude");
        assert_eq!(parsed.title, "Build CLI tool");
        assert_eq!(
            parsed.updated_at.as_deref(),
            Some("2026-05-28T18:00:00.000Z")
        );
        assert_eq!(parsed.messages.len(), 2);
        assert_eq!(parsed.messages[0].role, "user");
        assert_eq!(parsed.messages[0].text, "Build me a CLI");
        assert_eq!(parsed.messages[1].role, "assistant");
        assert_eq!(
            parsed.messages[1].text,
            "I'll inspect the repo.\n\nThen implement it."
        );
    }
}
