use serde_json::Value;

use super::{ActionResult, SlackClient, UserGroupInfo};
use crate::error::{Result, SlackError};
use crate::format::unix_to_iso;

impl SlackClient {
    fn parse_usergroup(g: &Value) -> UserGroupInfo {
        let fmt_ts = |key: &str| {
            g.get(key)
                .and_then(Value::as_i64)
                .filter(|&n| n != 0)
                .map(unix_to_iso)
                .unwrap_or_default()
        };
        let users = g
            .get("users")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        UserGroupInfo {
            id: g
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            name: g
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            handle: g
                .get("handle")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            description: g
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            user_count: g.get("user_count").and_then(Value::as_u64).unwrap_or(0),
            is_external: g
                .get("is_external")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            date_create: fmt_ts("date_create"),
            date_update: fmt_ts("date_update"),
            users,
        }
    }

    pub fn usergroups_list(
        &mut self,
        include_users: bool,
        include_disabled: bool,
    ) -> Result<Vec<UserGroupInfo>> {
        let res = self.api(
            "usergroups.list",
            &[
                (
                    "include_users",
                    if include_users { "true" } else { "false" },
                ),
                ("include_count", "true"),
                (
                    "include_disabled",
                    if include_disabled { "true" } else { "false" },
                ),
            ],
        )?;
        Ok(res
            .get("usergroups")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().map(Self::parse_usergroup).collect())
            .unwrap_or_default())
    }

    pub fn usergroups_me_list(&mut self) -> Result<Vec<UserGroupInfo>> {
        let uid = self.session.user_id.clone();
        let all = self.usergroups_list(true, false)?;
        Ok(all
            .into_iter()
            .filter(|g| g.users.iter().any(|u| u == &uid))
            .collect())
    }

    fn check_usergroup_channels(&self, action: &str, channels: Option<&str>) -> Result<()> {
        channels
            .into_iter()
            .flat_map(|c| c.split(','))
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .try_for_each(|c| self.policy.check_channel_write(action, c))
    }

    pub fn usergroups_create(
        &mut self,
        name: &str,
        handle: Option<&str>,
        description: Option<&str>,
        channels: Option<&str>,
    ) -> Result<UserGroupInfo> {
        self.policy.check_write("create usergroup")?;
        self.check_usergroup_channels("create usergroup", channels)?;
        let mut params = vec![("name", name)];
        if let Some(h) = handle {
            params.push(("handle", h));
        }
        if let Some(d) = description {
            params.push(("description", d));
        }
        if let Some(c) = channels {
            params.push(("channels", c));
        }
        let res = self.api("usergroups.create", &params)?;
        let ug = res.get("usergroup").ok_or_else(|| {
            SlackError::general("Slack API 'usergroups.create' missing usergroup")
        })?;
        Ok(Self::parse_usergroup(ug))
    }

    pub fn usergroups_update(
        &mut self,
        usergroup_id: &str,
        name: Option<&str>,
        handle: Option<&str>,
        description: Option<&str>,
        channels: Option<&str>,
    ) -> Result<UserGroupInfo> {
        self.policy.check_write("update usergroup")?;
        if name.is_none() && handle.is_none() && description.is_none() && channels.is_none() {
            return Err(SlackError::usage(
                "at least one of --name, --handle, --description, or --channels is required",
                None,
            ));
        }
        self.check_usergroup_channels("update usergroup", channels)?;
        let mut params = vec![("usergroup", usergroup_id)];
        if let Some(n) = name {
            params.push(("name", n));
        }
        if let Some(h) = handle {
            params.push(("handle", h));
        }
        if let Some(d) = description {
            params.push(("description", d));
        }
        if let Some(c) = channels {
            params.push(("channels", c));
        }
        let res = self.api("usergroups.update", &params)?;
        let ug = res.get("usergroup").ok_or_else(|| {
            SlackError::general("Slack API 'usergroups.update' missing usergroup")
        })?;
        Ok(Self::parse_usergroup(ug))
    }

    pub fn usergroups_set_members(
        &mut self,
        usergroup_id: &str,
        users_csv: &str,
    ) -> Result<UserGroupInfo> {
        self.policy.check_write("update usergroup members")?;
        let res = self.api(
            "usergroups.users.update",
            &[("usergroup", usergroup_id), ("users", users_csv)],
        )?;
        let ug = res.get("usergroup").ok_or_else(|| {
            SlackError::general("Slack API 'usergroups.users.update' missing usergroup")
        })?;
        Ok(Self::parse_usergroup(ug))
    }

    pub fn usergroups_me_membership(
        &mut self,
        usergroup_id: &str,
        join: bool,
    ) -> Result<ActionResult> {
        let action = if join {
            "join usergroup"
        } else {
            "leave usergroup"
        };
        self.policy.check_write(action)?;
        let uid = self.session.user_id.clone();
        let res = self.api("usergroups.users.list", &[("usergroup", usergroup_id)])?;
        let mut members: Vec<String> = res
            .get("users")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let is_member = members.iter().any(|u| u == &uid);
        if join {
            if is_member {
                return Ok(ActionResult {
                    ok: true,
                    message: format!("Already a member of usergroup {usergroup_id}"),
                    channel_id: None,
                    ts: None,
                });
            }
            members.push(uid);
        } else {
            if !is_member {
                return Ok(ActionResult {
                    ok: true,
                    message: format!("Not a member of usergroup {usergroup_id}"),
                    channel_id: None,
                    ts: None,
                });
            }
            members.retain(|u| u != &uid);
        }
        let csv = members.join(",");
        let updated = self.usergroups_set_members(usergroup_id, &csv)?;
        let verb = if join { "Joined" } else { "Left" };
        Ok(ActionResult {
            ok: true,
            message: format!("{verb} usergroup {} ({})", updated.name, updated.id),
            channel_id: None,
            ts: None,
        })
    }
}
