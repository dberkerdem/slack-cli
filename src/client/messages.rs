use serde_json::Value;

use super::{
    CleanMessage, HistoryOpts, MessagePage, SearchOpts, SearchPage, SlackClient, ThreadOpts,
};
use crate::error::{Result, SlackError};
use crate::format::{
    HistoryLimit, build_date_filters, clean_slack_text, decode_cursor, encode_cursor,
    extract_attachments_text, extract_blocks_text, extract_email_files_text,
    extract_thread_ts_from_url, has_image_blocks, now_unix_secs, parse_limit_or_duration,
    parse_permalink, split_and_build_search_query, ts_to_iso,
};

impl SlackClient {
    pub(super) fn normalize_message(
        &mut self,
        msg: &Value,
        channel_id: &str,
        channel_name: Option<&str>,
        include_raw: bool,
    ) -> Option<CleanMessage> {
        let ts = msg.get("ts").and_then(Value::as_str)?.to_string();
        let author_id = msg.get("user").and_then(Value::as_str).map(str::to_string);
        let bot_name = msg
            .pointer("/bot_profile/name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let author = if let Some(uid) = author_id.as_deref() {
            self.resolve_user_label(uid)
        } else if let Some(uname) = msg
            .get("username")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            uname.to_string()
        } else if let Some(bname) = bot_name.as_deref() {
            bname.to_string()
        } else if let Some(bid) = msg.get("bot_id").and_then(Value::as_str) {
            bid.to_string()
        } else {
            "unknown".to_string()
        };

        let mut raw_text = msg
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        if raw_text.trim().is_empty()
            && let Some(blocks) = msg.get("blocks")
        {
            let bt = extract_blocks_text(blocks);
            if !bt.is_empty() {
                raw_text = bt;
            }
        }
        if raw_text.trim().is_empty()
            && let Some(files) = msg.get("files")
        {
            let et = extract_email_files_text(files);
            if !et.is_empty() {
                raw_text = et;
            }
        }
        if let Some(atts) = msg.get("attachments") {
            let at = extract_attachments_text(atts);
            if !at.is_empty() {
                if raw_text.trim().is_empty() {
                    raw_text = at;
                } else {
                    raw_text.push('\n');
                    raw_text.push_str(&at);
                }
            }
        }

        // Move channel_meta_cache out without cloning so clean_slack_text can borrow it
        // while still allowing mutable user-cache lookups on `self`.
        let chan_meta = std::mem::take(&mut self.channel_meta_cache);
        let text = clean_slack_text(
            &raw_text,
            |uid| self.resolve_user_label(uid),
            |cid| chan_meta.get(cid).map(|m| m.name.clone()),
        );
        self.channel_meta_cache = chan_meta;

        let permalink = msg
            .get("permalink")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| self.permalink(channel_id, &ts));

        let thread_ts = msg
            .get("thread_ts")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| extract_thread_ts_from_url(&permalink));
        let reply_count = msg.get("reply_count").and_then(Value::as_u64).unwrap_or(0);

        let reactions = msg
            .get("reactions")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|r| {
                        let name = r.get("name").and_then(Value::as_str)?;
                        let count = r.get("count").and_then(Value::as_u64).unwrap_or(1);
                        Some(format!(":{name}:({count})"))
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut files = Vec::new();
        let mut attachment_ids = Vec::new();
        if let Some(arr) = msg.get("files").and_then(Value::as_array) {
            for f in arr {
                let fid = f.get("id").and_then(Value::as_str);
                let name = f
                    .get("name")
                    .or_else(|| f.get("title"))
                    .and_then(Value::as_str);
                let url = f
                    .get("url_private")
                    .or_else(|| f.get("permalink"))
                    .and_then(Value::as_str);
                if let Some(n) = name {
                    files.push(match url {
                        Some(u) => format!("{n} ({u})"),
                        None => n.to_string(),
                    });
                }
                if let Some(id) = fid {
                    attachment_ids.push(match name {
                        Some(n) => format!("{id} ({n})"),
                        None => id.to_string(),
                    });
                }
            }
        }

        let has_media = !files.is_empty()
            || !attachment_ids.is_empty()
            || msg.get("blocks").is_some_and(has_image_blocks);

        Some(CleanMessage {
            iso: ts_to_iso(&ts),
            ts,
            channel_id: channel_id.to_string(),
            channel_name: channel_name.map(str::to_string),
            author,
            author_id,
            bot_name,
            text,
            thread_ts,
            reply_count,
            reactions,
            files,
            attachment_ids,
            has_media,
            permalink,
            raw: if include_raw { Some(msg.clone()) } else { None },
        })
    }

    /// Builds the `in:` search value. Slack matches channels by name and DMs by
    /// `<@U...>`, so IDs are resolved; a cold name cache falls back to conversations.info.
    fn search_in_filter(&mut self, ch: &str) -> Result<String> {
        let trimmed = ch.trim();
        if trimmed.starts_with('@') {
            return Ok(self.resolve_user_id_for_search(trimmed));
        }
        let is_id = trimmed.len() >= 9
            && matches!(trimmed.as_bytes()[0], b'C' | b'G' | b'D')
            && trimmed
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
        if !is_id {
            return Ok(format!("#{}", trimmed.trim_start_matches('#')));
        }
        let (_, cached) = self.resolve_channel(trimmed)?;
        if !trimmed.starts_with('D')
            && let Some(name) = cached
        {
            return Ok(format!("#{}", name.trim_start_matches('#')));
        }
        let info = self.api("conversations.info", &[("channel", trimmed)])?;
        let channel = info.get("channel").unwrap_or(&Value::Null);
        if let Some(uid) = channel.get("user").and_then(Value::as_str) {
            return Ok(format!("<@{uid}>"));
        }
        match channel.get("name").and_then(Value::as_str) {
            Some(name) => Ok(format!("#{name}")),
            None => Err(SlackError::not_found(
                format!("cannot resolve a name for channel '{trimmed}'"),
                Some("Pass the channel as #name instead.".into()),
            )),
        }
    }

    pub(super) fn is_activity_subtype(msg: &Value) -> bool {
        match msg.get("subtype").and_then(Value::as_str) {
            None | Some("" | "bot_message" | "thread_broadcast" | "file_share" | "me_message") => {
                false
            }
            Some(_) => true,
        }
    }

    pub fn history(&mut self, opts: HistoryOpts<'_>) -> Result<MessagePage> {
        let (channel_id, channel_name) = self.resolve_readable(opts.channel)?;
        let mut oldest_owned = opts.since.map(str::to_string);
        let mut latest_owned = opts.until.map(str::to_string);

        let slack_limit: usize = match parse_limit_or_duration(opts.limit, now_unix_secs())? {
            HistoryLimit::Count(n) => n,
            HistoryLimit::Duration { oldest, latest } => {
                if oldest_owned.is_none() {
                    oldest_owned = Some(oldest);
                }
                if latest_owned.is_none() {
                    latest_owned = Some(latest);
                }
                100
            }
        };

        let limit_str = slack_limit.to_string();
        let mut params: Vec<(&str, &str)> = vec![
            ("channel", &channel_id),
            ("limit", &limit_str),
            ("inclusive", "false"),
        ];
        if let Some(o) = oldest_owned.as_deref() {
            params.push(("oldest", o));
        }
        if let Some(l) = latest_owned.as_deref() {
            params.push(("latest", l));
        }
        if let Some(c) = opts.cursor {
            params.push(("cursor", c));
        }

        let res = self.api("conversations.history", &params)?;
        let next_cursor = if res
            .get("has_more")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            res.pointer("/response_metadata/next_cursor")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        } else {
            None
        };

        let mut raw_msgs = res
            .get("messages")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        raw_msgs.sort_by(|a, b| {
            let ta = a
                .get("ts")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0);
            let tb = b
                .get("ts")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0);
            ta.total_cmp(&tb)
        });

        let mut messages = Vec::with_capacity(raw_msgs.len());
        for m in &raw_msgs {
            if !opts.include_activity && Self::is_activity_subtype(m) {
                continue;
            }
            if let Some(clean) =
                self.normalize_message(m, &channel_id, channel_name.as_deref(), opts.raw)
            {
                messages.push(clean);
            }
        }
        self.flush_user_cache();
        Ok(MessagePage {
            count: messages.len(),
            next_cursor,
            messages,
        })
    }

    pub fn thread(&mut self, opts: ThreadOpts<'_>) -> Result<MessagePage> {
        let (channel_id, channel_name) = self.resolve_readable(opts.channel)?;
        let mut oldest_owned = opts.since.map(str::to_string);
        let mut latest_owned = opts.until.map(str::to_string);

        let slack_limit: usize = match parse_limit_or_duration(opts.limit, now_unix_secs())? {
            HistoryLimit::Count(n) => n,
            HistoryLimit::Duration { oldest, latest } => {
                if oldest_owned.is_none() {
                    oldest_owned = Some(oldest);
                }
                if latest_owned.is_none() {
                    latest_owned = Some(latest);
                }
                100
            }
        };

        let limit_str = slack_limit.to_string();
        let mut params: Vec<(&str, &str)> = vec![
            ("channel", &channel_id),
            ("ts", opts.ts),
            ("limit", &limit_str),
        ];
        if let Some(o) = oldest_owned.as_deref() {
            params.push(("oldest", o));
        }
        if let Some(l) = latest_owned.as_deref() {
            params.push(("latest", l));
        }
        if let Some(c) = opts.cursor {
            params.push(("cursor", c));
        }

        let res = self.api("conversations.replies", &params)?;
        let next_cursor = if res
            .get("has_more")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            res.pointer("/response_metadata/next_cursor")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        } else {
            None
        };
        let raw_msgs = res
            .get("messages")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut messages = Vec::with_capacity(raw_msgs.len());
        for m in &raw_msgs {
            if !opts.include_activity && Self::is_activity_subtype(m) {
                continue;
            }
            if let Some(clean) =
                self.normalize_message(m, &channel_id, channel_name.as_deref(), opts.raw)
            {
                messages.push(clean);
            }
        }
        self.flush_user_cache();
        Ok(MessagePage {
            count: messages.len(),
            next_cursor,
            messages,
        })
    }

    pub fn search(&mut self, opts: SearchOpts<'_>) -> Result<SearchPage> {
        // Permalink shortcut (matches slack-mcp-server): return the single referenced message.
        if let Some(q) = opts.query.map(str::trim)
            && let Some((ch_id, msg_ts, parent_ts)) = parse_permalink(q)
        {
            let (_, ch_name) = self.resolve_readable(&ch_id)?;
            let msgs = self.fetch_single_message(
                &ch_id,
                ch_name.as_deref(),
                &msg_ts,
                parent_ts.as_deref(),
                opts.raw,
            )?;
            self.flush_user_cache();
            return Ok(SearchPage {
                total: msgs.len() as u64,
                returned: msgs.len(),
                hidden_by_read_policy: 0,
                next_cursor: None,
                messages: msgs,
            });
        }

        let mut extra_filters: Vec<(&str, String)> = Vec::new();
        if opts.threads_only {
            extra_filters.push(("is", "thread".to_string()));
        }
        if let Some(ch) = opts.channel {
            let filter = self.search_in_filter(ch)?;
            extra_filters.push(("in", filter));
        } else if let Some(dm) = opts.dm {
            self.read_policy.check_dm(dm)?;
            let u = self.resolve_user_id_for_search(dm);
            extra_filters.push(("in", u));
        }
        if let Some(w) = opts.with_user {
            let u = self.resolve_user_id_for_search(w);
            extra_filters.push(("with", u));
        }
        if let Some(f) = opts.from_user {
            let u = self.resolve_user_id_for_search(f);
            extra_filters.push(("from", u));
        }

        let date_filters = build_date_filters(
            opts.before,
            opts.after,
            opts.on,
            opts.during,
            now_unix_secs() as i64,
        )?;
        extra_filters.extend(date_filters);

        let full_query = split_and_build_search_query(opts.query.unwrap_or(""), &extra_filters);
        if full_query.is_empty() {
            return Err(SlackError::usage(
                "search query or at least one filter is required",
                Some("Pass a query or flags like --channel, --from, --with, --after.".into()),
            ));
        }

        let page = match opts.cursor {
            Some(c) if !c.trim().is_empty() => decode_cursor(c, "page")?.max(1),
            _ => 1,
        };
        let count_str = opts.limit.clamp(1, 100).to_string();
        let page_str = page.to_string();

        let res = self.api(
            "search.messages",
            &[
                ("query", &full_query),
                ("count", &count_str),
                ("page", &page_str),
                ("sort", opts.sort),
                ("sort_dir", "desc"),
            ],
        )?;

        let total = res
            .pointer("/messages/total")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let page_count = res
            .pointer("/messages/pagination/page_count")
            .and_then(Value::as_u64)
            .unwrap_or(1) as usize;
        let next_cursor = if page < page_count {
            Some(encode_cursor("page", page + 1))
        } else {
            None
        };

        let matches = res
            .pointer("/messages/matches")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        let mut out = Vec::with_capacity(matches.len());
        let mut hidden = 0usize;
        for m in &matches {
            let ch = m.get("channel");
            let ch_id = ch
                .and_then(|c| c.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let ch_name = ch.and_then(|c| c.get("name")).and_then(Value::as_str);
            let is_im = ch
                .and_then(|c| c.get("is_im"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let is_mpim = ch
                .and_then(|c| c.get("is_mpim"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let readable = if ch_id.starts_with('D') || is_im || is_mpim {
                self.read_policy.allow_dms
            } else if let (Some(private), Some(ext)) = (
                ch.and_then(|c| c.get("is_private"))
                    .and_then(Value::as_bool),
                ch.and_then(|c| c.get("is_ext_shared"))
                    .and_then(Value::as_bool),
            ) {
                self.read_policy
                    .check_read(ch_id, ch_name, false, private, ext)
                    .is_ok()
            } else {
                self.check_readable(ch_id).is_ok()
            };
            if !readable {
                hidden += 1;
                continue;
            }
            if let Some(clean) = self.normalize_message(m, ch_id, ch_name, opts.raw) {
                out.push(clean);
            }
        }
        self.flush_user_cache();
        Ok(SearchPage {
            total,
            returned: out.len(),
            hidden_by_read_policy: hidden,
            next_cursor,
            messages: out,
        })
    }

    fn fetch_single_message(
        &mut self,
        channel_id: &str,
        channel_name: Option<&str>,
        ts: &str,
        parent_ts: Option<&str>,
        include_raw: bool,
    ) -> Result<Vec<CleanMessage>> {
        if let Some(pts) = parent_ts
            && pts != ts
        {
            let res = self.api(
                "conversations.replies",
                &[
                    ("channel", channel_id),
                    ("ts", pts),
                    ("oldest", ts),
                    ("latest", ts),
                    ("inclusive", "true"),
                    ("limit", "5"),
                ],
            )?;
            let msgs = res
                .get("messages")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut out = Vec::new();
            for m in &msgs {
                if m.get("ts").and_then(Value::as_str) == Some(ts)
                    && let Some(clean) =
                        self.normalize_message(m, channel_id, channel_name, include_raw)
                {
                    out.push(clean);
                }
            }
            if !out.is_empty() {
                return Ok(out);
            }
        }

        let res = self.api(
            "conversations.history",
            &[
                ("channel", channel_id),
                ("oldest", ts),
                ("latest", ts),
                ("inclusive", "true"),
                ("limit", "1"),
            ],
        )?;
        let msgs = res
            .get("messages")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut out = Vec::new();
        for m in &msgs {
            if let Some(clean) = self.normalize_message(m, channel_id, channel_name, include_raw) {
                out.push(clean);
            }
        }
        Ok(out)
    }
}
