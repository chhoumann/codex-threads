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
    conn.execute_batch("INSERT INTO messages_fts(messages_fts, rank) VALUES('integrity-check', 1)")
        .unwrap();
    assert_eq!(hits(home, "cobalt"), 0);
    assert_eq!(hits(home, "turquoise"), 1);
}

#[test]
fn first_open_reindexes_legacy_messages_without_the_archives() {
    let home = tempdir().unwrap();
    let dir = home.path().join(".codex-threads");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("index.sqlite");
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TABLE threads (
            thread_id TEXT PRIMARY KEY, provider TEXT, title TEXT, updated_at TEXT,
            source_kind TEXT, path TEXT UNIQUE, cwd TEXT, session_timestamp TEXT,
            originator TEXT, source TEXT, cli_version TEXT, message_count INTEGER,
            user_message_count INTEGER, assistant_message_count INTEGER,
            file_size INTEGER, file_mtime_secs INTEGER
         );
         CREATE TABLE messages (
            message_id TEXT PRIMARY KEY, thread_id TEXT REFERENCES threads ON DELETE CASCADE,
            ordinal INTEGER, role TEXT, timestamp TEXT, text TEXT, preview TEXT
         );
         CREATE VIRTUAL TABLE messages_fts USING fts5(
            message_id UNINDEXED, thread_id UNINDEXED, role UNINDEXED, title, text
         );
         INSERT INTO threads VALUES
            ('one','codex','First',NULL,'live','p',NULL,'2026-03-01',NULL,NULL,NULL,1,1,0,1,1),
            ('claude:two','claude','Second','2026-02-01','project','q',NULL,NULL,NULL,NULL,NULL,1,1,0,1,1);
         INSERT INTO messages VALUES
            ('one:m1','one',1,'user',NULL,'résumé','résumé'),
            ('claude:two:m1','claude:two',1,'user',NULL,'other','other');
         INSERT INTO messages_fts VALUES ('one:m1','one','user','First','résumé');",
    ).unwrap();
    let home = home.path();
    assert_eq!(
        hits(home, "second other"),
        1,
        "upgrade missed an unindexed message"
    );
    conn.execute_batch("VACUUM").unwrap();
    assert_eq!(hits(home, "first resume"), 1);
    let list = cli(home, &["threads", "list"], 0);
    assert_eq!(list[0]["thread_id"], "one");
    assert_eq!(list[1]["thread_id"], "claude:two");
    assert_eq!(
        cli(home, &["threads", "read", "one"], 0)["messages"][0]["text"],
        "résumé"
    );
}

#[test]
fn version_and_help_flags_work_cleanly() {
    let version = Command::new(env!("CARGO_BIN_EXE_codex-threads"))
        .arg("--version")
        .output()
        .unwrap();
    assert_eq!(version.status.code(), Some(0));
    assert!(version.stderr.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&version.stdout).trim(),
        format!("codex-threads {}", env!("CARGO_PKG_VERSION"))
    );

    let help = Command::new(env!("CARGO_BIN_EXE_codex-threads"))
        .arg("--help")
        .output()
        .unwrap();
    assert_eq!(help.status.code(), Some(0));
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("Inspect local source directories"));
    assert!(help_text.contains("Scan local archives"));
    assert!(help_text.contains("Search messages and inspect surrounding context"));
}

#[test]
fn plain_text_sync_prints_summary_and_read_does_not_create_index() {
    let home = tempdir().unwrap();
    let missing_read = cli(home.path(), &["threads", "read", "nonexistent"], 1);
    assert_eq!(missing_read["error"]["code"], "not_found");
    assert!(
        !home.path().join(".codex-threads/index.sqlite").exists(),
        "threads read created an empty index"
    );

    let missing_raw = cli(home.path(), &["raw", "session", "nonexistent"], 1);
    assert_eq!(missing_raw["error"]["code"], "not_found");
    assert!(
        !home.path().join(".codex-threads/index.sqlite").exists(),
        "raw session created an empty index"
    );

    let sync_out = Command::new(env!("CARGO_BIN_EXE_codex-threads"))
        .env("HOME", home.path())
        .env_remove("CODEX_HOME")
        .env_remove("CLAUDE_HOME")
        .arg("sync")
        .output()
        .unwrap();
    assert_eq!(sync_out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&sync_out.stdout);
    assert!(
        stdout.contains("synced 0 files"),
        "expected plain-text sync summary, got: {stdout:?}"
    );
}

#[test]
fn empty_and_wildcard_queries_behave_safely() {
    let home = indexed_home();
    let home = home.path();

    let empty_resolve = cli(home, &["threads", "resolve", ""], 0);
    assert_eq!(empty_resolve["resolved"], false);
    assert!(empty_resolve["resolved_thread_id"].is_null());
    assert_eq!(empty_resolve["matches"].as_array().unwrap().len(), 0);

    let blank_resolve = cli(home, &["threads", "resolve", "   "], 0);
    assert_eq!(blank_resolve["matches"].as_array().unwrap().len(), 0);

    let wildcard_resolve = cli(home, &["threads", "resolve", "%"], 0);
    assert_eq!(wildcard_resolve["matches"].as_array().unwrap().len(), 0);

    let empty_search = cli(home, &["messages", "search", ""], 0);
    assert_eq!(empty_search["count"], 0);
    assert_eq!(empty_search["hits"].as_array().unwrap().len(), 0);

    let empty_read = cli(home, &["threads", "read", ""], 1);
    assert_eq!(empty_read["error"]["code"], "not_found");
}

#[test]
fn messages_context_includes_messages_before_ordinal_two_and_accepts_bare_claude_id() {
    let home = tempdir().unwrap();
    let claude = home.path().join(CLAUDE);
    fs::create_dir_all(claude.parent().unwrap()).unwrap();
    fs::write(
        &claude,
        concat!(
            r#"{"type":"user","message":{"role":"user","content":"first turn"}}"#,
            "\n",
            r#"{"type":"assistant","message":{"id":"m1","role":"assistant","content":[{"type":"text","text":"second turn"}]}}"#,
            "\n",
            r#"{"type":"user","message":{"role":"user","content":"third turn"}}"#,
            "\n"
        ),
    )
    .unwrap();
    cli(home.path(), &["sync"], 0);

    // Default --before 3 exceeds ordinal 2; before must still include m1.
    let ctx = cli(home.path(), &["messages", "context", "example:m2"], 0);
    assert_eq!(ctx["anchor"]["message_id"], "claude:example:m2");
    assert_eq!(ctx["before"].as_array().unwrap().len(), 1);
    assert_eq!(ctx["before"][0]["message_id"], "claude:example:m1");
    assert_eq!(ctx["after"].as_array().unwrap().len(), 1);
    assert_eq!(ctx["after"][0]["message_id"], "claude:example:m3");
}

#[test]
fn search_returns_match_snippet_for_huge_messages_and_reports_corrupted_line_numbers() {
    let home = tempdir().unwrap();
    let codex = home.path().join(CODEX);
    fs::create_dir_all(codex.parent().unwrap()).unwrap();
    let padding = "filler ".repeat(4000);
    let huge_text = format!("{padding}needle_token_xyz in the middle {padding}");
    let line1 = r#"{"type":"session_meta","payload":{"id":"codexid"}}"#;
    let line2 = serde_json::json!({
        "type": "response_item",
        "payload": {
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": huge_text}]
        }
    });
    fs::write(&codex, format!("{line1}\n{line2}\n")).unwrap();
    cli(home.path(), &["sync"], 0);

    let search = cli(home.path(), &["messages", "search", "needle_token_xyz"], 0);
    assert_eq!(search["count"], 1);
    let snippet = search["hits"][0]["snippet"].as_str().unwrap();
    assert!(
        snippet.contains("needle_token_xyz"),
        "expected snippet to include match, got: {snippet}"
    );
    assert!(snippet.len() < 300, "snippet too long: {}", snippet.len());

    // Append a corrupted JSONL line and verify line number + intact previous index.
    fs::write(&codex, format!("{line1}\n{line2}\n{{\"broken\":\n")).unwrap();
    let err = cli(home.path(), &["sync"], 1);
    let msg = err["error"]["message"].as_str().unwrap();
    assert!(msg.contains("test.jsonl:3"), "expected line 3 in: {msg}");
    assert_eq!(hits(home.path(), "needle_token_xyz"), 1);
}

#[cfg(unix)]
#[test]
fn sync_follows_symlinks_and_avoids_symlink_cycles() {
    use std::os::unix::fs::symlink;

    let home = tempdir().unwrap();
    let external = tempdir().unwrap();

    let ext_codex_dir = external.path().join("ext_codex");
    fs::create_dir_all(&ext_codex_dir).unwrap();
    fs::write(
        ext_codex_dir.join("sym-thread.jsonl"),
        concat!(
            r#"{"type":"session_meta","payload":{"id":"sym-codex"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"emerald symlink"}]}}"#,
            "\n"
        ),
    )
    .unwrap();

    let sessions_root = home.path().join(".codex/sessions");
    fs::create_dir_all(&sessions_root).unwrap();
    symlink(&ext_codex_dir, sessions_root.join("linked")).unwrap();
    // Self-referential cycle and dangling symlink should not loop or fail sync.
    symlink(&sessions_root, sessions_root.join("loop")).unwrap();
    symlink(
        external.path().join("does-not-exist.jsonl"),
        sessions_root.join("dangling.jsonl"),
    )
    .unwrap();

    let ext_claude_dir = external.path().join("ext_claude");
    fs::create_dir_all(&ext_claude_dir).unwrap();
    fs::write(
        ext_claude_dir.join("sym-claude.jsonl"),
        r#"{"type":"user","message":{"role":"user","content":"sapphire symlink"}}"#,
    )
    .unwrap();
    let claude_projects = home.path().join(".claude/projects");
    fs::create_dir_all(&claude_projects).unwrap();
    symlink(&ext_claude_dir, claude_projects.join("linked-proj")).unwrap();

    let report = cli(home.path(), &["sync"], 0);
    assert_eq!(report["indexed_threads"], 2);
    assert_eq!(hits(home.path(), "emerald"), 1);
    assert_eq!(hits(home.path(), "sapphire"), 1);
}

#[cfg(unix)]
#[test]
fn raw_lookup_and_sync_skip_unresolvable_symlink_cycles() {
    use std::os::unix::fs::symlink;

    for links in [vec![("loop", "loop")], vec![("a", "b"), ("b", "a")]] {
        let home = tempdir().unwrap();
        let root = home.path().join(".codex/sessions");
        fs::create_dir_all(root.join("month")).unwrap();
        let target = root.join("month/demo.jsonl");
        fs::write(
            &target,
            r#"{"type":"session_meta","payload":{"id":"demo"}}"#,
        )
        .unwrap();
        for (name, dest) in links {
            symlink(dest, root.join(name)).unwrap();
        }
        let raw = cli(home.path(), &["raw", "session", "demo"], 0);
        assert_eq!(raw["path"], target.to_str().unwrap());
        assert_eq!(cli(home.path(), &["sync"], 0)["scanned_files"], 1);
    }
}

#[cfg(unix)]
#[test]
fn sync_counts_a_symlinked_archive_once() {
    let home = tempdir().unwrap();
    let target = home.path().join(CLAUDE);
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::write(
        &target,
        r#"{"type":"user","message":{"role":"user","content":"indigo"}}"#,
    )
    .unwrap();
    std::os::unix::fs::symlink(&target, target.with_file_name("alias.jsonl")).unwrap();
    let report = cli(home.path(), &["sync"], 0);
    assert_eq!(report["scanned_files"], 1, "alias scanned twice");
    assert_eq!(report["indexed_threads"], 1);
    assert_eq!(report["indexed_messages"], 1);
    let search = cli(home.path(), &["messages", "search", "indigo"], 0);
    assert_eq!(search["count"], 1);
    assert_eq!(search["hits"][0]["message"]["thread_id"], "claude:example");
}

fn check_search_snippet(query: &str, expected: &str) {
    let home = tempdir().unwrap();
    let path = home.path().join(CLAUDE);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let padding = "filler ".repeat(100);
    let text = format!("common opening {padding}common\n\tnarwhal {padding}résumé {padding}end");
    let line = serde_json::json!({"type":"user","message":{"role":"user","content":text}});
    fs::write(path, line.to_string()).unwrap();
    cli(home.path(), &["sync"], 0);
    let report = cli(home.path(), &["messages", "search", query], 0);
    assert_eq!(report["count"], 1);
    let hit = &report["hits"][0];
    assert_eq!(hit["message"]["text"], text);
    let snippet = hit["snippet"].as_str().unwrap();
    assert!(
        snippet.contains(expected),
        "missing {expected} in snippet: {snippet}"
    );
    let output = Command::new(env!("CARGO_BIN_EXE_codex-threads"))
        .env("HOME", home.path())
        .env_remove("CODEX_HOME")
        .env_remove("CLAUDE_HOME")
        .args(["--source", "claude", "messages", "search", query])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .trim_end()
            .ends_with(snippet)
    );
}

#[test]
fn search_shows_distinctive_terms_in_json_and_text() {
    check_search_snippet("common narwhal", "common narwhal");
}

#[test]
fn search_shows_diacritic_matches_in_json_and_text() {
    check_search_snippet("resume", "résumé");
}
