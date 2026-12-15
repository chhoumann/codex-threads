use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use tempfile::{TempDir, tempdir};

const CODEX: &str = ".codex/sessions/month/test.jsonl";
const CLAUDE: &str = ".claude/projects/project/example.jsonl";

fn cli(home: &Path, args: &[&str], status: i32) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_codex-threads"))
        .env("HOME", home)
        .env_remove("CODEX_HOME")
        .env_remove("CLAUDE_HOME")
        .arg("--json")
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(status),
        "{args:?} returned {output:?}"
    );
    assert!(
        output.stderr.is_empty(),
        "{args:?} wrote non-JSON diagnostics: {output:?}"
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn indexed_home() -> TempDir {
    let home = tempdir().unwrap();
    let codex = home.path().join(CODEX);
    let claude = home.path().join(CLAUDE);
    fs::create_dir_all(codex.parent().unwrap()).unwrap();
    fs::create_dir_all(claude.parent().unwrap()).unwrap();
    fs::write(codex, r#"{"type":"session_meta","payload":{"id":"codexid"}}
{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"cobalt"}]}}"#).unwrap();
    fs::write(
        claude,
        r#"{"type":"user","message":{"role":"user","content":"indigo"}}"#,
    )
    .unwrap();
    assert_eq!(cli(home.path(), &["sync"], 0)["indexed_threads"], 2);
    home
}

fn hits(home: &Path, query: &str) -> Value {
    cli(home, &["messages", "search", query], 0)["count"].clone()
}

#[test]
fn rebuilding_one_provider_preserves_the_other_providers_search_results() {
    let home = indexed_home();
    let home = home.path();
    for (provider, other) in [("claude", "cobalt"), ("codex", "indigo")] {
        let report = cli(home, &["--source", provider, "sync", "--rebuild"], 0);
        assert_eq!(report["indexed_threads"], 1);
        assert_eq!(
            hits(home, other),
            1,
            "{provider} rebuild lost the other provider"
        );
    }
}

#[test]
fn failed_rebuild_rolls_back_earlier_replacements() {
    let home = indexed_home();
    let home = home.path();
    // Claude sorts first, so this replacement precedes the parse failure.
    fs::write(
        home.join(CLAUDE),
        r#"{"type":"user","message":{"role":"user","content":"violet"}}"#,
    )
    .unwrap();
    fs::write(home.join(CODEX), "{").unwrap();
    let error = cli(home, &["sync", "--rebuild"], 1);
    assert!(error["error"]["message"].as_str().unwrap().contains(CODEX));
    assert_eq!(
        hits(home, "indigo"),
        1,
        "failed rebuild committed a replacement"
    );
    assert_eq!(hits(home, "cobalt"), 1);
    assert_eq!(hits(home, "violet"), 0);
}

#[test]
fn sync_ignores_unselected_provider_indexes() {
    let home = indexed_home();
    let home = home.path();
    fs::write(home.join(".codex/session_index.jsonl"), "{").unwrap();
    cli(home, &["--source", "claude", "sync"], 0);
    fs::remove_file(home.join(".codex/session_index.jsonl")).unwrap();
    fs::write(
        home.join(".claude/projects/project/sessions-index.json"),
        "{",
    )
    .unwrap();
    cli(home, &["--source", "codex", "sync"], 0);
}

#[test]
fn scan_failure_does_not_prune_indexed_threads() {
    let home = indexed_home();
    let home = home.path();
    let projects = home.join(".claude/projects");
    fs::rename(&projects, home.join("saved")).unwrap();
    fs::write(&projects, "").unwrap();
    let error = cli(home, &["sync", "--rebuild"], 1);
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains(".claude/projects")
    );
    assert_eq!(hits(home, "indigo"), 1);
    assert_eq!(hits(home, "cobalt"), 1);
}

#[cfg(unix)]
#[test]
fn unreadable_nested_directory_does_not_prune_indexed_threads() {
    use std::os::unix::fs::PermissionsExt;
    let home = indexed_home();
    let home = home.path();
    let month = home.join(".codex/sessions/month");
    let permissions = fs::metadata(&month).unwrap().permissions();
    fs::set_permissions(&month, fs::Permissions::from_mode(0o000)).unwrap();
    // Privileged users can still read mode 000 directories.
    if fs::read_dir(&month).is_err() {
        let error = cli(home, &["sync"], 1);
        assert!(
            error["error"]["message"]
                .as_str()
                .unwrap()
                .contains("sessions/month")
        );
        assert_eq!(hits(home, "cobalt"), 1);
    }
    fs::set_permissions(&month, permissions).unwrap();
}

#[test]
fn doctor_does_not_create_a_missing_index() {
    let home = tempdir().unwrap();
    assert_eq!(
        cli(home.path(), &["doctor"], 0)["index"]["exists"],
        false,
        "doctor created an empty index"
    );
    assert_eq!(
        cli(home.path(), &["threads", "list"], 1)["error"]["code"],
        "index_missing"
    );
}

#[test]
fn json_usage_errors_keep_claps_exit_status() {
    let home = tempdir().unwrap();
    let error = cli(home.path(), &["--source", "invalid", "sync"], 2);
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--source")
    );
}

#[test]
fn sync_keeps_fts_in_step_with_moves_replacements_and_deletions() {
    let home = indexed_home();
    let home = home.path();
    let archive = home.join(".codex/archived_sessions");
    fs::create_dir(&archive).unwrap();
    let moved = archive.join("test.jsonl");
    fs::rename(home.join(CODEX), &moved).unwrap();
    fs::write(
        home.join(CLAUDE),
        r#"{"type":"user","message":{"role":"user","content":"turquoise"}}"#,
    )
    .unwrap();
    cli(home, &["sync"], 0);
    assert_eq!(hits(home, "cobalt"), 1);
    assert_eq!(hits(home, "indigo"), 0);
    assert_eq!(hits(home, "turquoise"), 1);
    fs::remove_file(moved).unwrap();
    assert_eq!(cli(home, &["sync"], 0)["removed_threads"], 1);

    let conn = rusqlite::Connection::open(home.join(".codex-threads/index.sqlite")).unwrap();
    let remaining: Vec<String> = conn
        .prepare("SELECT text FROM messages_fts")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(remaining, ["turquoise"]);
}
