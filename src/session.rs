use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;
use std::time::Duration;

use aes::Aes128;
use cbc::cipher::{BlockModeDecrypt, KeyIvInit, block_padding::Pkcs7};
use regex::bytes::Regex as BytesRegex;
use reqwest::blocking::Client;
use reqwest::redirect::Policy;
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

use crate::error::{ErrorKind, Result, SlackError};
use crate::format::now_unix_secs;

type Aes128CbcDec = cbc::Decryptor<Aes128>;

pub const TABLE_MAGIC: [u8; 8] = [0x57, 0xfb, 0x80, 0x8b, 0x24, 0x75, 0x47, 0xdb];
pub const SLACK_DATA_CANDIDATES: &[&str] = &[
    "Library/Application Support/Slack",
    "Library/Containers/com.tinyspeck.slackmacgap/Data/Library/Application Support/Slack",
];

#[derive(Debug, Clone, Copy)]
pub struct KeychainSource {
    pub program: &'static str,
    pub args: &'static [&'static str],
}

pub const MACOS_SLACK_KEYCHAIN: KeychainSource = KeychainSource {
    program: "/usr/bin/security",
    args: &["find-generic-password", "-w", "-s", "Slack Safe Storage"],
};

impl KeychainSource {
    pub fn read(&self) -> Result<Vec<u8>> {
        let output = Command::new(self.program)
            .args(self.args)
            .output()
            .map_err(|e| SlackError::auth(format!("failed to run {}: {e}", self.program), None))?;
        if !output.status.success() {
            return Err(SlackError::auth(
                "macOS Keychain lookup for 'Slack Safe Storage' failed",
                Some("Unlock your login keychain or allow access when prompted.".into()),
            ));
        }
        let mut password = output.stdout;
        while matches!(password.last(), Some(b'\n' | b'\r')) {
            password.pop();
        }
        Ok(password)
    }
}

#[derive(Clone, Serialize, PartialEq, Eq)]
pub struct SlackSession {
    #[serde(skip_serializing)]
    pub token: String,
    #[serde(skip_serializing)]
    pub cookie: String,
    pub team_id: String,
    pub user_id: String,
    pub team: String,
    pub user: String,
    pub url: String,
    /// Set when another local token could not be checked (network error or
    /// rate limit), so this may not be the only signed-in workspace.
    #[serde(skip_serializing)]
    pub unverified_error: Option<String>,
}

impl std::fmt::Debug for SlackSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlackSession")
            .field("token", &"[REDACTED]")
            .field("cookie", &"[REDACTED]")
            .field("team_id", &self.team_id)
            .field("user_id", &self.user_id)
            .field("team", &self.team)
            .field("user", &self.user)
            .field("url", &self.url)
            .field("unverified_error", &self.unverified_error)
            .finish()
    }
}

pub fn build_http_client() -> Client {
    build_http_client_with_timeout(Duration::from_secs(20))
}

pub fn build_http_client_with_timeout(timeout: Duration) -> Client {
    Client::builder()
        .redirect(Policy::none())
        .timeout(timeout)
        .build()
        .expect("static HTTP client configuration is valid")
}

pub fn slack_data_root_from(home: &Path) -> Result<PathBuf> {
    for rel in SLACK_DATA_CANDIDATES {
        let candidate = home.join(rel);
        if candidate.is_dir() {
            return Ok(candidate);
        }
    }
    Err(SlackError::auth(
        "Slack desktop app data directory not found",
        Some("Install and sign into the macOS Slack desktop app.".into()),
    ))
}

pub fn read_varint(data: &[u8], mut offset: usize) -> Option<(usize, usize)> {
    let mut value: u64 = 0;
    let mut shift: u32 = 0;
    while offset < data.len() && shift <= 63 {
        let byte = data[offset];
        offset += 1;
        value |= ((byte & 0x7f) as u64) << shift;
        if byte < 0x80 {
            return Some((value as usize, offset));
        }
        shift += 7;
    }
    None
}

pub fn read_block(table: &[u8], offset: usize, size: usize) -> Option<Vec<u8>> {
    let end = offset.checked_add(size)?;
    if end >= table.len() {
        return None;
    }
    let block = &table[offset..end];
    match table[end] {
        0 => Some(block.to_vec()),
        1 => snap::raw::Decoder::new().decompress_vec(block).ok(),
        _ => None,
    }
}

pub fn block_entries(block: &[u8]) -> Option<Vec<(Vec<u8>, Vec<u8>)>> {
    if block.len() < 4 {
        return None;
    }
    let restart_count = u32::from_le_bytes(block[block.len() - 4..].try_into().ok()?) as usize;
    let footer_len = 4usize.checked_mul(restart_count + 1)?;
    if footer_len > block.len() {
        return None;
    }
    let entries_end = block.len() - footer_len;
    let mut offset = 0usize;
    let mut previous: Vec<u8> = Vec::new();
    let mut out = Vec::new();

    while offset < entries_end {
        let (shared, next) = read_varint(block, offset)?;
        let (added, next) = read_varint(block, next)?;
        let (value_size, next) = read_varint(block, next)?;
        let end = next.checked_add(added)?.checked_add(value_size)?;
        if shared > previous.len() || end > entries_end {
            return None;
        }
        let mut key = Vec::with_capacity(shared + added);
        key.extend_from_slice(&previous[..shared]);
        key.extend_from_slice(&block[next..next + added]);
        let value = block[next + added..end].to_vec();
        previous = key.clone();
        out.push((key, value));
        offset = end;
    }
    Some(out)
}

pub fn table_values(path: &Path) -> Option<Vec<Vec<u8>>> {
    let table = fs::read(path).ok()?;
    if table.len() < 48 || table[table.len() - 8..] != TABLE_MAGIC {
        return Some(Vec::new());
    }
    let footer = &table[table.len() - 48..table.len() - 8];
    let (_, off) = read_varint(footer, 0)?;
    let (_, off) = read_varint(footer, off)?;
    let (index_offset, off) = read_varint(footer, off)?;
    let (index_size, _) = read_varint(footer, off)?;
    let index = read_block(&table, index_offset, index_size)?;
    let mut values = Vec::new();
    for (_, handle) in block_entries(&index)? {
        let (block_offset, hoff) = read_varint(&handle, 0)?;
        let (block_size, _) = read_varint(&handle, hoff)?;
        let block = read_block(&table, block_offset, block_size)?;
        for (_, value) in block_entries(&block)? {
            values.push(value);
        }
    }
    Some(values)
}

pub fn find_tokens(root: &Path) -> BTreeSet<String> {
    static TOKEN_RE: LazyLock<BytesRegex> =
        LazyLock::new(|| BytesRegex::new(r"xoxc-[A-Za-z0-9-]{10,}").unwrap());
    let re = &*TOKEN_RE;
    let mut tokens = BTreeSet::new();
    let locations = [
        root.join("Local Storage/leveldb"),
        root.join("IndexedDB/https_app.slack.com_0.indexeddb.leveldb"),
        root.join("Session Storage"),
        root.join("WebStorage"),
    ];
    for loc in locations {
        if !loc.exists() {
            continue;
        }
        for entry in WalkDir::new(&loc).into_iter().filter_map(|e| e.ok()) {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
            if ext == "log" {
                if let Ok(bytes) = fs::read(path) {
                    collect_tokens(re, &bytes, &mut tokens);
                }
            } else if ext == "ldb"
                && let Some(values) = table_values(path)
            {
                for val in values {
                    collect_tokens(re, &val, &mut tokens);
                }
            }
        }
    }
    tokens
}

fn collect_tokens(re: &BytesRegex, bytes: &[u8], out: &mut BTreeSet<String>) {
    for m in re.find_iter(bytes) {
        if m.as_bytes().len() >= 30
            && let Ok(s) = std::str::from_utf8(m.as_bytes())
        {
            out.insert(s.to_string());
        }
    }
}

pub fn read_cookie_row(root: &Path, now_secs: u64) -> Result<(String, String, Vec<u8>, i64)> {
    let db_path = root.join("Cookies");
    let conn = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| SlackError::auth(format!("failed to open {}: {e}", db_path.display()), None))?;

    let schema_version: i64 = conn
        .query_row("select value from meta where key = 'version'", [], |r| {
            let s: String = r.get(0)?;
            Ok(s.parse::<i64>().unwrap_or(0))
        })
        .unwrap_or(0);

    let chrome_now = ((now_secs + 11_644_473_600) as i64) * 1_000_000;

    let mut stmt = conn
        .prepare(
            "select host_key, value, encrypted_value from cookies \
             where name = 'd' and host_key in ('.slack.com', 'slack.com') and path = '/' \
             and (expires_utc = 0 or expires_utc > ?1) order by last_access_utc desc limit 1",
        )
        .map_err(|e| SlackError::auth(format!("failed to query Cookies DB: {e}"), None))?;

    let row = stmt
        .query_row([chrome_now], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Vec<u8>>(2)?,
            ))
        })
        .map_err(|_| {
            SlackError::auth(
                "Slack session cookie 'd' not found or expired",
                Some("Open the Slack desktop app and ensure you are signed in.".into()),
            )
        })?;
    Ok((row.0, row.1, row.2, schema_version))
}

pub fn decrypt_cookie_with_password(
    host: &str,
    encrypted: &[u8],
    schema_version: i64,
    password: &[u8],
) -> Result<String> {
    let key = pbkdf2::pbkdf2_hmac_array::<Sha1, 16>(password, b"saltysalt", 1003);

    let ciphertext = if encrypted.starts_with(b"v10") || encrypted.starts_with(b"v11") {
        &encrypted[3..]
    } else {
        encrypted
    };
    let iv = [b' '; 16];
    let mut buf = ciphertext.to_vec();
    let plaintext = Aes128CbcDec::new(&key.into(), &iv.into())
        .decrypt_padded::<Pkcs7>(&mut buf)
        .map_err(|_| SlackError::auth("Slack cookie decryption failed", None))?;

    let slice = if schema_version >= 24 {
        let digest = Sha256::digest(host.as_bytes());
        if plaintext.len() < digest.len() || plaintext[..digest.len()] != digest[..] {
            return Err(SlackError::auth("Slack cookie host digest mismatch", None));
        }
        &plaintext[digest.len()..]
    } else {
        plaintext
    };

    String::from_utf8(slice.to_vec())
        .map_err(|_| SlackError::auth("decrypted Slack cookie is not valid UTF-8", None))
}

enum AuthTestOutcome {
    Ok(serde_json::Value),
    AuthFailed,
    RateLimited(u64),
    NetworkError(String),
}

fn auth_test(client: &Client, api_base: &str, token: &str, cookie: &str) -> AuthTestOutcome {
    let url = format!("{}/auth.test", api_base.trim_end_matches('/'));
    let resp = match client
        .post(url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Cookie", format!("d={cookie}"))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body("")
        .send()
    {
        Ok(r) => r,
        Err(e) => return AuthTestOutcome::NetworkError(format!("auth.test network error: {e}")),
    };
    let status = resp.status();
    if status.as_u16() == 429 {
        let retry = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(5);
        return AuthTestOutcome::RateLimited(retry);
    }
    if !status.is_success() {
        return AuthTestOutcome::NetworkError(format!(
            "auth.test returned HTTP {}",
            status.as_u16()
        ));
    }
    let val = match resp.json::<serde_json::Value>() {
        Ok(v) => v,
        Err(e) => {
            return AuthTestOutcome::NetworkError(format!("auth.test JSON decode error: {e}"));
        }
    };
    if val.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
        AuthTestOutcome::Ok(val)
    } else if val.get("error").and_then(|v| v.as_str()) == Some("ratelimited") {
        AuthTestOutcome::RateLimited(5)
    } else {
        AuthTestOutcome::AuthFailed
    }
}

pub fn discover_sessions_in(
    root: &Path,
    api_base: &str,
    keychain: &KeychainSource,
    now_secs: u64,
) -> Result<Vec<SlackSession>> {
    discover_sessions_in_with_timeout(root, api_base, keychain, now_secs, Duration::from_secs(20))
}

pub fn discover_sessions_in_with_timeout(
    root: &Path,
    api_base: &str,
    keychain: &KeychainSource,
    now_secs: u64,
    timeout: Duration,
) -> Result<Vec<SlackSession>> {
    let candidates = find_tokens(root);
    if candidates.is_empty() {
        return Err(SlackError::auth(
            "no Slack xoxc tokens found in local app storage",
            Some("Open the Slack desktop app and ensure you are signed in.".into()),
        ));
    }
    let (host, value, encrypted, schema_version) = read_cookie_row(root, now_secs)?;
    let cookie = if !value.is_empty() {
        value
    } else {
        let password = keychain.read()?;
        decrypt_cookie_with_password(&host, &encrypted, schema_version, &password)?
    };

    let client = build_http_client_with_timeout(timeout);
    let mut sessions: BTreeMap<(String, String), SlackSession> = BTreeMap::new();
    let mut last_network_err: Option<String> = None;
    let mut last_rate_limit: Option<u64> = None;
    for token in candidates {
        let identity = match auth_test(&client, api_base, &token, &cookie) {
            AuthTestOutcome::Ok(v) => v,
            AuthTestOutcome::AuthFailed => continue,
            AuthTestOutcome::RateLimited(retry) => {
                last_rate_limit = Some(retry);
                continue;
            }
            AuthTestOutcome::NetworkError(msg) => {
                last_network_err = Some(msg);
                continue;
            }
        };
        let Some(team_id) = identity.get("team_id").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(user_id) = identity.get("user_id").and_then(|v| v.as_str()) else {
            continue;
        };
        sessions
            .entry((team_id.to_string(), user_id.to_string()))
            .or_insert_with(|| SlackSession {
                token,
                cookie: cookie.clone(),
                team_id: team_id.to_string(),
                user_id: user_id.to_string(),
                team: identity
                    .get("team")
                    .and_then(|v| v.as_str())
                    .unwrap_or(team_id)
                    .to_string(),
                user: identity
                    .get("user")
                    .and_then(|v| v.as_str())
                    .unwrap_or(user_id)
                    .to_string(),
                url: identity
                    .get("url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("https://app.slack.com/")
                    .to_string(),
                unverified_error: None,
            });
    }
    let transient = last_rate_limit
        .map(|retry| format!("auth.test rate limited (retry after {retry}s)"))
        .or_else(|| last_network_err.clone());
    if sessions.is_empty() {
        if let Some(retry) = last_rate_limit {
            return Err(SlackError::rate_limited(retry));
        }
        if let Some(msg) = last_network_err {
            return Err(SlackError::general(format!(
                "could not verify Slack session due to network error: {msg}"
            )));
        }
        return Err(SlackError::auth(
            "found local Slack tokens but none passed auth.test",
            Some("Reopen Slack desktop app to refresh your session.".into()),
        ));
    }
    Ok(sessions
        .into_values()
        .map(|mut s| {
            s.unverified_error = transient.clone();
            s
        })
        .collect())
}

pub fn select_session_from(
    sessions: Vec<SlackSession>,
    team_filter: Option<&str>,
) -> Result<SlackSession> {
    let unverified = sessions.iter().find_map(|s| s.unverified_error.clone());
    if let Some(target) = team_filter {
        let target_lc = target.to_lowercase();
        sessions
            .into_iter()
            .find(|s| s.team_id.eq_ignore_ascii_case(target) || s.team.to_lowercase() == target_lc)
            .ok_or_else(|| match &unverified {
                Some(reason) => SlackError::general(format!(
                    "Slack workspace '{target}' not found; some sessions could not be checked: {reason}"
                )),
                None => SlackError::not_found(
                    format!("Slack workspace '{target}' not found in local sessions"),
                    Some("Run 'slack whoami' to list signed-in workspaces.".into()),
                ),
            })
    } else if let Some(reason) = unverified {
        Err(SlackError::new(
            ErrorKind::General,
            format!(
                "could not check every local Slack session, so the workspace is ambiguous: {reason}"
            ),
            Some("Retry, or pass --team <team-id-or-name> to pick one.".into()),
        ))
    } else if sessions.len() > 1 {
        let names: Vec<String> = sessions
            .iter()
            .map(|s| format!("{} ({})", s.team, s.team_id))
            .collect();
        Err(SlackError::usage(
            format!(
                "multiple Slack workspaces are signed in: {}",
                names.join(", ")
            ),
            Some("Pass --team <team-id-or-name> or set defaults.team in slack.toml.".into()),
        ))
    } else {
        sessions.into_iter().next().ok_or_else(|| {
            SlackError::auth(
                "no Slack sessions available",
                Some("Open the Slack desktop app and ensure you are signed in.".into()),
            )
        })
    }
}

pub fn discover_sessions() -> Result<Vec<SlackSession>> {
    discover_sessions_with_root(None, Duration::from_secs(20))
}

pub fn discover_sessions_with_root(
    slack_data_dir: Option<&Path>,
    timeout: Duration,
) -> Result<Vec<SlackSession>> {
    let root = match slack_data_dir {
        Some(dir) => dir.to_path_buf(),
        None => {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .ok_or_else(|| SlackError::auth("HOME environment variable is not set", None))?;
            slack_data_root_from(&home)?
        }
    };
    discover_sessions_in_with_timeout(
        &root,
        "https://slack.com/api",
        &MACOS_SLACK_KEYCHAIN,
        now_unix_secs(),
        timeout,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slack_session_debug_redacts_secrets() {
        let s = SlackSession {
            token: "xoxc-super-secret-token-value".into(),
            cookie: "xoxd-super-secret-cookie-value".into(),
            team_id: "T01".into(),
            user_id: "U01".into(),
            team: "acme".into(),
            user: "alice".into(),
            url: "https://acme.slack.com/".into(),
            unverified_error: None,
        };
        let dbg = format!("{s:?}");
        assert!(!dbg.contains("xoxc-super-secret"));
        assert!(!dbg.contains("xoxd-super-secret"));
        assert!(dbg.contains("[REDACTED]"));
        assert!(dbg.contains("T01"));
    }
}
