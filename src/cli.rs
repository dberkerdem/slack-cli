use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};
use serde_json::json;

use crate::client::{
    CleanMessage, HistoryOpts, ListChannelsOpts, SavedListOpts, SearchOpts, SendOpts, SlackClient,
    ThreadOpts, UnreadsOpts,
};
use crate::config::{AppConfig, ConfigEnv};
use crate::doctor::{self, CheckStatus, DoctorReport};
use crate::error::{Result, SlackError};
use crate::format::{now_unix_secs, parse_permalink, parse_time_arg};
use crate::policy::{ReadPolicy, WritePolicy};
use crate::schema::schema_json;
use crate::session::{
    MACOS_SLACK_KEYCHAIN, SlackSession, discover_sessions, discover_sessions_with_root,
    select_session_from,
};

#[derive(Parser)]
#[command(
    name = "slack",
    version,
    about = "Agent-friendly local Slack CLI with full MCP parity and strict write safety"
)]
pub struct Cli {
    /// Force JSON output (default when stdout is not a TTY)
    #[arg(long, global = true, conflicts_with = "text")]
    pub json: bool,

    /// Force compact human-readable text output
    #[arg(long, global = true, conflicts_with = "json")]
    pub text: bool,

    /// Workspace team ID or name (only needed with multiple Slack workspaces)
    #[arg(long, global = true)]
    pub team: Option<String>,

    /// Hard-lock read-only mode (overrides --allow-write and SLACK_ALLOW_WRITE)
    #[arg(long, global = true)]
    pub read_only: bool,

    /// Explicitly enable write/mutating commands (blocked by default)
    #[arg(long, global = true)]
    pub allow_write: bool,

    /// Channel ID allowlist ('C1,C2') or negated denylist ('!C1,!C2') for writes
    #[arg(long, global = true)]
    pub allow_channels: Option<String>,

    /// Allow reading DMs and group DMs (blocked by default; also SLACK_ALLOW_DMS=1 or read_access.allow_dms)
    #[arg(long, global = true)]
    pub allow_dms: bool,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum SearchSort {
    Score,
    Timestamp,
}

impl SearchSort {
    fn as_str(self) -> &'static str {
        match self {
            SearchSort::Score => "score",
            SearchSort::Timestamp => "timestamp",
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub enum ChannelSort {
    Name,
    Popularity,
}

impl ChannelSort {
    fn as_str(self) -> &'static str {
        match self {
            ChannelSort::Name => "name",
            ChannelSort::Popularity => "popularity",
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub enum MessageContentType {
    Markdown,
    Plain,
}

impl MessageContentType {
    fn as_str(self) -> &'static str {
        match self {
            MessageContentType::Markdown => "markdown",
            MessageContentType::Plain => "plain",
        }
    }
}

#[derive(Subcommand)]
pub enum Commands {
    /// Verify local Slack desktop app session(s)
    Whoami,

    /// List Slack channels (joined by default, or all workspace channels with --all)
    Channels {
        /// List all workspace channels instead of only joined channels
        #[arg(long)]
        all: bool,
        /// Comma-separated channel types: public_channel,private_channel,im,mpim
        #[arg(long)]
        types: Option<String>,
        /// Shorthand to include direct messages and group DMs
        #[arg(long)]
        dms: bool,
        /// Case-insensitive substring filter
        #[arg(short, long)]
        filter: Option<String>,
        /// Comma-separated fields to filter against: name,topic,purpose
        #[arg(long, default_value = "name")]
        filter_targets: String,
        /// Sort order: name or popularity
        #[arg(long, value_enum, default_value_t = ChannelSort::Name)]
        sort: ChannelSort,
        /// Pagination cursor from previous call
        #[arg(long)]
        cursor: Option<String>,
        /// Bypass local channel cache
        #[arg(long)]
        refresh: bool,
        /// Max channels to return (1-999)
        #[arg(short, long, default_value_t = 100)]
        limit: usize,
    },

    /// Read messages from a channel or DM chronologically
    History {
        /// Channel ID (C.../G.../D...), #channel-name, channel-name, or @username
        channel: String,
        /// Only messages after this time (Slack ts, 30m, 6h, 7d, or YYYY-MM-DD at 00:00 UTC)
        #[arg(long)]
        since: Option<String>,
        /// Only messages before this time (Slack ts, 30m, 6h, 7d, or YYYY-MM-DD at 00:00 UTC)
        #[arg(long)]
        until: Option<String>,
        /// Max messages (1-200) or duration window (1d, 7d, 1w, 1m)
        #[arg(short, long, default_value = "30")]
        limit: String,
        /// Pagination cursor from previous call
        #[arg(long)]
        cursor: Option<String>,
        /// Include activity messages (channel_join, channel_leave, etc.)
        #[arg(long)]
        include_activity: bool,
        /// Include full raw Slack JSON per message
        #[arg(long)]
        raw: bool,
    },

    /// Read a Slack thread from a permalink URL or (<channel> <ts>)
    Thread {
        /// Slack message permalink URL, or channel ID / #channel-name / @username
        target: String,
        /// Thread parent timestamp (required unless target is a Slack permalink URL)
        ts: Option<String>,
        /// Only replies after this time
        #[arg(long)]
        since: Option<String>,
        /// Only replies before this time
        #[arg(long)]
        until: Option<String>,
        /// Max messages (1-200) or duration window (1d, 7d, 1w, 1m)
        #[arg(short, long, default_value = "100")]
        limit: String,
        /// Pagination cursor from previous call
        #[arg(long)]
        cursor: Option<String>,
        /// Include activity messages
        #[arg(long)]
        include_activity: bool,
        /// Include full raw Slack JSON per message
        #[arg(long)]
        raw: bool,
    },

    /// Search messages across accessible Slack channels and DMs
    Search {
        /// Search query or full Slack message permalink URL (optional if filters given)
        query: Option<String>,
        /// Restrict to channel ID or name
        #[arg(short, long)]
        channel: Option<String>,
        /// Restrict to DM or MPIM with user
        #[arg(long)]
        dm: Option<String>,
        /// Filter threads/DMs with a specific user
        #[arg(long)]
        with: Option<String>,
        /// Filter messages from a specific user
        #[arg(long)]
        from: Option<String>,
        /// Filter messages before date (YYYY-MM-DD, yesterday, '3 days ago', etc.; days are UTC)
        #[arg(long)]
        before: Option<String>,
        /// Filter messages after date (UTC day)
        #[arg(long)]
        after: Option<String>,
        /// Filter messages on exact date (UTC day)
        #[arg(long)]
        on: Option<String>,
        /// Filter messages during period (UTC days)
        #[arg(long)]
        during: Option<String>,
        /// Only include thread messages
        #[arg(long)]
        threads_only: bool,
        /// Sort order: score or timestamp
        #[arg(long, value_enum, default_value_t = SearchSort::Timestamp)]
        sort: SearchSort,
        /// Pagination cursor from previous call
        #[arg(long)]
        cursor: Option<String>,
        /// Max results (1-100)
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
        /// Include full raw Slack JSON per message
        #[arg(long)]
        raw: bool,
    },

    /// Get unread channels and messages (prioritized DMs > group DMs > partner > internal)
    Unreads {
        /// Return channel summary only without fetching message bodies
        #[arg(long)]
        summary: bool,
        /// Filter by type, comma-separated: all, dm, group_dm, partner, internal
        #[arg(long, default_value = "all")]
        types: String,
        /// Max unread channels to inspect
        #[arg(long, default_value_t = 50)]
        max_channels: usize,
        /// Max messages to fetch per unread channel
        #[arg(long, default_value_t = 10)]
        max_messages: usize,
        /// Only show channels with @mentions
        #[arg(long)]
        mentions_only: bool,
        /// Include muted channels
        #[arg(long)]
        include_muted: bool,
        /// Include full raw Slack JSON per message
        #[arg(long)]
        raw: bool,
    },

    /// Look up a Slack user by user ID
    User {
        /// Slack user ID (e.g. U01234567)
        id: String,
    },

    /// Search workspace users by name/email/handle/ID, or list all users
    Users {
        /// Search query (name, display name, handle, email, or user ID)
        query: Option<String>,
        /// List all workspace users instead of searching
        #[arg(long)]
        all: bool,
        /// Max users to return
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
    },

    /// Download a Slack file/attachment by file ID (F...)
    Download {
        /// Slack file ID (e.g. F01234567)
        file_id: String,
        /// Write downloaded bytes directly to this path
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// Maximum allowed file size in bytes (defaults to slack.toml max_file_bytes, 5 MiB)
        #[arg(long)]
        max_bytes: Option<u64>,
    },

    /// Read or manage Slack 'Save for Later' items
    Saved {
        #[command(subcommand)]
        action: SavedCommands,
    },

    /// List or manage Slack user groups (subteams)
    Usergroups {
        #[command(subcommand)]
        action: UsergroupCommands,
    },

    /// Post a message to a channel, DM, or thread (requires --allow-write --yes, or --dry-run)
    Send {
        /// Target channel ID, #channel-name, or @username
        channel: String,
        /// Message text
        #[arg(id = "message_text", value_name = "TEXT")]
        text: Option<String>,
        /// Reply in thread with this parent timestamp
        #[arg(long)]
        thread_ts: Option<String>,
        /// Content format: markdown or plain
        #[arg(long, value_enum, default_value_t = MessageContentType::Markdown)]
        content_type: MessageContentType,
        /// Raw Slack Block Kit JSON array (takes precedence over text rendering)
        #[arg(long)]
        blocks: Option<String>,
        /// Link unfurling policy: false (default), true, or comma-separated allowed domains
        #[arg(long, default_value = "false")]
        unfurl: String,
        /// Mark conversation as read after posting
        #[arg(long)]
        mark_read: bool,
        /// Resolve target and preview payload without sending
        #[arg(long)]
        dry_run: bool,
        /// Explicit confirmation required to actually send a message
        #[arg(long)]
        yes: bool,
    },

    /// Add an emoji reaction to a message (requires --allow-write)
    React {
        /// Permalink URL, or channel ID / #channel-name / @username
        target: String,
        /// Message timestamp (omit if target is a permalink URL; pass emoji as 2nd arg)
        ts_or_emoji: String,
        /// Emoji name without colons (when target is channel and 2nd arg is ts)
        emoji: Option<String>,
    },

    /// Remove an emoji reaction from a message (requires --allow-write)
    Unreact {
        /// Permalink URL, or channel ID / #channel-name / @username
        target: String,
        /// Message timestamp (omit if target is a permalink URL; pass emoji as 2nd arg)
        ts_or_emoji: String,
        /// Emoji name without colons (when target is channel and 2nd arg is ts)
        emoji: Option<String>,
    },

    /// Mark a channel or DM as read (requires --allow-write)
    Mark {
        /// Channel ID, #channel-name, or @username
        channel: String,
        /// Timestamp to mark up to (defaults to latest message)
        ts: Option<String>,
    },

    /// Join a public channel (requires --allow-write)
    Join {
        /// Channel ID or #channel-name
        channel: String,
    },

    /// Leave a channel, group conversation, or DM (requires --allow-write)
    Leave {
        /// Channel ID, #channel-name, or @username
        channel: String,
    },

    /// Inspect or initialize ~/.slack/slack.toml
    Config {
        #[command(subcommand)]
        action: ConfigCommands,
    },

    /// Check config, cache, Slack desktop storage, Keychain, and live session auth
    Doctor,

    /// Manage local channel/user cache files
    Cache {
        #[command(subcommand)]
        action: CacheCommands,
    },

    /// Print machine-readable JSON schema of commands, flags, safety policy, and exit codes
    Schema,
}

#[derive(Subcommand)]
pub enum CacheCommands {
    /// Remove all cached channel and user JSON files
    Clear,
}

#[derive(Subcommand)]
pub enum ConfigCommands {
    /// Create starter ~/.slack/slack.toml if missing
    Init,
    /// Show resolved paths and defaults
    Show,
    /// Print active slack.toml file path
    Path,
}

#[derive(Subcommand)]
pub enum SavedCommands {
    /// List saved items from Slack's 'Save for Later' panel
    List {
        /// Filter: saved, completed, or archived
        #[arg(long, default_value = "saved")]
        filter: String,
        /// Max items to return
        #[arg(short, long, default_value_t = 50)]
        limit: usize,
        /// Return metadata only without fetching message bodies
        #[arg(long)]
        summary: bool,
        /// Max messages per saved item (for threads)
        #[arg(long, default_value_t = 5)]
        max_messages_per_item: usize,
        /// Include raw Slack JSON per message
        #[arg(long)]
        raw: bool,
    },
    /// Update a saved item (requires --allow-write)
    Update {
        /// Channel/DM ID of the saved item
        item_id: String,
        /// Message timestamp
        ts: String,
        /// Mark state (e.g. completed)
        #[arg(long)]
        mark: Option<String>,
        /// Unix timestamp for due date (0 to clear)
        #[arg(long)]
        due: Option<i64>,
    },
    /// Clear all completed saved items (requires --allow-write)
    ClearCompleted,
}

#[derive(Subcommand)]
pub enum UsergroupCommands {
    /// List all user groups in the workspace
    List {
        /// Include member user IDs
        #[arg(long)]
        include_users: bool,
        /// Include disabled/archived groups
        #[arg(long)]
        include_disabled: bool,
    },
    /// List user groups you belong to
    Me,
    /// Create a new user group (requires --allow-write)
    Create {
        /// Display name
        name: String,
        /// @mention handle without @
        #[arg(long)]
        handle: Option<String>,
        /// Group description
        #[arg(long)]
        description: Option<String>,
        /// Comma-separated default channel IDs
        #[arg(long)]
        channels: Option<String>,
    },
    /// Update an existing user group's metadata (requires --allow-write)
    Update {
        /// User group ID (S...)
        usergroup_id: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        handle: Option<String>,
        #[arg(long)]
        description: Option<String>,
        #[arg(long)]
        channels: Option<String>,
    },
    /// Replace all members of a user group (requires --allow-write)
    SetMembers {
        /// User group ID (S...)
        usergroup_id: String,
        /// Comma-separated user IDs
        users: String,
    },
    /// Join a user group as the current user (requires --allow-write)
    Join {
        /// User group ID (S...)
        usergroup_id: String,
    },
    /// Leave a user group as the current user (requires --allow-write)
    Leave {
        /// User group ID (S...)
        usergroup_id: String,
    },
}

pub trait ClientFactory {
    fn discover_sessions(&self) -> Result<Vec<SlackSession>>;
    fn build_client(&self, session: SlackSession, policy: WritePolicy) -> SlackClient;

    fn discover_sessions_with_config(&self, _cfg: &AppConfig) -> Result<Vec<SlackSession>> {
        self.discover_sessions()
    }

    fn build_client_with_config(
        &self,
        session: SlackSession,
        policy: WritePolicy,
        _cfg: &AppConfig,
    ) -> SlackClient {
        self.build_client(session, policy)
    }
}

pub struct LiveClientFactory;

impl ClientFactory for LiveClientFactory {
    fn discover_sessions(&self) -> Result<Vec<SlackSession>> {
        discover_sessions()
    }

    fn build_client(&self, session: SlackSession, policy: WritePolicy) -> SlackClient {
        SlackClient::new(session, policy)
    }

    fn discover_sessions_with_config(&self, cfg: &AppConfig) -> Result<Vec<SlackSession>> {
        discover_sessions_with_root(
            cfg.paths.slack_data_dir.as_deref(),
            Duration::from_secs(cfg.defaults.http_timeout_secs),
        )
    }

    fn build_client_with_config(
        &self,
        session: SlackSession,
        policy: WritePolicy,
        cfg: &AppConfig,
    ) -> SlackClient {
        SlackClient::from_app_config(session, policy, cfg)
    }
}

pub fn use_json(cli: &Cli, stdout_is_tty: bool) -> bool {
    if cli.json {
        true
    } else if cli.text {
        false
    } else {
        !stdout_is_tty
    }
}

fn print_messages_text(out: &mut dyn Write, msgs: &[CleanMessage], show_channel: bool) {
    if msgs.is_empty() {
        let _ = writeln!(out, "(no messages)");
        return;
    }
    for m in msgs {
        let ch = if show_channel {
            match &m.channel_name {
                Some(name) if name.starts_with('#') || name.starts_with('@') => format!(" {name}"),
                Some(name) => format!(" #{name}"),
                None => format!(" {}", m.channel_id),
            }
        } else {
            String::new()
        };
        let replies = if m.reply_count > 0 {
            format!(" [{} replies]", m.reply_count)
        } else {
            String::new()
        };
        let _ = writeln!(
            out,
            "[{}{} @{}]{}  (ts={})",
            m.iso, ch, m.author, replies, m.ts
        );
        for line in m.text.lines() {
            let _ = writeln!(out, "  {line}");
        }
        if !m.files.is_empty() {
            let _ = writeln!(out, "  files: {}", m.files.join(", "));
        }
        if !m.reactions.is_empty() {
            let _ = writeln!(out, "  reactions: {}", m.reactions.join(" "));
        }
    }
}

fn resolve_reaction_target(
    target: &str,
    ts_or_emoji: &str,
    emoji: Option<&str>,
) -> Result<(String, String, String)> {
    if let Some((ch, msg_ts, _)) = parse_permalink(target) {
        return Ok((ch, msg_ts, ts_or_emoji.to_string()));
    }
    let emo = emoji.ok_or_else(|| {
        SlackError::usage(
            "missing <EMOJI> argument",
            Some("Pass '<permalink> <emoji>' or '<channel> <ts> <emoji>'.".into()),
        )
    })?;
    Ok((target.to_string(), ts_or_emoji.to_string(), emo.to_string()))
}

pub fn execute_with_factory(
    cli: &Cli,
    policy: WritePolicy,
    read_policy: ReadPolicy,
    json_mode: bool,
    factory: &dyn ClientFactory,
    out: &mut dyn Write,
) -> Result<()> {
    let cfg = AppConfig::load()?;
    execute_with_config(cli, &cfg, policy, read_policy, json_mode, factory, out)
}

pub fn execute_with_config(
    cli: &Cli,
    cfg: &AppConfig,
    policy: WritePolicy,
    read_policy: ReadPolicy,
    json_mode: bool,
    factory: &dyn ClientFactory,
    out: &mut dyn Write,
) -> Result<()> {
    let effective_team = cli.team.as_deref().or(cfg.defaults.team.as_deref());
    let make_client = || -> Result<SlackClient> {
        let sessions = factory.discover_sessions_with_config(cfg)?;
        let session = select_session_from(sessions, effective_team)?;
        let mut client = factory.build_client_with_config(session, policy.clone(), cfg);
        client.read_policy = read_policy.clone();
        Ok(client)
    };

    match &cli.command {
        Commands::Schema => print_schema(out),
        Commands::Cache { action } => match action {
            CacheCommands::Clear => {
                let removed = crate::client::clear_cache(&cfg.paths.cache_dir)?;
                if json_mode {
                    let _ = writeln!(
                        out,
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "cache_dir": cfg.paths.cache_dir.display().to_string(),
                            "removed": removed,
                        }))
                        .unwrap()
                    );
                } else {
                    let _ = writeln!(
                        out,
                        "cleared {removed} cache file(s) from {}",
                        cfg.paths.cache_dir.display()
                    );
                }
            }
        },
        Commands::Config { action } => match action {
            ConfigCommands::Init => {
                let (path, created) = cfg.init_config_file()?;
                if json_mode {
                    let _ = writeln!(
                        out,
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "path": path.to_string_lossy(),
                            "created": created,
                        }))
                        .unwrap()
                    );
                } else if created {
                    let _ = writeln!(out, "created {}", path.display());
                } else {
                    let _ = writeln!(out, "exists  {}", path.display());
                }
            }
            ConfigCommands::Path => {
                if json_mode {
                    let _ = writeln!(
                        out,
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "path": cfg.paths.config_file.to_string_lossy(),
                            "exists": cfg.paths.config_file.exists(),
                        }))
                        .unwrap()
                    );
                } else {
                    let _ = writeln!(out, "{}", cfg.paths.config_file.display());
                }
            }
            ConfigCommands::Show => {
                if json_mode {
                    let _ = writeln!(out, "{}", serde_json::to_string_pretty(cfg).unwrap());
                } else {
                    let _ = writeln!(
                        out,
                        "config_file:    {} (loaded={})",
                        cfg.paths.config_file.display(),
                        cfg.config_loaded
                    );
                    let _ = writeln!(out, "slack_home:       {}", cfg.paths.slack_home.display());
                    let _ = writeln!(out, "cache_dir:      {}", cfg.paths.cache_dir.display());
                    let _ = writeln!(
                        out,
                        "slack_data_dir: {}",
                        cfg.paths
                            .slack_data_dir
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| "(auto-detect macOS Slack)".into())
                    );
                    let _ = writeln!(
                        out,
                        "defaults:       team={} channel_ttl={}s user_ttl={}s max_file_bytes={} retries={} timeout={}s read_only={}",
                        cfg.defaults.team.as_deref().unwrap_or("(auto)"),
                        cfg.defaults.channel_cache_ttl_secs,
                        cfg.defaults.user_cache_ttl_secs,
                        cfg.defaults.max_file_bytes,
                        cfg.defaults.max_retries,
                        cfg.defaults.http_timeout_secs,
                        cfg.defaults.read_only,
                    );
                    let _ = writeln!(
                        out,
                        "read_access:    allow_dms={} private_channels=[{}] external_channels=[{}]",
                        cfg.read_access.allow_dms,
                        cfg.read_access.private_channels.join(", "),
                        cfg.read_access.external_channels.join(", "),
                    );
                }
            }
        },
        Commands::Doctor => {
            let user_home = std::env::var_os("HOME").map(PathBuf::from);
            let sessions_res = factory.discover_sessions_with_config(cfg);
            let report = doctor::run_doctor(
                cfg,
                &policy,
                &read_policy,
                user_home.as_deref(),
                &MACOS_SLACK_KEYCHAIN,
                sessions_res,
            );
            print_doctor_report(&report, json_mode, out)?;
        }
        Commands::Whoami => {
            let sessions = factory.discover_sessions_with_config(cfg)?;
            if json_mode {
                let _ = writeln!(out, "{}", serde_json::to_string_pretty(&sessions).unwrap());
            } else {
                for s in sessions {
                    let _ = writeln!(out, "{}  {} (@{})  {}", s.team_id, s.team, s.user, s.url);
                }
            }
        }
        Commands::Channels {
            all,
            types,
            dms,
            filter,
            filter_targets,
            sort,
            cursor,
            refresh,
            limit,
        } => {
            let effective_types = match types.as_deref() {
                Some(t) => t,
                None if *dms => "public_channel,private_channel,mpim,im",
                None => "public_channel,private_channel",
            };
            let mut client = make_client()?;
            let page = client.list_channels(ListChannelsOpts {
                all: *all,
                types: effective_types,
                filter: filter.as_deref(),
                filter_targets,
                sort: sort.as_str(),
                cursor: cursor.as_deref(),
                limit: *limit,
                refresh: *refresh,
            })?;
            if json_mode {
                let _ = writeln!(out, "{}", serde_json::to_string_pretty(&page).unwrap());
            } else {
                for c in &page.channels {
                    let display = if c.is_im {
                        c.name.clone()
                    } else if c.private {
                        format!("priv:{}", c.name)
                    } else {
                        format!("#{}", c.name)
                    };
                    let _ = writeln!(out, "{}  {}", c.id, display);
                }
                if let Some(cur) = &page.next_cursor {
                    let _ = writeln!(
                        out,
                        "... ({} more; pass --cursor {cur})",
                        page.total.saturating_sub(page.returned)
                    );
                }
            }
        }
        Commands::History {
            channel,
            since,
            until,
            limit,
            cursor,
            include_activity,
            raw,
        } => {
            let now = now_unix_secs();
            let since_ts = match since {
                Some(s) => Some(parse_time_arg(s, now)?),
                None => None,
            };
            let until_ts = match until {
                Some(s) => Some(parse_time_arg(s, now)?),
                None => None,
            };
            let mut client = make_client()?;
            let page = client.history(HistoryOpts {
                channel,
                since: since_ts.as_deref(),
                until: until_ts.as_deref(),
                limit,
                cursor: cursor.as_deref(),
                include_activity: *include_activity,
                raw: *raw,
            })?;
            if json_mode {
                let _ = writeln!(out, "{}", serde_json::to_string_pretty(&page).unwrap());
            } else {
                print_messages_text(out, &page.messages, false);
                if let Some(cur) = &page.next_cursor {
                    let _ = writeln!(out, "(more messages; pass --cursor {cur})");
                }
            }
        }
        Commands::Thread {
            target,
            ts,
            since,
            until,
            limit,
            cursor,
            include_activity,
            raw,
        } => {
            let (channel_arg, thread_ts) =
                if let Some((ch, msg_ts, parent_ts)) = parse_permalink(target) {
                    (ch, parent_ts.unwrap_or(msg_ts))
                } else {
                    let ts_val = ts.as_deref().ok_or_else(|| {
                        SlackError::usage(
                            "missing thread timestamp <TS>",
                            Some("Pass either a Slack permalink URL or '<channel> <ts>'.".into()),
                        )
                    })?;
                    (target.clone(), ts_val.to_string())
                };
            let now = now_unix_secs();
            let since_ts = match since {
                Some(s) => Some(parse_time_arg(s, now)?),
                None => None,
            };
            let until_ts = match until {
                Some(s) => Some(parse_time_arg(s, now)?),
                None => None,
            };
            let mut client = make_client()?;
            let page = client.thread(ThreadOpts {
                channel: &channel_arg,
                ts: &thread_ts,
                since: since_ts.as_deref(),
                until: until_ts.as_deref(),
                limit,
                cursor: cursor.as_deref(),
                include_activity: *include_activity,
                raw: *raw,
            })?;
            if json_mode {
                let _ = writeln!(
                    out,
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "count": page.count,
                        "thread_ts": thread_ts,
                        "next_cursor": page.next_cursor,
                        "messages": page.messages,
                    }))
                    .unwrap()
                );
            } else {
                print_messages_text(out, &page.messages, false);
                if let Some(cur) = &page.next_cursor {
                    let _ = writeln!(out, "(more replies; pass --cursor {cur})");
                }
            }
        }
        Commands::Search {
            query,
            channel,
            dm,
            with,
            from,
            before,
            after,
            on,
            during,
            threads_only,
            sort,
            cursor,
            limit,
            raw,
        } => {
            let mut client = make_client()?;
            let page = client.search(SearchOpts {
                query: query.as_deref(),
                channel: channel.as_deref(),
                dm: dm.as_deref(),
                with_user: with.as_deref(),
                from_user: from.as_deref(),
                before: before.as_deref(),
                after: after.as_deref(),
                on: on.as_deref(),
                during: during.as_deref(),
                threads_only: *threads_only,
                sort: sort.as_str(),
                cursor: cursor.as_deref(),
                limit: *limit,
                raw: *raw,
            })?;
            if json_mode {
                let _ = writeln!(out, "{}", serde_json::to_string_pretty(&page).unwrap());
            } else {
                let _ = writeln!(out, "Showing {} of {} matches:", page.returned, page.total);
                print_messages_text(out, &page.messages, true);
                if let Some(cur) = &page.next_cursor {
                    let _ = writeln!(out, "(more matches; pass --cursor {cur})");
                }
                if page.hidden_by_read_policy > 0 {
                    let _ = writeln!(
                        out,
                        "({} hidden by read policy)",
                        page.hidden_by_read_policy
                    );
                }
            }
        }
        Commands::Unreads {
            summary,
            types,
            max_channels,
            max_messages,
            mentions_only,
            include_muted,
            raw,
        } => {
            let mut client = make_client()?;
            let res = client.unreads(UnreadsOpts {
                include_messages: !*summary,
                channel_types: types,
                max_channels: *max_channels,
                max_messages_per_channel: *max_messages,
                mentions_only: *mentions_only,
                include_muted: *include_muted,
                raw: *raw,
            })?;
            if json_mode {
                let _ = writeln!(out, "{}", serde_json::to_string_pretty(&res).unwrap());
            } else {
                if let Some(msgs) = &res.messages {
                    print_messages_text(out, msgs, true);
                } else if res.unread_channels.is_empty() {
                    let _ = writeln!(out, "(no unread channels)");
                } else {
                    for uc in &res.unread_channels {
                        let _ = writeln!(
                            out,
                            "{}  {}  [{}]  unread={}{} mentions={}",
                            uc.channel_id,
                            uc.channel_name,
                            uc.channel_type,
                            uc.unread_count,
                            if uc.unread_count_capped { "+" } else { "" },
                            uc.mention_count
                        );
                    }
                }
                if res.hidden_by_read_policy > 0 {
                    let _ = writeln!(out, "({} hidden by read policy)", res.hidden_by_read_policy);
                }
            }
        }
        Commands::User { id } => {
            let mut client = make_client()?;
            let user = client.try_lookup_user(id)?;
            client.flush_user_cache();
            if json_mode {
                let _ = writeln!(out, "{}", serde_json::to_string_pretty(&user).unwrap());
            } else {
                let _ = writeln!(out, "{}  @{}  ({})", user.id, user.handle, user.real_name);
            }
        }
        Commands::Users { query, all, limit } => {
            let mut client = make_client()?;
            let users = if *all {
                client.list_users(*limit)?
            } else {
                let q = query.as_deref().ok_or_else(|| {
                    SlackError::usage(
                        "missing search query",
                        Some("Pass a query (name/email/handle/ID) or pass --all.".into()),
                    )
                })?;
                client.search_users(q, *limit)?
            };
            if json_mode {
                let _ = writeln!(
                    out,
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "count": users.len(),
                        "users": users,
                    }))
                    .unwrap()
                );
            } else if users.is_empty() {
                let _ = writeln!(out, "(no users)");
            } else {
                for u in &users {
                    let dm = u
                        .dm_channel_id
                        .as_deref()
                        .map(|d| format!("  dm={d}"))
                        .unwrap_or_default();
                    let _ = writeln!(out, "{}  @{}  ({}){}", u.id, u.handle, u.real_name, dm);
                }
            }
        }
        Commands::Download {
            file_id,
            out: out_path,
            max_bytes,
        } => {
            let mut client = make_client()?;
            let effective_max = max_bytes.unwrap_or(cfg.defaults.max_file_bytes);
            let file = client.download_file(file_id, effective_max)?;
            if let Some(dest) = out_path {
                fs::write(dest, &file.raw_bytes).map_err(|e| {
                    SlackError::general(format!("failed to write {}: {e}", dest.display()))
                })?;
                if json_mode {
                    let _ = writeln!(
                        out,
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "file_id": file.file_id,
                            "filename": file.filename,
                            "mimetype": file.mimetype,
                            "size": file.size,
                            "saved_to": dest.display().to_string(),
                        }))
                        .unwrap()
                    );
                } else {
                    let _ = writeln!(
                        out,
                        "Saved {} ({} bytes, {}) to {}",
                        file.filename,
                        file.size,
                        file.mimetype,
                        dest.display()
                    );
                }
            } else if json_mode {
                let _ = writeln!(out, "{}", serde_json::to_string_pretty(&file).unwrap());
            } else {
                let _ = writeln!(
                    out,
                    "{}  {}  ({} bytes, {}, encoding={})",
                    file.file_id, file.filename, file.size, file.mimetype, file.encoding
                );
                let _ = writeln!(out, "{}", file.content);
            }
        }
        Commands::Saved { action } => {
            let mut client = make_client()?;
            match action {
                SavedCommands::List {
                    filter,
                    limit,
                    summary,
                    max_messages_per_item,
                    raw,
                } => {
                    let res = client.saved_list(SavedListOpts {
                        filter,
                        limit: *limit,
                        include_messages: !*summary,
                        max_messages_per_item: *max_messages_per_item,
                        raw: *raw,
                    })?;
                    if json_mode {
                        let _ = writeln!(out, "{}", serde_json::to_string_pretty(&res).unwrap());
                    } else {
                        if let Some(msgs) = &res.messages {
                            print_messages_text(out, msgs, true);
                        } else if res.items.is_empty() {
                            let _ = writeln!(out, "(no saved items)");
                        } else {
                            for it in &res.items {
                                let _ = writeln!(
                                    out,
                                    "{}  {}  ts={}  state={}",
                                    it.item_id, it.channel_name, it.ts, it.state
                                );
                            }
                        }
                        if res.hidden_by_read_policy > 0 {
                            let _ = writeln!(
                                out,
                                "({} hidden by read policy)",
                                res.hidden_by_read_policy
                            );
                        }
                    }
                }
                SavedCommands::Update {
                    item_id,
                    ts,
                    mark,
                    due,
                } => {
                    let res = client.saved_update(item_id, ts, mark.as_deref(), *due)?;
                    if json_mode {
                        let _ = writeln!(out, "{}", serde_json::to_string_pretty(&res).unwrap());
                    } else {
                        let _ = writeln!(out, "{}", res.message);
                    }
                }
                SavedCommands::ClearCompleted => {
                    let res = client.saved_clear_completed()?;
                    if json_mode {
                        let _ = writeln!(out, "{}", serde_json::to_string_pretty(&res).unwrap());
                    } else {
                        let _ = writeln!(out, "{}", res.message);
                    }
                }
            }
        }
        Commands::Usergroups { action } => {
            let mut client = make_client()?;
            match action {
                UsergroupCommands::List {
                    include_users,
                    include_disabled,
                } => {
                    let groups = client.usergroups_list(*include_users, *include_disabled)?;
                    if json_mode {
                        let _ = writeln!(out, "{}", serde_json::to_string_pretty(&groups).unwrap());
                    } else if groups.is_empty() {
                        let _ = writeln!(out, "(no usergroups)");
                    } else {
                        for g in &groups {
                            let _ = writeln!(
                                out,
                                "{}  @{}  {} ({} users)",
                                g.id, g.handle, g.name, g.user_count
                            );
                        }
                    }
                }
                UsergroupCommands::Me => {
                    let groups = client.usergroups_me_list()?;
                    if json_mode {
                        let _ = writeln!(out, "{}", serde_json::to_string_pretty(&groups).unwrap());
                    } else if groups.is_empty() {
                        let _ = writeln!(out, "(no usergroups)");
                    } else {
                        for g in &groups {
                            let _ = writeln!(
                                out,
                                "{}  @{}  {} ({} users)",
                                g.id, g.handle, g.name, g.user_count
                            );
                        }
                    }
                }
                UsergroupCommands::Create {
                    name,
                    handle,
                    description,
                    channels,
                } => {
                    let g = client.usergroups_create(
                        name,
                        handle.as_deref(),
                        description.as_deref(),
                        channels.as_deref(),
                    )?;
                    if json_mode {
                        let _ = writeln!(out, "{}", serde_json::to_string_pretty(&g).unwrap());
                    } else {
                        let _ = writeln!(out, "Created {}  @{}  ({})", g.id, g.handle, g.name);
                    }
                }
                UsergroupCommands::Update {
                    usergroup_id,
                    name,
                    handle,
                    description,
                    channels,
                } => {
                    let g = client.usergroups_update(
                        usergroup_id,
                        name.as_deref(),
                        handle.as_deref(),
                        description.as_deref(),
                        channels.as_deref(),
                    )?;
                    if json_mode {
                        let _ = writeln!(out, "{}", serde_json::to_string_pretty(&g).unwrap());
                    } else {
                        let _ = writeln!(out, "Updated {}  @{}  ({})", g.id, g.handle, g.name);
                    }
                }
                UsergroupCommands::SetMembers {
                    usergroup_id,
                    users,
                } => {
                    let g = client.usergroups_set_members(usergroup_id, users)?;
                    if json_mode {
                        let _ = writeln!(out, "{}", serde_json::to_string_pretty(&g).unwrap());
                    } else {
                        let _ =
                            writeln!(out, "Updated members of {} ({} users)", g.id, g.user_count);
                    }
                }
                UsergroupCommands::Join { usergroup_id } => {
                    let res = client.usergroups_me_membership(usergroup_id, true)?;
                    if json_mode {
                        let _ = writeln!(out, "{}", serde_json::to_string_pretty(&res).unwrap());
                    } else {
                        let _ = writeln!(out, "{}", res.message);
                    }
                }
                UsergroupCommands::Leave { usergroup_id } => {
                    let res = client.usergroups_me_membership(usergroup_id, false)?;
                    if json_mode {
                        let _ = writeln!(out, "{}", serde_json::to_string_pretty(&res).unwrap());
                    } else {
                        let _ = writeln!(out, "{}", res.message);
                    }
                }
            }
        }
        Commands::Send {
            channel,
            text,
            thread_ts,
            content_type,
            blocks,
            unfurl,
            mark_read,
            dry_run,
            yes,
        } => {
            let mut client = make_client()?;
            let res = client.send_message(SendOpts {
                channel,
                text: text.as_deref(),
                thread_ts: thread_ts.as_deref(),
                content_type: content_type.as_str(),
                blocks_json: blocks.as_deref(),
                unfurl,
                mark_read: *mark_read,
                dry_run: *dry_run,
                confirmed: *yes,
            })?;
            if json_mode {
                let _ = writeln!(out, "{}", serde_json::to_string_pretty(&res).unwrap());
            } else if res.dry_run {
                let _ = writeln!(
                    out,
                    "[dry-run] would send to {} (unfurl={}): {}",
                    res.channel_id, res.unfurl, res.text
                );
            } else {
                let _ = writeln!(
                    out,
                    "Sent message to {} (ts={})",
                    res.channel_id,
                    res.ts.as_deref().unwrap_or("")
                );
            }
        }
        Commands::React {
            target,
            ts_or_emoji,
            emoji,
        } => {
            let (ch, ts, emo) = resolve_reaction_target(target, ts_or_emoji, emoji.as_deref())?;
            let mut client = make_client()?;
            let res = client.add_reaction(&ch, &ts, &emo)?;
            if json_mode {
                let _ = writeln!(out, "{}", serde_json::to_string_pretty(&res).unwrap());
            } else {
                let _ = writeln!(out, "{}", res.message);
            }
        }
        Commands::Unreact {
            target,
            ts_or_emoji,
            emoji,
        } => {
            let (ch, ts, emo) = resolve_reaction_target(target, ts_or_emoji, emoji.as_deref())?;
            let mut client = make_client()?;
            let res = client.remove_reaction(&ch, &ts, &emo)?;
            if json_mode {
                let _ = writeln!(out, "{}", serde_json::to_string_pretty(&res).unwrap());
            } else {
                let _ = writeln!(out, "{}", res.message);
            }
        }
        Commands::Mark { channel, ts } => {
            let mut client = make_client()?;
            let res = client.mark_conversation(channel, ts.as_deref())?;
            if json_mode {
                let _ = writeln!(out, "{}", serde_json::to_string_pretty(&res).unwrap());
            } else {
                let _ = writeln!(out, "{}", res.message);
            }
        }
        Commands::Join { channel } => {
            let mut client = make_client()?;
            let res = client.join_channel(channel)?;
            if json_mode {
                let _ = writeln!(out, "{}", serde_json::to_string_pretty(&res).unwrap());
            } else {
                let _ = writeln!(out, "{}", res.message);
            }
        }
        Commands::Leave { channel } => {
            let mut client = make_client()?;
            let res = client.leave_channel(channel)?;
            if json_mode {
                let _ = writeln!(out, "{}", serde_json::to_string_pretty(&res).unwrap());
            } else {
                let _ = writeln!(out, "{}", res.message);
            }
        }
    }
    Ok(())
}

fn print_doctor_report(report: &DoctorReport, json_mode: bool, out: &mut dyn Write) -> Result<()> {
    if json_mode {
        let _ = writeln!(out, "{}", serde_json::to_string_pretty(report).unwrap());
    } else {
        for c in &report.checks {
            let tag = match c.status {
                CheckStatus::Ok => "OK   ",
                CheckStatus::Warn => "WARN ",
                CheckStatus::Error => "ERROR",
            };
            let _ = writeln!(out, "{tag}  {:<16} {}", c.name, c.detail);
            if let Some(hint) = &c.hint {
                let _ = writeln!(out, "       hint: {hint}");
            }
        }
        let _ = writeln!(
            out,
            "summary: {} error(s), {} warning(s)",
            report.error_count, report.warn_count
        );
    }
    if !report.ok {
        return Err(SlackError::general(format!(
            "doctor found {} error(s)",
            report.error_count
        )));
    }
    Ok(())
}

fn print_schema(out: &mut dyn Write) {
    let _ = writeln!(
        out,
        "{}",
        serde_json::to_string_pretty(&schema_json()).unwrap()
    );
}

pub fn run_cli(
    args: Vec<OsString>,
    stdout_is_tty: bool,
    factory: &dyn ClientFactory,
    out: &mut dyn Write,
    err_out: &mut dyn Write,
) -> u8 {
    run_cli_with_env(
        args,
        stdout_is_tty,
        &ConfigEnv::from_process(),
        factory,
        out,
        err_out,
    )
}

pub fn run_cli_with_env(
    args: Vec<OsString>,
    stdout_is_tty: bool,
    env: &ConfigEnv,
    factory: &dyn ClientFactory,
    out: &mut dyn Write,
    err_out: &mut dyn Write,
) -> u8 {
    let cli = match Cli::try_parse_from(args) {
        Ok(c) => c,
        Err(err) => {
            if err.use_stderr() {
                let _ = write!(err_out, "{err}");
                return 2;
            }
            let _ = write!(out, "{err}");
            return 0;
        }
    };
    let json_mode = use_json(&cli, stdout_is_tty);
    // schema and doctor must work with a broken slack.toml: schema needs no
    // config, and doctor reports the config error as a failed check.
    if matches!(cli.command, Commands::Schema) {
        print_schema(out);
        return 0;
    }
    let cfg = match AppConfig::load_from_env(env) {
        Ok(c) => c,
        Err(err) => {
            if matches!(cli.command, Commands::Doctor) {
                // The report always fails here; the config error below is the exit reason.
                let _ = print_doctor_report(&doctor::config_error_report(&err), json_mode, out);
            }
            render_error(&err, json_mode, err_out);
            return (err.code as u8).max(1);
        }
    };
    let policy = WritePolicy::from_env_and_defaults(
        cli.read_only,
        cli.allow_write,
        cli.allow_channels.as_deref(),
        cfg.defaults.read_only,
        cfg.defaults.allow_channels.as_deref(),
    );
    if let Err(err) = policy.validate() {
        render_error(&err, json_mode, err_out);
        return (err.code as u8).max(1);
    }
    let read_policy = match ReadPolicy::from_env_and_config(
        cli.allow_dms,
        cfg.read_access.allow_dms,
        &cfg.read_access.private_channels,
        &cfg.read_access.external_channels,
    ) {
        Ok(rp) => rp,
        Err(err) => {
            render_error(&err, json_mode, err_out);
            return (err.code as u8).max(1);
        }
    };
    match execute_with_config(&cli, &cfg, policy, read_policy, json_mode, factory, out) {
        Ok(()) => 0,
        Err(err) => {
            render_error(&err, json_mode, err_out);
            (err.code as u8).max(1)
        }
    }
}

fn render_error(err: &SlackError, json_mode: bool, err_out: &mut dyn Write) {
    if json_mode {
        let _ = writeln!(
            err_out,
            "{}",
            serde_json::to_string_pretty(&json!({
                "code": err.code,
                "error": err.message,
                "hint": err.hint,
            }))
            .unwrap()
        );
    } else {
        let _ = writeln!(err_out, "error: {}", err.message);
        if let Some(hint) = &err.hint {
            let _ = writeln!(err_out, "hint:  {hint}");
        }
    }
}
