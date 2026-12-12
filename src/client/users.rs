use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::{CachedUserEntry, SlackClient, UserInfo};
use crate::error::{ErrorKind, Result, SlackError};
use crate::format::now_unix_secs;

impl SlackClient {
    fn parse_user_value(u: &Value) -> Option<UserInfo> {
        let id = u.get("id").and_then(Value::as_str)?.to_string();
        let handle = u
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(&id)
            .to_string();
        let display_name = u
            .pointer("/profile/display_name_normalized")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                u.pointer("/profile/display_name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| {
                u.pointer("/profile/real_name_normalized")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or(&handle)
            .to_string();
        let real_name = u
            .get("real_name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                u.pointer("/profile/real_name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or(&display_name)
            .to_string();
        let email = u
            .pointer("/profile/email")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let title = u
            .pointer("/profile/title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        Some(UserInfo {
            id,
            handle,
            display_name,
            real_name,
            email,
            title,
            is_bot: u.get("is_bot").and_then(Value::as_bool).unwrap_or(false),
            deleted: u.get("deleted").and_then(Value::as_bool).unwrap_or(false),
            dm_channel_id: None,
        })
    }

    /// Best-effort lookup for labels; use `try_lookup_user` when errors matter.
    pub fn lookup_user(&mut self, user_id: &str) -> Option<UserInfo> {
        self.try_lookup_user(user_id).ok()
    }

    /// Keeps the API error kind (rate limit, auth, network) instead of mapping
    /// every failure to "not found".
    pub fn try_lookup_user(&mut self, user_id: &str) -> Result<UserInfo> {
        let now = now_unix_secs();
        if let Some(entry) = self.user_cache.users.get(user_id)
            && now.saturating_sub(entry.fetched_at) < self.user_cache_ttl_secs
        {
            return Ok(entry.user.clone());
        }
        let res = self.api("users.info", &[("user", user_id)])?;
        let info = res
            .get("user")
            .and_then(Self::parse_user_value)
            .ok_or_else(|| SlackError::not_found(format!("user '{user_id}' not found"), None))?;
        self.user_cache.users.insert(
            user_id.to_string(),
            CachedUserEntry {
                fetched_at: now,
                user: info.clone(),
            },
        );
        self.user_cache_dirty = true;
        Ok(info)
    }

    pub fn resolve_user_label(&mut self, user_id: &str) -> String {
        self.lookup_user(user_id)
            .map(|u| {
                if !u.handle.is_empty() {
                    u.handle
                } else {
                    u.display_name
                }
            })
            .unwrap_or_else(|| user_id.to_string())
    }

    pub(super) fn resolve_user_id_for_search(&mut self, raw: &str) -> String {
        let trimmed = raw.trim();
        let stripped = trimmed
            .trim_start_matches("<@")
            .trim_end_matches('>')
            .trim_start_matches('@');
        if (stripped.starts_with('U') || stripped.starts_with('W'))
            && stripped.len() >= 9
            && stripped
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        {
            return format!("<@{stripped}>");
        }
        let lc = stripped.to_lowercase();
        if let Some(uid) = self
            .user_cache
            .users
            .values()
            .find(|e| e.user.handle.to_lowercase() == lc)
            .map(|e| e.user.id.clone())
        {
            return format!("<@{uid}>");
        }
        format!("@{stripped}")
    }

    pub fn list_users(&mut self, limit: usize) -> Result<Vec<UserInfo>> {
        let now = now_unix_secs();
        let mut users = Vec::new();
        let mut cursor = String::new();
        for _ in 0..200 {
            let mut params = vec![("limit", "200")];
            if !cursor.is_empty() {
                params.push(("cursor", cursor.as_str()));
            }
            let res = self.api("users.list", &params)?;
            if let Some(arr) = res.get("members").and_then(Value::as_array) {
                for u in arr {
                    if let Some(info) = Self::parse_user_value(u) {
                        self.user_cache.users.insert(
                            info.id.clone(),
                            CachedUserEntry {
                                fetched_at: now,
                                user: info.clone(),
                            },
                        );
                        self.user_cache_dirty = true;
                        if !info.deleted {
                            users.push(info);
                        }
                    }
                }
            }
            let next = res
                .pointer("/response_metadata/next_cursor")
                .and_then(Value::as_str)
                .unwrap_or("");
            if next.is_empty() || users.len() >= limit {
                break;
            }
            cursor = next.to_string();
        }
        self.flush_user_cache();
        users.truncate(limit);
        Ok(users)
    }

    pub fn search_users(&mut self, query: &str, limit: usize) -> Result<Vec<UserInfo>> {
        let q = query.trim();
        if q.is_empty() {
            return Err(SlackError::usage("user search query cannot be empty", None));
        }
        let limit = limit.clamp(1, 100);
        let looks_like_uid = q.len() >= 9
            && (q.starts_with('U') || q.starts_with('W'))
            && q.bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());

        let mut matched = if looks_like_uid {
            match self.try_lookup_user(q) {
                Ok(u) if !u.deleted => vec![u],
                Ok(_) => Vec::new(),
                Err(e) if e.code == ErrorKind::NotFound.exit_code() => Vec::new(),
                Err(e) => return Err(e),
            }
        } else {
            let edge_body = json!({
                "token": self.session.token,
                "query": q,
                "count": limit,
            });
            match self.edge_post("users/search", edge_body) {
                Ok(res) => res
                    .get("results")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Self::parse_user_value)
                            .filter(|u| !u.deleted)
                            .take(limit)
                            .collect()
                    })
                    .unwrap_or_default(),
                Err(_) => {
                    let ql = q.to_lowercase();
                    let all = self.list_users(usize::MAX)?;
                    all.into_iter()
                        .filter(|u| {
                            u.handle.to_lowercase().contains(&ql)
                                || u.real_name.to_lowercase().contains(&ql)
                                || u.display_name.to_lowercase().contains(&ql)
                                || u.email.to_lowercase().contains(&ql)
                        })
                        .take(limit)
                        .collect()
                }
            }
        };

        // Enrich matched users with their DM channel ID if one exists.
        if !matched.is_empty()
            && let Ok(mine) = self.fetch_all_channels(false, false)
        {
            let dm_map: BTreeMap<String, String> = mine
                .into_iter()
                .filter_map(|c| {
                    if c.is_im {
                        c.dm_user_id.map(|uid| (uid, c.id))
                    } else {
                        None
                    }
                })
                .collect();
            for u in &mut matched {
                u.dm_channel_id = dm_map.get(&u.id).cloned();
            }
        }

        self.flush_user_cache();
        Ok(matched)
    }
}
