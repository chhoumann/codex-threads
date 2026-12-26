use std::fs;
use std::io::BufRead;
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
fn failed_sync_does_not_prune_indexed_threads() {
    let home = indexed_home();
    let home = home.path();
    fs::remove_file(home.join(CLAUDE)).unwrap();
    let broken = ".codex/sessions/month/broken.jsonl.zst";
    fs::write(home.join(broken), b"not zstd").unwrap();
    let error = cli(home, &["sync", "--rebuild"], 1);
    assert!(error["error"]["message"].as_str().unwrap().contains(broken));
    assert_eq!(hits(home, "indigo"), 1, "failed sync pruned a thread");
    assert_eq!(hits(home, "cobalt"), 1);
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

    let ctx = cli(home.path(), &["messages", "context", "example:m2"], 0);
    assert_eq!(ctx["anchor"]["message_id"], "claude:example:m2");
    assert_eq!(ctx["before"].as_array().unwrap().len(), 1);
    assert_eq!(ctx["before"][0]["message_id"], "claude:example:m1");
    assert_eq!(ctx["after"].as_array().unwrap().len(), 1);
    assert_eq!(ctx["after"][0]["message_id"], "claude:example:m3");
}

#[test]
fn search_returns_match_snippet_for_huge_messages_and_skips_corrupted_lines() {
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

    // A torn line is reported by line number and the rest of the archive still indexes.
    let line4 = r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"after the tear"}]}}"#;
    fs::write(
        &codex,
        format!("{line1}\n{line2}\n{{\"broken\":\n{line4}\n"),
    )
    .unwrap();
    let report = cli(home.path(), &["sync"], 0);
    let warning = &report["warnings"][0];
    assert!(warning["path"].as_str().unwrap().ends_with("test.jsonl"));
    assert_eq!(
        (&warning["first_line"], &warning["lines"]),
        (&3.into(), &1.into())
    );
    // The full inferred title contains the needle, so both messages match.
    assert_eq!(hits(home.path(), "needle_token_xyz"), 2);
    assert_eq!(hits(home.path(), "tear"), 1);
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
    let first_line = output.stdout.lines().next().unwrap().unwrap();
    assert!(first_line.ends_with(snippet), "{first_line}");
}

#[test]
fn search_shows_distinctive_terms_in_json_and_text() {
    check_search_snippet("common narwhal", "common narwhal");
}

#[test]
fn search_shows_diacritic_matches_in_json_and_text() {
    check_search_snippet("resume", "résumé");
}

/// Distinct threads with a message or title matching `query`.
fn threads_matching(home: &Path, query: &str) -> usize {
    let report = cli(home, &["messages", "search", query, "--limit", "100000"], 0);
    let mut ids = report["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|hit| hit["message"]["thread_id"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    ids.sort();
    ids.dedup();
    ids.len()
}

const ROLLOUT_ID: &str = "019e17c2-26fc-7991-b6f4-a74322c7d4e0";

fn rollout(id: &str, text: &str) -> String {
    let meta = serde_json::json!({"timestamp":"2026-05-11T15:57:40Z","type":"session_meta","payload":{"id":id,"cwd":"/repo","source":{"subagent":"review"}}});
    let message = |role: &str, kind: &str, text: &str| serde_json::json!({"timestamp":"2026-05-11T15:58:00Z","type":"response_item","payload":{"type":"message","role":role,"content":[{"type":kind,"text":text}]}});
    format!(
        "{meta}\n{}\n{}\n",
        message("user", "input_text", text),
        message("assistant", "output_text", "done")
    )
}

fn write_rollout(home: &Path, dir: &str, id: &str, extension: &str, text: &str) -> String {
    let dir = home.join(dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("rollout-2026-05-11T17-57-40-{id}.{extension}"));
    let contents = rollout(id, text);
    if extension.ends_with(".zst") {
        fs::write(&path, zstd::encode_all(contents.as_bytes(), 3).unwrap()).unwrap();
    } else {
        fs::write(&path, contents).unwrap();
    }
    path.to_str().unwrap().to_string()
}

#[test]
fn compressed_codex_rollouts_sync_search_list_and_read() {
    let home = tempdir().unwrap();
    let home = home.path();
    let path = write_rollout(
        home,
        ".codex/sessions/2026/05/11",
        ROLLOUT_ID,
        "jsonl.zst",
        "zircon",
    );

    // Unsynced archives are readable straight from disk.
    let read = cli(home, &["threads", "read", ROLLOUT_ID], 0);
    assert_eq!(read["messages"][0]["text"], "zircon");
    assert_eq!(read["thread"]["path"], path);

    let report = cli(home, &["sync"], 0);
    assert_eq!(report["indexed_threads"], 1);
    assert_eq!(report["indexed_messages"], 2);
    assert_eq!(report["warnings"], serde_json::json!([]));

    let list = cli(home, &["threads", "list"], 0);
    assert_eq!(list[0]["thread_id"], ROLLOUT_ID);
    assert_eq!(list[0]["cwd"], "/repo");
    let search = cli(home, &["messages", "search", "zircon"], 0);
    assert_eq!(
        search["hits"][0]["message"]["message_id"],
        format!("{ROLLOUT_ID}:m1")
    );
    let read = cli(home, &["threads", "read", ROLLOUT_ID], 0);
    assert_eq!(read["messages"][1]["text"], "done");
    let raw = cli(
        home,
        &["raw", "session", &ROLLOUT_ID[..8], "--limit", "1"],
        0,
    );
    assert_eq!(raw["path"], path);
    assert_eq!(raw["records"][0]["payload"]["content"][0]["text"], "done");
    let events = cli(home, &["events", "read", ROLLOUT_ID], 0);
    assert_eq!(events["count"], 3);
}

#[test]
fn duplicate_archives_of_one_thread_index_once_without_churn() {
    let home = tempdir().unwrap();
    let home = home.path();
    let live = write_rollout(
        home,
        ".codex/sessions/2026/05/11",
        ROLLOUT_ID,
        "jsonl",
        "plain",
    );
    write_rollout(
        home,
        ".codex/sessions/2026/05/11",
        ROLLOUT_ID,
        "jsonl.zst",
        "compressed",
    );
    write_rollout(
        home,
        ".codex/archived_sessions",
        ROLLOUT_ID,
        "jsonl",
        "archived",
    );

    let report = cli(home, &["sync"], 0);
    assert_eq!(
        (&report["scanned_files"], &report["indexed_threads"]),
        (&1.into(), &1.into())
    );
    let report = cli(home, &["sync"], 0);
    assert_eq!(
        report["updated_threads"], 0,
        "duplicates replaced each other"
    );
    assert_eq!(cli(home, &["threads", "list"], 0)[0]["path"], live);
    assert_eq!(threads_matching(home, "plain"), 1);
    assert_eq!(threads_matching(home, "compressed"), 0);

    // Once Codex compresses the live rollout, the compressed copy takes over.
    fs::remove_file(&live).unwrap();
    let report = cli(home, &["sync"], 0);
    assert_eq!(
        (&report["updated_threads"], &report["removed_threads"]),
        (&1.into(), &0.into())
    );
    assert_eq!(threads_matching(home, "compressed"), 1);
    assert_eq!(cli(home, &["raw", "session", ROLLOUT_ID], 0)["count"], 3);
}

#[test]
fn torn_lines_are_skipped_without_losing_sibling_transcripts() {
    let home = tempdir().unwrap();
    let home = home.path();
    let project = home.join(".claude/projects/project");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join("torn.jsonl"),
        concat!(
            r#"{"type":"user","message":{"role":"user","content":"before tear"}}"#,
            "\n",
            r#"{"type":"assistant","message":{"id":"m1","role":"assis"#,
            "\n",
            r#"{"type":"assistant","message":{"id":"m2","role":"assistant","content":[{"type":"text","text":"after tear"}]}}"#,
            "\n",
            r#"{"type":"user","message":{"role":"user","content":"torn tail"#,
        ),
    )
    .unwrap();
    fs::write(
        project.join("sibling.jsonl"),
        r#"{"type":"user","message":{"role":"user","content":"sibling transcript"}}"#,
    )
    .unwrap();
    let codex = write_rollout(
        home,
        ".codex/sessions/2026/05/11",
        ROLLOUT_ID,
        "jsonl.zst",
        "codex survivor",
    );
    let mut contents = rollout(ROLLOUT_ID, "codex survivor");
    contents.insert_str(contents.find('\n').unwrap() + 1, "{\"type\":\x01}\n");
    fs::write(&codex, zstd::encode_all(contents.as_bytes(), 3).unwrap()).unwrap();

    let report = cli(home, &["sync"], 0);
    assert_eq!(report["indexed_threads"], 3);
    let mut warnings = report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| {
            let path = w["path"].as_str().unwrap();
            (
                path[path.rfind('/').unwrap() + 1..].to_string(),
                w["lines"].as_u64().unwrap(),
                w["first_line"].as_u64().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    warnings.sort();
    assert_eq!(
        warnings,
        [
            (
                format!("rollout-2026-05-11T17-57-40-{ROLLOUT_ID}.jsonl.zst"),
                1,
                2
            ),
            ("torn.jsonl".to_string(), 2, 2),
        ]
    );
    for query in [
        "before tear",
        "after tear",
        "sibling transcript",
        "codex survivor",
    ] {
        assert_eq!(threads_matching(home, query), 1, "{query} was not indexed");
    }

    let text = Command::new(env!("CARGO_BIN_EXE_codex-threads"))
        .env("HOME", home)
        .env_remove("CODEX_HOME")
        .env_remove("CLAUDE_HOME")
        .args(["sync", "--rebuild"])
        .output()
        .unwrap();
    assert!(text.status.success());
    assert!(text.stderr.is_empty());
    let stdout = String::from_utf8(text.stdout).unwrap();
    assert!(
        stdout.contains("warning: skipped 2 unreadable line(s) in ")
            && stdout.contains("torn.jsonl (first at line 2: "),
        "{stdout}"
    );
}

#[test]
fn concurrent_syncs_and_reads_share_the_index() {
    let home = tempdir().unwrap();
    let home = home.path();
    let project = home.join(".claude/projects/project");
    fs::create_dir_all(&project).unwrap();
    let text = "concurrent ".repeat(500);
    for i in 0..40 {
        let line = serde_json::json!({"type":"user","message":{"role":"user","content":format!("{text} thread{i}")}});
        fs::write(
            project.join(format!("s{i}.jsonl")),
            format!("{line}\n").repeat(20),
        )
        .unwrap();
    }
    cli(home, &["sync"], 0);

    let spawn = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_codex-threads"))
            .env("HOME", home)
            .env_remove("CODEX_HOME")
            .env_remove("CLAUDE_HOME")
            .arg("--json")
            .args(args)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let children = (0..6)
        .map(|_| spawn(&["sync", "--rebuild"]))
        .chain((0..3).map(|_| spawn(&["messages", "search", "thread7"])))
        .collect::<Vec<_>>();
    for child in children {
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
    assert_eq!(threads_matching(home, "concurrent"), 40);
}

#[test]
fn thread_ids_match_exactly_or_by_unambiguous_prefix() {
    let home = tempdir().unwrap();
    let home = home.path();
    let ids = [
        "019e17c2-26fc-7991-b6f4-a74322c7d4e0",
        "019e17c2-9eea-7c90-900f-64be49852db6",
        "02aa0000-0000-0000-0000-000000000000",
    ];
    for (id, text) in ids.iter().zip(["alpha", "beta", "gamma"]) {
        write_rollout(home, ".codex/sessions/2026/05/11", id, "jsonl", text);
    }

    for synced in [false, true] {
        for command in [
            &["threads", "read"][..],
            &["raw", "session"],
            &["events", "read"],
        ] {
            let run = |query: &str, status| cli(home, &[command, &[query]].concat(), status);
            assert_eq!(
                run("7", 1)["error"]["code"],
                "not_found",
                "{command:?} synced={synced}"
            );
            assert_eq!(run("2db6", 1)["error"]["code"], "not_found");
            assert_eq!(run("019e17c2", 1)["error"]["code"], "ambiguous_thread_id");
            assert!(run(ids[0], 0).to_string().contains("alpha"));
            assert!(run("019e17c2-9", 0).to_string().contains("beta"));
            assert!(run("02", 0).to_string().contains("gamma"));
        }
        if !synced {
            cli(home, &["sync"], 0);
        }
    }

    let read = cli(home, &["threads", "read", "019e17c2-2"], 0);
    assert_eq!(read["thread"]["thread_id"], ids[0]);

    // Every title is "alpha", "beta" or "gamma"; "a" matches all three.
    let resolve = cli(home, &["threads", "resolve", "a", "--limit", "1"], 0);
    assert_eq!(resolve["matches"].as_array().unwrap().len(), 1);
    assert_eq!(resolve["resolved"], false, "--limit 1 hid other matches");
    assert!(resolve["resolved_thread_id"].is_null());
    let resolve = cli(home, &["threads", "resolve", "gamma", "--limit", "1"], 0);
    assert_eq!(resolve["resolved"], true);
    assert_eq!(resolve["resolved_thread_id"], ids[2]);
}

#[test]
fn syncing_custom_homes_keeps_threads_from_other_homes() {
    let home = indexed_home();
    let home = home.path();
    let other = tempdir().unwrap();
    let other = other.path();
    write_rollout(
        other,
        "codex/sessions/2026/05/11",
        ROLLOUT_ID,
        "jsonl.zst",
        "elsewhere",
    );
    let claude = other.join("claude/projects/project");
    fs::create_dir_all(&claude).unwrap();
    fs::write(
        claude.join("other.jsonl"),
        r#"{"type":"user","message":{"role":"user","content":"faraway"}}"#,
    )
    .unwrap();

    let codex_home = other.join("codex");
    let claude_home = other.join("claude");
    for args in [
        vec!["--codex-home", codex_home.to_str().unwrap(), "sync"],
        vec![
            "--claude-home",
            claude_home.to_str().unwrap(),
            "sync",
            "--rebuild",
        ],
        vec!["sync"],
        vec!["sync", "--rebuild"],
    ] {
        let report = cli(home, &args, 0);
        assert_eq!(report["removed_threads"], 0, "{args:?} pruned another home");
    }
    for query in ["cobalt", "indigo", "elsewhere", "faraway"] {
        assert_eq!(threads_matching(home, query), 1, "lost {query}");
    }

    // Threads still disappear when their own home loses them.
    fs::remove_file(claude.join("other.jsonl")).unwrap();
    let args = ["--claude-home", claude_home.to_str().unwrap(), "sync"];
    assert_eq!(cli(home, &args, 0)["removed_threads"], 1);
    assert_eq!(threads_matching(home, "faraway"), 0);
    assert_eq!(threads_matching(home, "indigo"), 1);
}

#[test]
fn thread_id_prefixes_consider_unsynced_archives() {
    let home = tempdir().unwrap();
    let home = home.path();
    let dir = ".codex/sessions/2026/05/11";
    write_rollout(
        home,
        dir,
        "019e17c2-26fc-7991-b6f4-a74322c7d4e0",
        "jsonl",
        "alpha",
    );
    let project = home.join(".claude/projects/project");
    fs::create_dir_all(&project).unwrap();
    let line =
        |text: &str| format!(r#"{{"type":"user","message":{{"role":"user","content":"{text}"}}}}"#);
    fs::write(project.join("example2.jsonl"), line("indexed")).unwrap();
    cli(home, &["sync"], 0);
    write_rollout(
        home,
        dir,
        "019e17c2-9eea-7c90-900f-64be49852db6",
        "jsonl",
        "beta",
    );
    fs::write(project.join("example.jsonl"), line("unsynced")).unwrap();

    let error = cli(home, &["threads", "read", "019e17c2"], 1);
    assert_eq!(
        error["error"]["code"], "ambiguous_thread_id",
        "an unsynced match was ignored"
    );
    let read = cli(home, &["threads", "read", "example"], 0);
    assert_eq!(
        read["thread"]["thread_id"], "claude:example",
        "an exact unsynced ID lost to a prefix"
    );
}

#[test]
fn sync_keeps_threads_indexed_after_its_scan() {
    let home = indexed_home();
    let home = home.path();
    let index = rusqlite::Connection::open(home.join(".codex-threads/index.sqlite")).unwrap();
    index.execute_batch("BEGIN IMMEDIATE").unwrap();
    let sync = Command::new(env!("CARGO_BIN_EXE_codex-threads"))
        .env("HOME", home)
        .env_remove("CODEX_HOME")
        .env_remove("CLAUDE_HOME")
        .args(["--json", "sync"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // The sync scans, then waits for the lock to record its result. Meanwhile another
    // process indexes an archive that appeared after the scan.
    std::thread::sleep(std::time::Duration::from_secs(1));
    let late = home.join(".claude/projects/project/late.jsonl");
    fs::write(
        &late,
        r#"{"type":"user","message":{"role":"user","content":"late"}}"#,
    )
    .unwrap();
    index
        .execute(
            "INSERT INTO threads (thread_id, provider, title, source_kind, path, message_count,
             user_message_count, assistant_message_count, file_size, file_mtime_secs)
             VALUES ('claude:late', 'claude', 'late', 'project', ?1, 0, 0, 0, 1, 1)",
            [late.to_str().unwrap()],
        )
        .unwrap();
    index.execute_batch("COMMIT").unwrap();

    let output = sync.wait_with_output().unwrap();
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        report["removed_threads"], 0,
        "sync pruned a thread it never saw"
    );
    let list = cli(home, &["threads", "list"], 0);
    assert!(list.to_string().contains("claude:late"));
}

#[test]
fn sync_drops_relative_paths_only_for_the_selected_source() {
    let home = indexed_home();
    let home = home.path();
    let index = rusqlite::Connection::open(home.join(".codex-threads/index.sqlite")).unwrap();
    index
        .execute_batch(
            "INSERT INTO threads (thread_id, provider, title, source_kind, path, message_count,
             user_message_count, assistant_message_count, file_size, file_mtime_secs)
             VALUES ('relative', 'codex', 'relative', 'live', 'home/sessions/gone.jsonl', 0, 0, 0, 1, 1),
                    ('claude:relative', 'claude', 'relative', 'project', 'home/projects/p/gone.jsonl', 0, 0, 0, 1, 1)",
        )
        .unwrap();
    let ids = || {
        let list = cli(home, &["threads", "list"], 0);
        let mut ids = list
            .as_array()
            .unwrap()
            .iter()
            .map(|thread| thread["thread_id"].as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        ids.sort();
        ids
    };
    let report = cli(home, &["--source", "claude", "sync"], 0);
    assert_eq!(
        report["removed_threads"], 1,
        "a Claude sync pruned Codex threads"
    );
    assert_eq!(ids(), ["claude:example", "codexid", "relative"]);
    assert_eq!(
        cli(home, &["--source", "codex", "sync"], 0)["removed_threads"],
        1
    );
    assert_eq!(ids(), ["claude:example", "codexid"]);
}

#[cfg(unix)]
#[test]
fn sync_keeps_threads_indexed_while_it_scans() {
    use std::os::unix::fs::OpenOptionsExt;

    let home = indexed_home();
    let home = home.path();
    // Sync reads the session index before walking the archives. A FIFO holds it there.
    let session_index = home.join(".codex/session_index.jsonl");
    let fifo = std::ffi::CString::new(session_index.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let sync = Command::new(env!("CARGO_BIN_EXE_codex-threads"))
        .env("HOME", home)
        .env_remove("CODEX_HOME")
        .env_remove("CLAUDE_HOME")
        .args(["--json", "sync"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // A non-blocking open for writing succeeds once the sync has opened the FIFO to read.
    let started = std::time::Instant::now();
    let mut writer = loop {
        match fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&session_index)
        {
            Ok(writer) => break writer,
            Err(_) if started.elapsed() < std::time::Duration::from_secs(30) => {
                std::thread::sleep(std::time::Duration::from_millis(10))
            }
            Err(error) => panic!("sync never read the session index: {error}"),
        }
    };
    // Another process indexes a thread whose archive this scan will not see.
    let late = home.join(".codex/sessions/month/late.jsonl");
    rusqlite::Connection::open(home.join(".codex-threads/index.sqlite"))
        .unwrap()
        .execute(
            "INSERT INTO threads (thread_id, provider, title, source_kind, path, message_count,
             user_message_count, assistant_message_count, file_size, file_mtime_secs)
             VALUES ('late', 'codex', 'late', 'live', ?1, 0, 0, 0, 1, 1)",
            [late.to_str().unwrap()],
        )
        .unwrap();
    std::io::Write::write_all(
        &mut writer,
        b"{\"id\":\"codexid\",\"thread_name\":\"Cobalt\"}\n",
    )
    .unwrap();
    drop(writer);

    let output = sync.wait_with_output().unwrap();
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        report["removed_threads"], 0,
        "sync pruned a thread indexed during its scan"
    );
    assert!(
        cli(home, &["threads", "list"], 0)
            .to_string()
            .contains("\"late\"")
    );
}

#[test]
fn failed_first_sync_creates_no_index() {
    let home = tempdir().unwrap();
    let home = home.path();
    fs::create_dir(home.join(".claude")).unwrap();
    fs::write(home.join(".claude/projects"), "").unwrap();
    cli(home, &["sync"], 1);
    assert!(
        !home.join(".codex-threads/index.sqlite").exists(),
        "a failed sync created an empty index"
    );
    assert_eq!(
        cli(home, &["threads", "list"], 1)["error"]["code"],
        "index_missing"
    );
}

#[cfg(unix)]
#[test]
fn sync_scans_while_another_process_upgrades_the_index() {
    use std::os::unix::fs::OpenOptionsExt;

    let home = indexed_home();
    let home = home.path();
    let db = home.join(".codex-threads/index.sqlite");
    fs::remove_file(&db).unwrap();
    // An index that still needs its schema, locked by a long upgrade.
    let upgrade = rusqlite::Connection::open(&db).unwrap();
    upgrade
        .execute_batch("PRAGMA journal_mode = WAL; BEGIN IMMEDIATE; CREATE TABLE pending (x);")
        .unwrap();

    let session_index = home.join(".codex/session_index.jsonl");
    let fifo = std::ffi::CString::new(session_index.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let sync = Command::new(env!("CARGO_BIN_EXE_codex-threads"))
        .env("HOME", home)
        .env_remove("CODEX_HOME")
        .env_remove("CLAUDE_HOME")
        .args(["--json", "sync"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Keep the lock past the former five-second timeout while the sync is still reading archives.
    std::thread::sleep(std::time::Duration::from_secs(6));
    upgrade.execute_batch("ROLLBACK").unwrap();
    let mut writer = fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&session_index)
        .expect("sync stopped before reading the session index");
    std::io::Write::write_all(&mut writer, b"\n").unwrap();
    drop(writer);

    let output = sync.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(hits(home, "cobalt"), 1);
}

#[test]
fn first_sync_of_a_legacy_index_prunes_deleted_archives() {
    let home = tempdir().unwrap();
    let home = home.path();
    let dir = home.join(".codex-threads");
    fs::create_dir(&dir).unwrap();
    let gone = home.join(".codex/sessions/gone.jsonl");
    // The oldest schema, before threads had a provider column.
    rusqlite::Connection::open(dir.join("index.sqlite"))
        .unwrap()
        .execute_batch(&format!(
            "CREATE TABLE threads (
                thread_id TEXT PRIMARY KEY, title TEXT NOT NULL, updated_at TEXT,
                source_kind TEXT NOT NULL, path TEXT NOT NULL UNIQUE, cwd TEXT,
                session_timestamp TEXT, originator TEXT, source TEXT, cli_version TEXT,
                message_count INTEGER NOT NULL, user_message_count INTEGER NOT NULL,
                assistant_message_count INTEGER NOT NULL, file_size INTEGER NOT NULL,
                file_mtime_secs INTEGER NOT NULL
             );
             INSERT INTO threads VALUES
                ('gone', 'Gone', NULL, 'live', '{}', NULL, NULL, NULL, NULL, NULL, 0, 0, 0, 1, 1);",
            gone.display()
        ))
        .unwrap();
    assert_eq!(cli(home, &["sync"], 0)["removed_threads"], 1);
    assert_eq!(cli(home, &["threads", "list"], 0), serde_json::json!([]));
}

#[cfg(unix)]
#[test]
fn closing_the_reader_early_ends_output_without_a_panic() {
    use std::os::unix::process::ExitStatusExt;
    use std::process::Stdio;

    let home = tempdir().unwrap();
    // Far more than a pipe buffer, so the CLI is still writing when the reader leaves.
    let text = "word ".repeat(200_000);
    write_rollout(home.path(), ".codex/sessions/m", ROLLOUT_ID, "jsonl", &text);
    cli(home.path(), &["sync"], 0);
    for json in [false, true] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_codex-threads"))
            .env("HOME", home.path())
            .env_remove("CODEX_HOME")
            .env_remove("CLAUDE_HOME")
            .args(json.then_some("--json"))
            .args(["threads", "read", ROLLOUT_ID])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        drop(child.stdout.take());
        let output = child.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stderr.contains("panicked"),
            "a closed stdout made the CLI panic (json: {json}): {stderr}"
        );
        assert_eq!(
            output.status.signal(),
            Some(libc::SIGPIPE),
            "a closed stdout did not end the CLI like other Unix tools (json: {json}): {output:?}"
        );
    }
}

#[test]
fn resolve_matches_non_ascii_title_fragments_in_any_case() {
    let home = tempdir().unwrap();
    let home = home.path();
    write_rollout(
        home,
        ".codex/sessions/m",
        ROLLOUT_ID,
        "jsonl",
        "Émile Ångström notes",
    );
    cli(home, &["sync"], 0);
    for query in ["Émile Å", "émile å", "ÉMILE ÅNG", "ile Ång"] {
        let report = cli(home, &["threads", "resolve", query], 0);
        assert_eq!(
            report["resolved_thread_id"], ROLLOUT_ID,
            "resolve missed a non-ASCII title fragment {query:?}: {report}"
        );
    }
}

#[test]
fn search_matches_decomposed_unicode_like_the_index_tokenizes_it() {
    let home = tempdir().unwrap();
    let home = home.path();
    // Vietnamese typed with combining tone marks (NFD), as some keyboards and macOS produce.
    let decomposed = "Tie\u{302}\u{301}ng Vie\u{323}\u{302}t";
    write_rollout(home, ".codex/sessions/m", ROLLOUT_ID, "jsonl", decomposed);
    cli(home, &["sync"], 0);
    for query in [decomposed, "tieng viet", "TIE\u{302}\u{301}NG"] {
        let report = cli(home, &["messages", "search", query], 0);
        assert_eq!(
            report["hits"][0]["message"]["text"], decomposed,
            "search split {query:?} differently from the index: {report}"
        );
    }
}

#[test]
fn search_treats_fts_syntax_in_queries_as_plain_text() {
    let home = indexed_home();
    let home = home.path();
    for query in [
        "cobalt*",
        "^cobalt",
        "\"cobalt\"",
        "(cobalt)",
        "\"cobalt",
        "cobalt\"",
        "cobalt -",
        "cobalt ---",
    ] {
        assert_eq!(hits(home, query), 1, "query {query:?} was not plain text");
    }
    // Operators are words that must appear, and a raw `AND` at the end is an FTS5 syntax error.
    for query in [
        "cobalt OR indigo",
        "NEAR(cobalt indigo)",
        "title:cobalt",
        "cobalt AND",
    ] {
        assert_eq!(hits(home, query), 0, "query {query:?} ran as FTS syntax");
    }
    assert_eq!(hits(home, "🚀 --- ✨"), 0);
}

#[test]
fn corrupt_claude_sessions_index_is_a_warning_not_a_failed_sync() {
    let home = indexed_home();
    let home = home.path();
    let index = home.join(".claude/projects/project/sessions-index.json");
    fs::write(
        &index,
        "{\"entries\":[{\"sessionId\":\"example\",\"summary\":\"t",
    )
    .unwrap();
    let report = cli(home, &["sync", "--rebuild"], 0);
    assert_eq!(report["indexed_threads"], 2, "{report}");
    let warning = &report["warnings"][0];
    assert_eq!(warning["path"], index.to_str().unwrap(), "{report}");
    assert_eq!(hits(home, "indigo"), 1);
    let read = cli(home, &["threads", "read", "claude:example"], 0);
    assert_eq!(read["messages"][0]["text"], "indigo");
}

#[test]
fn unusual_claude_session_file_names_round_trip() {
    let home = tempdir().unwrap();
    let home = home.path();
    let name = "ünï cødé 'quote' № 🚀";
    let dir = home.join(".claude/projects/project");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join(format!("{name}.jsonl")),
        r#"{"type":"user","message":{"role":"user","content":"saffron"}}"#,
    )
    .unwrap();
    cli(home, &["sync"], 0);
    let id = format!("claude:{name}");
    for query in [name, id.as_str()] {
        let read = cli(home, &["threads", "read", query], 0);
        assert_eq!(read["thread"]["thread_id"], id.as_str());
        let raw = cli(home, &["raw", "session", query], 0);
        assert_eq!(raw["count"], 1);
    }
    let context = cli(home, &["messages", "context", &format!("{name}:m1")], 0);
    assert_eq!(context["anchor"]["text"], "saffron");
}

#[test]
fn extreme_limits_and_context_windows_are_clamped() {
    let home = indexed_home();
    let home = home.path();
    let max = u64::MAX.to_string();
    let list = cli(home, &["threads", "list", "--limit", &max], 0);
    assert_eq!(list.as_array().unwrap().len(), 2);
    let search = cli(home, &["messages", "search", "cobalt", "--limit", &max], 0);
    assert_eq!(search["count"], 1);
    let context = cli(
        home,
        &[
            "messages",
            "context",
            "codexid:m1",
            "--before",
            &max,
            "--after",
            &max,
        ],
        0,
    );
    assert_eq!(context["anchor"]["text"], "cobalt");
    let events = cli(home, &["events", "read", "codexid", "--limit", &max], 0);
    assert_eq!(events["count"], 2);
    let error = cli(home, &["threads", "list", "--limit", "-1"], 2);
    assert_eq!(error["error"]["code"], "invalid_arguments");
}

#[test]
fn reading_one_thread_returns_all_of_it_by_default() {
    let home = tempdir().unwrap();
    let home = home.path();
    let dir = home.join(".codex/sessions");
    fs::create_dir_all(&dir).unwrap();
    let message = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"shared"}]}}"#;
    for i in 0..2 {
        let meta = serde_json::json!({"type":"session_meta","payload":{"id":format!("thread{i}")}});
        let count = if i == 0 { 51 } else { 1 };
        fs::write(
            dir.join(format!("{i}.jsonl")),
            format!("{meta}\n{}", format!("{message}\n").repeat(count)),
        )
        .unwrap();
    }
    cli(home, &["sync"], 0);
    for (flags, events) in [(&[][..], 52), (&["--limit", "2"][..], 2)] {
        let args = [&["events", "read", "thread0"][..], flags].concat();
        assert_eq!(cli(home, &args, 0)["count"], events);
    }
    for (flags, before, after) in [
        (&[][..], 25, 25),
        (&["--before", "0"][..], 0, 25),
        (&["--after", "2"][..], 25, 2),
    ] {
        let ctx = cli(
            home,
            &[&["messages", "context", "thread0:m26"][..], flags].concat(),
            0,
        );
        assert_eq!(ctx["before"].as_array().unwrap().len(), before);
        assert_eq!(ctx["after"].as_array().unwrap().len(), after);
    }
}

#[test]
fn inferred_titles_and_previews_keep_the_entire_first_line() {
    let home = indexed_home();
    let home = home.path();
    let title = format!("{} tail", "界".repeat(180));
    for (file, word, id) in [
        (CODEX, "cobalt", "codexid"),
        (CLAUDE, "indigo", "claude:example"),
    ] {
        let path = home.join(file);
        fs::write(
            &path,
            fs::read_to_string(&path).unwrap().replace(word, &title),
        )
        .unwrap();
        cli(home, &["sync"], 0);
        let report = cli(home, &["threads", "read", id], 0);
        assert_eq!(report["thread"]["title"], title);
        assert_eq!(report["messages"][0]["preview"], title);
    }
}

#[test]
fn sync_waits_for_a_writer_beyond_five_seconds() {
    let home = indexed_home();
    let db = rusqlite::Connection::open(home.path().join(".codex-threads/index.sqlite")).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    let sync = Command::new(env!("CARGO_BIN_EXE_codex-threads"))
        .env("HOME", home.path())
        .env_remove("CODEX_HOME")
        .env_remove("CLAUDE_HOME")
        .args(["--json", "sync", "--rebuild"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_secs(6));
    db.execute_batch("ROLLBACK").unwrap();
    let output = sync.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

/// Indexes one Claude session per entry of `sessions`, each a list of message texts.
fn claude_home(sessions: &[&[&str]]) -> TempDir {
    let home = tempdir().unwrap();
    let dir = home.path().join(".claude/projects/project");
    fs::create_dir_all(&dir).unwrap();
    for (n, texts) in sessions.iter().enumerate() {
        let lines = texts.iter().map(|text| {
            serde_json::json!({"type":"user","message":{"role":"user","content":text}}).to_string()
                + "\n"
        });
        fs::write(dir.join(format!("s{n}.jsonl")), lines.collect::<String>()).unwrap();
    }
    cli(home.path(), &["sync"], 0);
    home
}

/// Runs a command without parsing it and returns its stdout and stderr.
fn output(home: &Path, args: &[&str]) -> (String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_codex-threads"))
        .env("HOME", home)
        .env_remove("CODEX_HOME")
        .env_remove("CLAUDE_HOME")
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    (
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

fn search_text(home: &Path, args: &[&str]) -> (String, String) {
    output(home, &[&["messages", "search"], args].concat())
}

#[test]
fn search_shows_twenty_hits_and_counts_the_rest() {
    for (total, flags, count, more) in [
        (21, &[][..], 20, 1),
        (20, &[], 20, 0),
        (0, &[], 0, 0),
        (50, &[], 20, 30),
        (50, &["--limit", "5"], 5, 45),
        (50, &["--limit", "0"], 0, 50),
        (50, &["--limit", "49"], 49, 1),
        (50, &["--limit", "50"], 50, 0),
        (50, &["--limit", "60"], 50, 0),
        (50, &["--all"], 50, 0),
    ] {
        let mut texts = vec!["unrelated"];
        texts.resize(total + 1, "a needle here");
        let home = claude_home(&[&texts]);
        let args = [&["needle"][..], flags].concat();
        let case = format!("{total} hits with {flags:?}");

        let report = cli(
            home.path(),
            &[&["messages", "search"], &args[..]].concat(),
            0,
        );
        assert_eq!(report["count"], count, "count for {case}");
        assert_eq!(report["hits"].as_array().unwrap().len(), count, "{case}");
        assert_eq!(report["more_hits"], more, "more_hits for {case}");
        let hint = report["hint"].as_str();
        assert_eq!(hint.is_some(), more > 0, "{case}: {hint:?}");

        let (text, notice) = search_text(home.path(), &args);
        if total == 0 {
            assert!(text.starts_with("No messages matched"), "{case}: {text}");
        } else {
            // Scripts count and split these lines, so nothing else may be on stdout.
            assert_eq!(text.lines().count(), count, "stdout lines for {case}");
            assert!(text.lines().all(|line| line.contains("[user]")), "{text}");
        }
        assert_eq!(notice.trim_end(), hint.unwrap_or_default(), "{case}");
        if let Some(hint) = hint {
            assert!(hint.contains(&format!("{more} more hit")), "{case}: {hint}");
            let options = ["Add words", "--limit", "--all"].map(|option| hint.find(option));
            assert!(options[0].is_some(), "no advice to narrow: {hint}");
            assert!(options.is_sorted(), "largest output offered first: {hint}");
            assert!(!hint.contains('\n') && hint.len() <= 100, "{hint}");
        }
    }
}

#[test]
fn search_counts_only_the_selected_source() {
    let home = indexed_home();
    let home = home.path();
    let path = home.join(CLAUDE);
    let line = fs::read_to_string(&path).unwrap();
    fs::write(
        &path,
        format!("{}\n", line.replace("indigo", "cobalt")).repeat(3),
    )
    .unwrap();
    cli(home, &["sync"], 0);
    let more = |source| {
        let args = [
            "--source", source, "messages", "search", "cobalt", "--limit", "1",
        ];
        cli(home, &args, 0)["more_hits"].clone()
    };
    assert_eq!(
        (more("all"), more("claude"), more("codex")),
        (3.into(), 2.into(), 0.into())
    );
}

#[test]
fn search_excerpts_keep_the_match_and_say_when_they_are_shortened() {
    let padding = "filler ".repeat(10_000);
    let cjk = "界".repeat(1000);
    // Three characters per letter, so neither end of the excerpt falls between letters.
    let marks = "e\u{323}\u{301}".repeat(1000);
    let token = "x".repeat(400);
    for (text, query, expected, shortened) in [
        (
            &*format!("start\n{padding}late needle"),
            "needle",
            "late needle",
            true,
        ),
        ("short\n\ttext needle", "needle", "short text needle", false),
        (
            &*format!("start\n{padding}re\u{301}sume\u{301} {padding}"),
            "r\u{e9}sum\u{e9}",
            "re\u{301}sume\u{301}",
            true,
        ),
        (
            &*format!("start\n{padding}r\u{e9}sum\u{e9} {padding}"),
            "re\u{301}sume\u{301}",
            "r\u{e9}sum\u{e9}",
            true,
        ),
        (
            &*format!("start\n{cjk} needle {cjk}"),
            "needle",
            "界界界 needle 界界界",
            true,
        ),
        (
            &*format!("start\n{marks} needle {marks}"),
            "needle",
            "e\u{323}\u{301} needle e\u{323}\u{301}",
            true,
        ),
        (
            &*format!("start\n{padding}{token} {padding}"),
            &token,
            &token[..160],
            true,
        ),
        // Far apart, the rarer word says more about the hit.
        (
            &*format!("opening opening {padding}cat {padding}"),
            "opening cat",
            "cat",
            true,
        ),
        // Equally rare, the longer word is the more specific one.
        (
            &*format!("the {padding}narwhal {padding}"),
            "the narwhal",
            "narwhal",
            true,
        ),
        // A match that fills the excerpt must not hide the other word.
        (
            &*format!("{}needle", "0.0 ".repeat(20_000)),
            "0.0 needle",
            "0.0 0.0 needle",
            true,
        ),
        (
            &*format!("foo{}bar needle", "=".repeat(500)),
            "foo.bar needle",
            "==bar needle",
            true,
        ),
        // Little room is left beside the match, and still no word is cut in half.
        (
            &*format!("{padding}alpha {}omega tail {padding}", "mid ".repeat(36)),
            "alpha omega",
            "mid omega…",
            true,
        ),
        // The excerpt shows as many of the search words as it can.
        (
            &*format!("alpha {padding}beta {padding}alpha the beta"),
            "beta alpha",
            "alpha the beta",
            true,
        ),
        (
            &*format!("snake {padding}snake_case {padding}snake"),
            "snake snake_case",
            "snake_case",
            true,
        ),
    ] {
        let home = claude_home(&[&[text]]);
        let report = cli(home.path(), &["messages", "search", query], 0);
        assert_eq!(report["count"], 1, "{expected}");
        let hit = &report["hits"][0];
        let snippet = hit["snippet"].as_str().unwrap();
        assert!(snippet.contains(expected), "no {expected} in: {snippet}");
        // 160, an ellipsis at each end, and the rest of a letter at each end.
        let length = snippet.chars().count();
        assert!(length <= 166, "{length} characters: {snippet}");
        assert_eq!(hit["snippet_truncated"], shortened, "{snippet}");
        assert_eq!(snippet.contains('…'), shortened, "{snippet}");
        assert_eq!(report["hint"].is_string(), shortened, "{snippet}");
        let split = ["…\u{323}", "…\u{301}", "e…", "\u{323}…"];
        let split = split.iter().any(|part| snippet.contains(part));
        assert!(!split, "cut inside a letter: {snippet}");
        assert_eq!(
            hit["message"]["text"],
            text.trim(),
            "message.text is always complete"
        );

        let (output, notice) = search_text(home.path(), &[query]);
        assert!(output.trim_end().ends_with(snippet), "{output}");
        assert_eq!(notice.contains("--all"), shortened, "{notice}");

        let full = cli(home.path(), &["messages", "search", query, "--all"], 0);
        assert_eq!(
            full["hits"][0]["snippet"],
            text.trim(),
            "--all shortened a message"
        );
        assert_eq!(full["hits"][0]["snippet_truncated"], false);
        assert_eq!(full["hint"], Value::Null);
    }
}

#[test]
fn search_excerpts_stay_short_when_the_match_is_long() {
    // FTS5 reports overlapping matches as one, and a phrase match spans any separators.
    let separated = format!("foo{}bar", "=".repeat(100_000));
    for (text, query) in [
        (&*"0.0 ".repeat(20_000), "0.0"),
        (&*"ha-".repeat(20_000), "ha-ha"),
        (&*separated, "foo.bar"),
    ] {
        let home = claude_home(&[&[text]]);
        let report = cli(home.path(), &["messages", "search", query], 0);
        let hit = &report["hits"][0];
        for field in ["snippet", "thread_title"] {
            let shown = hit[field].as_str().unwrap();
            let length = shown.chars().count();
            assert!(length <= 162, "{field} for {query}: {length} characters");
            assert!(shown.starts_with(&text[..100]), "{field}: {shown}");
            assert_eq!(hit[format!("{field}_truncated")], true, "{field}");
        }
    }
}

#[test]
fn search_reports_an_excerpt_as_shortened_only_if_text_is_missing() {
    // One character over the width, but the last one is an accent that has to stay.
    let text = format!("needle {}\u{301}", "a".repeat(153));
    let home = claude_home(&[&[&text]]);
    let report = cli(home.path(), &["messages", "search", "needle"], 0);
    let hit = &report["hits"][0];
    assert_eq!(hit["snippet"], text);
    assert_eq!(hit["snippet_truncated"], false, "nothing was left out");
    assert_eq!(hit["thread_title_truncated"], false, "nothing was left out");
    assert_eq!(report["hint"], Value::Null);
}

#[test]
fn search_shortens_long_titles_around_a_match() {
    let title = format!("{}needle {}", "word ".repeat(1000), "word ".repeat(1000));
    let title = title.trim();
    let home = claude_home(&[&[title, "reply"]]);
    let report = cli(home.path(), &["messages", "search", "needle"], 0);
    assert_eq!(report["count"], 2);
    let reply = &report["hits"][1];
    let shown = reply["thread_title"].as_str().unwrap();
    assert!(shown.contains("needle") && shown.len() < 200, "{shown}");
    assert_eq!(reply["snippet"], "reply");
    assert_eq!(reply["snippet_truncated"], false);
    assert_eq!(reply["thread_title_truncated"], true);

    let full = cli(home.path(), &["messages", "search", "needle", "--all"], 0);
    assert_eq!(full["hits"][1]["thread_title"], title);
    assert_eq!(full["hits"][1]["thread_title_truncated"], false);
}

#[test]
fn search_rejects_all_together_with_a_limit() {
    let home = indexed_home();
    let error = cli(
        home.path(),
        &["messages", "search", "cobalt", "--all", "--limit", "5"],
        2,
    );
    let message = error["error"]["message"].as_str().unwrap();
    assert!(message.contains("cannot be used with"), "{message}");
}

#[test]
fn thread_commands_limit_by_default_and_count_the_rest() {
    let list = &["threads", "list"][..];
    let by_title = &["threads", "resolve", "Shared topic"][..];
    let by_words = &["threads", "resolve", "reply common"][..];
    // The total, the flags, and how many threads each command shows of it.
    for (total, flags, listed, matched) in [
        (21, &[][..], 20, 10),
        (0, &[], 0, 0),
        (1, &[], 1, 1),
        (10, &[], 10, 10),
        (11, &[], 11, 10),
        (20, &[], 20, 10),
        (21, &["--limit", "0"], 0, 0),
        (21, &["--limit", "5"], 5, 5),
        (21, &["--limit", "21"], 21, 21),
        (21, &["--limit", "50"], 21, 21),
        (21, &["--all"], 21, 21),
    ] {
        let titles = (0..total).map(|n| format!("Shared topic {n}"));
        let texts = titles.collect::<Vec<_>>();
        let messages = texts.iter().map(|title| [title, "a common reply"]);
        let sessions = messages.collect::<Vec<_>>();
        let sessions = sessions.iter().map(|session| &session[..]);
        let home = claude_home(&sessions.collect::<Vec<_>>());

        for (command, shown) in [(list, listed), (by_title, matched), (by_words, matched)] {
            let more = total - shown;
            let args = [command, flags].concat();
            let case = format!("{args:?} with {total} threads");
            let (text, notice) = output(home.path(), &args);
            if total == 0 {
                assert_eq!(text.lines().count(), 1, "{case}: {text}");
                assert!(text.starts_with("No "), "{case}: {text}");
            } else {
                // Scripts count and split these lines, so nothing else may be on stdout.
                assert_eq!(text.lines().count(), shown, "stdout lines for {case}");
                assert!(text.lines().all(|line| line.starts_with("claude:s")));
            }
            assert_eq!(notice.lines().count(), usize::from(more > 0), "{case}");

            let (json, json_notice) = output(home.path(), &[&["--json"], &args[..]].concat());
            let report = serde_json::from_str::<Value>(&json).unwrap();
            let hint = if command == list {
                // v0.2.0 printed a bare array, so what it leaves out is reported on stderr.
                assert_eq!(report.as_array().unwrap().len(), shown, "{case}");
                let left_out = serde_json::from_str::<Value>(&json_notice).unwrap_or_default();
                assert_eq!(left_out["more_threads"].as_u64().unwrap_or(0), more as u64);
                assert_eq!(json_notice.lines().count(), notice.lines().count());
                left_out["hint"].clone()
            } else {
                assert_eq!(report["matches"].as_array().unwrap().len(), shown, "{case}");
                assert_eq!(report["more_matches"], more, "{case}");
                assert_eq!(report["resolved"], total == 1, "{case}");
                assert_eq!(report["resolved_thread_id"].is_string(), total == 1);
                assert_eq!(json_notice, "", "{case}");
                report["hint"].clone()
            };
            assert_eq!(
                hint.as_str().unwrap_or_default(),
                notice.trim_end(),
                "{case}"
            );
            if more > 0 {
                assert!(notice.starts_with(&format!("{more} more ")), "{notice}");
                assert!(notice.contains("--limit") && notice.contains("--all"));
            }
        }
    }
}

#[test]
fn thread_commands_count_only_the_selected_source() {
    let home = claude_home(&[&["shared"], &["shared"], &["shared"]]);
    let home = home.path();
    write_rollout(home, ".codex/sessions/m", ROLLOUT_ID, "jsonl", "shared");
    cli(home, &["sync"], 0);
    for (source, more) in [("all", 3), ("claude", 2), ("codex", 0)] {
        for command in [&["list"][..], &["resolve", "shared"]] {
            let args = [&["--source", source, "threads"], command, &["--limit", "1"]].concat();
            let (_, notice) = output(home, &args);
            let expected = (more > 0).then(|| format!("{more} more "));
            assert!(
                notice.starts_with(&expected.unwrap_or_default()),
                "{args:?}: {notice}"
            );
            assert_eq!(notice.is_empty(), more == 0, "{args:?}: {notice}");
        }
    }
}

#[test]
fn a_unique_thread_resolves_whatever_the_limit() {
    let home = claude_home(&[&["cobalt one"], &["cobalt two"]]);
    for (query, limit, shown, more) in [
        ("cobalt", "1", 1, 1),
        ("cobalt", "0", 0, 2),
        ("two", "1", 1, 0),
        ("two", "0", 1, 0),
        ("claude:s0", "0", 1, 0),
    ] {
        let args = ["threads", "resolve", query, "--limit", limit];
        let report = cli(home.path(), &args, 0);
        assert_eq!(
            report["matches"].as_array().unwrap().len(),
            shown,
            "{args:?}"
        );
        assert_eq!(report["more_matches"], more, "{args:?}");
        assert_eq!(report["resolved"], more == 0, "{args:?}");
        assert_eq!(
            report["resolved_thread_id"].is_string(),
            more == 0,
            "{args:?}"
        );
    }
}

#[test]
fn thread_commands_reject_all_together_with_a_limit() {
    let home = indexed_home();
    for command in [&["threads", "list"][..], &["threads", "resolve", "cobalt"]] {
        let args = [command, &["--all", "--limit", "5"]].concat();
        let error = cli(home.path(), &args, 2);
        let message = error["error"]["message"].as_str().unwrap();
        assert!(message.contains("cannot be used with"), "{message}");
    }
}
