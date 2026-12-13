# Setup Guide

This guide covers installing `slack`, verifying your local macOS Slack desktop session, and configuring defaults.

## Requirements

- macOS (Apple Silicon or Intel)
- Slack desktop app installed and signed into at least one workspace
- Keychain access to `Slack Safe Storage` (standard macOS `/usr/bin/security`)

## Option 1: Prebuilt Binary (GitHub Releases)

Download the tarball for your Mac architecture from the [Releases page](https://github.com/dberkerdem/slack-cli/releases):

- Apple Silicon (M1/M2/M3/M4): `aarch64-apple-darwin`
- Intel: `x86_64-apple-darwin`

```bash
VERSION="v0.3.0"
ARCH="$(uname -m)"
if [ "$ARCH" = "arm64" ]; then
  TARGET="aarch64-apple-darwin"
else
  TARGET="x86_64-apple-darwin"
fi

TMP="$(mktemp -d)"
curl -fsSL "https://github.com/dberkerdem/slack-cli/releases/download/${VERSION}/slack-${VERSION}-${TARGET}.tar.gz" -o "${TMP}/slack.tar.gz"
curl -fsSL "https://github.com/dberkerdem/slack-cli/releases/download/${VERSION}/SHA256SUMS.txt" -o "${TMP}/SHA256SUMS.txt"

# Verify checksum
(cd "$TMP" && grep "slack-${VERSION}-${TARGET}.tar.gz" SHA256SUMS.txt | awk '{print $1 "  slack.tar.gz"}' | shasum -a 256 -c -)

# Install binary
tar -xzf "${TMP}/slack.tar.gz" -C "$TMP"
mkdir -p ~/.local/bin
install -m 755 "${TMP}/slack-${VERSION}-${TARGET}/slack" ~/.local/bin/slack
rm -rf "$TMP"
```

Make sure `~/.local/bin` is on your `PATH`.

If macOS Gatekeeper blocks the unsigned binary on first run:

```bash
xattr -d com.apple.quarantine ~/.local/bin/slack
```

## Option 2: Install with Cargo

Requires Rust (edition 2024):

```bash
cargo install --git https://github.com/dberkerdem/slack-cli --locked
```

## Option 3: Build Locally from Source

```bash
git clone https://github.com/dberkerdem/slack-cli.git
cd slack-cli
cargo build --release --locked
mkdir -p ~/.local/bin
ln -sfn "$PWD/target/release/slack" ~/.local/bin/slack
```

## Homebrew

A Homebrew tap is not published yet. Use Option 1 (prebuilt binary) or Option 2 (`cargo install --git`) for now.

## First-Time Verification

1. Make sure the Slack desktop app is signed in.
2. Run:

```bash
slack doctor
slack whoami
```

On the first run, macOS may ask to allow `/usr/bin/security` to read `Slack Safe Storage` from your login Keychain. Choose **Allow** for interactive use. Only choose **Always Allow** for unattended scripts if you accept the tradeoff: granting `/usr/bin/security` permanent access allows any local process running as your user to read `Slack Safe Storage` via `/usr/bin/security` without a prompt.

## Configuration

Create a starter config file at `~/.slack/slack.toml`:

```bash
slack config init
slack config show
```

Override the config directory or file with environment variables:

```bash
export SLACK_HOME="$HOME/.slack"          # default: ~/.slack
export SLACK_CONFIG="$HOME/.slack/slack.toml"
```

Relative paths inside `[paths]` resolve against `SLACK_HOME`; `~/` resolves against `HOME`. When `SLACK_HOME` is set and `paths.cache_dir` / `SLACK_CACHE_DIR` are unset, the cache defaults to `$SLACK_HOME/.cache/slack` (otherwise `~/.cache/slack`).

Reading DMs, private channels, and external (Slack Connect) channels is blocked by default. Configure allowlists under `[read_access]` in `~/.slack/slack.toml` (see [Read Guards](../README.md#read-guards) for full matching rules):

```toml
[read_access]
allow_dms = false
private_channels = ["team-infra", "proj-.*"]
external_channels = []
```

## Agent Skill

The repository includes an agent skill at `skills/slack/SKILL.md` (also bundled in each release tarball).

Install directly from GitHub using the [skills CLI](https://skills.sh) (works with Claude Code, Codex, Cursor, omp, and other `SKILL.md`-compatible agents):

```bash
npx skills add https://github.com/dberkerdem/slack-cli --skill slack
```

Or symlink from a local clone or extracted release archive:

```bash
# Claude Code
mkdir -p ~/.claude/skills && ln -sfn "$PWD/skills/slack" ~/.claude/skills/slack

# Codex
mkdir -p ~/.codex/skills && ln -sfn "$PWD/skills/slack" ~/.codex/skills/slack

# omp
mkdir -p ~/.omp/agent/skills && ln -sfn "$PWD/skills/slack" ~/.omp/agent/skills/slack
```
