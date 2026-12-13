# Security Policy

## Reporting a Vulnerability

Please report security issues privately using [GitHub Security Advisories](https://github.com/dberkerdem/slack-cli/security/advisories/new) instead of opening a public issue.

Include a clear description of the issue, reproduction steps, and the affected version.

## Security Model

- **Local credentials only:** `slack` reads your signed-in macOS Slack desktop session (`xoxc-` token from local LevelDB and `d` cookie decrypted via macOS Keychain `Slack Safe Storage`). Credentials stay in process memory and are never written to disk, logs, JSON output, or `Debug` formatting.
- **Trusted hosts only:** Credentials (`Authorization` and `Cookie` headers) are only sent to `https://*.slack.com` (redirects are disabled on the HTTP client, and file downloads validate the target scheme and host before attaching credentials).
- **Read-only by default:** All mutating commands are blocked with exit code `6` unless `--allow-write` (or `SLACK_ALLOW_WRITE=1`) is explicitly set. `--read-only` / `SLACK_READ_ONLY=1` / `defaults.read_only = true` hard-locks read-only mode. Message sending additionally requires `--yes`.
- **Read guards:** DMs/group DMs, private channels, and external (Slack Connect) channels are unreadable by default (exit code `7` for direct targets; hidden and counted in `hidden_by_read_policy` for aggregate commands). Enable DMs via `--allow-dms`, `SLACK_ALLOW_DMS=1`, or `read_access.allow_dms = true`; allow private or external channels via name/`"*"`/regex entries in `read_access.private_channels` and `read_access.external_channels` in `slack.toml`. Conversation classification uses the local channel cache (TTL `channel_cache_ttl_secs`) with `conversations.info` as fallback.
- **Private local cache:** Channel and user metadata caches are stored under `~/.cache/slack` with owner-only permissions (`0700` directory, `0600` files on Unix).
- **Release provenance:** Release tarballs include `SHA256SUMS.txt` and GitHub build provenance attestations (`gh attestation verify`).
