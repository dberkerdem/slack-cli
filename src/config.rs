use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Result, SlackError};

pub const DEFAULT_CHANNEL_CACHE_TTL_SECS: u64 = 900; // 15 minutes
pub const DEFAULT_USER_CACHE_TTL_SECS: u64 = 86_400; // 24 hours
pub const DEFAULT_MAX_FILE_BYTES: u64 = 5 * 1024 * 1024; // 5 MiB
pub const DEFAULT_MAX_RETRIES: usize = 2;
pub const DEFAULT_HTTP_TIMEOUT_SECS: u64 = 20;

pub const SAMPLE_CONFIG: &str = "\
# slack configuration (~/.slack/slack.toml)
# Override home directory with SLACK_HOME or config file path with SLACK_CONFIG.
# Relative paths in [paths] resolve against SLACK_HOME; ~/ resolves against HOME.

[paths]
# cache_dir = \"~/.cache/slack\"            # SLACK_CACHE_DIR env var still overrides if set
# slack_data_dir = \"\"                   # optional explicit macOS Slack app data directory

[defaults]
# team = \"\"                             # default workspace team ID or name
# channel_cache_ttl_secs = 900          # 15 minutes
# user_cache_ttl_secs = 86400           # 24 hours
# max_file_bytes = 5242880              # 5 MiB
# max_retries = 2                       # rate-limit retry attempts
# http_timeout_secs = 20                # HTTP request timeout in seconds
# read_only = false                     # set true to hard-lock read-only mode
# allow_channels = \"\"                   # optional channel allowlist ('C1,C2') or denylist ('!C1,!C2')

[read_access]
# Read guards. Everything here is blocked by default.
# allow_dms = false                     # true = allow reading DMs and group DMs (also --allow-dms / SLACK_ALLOW_DMS=1)
# private_channels = []                 # private channel names allowed for reading: [\"*\"] for all, exact names, or regexes ([\"team-infra\", \"proj-.*\"])
# external_channels = []                # Slack Connect (externally shared) channel names allowed for reading: same syntax
";

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    #[serde(default)]
    paths: RawPathsConfig,
    #[serde(default)]
    defaults: RawDefaultsConfig,
    #[serde(default)]
    read_access: RawReadAccessConfig,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPathsConfig {
    cache_dir: Option<String>,
    slack_data_dir: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDefaultsConfig {
    team: Option<String>,
    channel_cache_ttl_secs: Option<u64>,
    user_cache_ttl_secs: Option<u64>,
    max_file_bytes: Option<u64>,
    max_retries: Option<usize>,
    http_timeout_secs: Option<u64>,
    read_only: Option<bool>,
    allow_channels: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawReadAccessConfig {
    allow_dms: Option<bool>,
    private_channels: Option<Vec<String>>,
    external_channels: Option<Vec<String>>,
}

/// Resolved read guards controlled by `[read_access]` in `~/.slack/slack.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ReadAccessConfig {
    pub allow_dms: bool,
    pub private_channels: Vec<String>,
    pub external_channels: Vec<String>,
}

/// Resolved filesystem paths controlled by `~/.slack/slack.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PathsConfig {
    pub slack_home: PathBuf,
    pub config_file: PathBuf,
    pub cache_dir: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slack_data_dir: Option<PathBuf>,
}

/// Resolved operational defaults controlled by `~/.slack/slack.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DefaultsConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    pub channel_cache_ttl_secs: u64,
    pub user_cache_ttl_secs: u64,
    pub max_file_bytes: u64,
    pub max_retries: usize,
    pub http_timeout_secs: u64,
    pub read_only: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_channels: Option<String>,
}

/// Complete resolved `slack` configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppConfig {
    pub config_loaded: bool,
    pub paths: PathsConfig,
    pub defaults: DefaultsConfig,
    pub read_access: ReadAccessConfig,
}

/// Environment snapshot for deterministic config loading without mutating process env.
#[derive(Debug, Clone, Default)]
pub struct ConfigEnv {
    pub home: Option<PathBuf>,
    pub slack_home: Option<PathBuf>,
    pub slack_config: Option<PathBuf>,
    pub slack_cache_dir: Option<PathBuf>,
}

impl ConfigEnv {
    pub fn from_process() -> Self {
        let non_empty = |name: &str| {
            std::env::var_os(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        Self {
            home: non_empty("HOME"),
            slack_home: non_empty("SLACK_HOME"),
            slack_config: non_empty("SLACK_CONFIG"),
            slack_cache_dir: non_empty("SLACK_CACHE_DIR"),
        }
    }
}

impl AppConfig {
    pub fn load() -> Result<Self> {
        Self::load_from_env(&ConfigEnv::from_process())
    }

    pub fn load_from_env(env: &ConfigEnv) -> Result<Self> {
        let user_home = env.home.as_deref();
        let slack_home = match env.slack_home.as_deref() {
            Some(p) => expand_tilde_path(p, user_home)?,
            None => match user_home {
                Some(h) => h.join(".slack"),
                None => {
                    return Err(SlackError::usage(
                        "cannot determine config directory: neither HOME nor SLACK_HOME is set",
                        Some("Set HOME or SLACK_HOME.".into()),
                    ));
                }
            },
        };

        let explicit_config = env.slack_config.is_some();
        let config_file = match env.slack_config.as_deref() {
            Some(p) => expand_tilde_path(p, user_home)?,
            None => slack_home.join("slack.toml"),
        };

        let (raw, config_loaded) = if config_file.exists() {
            let text = fs::read_to_string(&config_file)?;
            let parsed: RawConfig = toml::from_str(&text).map_err(|e| {
                SlackError::usage(
                    format!("invalid TOML config {}: {e}", config_file.display()),
                    Some("Fix the file, or point SLACK_CONFIG at another one.".into()),
                )
            })?;
            (parsed, true)
        } else if explicit_config {
            return Err(SlackError::not_found(
                format!("config file not found: {}", config_file.display()),
                Some("Create the file or unset SLACK_CONFIG.".into()),
            ));
        } else {
            (RawConfig::default(), false)
        };

        let default_cache = if env.slack_home.is_some() {
            slack_home.join(".cache").join("slack")
        } else {
            user_home
                .expect("user_home is Some when slack_home is None")
                .join(".cache")
                .join("slack")
        };
        let cache_dir = if let Some(override_dir) = env.slack_cache_dir.as_deref() {
            expand_tilde_path(override_dir, user_home)?
        } else if let Some(raw_cache) = raw
            .paths
            .cache_dir
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            resolve_config_path(raw_cache, &slack_home, user_home)?
        } else {
            default_cache
        };

        let slack_data_dir = match raw
            .paths
            .slack_data_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw_dir) => Some(resolve_config_path(raw_dir, &slack_home, user_home)?),
            None => None,
        };

        let http_timeout_secs = raw
            .defaults
            .http_timeout_secs
            .unwrap_or(DEFAULT_HTTP_TIMEOUT_SECS);
        if http_timeout_secs == 0 {
            return Err(SlackError::usage(
                "defaults.http_timeout_secs must be >= 1",
                Some("Set http_timeout_secs to a positive number of seconds in slack.toml.".into()),
            ));
        }

        let max_file_bytes = raw
            .defaults
            .max_file_bytes
            .unwrap_or(DEFAULT_MAX_FILE_BYTES);
        if max_file_bytes == 0 {
            return Err(SlackError::usage(
                "defaults.max_file_bytes must be >= 1",
                Some("Set max_file_bytes to a positive byte limit in slack.toml.".into()),
            ));
        }

        let team = raw
            .defaults
            .team
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let allow_channels = raw
            .defaults
            .allow_channels
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let normalize_list = |entries: Option<Vec<String>>| -> Vec<String> {
            entries
                .unwrap_or_default()
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        };

        Ok(Self {
            config_loaded,
            paths: PathsConfig {
                slack_home,
                config_file,
                cache_dir,
                slack_data_dir,
            },
            defaults: DefaultsConfig {
                team,
                channel_cache_ttl_secs: raw
                    .defaults
                    .channel_cache_ttl_secs
                    .unwrap_or(DEFAULT_CHANNEL_CACHE_TTL_SECS),
                user_cache_ttl_secs: raw
                    .defaults
                    .user_cache_ttl_secs
                    .unwrap_or(DEFAULT_USER_CACHE_TTL_SECS),
                max_file_bytes,
                max_retries: raw.defaults.max_retries.unwrap_or(DEFAULT_MAX_RETRIES),
                http_timeout_secs,
                read_only: raw.defaults.read_only.unwrap_or(false),
                allow_channels,
            },
            read_access: ReadAccessConfig {
                allow_dms: raw.read_access.allow_dms.unwrap_or(false),
                private_channels: normalize_list(raw.read_access.private_channels),
                external_channels: normalize_list(raw.read_access.external_channels),
            },
        })
    }

    /// Create `~/.slack/slack.toml` with the documented starter template if missing.
    pub fn init_config_file(&self) -> Result<(PathBuf, bool)> {
        if let Some(parent) = self.paths.config_file.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let created = if !self.paths.config_file.exists() {
            fs::write(&self.paths.config_file, SAMPLE_CONFIG)?;
            true
        } else {
            false
        };
        Ok((self.paths.config_file.clone(), created))
    }
}

pub fn cache_dir_from(override_dir: Option<OsString>, home: Option<OsString>) -> PathBuf {
    if let Some(dir) = override_dir {
        return PathBuf::from(dir);
    }
    home.map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join(".cache")
        .join("slack")
}

pub fn default_cache_dir() -> PathBuf {
    cache_dir_from(
        std::env::var_os("SLACK_CACHE_DIR"),
        std::env::var_os("HOME"),
    )
}

fn expand_tilde_path(path: &Path, user_home: Option<&Path>) -> Result<PathBuf> {
    let Some(s) = path.to_str() else {
        return Ok(path.to_path_buf());
    };
    if s == "~" {
        return user_home
            .map(Path::to_path_buf)
            .ok_or_else(|| SlackError::usage("cannot expand '~' without HOME set", None));
    }
    if let Some(rest) = s.strip_prefix("~/") {
        return user_home
            .map(|h| h.join(rest))
            .ok_or_else(|| SlackError::usage("cannot expand '~/' without HOME set", None));
    }
    Ok(path.to_path_buf())
}

fn resolve_config_path(raw: &str, base_dir: &Path, user_home: Option<&Path>) -> Result<PathBuf> {
    let trimmed = raw.trim();
    let expanded = expand_tilde_path(Path::new(trimmed), user_home)?;
    if expanded.is_absolute() {
        Ok(expanded)
    } else {
        Ok(base_dir.join(expanded))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_defaults_and_custom_slack_toml() {
        let root = std::env::temp_dir().join(format!("slack-cfg-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        let slack_home = root.join("shared-cfg");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&slack_home).unwrap();

        let env = ConfigEnv {
            home: Some(home.clone()),
            slack_home: Some(slack_home.clone()),
            slack_config: None,
            slack_cache_dir: None,
        };
        let cfg = AppConfig::load_from_env(&env).unwrap();
        assert!(!cfg.config_loaded);
        assert_eq!(cfg.paths.config_file, slack_home.join("slack.toml"));
        assert_eq!(cfg.paths.cache_dir, slack_home.join(".cache/slack"));
        assert_eq!(cfg.defaults.channel_cache_ttl_secs, 900);
        assert!(!cfg.defaults.read_only);
        assert!(!cfg.read_access.allow_dms);
        assert!(cfg.read_access.private_channels.is_empty());
        assert!(cfg.read_access.external_channels.is_empty());

        // Without SLACK_HOME, cache_dir defaults to $HOME/.cache/slack
        let home_only = ConfigEnv {
            home: Some(home.clone()),
            slack_home: None,
            slack_config: None,
            slack_cache_dir: None,
        };
        let home_cfg = AppConfig::load_from_env(&home_only).unwrap();
        assert_eq!(home_cfg.paths.slack_home, home.join(".slack"));
        assert_eq!(home_cfg.paths.cache_dir, home.join(".cache/slack"));

        // Init starter config
        let (path, created) = cfg.init_config_file().unwrap();
        assert!(created);
        assert_eq!(path, slack_home.join("slack.toml"));
        let (_, created2) = cfg.init_config_file().unwrap();
        assert!(!created2);

        // Custom overrides including relative path, ~/ path, and defaults
        fs::write(
            &path,
            r#"
[paths]
cache_dir = "cache-rel"
slack_data_dir = "~/SlackCustom"

[defaults]
team = "T01TEAM"
channel_cache_ttl_secs = 60
user_cache_ttl_secs = 120
max_file_bytes = 1024
max_retries = 4
http_timeout_secs = 15
read_only = true
allow_channels = "!C01GEN"

[read_access]
allow_dms = true
private_channels = [" team-infra ", ""]
external_channels = ["*"]
"#,
        )
        .unwrap();

        let loaded = AppConfig::load_from_env(&env).unwrap();
        assert!(loaded.config_loaded);
        assert_eq!(loaded.paths.cache_dir, slack_home.join("cache-rel"));
        assert_eq!(loaded.paths.slack_data_dir, Some(home.join("SlackCustom")));
        assert_eq!(loaded.defaults.team.as_deref(), Some("T01TEAM"));
        assert_eq!(loaded.defaults.channel_cache_ttl_secs, 60);
        assert_eq!(loaded.defaults.user_cache_ttl_secs, 120);
        assert_eq!(loaded.defaults.max_file_bytes, 1024);
        assert_eq!(loaded.defaults.max_retries, 4);
        assert_eq!(loaded.defaults.http_timeout_secs, 15);
        assert!(loaded.defaults.read_only);
        assert_eq!(loaded.defaults.allow_channels.as_deref(), Some("!C01GEN"));
        assert!(loaded.read_access.allow_dms);
        assert_eq!(loaded.read_access.private_channels, vec!["team-infra"]);
        assert_eq!(loaded.read_access.external_channels, vec!["*"]);

        // SLACK_CACHE_DIR env var overrides slack.toml cache_dir
        let env_override = ConfigEnv {
            slack_cache_dir: Some(PathBuf::from("~/env-cache")),
            ..env.clone()
        };
        let overridden = AppConfig::load_from_env(&env_override).unwrap();
        assert_eq!(overridden.paths.cache_dir, home.join("env-cache"));

        // Missing explicit SLACK_CONFIG errors with NotFound
        let missing_cfg = ConfigEnv {
            slack_config: Some(root.join("missing.toml")),
            ..env.clone()
        };
        assert_eq!(AppConfig::load_from_env(&missing_cfg).unwrap_err().code, 5);

        // Unknown field rejected
        fs::write(&path, "[defaults]\nunknown_knob = 1\n").unwrap();
        assert_eq!(AppConfig::load_from_env(&env).unwrap_err().code, 2);

        // Invalid read_access type and unknown field rejected
        fs::write(&path, "[read_access]\nprivate_channels = \"x\"\n").unwrap();
        assert_eq!(AppConfig::load_from_env(&env).unwrap_err().code, 2);
        fs::write(&path, "[read_access]\nunknown = 1\n").unwrap();
        assert_eq!(AppConfig::load_from_env(&env).unwrap_err().code, 2);

        // Zero timeout / file bytes rejected
        fs::write(&path, "[defaults]\nhttp_timeout_secs = 0\n").unwrap();
        assert_eq!(AppConfig::load_from_env(&env).unwrap_err().code, 2);
        fs::write(&path, "[defaults]\nmax_file_bytes = 0\n").unwrap();
        assert_eq!(AppConfig::load_from_env(&env).unwrap_err().code, 2);

        // Missing HOME and SLACK_HOME returns a Usage error instead of falling back to /tmp
        let no_home_err = AppConfig::load_from_env(&ConfigEnv::default()).unwrap_err();
        assert_eq!(no_home_err.code, 2);

        // Tilde expansion without HOME returns Usage error
        let bad_tilde = ConfigEnv {
            slack_home: Some(PathBuf::from("~/nope")),
            ..ConfigEnv::default()
        };
        assert_eq!(AppConfig::load_from_env(&bad_tilde).unwrap_err().code, 2);

        let _ = fs::remove_dir_all(&root);
    }
}
