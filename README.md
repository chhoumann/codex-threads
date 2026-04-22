# codex-threads

`codex-threads` builds a local searchable index of Codex session archives under `~/.codex`, then exposes thread, message, event, and raw-session commands that future Codex threads can run from any repo.

## Install

```bash
make install-local
```

That installs `codex-threads` into `~/.local/bin`.

## First run

```bash
codex-threads --json doctor
codex-threads --json sync
```

## Command surface

```bash
codex-threads --json doctor
codex-threads --json sync
codex-threads --json sync --rebuild
codex-threads --json threads list --limit 20
codex-threads --json threads resolve "tweet idea"
codex-threads --json threads read <thread-id>
codex-threads --json messages search "build a CLI" --limit 20
codex-threads --json messages context <message-id> --before 3 --after 3
codex-threads --json events read <thread-id> --limit 50
codex-threads --json raw session <thread-id>
```

## JSON policy

Under `--json`, the CLI writes JSON to stdout only.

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
  "index_path": "/Users/you/.codex-threads/index.sqlite"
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
      "thread_updated_at": "2026-04-11T00:00:00Z"
    }
  ]
}
```

## Notes

- This CLI is offline-only. It reads local session archives and does not require auth.
- `threads read` returns a cleaned message view based on user and assistant messages.
- `events read` and `raw session` expose the original JSONL records for deeper inspection.
