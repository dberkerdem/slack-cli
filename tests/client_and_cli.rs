mod common;

use std::fs;
use std::process::Command;
use std::time::Duration;

use common::{MockResponse, MockSlackServer, TempDir, TestFactory};
use serde_json::{Value, json};
use slack::cli::{ClientFactory, LiveClientFactory, run_cli, use_json};
use slack::client::{SlackClient, SlackEndpoints, default_cache_dir};
use slack::policy::WritePolicy;

fn run_cmd(factory: &TestFactory, tty: bool, args: &[&str]) -> (u8, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let os_args = args.iter().map(std::ffi::OsString::from).collect();
    let code = run_cli(os_args, tty, factory, &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

fn seed_users_and_channels(server: &MockSlackServer) {
    server.on_api("users.info", |req| {
        let uid = req.form_params().get("user").cloned().unwrap_or_default();
        match uid.as_str() {
            "U01MIKE01" => json!({
                "ok": true,
                "user": {
                    "id": "U01MIKE01",
                    "name": "mike.christopher",
                    "real_name": "Mike Christopher",
                    "profile": {
                        "display_name_normalized": "mike",
                        "real_name": "Mike Christopher",
                        "email": "mike@example.com",
                        "title": "Staff Eng"
                    },
                    "is_bot": false
                }
            }),
            "U01ALICE1" => json!({
                "ok": true,
                "user": {
                    "id": "U01ALICE1",
                    "name": "",
                    "profile": {
                        "display_name": "Alice Display",
                        "real_name": "Alice Smith"
                    },
                    "is_bot": false
                }
            }),
            _ => json!({"ok": false, "error": "user_not_found"}),
        }
    });

    server.on_api("users.conversations", |req| {
        let cursor = req.form_params().get("cursor").cloned().unwrap_or_default();
        if cursor.is_empty() {
            json!({
                "ok": true,
                "channels": [
                    {
                        "id": "C01INFRA1",
                        "name": "infra",
                        "is_private": false,
                        "num_members": 42,
                        "topic": {"value": "Kubernetes and Nomad"},
                        "purpose": {"value": "Fleet ops"}
                    },
                    {
                        "id": "C01PRIV01",
                        "name": "platform-secret",
                        "is_private": true,
                        "num_members": 8
                    },
                    {
                        "id": "C01EXT001",
                        "name": "ext-partner",
                        "is_private": false,
                        "is_ext_shared": true,
                        "num_members": 15
                    },
                    {
                        "id": "D01MIKEDM",
                        "is_im": true,
                        "user": "U01MIKE01"
                    },
                    {
                        "id": "D01NOUSER",
                        "is_im": true
                    },
                    {
                        "id": "G01MPIM01",
                        "name": "mpdm-mike--alice-1",
                        "is_private": true,
                        "is_mpim": true,
                        "num_members": 3
                    },
                    {"name": "missing-id-ignored"}
                ],
                "response_metadata": {"next_cursor": "page2"}
            })
        } else {
            json!({
                "ok": true,
                "channels": [
                    {
                        "id": "C01GEN001",
                        "name": "general",
                        "is_private": false,
                        "num_members": 200
                    }
                ],
                "response_metadata": {"next_cursor": ""}
            })
        }
    });

    server.on_api("conversations.list", |_| {
        json!({
            "ok": true,
            "channels": [
                {"id": "C01INFRA1", "name": "infra", "is_private": false, "num_members": 42},
                {"id": "C01PUBNEW", "name": "public-unjoined", "is_private": false, "num_members": 99}
            ],
            "response_metadata": {"next_cursor": ""}
        })
    });
}

#[test]
fn binary_smoke_and_schema_and_help_and_error_output() {
    let bin = env!("CARGO_BIN_EXE_slack");

    let out = Command::new(bin).arg("schema").output().unwrap();
    assert!(out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["cli"], "slack");
    assert!(v["exit_codes"]["6"].as_str().unwrap().contains("write"));

    let help = Command::new(bin).arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("--read-only"));

    let bad = Command::new(bin)
        .arg("--definitely-unknown-flag")
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));

    // Also test endpoints and cache dir helpers directly without calling real Slack.
    let prod = SlackEndpoints::production();
    assert_eq!(prod.api_base, "https://slack.com/api");
    assert_eq!(prod.edge_base, "https://edgeapi.slack.com/cache");
    let gov = SlackEndpoints::for_domain("slack-gov.com");
    assert_eq!(gov.api_base, "https://slack-gov.com/api");
    assert!(default_cache_dir().to_string_lossy().contains("slack"));

    // LiveClientFactory build_client works with a session without network I/O.
    let live = LiveClientFactory;
    let client = live.build_client(common::sample_session(), WritePolicy::default());
    assert_eq!(client.session.team_id, "T01TESTTEAM");
}

#[test]
fn whoami_channels_filtering_sorting_pagination_and_dm_resolution() {
    let server = MockSlackServer::start();
    seed_users_and_channels(&server);
    let tmp = TempDir::new("channels");
    let factory = TestFactory::new(&server, tmp.path.clone());

    // whoami JSON & text.
    let (code, out, _) = run_cmd(&factory, false, &["slack", "whoami"]);
    assert_eq!(code, 0);
    assert!(out.contains("T01TESTTEAM"));
    let (code, out, _) = run_cmd(&factory, true, &["slack", "--text", "whoami"]);
    assert_eq!(code, 0);
    assert!(out.contains("T01TESTTEAM  acme (@alice)"));

    // schema + --help + parse error via run_cli.
    let (code, out, _) = run_cmd(&factory, false, &["slack", "--json", "schema"]);
    assert_eq!(code, 0);
    assert!(out.contains("unreads"));
    let (code, out, _) = run_cmd(&factory, true, &["slack", "--help"]);
    assert_eq!(code, 0);
    assert!(out.contains("Usage:"));
    let (code, _, err) = run_cmd(&factory, true, &["slack", "--nope"]);
    assert_eq!(code, 2);
    assert!(err.contains("unexpected argument"));

    // Channels: --dms resolves @mike.christopher, filters by topic/purpose, sorts by popularity, paginates.
    let (code, out, err) = run_cmd(
        &factory,
        false,
        &[
            "slack",
            "channels",
            "--dms",
            "--sort",
            "popularity",
            "--limit",
            "2",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let page1: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(page1["channels"][0]["name"], "general");
    assert_eq!(page1["channels"][1]["name"], "infra");
    let cur = page1["next_cursor"].as_str().unwrap().to_string();

    // Follow pagination cursor in text mode.
    let (code, out, _) = run_cmd(
        &factory,
        true,
        &[
            "slack",
            "channels",
            "--dms",
            "--sort",
            "popularity",
            "--limit",
            "2",
            "--cursor",
            &cur,
        ],
    );
    assert_eq!(code, 0);
    assert!(out.contains("ext-partner") || out.contains("priv:platform-secret"));
    assert!(out.contains("pass --cursor"));

    // Filter on topic/purpose and check invalid types fallback.
    let (code, out, _) = run_cmd(
        &factory,
        false,
        &[
            "slack",
            "channels",
            "--types",
            "bogus_type",
            "--filter",
            "nomad",
            "--filter-targets",
            "topic,purpose",
        ],
    );
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["returned"], 1);
    assert_eq!(v["channels"][0]["id"], "C01INFRA1");

    // Filter with invalid filter_targets defaults to name.
    let (code, out, _) = run_cmd(
        &factory,
        false,
        &[
            "slack",
            "channels",
            "--filter",
            "mike",
            "--types",
            "im",
            "--filter-targets",
            "invalid",
        ],
    );
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["channels"][0]["id"], "D01MIKEDM");
    assert_eq!(v["channels"][0]["name"], "@mike.christopher");

    // Text output for DM channel.
    let (code, out, _) = run_cmd(&factory, true, &["slack", "channels", "--types", "im"]);
    assert_eq!(code, 0);
    assert!(out.contains("D01MIKEDM  @mike.christopher"));

    // --all lists workspace-wide channels including unjoined public channel.
    let (code, out, _) = run_cmd(
        &factory,
        false,
        &["slack", "channels", "--all", "--refresh"],
    );
    assert_eq!(code, 0);
    assert!(out.contains("public-unjoined"));
}

#[test]
fn history_and_thread_full_features_and_activity_filtering() {
    let server = MockSlackServer::start();
    seed_users_and_channels(&server);
    server.on_api("conversations.history", |req| {
        let p = req.form_params();
        assert!(p.contains_key("channel"));
        json!({
            "ok": true,
            "has_more": true,
            "response_metadata": {"next_cursor": "hist_cur_2"},
            "messages": [
                {
                    "ts": "1733900002.000200",
                    "user": "U01MIKE01",
                    "text": "hey <#C01INFRA1> check <@U01ALICE1>",
                    "reply_count": 3,
                    "reactions": [{"name": "rocket", "count": 2}],
                    "files": [
                        {"id": "F01LOG01", "name": "err.log", "url_private": "https://files.slack.com/err.log"},
                        {"id": "F02NONAME"}
                    ]
                },
                {
                    "ts": "1733900001.000100",
                    "subtype": "channel_join",
                    "user": "U01MIKE01",
                    "text": "joined"
                },
                {
                    "ts": "1733900003.000300",
                    "subtype": "bot_message",
                    "bot_profile": {"name": "PagerDuty"},
                    "text": "",
                    "blocks": [
                        {"type": "header", "text": {"type": "plain_text", "text": "Alert Fired"}},
                        {"type": "image", "image_url": "https://img/x.png"}
                    ],
                    "attachments": [{"title": "Incident", "text": "CPU high"}]
                },
                {
                    "ts": "1733900004.000400",
                    "username": "AlertBot",
                    "text": "",
                    "files": [{"filetype": "email", "subject": "Downtime Notice"}]
                },
                {
                    "ts": "1733900005.000500",
                    "bot_id": "B01RAWBOT",
                    "text": "bot id only"
                },
                {
                    "ts": "1733900006.000600",
                    "text": "anonymous msg"
                }
            ]
        })
    });
    server.on_api("conversations.replies", |_| {
        json!({
            "ok": true,
            "has_more": true,
            "response_metadata": {"next_cursor": "rep_cur_2"},
            "messages": [
                {"ts": "1733900002.000200", "thread_ts": "1733900002.000200", "user": "U01MIKE01", "text": "root"},
                {"ts": "1733900009.000900", "thread_ts": "1733900002.000200", "subtype": "channel_topic", "text": "topic changed"},
                {"ts": "1733900010.001000", "thread_ts": "1733900002.000200", "user": "U01ALICE1", "text": "reply"}
            ]
        })
    });

    let tmp = TempDir::new("history");
    let factory = TestFactory::new(&server, tmp.path.clone());

    // Warm channel cache first so <#C01INFRA1> resolves in message text.
    let (code, _, _) = run_cmd(&factory, false, &["slack", "channels", "--dms"]);
    assert_eq!(code, 0);

    // History by @username DM, duration limit "1d", excludes channel_join by default.
    let (code, out, err) = run_cmd(
        &factory,
        false,
        &[
            "slack",
            "history",
            "@mike.christopher",
            "--limit",
            "1d",
            "--raw",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["count"], 5);
    assert_eq!(v["next_cursor"], "hist_cur_2");
    assert_eq!(v["messages"][0]["text"], "hey #infra check @Alice Display");
    assert_eq!(v["messages"][0]["attachment_ids"][0], "F01LOG01 (err.log)");
    assert_eq!(v["messages"][0]["attachment_ids"][1], "F02NONAME");
    assert_eq!(v["messages"][1]["bot_name"], "PagerDuty");
    assert!(
        v["messages"][1]["text"]
            .as_str()
            .unwrap()
            .contains("Alert Fired")
    );
    assert!(
        v["messages"][1]["text"]
            .as_str()
            .unwrap()
            .contains("Title: Incident")
    );
    assert_eq!(v["messages"][1]["has_media"], true);
    assert_eq!(v["messages"][2]["author"], "AlertBot");
    assert!(
        v["messages"][2]["text"]
            .as_str()
            .unwrap()
            .contains("Downtime Notice")
    );
    assert_eq!(v["messages"][3]["author"], "B01RAWBOT");
    assert_eq!(v["messages"][4]["author"], "unknown");
    assert!(v["messages"][0]["raw"].is_object());

    // History with --include-activity, --since, --until, --cursor, text output.
    let (code, out, _) = run_cmd(
        &factory,
        true,
        &[
            "slack",
            "history",
            "#infra",
            "--since",
            "24h",
            "--until",
            "2026-12-31",
            "--limit",
            "1d",
            "--cursor",
            "hist_cur_2",
            "--include-activity",
        ],
    );
    assert_eq!(code, 0);
    assert!(out.contains("joined"));
    assert!(out.contains("[3 replies]"));
    assert!(out.contains("files: err.log"));
    assert!(out.contains("reactions: :rocket:(2)"));
    assert!(out.contains("pass --cursor hist_cur_2"));

    // Thread by permalink URL + by channel/ts + text mode + missing ts error.
    let (code, out, _) = run_cmd(
        &factory,
        false,
        &[
            "slack",
            "thread",
            "https://acme.slack.com/archives/C01INFRA1/p1733900010001000?thread_ts=1733900002.000200",
            "--limit",
            "1d",
        ],
    );
    assert_eq!(code, 0);
    let tv: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(tv["count"], 2);
    assert_eq!(tv["thread_ts"], "1733900002.000200");
    assert_eq!(tv["next_cursor"], "rep_cur_2");

    let (code, out, _) = run_cmd(
        &factory,
        true,
        &[
            "slack",
            "thread",
            "#infra",
            "1733900002.000200",
            "--since",
            "2024-01-01",
            "--until",
            "2027-01-01",
            "--cursor",
            "rep_cur_2",
            "--include-activity",
        ],
    );
    assert_eq!(code, 0);
    assert!(out.contains("topic changed"));
    assert!(out.contains("pass --cursor rep_cur_2"));

    // Missing ts error & unknown channel / unknown DM errors.
    let (code, _, err) = run_cmd(&factory, true, &["slack", "thread", "#infra"]);
    assert_eq!(code, 2);
    assert!(err.contains("missing thread timestamp"));

    let (code, _, _) = run_cmd(&factory, false, &["slack", "history", "@nobody_here"]);
    assert_eq!(code, 5);
    let (code, _, _) = run_cmd(&factory, false, &["slack", "history", "#no-such-channel"]);
    assert_eq!(code, 5);

    // Resolve unjoined workspace channel via fallback (`#public-unjoined`).
    let (code, _, _) = run_cmd(
        &factory,
        false,
        &["slack", "history", "#public-unjoined", "--limit", "5"],
    );
    assert_eq!(code, 0);
}

#[test]
fn search_filters_pagination_and_permalink_shortcut() {
    let server = MockSlackServer::start();
    seed_users_and_channels(&server);
    server.on_api("search.messages", |req| {
        let p = req.form_params();
        let q = p.get("query").cloned().unwrap_or_default();
        assert!(q.contains("in:#infra") || q.contains("in:<@U01MIKE01>") || q.contains("from:@other"));
        json!({
            "ok": true,
            "messages": {
                "total": 40,
                "pagination": {"page_count": 2},
                "matches": [
                    {
                        "ts": "1733900005.000500",
                        "user": "U01MIKE01",
                        "text": "terrakube is live",
                        "channel": {"id": "C01INFRA1", "name": "infra"},
                        "permalink": "https://acme.slack.com/archives/C01INFRA1/p1733900005000500?thread_ts=1733900001.000100"
                    }
                ]
            }
        })
    });
    server.on_api("conversations.history", |_| {
        json!({
            "ok": true,
            "messages": [
                {"ts": "1733900005.000500", "user": "U01MIKE01", "text": "direct permalink msg"}
            ]
        })
    });
    server.on_api("conversations.replies", |_| {
        json!({
            "ok": true,
            "messages": [
                {"ts": "1733900001.000100", "user": "U01MIKE01", "text": "parent"},
                {"ts": "1733900005.000500", "user": "U01ALICE1", "text": "threaded permalink reply"}
            ]
        })
    });

    let tmp = TempDir::new("search");
    let factory = TestFactory::new(&server, tmp.path.clone());

    // Warm channel + user cache.
    let _ = run_cmd(&factory, false, &["slack", "channels", "--dms"]);

    // Search with channel ID, from handle (cached -> <@U01MIKE01>), with user ID, date range, threads-only, sort score.
    let (code, out, err) = run_cmd(
        &factory,
        false,
        &[
            "slack",
            "search",
            "terrakube",
            "--channel",
            "C01INFRA1",
            "--from",
            "@mike.christopher",
            "--with",
            "U01ALICE1",
            "--after",
            "2026-12-01",
            "--before",
            "2026-12-11",
            "--threads-only",
            "--sort",
            "score",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let sv: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(sv["total"], 40);
    assert_eq!(sv["messages"][0]["thread_ts"], "1733900001.000100");
    let cur = sv["next_cursor"].as_str().unwrap().to_string();

    // Page 2 with --cursor and --dm filter in text mode.
    let (code, out, _) = run_cmd(
        &factory,
        true,
        &[
            "slack",
            "search",
            "--dm",
            "U01MIKE01",
            "--from",
            "other",
            "--cursor",
            &cur,
        ],
    );
    assert_eq!(code, 0);
    assert!(out.contains("Showing 1 of 40 matches:"));
    assert!(out.contains("#infra"));

    // Permalink shortcut: top-level message + threaded reply.
    let (code, out, _) = run_cmd(
        &factory,
        false,
        &[
            "slack",
            "search",
            "https://acme.slack.com/archives/C01INFRA1/p1733900005000500",
        ],
    );
    assert_eq!(code, 0);
    assert!(out.contains("direct permalink msg"));

    let (code, out, _) = run_cmd(
        &factory,
        false,
        &[
            "slack",
            "search",
            "https://acme.slack.com/archives/C01INFRA1/p1733900005000500?thread_ts=1733900001.000100",
        ],
    );
    assert_eq!(code, 0);
    assert!(out.contains("threaded permalink reply"));

    // Empty query with no filters returns usage error.
    let (code, _, _) = run_cmd(&factory, false, &["slack", "search"]);
    assert_eq!(code, 2);
}

#[test]
fn unreads_priority_muting_backfill_and_messages() {
    let server = MockSlackServer::start();
    seed_users_and_channels(&server);
    server.on_api("users.prefs.get", |_| {
        json!({
            "ok": true,
            "prefs": {
                "all_notifications_prefs": r#"{"channels":{"C01PRIV01":{"muted":true}}}"#
            }
        })
    });
    server.on_api("client.counts", |_| {
        json!({
            "ok": true,
            "channels": [
                {"id": "C01INFRA1", "has_unreads": true, "mention_count": 0, "last_read": "1733900000.000000", "latest": "1733900010.000000"},
                {"id": "C01PRIV01", "has_unreads": true, "mention_count": 1, "last_read": "1733900000.000000", "latest": "1733900010.000000"},
                {"id": "C01EXT001", "has_unreads": true, "mention_count": 0, "last_read": "", "latest": "1733900010.000000"},
                {"id": "C01CLEAN1", "has_unreads": false, "mention_count": 0}
            ],
            "mpims": [
                {"id": "G01MPIM01", "has_unreads": true, "mention_count": 2, "last_read": "1733900000.000000", "latest": "1733900010.000000"}
            ],
            "ims": [
                {"id": "D01MIKEDM", "has_unreads": true, "mention_count": 1, "last_read": "1733900000.000000", "latest": "1733900010.000000"}
            ]
        })
    });
    server.on_api("conversations.history", |req| {
        let ch = req
            .form_params()
            .get("channel")
            .cloned()
            .unwrap_or_default();
        json!({
            "ok": true,
            "messages": [
                {"ts": "1733900005.000000", "user": "U01MIKE01", "text": format!("unread in {ch}")},
                {"ts": "1733900004.000000", "subtype": "channel_join", "text": "joined"}
            ]
        })
    });

    let tmp = TempDir::new("unreads");
    let factory = TestFactory::new(&server, tmp.path.clone());

    // Summary mode: priority order dm -> group_dm -> partner -> internal; C01PRIV01 muted & excluded!
    let (code, out, err) = run_cmd(&factory, false, &["slack", "unreads", "--summary"]);
    assert_eq!(code, 0, "stderr={err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    let chans = v["unread_channels"].as_array().unwrap();
    assert_eq!(chans.len(), 4);
    assert_eq!(chans[0]["channel_type"], "dm");
    assert_eq!(chans[0]["channel_name"], "@mike.christopher");
    assert_eq!(chans[1]["channel_type"], "group_dm");
    assert_eq!(chans[2]["channel_type"], "partner");
    assert_eq!(chans[2]["unread_count"], 1); // empty last_read conservative backfill
    assert_eq!(chans[3]["channel_type"], "internal");
    assert_eq!(chans[3]["unread_count"], 1); // channel_join is not counted
    assert_eq!(chans[3]["unread_count_capped"], false);
    assert_eq!(chans[2]["unread_count_capped"], true); // no last_read: lower bound

    // Summary in text mode.
    let (code, out, _) = run_cmd(&factory, true, &["slack", "unreads", "--summary"]);
    assert_eq!(code, 0);
    assert!(out.contains("D01MIKEDM  @mike.christopher  [dm]"));

    // Include muted + mentions-only + full messages in text mode.
    let (code, out, _) = run_cmd(
        &factory,
        true,
        &["slack", "unreads", "--include-muted", "--mentions-only"],
    );
    assert_eq!(code, 0);
    assert!(out.contains("unread in C01PRIV01"));
    assert!(out.contains("unread in D01MIKEDM"));
    assert!(!out.contains("unread in C01INFRA1"));

    // Filter by type=dm with empty result text path.
    let (code, out, _) = run_cmd(
        &factory,
        true,
        &[
            "slack",
            "unreads",
            "--summary",
            "--types",
            "partner",
            "--mentions-only",
        ],
    );
    assert_eq!(code, 0);
    assert!(out.contains("(no unread channels)"));

    // --types takes a comma list; unknown values are usage errors, not empty results.
    let (code, out, err) = run_cmd(
        &factory,
        false,
        &["slack", "unreads", "--summary", "--types", "dm, group_dm"],
    );
    assert_eq!(code, 0, "stderr={err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    let kinds: Vec<&str> = v["unread_channels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["channel_type"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["dm", "group_dm"]);
    for bad in ["dms", "channel", "dm,bogus", " , "] {
        let (code, _, err) = run_cmd(&factory, false, &["slack", "unreads", "--types", bad]);
        assert_eq!(code, 2, "types={bad} stderr={err}");
    }
}

#[test]
fn review_edge_cases_user_errors_search_fallback_and_content_subtypes() {
    let server = MockSlackServer::start();
    seed_users_and_channels(&server);
    let tmp = TempDir::new("edge-cases");
    let factory = TestFactory::new(&server, tmp.path.clone());

    // `slack user` keeps the real error kind instead of reporting "not found".
    server.on("/api/users.info", |req| {
        match req.form_params().get("user").map(String::as_str) {
            Some("U99LIMITED") => MockResponse::rate_limit(1),
            Some("U99EXPIRED") => MockResponse::json(json!({"ok": false, "error": "invalid_auth"})),
            Some("U99NOBODY1") => {
                MockResponse::json(json!({"ok": false, "error": "user_not_found"}))
            }
            _ => MockResponse::json(json!({"ok": true})),
        }
    });
    for (case, (uid, code)) in [
        ("U99LIMITED", 4),
        ("U99EXPIRED", 3),
        ("U99NOBODY1", 5),
        ("U99NOUSER0", 5),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(
            run_cmd(&factory, false, &["slack", "user", uid]).0,
            code,
            "case {case}"
        );
    }
    // `users <UID>` treats not-found as an empty result but surfaces other errors.
    assert_eq!(
        run_cmd(&factory, false, &["slack", "users", "U99NOBODY1"]).0,
        0
    );
    assert_eq!(
        run_cmd(&factory, false, &["slack", "users", "U99LIMITED"]).0,
        4
    );

    // Edge search down: the fallback pages through every user, not just the first 1000.
    server.on("/edge/T01TESTTEAM/users/search", |_| {
        MockResponse::status_text(500, "down")
    });
    server.on_api("users.list", |req| {
        let page: usize = req
            .form_params()
            .get("cursor")
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        let members: Vec<Value> = (0..200)
            .map(|i| {
                let n = page * 200 + i;
                let name = if n == 1150 {
                    "zed.late".to_string()
                } else {
                    format!("user{n}")
                };
                json!({"id": format!("U9{n:08}"), "name": name, "profile": {}})
            })
            .collect();
        let next = if page < 5 {
            (page + 1).to_string()
        } else {
            String::new()
        };
        json!({"ok": true, "members": members, "response_metadata": {"next_cursor": next}})
    });
    let (code, out, err) = run_cmd(&factory, false, &["slack", "users", "zed.late"]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("zed.late"), "out={out}");

    // File uploads with a comment and /me messages are content, not activity.
    server.on_api("conversations.history", |_| {
        json!({
            "ok": true,
            "messages": [
                {"ts": "1733900004.000000", "subtype": "channel_join", "user": "U01MIKE01", "text": "joined"},
                {"ts": "1733900003.000000", "subtype": "me_message", "user": "U01MIKE01", "text": "waves"},
                {"ts": "1733900002.000000", "subtype": "file_share", "user": "U01MIKE01", "text": "see log"}
            ]
        })
    });
    let (code, out, err) = run_cmd(&factory, false, &["slack", "history", "C01GENERAL"]);
    assert_eq!(code, 0, "stderr={err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    let texts: Vec<&str> = v["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["see log", "waves"]);
}

#[test]
fn users_lookup_edge_search_fallback_and_download() {
    let server = MockSlackServer::start();
    seed_users_and_channels(&server);
    server.on("/edge/T01TESTTEAM/users/search", |_| {
        MockResponse::json(json!({
            "ok": true,
            "results": [
                {
                    "id": "U01MIKE01",
                    "name": "mike.christopher",
                    "real_name": "Mike Christopher",
                    "profile": {"display_name": "mike", "email": "mike@example.com", "title": "Eng"}
                },
                {"id": "U01DEL001", "name": "gone", "deleted": true}
            ]
        }))
    });
    server.on_api("users.list", |_| {
        json!({
            "ok": true,
            "members": [
                {
                    "id": "U01MIKE01",
                    "name": "mike.christopher",
                    "real_name": "Mike Christopher",
                    "profile": {"email": "mike@example.com"}
                }
            ],
            "response_metadata": {"next_cursor": ""}
        })
    });

    let file_url = format!("{}/files/log.txt", server.base_url);
    let bin_url = format!("{}/files/pic.png", server.base_url);
    let url1 = file_url.clone();
    let url2 = bin_url.clone();
    server.on_api("files.info", move |req| {
        let fid = req.form_params().get("file").cloned().unwrap_or_default();
        match fid.as_str() {
            "F01TEXT01" => json!({
                "ok": true,
                "file": {
                    "id": "F01TEXT01",
                    "name": "log.txt",
                    "mimetype": "text/plain",
                    "size": 11,
                    "url_private_download": url1
                }
            }),
            "F02BIN002" => json!({
                "ok": true,
                "file": {
                    "id": "F02BIN002",
                    "name": "pic.png",
                    "mimetype": "image/png",
                    "size": 4,
                    "url_private": url2
                }
            }),
            "F03BIG003" => json!({
                "ok": true,
                "file": {"id": "F03BIG003", "name": "huge.bin", "size": 99_999_999, "url_private": url2}
            }),
            "F04NOURL4" => json!({
                "ok": true,
                "file": {"id": "F04NOURL4", "name": "nourl", "size": 1}
            }),
            _ => json!({"ok": false, "error": "file_not_found"}),
        }
    });
    server.on("/files/log.txt", |_| {
        MockResponse::bytes("text/plain", b"hello world".to_vec())
    });
    server.on("/files/pic.png", |_| {
        MockResponse::bytes("image/png", vec![0x89, 0x50, 0x4e, 0x47])
    });

    let tmp = TempDir::new("users-dl");
    let factory = TestFactory::new(&server, tmp.path.clone());

    // slack user <ID> (JSON, text, not found).
    let (code, out, _) = run_cmd(&factory, false, &["slack", "user", "U01MIKE01"]);
    assert_eq!(code, 0);
    assert!(out.contains("mike.christopher"));
    let (code, out, _) = run_cmd(&factory, true, &["slack", "user", "U01MIKE01"]);
    assert_eq!(code, 0);
    assert!(out.contains("U01MIKE01  @mike.christopher  (Mike Christopher)"));
    let (code, _, _) = run_cmd(&factory, false, &["slack", "user", "U01MISSING"]);
    assert_eq!(code, 5);

    // slack users <query> via Edge API enriches DM channel ID & skips deleted users.
    let (code, out, _) = run_cmd(&factory, false, &["slack", "users", "mike"]);
    assert_eq!(code, 0);
    let uv: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(uv["count"], 1);
    assert_eq!(uv["users"][0]["dm_channel_id"], "D01MIKEDM");

    // Direct user ID lookup + text output + --all + empty usage error.
    let (code, out, _) = run_cmd(&factory, true, &["slack", "users", "U01MIKE01"]);
    assert_eq!(code, 0);
    assert!(out.contains("dm=D01MIKEDM"));
    let (code, out, _) = run_cmd(&factory, false, &["slack", "users", "--all"]);
    assert_eq!(code, 0);
    assert!(out.contains("mike@example.com"));
    let (code, _, _) = run_cmd(&factory, false, &["slack", "users"]);
    assert_eq!(code, 2);

    // Edge API failure falls back to users.list search.
    server.push(
        "/edge/T01TESTTEAM/users/search",
        MockResponse::status_text(500, "err"),
    );
    let (code, out, _) = run_cmd(&factory, true, &["slack", "users", "mike@example.com"]);
    assert_eq!(code, 0);
    assert!(out.contains("U01MIKE01"));

    // No match text output.
    server.push(
        "/edge/T01TESTTEAM/users/search",
        MockResponse::json(json!({"ok": true, "results": []})),
    );
    let (code, out, _) = run_cmd(&factory, true, &["slack", "users", "nobody"]);
    assert_eq!(code, 0);
    assert!(out.contains("(no users)"));

    // Download text file (JSON + text), binary file (base64), and --out to disk (JSON + text).
    let (code, out, _) = run_cmd(&factory, false, &["slack", "download", "F01TEXT01"]);
    assert_eq!(code, 0);
    let fv: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(fv["encoding"], "utf-8");
    assert_eq!(fv["content"], "hello world");

    let (code, out, _) = run_cmd(&factory, true, &["slack", "download", "F02BIN002"]);
    assert_eq!(code, 0);
    assert!(out.contains("encoding=base64"));
    assert!(out.contains("iVBORw=="));

    let dest = tmp.path.join("downloaded.png");
    let dest_str = dest.to_string_lossy().into_owned();
    let (code, out, _) = run_cmd(
        &factory,
        false,
        &["slack", "download", "F02BIN002", "--out", &dest_str],
    );
    assert_eq!(code, 0);
    assert!(out.contains("saved_to"));
    assert_eq!(fs::read(&dest).unwrap(), vec![0x89, 0x50, 0x4e, 0x47]);

    let (code, out, _) = run_cmd(
        &factory,
        true,
        &["slack", "download", "F01TEXT01", "--out", &dest_str],
    );
    assert_eq!(code, 0);
    assert!(out.contains("Saved log.txt"));

    // Oversize & missing URL & not found errors.
    let (code, _, _) = run_cmd(&factory, false, &["slack", "download", "F03BIG003"]);
    assert_eq!(code, 2);
    let (code, _, _) = run_cmd(&factory, false, &["slack", "download", "F04NOURL4"]);
    assert_eq!(code, 1);
    let (code, _, _) = run_cmd(&factory, false, &["slack", "download", "F99MISSING"]);
    assert_eq!(code, 5);
    // Actual downloaded body exceeds max_bytes.
    let (code, _, _) = run_cmd(
        &factory,
        false,
        &["slack", "download", "F01TEXT01", "--max-bytes", "5"],
    );
    assert_eq!(code, 2);
}

#[test]
fn saved_items_and_usergroups_and_all_write_operations() {
    let server = MockSlackServer::start();
    seed_users_and_channels(&server);

    // Saved items mocks.
    server.on_api("saved.list", |req| {
        let cur = req.form_params().get("cursor").cloned().unwrap_or_default();
        if cur.is_empty() {
            json!({
                "ok": true,
                "saved_items": [
                    {"item_id": "C01INFRA1", "ts": "1733900001.000100", "date_created": 1733900000, "date_due": 1733990000, "state": "saved"},
                    {"item_id": "C01PRIV01", "ts": "1733900002.000200", "date_created": 1733900000, "date_due": 0, "state": "saved"},
                    {"item_id": "C01DENY01", "ts": "1733900003.000300", "date_created": 1733900000, "state": "saved"}
                ],
                "response_metadata": {"next_cursor": "s2"}
            })
        } else {
            json!({
                "ok": true,
                "saved_items": [
                    {"item_id": "C01EMPTY1", "ts": "1733900004.000400", "date_created": 0, "state": "saved"}
                ],
                "response_metadata": {"next_cursor": ""}
            })
        }
    });
    server.on_api("conversations.history", |req| {
        let ch = req.form_params().get("channel").cloned().unwrap_or_default();
        match ch.as_str() {
            "C01INFRA1" => json!({
                "ok": true,
                "messages": [{"ts": "1733900001.000100", "user": "U01MIKE01", "text": "saved normal"}]
            }),
            "C01PRIV01" => json!({
                "ok": true,
                "messages": [{"ts": "1733900002.000200", "thread_ts": "1733900000.000100", "user": "U01MIKE01", "text": "thread child"}]
            }),
            "C01EMPTY1" => json!({"ok": true, "messages": []}),
            "C01MARK01" => json!({"ok": true, "messages": [{"ts": "1733909999.000001", "text": "latest"}]}),
            "C01MARK02" => json!({"ok": true, "messages": []}),
            _ => json!({"ok": false, "error": "channel_not_found"}),
        }
    });
    server.on_api("conversations.replies", |_| {
        json!({
            "ok": true,
            "messages": [{"ts": "1733900002.000200", "user": "U01MIKE01", "text": "from replies"}]
        })
    });
    server.on_api("saved.update", |_| json!({"ok": true}));
    server.on_api("saved.clearCompleted", |_| json!({"ok": true}));

    // Usergroups mocks.
    server.on_api("usergroups.list", |_| {
        json!({
            "ok": true,
            "usergroups": [
                {
                    "id": "S01PLAT01",
                    "name": "Platform",
                    "handle": "platform",
                    "description": "Platform eng",
                    "user_count": 2,
                    "is_external": false,
                    "date_create": 1733900000,
                    "date_update": 1733900010,
                    "users": ["U01SELFUSER", "U01MIKE01"]
                },
                {
                    "id": "S02OTHER1",
                    "name": "Design",
                    "handle": "design",
                    "user_count": 1,
                    "users": ["U01ALICE1"]
                }
            ]
        })
    });
    server.on_api("usergroups.create", |_| {
        json!({"ok": true, "usergroup": {"id": "S03NEW001", "name": "SRE", "handle": "sre", "user_count": 0}})
    });
    server.on_api("usergroups.update", |_| {
        json!({"ok": true, "usergroup": {"id": "S01PLAT01", "name": "Platform2", "handle": "plat2", "user_count": 2}})
    });
    server.on_api("usergroups.users.list", |req| {
        let ug = req
            .form_params()
            .get("usergroup")
            .cloned()
            .unwrap_or_default();
        if ug == "S01PLAT01" {
            json!({"ok": true, "users": ["U01SELFUSER", "U01MIKE01"]})
        } else {
            json!({"ok": true, "users": ["U01MIKE01"]})
        }
    });
    server.on_api("usergroups.users.update", |_| {
        json!({"ok": true, "usergroup": {"id": "S01PLAT01", "name": "Platform", "handle": "platform", "user_count": 2, "users": ["U01MIKE01", "U01SELFUSER"]}})
    });

    // Conversation write mocks.
    server.on_api(
        "chat.postMessage",
        |_| json!({"ok": true, "ts": "1733911111.000001"}),
    );
    server.on_api("conversations.mark", |_| json!({"ok": true}));
    server.on_api("reactions.add", |_| json!({"ok": true}));
    server.on_api("reactions.remove", |_| json!({"ok": true}));
    server.on_api("conversations.join", |_| json!({"ok": true}));
    server.on_api("conversations.leave", |req| {
        let ch = req
            .form_params()
            .get("channel")
            .cloned()
            .unwrap_or_default();
        json!({"ok": true, "not_in_channel": ch == "C01NOTIN1"})
    });

    let tmp = TempDir::new("writes");
    let factory = TestFactory::new(&server, tmp.path.clone());

    // Saved list (full with messages + summary JSON/text).
    let (code, out, err) = run_cmd(&factory, false, &["slack", "saved", "list"]);
    assert_eq!(code, 0, "stderr={err}");
    let sv: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(sv["items"].as_array().unwrap().len(), 4);
    let msgs = sv["messages"].as_array().unwrap();
    assert!(msgs.iter().any(|m| m["text"] == "saved normal"));
    assert!(msgs.iter().any(|m| m["text"] == "from replies"));
    assert!(
        msgs.iter()
            .any(|m| m["text"].as_str().unwrap().contains("access denied"))
    );

    let (code, out, _) = run_cmd(&factory, true, &["slack", "saved", "list", "--summary"]);
    assert_eq!(code, 0);
    assert!(out.contains("C01INFRA1"));
    let (code, out, _) = run_cmd(&factory, true, &["slack", "saved", "list"]);
    assert_eq!(code, 0);
    assert!(out.contains("saved normal"));

    // Saved update + clear-completed (allowed with --allow-write) + missing field error.
    let (code, _, _) = run_cmd(
        &factory,
        false,
        &[
            "slack",
            "--allow-write",
            "saved",
            "update",
            "C01INFRA1",
            "1733900001.000100",
        ],
    );
    assert_eq!(code, 2);
    let (code, out, _) = run_cmd(
        &factory,
        true,
        &[
            "slack",
            "--allow-write",
            "saved",
            "update",
            "C01INFRA1",
            "1733900001.000100",
            "--mark",
            "completed",
            "--due",
            "1733999999",
        ],
    );
    assert_eq!(code, 0);
    assert!(out.contains("Updated saved item"));
    let (code, out, _) = run_cmd(
        &factory,
        false,
        &["slack", "--allow-write", "saved", "clear-completed"],
    );
    assert_eq!(code, 0);
    assert!(out.contains("Cleared all completed"));
    let (code, out, _) = run_cmd(
        &factory,
        true,
        &["slack", "--allow-write", "saved", "clear-completed"],
    );
    assert_eq!(code, 0);
    assert!(out.contains("Cleared all completed"));

    // Usergroups read + write.
    let (code, out, _) = run_cmd(
        &factory,
        false,
        &[
            "slack",
            "usergroups",
            "list",
            "--include-users",
            "--include-disabled",
        ],
    );
    assert_eq!(code, 0);
    assert!(out.contains("S01PLAT01"));
    let (code, out, _) = run_cmd(&factory, true, &["slack", "usergroups", "me"]);
    assert_eq!(code, 0);
    assert!(out.contains("@platform"));
    assert!(!out.contains("@design"));

    let (code, out, _) = run_cmd(
        &factory,
        true,
        &[
            "slack",
            "--allow-write",
            "usergroups",
            "create",
            "SRE",
            "--handle",
            "sre",
            "--description",
            "On-call",
            "--channels",
            "C01INFRA1",
        ],
    );
    assert_eq!(code, 0);
    assert!(out.contains("Created S03NEW001"));

    let (code, _, _) = run_cmd(
        &factory,
        false,
        &[
            "slack",
            "--allow-write",
            "usergroups",
            "update",
            "S01PLAT01",
        ],
    );
    assert_eq!(code, 2);
    let (code, out, _) = run_cmd(
        &factory,
        true,
        &[
            "slack",
            "--allow-write",
            "usergroups",
            "update",
            "S01PLAT01",
            "--name",
            "Platform2",
            "--handle",
            "plat2",
            "--description",
            "desc",
            "--channels",
            "C01INFRA1",
        ],
    );
    assert_eq!(code, 0);
    assert!(out.contains("Updated S01PLAT01"));

    let (code, out, _) = run_cmd(
        &factory,
        true,
        &[
            "slack",
            "--allow-write",
            "usergroups",
            "set-members",
            "S01PLAT01",
            "U01MIKE01,U01SELFUSER",
        ],
    );
    assert_eq!(code, 0);
    assert!(out.contains("Updated members of S01PLAT01"));

    // Join already-member (idempotent), join non-member (updates), leave member (updates), leave non-member (idempotent).
    let (code, out, _) = run_cmd(
        &factory,
        true,
        &["slack", "--allow-write", "usergroups", "join", "S01PLAT01"],
    );
    assert_eq!(code, 0);
    assert!(out.contains("Already a member"));
    let (code, out, _) = run_cmd(
        &factory,
        false,
        &["slack", "--allow-write", "usergroups", "join", "S02OTHER1"],
    );
    assert_eq!(code, 0);
    assert!(out.contains("Joined usergroup"));
    let (code, out, _) = run_cmd(
        &factory,
        true,
        &["slack", "--allow-write", "usergroups", "leave", "S01PLAT01"],
    );
    assert_eq!(code, 0);
    assert!(out.contains("Left usergroup"));
    let (code, out, _) = run_cmd(
        &factory,
        false,
        &["slack", "--allow-write", "usergroups", "leave", "S02OTHER1"],
    );
    assert_eq!(code, 0);
    assert!(out.contains("Not a member"));

    // Send message: markdown + thread_ts + mark_read, plain text, raw blocks, invalid blocks, empty text.
    let (code, out, err) = run_cmd(
        &factory,
        false,
        &[
            "slack",
            "--allow-write",
            "send",
            "C01INFRA1",
            "# Deploy\nDone!",
            "--thread-ts",
            "1733900001.000100",
            "--mark-read",
            "--yes",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let sr: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(sr["ts"], "1733911111.000001");
    assert_eq!(sr["marked_read"], true);

    let (code, out, _) = run_cmd(
        &factory,
        true,
        &[
            "slack",
            "--allow-write",
            "send",
            "C01INFRA1",
            "plain text",
            "--content-type",
            "plain",
            "--yes",
        ],
    );
    assert_eq!(code, 0);
    assert!(out.contains("Sent message to C01INFRA1"));

    let (code, _, _) = run_cmd(
        &factory,
        false,
        &[
            "slack",
            "--allow-write",
            "send",
            "C01INFRA1",
            "--blocks",
            r#"[{"type":"divider"}]"#,
            "--yes",
        ],
    );
    assert_eq!(code, 0);
    assert_eq!(
        run_cmd(
            &factory,
            false,
            &["slack", "send", "C01INFRA1", "--blocks", "not-json"]
        )
        .0,
        2
    );
    assert_eq!(
        run_cmd(
            &factory,
            false,
            &["slack", "send", "C01INFRA1", "--blocks", "{}"]
        )
        .0,
        2
    );
    assert_eq!(
        run_cmd(&factory, false, &["slack", "send", "C01INFRA1"]).0,
        2
    );

    // React / unreact via permalink and via channel+ts, plus validation errors.
    let (code, out, _) = run_cmd(
        &factory,
        true,
        &[
            "slack",
            "--allow-write",
            "react",
            "https://acme.slack.com/archives/C01INFRA1/p1733900001000100",
            ":rocket:",
        ],
    );
    assert_eq!(code, 0);
    assert!(out.contains("Added :rocket:"));

    let (code, out, _) = run_cmd(
        &factory,
        false,
        &[
            "slack",
            "--allow-write",
            "unreact",
            "C01INFRA1",
            "1733900001.000100",
            "rocket",
        ],
    );
    assert_eq!(code, 0);
    assert!(out.contains("Removed :rocket:"));

    assert_eq!(
        run_cmd(
            &factory,
            false,
            &[
                "slack",
                "--allow-write",
                "react",
                "C01INFRA1",
                "1733900001.000100"
            ]
        )
        .0,
        2
    );
    assert_eq!(
        run_cmd(
            &factory,
            false,
            &[
                "slack",
                "--allow-write",
                "react",
                "C01INFRA1",
                "1733900001.000100",
                "::"
            ]
        )
        .0,
        2
    );
    assert_eq!(
        run_cmd(
            &factory,
            false,
            &[
                "slack",
                "--allow-write",
                "unreact",
                "C01INFRA1",
                "1733900001.000100",
                "::"
            ]
        )
        .0,
        2
    );

    // Mark explicit, implicit latest, and empty channel.
    let (code, out, _) = run_cmd(
        &factory,
        true,
        &["slack", "--allow-write", "mark", "C01MARK01"],
    );
    assert_eq!(code, 0);
    assert!(out.contains("1733909999.000001"));
    let (code, out, _) = run_cmd(
        &factory,
        false,
        &["slack", "--allow-write", "mark", "C01MARK02"],
    );
    assert_eq!(code, 0);
    assert!(out.contains("No messages to mark"));
    let (code, out, _) = run_cmd(
        &factory,
        false,
        &[
            "slack",
            "--allow-write",
            "mark",
            "C01MARK01",
            "1733900000.000001",
        ],
    );
    assert_eq!(code, 0);
    assert!(out.contains("1733900000.000001"));

    // Join & leave (member + not_in_channel).
    let (code, out, _) = run_cmd(
        &factory,
        true,
        &["slack", "--allow-write", "join", "C01PUBNEW"],
    );
    assert_eq!(code, 0);
    assert!(out.contains("Joined C01PUBNEW"));
    let (code, out, _) = run_cmd(
        &factory,
        true,
        &["slack", "--allow-write", "leave", "C01INFRA1"],
    );
    assert_eq!(code, 0);
    assert!(out.contains("Left C01INFRA1"));
    let (code, out, _) = run_cmd(
        &factory,
        false,
        &["slack", "--allow-write", "leave", "C01NOTIN1"],
    );
    assert_eq!(code, 0);
    assert!(out.contains("Not a member of C01NOTIN1"));
}

#[test]
fn rate_limit_retries_and_all_api_error_mappings() {
    let server = MockSlackServer::start();
    let tmp = TempDir::new("retries");
    let factory = TestFactory::new(&server, tmp.path.clone());

    // HTTP 429 retries once and succeeds on attempt 2, sleeping exact Retry-After duration.
    server.push("/api/usergroups.list", MockResponse::rate_limit(3));
    server.push_api("usergroups.list", json!({"ok": true, "usergroups": []}));
    let (code, out, err) = run_cmd(&factory, true, &["slack", "usergroups", "list"]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("(no usergroups)"));
    assert_eq!(
        *factory.sleeps.lock().unwrap(),
        vec![Duration::from_secs(3)]
    );

    // HTTP 429 exhausting all retries returns exit code 4.
    factory.sleeps.lock().unwrap().clear();
    for _ in 0..3 {
        server.push("/api/usergroups.list", MockResponse::rate_limit(7));
    }
    let (code, _, err) = run_cmd(&factory, true, &["slack", "usergroups", "list"]);
    assert_eq!(code, 4);
    assert!(err.contains("retry after 7s"));
    assert!(err.contains("hint:"));
    assert_eq!(factory.sleeps.lock().unwrap().len(), 2);

    // JSON "error": "ratelimited" retries and exhausts -> exit code 4.
    for _ in 0..3 {
        server.push_api(
            "usergroups.list",
            json!({"ok": false, "error": "ratelimited"}),
        );
    }
    let (code, _, _) = run_cmd(&factory, false, &["slack", "usergroups", "list"]);
    assert_eq!(code, 4);

    // Auth error -> exit code 3; HTTP 500 -> exit code 1; bad JSON -> exit code 1; unknown Slack error -> exit code 1.
    server.push_api(
        "usergroups.list",
        json!({"ok": false, "error": "invalid_auth"}),
    );
    assert_eq!(
        run_cmd(&factory, false, &["slack", "usergroups", "list"]).0,
        3
    );

    server.push(
        "/api/usergroups.list",
        MockResponse::status_text(500, "boom"),
    );
    assert_eq!(
        run_cmd(&factory, false, &["slack", "usergroups", "list"]).0,
        1
    );

    server.push(
        "/api/usergroups.list",
        MockResponse::status_text(200, "not-json"),
    );
    assert_eq!(
        run_cmd(&factory, false, &["slack", "usergroups", "list"]).0,
        1
    );

    server.push_api(
        "usergroups.list",
        json!({"ok": false, "error": "something_weird"}),
    );
    assert_eq!(
        run_cmd(&factory, false, &["slack", "usergroups", "list"]).0,
        1
    );

    // Edge API error paths (ok:false, invalid JSON, network error).
    let mut client = SlackClient::with_config(
        common::sample_session(),
        server.endpoints(),
        WritePolicy::default(),
        tmp.path.clone(),
        0,
        Box::new(|_| {}),
    );
    server.push(
        "/edge/T01TESTTEAM/users/search",
        MockResponse::json(json!({"ok": false, "error": "edge_nope"})),
    );
    assert_eq!(
        client
            .edge_post("users/search", json!({}))
            .unwrap_err()
            .code,
        1
    );
    server.push(
        "/edge/T01TESTTEAM/users/search",
        MockResponse::status_text(200, "bad-json"),
    );
    assert_eq!(
        client
            .edge_post("users/search", json!({}))
            .unwrap_err()
            .code,
        1
    );

    // use_json helper coverage.
    let cli_json = <slack::cli::Cli as clap::Parser>::parse_from(["slack", "--json", "whoami"]);
    assert!(use_json(&cli_json, true));
    let cli_text = <slack::cli::Cli as clap::Parser>::parse_from(["slack", "--text", "whoami"]);
    assert!(!use_json(&cli_text, false));
    let cli_auto = <slack::cli::Cli as clap::Parser>::parse_from(["slack", "whoami"]);
    assert!(!use_json(&cli_auto, true));
    assert!(use_json(&cli_auto, false));

    // Verify clap command tree has zero conflicting arg IDs or invalid definitions.
    <slack::cli::Cli as clap::CommandFactory>::command().debug_assert();

    // cache_dir_from covers SLACK_CACHE_DIR override, HOME fallback, and /tmp fallback.
    assert_eq!(
        slack::client::cache_dir_from(Some("/custom/cache".into()), Some("/home/u".into())),
        std::path::PathBuf::from("/custom/cache")
    );
    assert_eq!(
        slack::client::cache_dir_from(None, Some("/home/u".into())),
        std::path::PathBuf::from("/home/u/.cache/slack")
    );
    assert_eq!(
        slack::client::cache_dir_from(None, None),
        std::path::PathBuf::from("/tmp/.cache/slack")
    );
}

#[test]
fn remaining_cli_formatting_and_client_edge_paths() {
    let server = MockSlackServer::start();
    seed_users_and_channels(&server);
    let tmp = TempDir::new("edges");
    let factory = TestFactory::new(&server, tmp.path.clone());

    // 1. print_messages_text empty & channel_name=None (raw ID not in cache) + history cursor with numeric limit & has_more=false.
    server.set_api(
        "conversations.history",
        json!({"ok": true, "has_more": false, "messages": []}),
    );
    let (code, out, _) = run_cmd(
        &factory,
        true,
        &[
            "slack",
            "--text",
            "history",
            "C99UNKNOWN",
            "--cursor",
            "c1",
            "--limit",
            "10",
        ],
    );
    assert_eq!(code, 0);
    assert!(out.contains("(no messages)"));

    // Message with attachment-only text (empty msg.text), file without url, attachment without name, and channel_name=None in text mode.
    server.set_api(
        "conversations.history",
        json!({
            "ok": true,
            "has_more": false,
            "messages": [{
                "ts": "1733900010.000000",
                "user": "U99MISSING",
                "text": "",
                "attachments": [{"title": "AttOnly", "text": "body"}],
                "files": [
                    {"name": "no-url.txt"},
                    {"id": "FNO_NAME"}
                ]
            }]
        }),
    );
    server.set_api(
        "users.info",
        json!({"ok": false, "error": "user_not_found"}),
    );
    let (code, out, _) = run_cmd(
        &factory,
        true,
        &[
            "slack",
            "--text",
            "search",
            "https://acme.slack.com/archives/C99UNKNOWN/p1733900010000000",
        ],
    );
    assert_eq!(code, 0);
    assert!(out.contains("C99UNKNOWN"));
    assert!(out.contains("Title: AttOnly"));
    assert!(out.contains("no-url.txt"));

    // Restore users.info for subsequent tests.
    seed_users_and_channels(&server);

    // 2. thread with --cursor + numeric limit, and without --cursor + numeric limit, with has_more=false.
    server.set_api(
        "conversations.replies",
        json!({
            "ok": true,
            "has_more": false,
            "messages": [{"ts": "1733900001.000000", "user": "U01ALICE", "text": "root"}]
        }),
    );
    assert_eq!(
        run_cmd(
            &factory,
            false,
            &[
                "slack",
                "thread",
                "C01GENERAL",
                "1733900001.000000",
                "--cursor",
                "c2",
                "--limit",
                "10"
            ]
        )
        .0,
        0
    );
    assert_eq!(
        run_cmd(
            &factory,
            false,
            &[
                "slack",
                "thread",
                "C01GENERAL",
                "1733900001.000000",
                "--limit",
                "10"
            ]
        )
        .0,
        0
    );

    // 3. search: text mode with next_cursor, channel fallback to #unknown, invalid date, API error, permalink error paths.
    server.set_api(
        "search.messages",
        json!({
            "ok": true,
            "messages": {
                "total": 40,
                "pagination": {"page": 1, "page_count": 2},
                "matches": [{
                    "ts": "1733900001.000000",
                    "user": "U01ALICE",
                    "text": "found",
                    "channel": {"id": "C01GENERAL", "name": "general"}
                }]
            }
        }),
    );
    let (code, out, _) = run_cmd(
        &factory,
        true,
        &[
            "slack",
            "--text",
            "search",
            "found",
            "--channel",
            "#not-in-list",
        ],
    );
    assert_eq!(code, 0);
    assert!(out.contains("more matches; pass --cursor"));

    assert_eq!(
        run_cmd(
            &factory,
            false,
            &["slack", "search", "q", "--after", "bad-date"]
        )
        .0,
        2
    );
    server.push_api(
        "search.messages",
        json!({"ok": false, "error": "search_err"}),
    );
    assert_eq!(run_cmd(&factory, false, &["slack", "search", "q"]).0, 1);

    // Permalink with thread_ts where conversations.replies fails or returns non-matching ts.
    server.push_api(
        "conversations.replies",
        json!({"ok": false, "error": "thread_not_found"}),
    );
    assert_eq!(
        run_cmd(&factory, false, &["slack", "search", "https://acme.slack.com/archives/C01GENERAL/p1733900002000000?thread_ts=1733900001.000000"]).0,
        5
    );
    server.push_api(
        "conversations.replies",
        json!({"ok": true, "messages": [{"ts": "1733900001.000000", "text": "other"}]}),
    );
    server.push_api("conversations.history", json!({"ok": true, "messages": []}));
    let (code, out, _) = run_cmd(
        &factory,
        false,
        &[
            "slack",
            "search",
            "https://acme.slack.com/archives/C01GENERAL/p1733900002000000?thread_ts=1733900001.000000",
        ],
    );
    assert_eq!(code, 0);
    assert!(out.contains("\"returned\": 0") || out.contains("\"total\": 0"));
    server.push_api(
        "conversations.history",
        json!({"ok": false, "error": "channel_not_found"}),
    );
    assert_eq!(
        run_cmd(
            &factory,
            false,
            &[
                "slack",
                "search",
                "https://acme.slack.com/archives/C01GENERAL/p1733900002000000"
            ]
        )
        .0,
        5
    );

    // 4. resolve_channel("@U01ALICE1") found ONLY on refresh (second fetch_all_channels call).
    // Seed disk cache first via channels call.
    assert_eq!(run_cmd(&factory, false, &["slack", "channels"]).0, 0);
    server.set_api(
        "users.conversations",
        json!({
            "ok": true,
            "channels": [
                {"id": "D99NEWDM", "is_im": true, "user": "U01ALICE1"}
            ]
        }),
    );
    server.set_api(
        "conversations.history",
        json!({"ok": true, "has_more": false, "messages": []}),
    );
    assert_eq!(
        run_cmd(&factory, false, &["slack", "history", "@U01ALICE1"]).0,
        0
    );
    seed_users_and_channels(&server);

    // 5. list_users multi-page pagination + deleted user + search_users empty query & unknown UID.
    server.push_api(
        "users.list",
        json!({
            "ok": true,
            "members": [
                {"id": "U01ALICE", "name": "alice", "real_name": "Alice", "deleted": false, "profile": {"display_name_normalized": "Alice"}},
                {"id": "U09DEL", "name": "ghost", "real_name": "Ghost", "deleted": true, "profile": {}}
            ],
            "response_metadata": {"next_cursor": "u_page2"}
        }),
    );
    server.push_api(
        "users.list",
        json!({
            "ok": true,
            "members": [
                {"id": "U02BOB", "name": "bob", "real_name": "Bob", "deleted": false, "profile": {"display_name_normalized": "Bob"}}
            ],
            "response_metadata": {"next_cursor": ""}
        }),
    );
    let (code, out, _) = run_cmd(
        &factory,
        false,
        &["slack", "users", "--all", "--limit", "10"],
    );
    assert_eq!(code, 0);
    let users: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(users["count"], 2);

    assert_eq!(run_cmd(&factory, false, &["slack", "users", "   "]).0, 2);
    server.push_api(
        "users.info",
        json!({"ok": false, "error": "user_not_found"}),
    );
    let (code, out, _) = run_cmd(&factory, false, &["slack", "users", "U999999999"]);
    assert_eq!(code, 0);
    let empty_u: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(empty_u["count"], 0);

    // 6. list_channels filter matching empty + unknown filter target + channels with no topic/purpose.
    let (code, out, _) = run_cmd(
        &factory,
        false,
        &[
            "slack",
            "channels",
            "--filter",
            "zzzz_nomatch",
            "--filter-targets",
            "unknown",
        ],
    );
    assert_eq!(code, 0);
    let chp: Value = serde_json::from_str(&out).unwrap();
    assert!(chp["channels"].as_array().unwrap().is_empty());

    // 7. unreads edge paths: prefs error / missing field / bad JSON, client.counts error, missing sections,
    //    missing id, unknown DM/mpim/channel not in channel_map, and backfill conversations.history error.
    server.push_api(
        "users.prefs.get",
        json!({"ok": false, "error": "not_allowed"}),
    );
    server.push_api(
        "client.counts",
        json!({"ok": false, "error": "counts_fail"}),
    );
    assert_eq!(run_cmd(&factory, false, &["slack", "unreads"]).0, 1);

    server.push_api("users.prefs.get", json!({"ok": true, "prefs": {}}));
    server.push_api(
        "client.counts",
        json!({
            "ok": true,
            "ims": [{"has_unreads": true, "id": "D99UNLISTED", "mention_count": 1}],
            "mpims": [{"has_unreads": true, "id": "G99UNLISTED", "mention_count": 0}],
            "channels": [
                {"has_unreads": true},
                {"has_unreads": true, "id": "C99UNLISTED", "mention_count": 0}
            ]
        }),
    );
    server.push_api(
        "conversations.history",
        json!({"ok": false, "error": "not_in_channel"}),
    );
    server.push_api(
        "conversations.history",
        json!({"ok": false, "error": "not_in_channel"}),
    );
    server.push_api(
        "conversations.history",
        json!({"ok": false, "error": "not_in_channel"}),
    );
    let (code, out, _) = run_cmd(&factory, false, &["slack", "unreads"]);
    assert_eq!(code, 0);
    assert!(out.contains("D99UNLISTED"));
    assert!(out.contains("G99UNLISTED"));
    assert!(out.contains("C99UNLISTED"));

    server.push_api(
        "users.prefs.get",
        json!({"ok": true, "prefs": {"all_notifications_prefs": "{bad-json"}}),
    );
    server.push_api("client.counts", json!({"ok": true})); // missing ims/mpims/channels keys
    let (code, out, _) = run_cmd(&factory, false, &["slack", "unreads", "--summary"]);
    assert_eq!(code, 0);
    let ur: Value = serde_json::from_str(&out).unwrap();
    assert!(ur["unread_channels"].as_array().unwrap().is_empty());

    // 8. download_file edge paths: missing file obj, HTTP 500, body > max_bytes, network error, bad --out path.
    server.push_api("files.info", json!({"ok": true}));
    assert_eq!(
        run_cmd(&factory, false, &["slack", "download", "F_MISSING_OBJ"]).0,
        5
    );

    let err_url = format!("{}/files/err", server.base_url);
    server.push_api(
        "files.info",
        json!({"ok": true, "file": {"id": "F_500", "name": "a.txt", "url_private": err_url}}),
    );
    server.push("/files/err", MockResponse::status_text(500, "nope"));
    assert_eq!(
        run_cmd(&factory, false, &["slack", "download", "F_500"]).0,
        1
    );

    let big_url = format!("{}/files/big", server.base_url);
    server.push_api(
        "files.info",
        json!({"ok": true, "file": {"id": "F_BIG", "name": "b.txt", "url_private": big_url}}),
    );
    server.push(
        "/files/big",
        MockResponse::bytes("text/plain", vec![b'x'; 20]),
    );
    assert_eq!(
        run_cmd(
            &factory,
            false,
            &["slack", "download", "F_BIG", "--max-bytes", "5"]
        )
        .0,
        2
    );

    server.push_api("files.info", json!({"ok": true, "file": {"id": "F_NET", "name": "c.txt", "url_private": "http://127.0.0.1:1/nope"}}));
    assert_eq!(
        run_cmd(&factory, false, &["slack", "download", "F_NET"]).0,
        1
    );

    // Untrusted download host is rejected before sending credentials.
    server.push_api(
        "files.info",
        json!({"ok": true, "file": {"id": "F_EVIL", "name": "evil.txt", "url_private": "https://evil.example.com/steal"}}),
    );
    let (code, _, err) = run_cmd(&factory, false, &["slack", "download", "F_EVIL"]);
    assert_eq!(code, 1);
    assert!(err.contains("untrusted download host"));

    let ok_url = format!("{}/files/ok", server.base_url);
    server.push_api("files.info", json!({"ok": true, "file": {"id": "F_OK", "name": "ok.txt", "mimetype": "text/plain", "url_private": ok_url}}));
    server.push(
        "/files/ok",
        MockResponse::bytes("text/plain", b"hello".to_vec()),
    );
    assert_eq!(
        run_cmd(
            &factory,
            false,
            &[
                "slack",
                "download",
                "F_OK",
                "--out",
                "/nonexistent_dir_slack_test/x.txt"
            ]
        )
        .0,
        1
    );

    // 9. saved list empty text, limit break inside page, replies empty, saved update JSON.
    server.push_api("saved.list", json!({"ok": true, "saved_items": []}));
    let (code, out, _) = run_cmd(
        &factory,
        true,
        &["slack", "--text", "saved", "list", "--summary"],
    );
    assert_eq!(code, 0);
    assert!(out.contains("(no saved items)"));

    server.push_api(
        "saved.list",
        json!({
            "ok": true,
            "saved_items": [
                {"item_id": "C01GENERAL", "ts": "1733900001.000000", "state": "saved"},
                {"item_id": "C01GENERAL", "ts": "1733900002.000000", "state": "saved"}
            ]
        }),
    );
    server.push_api("conversations.history", json!({"ok": true, "messages": []}));
    server.push_api("conversations.replies", json!({"ok": true, "messages": []}));
    let (code, out, _) = run_cmd(&factory, false, &["slack", "saved", "list", "--limit", "1"]);
    assert_eq!(code, 0);
    let sv: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(sv["items"].as_array().unwrap().len(), 1);

    server.push_api("saved.update", json!({"ok": true}));
    let (code, out, _) = run_cmd(
        &factory,
        false,
        &[
            "slack",
            "--allow-write",
            "saved",
            "update",
            "C01GENERAL",
            "1733900001.000000",
            "--mark",
            "completed",
        ],
    );
    assert_eq!(code, 0);
    assert!(out.contains("\"ok\": true"));

    // 10. usergroups: list text (non-empty), me JSON + me empty text, create/update/set-members JSON + missing usergroup errors.
    server.set_api(
        "usergroups.list",
        json!({
            "ok": true,
            "usergroups": [{
                "id": "S01ONCALL",
                "name": "Oncall",
                "handle": "oncall",
                "user_count": 2,
                "users": ["U01SELFUSER", "U02BOB"]
            }]
        }),
    );
    let (code, out, _) = run_cmd(&factory, true, &["slack", "--text", "usergroups", "list"]);
    assert_eq!(code, 0);
    assert!(out.contains("@oncall"));
    let (code, out, _) = run_cmd(&factory, false, &["slack", "usergroups", "me"]);
    assert_eq!(code, 0);
    assert!(out.contains("S01ONCALL"));

    server.push_api("usergroups.list", json!({"ok": true, "usergroups": []}));
    let (code, out, _) = run_cmd(&factory, true, &["slack", "--text", "usergroups", "me"]);
    assert_eq!(code, 0);
    assert!(out.contains("(no usergroups)"));

    let ug = json!({"id": "S02NEW", "name": "New", "handle": "new", "user_count": 1});
    server.push_api("usergroups.create", json!({"ok": true, "usergroup": ug}));
    assert!(
        run_cmd(
            &factory,
            false,
            &["slack", "--allow-write", "usergroups", "create", "New"]
        )
        .1
        .contains("S02NEW")
    );
    server.push_api("usergroups.create", json!({"ok": true}));
    assert_eq!(
        run_cmd(
            &factory,
            false,
            &["slack", "--allow-write", "usergroups", "create", "New"]
        )
        .0,
        1
    );

    server.push_api("usergroups.update", json!({"ok": true, "usergroup": ug}));
    assert!(
        run_cmd(
            &factory,
            false,
            &[
                "slack",
                "--allow-write",
                "usergroups",
                "update",
                "S02NEW",
                "--name",
                "New2"
            ]
        )
        .1
        .contains("S02NEW")
    );
    server.push_api("usergroups.update", json!({"ok": true}));
    assert_eq!(
        run_cmd(
            &factory,
            false,
            &[
                "slack",
                "--allow-write",
                "usergroups",
                "update",
                "S02NEW",
                "--name",
                "New2"
            ]
        )
        .0,
        1
    );

    server.push_api(
        "usergroups.users.update",
        json!({"ok": true, "usergroup": ug}),
    );
    assert!(
        run_cmd(
            &factory,
            false,
            &[
                "slack",
                "--allow-write",
                "usergroups",
                "set-members",
                "S02NEW",
                "U01ALICE"
            ]
        )
        .1
        .contains("S02NEW")
    );
    server.push_api("usergroups.users.update", json!({"ok": true}));
    assert_eq!(
        run_cmd(
            &factory,
            false,
            &[
                "slack",
                "--allow-write",
                "usergroups",
                "set-members",
                "S02NEW",
                "U01ALICE"
            ]
        )
        .0,
        1
    );
    server.push_api(
        "usergroups.users.update",
        json!({"ok": false, "error": "permission_denied"}),
    );
    assert_eq!(
        run_cmd(
            &factory,
            false,
            &[
                "slack",
                "--allow-write",
                "usergroups",
                "set-members",
                "S02NEW",
                "U01ALICE"
            ]
        )
        .0,
        1
    );

    // 11. react JSON + error, unreact text + error, mark history/mark error, join JSON.
    server.push_api("reactions.add", json!({"ok": true}));
    assert!(
        run_cmd(
            &factory,
            false,
            &[
                "slack",
                "--allow-write",
                "react",
                "C01GENERAL",
                "1733900001.000000",
                "eyes"
            ]
        )
        .1
        .contains("\"ok\": true")
    );
    server.push_api(
        "reactions.add",
        json!({"ok": false, "error": "already_reacted"}),
    );
    assert_eq!(
        run_cmd(
            &factory,
            false,
            &[
                "slack",
                "--allow-write",
                "react",
                "C01GENERAL",
                "1733900001.000000",
                "eyes"
            ]
        )
        .0,
        1
    );

    server.push_api("reactions.remove", json!({"ok": true}));
    assert!(
        run_cmd(
            &factory,
            true,
            &[
                "slack",
                "--text",
                "--allow-write",
                "unreact",
                "C01GENERAL",
                "1733900001.000000",
                "eyes"
            ]
        )
        .1
        .contains("Removed")
    );
    server.push_api(
        "reactions.remove",
        json!({"ok": false, "error": "no_reaction"}),
    );
    assert_eq!(
        run_cmd(
            &factory,
            false,
            &[
                "slack",
                "--allow-write",
                "unreact",
                "C01GENERAL",
                "1733900001.000000",
                "eyes"
            ]
        )
        .0,
        1
    );

    server.push_api(
        "conversations.history",
        json!({"ok": false, "error": "channel_not_found"}),
    );
    assert_eq!(
        run_cmd(
            &factory,
            false,
            &["slack", "--allow-write", "mark", "C01GENERAL"]
        )
        .0,
        5
    );
    server.push_api(
        "conversations.mark",
        json!({"ok": false, "error": "mark_fail"}),
    );
    assert_eq!(
        run_cmd(
            &factory,
            false,
            &[
                "slack",
                "--allow-write",
                "mark",
                "C01GENERAL",
                "1733900001.000000"
            ]
        )
        .0,
        1
    );

    server.push_api("conversations.join", json!({"ok": true}));
    assert!(
        run_cmd(
            &factory,
            false,
            &["slack", "--allow-write", "join", "C01GENERAL"]
        )
        .1
        .contains("\"ok\": true")
    );

    // 12. Network error paths for api() and edge_post() using unreachable localhost port 1.
    let mut dead_client = SlackClient::with_config(
        common::sample_session(),
        SlackEndpoints {
            api_base: "http://127.0.0.1:1/api".into(),
            edge_base: "http://127.0.0.1:1/edge".into(),
        },
        WritePolicy::default(),
        tmp.path.clone(),
        0,
        Box::new(|_| {}),
    );
    assert_eq!(dead_client.api("auth.test", &[]).unwrap_err().code, 1);
    assert_eq!(
        dead_client
            .edge_post("users/search", json!({}))
            .unwrap_err()
            .code,
        1
    );

    // 13. Final 100% coverage edges:
    // - thread with --cursor + duration --limit (hits `_ => 100` fallback)
    assert_eq!(
        run_cmd(
            &factory,
            false,
            &[
                "slack",
                "thread",
                "C01GENERAL",
                "1733900001.000000",
                "--cursor",
                "c3",
                "--limit",
                "1d"
            ]
        )
        .0,
        0
    );
    // - search --channel with IDs missing from the name cache: names come from
    //   conversations.info, and DM IDs become <@U...> (Slack matches DMs by user).
    server.on_api("conversations.info", |req| {
        match req.form_params().get("channel").map(String::as_str) {
            Some("D99UNLISTD") => json!({"ok": true, "channel": {"id": "D99UNLISTD", "is_im": true, "user": "U99DMUSER1"}}),
            Some("C99NONAME0") => json!({"ok": true, "channel": {"id": "C99NONAME0"}}),
            _ => json!({"ok": true, "channel": {"id": "C99UNLISTED", "name": "unlisted"}}),
        }
    });
    let last_search_query = |server: &MockSlackServer| {
        server
            .recorded()
            .iter()
            .rev()
            .find(|r| r.path.ends_with("/search.messages"))
            .and_then(|r| r.form_params().get("query").cloned())
            .unwrap_or_default()
    };
    for (channel, expected) in [
        ("C99UNLISTED", "in:#unlisted"),
        ("D99UNLISTD", "in:<@U99DMUSER1>"),
        ("@U99DMUSER1", "in:<@U99DMUSER1>"),
        ("#general", "in:#general"),
    ] {
        let (code, _, err) = run_cmd(
            &factory,
            false,
            &["slack", "search", "hi", "--channel", channel],
        );
        assert_eq!(code, 0, "channel={channel} stderr={err}");
        assert!(
            last_search_query(&server).contains(expected),
            "channel={channel} query={}",
            last_search_query(&server)
        );
    }
    assert_eq!(
        run_cmd(
            &factory,
            false,
            &["slack", "search", "hi", "--channel", "C99NONAME0"]
        )
        .0,
        5
    );
    // - list_channels filter matching purpose (hits purpose closure) + users.conversations without "channels" array
    let (code, out, _) = run_cmd(
        &factory,
        false,
        &[
            "slack",
            "channels",
            "--refresh",
            "--filter",
            "fleet",
            "--filter-targets",
            "purpose",
        ],
    );
    assert_eq!(code, 0);
    assert!(out.contains("C01INFRA1"));
    server.push_api("users.conversations", json!({"ok": true}));
    assert_eq!(
        run_cmd(&factory, false, &["slack", "channels", "--refresh"]).0,
        0
    );

    // - list_users with missing "members" AND member with no "id" + member with real_name_normalized fallback
    server.push_api("users.list", json!({"ok": true}));
    assert_eq!(run_cmd(&factory, false, &["slack", "users", "--all"]).0, 0);
    server.push_api(
        "users.list",
        json!({
            "ok": true,
            "members": [
                {"name": "no_id"},
                {"id": "U07NORM01", "name": "norm", "profile": {"real_name_normalized": "Norm Real"}}
            ]
        }),
    );
    let (code, out, _) = run_cmd(&factory, false, &["slack", "users", "--all"]);
    assert_eq!(code, 0);
    assert!(out.contains("Norm Real"));

    // - normalize_message with empty attachments array (`!at.is_empty()` false branch)
    server.push_api(
        "conversations.history",
        json!({
            "ok": true,
            "has_more": false,
            "messages": [{"ts": "1733900099.000000", "user": "U01MIKE01", "text": "plain", "attachments": []}]
        }),
    );
    assert_eq!(
        run_cmd(&factory, false, &["slack", "history", "C01INFRA1"]).0,
        0
    );

    // - unreads with valid JSON all_notifications_prefs missing "channels" object
    server.push_api(
        "users.prefs.get",
        json!({"ok": true, "prefs": {"all_notifications_prefs": "{}"}}),
    );
    server.push_api("client.counts", json!({"ok": true}));
    assert_eq!(
        run_cmd(&factory, false, &["slack", "unreads", "--summary"]).0,
        0
    );

    // - download_file body read error (truncated response with larger Content-Length)
    let trunc_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let trunc_addr = trunc_listener.local_addr().unwrap();
    let trunc_handle = std::thread::spawn(move || {
        use std::io::{Read, Write};
        if let Ok((mut stream, _)) = trunc_listener.accept() {
            let mut buf = [0u8; 512];
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 500\r\nConnection: close\r\n\r\nshort",
            );
            let _ = stream.flush();
        }
    });
    let trunc_url = format!("http://{trunc_addr}/trunc.bin");
    server.push_api(
        "files.info",
        json!({"ok": true, "file": {"id": "F_TRUNC", "name": "t.bin", "url_private": trunc_url}}),
    );
    assert_eq!(
        run_cmd(&factory, false, &["slack", "download", "F_TRUNC"]).0,
        1
    );
    let _ = trunc_handle.join();
}

#[test]
fn config_and_doctor_cli_end_to_end() {
    let server = MockSlackServer::start();
    let tmp = TempDir::new("config-doctor");
    let home = tmp.path.join("home");
    let slack_home = tmp.path.join("custom-slack");
    let slack_dir = home.join("Library/Application Support/Slack");
    fs::create_dir_all(&slack_dir).unwrap();
    fs::write(slack_dir.join("Cookies"), b"stub").unwrap();
    let factory = TestFactory::new(&server, tmp.path.join("cache"));

    // Test CLI dispatch with explicit AppConfig (config init/path/show + doctor in JSON & text)
    let env = slack::config::ConfigEnv {
        home: Some(home.clone()),
        slack_home: Some(slack_home.clone()),
        slack_config: None,
        slack_cache_dir: None,
    };
    let cfg = slack::config::AppConfig::load_from_env(&env).unwrap();

    let run_with_cfg = |args: &[&str], json_mode: bool, c: &slack::config::AppConfig| {
        use clap::Parser;
        let cli = slack::cli::Cli::try_parse_from(args).unwrap();
        let mut out = Vec::new();
        let res = slack::cli::execute_with_config(
            &cli,
            c,
            WritePolicy::default(),
            json_mode,
            &factory,
            &mut out,
        );
        (res, String::from_utf8(out).unwrap())
    };

    let (res, out) = run_with_cfg(&["slack", "config", "init"], false, &cfg);
    assert!(res.is_ok());
    assert!(out.contains("created"));
    let (res, out) = run_with_cfg(&["slack", "config", "init"], false, &cfg);
    assert!(res.is_ok());
    assert!(out.contains("exists"));
    let (res, out) = run_with_cfg(&["slack", "config", "init"], true, &cfg);
    assert!(res.is_ok());
    assert!(out.contains("\"created\": false"));

    let (res, out) = run_with_cfg(&["slack", "config", "path"], false, &cfg);
    assert!(res.is_ok());
    assert!(out.contains("slack.toml"));
    let (res, out) = run_with_cfg(&["slack", "config", "path"], true, &cfg);
    assert!(res.is_ok());
    assert!(out.contains("\"exists\": true"));

    let loaded = slack::config::AppConfig::load_from_env(&env).unwrap();
    let (res, out) = run_with_cfg(&["slack", "config", "show"], false, &loaded);
    assert!(res.is_ok());
    assert!(out.contains("loaded=true"));
    let (res, out) = run_with_cfg(&["slack", "config", "show"], true, &loaded);
    assert!(res.is_ok());
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["config_loaded"], true);

    // Doctor via binary subprocess with custom SLACK_HOME and HOME
    let bin = env!("CARGO_BIN_EXE_slack");
    let doc_out = Command::new(bin)
        .args(["doctor", "--text"])
        .env("HOME", &home)
        .env("SLACK_HOME", &slack_home)
        .output()
        .unwrap();
    // No real xoxc tokens in fake slack_dir => doctor exits 1
    assert_eq!(doc_out.status.code(), Some(1));

    // Doctor with TestFactory (live session mocked OK) in JSON and text modes
    let cfg_with_slack = slack::config::AppConfig {
        paths: slack::config::PathsConfig {
            slack_data_dir: Some(slack_dir.clone()),
            ..loaded.paths.clone()
        },
        ..loaded.clone()
    };
    let (res, out) = run_with_cfg(&["slack", "doctor"], true, &cfg_with_slack);
    assert!(res.is_ok());
    let dv: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(dv["ok"], true);
    let (res, out) = run_with_cfg(&["slack", "doctor"], false, &cfg_with_slack);
    assert!(res.is_ok());
    assert!(out.contains("summary: 0 error(s), 0 warning(s)"));

    // slack.toml read_only = true hard-locks writes even with --allow-write
    fs::write(
        slack_home.join("slack.toml"),
        "[defaults]\nread_only = true\n",
    )
    .unwrap();
    let blocked = Command::new(bin)
        .args(["--allow-write", "saved", "clear-completed"])
        .env("HOME", &home)
        .env("SLACK_HOME", &slack_home)
        .output()
        .unwrap();
    assert!(matches!(blocked.status.code(), Some(3 | 6)));
    // Verify policy precedence directly as well
    let cfg_ro = slack::config::AppConfig::load_from_env(&env).unwrap();
    let pol = WritePolicy::from_env_and_defaults(
        false,
        true,
        None,
        cfg_ro.defaults.read_only,
        cfg_ro.defaults.allow_channels.as_deref(),
    );
    assert!(pol.read_only);
    assert!(!pol.allow_write);

    // Invalid slack.toml returns exit code 2
    fs::write(slack_home.join("slack.toml"), "[[broken").unwrap();
    let bad_cfg = Command::new(bin)
        .args(["config", "show"])
        .env("HOME", &home)
        .env("SLACK_HOME", &slack_home)
        .output()
        .unwrap();
    assert_eq!(bad_cfg.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad_cfg.stderr).contains("slack.toml"));

    // schema needs no config; doctor reports the broken config as a failed check.
    let schema = Command::new(bin)
        .arg("schema")
        .env("HOME", &home)
        .env("SLACK_HOME", &slack_home)
        .output()
        .unwrap();
    assert_eq!(schema.status.code(), Some(0));
    let doctor = Command::new(bin)
        .arg("doctor")
        .env("HOME", &home)
        .env("SLACK_HOME", &slack_home)
        .output()
        .unwrap();
    assert_eq!(doctor.status.code(), Some(2));
    let report: Value = serde_json::from_slice(&doctor.stdout).unwrap();
    assert_eq!(report["checks"][0]["name"], "config");
    assert_eq!(report["checks"][0]["status"], "error");

    // SlackClient::from_app_config constructs cleanly
    let live_client = SlackClient::from_app_config(
        factory.sessions[0].clone(),
        WritePolicy::default(),
        &cfg_with_slack,
    );
    assert_eq!(live_client.session.team_id, "T01TESTTEAM");
}
