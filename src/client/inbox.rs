use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::{
    ActionResult, ChannelInfo, CleanMessage, SavedItem, SavedListOpts, SavedListResult,
    SlackClient, UnreadChannel, UnreadsOpts, UnreadsResult,
};
use crate::error::{Result, SlackError};
use crate::format::unix_to_iso;

impl SlackClient {
    fn get_muted_channels(&mut self) -> BTreeSet<String> {
        let mut muted = BTreeSet::new();
        let Ok(res) = self.api("users.prefs.get", &[("_x_reason", "prefs")]) else {
            return muted;
        };
        let Some(raw) = res
            .pointer("/prefs/all_notifications_prefs")
            .and_then(Value::as_str)
        else {
            return muted;
        };
        let Ok(parsed) = serde_json::from_str::<Value>(raw) else {
            return muted;
        };
        if let Some(chans) = parsed.get("channels").and_then(Value::as_object) {
            for (cid, settings) in chans {
                if settings.get("muted").and_then(Value::as_bool) == Some(true) {
                    muted.insert(cid.clone());
                }
            }
        }
        muted
    }

    pub fn unreads(&mut self, opts: UnreadsOpts<'_>) -> Result<UnreadsResult> {
        let types = parse_channel_types(opts.channel_types)?;
        let muted = if opts.include_muted {
            BTreeSet::new()
        } else {
            self.get_muted_channels()
        };

        let counts = self.api(
            "client.counts",
            &[
                ("thread_counts_by_channel", "true"),
                ("org_wide_aware", "true"),
                ("include_file_channels", "true"),
            ],
        )?;

        let cached_mine = self.fetch_all_channels(false, false).unwrap_or_default();
        let channel_map: BTreeMap<String, ChannelInfo> =
            cached_mine.into_iter().map(|c| (c.id.clone(), c)).collect();

        let mut unread_channels: Vec<UnreadChannel> = Vec::new();
        let mut hidden = 0usize;

        let sections = [
            ("ims", "dm"),
            ("mpims", "group_dm"),
            ("channels", "channel"),
        ];

        for (field, base_kind) in sections {
            let Some(arr) = counts.get(field).and_then(Value::as_array) else {
                continue;
            };
            for snap in arr {
                let has_unreads = snap
                    .get("has_unreads")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if !has_unreads {
                    continue;
                }
                let Some(cid) = snap.get("id").and_then(Value::as_str) else {
                    continue;
                };
                if muted.contains(cid) {
                    continue;
                }
                let mention_count = snap
                    .get("mention_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                if opts.mentions_only && mention_count == 0 {
                    continue;
                }
                let (channel_name, channel_type) = match base_kind {
                    "dm" => {
                        let name = channel_map
                            .get(cid)
                            .map(|c| c.name.clone())
                            .unwrap_or_else(|| cid.to_string());
                        (name, "dm".to_string())
                    }
                    "group_dm" => {
                        let name = channel_map
                            .get(cid)
                            .map(|c| c.name.clone())
                            .unwrap_or_else(|| cid.to_string());
                        (name, "group_dm".to_string())
                    }
                    _ => match channel_map.get(cid) {
                        Some(c) => {
                            let name = format!("#{}", c.name.trim_start_matches('#'));
                            let kind = if c.is_ext_shared {
                                "partner"
                            } else {
                                "internal"
                            };
                            (name, kind.to_string())
                        }
                        None => (cid.to_string(), "internal".to_string()),
                    },
                };

                if !types.iter().any(|t| *t == "all" || *t == channel_type) {
                    continue;
                }

                let readable = match base_kind {
                    "dm" | "group_dm" => self.read_policy.allow_dms,
                    _ => self.check_readable(cid).is_ok(),
                };
                if !readable {
                    hidden += 1;
                    continue;
                }

                let last_read = snap
                    .get("last_read")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let latest = snap
                    .get("latest")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();

                unread_channels.push(UnreadChannel {
                    channel_id: cid.to_string(),
                    channel_name,
                    channel_type,
                    unread_count: 0,
                    unread_count_capped: false,
                    mention_count,
                    last_read,
                    latest,
                });
            }
        }

        let priority = |kind: &str| -> u8 {
            match kind {
                "dm" => 0,
                "group_dm" => 1,
                "partner" => 2,
                _ => 3,
            }
        };
        unread_channels.sort_by_key(|c| priority(&c.channel_type));
        unread_channels.truncate(opts.max_channels.max(1));

        // Summary mode: count unread messages from one history page. client.counts only
        // gives mentions, so without a page the count is a lower bound (marked capped).
        // When include_messages=true, the fetch loop below sets the count instead.
        if !opts.include_messages {
            const SUMMARY_PAGE: usize = 20;
            for uc in &mut unread_channels {
                let page = if uc.last_read.is_empty() {
                    None
                } else {
                    self.api(
                        "conversations.history",
                        &[
                            ("channel", &uc.channel_id),
                            ("oldest", &uc.last_read),
                            ("limit", &SUMMARY_PAGE.to_string()),
                            ("inclusive", "false"),
                        ],
                    )
                    .ok()
                };
                match page.as_ref().and_then(|h| h.get("messages")?.as_array()) {
                    Some(arr) => {
                        uc.unread_count = count_content(arr);
                        uc.unread_count_capped = arr.len() >= SUMMARY_PAGE;
                    }
                    None => {
                        uc.unread_count = uc.mention_count.max(1);
                        uc.unread_count_capped = true;
                    }
                }
            }
            self.flush_user_cache();
            return Ok(UnreadsResult {
                unread_channels,
                hidden_by_read_policy: hidden,
                messages: None,
            });
        }

        let limit_str = opts.max_messages_per_channel.clamp(1, 200).to_string();
        let mut all_messages = Vec::new();
        for uc in &mut unread_channels {
            let mut params = vec![
                ("channel", uc.channel_id.as_str()),
                ("limit", limit_str.as_str()),
                ("inclusive", "false"),
            ];
            if !uc.last_read.is_empty() {
                params.push(("oldest", uc.last_read.as_str()));
            }
            let Ok(hist) = self.api("conversations.history", &params) else {
                continue;
            };
            let raw_msgs = hist
                .get("messages")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            uc.unread_count = count_content(&raw_msgs);
            uc.unread_count_capped = raw_msgs.len() >= opts.max_messages_per_channel.clamp(1, 200);
            for m in raw_msgs.iter().rev() {
                if Self::is_activity_subtype(m) {
                    continue;
                }
                if let Some(clean) =
                    self.normalize_message(m, &uc.channel_id, Some(&uc.channel_name), opts.raw)
                {
                    all_messages.push(clean);
                }
            }
        }

        self.flush_user_cache();
        Ok(UnreadsResult {
            unread_channels,
            hidden_by_read_policy: hidden,
            messages: Some(all_messages),
        })
    }

    pub fn saved_list(&mut self, opts: SavedListOpts<'_>) -> Result<SavedListResult> {
        let mut items = Vec::new();
        let mut messages = Vec::new();
        let mut hidden = 0usize;
        let mut cursor = String::new();
        let limit = opts.limit.max(1);

        while items.len() < limit {
            let page_size = (limit - items.len()).min(50).to_string();
            let mut params = vec![
                ("filter", opts.filter),
                ("limit", page_size.as_str()),
                ("include_tombstones", "true"),
            ];
            if !cursor.is_empty() {
                params.push(("cursor", cursor.as_str()));
            }
            let res = self.api("saved.list", &params)?;
            let arr = res
                .get("saved_items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for item in arr {
                if items.len() >= limit {
                    break;
                }
                let item_id = item
                    .get("item_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if self.check_readable(&item_id).is_err() {
                    hidden += 1;
                    continue;
                }
                let ts = item
                    .get("ts")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let date_created = item
                    .get("date_created")
                    .and_then(Value::as_i64)
                    .map(|s| {
                        if s == 0 {
                            String::new()
                        } else {
                            unix_to_iso(s)
                        }
                    })
                    .unwrap_or_default();
                let date_due = item
                    .get("date_due")
                    .and_then(Value::as_i64)
                    .map(|s| {
                        if s == 0 {
                            String::new()
                        } else {
                            unix_to_iso(s)
                        }
                    })
                    .unwrap_or_default();
                let state = item
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let channel_name = self
                    .channel_meta_cache
                    .get(&item_id)
                    .map(|m| m.name.clone())
                    .unwrap_or_else(|| item_id.clone());

                items.push(SavedItem {
                    item_id: item_id.clone(),
                    channel_id: item_id.clone(),
                    channel_name: channel_name.clone(),
                    ts: ts.clone(),
                    date_created: date_created.clone(),
                    date_due,
                    state,
                });

                if opts.include_messages {
                    let max_str = opts.max_messages_per_item.clamp(1, 50).to_string();
                    match self.api(
                        "conversations.history",
                        &[
                            ("channel", &item_id),
                            ("oldest", &ts),
                            ("latest", &ts),
                            ("inclusive", "true"),
                            ("limit", "1"),
                        ],
                    ) {
                        Ok(hist) => {
                            let hmsgs = hist
                                .get("messages")
                                .and_then(Value::as_array)
                                .cloned()
                                .unwrap_or_default();
                            if let Some(first) = hmsgs.first() {
                                let thread_parent = first
                                    .get("thread_ts")
                                    .and_then(Value::as_str)
                                    .filter(|pts| *pts != ts.as_str());
                                if let Some(pts) = thread_parent
                                    && let Ok(rep) = self.api(
                                        "conversations.replies",
                                        &[
                                            ("channel", &item_id),
                                            ("ts", pts),
                                            ("oldest", &ts),
                                            ("latest", &ts),
                                            ("inclusive", "true"),
                                            ("limit", &max_str),
                                        ],
                                    )
                                    && let Some(rmsgs) =
                                        rep.get("messages").and_then(Value::as_array)
                                    && !rmsgs.is_empty()
                                {
                                    for rm in rmsgs {
                                        if let Some(clean) = self.normalize_message(
                                            rm,
                                            &item_id,
                                            Some(&channel_name),
                                            opts.raw,
                                        ) {
                                            messages.push(clean);
                                        }
                                    }
                                    continue;
                                }
                                if let Some(clean) = self.normalize_message(
                                    first,
                                    &item_id,
                                    Some(&channel_name),
                                    opts.raw,
                                ) {
                                    messages.push(clean);
                                }
                            } else if let Ok(rep) = self.api(
                                "conversations.replies",
                                &[
                                    ("channel", &item_id),
                                    ("ts", &ts),
                                    ("oldest", &ts),
                                    ("latest", &ts),
                                    ("inclusive", "true"),
                                    ("limit", &max_str),
                                ],
                            ) && let Some(rmsgs) =
                                rep.get("messages").and_then(Value::as_array)
                                && !rmsgs.is_empty()
                            {
                                for rm in rmsgs {
                                    if let Some(clean) = self.normalize_message(
                                        rm,
                                        &item_id,
                                        Some(&channel_name),
                                        opts.raw,
                                    ) {
                                        messages.push(clean);
                                    }
                                }
                            }
                        }
                        Err(_) => {
                            messages.push(CleanMessage {
                                ts: ts.clone(),
                                iso: date_created,
                                channel_id: item_id.clone(),
                                channel_name: Some(channel_name),
                                author: "unknown".to_string(),
                                author_id: None,
                                bot_name: None,
                                text: "[message content unavailable — channel access denied]"
                                    .to_string(),
                                thread_ts: None,
                                reply_count: 0,
                                reactions: Vec::new(),
                                files: Vec::new(),
                                attachment_ids: Vec::new(),
                                has_media: false,
                                permalink: self.permalink(&item_id, &ts),
                                raw: None,
                            });
                        }
                    }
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
        Ok(SavedListResult {
            items,
            hidden_by_read_policy: hidden,
            messages: if opts.include_messages {
                Some(messages)
            } else {
                None
            },
        })
    }

    pub fn saved_update(
        &mut self,
        item_id: &str,
        ts: &str,
        mark: Option<&str>,
        date_due: Option<i64>,
    ) -> Result<ActionResult> {
        self.policy
            .check_channel_write("update saved item", item_id)?;
        if mark.is_none() && date_due.is_none() {
            return Err(SlackError::usage(
                "at least one of --mark or --due must be provided",
                None,
            ));
        }
        let due_str = date_due.map(|d| d.to_string());
        let mut params = vec![("item_type", "message"), ("item_id", item_id), ("ts", ts)];
        if let Some(m) = mark {
            params.push(("mark", m));
        }
        if let Some(d) = due_str.as_deref() {
            params.push(("date_due", d));
        }
        self.api("saved.update", &params)?;
        Ok(ActionResult {
            ok: true,
            message: format!("Updated saved item {item_id} @ {ts}"),
            channel_id: Some(item_id.to_string()),
            ts: Some(ts.to_string()),
        })
    }

    pub fn saved_clear_completed(&mut self) -> Result<ActionResult> {
        self.policy.check_write("clear completed saved items")?;
        self.api("saved.clearCompleted", &[])?;
        Ok(ActionResult {
            ok: true,
            message: "Cleared all completed saved items".to_string(),
            channel_id: None,
            ts: None,
        })
    }
}

fn count_content(msgs: &[Value]) -> u64 {
    msgs.iter()
        .filter(|m| !SlackClient::is_activity_subtype(m))
        .count() as u64
}

const CHANNEL_TYPES: [&str; 5] = ["all", "dm", "group_dm", "partner", "internal"];

fn parse_channel_types(raw: &str) -> Result<Vec<&str>> {
    let types: Vec<&str> = raw
        .split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect();
    if types.is_empty() {
        return Err(SlackError::usage("--types cannot be empty", None));
    }
    if let Some(bad) = types.iter().find(|t| !CHANNEL_TYPES.contains(t)) {
        return Err(SlackError::usage(
            format!("unknown channel type '{bad}'"),
            Some(format!("Use one or more of: {}", CHANNEL_TYPES.join(", "))),
        ));
    }
    Ok(types)
}
