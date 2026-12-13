use serde_json::{Value, json};

pub fn schema_json() -> Value {
    json!({
        "cli": "slack",
        "version": env!("CARGO_PKG_VERSION"),
        "config_file": "~/.slack/slack.toml",
        "env_overrides": ["SLACK_HOME", "SLACK_CONFIG", "SLACK_CACHE_DIR", "SLACK_READ_ONLY", "SLACK_ALLOW_WRITE", "SLACK_ALLOWED_CHANNELS", "SLACK_ALLOW_DMS"],
        "default_mode": "read-only (writes blocked unless --allow-write is passed; --read-only hard-locks read-only; send additionally requires --yes)",
        "read_policy": {
            "dms": "DMs and group DMs are blocked by default. Enable with --allow-dms, SLACK_ALLOW_DMS=1, or read_access.allow_dms = true in slack.toml.",
            "private_channels": "Blocked unless the channel name matches an entry of read_access.private_channels (default []). Entry: \"*\" for all, or a regex matched against the full channel name.",
            "external_channels": "Slack Connect channels. Blocked unless the channel name matches an entry of read_access.external_channels (default []). Same entry syntax.",
            "applies_to": "history, thread, search, unreads, saved list, download. A directly targeted blocked conversation fails with exit code 7; search, unreads, and saved list drop blocked items and report hidden_by_read_policy.",
            "not_covered": "channels listing (names only) and write commands (see write policy)"
        },
        "output_behavior": "Emits JSON automatically when stdout is not a TTY or --json is passed; compact text on interactive TTY or --text.",
        "exit_codes": {
            "0": "ok",
            "1": "general, network, or Slack API error",
            "2": "CLI usage or invalid argument",
            "3": "auth, local Slack app missing, or macOS Keychain error",
            "4": "rate limited (check hint for retry_after seconds)",
            "5": "channel, thread, user, or workspace not found",
            "6": "write operation blocked by safety policy (--read-only, missing --allow-write, missing --yes, or channel policy)",
            "7": "read blocked by read policy (DMs, private channels, or external channels not allowed)"
        },
        "error_envelope": {
            "code": "integer exit code",
            "error": "human-readable error message",
            "hint": "optional recovery suggestion"
        },
        "global_flags": [
            { "flag": "--json", "description": "Force JSON output" },
            { "flag": "--text", "description": "Force compact human-readable text output" },
            { "flag": "--team <ID|NAME>", "description": "Select workspace when signed into multiple Slack workspaces" },
            { "flag": "--read-only", "description": "Hard-lock read-only mode (overrides --allow-write and SLACK_ALLOW_WRITE)" },
            { "flag": "--allow-write", "description": "Enable write/mutating commands (also via SLACK_ALLOW_WRITE=1)" },
            { "flag": "--allow-channels <LIST>", "description": "Channel ID allowlist ('C1,C2') or negated denylist ('!C1,!C2') for writes (also via SLACK_ALLOWED_CHANNELS)" },
            { "flag": "--allow-dms", "description": "Allow reading DMs and group DMs (also via SLACK_ALLOW_DMS=1 or read_access.allow_dms = true)" }
        ],
        "commands": [
            {
                "name": "whoami",
                "mutating": false,
                "usage": "slack whoami",
                "description": "Verify local macOS Slack desktop session(s) and show signed-in workspace/user."
            },
            {
                "name": "channels",
                "mutating": false,
                "usage": "slack channels [--all] [--types <public_channel,private_channel,im,mpim>] [--dms] [--filter <SUBSTR>] [--filter-targets <name,topic,purpose>] [--sort name|popularity] [--cursor <CUR>] [--limit <N>] [--refresh]",
                "description": "List joined or workspace channels with resolved DM @handles, filtering, sorting, and pagination."
            },
            {
                "name": "history",
                "mutating": false,
                "usage": "slack history <CHANNEL_ID|#NAME|@USER> [--since <TS|30m|6h|7d|YYYY-MM-DD>] [--until <TS|...>] [--limit <N|1d|1w|30d|1m>] [--cursor <CUR>] [--include-activity] [--raw]",
                "description": "Fetch channel or DM messages chronologically with Block Kit/attachment extraction and pagination."
            },
            {
                "name": "thread",
                "mutating": false,
                "usage": "slack thread <PERMALINK | CHANNEL_ID|#NAME|@USER> [TS] [--since <...>] [--until <...>] [--limit <N|1d|...>] [--cursor <CUR>] [--include-activity] [--raw]",
                "description": "Read a full Slack thread from a permalink URL or (<channel> <ts>)."
            },
            {
                "name": "search",
                "mutating": false,
                "usage": "slack search [QUERY|PERMALINK] [--channel <ID|#NAME>] [--dm <ID|@USER>] [--with <ID|@USER>] [--from <ID|@USER>] [--before <DATE>] [--after <DATE>] [--on <DATE>] [--during <DATE>] [--threads-only] [--sort score|timestamp] [--cursor <CUR>] [--limit <N>] [--raw]",
                "description": "Search messages across channels and DMs with filters, flexible dates, permalink lookup, and pagination."
            },
            {
                "name": "unreads",
                "mutating": false,
                "usage": "slack unreads [--summary] [--types all|dm|group_dm|partner|internal] [--max-channels <N>] [--max-messages <N>] [--mentions-only] [--include-muted] [--raw]",
                "description": "Fetch unread channels and messages prioritized DMs > group DMs > partner > internal, excluding muted channels by default."
            },
            {
                "name": "user",
                "mutating": false,
                "usage": "slack user <USER_ID>",
                "description": "Look up a Slack user profile by user ID (cached 24h)."
            },
            {
                "name": "users",
                "mutating": false,
                "usage": "slack users [QUERY] [--all] [--limit <N>]",
                "description": "Search workspace users by name/email/handle/ID (with DM channel ID) or list all users with --all."
            },
            {
                "name": "download",
                "mutating": false,
                "usage": "slack download <FILE_ID> [--out <PATH>] [--max-bytes <N>]",
                "description": "Download a Slack file/attachment by file ID (F...) to stdout JSON or to a file."
            },
            {
                "name": "saved",
                "mutating": "list=false, update/clear-completed=true",
                "usage": "slack saved <list|update|clear-completed> ...",
                "description": "Read or manage Slack 'Save for Later' items."
            },
            {
                "name": "usergroups",
                "mutating": "list/me=false, create/update/set-members/join/leave=true",
                "usage": "slack usergroups <list|me|create|update|set-members|join|leave> ...",
                "description": "List or manage Slack user groups (subteams) and membership."
            },
            {
                "name": "send",
                "mutating": true,
                "usage": "slack --allow-write send <CHANNEL_ID|#NAME|@USER> [TEXT] [--thread-ts <TS>] [--content-type markdown|plain] [--blocks <JSON>] [--unfurl <false|true|domains>] [--mark-read] [--dry-run] [--yes]",
                "description": "Post a message (requires --allow-write and --yes; use --dry-run to preview safely)."
            },
            {
                "name": "react",
                "mutating": true,
                "usage": "slack --allow-write react <PERMALINK | CHANNEL_ID|#NAME|@USER> [TS] <EMOJI>",
                "description": "Add an emoji reaction to a message."
            },
            {
                "name": "unreact",
                "mutating": true,
                "usage": "slack --allow-write unreact <PERMALINK | CHANNEL_ID|#NAME|@USER> [TS] <EMOJI>",
                "description": "Remove an emoji reaction from a message."
            },
            {
                "name": "mark",
                "mutating": true,
                "usage": "slack --allow-write mark <CHANNEL_ID|#NAME|@USER> [TS]",
                "description": "Mark a channel or DM as read up to TS (or latest message if omitted)."
            },
            {
                "name": "join",
                "mutating": true,
                "usage": "slack --allow-write join <CHANNEL_ID|#NAME>",
                "description": "Join a public channel."
            },
            {
                "name": "leave",
                "mutating": true,
                "usage": "slack --allow-write leave <CHANNEL_ID|#NAME|@USER>",
                "description": "Leave a channel, group conversation, or DM."
            },
            {
                "name": "config",
                "mutating": "init=local file, show/path=false",
                "usage": "slack config <init|show|path>",
                "description": "Initialize ~/.slack/slack.toml, inspect resolved paths and defaults, or print the active config file path."
            },
            {
                "name": "cache",
                "mutating": "clear=local cache files",
                "usage": "slack cache clear",
                "description": "Remove cached channel and user JSON files from cache_dir."
            },
            {
                "name": "doctor",
                "mutating": false,
                "usage": "slack doctor",
                "description": "Check config, cache directory, Slack desktop storage, Keychain tool, live session auth, write policy, and read policy."
            },
            {
                "name": "schema",
                "mutating": false,
                "usage": "slack schema",
                "description": "Print this machine-readable command, flag, safety-policy, and exit-code schema."
            }
        ]
    })
}
