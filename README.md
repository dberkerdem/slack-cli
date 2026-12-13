# slack-cli

A fast, agent-friendly local Slack CLI written in Rust. It uses your local macOS Slack desktop session (`xoxc-` token and Keychain-decrypted `d` cookie) so you do not need workspace admin approval or a custom Slack app.

**Read-only by default.** Every mutating command is blocked unless explicitly enabled.

## Features

- **No bot token or admin approval needed:** Reads your signed-in macOS Slack desktop session locally.
- **Agent-friendly by design:**
  - `slack schema` outputs a machine-readable JSON schema of all commands, flags, safety rules, and exit codes.
  - Emits JSON automatically when stdout is piped, and compact text on an interactive TTY (`--json` / `--text` to override).
  - Structured `{ "code", "error", "hint" }` JSON errors on stderr with distinct exit codes.
  - Includes an agent skill definition at `skills/slack/SKILL.md`.
- **Defense-in-depth write safety:**
  - Default mode blocks all writes with exit code `6`.
  - `--allow-write` (or `SLACK_ALLOW_WRITE=1`) enables mutating commands.
  - `--read-only` (or `SLACK_READ_ONLY=1` or `read_only = true` in config) hard-locks read-only mode and overrides `--allow-write`.
  - `--allow-channels` (or `SLACK_ALLOWED_CHANNELS`) restricts writes with an allowlist (`C1,C2`) or denylist (`!C1,!C2`).
  - `slack send` additionally requires `--yes` per invocation; `--dry-run` previews without posting.
- **Read guards (off by default):**
  - **DMs and group DMs** are blocked by default; enable with `--allow-dms`, `SLACK_ALLOW_DMS=1`, or `read_access.allow_dms = true`.
  - **Private channels** are blocked by default; allow by name, regex, or `"*"` in `read_access.private_channels` in `slack.toml`.
  - **External (Slack Connect) channels** are blocked by default; allow by name, regex, or `"*"` in `read_access.external_channels` in `slack.toml`.
- **Configurable paths and defaults:** Managed via `~/.slack/slack.toml` (overridable with `SLACK_HOME` or `SLACK_CONFIG`).

## Requirements

- macOS with the Slack desktop app installed and signed in.
- Rust toolchain (edition 2024) to build from source.
- Keychain access to `Slack Safe Storage` (via `/usr/bin/security`, standard on macOS).

## Install

See the full [Setup Guide](docs/setup.md) for prebuilt binaries, checksum verification, Gatekeeper notes, Cargo install, local builds, and Keychain setup.

- **Prebuilt macOS binary (Apple Silicon & Intel):** Download from [GitHub Releases](https://github.com/dberkerdem/slack-cli/releases) (see [Setup Guide](docs/setup.md#option-1-prebuilt-binary-github-releases)).
- **Cargo:**
  ```bash
  cargo install --git https://github.com/dberkerdem/slack-cli --locked
  ```
- **Build locally from source:**
  ```bash
  git clone https://github.com/dberkerdem/slack-cli.git
  cd slack-cli
  cargo build --release --locked
  ln -sfn "$PWD/target/release/slack" ~/.local/bin/slack
  ```
- **Homebrew:** Not published yet; use a prebuilt release binary or `cargo install --git`.

Verify your local session and setup:

```bash
slack doctor
slack whoami
```

## Configuration

Generate a starter config file:

```bash
slack config init
slack config show
```

Default config path is `~/.slack/slack.toml`. Relative paths in `[paths]` resolve against `SLACK_HOME` (default `~/.slack`), and `~/` resolves against `HOME`.

```toml
[paths]
# Directory for cached channel and user JSON files (default: ~/.cache/slack, or $SLACK_HOME/.cache/slack when SLACK_HOME is set; overridden by SLACK_CACHE_DIR).
# cache_dir = "~/.cache/slack"

# Optional custom path to the macOS Slack desktop app data directory (auto-detected if empty).
# slack_data_dir = ""

[defaults]
# Default workspace team ID or name when signed into multiple Slack workspaces.
# team = ""

# How long (in seconds) cached channel lists stay fresh before re-fetching (default: 15 min).
# channel_cache_ttl_secs = 900

# How long (in seconds) cached user profiles stay fresh before re-fetching (default: 24 h).
# user_cache_ttl_secs = 86400

# Maximum file size (in bytes) that `slack download` will fetch (default: 5 MiB).
# max_file_bytes = 5242880

# Number of automatic retries on Slack HTTP 429 rate-limit responses.
# max_retries = 2

# Per-request HTTP timeout in seconds.
# http_timeout_secs = 20

# Set true to hard-lock read-only mode (blocks all writes even if --allow-write is passed).
# read_only = false

# Restrict write commands to specific channel IDs ("C1,C2") or block specific ones ("!C1,!C2").
# allow_channels = ""

[read_access]
# Allow reading DMs and group DMs (also --allow-dms or SLACK_ALLOW_DMS=1).
# allow_dms = false

# Private channel names allowed for reading: ["*"] for all, exact names, or full-name regexes.
# private_channels = []

# External (Slack Connect) channel names allowed for reading: same syntax as private_channels.
# external_channels = []
```

### Environment Variables

| Variable | Description |
|---|---|
| `SLACK_HOME` | Override config home directory (default `~/.slack`; also moves default cache to `$SLACK_HOME/.cache/slack`) |
| `SLACK_CONFIG` | Override config file path directly |
| `SLACK_CACHE_DIR` | Override cache directory |
| `SLACK_READ_ONLY` | Hard-lock read-only mode (`1` / `true`) |
| `SLACK_ALLOW_WRITE` | Enable mutating commands (`1` / `true`) |
| `SLACK_ALLOWED_CHANNELS` | Write channel allowlist (`C1,C2`) or denylist (`!C1,!C2`) |
| `SLACK_ALLOW_DMS` | Allow reading DMs and group DMs (`1` / `true`) |

### Read Guards

Reading DMs, private channels, and external (Slack Connect) channels is blocked by default.

| Guard | Default | How to allow |
|---|---|---|
| DMs and group DMs (`im`, `mpim`) | Blocked | `--allow-dms`, `SLACK_ALLOW_DMS=1`, or `read_access.allow_dms = true` |
| Private channels | Blocked (`[]`) | `read_access.private_channels` in `slack.toml` (config only) |
| External (Slack Connect) channels | Blocked (`[]`) | `read_access.external_channels` in `slack.toml` (config only) |

Entry rules for `private_channels` and `external_channels`:
- `"*"` allows all channels in that class.
- Any other entry is compiled as a full-name case-sensitive regex (`^(?:ENTRY)$`), with one optional leading `#` stripped. So `"infra"` matches only `infra`; use `"infra-.*"` for a prefix.
- Invalid regex syntax exits with code `2` on every command.
- A channel that is both private and external must match both lists.
- Group DMs (`mpim`) follow the DM switch, not `private_channels`.

Covered commands:
- **Directly targeted reads** (`history`, `thread`, `search <permalink>`, `search --dm`, `download`) exit with code `7` before fetching message bodies or file bytes.
- **Aggregate reads** (`search`, `unreads`, `saved list`) drop blocked items and include `hidden_by_read_policy: <n>` in JSON (omitted when `0`) or `(<n> hidden by read policy)` in text output.
- **Not covered:** `slack channels` (lists channel names/metadata only) and write commands (controlled by the write policy).

```mermaid
flowchart TD
    A[read request for a conversation] --> B{DM or group DM?}
    B -- yes --> C{--allow-dms, SLACK_ALLOW_DMS=1,<br/>or read_access.allow_dms?}
    C -- yes --> OK[allowed]
    C -- no --> X[blocked: exit 7 or hidden]
    B -- no --> D{private channel?}
    D -- yes --> E{name matches<br/>read_access.private_channels?}
    E -- no --> X
    E -- yes --> F
    D -- no --> F{external channel?}
    F -- yes --> G{name matches<br/>read_access.external_channels?}
    G -- no --> X
    G -- yes --> OK
    F -- no --> OK
```

## Agent Skill

The repo ships an agent skill at `skills/slack/SKILL.md` so coding agents know all commands, safety gates, and exit codes.

Install directly from GitHub with the [skills CLI](https://skills.sh) (supports Claude Code, Codex, Cursor, omp, and other agents):

```bash
npx skills add https://github.com/dberkerdem/slack-cli --skill slack
```

Or symlink it manually from a local clone:

```bash
# Claude Code
mkdir -p ~/.claude/skills && ln -sfn "$PWD/skills/slack" ~/.claude/skills/slack

# Codex
mkdir -p ~/.codex/skills && ln -sfn "$PWD/skills/slack" ~/.codex/skills/slack

# omp
mkdir -p ~/.omp/agent/skills && ln -sfn "$PWD/skills/slack" ~/.omp/agent/skills/slack
```

## Usage

### Read Commands

```bash
# Session, config, schema, and health checks
slack whoami
slack doctor
slack schema
slack config init | show | path
slack cache clear

# Channels (joined by default; --all for workspace)
slack channels --filter eng
slack channels --all --dms --sort popularity --limit 50

# History & threads (ID, '#channel', @user, or Slack permalink)
slack history '#general' --since 24h --limit 30
slack --allow-dms history @alice --limit 7d
slack --allow-dms history @alice --limit 7d --include-activity
slack thread "https://acme.slack.com/archives/C01234567/p1733900000123456"
slack thread '#general' 1733900000.123456 --limit 50

# Search (supports filters, relative dates, pagination, or permalink lookup)
slack search "release notes" --channel '#general' --after "7 days ago" --sort timestamp --limit 15
slack search --from @alice --threads-only --on today

# Unreads (prioritized: dm > group_dm > partner > internal; skips muted by default)
slack unreads
slack unreads --summary --mentions-only

# Users, files, saved items, and usergroups
slack user U01234567
slack users "alice"
slack users --all --limit 50
slack download F01234567 --out /tmp/file.png
slack saved list --filter saved --limit 20
slack usergroups list --include-users
slack usergroups me
```

### Write Commands (Opt-In)

```bash
# Preview a message safely (works even under --read-only)
slack send '#general' "Deploy complete" --dry-run

# Post a message (requires BOTH --allow-write and --yes)
slack --allow-write send '#general' "Deploy complete" --yes
slack --allow-write send '#general' "Thread reply" --thread-ts 1733900000.123456 --yes

# Reactions, read cursor, and channel membership
slack --allow-write react <permalink-or-channel> [ts] thumbsup
slack --allow-write unreact <permalink-or-channel> [ts] thumbsup
slack --allow-write mark '#general' [ts]
slack --allow-write join '#public-channel'
slack --allow-write leave '#channel'

# Save for Later & Usergroups
slack --allow-write saved update C01234567 1733900000.123456 --mark completed
slack --allow-write saved clear-completed
slack --allow-write usergroups create "On-call" --handle oncall
slack --allow-write usergroups set-members S01234567 U01,U02
```

## Exit Codes

| Code | Meaning |
|---|---|
| `0` | Success |
| `1` | General, network, or Slack API error |
| `2` | CLI usage or invalid argument |
| `3` | Auth, local Slack app missing, or macOS Keychain error |
| `4` | Rate limited (check `hint` for `retry_after`) |
| `5` | Channel, thread, user, or workspace not found |
| `6` | Write blocked by safety policy |
| `7` | Read blocked by read policy (DM, private channel, or external channel) |

## Development

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## License

[MIT](LICENSE)
