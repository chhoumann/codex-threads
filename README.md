# codex-threads

`codex-threads` builds a local searchable index of Codex session archives (`.jsonl` and zstd-compressed `.jsonl.zst`) under `~/.codex` and Claude Code project transcripts under `~/.claude`, then exposes thread, message, event, and raw-session commands that future agent threads can run from any repo.

## Install

### Homebrew (macOS and Linux)

```bash
brew install --cask chhoumann/tap/codex-threads
```

> Tagged `v*` releases automatically update `Casks/codex-threads.rb` in `chhoumann/homebrew-tap` when `HOMEBREW_TAP_GITHUB_TOKEN` is configured.

### GitHub Releases

Download the tarball for your platform from the [Releases](https://github.com/chhoumann/codex-threads/releases) page, verify it against `checksums.txt`, and place the binary on your `PATH`:

| Platform | Archive |
| --- | --- |
| macOS (Apple Silicon) | `codex-threads-aarch64-apple-darwin.tar.gz` |
| macOS (Intel) | `codex-threads-x86_64-apple-darwin.tar.gz` |
| Linux (`x86_64`) | `codex-threads-x86_64-unknown-linux-gnu.tar.gz` |
| Linux (`aarch64`) | `codex-threads-aarch64-unknown-linux-gnu.tar.gz` |

```bash
# Example for macOS Apple Silicon (replace target for Intel or Linux):
curl -fsSLO https://github.com/chhoumann/codex-threads/releases/latest/download/codex-threads-aarch64-apple-darwin.tar.gz
curl -fsSLO https://github.com/chhoumann/codex-threads/releases/latest/download/checksums.txt
grep codex-threads-aarch64-apple-darwin.tar.gz checksums.txt | shasum -a 256 -c -
tar -xzf codex-threads-aarch64-apple-darwin.tar.gz -C ~/.local/bin
```

On macOS, clear the quarantine attribute if downloaded via a browser:

```bash
xattr -dr com.apple.quarantine ~/.local/bin/codex-threads
```

### Cargo (from source)

```bash
cargo install --git https://github.com/chhoumann/codex-threads
```

Or from a local checkout (installs into `~/.local/bin`):

```bash
make install-local
```

## First run

```bash
codex-threads --json doctor
codex-threads --json sync
codex-threads --json --source claude sync
```

## Command surface

```bash
codex-threads --json doctor
codex-threads --json sync
codex-threads --json sync --rebuild
codex-threads --json --source codex sync
codex-threads --json --source claude sync
codex-threads --json threads list --limit 20
codex-threads --json --source claude threads list --limit 20
codex-threads --json threads resolve "tweet idea"
codex-threads --json threads read <thread-id>
codex-threads --json messages search "build a CLI" --limit 20
codex-threads --json messages context <message-id> --before 3 --after 3
codex-threads --json events read <thread-id> --limit 50
codex-threads --json raw session <thread-id>
```

## JSON policy

Under `--json`, the CLI writes JSON to stdout only. Command failures exit with status 1. Invalid arguments exit with status 2. Explicit `--help` and `--version` requests print text and exit with status 0.

- Success output is command-specific and stable for each command family.
- Error output uses:

```json
{
  "ok": false,
  "error": {
    "code": "index_missing",
    "message": "index not found at /Users/you/.codex-threads/index.sqlite; run `codex-threads sync` first"
  }
}
```

Examples:

```json
{
  "ok": true,
  "rebuild": false,
  "scanned_files": 42,
  "indexed_threads": 42,
  "indexed_messages": 318,
  "updated_threads": 42,
  "skipped_threads": 0,
  "removed_threads": 0,
  "last_sync": "1712799668",
  "index_path": "/Users/you/.codex-threads/index.sqlite",
  "warnings": [
    {
      "path": "/Users/you/.claude/projects/repo/session.jsonl",
      "lines": 1,
      "first_line": 619,
      "error": "expected `,` or `}` at line 1 column 1541"
    }
  ]
}
```

```json
{
  "query": "build a CLI",
  "count": 2,
  "hits": [
    {
      "message": {
        "message_id": "thread-id:m4",
        "thread_id": "thread-id",
        "ordinal": 4,
        "role": "user",
        "timestamp": "2026-04-11T00:00:00Z",
        "text": "Build a CLI...",
        "preview": "Build a CLI..."
      },
      "thread_title": "Create CLI",
      "thread_updated_at": "2026-04-11T00:00:00Z",
      "snippet": "Build a CLI..."
    }
  ]
}
```

## Notes

- This CLI is offline-only. It reads local session archives and does not require auth.
- By default, commands use `--source all`, which includes both Codex and Claude Code when those homes exist. Use `--source codex` or `--source claude` to narrow sync, list, resolve, read, search, context, events, and raw-session commands.
- The first open of an older index upgrades it in one transaction using the stored threads and messages. This can take extra time and disk space. Keep using the new binary once the index has upgraded.
- `sync --rebuild` re-reads every archive of the selected sources. Sync commits one thread at a time, so other `codex-threads` processes can read and sync the same index concurrently. If a directory or archive cannot be read, sync stops before removing any thread.
- Records that cannot be parsed, such as a torn line in a session that is still being written, are skipped. Sync reports them under `warnings` and indexes the rest of the archive. A Claude Code `sessions-index.json` that cannot be parsed is skipped the same way, and its sessions keep the titles stored in their transcripts.
- The default homes are `~/.codex` and `~/.claude`, or `CODEX_HOME` and `CLAUDE_HOME` when set. Override them with `--codex-home <PATH>` and `--claude-home <PATH>`. Every home shares the index. Sync only removes threads whose archives were under the homes it scanned, so syncing one home never drops threads from another.
- When a thread has several archives, such as a live and an archived copy or a plain and a compressed copy, sync indexes one: live before archived, plain before compressed.
- Claude Code thread IDs are indexed as `claude:<session-id>` to avoid collisions with Codex IDs. Commands that read or resolve threads also accept the bare Claude session UUID when `--source claude` or `--source all` is active.
- `threads read`, `events read` and `raw session` take a full thread ID or a prefix that matches only one thread. An ambiguous prefix fails with `ambiguous_thread_id`.
- `messages search` and the topic fallback of `threads resolve` treat the query as plain words. Every word must match, and a word with punctuation, such as `snake_case`, matches its parts in order. `threads resolve` matches title fragments case-insensitively, including non-ASCII letters.
- `threads resolve` sets `resolved` and `resolved_thread_id` only when exactly one thread matches, even if `--limit` hides the other matches.
- `threads read` returns a cleaned message view based on user and assistant messages.
- Claude Code cleaned reads skip tool calls, tool results, thinking blocks, slash-command scaffolding, local shell wrapper messages, hook/system records, and message-less probe sessions.
- `events read` and `raw session` expose the original JSONL records for deeper inspection.
