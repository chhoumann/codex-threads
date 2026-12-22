<p align="center">
  <picture>
    <source media="(max-width: 640px) and (prefers-color-scheme: dark)" srcset="docs/assets/hero-dark-mobile.png">
    <source media="(max-width: 640px)" srcset="docs/assets/hero-light-mobile.png">
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/hero-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/hero-light.png">
    <img alt="codex-threads: search, resolve and read your local Codex and Claude Code threads" src="docs/assets/hero-light.png" width="100%">
  </picture>
</p>

`codex-threads` indexes the Codex and Claude Code sessions on your machine into one SQLite file, so you and your agents can search all of them from any directory.

## Quickstart

```bash
brew install --cask chhoumann/tap/codex-threads
codex-threads sync
codex-threads messages search "idempotency key"
```

It runs offline and needs no account or API key. [Other ways to install](#install).

## Why it exists

Codex and Claude Code save every session to disk as JSONL. After a few months that is hundreds of files, and the fix you half remember is in one of them.

You could grep the files, but the matches come back as raw JSON records mixed with tool output. `codex-threads` indexes only what you and the assistant wrote, finds the message, and gives you the thread it came from.

<p align="center">
  <picture>
    <source media="(max-width: 640px) and (prefers-color-scheme: dark)" srcset="docs/assets/specimen-dark-mobile.png">
    <source media="(max-width: 640px)" srcset="docs/assets/specimen-light-mobile.png">
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/specimen-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/specimen-light.png">
    <img alt="Terminal output. messages search for 'idempotency key' returns one hit from a Codex thread and one from a Claude Code thread. threads resolve 'duplicate charges' returns the matching thread ID. threads read with a short ID prefix prints the conversation." src="docs/assets/specimen-light.png" width="100%">
  </picture>
</p>

<sub>CLI output from sample archives. The line breaks, colors and highlights are added for this figure; the CLI prints plain text.</sub>

## How it works

<p align="center">
  <picture>
    <source media="(max-width: 640px) and (prefers-color-scheme: dark)" srcset="docs/assets/architecture-dark-mobile.png">
    <source media="(max-width: 640px)" srcset="docs/assets/architecture-light-mobile.png">
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/architecture-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/architecture-light.png">
    <img alt="Diagram. codex-threads sync reads Codex and Claude Code archives into index.sqlite. The threads and messages commands read from the index. events read and raw session read the original files." src="docs/assets/architecture-light.png" width="100%">
  </picture>
</p>

Search covers what the last `sync` indexed, so run `codex-threads sync` to pick up new sessions. It skips files that have not changed.

## Commands

| Command | What it does | Flags (default) |
| --- | --- | --- |
| `sync` | Index new and changed archives, or all of them with `--rebuild`. | `--rebuild` (off) |
| `messages search <query>` | Search thread titles and messages. | `--limit` (20) |
| `messages context <id>` | Show the messages around a search hit. | `--before` (3)<br>`--after` (3) |
| `threads list` | List threads, most recently updated first. | `--limit` (20) |
| `threads resolve <query>` | Find a thread by ID, part of its title, or topic. | `--limit` (10) |
| `threads read <id>` | Print the conversation without tool calls. | |
| `events read <id>` | Print the most recent original JSONL records. | `--limit` (50) |
| `raw session <id>` | Print the original JSONL records. | `--limit` (all) |
| `doctor` | Show the source folders, index path and thread counts. | |

These flags work with every command:

| Flag | What it does |
| --- | --- |
| `--json` | Print JSON instead of text. |
| `--source <all\|codex\|claude>` | Use one source. The default is `all`. |
| `--codex-home <path>` | Read Codex archives from here instead of `$CODEX_HOME` or `~/.codex`. |
| `--claude-home <path>` | Read Claude Code archives from here instead of `$CLAUDE_HOME` or `~/.claude`. |

`messages context` takes a message ID from a search hit, such as `019c41d7-6a02-7b13-9c55-2f80e1b7a946:m4`. The other commands take a thread ID, which can be shortened to any prefix that matches one thread, such as `019c41d7`.

## Use it from an agent

Add this to your `AGENTS.md` or `CLAUDE.md`:

```markdown
To find earlier Codex or Claude Code work, run `codex-threads sync`, then
`codex-threads --json messages search "<words>"`. Read a thread with
`codex-threads --json threads read <thread-id>`.
```

With `--json`, stdout carries only JSON:

```console
$ codex-threads --json threads resolve "duplicate charges"
{
  "query": "duplicate charges",
  "resolved": true,
  "resolved_thread_id": "019c41d7-6a02-7b13-9c55-2f80e1b7a946",
  "matches": [
    {
      "thread_id": "019c41d7-6a02-7b13-9c55-2f80e1b7a946",
      "provider": "codex",
      "title": "Fix duplicate charges on webhook retry",
      "updated_at": "2026-02-09T14:16:25Z",
      "source_kind": "live",
      "path": "/home/dev/.codex/sessions/2026/02/09/rollout-2026-02-09T14-06-00-019c41d7-6a02-7b13-9c55-2f80e1b7a946.jsonl",
      "cwd": "/home/dev/projects/acme-api",
      "message_count": 6,
      "user_message_count": 3,
      "assistant_message_count": 3
    }
  ]
}
```

`resolved` is true only when exactly one thread matches, even if `--limit` hides the others.

Failures use one shape. Failed commands exit with status 1 and invalid arguments with status 2.

```json
{
  "error": {
    "code": "index_missing",
    "message": "index not found at /home/dev/.codex-threads/index.sqlite; run `codex-threads sync` first"
  },
  "ok": false
}
```

## Reference

<details>
<summary>What gets indexed</summary>

- Codex archives under `~/.codex/sessions` and `~/.codex/archived_sessions`, as `.jsonl` or zstd-compressed `.jsonl.zst`.
- Claude Code transcripts under `~/.claude/projects`.
- User and assistant messages only. For Claude Code that leaves out tool calls, tool results, thinking blocks, slash-command scaffolding, local shell wrapper messages, hook and system records, and sessions with no messages. `events read` and `raw session` still show the original records.
- One archive per thread. When a thread has several copies, live wins over archived and plain wins over compressed.

</details>

<details>
<summary>How search and IDs match</summary>

- `messages search` treats the query as plain words, and every word must match. Hits from the most recently updated threads come first. A word with punctuation, such as `snake_case`, matches its parts in order.
- `threads resolve` tries a full thread ID first, then part of a title without regard to case (including non-ASCII letters), then the same word search as `messages search`.
- Claude Code thread IDs are stored as `claude:<session-id>`. Commands also accept the bare session UUID unless you pass `--source codex`.
- `threads read`, `events read` and `raw session` accept an ID prefix. A prefix that matches several threads fails with `ambiguous_thread_id`.

</details>

<details>
<summary>How sync behaves</summary>

- The index lives at `~/.codex-threads/index.sqlite`, and every home shares it. Sync only removes threads whose archives were under the homes it scanned, so syncing one home never drops threads from another.
- Sync commits one thread at a time, so other `codex-threads` processes can read and sync the same index while it runs.
- Records that cannot be parsed, such as a torn line in a session that is still being written, are skipped and reported under `warnings`. A Claude Code `sessions-index.json` that cannot be parsed is skipped the same way, and its sessions keep the titles stored in their transcripts.
- If a directory or archive cannot be read, sync stops before removing any thread.
- The first open of an older index upgrades it in one transaction, which can take extra time and disk space. Keep using the new binary after that.

</details>

## Install

**Homebrew** (macOS and Linux)

```bash
brew install --cask chhoumann/tap/codex-threads
```

**Cargo** (from source)

```bash
cargo install --git https://github.com/chhoumann/codex-threads
```

**Prebuilt binary**

Each [release](https://github.com/chhoumann/codex-threads/releases/latest) has archives for `aarch64-apple-darwin`, `x86_64-apple-darwin`, `aarch64-unknown-linux-gnu` and `x86_64-unknown-linux-gnu`. Set `target` to yours:

```bash
target=aarch64-apple-darwin
curl -fsSLO "https://github.com/chhoumann/codex-threads/releases/latest/download/codex-threads-$target.tar.gz"
curl -fsSLO https://github.com/chhoumann/codex-threads/releases/latest/download/checksums.txt
grep "codex-threads-$target.tar.gz" checksums.txt | shasum -a 256 -c -
tar -xzf "codex-threads-$target.tar.gz" -C ~/.local/bin
```

If you downloaded the archive in a browser on macOS, clear the quarantine attribute:

```bash
xattr -dr com.apple.quarantine ~/.local/bin/codex-threads
```

## Development

```bash
cargo test
make install-local   # builds and installs into ~/.local/bin
```

Pushing a `v*` tag builds the release archives and updates the Homebrew cask when `HOMEBREW_TAP_GITHUB_TOKEN` is set.
