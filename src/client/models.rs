use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChannelInfo {
    pub id: String,
    pub name: String,
    pub private: bool,
    pub is_im: bool,
    pub is_mpim: bool,
    #[serde(default)]
    pub is_ext_shared: bool,
    #[serde(default)]
    pub member_count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dm_user_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    pub team_id: String,
    pub team: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserInfo {
    pub id: String,
    pub handle: String,
    pub display_name: String,
    pub real_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub email: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    pub is_bot: bool,
    #[serde(default)]
    pub deleted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dm_channel_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct CleanMessage {
    pub ts: String,
    pub iso: String,
    pub channel_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_name: Option<String>,
    pub author: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bot_name: Option<String>,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_ts: Option<String>,
    #[serde(skip_serializing_if = "is_zero")]
    pub reply_count: u64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reactions: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachment_ids: Vec<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub has_media: bool,
    pub permalink: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw: Option<Value>,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

fn is_zero_usize(n: &usize) -> bool {
    *n == 0
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, Serialize)]
pub struct ChannelPage {
    pub total: usize,
    pub returned: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub channels: Vec<ChannelInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MessagePage {
    pub count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub messages: Vec<CleanMessage>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchPage {
    pub total: u64,
    pub returned: usize,
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub hidden_by_read_policy: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub messages: Vec<CleanMessage>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct UnreadChannel {
    pub channel_id: String,
    pub channel_name: String,
    pub channel_type: String,
    pub unread_count: u64,
    /// True when unread_count is a lower bound (history page cap or no history).
    pub unread_count_capped: bool,
    pub mention_count: u64,
    pub last_read: String,
    pub latest: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UnreadsResult {
    pub unread_channels: Vec<UnreadChannel>,
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub hidden_by_read_policy: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub messages: Option<Vec<CleanMessage>>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SavedItem {
    pub item_id: String,
    pub channel_id: String,
    pub channel_name: String,
    pub ts: String,
    pub date_created: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub date_due: String,
    pub state: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SavedListResult {
    pub items: Vec<SavedItem>,
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub hidden_by_read_policy: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub messages: Option<Vec<CleanMessage>>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct UserGroupInfo {
    pub id: String,
    pub name: String,
    pub handle: String,
    pub description: String,
    pub user_count: u64,
    pub is_external: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub date_create: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub date_update: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub users: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DownloadedFile {
    pub file_id: String,
    pub filename: String,
    pub mimetype: String,
    pub size: usize,
    pub encoding: String,
    pub content: String,
    #[serde(skip_serializing)]
    pub raw_bytes: Vec<u8>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SendResult {
    pub dry_run: bool,
    pub channel_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ts: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_ts: Option<String>,
    pub unfurl: bool,
    pub marked_read: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mark_read_error: Option<String>,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocks: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ActionResult {
    pub ok: bool,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ts: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ListChannelsOpts<'a> {
    pub all: bool,
    pub types: &'a str,
    pub filter: Option<&'a str>,
    pub filter_targets: &'a str,
    pub sort: &'a str,
    pub cursor: Option<&'a str>,
    pub limit: usize,
    pub refresh: bool,
}

#[derive(Debug, Clone)]
pub struct HistoryOpts<'a> {
    pub channel: &'a str,
    pub since: Option<&'a str>,
    pub until: Option<&'a str>,
    pub limit: &'a str,
    pub cursor: Option<&'a str>,
    pub include_activity: bool,
    pub raw: bool,
}

#[derive(Debug, Clone)]
pub struct ThreadOpts<'a> {
    pub channel: &'a str,
    pub ts: &'a str,
    pub since: Option<&'a str>,
    pub until: Option<&'a str>,
    pub limit: &'a str,
    pub cursor: Option<&'a str>,
    pub include_activity: bool,
    pub raw: bool,
}

#[derive(Debug, Clone)]
pub struct SearchOpts<'a> {
    pub query: Option<&'a str>,
    pub channel: Option<&'a str>,
    pub dm: Option<&'a str>,
    pub with_user: Option<&'a str>,
    pub from_user: Option<&'a str>,
    pub before: Option<&'a str>,
    pub after: Option<&'a str>,
    pub on: Option<&'a str>,
    pub during: Option<&'a str>,
    pub threads_only: bool,
    pub sort: &'a str,
    pub cursor: Option<&'a str>,
    pub limit: usize,
    pub raw: bool,
}

#[derive(Debug, Clone)]
pub struct UnreadsOpts<'a> {
    pub include_messages: bool,
    pub channel_types: &'a str,
    pub max_channels: usize,
    pub max_messages_per_channel: usize,
    pub mentions_only: bool,
    pub include_muted: bool,
    pub raw: bool,
}

#[derive(Debug, Clone)]
pub struct SavedListOpts<'a> {
    pub filter: &'a str,
    pub limit: usize,
    pub include_messages: bool,
    pub max_messages_per_item: usize,
    pub raw: bool,
}

#[derive(Debug, Clone)]
pub struct SendOpts<'a> {
    pub channel: &'a str,
    pub text: Option<&'a str>,
    pub thread_ts: Option<&'a str>,
    pub content_type: &'a str,
    pub blocks_json: Option<&'a str>,
    pub unfurl: &'a str,
    pub mark_read: bool,
    pub dry_run: bool,
    pub confirmed: bool,
}
