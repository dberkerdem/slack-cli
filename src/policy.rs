use crate::error::{Result, SlackError};

/// Defense-in-depth write policy.
///
/// Defaults to strictly read-only. Mutating operations require explicit opt-in
/// (`--allow-write` or `SLACK_ALLOW_WRITE=1`), and `--read-only` / `SLACK_READ_ONLY=1`
/// unconditionally overrides every allow flag. Message sending additionally
/// requires per-invocation `--yes` confirmation.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct WritePolicy {
    pub read_only: bool,
    pub allow_write: bool,
    pub allowed_channels: Option<String>,
}

pub fn is_truthy(val: Option<&str>) -> bool {
    matches!(
        val.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

impl WritePolicy {
    pub fn from_flags_and_env(
        cli_read_only: bool,
        cli_allow_write: bool,
        cli_allow_channels: Option<&str>,
        env_read_only: Option<&str>,
        env_allow_write: Option<&str>,
        env_allow_channels: Option<&str>,
    ) -> Self {
        let read_only = cli_read_only || is_truthy(env_read_only);
        let allow_write = !read_only && (cli_allow_write || is_truthy(env_allow_write));
        let allowed_channels = cli_allow_channels
            .or(env_allow_channels)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        Self {
            read_only,
            allow_write,
            allowed_channels,
        }
    }

    pub fn from_env(
        cli_read_only: bool,
        cli_allow_write: bool,
        cli_allow_channels: Option<&str>,
    ) -> Self {
        Self::from_env_and_defaults(
            cli_read_only,
            cli_allow_write,
            cli_allow_channels,
            false,
            None,
        )
    }

    pub fn from_env_and_defaults(
        cli_read_only: bool,
        cli_allow_write: bool,
        cli_allow_channels: Option<&str>,
        cfg_read_only: bool,
        cfg_allow_channels: Option<&str>,
    ) -> Self {
        let env_ro = std::env::var("SLACK_READ_ONLY").ok();
        let env_aw = std::env::var("SLACK_ALLOW_WRITE").ok();
        let env_ac = std::env::var("SLACK_ALLOWED_CHANNELS").ok();
        Self::from_flags_and_env(
            cli_read_only || cfg_read_only,
            cli_allow_write,
            cli_allow_channels
                .or(env_ac.as_deref())
                .or(cfg_allow_channels),
            env_ro.as_deref(),
            env_aw.as_deref(),
            None,
        )
    }

    pub fn check_write(&self, action: &str) -> Result<()> {
        if self.read_only {
            return Err(SlackError::write_blocked(
                format!("refusing to {action}: CLI is locked in --read-only mode"),
                Some("Remove --read-only / unset SLACK_READ_ONLY and pass --allow-write.".into()),
            ));
        }
        if !self.allow_write {
            return Err(SlackError::write_blocked(
                format!("refusing to {action}: write operations are disabled by default"),
                Some("Pass --allow-write (or set SLACK_ALLOW_WRITE=1) to enable writes.".into()),
            ));
        }
        Ok(())
    }

    pub fn is_channel_allowed(&self, channel_id: &str) -> bool {
        let Some(cfg) = self.allowed_channels.as_deref() else {
            return true;
        };
        if cfg.eq_ignore_ascii_case("true") || cfg == "1" {
            return true;
        }
        let items: Vec<&str> = cfg
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if items.is_empty() {
            return true;
        }
        let is_negated = items[0].starts_with('!');
        for item in items {
            if is_negated {
                if item.trim_start_matches('!') == channel_id {
                    return false;
                }
            } else if item == channel_id {
                return true;
            }
        }
        is_negated
    }

    pub fn check_channel_write(&self, action: &str, channel_id: &str) -> Result<()> {
        self.check_write(action)?;
        if !self.is_channel_allowed(channel_id) {
            return Err(SlackError::write_blocked(
                format!(
                    "refusing to {action} in channel '{channel_id}': blocked by channel policy"
                ),
                Some(
                    "Update --allow-channels or SLACK_ALLOWED_CHANNELS to permit this channel."
                        .into(),
                ),
            ));
        }
        Ok(())
    }

    pub fn check_send(&self, channel_id: &str, confirmed: bool) -> Result<()> {
        self.check_channel_write("send message", channel_id)?;
        if !confirmed {
            return Err(SlackError::write_blocked(
                format!(
                    "refusing to send message to '{channel_id}' without explicit --yes confirmation"
                ),
                Some("Preview first with --dry-run, or pass --allow-write --yes to send.".into()),
            ));
        }
        Ok(())
    }
}
