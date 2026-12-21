use std::collections::HashMap;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;

use crate::jsonl::{Text, archive_stem, read_lines};
use crate::model::{NormalizedMessage, ParsedThread, SkippedLines};
use crate::session::{
    ContentItem, SourceFile, collapse_blank_lines, one_file_per_thread, preview_text, scan_root,
    truncate, walk_files,
};

#[derive(Debug, Clone)]
pub struct ClaudeSessionIndexEntry {
    pub title: Option<String>,
    pub updated_at: Option<String>,
    pub cwd: Option<String>,
}

/// Claude Code rewrites each project's index in place, so a sync can read a torn copy.
/// Unparsable indexes are skipped and reported; their sessions keep their own titles.
pub fn read_claude_session_index(
    claude_home: &Path,
) -> Result<(HashMap<String, ClaudeSessionIndexEntry>, Vec<SkippedLines>)> {
    let mut entries = HashMap::new();
    let mut skipped = Vec::new();
    let projects = claude_root(claude_home);
    let is_index = |path: &Path, _| {
        path.file_name()
            .is_some_and(|name| name == "sessions-index.json")
    };
    walk_files(&projects, Some(2), is_index, |path| {
        let file =
            File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
        let value: Value = match serde_json::from_reader(BufReader::new(file)) {
            Ok(value) => value,
            Err(error) if error.is_io() => {
                return Err(error).with_context(|| format!("failed to read {}", path.display()));
            }
            Err(error) => {
                skipped.push(SkippedLines {
                    path: path.display().to_string(),
                    lines: 1,
                    first_line: error.line(),
                    error: error.to_string(),
                });
                return Ok(());
            }
        };
        let Some(index_entries) = value.get("entries").and_then(Value::as_array) else {
            return Ok(());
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
        Ok(())
    })?;
    Ok((entries, skipped))
}

pub fn claude_root(claude_home: &Path) -> PathBuf {
    claude_home.join("projects")
}

pub fn scan_claude_source_files(claude_home: &Path) -> Result<Vec<SourceFile>> {
    let mut files = Vec::new();
    scan_root(
        &claude_root(claude_home),
        "claude",
        "project",
        Some(2),
        &mut files,
    )?;
    Ok(one_file_per_thread(files))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeRecord<'a> {
    #[serde(default, borrow, rename = "type")]
    kind: Text<'a>,
    #[serde(default, borrow)]
    timestamp: Text<'a>,
    #[serde(default, borrow)]
    cwd: Text<'a>,
    #[serde(default, borrow)]
    user_type: Text<'a>,
    #[serde(default, borrow)]
    entrypoint: Text<'a>,
    #[serde(default, borrow)]
    version: Text<'a>,
    #[serde(default, borrow)]
    custom_title: Text<'a>,
    #[serde(default, borrow)]
    ai_title: Text<'a>,
    #[serde(default)]
    is_meta: Option<bool>,
    #[serde(default, borrow)]
    message: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct ClaudeMessage<'a> {
    #[serde(default, borrow)]
    id: Text<'a>,
    #[serde(default, borrow)]
    role: Text<'a>,
    #[serde(default, borrow)]
    content: Option<&'a RawValue>,
}

pub fn parse_claude_thread_file(
    path: &Path,
    title_override: Option<&ClaudeSessionIndexEntry>,
) -> Result<ParsedThread> {
    let raw_session_id = archive_stem(path)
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

    let skipped = read_lines(path, |line| {
        let record: ClaudeRecord = serde_json::from_slice(line)?;
        let timestamp = record.timestamp.get();
        if let Some(timestamp) = timestamp {
            timestamp.clone_into(last_timestamp.get_or_insert_default());
        }
        record.cwd.fill(&mut cwd);
        record.user_type.fill(&mut originator);
        record.entrypoint.fill(&mut source);
        record.version.fill(&mut cli_version);

        match record.kind.get() {
            Some("custom-title") => {
                if let Some(title) = first_non_empty([record.custom_title.get()]) {
                    custom_title = Some(title.to_string());
                }
            }
            Some("ai-title") => {
                if let Some(title) = first_non_empty([record.ai_title.get()]) {
                    ai_title = Some(title.to_string());
                }
            }
            Some("user" | "assistant") => {
                if record.is_meta == Some(true) {
                    return Ok(());
                }
                let Some(message) = record.message else {
                    return Ok(());
                };
                let message: ClaudeMessage = serde_json::from_str(message.get())?;
                let role = match message.role.get() {
                    Some(role @ ("user" | "assistant")) => role,
                    _ => return Ok(()),
                };
                let Some(content) = message.content else {
                    return Ok(());
                };
                let Some(text) = extract_content_text(content, role)? else {
                    return Ok(());
                };
                let text = clean_claude_message_text(&text);
                if text.is_empty() {
                    return Ok(());
                }
                if role == "user" && first_user_text.is_none() {
                    first_user_text = Some(text.clone());
                }

                if role == "assistant" {
                    let current_record_id = message.id.into_owned();
                    if current_record_id.is_some()
                        && current_record_id == last_assistant_record_id
                        && let Some(last) = messages.last_mut()
                        && last.role == "assistant"
                    {
                        last.text.push_str("\n\n");
                        last.text.push_str(&text);
                        last.preview = preview_text(&last.text);
                        return Ok(());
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
                    timestamp: timestamp.map(ToOwned::to_owned),
                    preview: preview_text(&text),
                    text,
                });
            }
            _ => {
                last_assistant_record_id = None;
            }
        }
        Ok(())
    })?;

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
        skipped,
    })
}

/// Message content is either a plain string or a list of typed blocks.
fn extract_content_text(content: &RawValue, role: &str) -> serde_json::Result<Option<String>> {
    match content.get().as_bytes().first() {
        Some(b'"') => return serde_json::from_str(content.get()),
        Some(b'[') => {}
        _ => return Ok(None),
    }
    let items: Vec<ContentItem> = serde_json::from_str(content.get())?;
    if role == "user"
        && items
            .iter()
            .any(|item| item.kind.get() == Some("tool_result"))
    {
        return Ok(None);
    }

    let parts = items
        .iter()
        .filter_map(|item| match item.kind.get() {
            Some("text") => item.text.get(),
            Some("image") if role == "user" => Some("[Image]"),
            _ => None,
        })
        .collect::<Vec<_>>();
    Ok((!parts.is_empty()).then(|| parts.join("\n\n")))
}

fn clean_claude_message_text(text: &str) -> String {
    let trimmed = text.trim();
    if is_claude_scaffolding(trimmed) {
        return String::new();
    }
    collapse_blank_lines(trimmed).trim().to_string()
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
