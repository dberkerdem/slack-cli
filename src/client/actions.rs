use std::io::Read;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::Value;
use url::Url;

use super::{ActionResult, DownloadedFile, SendOpts, SendResult, SlackClient};
use crate::error::{Result, SlackError};
use crate::format::{is_text_mimetype, is_unfurling_enabled, markdown_to_blocks};

fn is_slack_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("slack.com") || host.to_ascii_lowercase().ends_with(".slack.com")
}

/// Ensure we only attach Slack credentials (`Authorization` + `Cookie`) to trusted hosts.
///
/// In production (`https://*.slack.com`), requires `https` and a `*.slack.com` host.
/// For custom/test endpoints (e.g. local mock server), requires matching scheme and host.
pub(crate) fn validate_download_url(download_url: &str, api_base: &str) -> Result<()> {
    let target = Url::parse(download_url)
        .map_err(|_| SlackError::general("file download URL is invalid"))?;
    let target_host = target
        .host_str()
        .ok_or_else(|| SlackError::general("file download URL is missing a host"))?;

    let api = Url::parse(api_base)
        .map_err(|_| SlackError::general("configured Slack API base URL is invalid"))?;
    let api_host = api.host_str().unwrap_or_default();

    let allowed = if api.scheme() == "https" && is_slack_host(api_host) {
        target.scheme() == "https" && is_slack_host(target_host)
    } else {
        target.scheme() == api.scheme() && target_host.eq_ignore_ascii_case(api_host)
    };

    if !allowed {
        return Err(SlackError::general(format!(
            "refusing to send Slack credentials to untrusted download host '{target_host}'"
        )));
    }
    Ok(())
}

impl SlackClient {
    pub fn download_file(&mut self, file_id: &str, max_bytes: u64) -> Result<DownloadedFile> {
        let info = self.api("files.info", &[("file", file_id)])?;
        let file = info
            .get("file")
            .ok_or_else(|| SlackError::not_found(format!("file '{file_id}' not found"), None))?;
        let mut share_ids = Vec::new();
        for key in ["channels", "groups", "ims"] {
            if let Some(arr) = file.get(key).and_then(Value::as_array) {
                for id in arr.iter().filter_map(Value::as_str) {
                    if !id.is_empty() {
                        share_ids.push(id.to_string());
                    }
                }
            }
        }
        if !share_ids.is_empty() && !share_ids.iter().any(|id| self.check_readable(id).is_ok()) {
            return Err(SlackError::read_blocked(
                format!(
                    "refusing to download file '{file_id}': it is only shared in conversations blocked by the read policy"
                ),
                Some("Run 'slack doctor' to see the active read policy.".into()),
            ));
        }
        let size = file.get("size").and_then(Value::as_u64).unwrap_or(0);
        if size > max_bytes {
            return Err(SlackError::usage(
                format!("file size {size} bytes exceeds limit of {max_bytes} bytes"),
                Some("Increase --max-bytes to download larger files.".into()),
            ));
        }
        let download_url = file
            .get("url_private_download")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                file.get("url_private")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            })
            .ok_or_else(|| {
                SlackError::general(format!("file '{file_id}' has no downloadable URL"))
            })?;

        validate_download_url(download_url, &self.endpoints.api_base)?;

        let resp = self
            .http
            .get(download_url)
            .header("Authorization", format!("Bearer {}", self.session.token))
            .header("Cookie", format!("d={}", self.session.cookie))
            .send()
            .map_err(|e| SlackError::general(format!("file download network error: {e}")))?;
        if !resp.status().is_success() {
            return Err(SlackError::general(format!(
                "file download returned HTTP {}",
                resp.status().as_u16()
            )));
        }

        let mut bytes = Vec::new();
        resp.take(max_bytes.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|e| SlackError::general(format!("file download read error: {e}")))?;

        if bytes.len() as u64 > max_bytes {
            return Err(SlackError::usage(
                format!("downloaded size exceeds limit of {max_bytes} bytes"),
                Some("Increase --max-bytes to download larger files.".into()),
            ));
        }

        let filename = file
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(file_id)
            .to_string();
        let mimetype = file
            .get("mimetype")
            .and_then(Value::as_str)
            .unwrap_or("application/octet-stream")
            .to_string();

        let (encoding, content) = if is_text_mimetype(&mimetype) {
            (
                "utf-8".to_string(),
                String::from_utf8_lossy(&bytes).into_owned(),
            )
        } else {
            ("base64".to_string(), BASE64.encode(&bytes))
        };

        Ok(DownloadedFile {
            file_id: file_id.to_string(),
            filename,
            mimetype,
            size: bytes.len(),
            encoding,
            content,
            raw_bytes: bytes,
        })
    }

    pub fn send_message(&mut self, opts: SendOpts<'_>) -> Result<SendResult> {
        let text = opts.text.unwrap_or("").to_string();
        let blocks: Option<Value> = if let Some(raw_blocks) = opts.blocks_json {
            let parsed: Value = serde_json::from_str(raw_blocks).map_err(|e| {
                SlackError::usage(
                    format!("invalid --blocks JSON: {e}"),
                    Some("Pass a valid Slack Block Kit JSON array.".into()),
                )
            })?;
            if !parsed.is_array() {
                return Err(SlackError::usage(
                    "--blocks must be a JSON array",
                    Some(
                        "Example: '[{\"type\":\"section\",\"text\":{\"type\":\"mrkdwn\",\"text\":\"hi\"}}]'"
                            .into(),
                    ),
                ));
            }
            Some(parsed)
        } else if text.trim().is_empty() {
            return Err(SlackError::usage(
                "message text or --blocks is required",
                None,
            ));
        } else if opts.content_type == "markdown" {
            Some(markdown_to_blocks(&text)?)
        } else {
            None
        };

        let (channel_id, channel_name) = self.resolve_channel(opts.channel)?;
        let unfurl = is_unfurling_enabled(&text, opts.unfurl);

        if opts.dry_run {
            return Ok(SendResult {
                dry_run: true,
                channel_id,
                channel_name,
                ts: None,
                thread_ts: opts.thread_ts.map(str::to_string),
                unfurl,
                marked_read: false,
                mark_read_error: None,
                text,
                blocks,
            });
        }

        self.policy.check_send(&channel_id, opts.confirmed)?;

        let blocks_str = blocks.as_ref().map(|b| b.to_string());
        let mrkdwn_str = if opts.content_type == "plain" {
            "false"
        } else {
            "true"
        };
        let unfurl_str = if unfurl { "true" } else { "false" };

        let mut params = vec![
            ("channel", channel_id.as_str()),
            ("text", text.as_str()),
            ("mrkdwn", mrkdwn_str),
            ("unfurl_links", unfurl_str),
            ("unfurl_media", unfurl_str),
        ];
        if let Some(tts) = opts.thread_ts {
            params.push(("thread_ts", tts));
        }
        if let Some(b) = blocks_str.as_deref() {
            params.push(("blocks", b));
        }

        let res = self.api("chat.postMessage", &params)?;
        let posted_ts = res.get("ts").and_then(Value::as_str).map(str::to_string);

        let mut marked_read = false;
        let mut mark_read_error = None;
        if opts.mark_read
            && let Some(ts_val) = posted_ts.as_deref()
        {
            match self.api(
                "conversations.mark",
                &[("channel", &channel_id), ("ts", ts_val)],
            ) {
                Ok(_) => marked_read = true,
                Err(e) => mark_read_error = Some(e.message),
            }
        }

        Ok(SendResult {
            dry_run: false,
            channel_id,
            channel_name,
            ts: posted_ts,
            thread_ts: opts.thread_ts.map(str::to_string),
            unfurl,
            marked_read,
            mark_read_error,
            text,
            blocks,
        })
    }

    pub fn add_reaction(&mut self, channel: &str, ts: &str, emoji: &str) -> Result<ActionResult> {
        let (channel_id, _) = self.resolve_channel(channel)?;
        self.policy
            .check_channel_write("add reaction", &channel_id)?;
        let clean_emoji = emoji.trim().trim_matches(':');
        if clean_emoji.is_empty() {
            return Err(SlackError::usage("emoji name cannot be empty", None));
        }
        self.api(
            "reactions.add",
            &[
                ("channel", &channel_id),
                ("timestamp", ts),
                ("name", clean_emoji),
            ],
        )?;
        Ok(ActionResult {
            ok: true,
            message: format!("Added :{clean_emoji}: to {channel_id} @ {ts}"),
            channel_id: Some(channel_id),
            ts: Some(ts.to_string()),
        })
    }

    pub fn remove_reaction(
        &mut self,
        channel: &str,
        ts: &str,
        emoji: &str,
    ) -> Result<ActionResult> {
        let (channel_id, _) = self.resolve_channel(channel)?;
        self.policy
            .check_channel_write("remove reaction", &channel_id)?;
        let clean_emoji = emoji.trim().trim_matches(':');
        if clean_emoji.is_empty() {
            return Err(SlackError::usage("emoji name cannot be empty", None));
        }
        self.api(
            "reactions.remove",
            &[
                ("channel", &channel_id),
                ("timestamp", ts),
                ("name", clean_emoji),
            ],
        )?;
        Ok(ActionResult {
            ok: true,
            message: format!("Removed :{clean_emoji}: from {channel_id} @ {ts}"),
            channel_id: Some(channel_id),
            ts: Some(ts.to_string()),
        })
    }

    pub fn mark_conversation(&mut self, channel: &str, ts: Option<&str>) -> Result<ActionResult> {
        let (channel_id, _) = self.resolve_channel(channel)?;
        self.policy
            .check_channel_write("mark conversation as read", &channel_id)?;
        let target_ts = match ts {
            Some(t) if !t.trim().is_empty() => t.trim().to_string(),
            _ => {
                let hist = self.api(
                    "conversations.history",
                    &[("channel", &channel_id), ("limit", "1")],
                )?;
                let latest = hist
                    .pointer("/messages/0/ts")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                match latest {
                    Some(t) => t,
                    None => {
                        return Ok(ActionResult {
                            ok: true,
                            message: format!("No messages to mark as read in {channel_id}"),
                            channel_id: Some(channel_id),
                            ts: None,
                        });
                    }
                }
            }
        };
        self.api(
            "conversations.mark",
            &[("channel", &channel_id), ("ts", &target_ts)],
        )?;
        Ok(ActionResult {
            ok: true,
            message: format!("Marked {channel_id} as read up to {target_ts}"),
            channel_id: Some(channel_id),
            ts: Some(target_ts),
        })
    }

    pub fn join_channel(&mut self, channel: &str) -> Result<ActionResult> {
        let (channel_id, _) = self.resolve_channel(channel)?;
        self.policy
            .check_channel_write("join channel", &channel_id)?;
        self.api("conversations.join", &[("channel", &channel_id)])?;
        Ok(ActionResult {
            ok: true,
            message: format!("Joined {channel_id}"),
            channel_id: Some(channel_id),
            ts: None,
        })
    }

    pub fn leave_channel(&mut self, channel: &str) -> Result<ActionResult> {
        let (channel_id, _) = self.resolve_channel(channel)?;
        self.policy
            .check_channel_write("leave channel", &channel_id)?;
        let res = self.api("conversations.leave", &[("channel", &channel_id)])?;
        let not_in = res
            .get("not_in_channel")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let msg = if not_in {
            format!("Not a member of {channel_id}")
        } else {
            format!("Left {channel_id}")
        };
        Ok(ActionResult {
            ok: true,
            message: msg,
            channel_id: Some(channel_id),
            ts: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_download_url_enforces_trusted_hosts() {
        let prod = "https://slack.com/api";
        assert!(validate_download_url("https://files.slack.com/files-pri/T1/a.png", prod).is_ok());
        assert!(validate_download_url("https://slack.com/files/a.png", prod).is_ok());
        assert!(validate_download_url("http://files.slack.com/files-pri/T1/a.png", prod).is_err());
        assert!(validate_download_url("https://evil.example.com/a.png", prod).is_err());
        assert!(validate_download_url("https://not-slack.com/a.png", prod).is_err());
        assert!(validate_download_url("not a url", prod).is_err());

        let local = "http://127.0.0.1:8080/api";
        assert!(validate_download_url("http://127.0.0.1:8080/files/a.png", local).is_ok());
        assert!(validate_download_url("https://evil.example.com/a.png", local).is_err());
    }
}
