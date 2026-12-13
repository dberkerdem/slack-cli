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
    pub channel_rules: Vec<String>,
}

pub fn is_truthy(val: Option<&str>) -> bool {
    matches!(
        val.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

fn is_allow_all(rule: &str) -> bool {
    rule.eq_ignore_ascii_case("true") || rule == "1"
}

fn is_channel_id(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some('C' | 'D' | 'G'))
        && s.len() > 1
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

/// Rejects rules that would silently match nothing: items that are not
/// channel IDs (names, `#name`, lowercase) and lists mixing `!` and plain items.
pub fn validate_channel_rule(rule: &str) -> Result<()> {
    let rule = rule.trim();
    if is_allow_all(rule) {
        return Ok(());
    }
    let items: Vec<&str> = rule
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let negated = items.iter().filter(|i| i.starts_with('!')).count();
    if negated != 0 && negated != items.len() {
        return Err(SlackError::usage(
            format!("channel rule '{rule}' mixes allow and '!' deny items"),
            Some("Use only IDs (allowlist) or only !IDs (denylist).".into()),
        ));
    }
    if let Some(bad) = items
        .iter()
        .find(|i| !is_channel_id(i.trim_start_matches('!')))
    {
        return Err(SlackError::usage(
            format!("channel rule item '{bad}' is not a channel ID"),
            Some("Use uppercase channel IDs like C0123ABCD, not names.".into()),
        ));
    }
    Ok(())
}

fn rule_allows_channel(rule: &str, channel_id: &str) -> bool {
    if is_allow_all(rule) {
        return true;
    }
    let items: Vec<&str> = rule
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

impl WritePolicy {
    pub fn from_flags_and_env(
        cli_read_only: bool,
        cli_allow_write: bool,
        cli_allow_channels: Option<&str>,
        env_read_only: Option<&str>,
        env_allow_write: Option<&str>,
        env_allow_channels: Option<&str>,
    ) -> Self {
        Self::from_sources(
            cli_read_only,
            cli_allow_write,
            cli_allow_channels,
            env_read_only,
            env_allow_write,
            env_allow_channels,
            false,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn from_sources(
        cli_read_only: bool,
        cli_allow_write: bool,
        cli_allow_channels: Option<&str>,
        env_read_only: Option<&str>,
        env_allow_write: Option<&str>,
        env_allow_channels: Option<&str>,
        cfg_read_only: bool,
        cfg_allow_channels: Option<&str>,
    ) -> Self {
        let read_only = cli_read_only || cfg_read_only || is_truthy(env_read_only);
        let allow_write = !read_only && (cli_allow_write || is_truthy(env_allow_write));
        // Intersect all non-empty channel rules (config, env, CLI) so flags/env
        // can only narrow a config restriction, never widen or clear it.
        let mut channel_rules = Vec::new();
        for src in [cfg_allow_channels, env_allow_channels, cli_allow_channels] {
            if let Some(s) = src.map(str::trim).filter(|s| !s.is_empty()) {
                channel_rules.push(s.to_string());
            }
        }
        let allowed_channels = if channel_rules.is_empty() {
            None
        } else {
            Some(channel_rules.join(" & "))
        };
        Self {
            read_only,
            allow_write,
            allowed_channels,
            channel_rules,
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
        Self::from_sources(
            cli_read_only,
            cli_allow_write,
            cli_allow_channels,
            env_ro.as_deref(),
            env_aw.as_deref(),
            env_ac.as_deref(),
            cfg_read_only,
            cfg_allow_channels,
        )
    }

    pub fn validate(&self) -> Result<()> {
        self.channel_rules
            .iter()
            .try_for_each(|r| validate_channel_rule(r))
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
        if !self.channel_rules.is_empty() {
            return self
                .channel_rules
                .iter()
                .all(|rule| rule_allows_channel(rule, channel_id));
        }
        let Some(cfg) = self.allowed_channels.as_deref() else {
            return true;
        };
        rule_allows_channel(cfg, channel_id)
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

/// Name allowlist for one conversation class (`"*"` or full-name regexes).
#[derive(Debug, Clone, Default)]
pub struct ChannelNameRules {
    allow_all: bool,
    patterns: Vec<regex::Regex>,
    entries: Vec<String>,
}

impl ChannelNameRules {
    /// `key` is the config key name, used only in the error message.
    pub fn parse(key: &str, entries: &[String]) -> Result<Self> {
        let mut allow_all = false;
        let mut patterns = Vec::new();
        let mut normalized = Vec::new();
        for raw in entries {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let entry = trimmed.strip_prefix('#').unwrap_or(trimmed);
            if entry.is_empty() {
                continue;
            }
            if entry == "*" {
                allow_all = true;
                normalized.push("*".to_string());
            } else {
                let re = regex::Regex::new(&format!("^(?:{entry})$")).map_err(|err| {
                    SlackError::usage(
                        format!("invalid pattern '{entry}' in read_access.{key}: {err}"),
                        Some(
                            "Use \"*\" for all, an exact channel name, or a regex matched against the full channel name."
                                .into(),
                        ),
                    )
                })?;
                patterns.push(re);
                normalized.push(entry.to_string());
            }
        }
        Ok(Self {
            allow_all,
            patterns,
            entries: normalized,
        })
    }

    pub fn allows(&self, name: Option<&str>) -> bool {
        self.allow_all
            || name.is_some_and(|n| {
                let n = n.trim_start_matches('#');
                self.patterns.iter().any(|re| re.is_match(n))
            })
    }

    /// `"*"` when allow_all, `"none"` when empty, else entries joined with `", "`.
    pub fn describe(&self) -> String {
        if self.allow_all {
            "*".to_string()
        } else if self.entries.is_empty() {
            "none".to_string()
        } else {
            self.entries.join(", ")
        }
    }
}

/// Read guards: DMs, private channels, external channels. Default blocks all three.
#[derive(Debug, Clone, Default)]
pub struct ReadPolicy {
    pub allow_dms: bool,
    pub private_channels: ChannelNameRules,
    pub external_channels: ChannelNameRules,
}

impl ReadPolicy {
    pub fn from_sources(
        cli_allow_dms: bool,
        env_allow_dms: Option<&str>,
        cfg_allow_dms: bool,
        cfg_private_channels: &[String],
        cfg_external_channels: &[String],
    ) -> Result<Self> {
        let allow_dms = cli_allow_dms || cfg_allow_dms || is_truthy(env_allow_dms);
        let private_channels = ChannelNameRules::parse("private_channels", cfg_private_channels)?;
        let external_channels =
            ChannelNameRules::parse("external_channels", cfg_external_channels)?;
        Ok(Self {
            allow_dms,
            private_channels,
            external_channels,
        })
    }

    /// Reads `SLACK_ALLOW_DMS` from the process env, then calls `from_sources`.
    pub fn from_env_and_config(
        cli_allow_dms: bool,
        cfg_allow_dms: bool,
        cfg_private_channels: &[String],
        cfg_external_channels: &[String],
    ) -> Result<Self> {
        let env_dms = std::env::var("SLACK_ALLOW_DMS").ok();
        Self::from_sources(
            cli_allow_dms,
            env_dms.as_deref(),
            cfg_allow_dms,
            cfg_private_channels,
            cfg_external_channels,
        )
    }

    pub fn check_dm(&self, id: &str) -> Result<()> {
        if self.allow_dms {
            return Ok(());
        }
        Err(SlackError::read_blocked(
            format!("refusing to read direct message '{id}': DM reads are disabled by default"),
            Some(
                "Pass --allow-dms, set SLACK_ALLOW_DMS=1, or set read_access.allow_dms = true in slack.toml."
                    .into(),
            ),
        ))
    }

    pub fn check_read(
        &self,
        id: &str,
        name: Option<&str>,
        is_dm: bool,
        is_private: bool,
        is_external: bool,
    ) -> Result<()> {
        if is_dm {
            return self.check_dm(id);
        }
        let label = match name
            .map(|n| n.trim_start_matches('#'))
            .filter(|n| !n.is_empty())
        {
            Some(n) => format!("#{n}"),
            None => id.to_string(),
        };
        if is_private && !self.private_channels.allows(name) {
            return Err(SlackError::read_blocked(
                format!(
                    "refusing to read private channel '{label}': not allowed by read_access.private_channels"
                ),
                Some(
                    "Add its name, a regex, or \"*\" to read_access.private_channels in slack.toml."
                        .into(),
                ),
            ));
        }
        if is_external && !self.external_channels.allows(name) {
            return Err(SlackError::read_blocked(
                format!(
                    "refusing to read external channel '{label}': not allowed by read_access.external_channels"
                ),
                Some(
                    "Add its name, a regex, or \"*\" to read_access.external_channels in slack.toml."
                        .into(),
                ),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_rules_intersect_and_empty_flag_cannot_clear_config() {
        // Empty CLI flag cannot remove config allowlist
        let p = WritePolicy::from_sources(
            false,
            true,
            Some(""),
            None,
            None,
            None,
            false,
            Some("C1,C2"),
        );
        assert!(p.is_channel_allowed("C1"));
        assert!(p.is_channel_allowed("C2"));
        assert!(!p.is_channel_allowed("C3"));

        // CLI flag can only narrow config allowlist, never widen it
        let p2 = WritePolicy::from_sources(
            false,
            true,
            Some("C2,C3"),
            None,
            None,
            None,
            false,
            Some("C1,C2"),
        );
        assert!(!p2.is_channel_allowed("C1"));
        assert!(p2.is_channel_allowed("C2"));
        assert!(!p2.is_channel_allowed("C3"));
    }
}
