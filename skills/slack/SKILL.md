---
name: slack
description: Local Slack CLI (`slack`) with full `slack-mcp-server` parity and strict read-only-by-default safety using the user's macOS Slack desktop session. Use when reading Slack channels, threads, permalinks, unreads, saved items, users, usergroups, files, or performing explicitly authorized Slack actions.
---

# `slack` — Local Slack CLI (Read-Only by Default)

`slack` talks to Slack via the local macOS Slack desktop session (`xoxc-` token + Keychain `d` cookie) and emits JSON automatically when stdout is piped (pass `--json` or `--text` to override).

Run `slack schema` for the machine-readable schema of all commands, flags, write-safety rules, and exit codes.

All directory paths (`cache_dir`, `slack_data_dir`), defaults (`team`, cache TTLs, `max_file_bytes`, `max_retries`, `http_timeout_secs`, `read_only`, `allow_channels`), and `[read_access]` read guards (`allow_dms`, `private_channels`, `external_channels`) are configurable via `~/.slack/slack.toml` (overridable with `SLACK_HOME` / `SLACK_CONFIG`).

## Write Safety (Defense in Depth)

- **Default mode is strictly read-only.** Every mutating command refuses to run and exits with code `6` (`write_blocked`) before making any write HTTP call.
- `--read-only` (or `SLACK_READ_ONLY=1`) hard-locks read-only mode and unconditionally overrides `--allow-write` and `SLACK_ALLOW_WRITE=1`.
- `--allow-write` (or `SLACK_ALLOW_WRITE=1`) is required for any mutating command (`send`, `react`, `unreact`, `mark`, `join`, `leave`, `saved update`, `saved clear-completed`, `usergroups create/update/set-members/join/leave`).
- `--allow-channels` (or `SLACK_ALLOWED_CHANNELS`) restricts channel-targeted writes via whitelist (`C1,C2`) or negated denylist (`!C1,!C2`).
- `slack send` additionally requires per-invocation `--yes` to actually post. Use `slack send --dry-run` (works even under `--read-only`) to resolve the target and preview the exact payload without calling `chat.postMessage`.

## Read Safety

- **DMs and group DMs (`im`, `mpim`)** are blocked by default. Enable with `--allow-dms`, `SLACK_ALLOW_DMS=1`, or `read_access.allow_dms = true` in `slack.toml`. Never pass `--allow-dms` unless the user asked to read DMs.
- **Private channels** are blocked by default (`[]`). Allow in `slack.toml` under `read_access.private_channels` using `"*"` or full-name regexes (config only, no flag or env var).
- **External (Slack Connect) channels** are blocked by default (`[]`). Allow in `slack.toml` under `read_access.external_channels` using the same syntax (config only). A channel that is both private and external must match both lists.
- Directly targeted blocked reads (`history`, `thread`, `search <permalink>`, `search --dm`, `download`) exit with code `7` before fetching message bodies or file bytes.
- Aggregate reads (`search`, `unreads`, `saved list`) omit blocked items and report `hidden_by_read_policy` (omitted when `0`). `slack channels` still lists channel names/metadata.

## Read Commands

```bash
# Session, config & health checks
slack whoami
slack config init | show | path
slack cache clear
slack doctor

# Channels (joined by default, --all for workspace, --dms, --types, --filter, --sort, --cursor)
slack channels --filter infra
slack channels --all --dms --sort popularity --limit 50

# History & threads (accepts C/G/D ID, #channel-name, @username, or Slack permalink)
# --limit accepts a count (1..200) or duration (1d, 7d, 1w, 1m)
slack history '#infra' --since 24h --limit 30
slack --allow-dms history @mike --limit 7d --include-activity
slack thread "https://<workspace>.slack.com/archives/C.../p..."
slack thread '#infra' 1733900000.123456 --limit 50

# Search (supports filters, flexible dates like today/yesterday/'3 days ago' in UTC, pagination, or permalink shortcut)
slack search "deployment rollback" --channel '#infra' --after "7 days ago" --sort timestamp --limit 15
slack search --from @mike --threads-only --on today
slack search "https://<workspace>.slack.com/archives/C.../p..."

# Unreads (priority: dm > group_dm > partner > internal; skips muted unless --include-muted)
slack unreads
slack --allow-dms unreads --summary --mentions-only --types dm

# Users & file downloads
slack user U01234567
slack users "mike"
slack users --all --limit 50
slack download F01234567 --out /tmp/attachment.png

# Save for Later & Usergroups
slack saved list --filter saved --limit 20
slack usergroups list --include-users
slack usergroups me
```

## Write Commands (Explicit Opt-In Only)

Never run mutating commands unless the user explicitly asked for the write action. Always preview `send` with `--dry-run` first if there is any ambiguity.

```bash
# Safe preview (works even under --read-only; never calls chat.postMessage)
slack send '#infra' "Deploy complete" --dry-run

# Actually send (requires BOTH --allow-write AND --yes)
slack --allow-write send '#infra' "Deploy complete" --yes
slack --allow-write send '#infra' "Thread reply" --thread-ts 1733900000.123456 --unfurl "github.com" --yes

# Reactions, read cursor, channel membership
slack --allow-write react <permalink-or-channel> [ts] thumbsup
slack --allow-write unreact <permalink-or-channel> [ts] thumbsup
slack --allow-write mark '#infra' [ts]
slack --allow-write join '#public-channel'
slack --allow-write leave '#channel'

# Save for Later & Usergroups mutations
slack --allow-write saved update C01234567 1733900000.123456 --mark completed
slack --allow-write saved clear-completed
slack --allow-write usergroups create "On-call" --handle oncall
slack --allow-write usergroups update S01234567 --description "Primary rotation"
slack --allow-write usergroups set-members S01234567 U01,U02
slack --allow-write usergroups join S01234567
slack --allow-write usergroups leave S01234567
```

## Exit Codes

- `0`: success
- `1`: general / API error
- `2`: usage / invalid arguments
- `3`: authentication / Keychain error
- `4`: rate limited
- `5`: resource not found
- `6`: write blocked by safety policy (`--read-only`, missing `--allow-write`, missing `--yes`, or channel allowlist)
- `7`: read blocked by read policy (DM, private channel, or external channel not allowed)
