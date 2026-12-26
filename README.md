<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/hero-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/hero-light.png">
    <img alt="codex-threads. Search and read your local Codex and Claude Code threads. The command codex-threads messages search 'idempotency key' finds the matching message in a thread called Fix duplicate charges." src="docs/assets/hero-light.png" width="100%">
  </picture>
</p>

`codex-threads` indexes the Codex and Claude Code sessions on your machine into one SQLite file, so you and your agents can search all of them from any directory.

## Quickstart

```bash
brew install --cask chhoumann/tap/codex-threads
codex-threads sync
codex-threads messages search "idempotency key"
```

Works on macOS and Linux, offline, with no account or API key. You can also [install it without Homebrew](#install-without-homebrew).

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/specimen-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/specimen-light.png">
    <img alt="Terminal session. codex-threads messages search 'idempotency key' returns message m4 of a Codex thread and message m2 of a Claude Code thread. codex-threads threads read 019c41d7, piped to tail, prints the question in m3 and the full answer in m4." src="docs/assets/specimen-light.png" width="100%">
  </picture>
</p>

## Why it exists

Codex and Claude Code save every session to disk as JSONL. After a few months that is hundreds of files, and the fix you half remember is in one of them.

You could grep the files, but the matches come back as raw JSON records mixed with tool output. `codex-threads` indexes only what you and the assistant wrote, finds the message, and gives you the thread it came from.

On 1,000 synthetic sessions (40,000 messages, 93 MB of JSONL), `messages search` took a median of 38 ms over 100 runs, on a 12-core Linux machine that was busy with other work.

## How it works

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/architecture-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/architecture-light.png">
    <img alt="Diagram. codex-threads sync reads the Codex and Claude Code session files into index.sqlite, which uses SQLite and FTS5. messages search, threads resolve and threads read all read from the index. events read and raw session read the original session files instead." src="docs/assets/architecture-light.png" width="100%">
  </picture>
</p>

Search covers what the last `sync` indexed. Run `sync` again to pick up new sessions; it skips files that have not changed.

## Commands

| Command | What it does |
| --- | --- |
| `sync` | Index new and changed sessions |
| `messages search <query>` | Search thread titles and messages |
| `messages context <message-id>` | Show the messages around a search hit |
| `threads list` | List threads, most recently updated first |
| `threads resolve <query>` | Find a thread by ID, part of its title, or topic |
| `threads read <thread-id>` | Print the conversation without tool calls |
| `events read <thread-id>` | Print the latest original JSONL records |
| `raw session <thread-id>` | Print every original JSONL record |
| `doctor` | Show the source folders, index path and counts |

A thread ID can be shortened to any prefix that matches one thread, such as `019c41d7`. A message ID is the full thread ID plus the message number, as printed by `messages search`.

Flags for every command:

- `--json` prints JSON instead of text.
- `--source <all|codex|claude>` limits the command to one source. The default is `all`.
- `--codex-home <path>` replaces `$CODEX_HOME` or `~/.codex`.
- `--claude-home <path>` replaces `$CLAUDE_HOME` or `~/.claude`.

Flags for some commands:

- `messages search` and `threads list` show the first 20 results, and `threads resolve` the first 10. They say on stderr how many more there are. Change the number with `--limit <n>`, or use `--all` for everything.
- `messages search` shows short excerpts around the match. `--all` also gives the full text.
- Commands that read one thread return all of it by default. Use `--limit <n>` to read only the latest N events or raw records.
- `messages context` returns the full thread by default. Set `--before <n>` or `--after <n>` independently to limit that side of the anchor. Use zero to omit a side.
- `sync --rebuild` reads every session again. Run it once to refresh inferred titles and previews clipped by older versions.

## Use it from an agent

Add this to your `AGENTS.md` or `CLAUDE.md`:

```markdown
To find earlier Codex or Claude Code work, run `codex-threads sync`, then
`codex-threads messages search "<words>"`. If it reports more hits, add words or
raise `--limit`. Read around a hit with
`codex-threads messages context <message-id> --before 3 --after 3`, or read the
whole thread with `codex-threads threads read <thread-id>`.
```

With `--json`, stdout carries only JSON, so it pipes into `jq`:

```console
$ codex-threads --json threads resolve "duplicate charges" |
    jq -r .resolved_thread_id
019c41d7-6a02-7b13-9c55-2f80e1b7a946
```

`resolved_thread_id` is set only when exactly one thread matches, even if `--limit` hides the others.

Results that were left out are counted in `more_hits` for `messages search` and `more_matches` for `threads resolve`. `hint` names the options that show the rest, or is `null` when nothing was left out. `threads list` prints a plain array, so it writes `{"more_threads": 980, "hint": "..."}` to stderr instead, and only if threads were left out.

In `messages search`, `count` is the number of hits returned. On each hit, `snippet_truncated` and `thread_title_truncated` say whether that text was shortened, and `message.text` is always complete.

Errors are JSON too, as `{"error": {"code": "...", "message": "..."}, "ok": false}`. Failed commands exit with status 1 and invalid arguments with status 2.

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
- Files whose size and modification time have not changed are skipped.
- If a directory or archive cannot be read, sync stops before removing any thread.
- The first open of an older index upgrades it in one transaction, which can take extra time and disk space. Keep using the new binary after that.

</details>

## Install without Homebrew

With Cargo, from source:

```bash
cargo install --git https://github.com/chhoumann/codex-threads
```

Or download a [release](https://github.com/chhoumann/codex-threads/releases/latest). Set `target` to `aarch64-apple-darwin`, `x86_64-apple-darwin`, `aarch64-unknown-linux-gnu` or `x86_64-unknown-linux-gnu`:

```bash
target=aarch64-apple-darwin
file=codex-threads-$target.tar.gz
url=https://github.com/chhoumann/codex-threads/releases/latest/download

curl -fsSLO "$url/$file"
curl -fsSLO "$url/checksums.txt"
grep "$file" checksums.txt | shasum -a 256 -c -
tar -xzf "$file" -C ~/.local/bin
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
