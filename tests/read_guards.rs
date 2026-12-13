mod common;

use common::{MockResponse, MockSlackServer, TempDir, TestFactory, seed_users_and_channels};
use serde_json::{Value, json};
use slack::cli::run_cli_with_env;
use slack::policy::ReadPolicy;

fn run_env(factory: &TestFactory, toml: &str, args: &[&str]) -> (u8, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let os_args = args.iter().map(std::ffi::OsString::from).collect();
    let env = common::config_env(&factory.cache_dir, toml);
    let code = run_cli_with_env(os_args, false, &env, factory, &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn read_policy_matrix() {
    // Default blocks DM, private, external and allows public.
    let def = ReadPolicy::default();
    assert!(
        def.check_read("C01INFRA1", Some("infra"), false, false, false)
            .is_ok()
    );
    assert_eq!(
        def.check_read("D01MIKEDM", Some("@mike"), true, false, false)
            .unwrap_err()
            .code,
        7
    );
    assert_eq!(
        def.check_read("C01PRIV01", Some("platform-secret"), false, true, false)
            .unwrap_err()
            .code,
        7
    );
    assert_eq!(
        def.check_read("C01EXT001", Some("ext-partner"), false, false, true)
            .unwrap_err()
            .code,
        7
    );

    // Flag, env "1", and config each enable DMs.
    let via_flag = ReadPolicy::from_sources(true, None, false, &[], &[]).unwrap();
    assert!(via_flag.check_dm("D01MIKEDM").is_ok());
    let via_env = ReadPolicy::from_sources(false, Some("1"), false, &[], &[]).unwrap();
    assert!(via_env.check_dm("D01MIKEDM").is_ok());
    let via_cfg = ReadPolicy::from_sources(false, None, true, &[], &[]).unwrap();
    assert!(via_cfg.check_dm("D01MIKEDM").is_ok());

    // ["*"] allows any private name.
    let star = ReadPolicy::from_sources(false, None, false, &["*".into()], &[]).unwrap();
    assert!(
        star.check_read("C01PRIV01", Some("anything"), false, true, false)
            .is_ok()
    );
    assert!(
        star.check_read("C01PRIV01", None, false, true, false)
            .is_ok()
    );

    // ["infra"] matches exact name only, not prefix.
    let exact = ReadPolicy::from_sources(false, None, false, &["infra".into()], &[]).unwrap();
    assert!(
        exact
            .check_read("C01PRIV01", Some("infra"), false, true, false)
            .is_ok()
    );
    assert_eq!(
        exact
            .check_read("C01PRIV01", Some("infra-secret"), false, true, false)
            .unwrap_err()
            .code,
        7
    );

    // ["infra-.*"] matches prefix.
    let prefix = ReadPolicy::from_sources(false, None, false, &["infra-.*".into()], &[]).unwrap();
    assert!(
        prefix
            .check_read("C01PRIV01", Some("infra-secret"), false, true, false)
            .is_ok()
    );

    // ["#infra"] equals ["infra"].
    let hash_entry = ReadPolicy::from_sources(false, None, false, &["#infra".into()], &[]).unwrap();
    assert!(
        hash_entry
            .check_read("C01PRIV01", Some("infra"), false, true, false)
            .is_ok()
    );
    assert_eq!(
        hash_entry
            .check_read("C01PRIV01", Some("infra-secret"), false, true, false)
            .unwrap_err()
            .code,
        7
    );

    // Private + external channel requires both lists.
    let priv_only = ReadPolicy::from_sources(false, None, false, &["*".into()], &[]).unwrap();
    assert_eq!(
        priv_only
            .check_read("C01BOTH01", Some("ext-priv"), false, true, true)
            .unwrap_err()
            .code,
        7
    );
    let ext_only = ReadPolicy::from_sources(false, None, false, &[], &["*".into()]).unwrap();
    assert_eq!(
        ext_only
            .check_read("C01BOTH01", Some("ext-priv"), false, true, true)
            .unwrap_err()
            .code,
        7
    );
    let both = ReadPolicy::from_sources(false, None, false, &["*".into()], &["*".into()]).unwrap();
    assert!(
        both.check_read("C01BOTH01", Some("ext-priv"), false, true, true)
            .is_ok()
    );

    // Invalid regex returns usage error (exit 2) naming config key.
    let err = ReadPolicy::from_sources(false, None, false, &["(".into()], &[]).unwrap_err();
    assert_eq!(err.code, 2);
    assert!(err.message.contains("read_access.private_channels"));
}

#[test]
fn direct_reads_blocked_by_default() {
    let server = MockSlackServer::start();
    seed_users_and_channels(&server);
    server.set_api(
        "conversations.history",
        json!({
            "ok": true,
            "messages": [
                {"ts": "1733900000.000100", "user": "U01MIKE01", "text": "hello"}
            ],
            "has_more": false
        }),
    );
    server.set_api(
        "conversations.replies",
        json!({
            "ok": true,
            "messages": [
                {"ts": "1733900000.000100", "user": "U01MIKE01", "text": "reply"}
            ],
            "has_more": false
        }),
    );

    let tmp = TempDir::new("read-guards-direct");
    let factory = TestFactory::new(&server, tmp.path.clone());

    // Direct DM by ID: exit 7 with zero HTTP calls.
    server.clear_recorded();
    let (code, _, err) = run_env(&factory, "", &["slack", "history", "D01MIKEDM"]);
    assert_eq!(code, 7, "stderr={err}");
    assert!(
        server.recorded().is_empty(),
        "expected ZERO HTTP calls for D-id DM, got {:?}",
        server.recorded()
    );
    let ev: Value = serde_json::from_str(&err).unwrap();
    assert_eq!(ev["code"], 7);
    assert!(ev["hint"].as_str().unwrap().contains("--allow-dms"));

    // DM by @handle, group DM, private channel, external channel, thread, permalink search.
    let blocked_cases: &[(&[&str], &str)] = &[
        (
            &["slack", "history", "@mike.christopher"],
            "DM reads are disabled",
        ),
        (&["slack", "history", "G01MPIM01"], "DM reads are disabled"),
        (
            &["slack", "history", "#platform-secret"],
            "read_access.private_channels",
        ),
        (
            &["slack", "history", "#ext-partner"],
            "read_access.external_channels",
        ),
        (
            &["slack", "thread", "C01PRIV01", "1733900000.000100"],
            "read_access.private_channels",
        ),
        (
            &[
                "slack",
                "search",
                "https://acme.slack.com/archives/C01PRIV01/p1733900005000500",
            ],
            "read_access.private_channels",
        ),
    ];

    for (args, expected_msg) in blocked_cases {
        server.clear_recorded();
        let (code, _, err) = run_env(&factory, "", args);
        assert_eq!(code, 7, "args={args:?}, stderr={err}");
        let ev: Value = serde_json::from_str(&err).unwrap();
        assert_eq!(ev["code"], 7);
        assert!(
            ev["error"].as_str().unwrap().contains(expected_msg),
            "args={args:?}, error={}",
            ev["error"]
        );
        assert!(
            !server
                .recorded()
                .iter()
                .any(|r| r.path == "/api/conversations.history"
                    || r.path == "/api/conversations.replies"),
            "unexpected message fetch for {args:?}: {:?}",
            server.recorded()
        );
    }

    // Public channel is allowed by default.
    let (code, out, err) = run_env(&factory, "", &["slack", "history", "#infra"]);
    assert_eq!(code, 0, "stderr={err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["count"], 1);
}

#[test]
fn dm_flag_and_config_lists_allow() {
    let server = MockSlackServer::start();
    seed_users_and_channels(&server);
    server.set_api(
        "conversations.history",
        json!({
            "ok": true,
            "messages": [
                {"ts": "1733900000.000100", "user": "U01MIKE01", "text": "allowed"}
            ],
            "has_more": false
        }),
    );

    let tmp = TempDir::new("read-guards-allow");
    let factory = TestFactory::new(&server, tmp.path.clone());

    let (code, _, err) = run_env(
        &factory,
        "",
        &["slack", "--allow-dms", "history", "D01MIKEDM"],
    );
    assert_eq!(code, 0, "stderr={err}");

    let (code, _, err) = run_env(
        &factory,
        "",
        &["slack", "--allow-dms", "history", "G01MPIM01"],
    );
    assert_eq!(code, 0, "stderr={err}");

    let toml_ok =
        "[read_access]\nprivate_channels = [\"platform-.*\"]\nexternal_channels = [\"*\"]\n";
    let (code, _, err) = run_env(&factory, toml_ok, &["slack", "history", "#platform-secret"]);
    assert_eq!(code, 0, "stderr={err}");
    let (code, _, err) = run_env(&factory, toml_ok, &["slack", "history", "#ext-partner"]);
    assert_eq!(code, 0, "stderr={err}");

    // Non-matching exact pattern still blocks.
    let toml_narrow = "[read_access]\nprivate_channels = [\"platform\"]\n";
    let (code, _, err) = run_env(
        &factory,
        toml_narrow,
        &["slack", "history", "#platform-secret"],
    );
    assert_eq!(code, 7, "stderr={err}");
}

#[test]
fn aggregates_hide_blocked_items() {
    let server = MockSlackServer::start();
    seed_users_and_channels(&server);

    server.set_api(
        "users.prefs.get",
        json!({"ok": true, "prefs": {"all_notifications_prefs": "{}"}}),
    );
    server.set_api(
        "client.counts",
        json!({
            "ok": true,
            "ims": [
                {"id": "D01MIKEDM", "has_unreads": true, "mention_count": 1, "last_read": "1.0", "latest": "2.0"}
            ],
            "mpims": [
                {"id": "G01MPIM01", "has_unreads": true, "mention_count": 1, "last_read": "1.0", "latest": "2.0"}
            ],
            "channels": [
                {"id": "C01INFRA1", "has_unreads": true, "mention_count": 1, "last_read": "1.0", "latest": "2.0"},
                {"id": "C01PRIV01", "has_unreads": true, "mention_count": 1, "last_read": "1.0", "latest": "2.0"},
                {"id": "C01EXT001", "has_unreads": true, "mention_count": 1, "last_read": "1.0", "latest": "2.0"}
            ]
        }),
    );
    server.set_api(
        "search.messages",
        json!({
            "ok": true,
            "messages": {
                "total": 3,
                "pagination": {"page_count": 1},
                "matches": [
                    {
                        "ts": "1733900001.000100",
                        "user": "U01MIKE01",
                        "text": "public hi",
                        "channel": {"id": "C01INFRA1", "name": "infra", "is_private": false, "is_ext_shared": false}
                    },
                    {
                        "ts": "1733900002.000100",
                        "user": "U01MIKE01",
                        "text": "private hi",
                        "channel": {"id": "C01PRIV01", "name": "platform-secret", "is_private": true, "is_ext_shared": false}
                    },
                    {
                        "ts": "1733900003.000100",
                        "user": "U01MIKE01",
                        "text": "dm hi",
                        "channel": {"id": "D01MIKEDM", "name": "D01MIKEDM", "is_im": true}
                    }
                ]
            }
        }),
    );
    server.set_api(
        "saved.list",
        json!({
            "ok": true,
            "saved_items": [
                {"item_id": "C01INFRA1", "ts": "1733900001.000100", "date_created": 1733900001, "state": "saved"},
                {"item_id": "D01MIKEDM", "ts": "1733900002.000100", "date_created": 1733900002, "state": "saved"}
            ],
            "response_metadata": {"next_cursor": ""}
        }),
    );

    let tmp = TempDir::new("read-guards-aggregates");
    let factory = TestFactory::new(&server, tmp.path.clone());

    // unreads --summary hides 4 blocked conversations and never calls history on them.
    server.clear_recorded();
    let (code, out, err) = run_env(&factory, "", &["slack", "unreads", "--summary"]);
    assert_eq!(code, 0, "stderr={err}");
    let uv: Value = serde_json::from_str(&out).unwrap();
    let unread = uv["unread_channels"].as_array().unwrap();
    assert_eq!(unread.len(), 1);
    assert_eq!(unread[0]["channel_id"], "C01INFRA1");
    assert_eq!(uv["hidden_by_read_policy"], 4);
    for blocked_id in ["C01PRIV01", "C01EXT001", "G01MPIM01", "D01MIKEDM"] {
        assert!(
            !server.recorded().iter().any(|r| {
                r.path == "/api/conversations.history"
                    && r.form_params().get("channel").map(String::as_str) == Some(blocked_id)
            }),
            "conversations.history called for blocked {blocked_id}"
        );
    }

    // search hides private and DM matches.
    let (code, out, err) = run_env(&factory, "", &["slack", "search", "hi"]);
    assert_eq!(code, 0, "stderr={err}");
    let sv: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(sv["returned"], 1);
    assert_eq!(sv["hidden_by_read_policy"], 2);
    assert_eq!(sv["messages"][0]["channel_id"], "C01INFRA1");

    // search --dm fails closed with exit 7 before search.messages.
    server.clear_recorded();
    let (code, _, err) = run_env(
        &factory,
        "",
        &["slack", "search", "hi", "--dm", "U01MIKE01"],
    );
    assert_eq!(code, 7, "stderr={err}");
    assert!(
        !server
            .recorded()
            .iter()
            .any(|r| r.path == "/api/search.messages"),
        "search.messages should not be called when --dm is blocked"
    );

    // saved list hides DM item.
    let (code, out, err) = run_env(&factory, "", &["slack", "saved", "list", "--summary"]);
    assert_eq!(code, 0, "stderr={err}");
    let lv: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(lv["items"].as_array().unwrap().len(), 1);
    assert_eq!(lv["items"][0]["item_id"], "C01INFRA1");
    assert_eq!(lv["hidden_by_read_policy"], 1);
}

#[test]
fn download_guard() {
    let server = MockSlackServer::start();
    seed_users_and_channels(&server);
    let file_url = format!("{}/files/secret.txt", server.base_url);
    server.on("/files/secret.txt", |_| {
        MockResponse::bytes("text/plain", b"hello file".to_vec())
    });

    let tmp = TempDir::new("read-guards-download");
    let factory = TestFactory::new(&server, tmp.path.clone());

    // Shared only in DM -> exit 7 and no GET to file URL.
    let dm_url = file_url.clone();
    server.on_api("files.info", move |_| {
        json!({
            "ok": true,
            "file": {
                "id": "F01DMFILE",
                "name": "secret.txt",
                "mimetype": "text/plain",
                "size": 10,
                "url_private_download": dm_url,
                "ims": ["D01MIKEDM"]
            }
        })
    });
    server.clear_recorded();
    let (code, _, err) = run_env(&factory, "", &["slack", "download", "F01DMFILE"]);
    assert_eq!(code, 7, "stderr={err}");
    assert!(
        !server
            .recorded()
            .iter()
            .any(|r| r.path == "/files/secret.txt"),
        "file URL should not be fetched when blocked"
    );

    // Shared in both public channel and DM -> allowed.
    let mixed_url = file_url.clone();
    server.on_api("files.info", move |_| {
        json!({
            "ok": true,
            "file": {
                "id": "F01MIXED1",
                "name": "secret.txt",
                "mimetype": "text/plain",
                "size": 10,
                "url_private_download": mixed_url,
                "channels": ["C01INFRA1"],
                "ims": ["D01MIKEDM"]
            }
        })
    });
    let (code, out, err) = run_env(&factory, "", &["slack", "download", "F01MIXED1"]);
    assert_eq!(code, 0, "stderr={err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["content"], "hello file");

    // Unshared file (no share arrays) -> allowed.
    let unshared_url = file_url.clone();
    server.on_api("files.info", move |_| {
        json!({
            "ok": true,
            "file": {
                "id": "F01UNSHR1",
                "name": "secret.txt",
                "mimetype": "text/plain",
                "size": 10,
                "url_private_download": unshared_url
            }
        })
    });
    let (code, _, err) = run_env(&factory, "", &["slack", "download", "F01UNSHR1"]);
    assert_eq!(code, 0, "stderr={err}");
}

#[test]
fn invalid_pattern_fails_closed() {
    let server = MockSlackServer::start();
    seed_users_and_channels(&server);
    let tmp = TempDir::new("read-guards-invalid-regex");
    let factory = TestFactory::new(&server, tmp.path.clone());
    let bad_toml = "[read_access]\nprivate_channels = [\"(\"]\n";

    let (code, _, err) = run_env(&factory, bad_toml, &["slack", "history", "#infra"]);
    assert_eq!(code, 2, "stderr={err}");
    assert!(err.contains("read_access.private_channels"));

    let (code, _, err) = run_env(&factory, bad_toml, &["slack", "config", "show"]);
    assert_eq!(code, 2, "stderr={err}");
    assert!(err.contains("read_access.private_channels"));
}

#[test]
fn channels_listing_not_guarded() {
    let server = MockSlackServer::start();
    seed_users_and_channels(&server);
    let tmp = TempDir::new("read-guards-channels-list");
    let factory = TestFactory::new(&server, tmp.path.clone());

    let (code, out, err) = run_env(&factory, "", &["slack", "channels", "--dms"]);
    assert_eq!(code, 0, "stderr={err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    let ids: Vec<&str> = v["channels"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["id"].as_str())
        .collect();
    assert!(ids.contains(&"C01PRIV01"));
    assert!(ids.contains(&"C01EXT001"));
    assert!(ids.contains(&"D01MIKEDM"));
}
