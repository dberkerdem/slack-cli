use std::collections::BTreeSet;
use std::fs;

use serde_json::Value;

use super::{CachedChannels, ChannelInfo, ChannelPage, ListChannelsOpts, SlackClient};
use crate::error::{Result, SlackError};
use crate::format::{decode_cursor, encode_cursor, now_unix_secs};

impl SlackClient {
    pub(super) fn fetch_all_channels(
        &mut self,
        all: bool,
        refresh: bool,
    ) -> Result<Vec<ChannelInfo>> {
        let cache_path = self.channels_cache_path(all);
        if !refresh
            && let Ok(text) = fs::read_to_string(&cache_path)
            && let Ok(cached) = serde_json::from_str::<CachedChannels>(&text)
            && now_unix_secs().saturating_sub(cached.fetched_at) < self.channel_cache_ttl_secs
        {
            return Ok(cached.channels);
        }

        let method = if all {
            "conversations.list"
        } else {
            "users.conversations"
        };
        let all_types = "public_channel,private_channel,mpim,im";

        let mut channels = Vec::new();
        let mut cursor = String::new();
        for _ in 0..20 {
            let mut params = vec![
                ("types", all_types),
                ("exclude_archived", "true"),
                ("limit", "200"),
            ];
            if !cursor.is_empty() {
                params.push(("cursor", cursor.as_str()));
            }
            let res = self.api(method, &params)?;
            if let Some(arr) = res.get("channels").and_then(Value::as_array) {
                for ch in arr {
                    let Some(id) = ch.get("id").and_then(Value::as_str) else {
                        continue;
                    };
                    let is_im = ch.get("is_im").and_then(Value::as_bool).unwrap_or(false);
                    let is_mpim = ch.get("is_mpim").and_then(Value::as_bool).unwrap_or(false);
                    let dm_user_id = if is_im {
                        ch.get("user").and_then(Value::as_str).map(str::to_string)
                    } else {
                        None
                    };
                    let name = if is_im {
                        if let Some(uid) = dm_user_id.as_deref() {
                            format!("@{}", self.resolve_user_label(uid))
                        } else {
                            id.to_string()
                        }
                    } else {
                        ch.get("name")
                            .and_then(Value::as_str)
                            .unwrap_or(id)
                            .to_string()
                    };
                    let topic = ch
                        .pointer("/topic/value")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let purpose = ch
                        .pointer("/purpose/value")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let member_count = ch.get("num_members").and_then(Value::as_u64).unwrap_or(0);
                    let is_ext_shared = ch
                        .get("is_ext_shared")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    self.channel_names_cache
                        .insert(id.to_string(), name.clone());
                    channels.push(ChannelInfo {
                        id: id.to_string(),
                        name,
                        private: ch
                            .get("is_private")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        is_im,
                        is_mpim,
                        is_ext_shared,
                        member_count,
                        dm_user_id,
                        topic,
                        purpose,
                        team_id: self.session.team_id.clone(),
                        team: self.session.team.clone(),
                    });
                }
            }
            let next = res
                .pointer("/response_metadata/next_cursor")
                .and_then(Value::as_str)
                .unwrap_or("");
            if next.is_empty() {
                break;
            }
            cursor = next.to_string();
        }

        self.flush_user_cache();

        if let Some(parent) = cache_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let payload = CachedChannels {
            fetched_at: now_unix_secs(),
            channels: channels.clone(),
        };
        let json = serde_json::to_string(&payload).expect("channel cache is serializable");
        let tmp = cache_path.with_extension("json.tmp");
        if fs::write(&tmp, json).is_ok() {
            let _ = fs::rename(&tmp, &cache_path);
        }

        Ok(channels)
    }

    pub fn list_channels(&mut self, opts: ListChannelsOpts<'_>) -> Result<ChannelPage> {
        let valid_types: BTreeSet<&str> = ["public_channel", "private_channel", "mpim", "im"]
            .into_iter()
            .collect();
        let mut selected_types: BTreeSet<&str> = opts
            .types
            .split(',')
            .map(str::trim)
            .filter(|t| valid_types.contains(t))
            .collect();
        if selected_types.is_empty() {
            selected_types.insert("public_channel");
            selected_types.insert("private_channel");
        }

        let all_channels = self.fetch_all_channels(opts.all, opts.refresh)?;
        let mut filtered: Vec<ChannelInfo> = all_channels
            .into_iter()
            .filter(|c| {
                let kind = if c.is_im {
                    "im"
                } else if c.is_mpim {
                    "mpim"
                } else if c.private {
                    "private_channel"
                } else {
                    "public_channel"
                };
                selected_types.contains(kind)
            })
            .collect();

        if let Some(needle) = opts.filter.map(str::trim).filter(|s| !s.is_empty()) {
            let n = needle.to_lowercase();
            let mut targets: BTreeSet<String> = opts
                .filter_targets
                .split(',')
                .map(|t| t.trim().to_ascii_lowercase())
                .filter(|t| matches!(t.as_str(), "name" | "topic" | "purpose"))
                .collect();
            if targets.is_empty() {
                targets.insert("name".to_string());
            }
            filtered.retain(|c| {
                c.id.to_lowercase().contains(&n)
                    || (targets.contains("name") && c.name.to_lowercase().contains(&n))
                    || (targets.contains("topic")
                        && c.topic
                            .as_deref()
                            .is_some_and(|t| t.to_lowercase().contains(&n)))
                    || (targets.contains("purpose")
                        && c.purpose
                            .as_deref()
                            .is_some_and(|p| p.to_lowercase().contains(&n)))
            });
        }

        match opts.sort {
            "popularity" => filtered.sort_by(|a, b| {
                b.member_count
                    .cmp(&a.member_count)
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            }),
            _ => filtered.sort_by_key(|a| a.name.to_lowercase()),
        }

        let offset = match opts.cursor {
            Some(c) if !c.trim().is_empty() => decode_cursor(c, "offset")?,
            _ => 0,
        };
        let limit = opts.limit.clamp(1, 999);
        let total = filtered.len();
        let page: Vec<ChannelInfo> = filtered.into_iter().skip(offset).take(limit).collect();
        let next_cursor = if offset + page.len() < total {
            Some(encode_cursor("offset", offset + page.len()))
        } else {
            None
        };

        Ok(ChannelPage {
            total,
            returned: page.len(),
            next_cursor,
            channels: page,
        })
    }

    /// Resolve a channel ID ("C01234", "G...", "D..."), "#channel-name", "channel-name",
    /// or "@username" (DM) into `(channel_id, optional_display_name)`.
    pub fn resolve_channel(&mut self, input: &str) -> Result<(String, Option<String>)> {
        let trimmed = input.trim();
        let looks_like_id = trimmed.len() >= 9
            && matches!(trimmed.as_bytes()[0], b'C' | b'G' | b'D')
            && trimmed
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
        if looks_like_id {
            let name = self.channel_names_cache.get(trimmed).cloned();
            return Ok((trimmed.to_string(), name));
        }

        if let Some(handle_raw) = trimmed.strip_prefix('@') {
            let handle = handle_raw.to_lowercase();
            let match_dm = |list: &[ChannelInfo]| -> Option<(String, Option<String>)> {
                list.iter()
                    .find(|c| {
                        c.is_im
                            && (c.name.trim_start_matches('@').to_lowercase() == handle
                                || c.dm_user_id
                                    .as_deref()
                                    .is_some_and(|uid| uid.eq_ignore_ascii_case(handle_raw)))
                    })
                    .map(|c| (c.id.clone(), Some(c.name.clone())))
            };
            let mine = self.fetch_all_channels(false, false)?;
            if let Some(hit) = match_dm(&mine) {
                return Ok(hit);
            }
            let fresh = self.fetch_all_channels(false, true)?;
            if let Some(hit) = match_dm(&fresh) {
                return Ok(hit);
            }
            return Err(SlackError::not_found(
                format!("DM conversation with '{trimmed}' not found"),
                Some(
                    "Run 'slack users <name>' or 'slack channels --types im' to find the DM ID."
                        .into(),
                ),
            ));
        }

        let needle = trimmed.trim_start_matches('#').to_lowercase();
        for refresh in [false, true] {
            let list = self.fetch_all_channels(false, refresh)?;
            if let Some(ch) = list.iter().find(|c| c.name.to_lowercase() == needle) {
                return Ok((ch.id.clone(), Some(ch.name.clone())));
            }
        }
        // Fallback: check all workspace channels (needed e.g. for `slack join #public-channel`).
        let all = self.fetch_all_channels(true, false)?;
        if let Some(ch) = all.iter().find(|c| c.name.to_lowercase() == needle) {
            return Ok((ch.id.clone(), Some(ch.name.clone())));
        }
        Err(SlackError::not_found(
            format!("channel '{input}' not found"),
            Some("Run 'slack channels --all --filter <part>' to find the exact name or ID.".into()),
        ))
    }
}
