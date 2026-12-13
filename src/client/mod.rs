mod actions;
mod channels;
mod inbox;
mod messages;
pub mod models;
mod usergroups;
mod users;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use crate::config::{
    DEFAULT_CHANNEL_CACHE_TTL_SECS, DEFAULT_HTTP_TIMEOUT_SECS, DEFAULT_MAX_FILE_BYTES,
    DEFAULT_MAX_RETRIES, DEFAULT_USER_CACHE_TTL_SECS, cache_dir_from, default_cache_dir,
};
pub use models::*;

use crate::config::AppConfig;
use crate::error::{Result, SlackError};
use crate::policy::{ReadPolicy, WritePolicy};
use crate::session::{SlackSession, build_http_client_with_timeout};

#[derive(Debug, Clone)]
pub struct SlackEndpoints {
    pub api_base: String,
    pub edge_base: String,
}

impl SlackEndpoints {
    pub fn production() -> Self {
        Self::for_domain("slack.com")
    }

    pub fn for_domain(domain: &str) -> Self {
        Self {
            api_base: format!("https://{domain}/api"),
            edge_base: format!("https://edgeapi.{domain}/cache"),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct CachedChannels {
    pub fetched_at: u64,
    pub channels: Vec<ChannelInfo>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct CachedUsers {
    pub users: BTreeMap<String, CachedUserEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct CachedUserEntry {
    pub fetched_at: u64,
    pub user: UserInfo,
}

#[derive(Debug, Clone)]
pub(super) struct ChannelMeta {
    pub name: String,
    pub is_dm: bool,
    pub private: bool,
    pub external: bool,
}

pub struct SlackClient {
    pub session: SlackSession,
    endpoints: SlackEndpoints,
    pub policy: WritePolicy,
    pub read_policy: ReadPolicy,
    cache_dir: PathBuf,
    channel_cache_ttl_secs: u64,
    user_cache_ttl_secs: u64,
    http: Client,
    user_cache: CachedUsers,
    user_cache_dirty: bool,
    channel_meta_cache: BTreeMap<String, ChannelMeta>,
    max_retries: usize,
    sleep_fn: Box<dyn FnMut(Duration)>,
}

impl SlackClient {
    pub fn new(session: SlackSession, policy: WritePolicy) -> Self {
        Self::with_config(
            session,
            SlackEndpoints::production(),
            policy,
            default_cache_dir(),
            DEFAULT_MAX_RETRIES,
            Box::new(std::thread::sleep),
        )
    }

    pub fn from_app_config(session: SlackSession, policy: WritePolicy, cfg: &AppConfig) -> Self {
        let mut client = Self::with_config(
            session,
            SlackEndpoints::production(),
            policy,
            cfg.paths.cache_dir.clone(),
            cfg.defaults.max_retries,
            Box::new(std::thread::sleep),
        );
        client.channel_cache_ttl_secs = cfg.defaults.channel_cache_ttl_secs;
        client.user_cache_ttl_secs = cfg.defaults.user_cache_ttl_secs;
        client.http =
            build_http_client_with_timeout(Duration::from_secs(cfg.defaults.http_timeout_secs));
        client
    }

    pub fn with_config(
        session: SlackSession,
        endpoints: SlackEndpoints,
        policy: WritePolicy,
        cache_dir: PathBuf,
        max_retries: usize,
        sleep_fn: Box<dyn FnMut(Duration)>,
    ) -> Self {
        let user_cache = Self::load_user_cache(&cache_dir, &session.team_id);
        let mut client = Self {
            session,
            endpoints,
            policy,
            read_policy: ReadPolicy::default(),
            cache_dir,
            channel_cache_ttl_secs: DEFAULT_CHANNEL_CACHE_TTL_SECS,
            user_cache_ttl_secs: DEFAULT_USER_CACHE_TTL_SECS,
            http: build_http_client_with_timeout(Duration::from_secs(DEFAULT_HTTP_TIMEOUT_SECS)),
            user_cache,
            user_cache_dirty: false,
            channel_meta_cache: BTreeMap::new(),
            max_retries,
            sleep_fn,
        };
        client.warm_channel_names_from_disk();
        client
    }

    pub(super) fn channels_cache_path(&self, all: bool) -> PathBuf {
        let scope = if all { "all" } else { "mine" };
        self.cache_dir
            .join(format!("channels-{scope}-{}.json", self.session.team_id))
    }

    fn users_cache_path(cache_dir: &Path, team_id: &str) -> PathBuf {
        cache_dir.join(format!("users-{team_id}.json"))
    }

    fn load_user_cache(cache_dir: &Path, team_id: &str) -> CachedUsers {
        fs::read_to_string(Self::users_cache_path(cache_dir, team_id))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn warm_channel_names_from_disk(&mut self) {
        let now = crate::format::now_unix_secs();
        for all in [false, true] {
            if let Ok(text) = fs::read_to_string(self.channels_cache_path(all))
                && let Ok(cached) = serde_json::from_str::<CachedChannels>(&text)
                && now.saturating_sub(cached.fetched_at) < self.channel_cache_ttl_secs
            {
                for ch in cached.channels {
                    self.channel_meta_cache.insert(
                        ch.id,
                        ChannelMeta {
                            name: ch.name,
                            is_dm: ch.is_im || ch.is_mpim,
                            private: ch.private,
                            external: ch.is_ext_shared,
                        },
                    );
                }
            }
        }
    }

    pub fn flush_user_cache(&mut self) {
        let now = crate::format::now_unix_secs();
        let before = self.user_cache.users.len();
        self.user_cache
            .users
            .retain(|_, entry| now.saturating_sub(entry.fetched_at) < self.user_cache_ttl_secs);
        if self.user_cache.users.len() != before {
            self.user_cache_dirty = true;
        }
        if !self.user_cache_dirty {
            return;
        }
        let path = Self::users_cache_path(&self.cache_dir, &self.session.team_id);
        let json = serde_json::to_string(&self.user_cache).expect("user cache is serializable");
        if write_private_cache_file(&path, &json).is_ok() {
            self.user_cache_dirty = false;
        }
    }

    pub fn api(&mut self, method: &str, params: &[(&str, &str)]) -> Result<Value> {
        let url = format!("{}/{method}", self.endpoints.api_base.trim_end_matches('/'));
        let mut attempt = 0usize;
        loop {
            let resp = self
                .http
                .post(&url)
                .header("Authorization", format!("Bearer {}", self.session.token))
                .header("Cookie", format!("d={}", self.session.cookie))
                .form(params)
                .send()
                .map_err(|e| {
                    SlackError::general(format!("Slack API '{method}' network error: {e}"))
                })?;

            let status = resp.status();
            if status.as_u16() == 429 {
                let retry = resp
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(5);
                if attempt < self.max_retries {
                    (self.sleep_fn)(Duration::from_secs(retry));
                    attempt += 1;
                    continue;
                }
                return Err(SlackError::rate_limited(retry));
            }
            if !status.is_success() {
                return Err(SlackError::general(format!(
                    "Slack API '{method}' returned HTTP {}",
                    status.as_u16()
                )));
            }

            let data: Value = resp.json().map_err(|e| {
                SlackError::general(format!("Slack API '{method}' JSON decode error: {e}"))
            })?;

            if !data.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                let err = data
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown_error");
                if err == "ratelimited" {
                    if attempt < self.max_retries {
                        (self.sleep_fn)(Duration::from_secs(5));
                        attempt += 1;
                        continue;
                    }
                    return Err(SlackError::rate_limited(5));
                }
                return match err {
                    "invalid_auth" | "not_authed" | "token_revoked" | "token_expired"
                    | "account_inactive" => Err(SlackError::auth(
                        format!("Slack auth error: {err}"),
                        Some("Reopen the Slack desktop app to refresh your session.".into()),
                    )),
                    "channel_not_found" | "thread_not_found" | "user_not_found"
                    | "not_in_channel" | "file_not_found" => Err(SlackError::not_found(
                        format!("Slack API '{method}': {err}"),
                        None,
                    )),
                    _ => Err(SlackError::general(format!(
                        "Slack API '{method}' error: {err}"
                    ))),
                };
            }
            return Ok(data);
        }
    }

    pub fn edge_post(&mut self, path: &str, body: Value) -> Result<Value> {
        let url = format!(
            "{}/{}/{}",
            self.endpoints.edge_base.trim_end_matches('/'),
            self.session.team_id,
            path.trim_start_matches('/')
        );
        let resp = self
            .http
            .post(&url)
            .header("Cookie", format!("d={}", self.session.cookie))
            .json(&body)
            .send()
            .map_err(|e| {
                SlackError::general(format!("Slack edge API '{path}' network error: {e}"))
            })?;

        let status = resp.status();
        if !status.is_success() {
            return Err(SlackError::general(format!(
                "Slack edge API '{path}' returned HTTP {}",
                status.as_u16()
            )));
        }
        let data: Value = resp.json().map_err(|e| {
            SlackError::general(format!("Slack edge API '{path}' JSON decode error: {e}"))
        })?;
        if !data.get("ok").and_then(Value::as_bool).unwrap_or(false) {
            let err = data
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("unknown_error");
            return Err(SlackError::general(format!(
                "Slack edge API '{path}' error: {err}"
            )));
        }
        Ok(data)
    }

    pub fn permalink(&self, channel_id: &str, ts: &str) -> String {
        let base = self.session.url.trim_end_matches('/');
        format!("{base}/archives/{channel_id}/p{}", ts.replace('.', ""))
    }
}

/// Remove cached channel, user, and temporary JSON files from `cache_dir`.
pub fn clear_cache(cache_dir: &Path) -> Result<usize> {
    if !cache_dir.exists() {
        return Ok(0);
    }
    let mut removed = 0usize;
    for entry in fs::read_dir(cache_dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let is_cache_file = (name.starts_with("channels-") || name.starts_with("users-"))
            && (name.ends_with(".json") || name.ends_with(".json.tmp"));
        if is_cache_file {
            fs::remove_file(&path)?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// Write a cache file atomically with owner-only permissions (`0700` dir, `0600` file on Unix).
pub(super) fn write_private_cache_file(path: &Path, contents: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }

    let tmp = path.with_extension("json.tmp");
    {
        use std::io::Write;
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp)?;
        file.write_all(contents.as_bytes())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
        }
    }
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn write_private_cache_file_sets_owner_only_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("slack-cache-perm-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("nested/users-T01.json");
        write_private_cache_file(&path, "{\"ok\":true}").unwrap();

        let dir_mode = fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let file_mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clear_cache_removes_only_slack_cache_files() {
        let dir = std::env::temp_dir().join(format!("slack-cache-clear-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("channels-mine-T01.json"), "{}").unwrap();
        fs::write(dir.join("users-T01.json"), "{}").unwrap();
        fs::write(dir.join("users-T01.json.tmp"), "{}").unwrap();
        fs::write(dir.join("keep.txt"), "hi").unwrap();

        let removed = clear_cache(&dir).unwrap();
        assert_eq!(removed, 3);
        assert!(dir.join("keep.txt").exists());
        assert!(!dir.join("users-T01.json").exists());
        assert_eq!(clear_cache(&dir.join("nonexistent")).unwrap(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn flush_user_cache_prunes_expired_entries() {
        let dir = std::env::temp_dir().join(format!("slack-cache-prune-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let session = SlackSession {
            token: "xoxc-t".into(),
            cookie: "xoxd-c".into(),
            team_id: "T01".into(),
            user_id: "U01".into(),
            team: "Acme".into(),
            user: "alice".into(),
            url: "https://acme.slack.com/".into(),
            unverified_error: None,
        };
        let mut client = SlackClient::with_config(
            session,
            SlackEndpoints::production(),
            WritePolicy::default(),
            dir.clone(),
            0,
            Box::new(|_| {}),
        );
        let now = crate::format::now_unix_secs();
        let make_user = |id: &str| UserInfo {
            id: id.into(),
            handle: id.into(),
            display_name: id.into(),
            real_name: id.into(),
            email: String::new(),
            title: String::new(),
            is_bot: false,
            deleted: false,
            dm_channel_id: None,
        };
        client.user_cache.users.insert(
            "U_OLD".into(),
            CachedUserEntry {
                fetched_at: 1,
                user: make_user("U_OLD"),
            },
        );
        client.user_cache.users.insert(
            "U_FRESH".into(),
            CachedUserEntry {
                fetched_at: now,
                user: make_user("U_FRESH"),
            },
        );
        client.flush_user_cache();

        let reloaded = SlackClient::load_user_cache(&dir, "T01");
        assert!(!reloaded.users.contains_key("U_OLD"));
        assert!(reloaded.users.contains_key("U_FRESH"));
        let _ = fs::remove_dir_all(&dir);
    }
}
