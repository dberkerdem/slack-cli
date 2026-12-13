mod common;

use common::{MockSlackServer, TempDir, TestFactory};
use serde_json::{Value, json};
use slack::cli::run_cli_with_env;
use slack::policy::{WritePolicy, is_truthy, validate_channel_rule};

fn run_args(factory: &TestFactory, args: &[&str]) -> (u8, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let os_args = args.iter().map(std::ffi::OsString::from).collect();
    let env = common::config_env(&factory.cache_dir, common::OPEN_READ_TOML);
    let code = run_cli_with_env(os_args, false, &env, factory, &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn policy_truthy_and_precedence_matrix() {
    assert!(is_truthy(Some("1")));
    assert!(is_truthy(Some("TRUE")));
    assert!(is_truthy(Some(" yes ")));
    assert!(is_truthy(Some("on")));
    assert!(!is_truthy(Some("0")));
    assert!(!is_truthy(Some("false")));
    assert!(!is_truthy(None));

    // Default is strictly read-only.
    let def = WritePolicy::default();
    assert!(!def.allow_write);
    assert!(!def.read_only);
    assert_eq!(def.check_write("post").unwrap_err().code, 6);

    // --read-only overrides BOTH --allow-write and SLACK_ALLOW_WRITE=1.
    let locked = WritePolicy::from_flags_and_env(true, true, None, None, Some("1"), None);
    assert!(locked.read_only);
    assert!(!locked.allow_write);
    let err = locked.check_write("post").unwrap_err();
    assert_eq!(err.code, 6);
    assert!(err.message.contains("--read-only"));

    // SLACK_READ_ONLY=1 also overrides --allow-write.
    let env_locked =
        WritePolicy::from_flags_and_env(false, true, None, Some("true"), Some("1"), None);
    assert!(env_locked.read_only);
    assert!(!env_locked.allow_write);

    // Channel allowlist / denylist semantics.
    let allow_all = WritePolicy::from_flags_and_env(false, true, Some("true"), None, None, None);
    assert!(allow_all.is_channel_allowed("C99999999"));

    let empty_list = WritePolicy::from_flags_and_env(false, true, Some(" , "), None, None, None);
    assert!(empty_list.is_channel_allowed("C99999999"));

    let wl = WritePolicy::from_flags_and_env(
        false,
        true,
        Some("C01ALLOW1, C01ALLOW2"),
        None,
        None,
        None,
    );
    assert!(wl.check_channel_write("post", "C01ALLOW1").is_ok());
    assert!(wl.check_channel_write("post", "C01ALLOW2").is_ok());
    assert_eq!(
        wl.check_channel_write("post", "C01OTHER1")
            .unwrap_err()
            .code,
        6
    );

    let bl = WritePolicy::from_flags_and_env(
        false,
        true,
        Some("!C01GEN001,!C01ANN002"),
        None,
        None,
        None,
    );
    assert!(bl.check_channel_write("post", "C01DEV001").is_ok());
    assert_eq!(
        bl.check_channel_write("post", "C01GEN001")
            .unwrap_err()
            .code,
        6
    );
    assert_eq!(
        bl.check_channel_write("post", "C01ANN002")
            .unwrap_err()
            .code,
        6
    );

    // Send requires explicit confirmation even when allow_write=true.
    assert_eq!(wl.check_send("C01ALLOW1", false).unwrap_err().code, 6);
    assert!(wl.check_send("C01ALLOW1", true).is_ok());
}

#[test]
fn all_mutating_commands_blocked_by_default_with_zero_write_http_calls() {
    let server = MockSlackServer::start();
    let tmp = TempDir::new("safety-default");
    let factory = TestFactory::new(&server, tmp.path.clone());

    let mutating_invocations: &[&[&str]] = &[
        &["slack", "send", "C01TEST01", "hello", "--yes"],
        &[
            "slack",
            "react",
            "C01TEST01",
            "1733900000.000100",
            "thumbsup",
        ],
        &[
            "slack",
            "unreact",
            "C01TEST01",
            "1733900000.000100",
            "thumbsup",
        ],
        &["slack", "mark", "C01TEST01", "1733900000.000100"],
        &["slack", "join", "C01TEST01"],
        &["slack", "leave", "C01TEST01"],
        &[
            "slack",
            "saved",
            "update",
            "C01TEST01",
            "1733900000.000100",
            "--mark",
            "completed",
        ],
        &["slack", "saved", "clear-completed"],
        &["slack", "usergroups", "create", "Platform"],
        &[
            "slack",
            "usergroups",
            "update",
            "S01GROUP1",
            "--name",
            "Infra",
        ],
        &[
            "slack",
            "usergroups",
            "set-members",
            "S01GROUP1",
            "U01SELFUSER",
        ],
        &["slack", "usergroups", "join", "S01GROUP1"],
        &["slack", "usergroups", "leave", "S01GROUP1"],
    ];

    for args in mutating_invocations {
        server.clear_recorded();
        let (code, _out, err) = run_args(&factory, args);
        assert_eq!(code, 6, "expected exit 6 for {args:?}, stderr={err}");
        assert!(
            server.recorded().is_empty(),
            "expected ZERO HTTP calls for blocked {args:?}, got {:?}",
            server.recorded()
        );
    }
}

#[test]
fn read_only_flag_beats_allow_write_and_yes_on_send() {
    let server = MockSlackServer::start();
    let tmp = TempDir::new("safety-ro");
    let factory = TestFactory::new(&server, tmp.path.clone());

    let (code, _out, err) = run_args(
        &factory,
        &[
            "slack",
            "--read-only",
            "--allow-write",
            "send",
            "C01TEST01",
            "must never send",
            "--yes",
        ],
    );
    assert_eq!(code, 6);
    assert!(err.contains("--read-only"));
    assert!(server.recorded().is_empty());
}

#[test]
fn send_requires_yes_even_with_allow_write_and_supports_safe_dry_run() {
    let server = MockSlackServer::start();
    server.on_api("users.conversations", |_| {
        json!({
            "ok": true,
            "channels": [
                {"id": "C01TEST01", "name": "test-room", "is_private": false}
            ]
        })
    });
    let tmp = TempDir::new("safety-send");
    let factory = TestFactory::new(&server, tmp.path.clone());

    // Without --yes, refuses to send even with --allow-write.
    let (code, _out, err) = run_args(
        &factory,
        &["slack", "--allow-write", "send", "#test-room", "hello"],
    );
    assert_eq!(code, 6);
    assert!(err.contains("--yes"));
    assert!(
        !server
            .recorded()
            .iter()
            .any(|r| r.path == "/api/chat.postMessage"),
        "chat.postMessage must not be called without --yes"
    );

    // --dry-run succeeds even under --read-only and makes zero chat.postMessage calls.
    server.clear_recorded();
    let (code, out, err) = run_args(
        &factory,
        &[
            "slack",
            "--read-only",
            "send",
            "#test-room",
            "check https://github.com/acme/repo",
            "--unfurl",
            "github.com",
            "--dry-run",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["dry_run"], true);
    assert_eq!(v["channel_id"], "C01TEST01");
    assert_eq!(v["unfurl"], true);
    assert!(
        !server
            .recorded()
            .iter()
            .any(|r| r.path == "/api/chat.postMessage"),
        "dry-run must never call chat.postMessage"
    );

    // Dry-run in text mode as well.
    let (code, out, _) = run_args(
        &factory,
        &[
            "slack",
            "--text",
            "send",
            "C01TEST01",
            "preview",
            "--dry-run",
        ],
    );
    assert_eq!(code, 0);
    assert!(out.contains("[dry-run] would send to C01TEST01"));

    // Channel allowlist blocks non-whitelisted channel before posting.
    server.clear_recorded();
    let (code, _out, err) = run_args(
        &factory,
        &[
            "slack",
            "--allow-write",
            "--allow-channels",
            "C01ONLY01",
            "send",
            "C01TEST01",
            "blocked",
            "--yes",
        ],
    );
    assert_eq!(code, 6);
    assert!(err.contains("blocked by channel policy"));
    assert!(server.recorded().is_empty());
}

#[test]
fn channel_rules_reject_items_that_would_match_nothing() {
    for ok in [
        "true",
        "1",
        "C01A",
        "C01A,C02B",
        "!C01A,!D02B",
        " , ",
        "G01PRIV",
    ] {
        assert!(validate_channel_rule(ok).is_ok(), "rule={ok}");
    }
    for bad in [
        "!#general",
        "!general",
        "!c01gen",
        "#general",
        "C01A,!C02B",
        "!C01A,C02B",
        "C",
    ] {
        assert_eq!(
            validate_channel_rule(bad).unwrap_err().code,
            2,
            "rule={bad}"
        );
    }

    // A bad rule stops the command before any API call.
    let server = MockSlackServer::start();
    let tmp = TempDir::new("bad-rule");
    let factory = TestFactory::new(&server, tmp.path.clone());
    let (code, _, err) = run_args(
        &factory,
        &[
            "slack",
            "--allow-write",
            "--allow-channels",
            "!#general",
            "send",
            "C01TEST01",
            "hi",
            "--yes",
        ],
    );
    assert_eq!(code, 2);
    assert!(err.contains("not a channel ID"), "stderr={err}");
    assert!(server.recorded().is_empty());
}

#[test]
fn saved_update_and_usergroup_channels_respect_allowlist() {
    let server = MockSlackServer::start();
    server.set_api("saved.update", json!({"ok": true}));
    server.set_api(
        "usergroups.update",
        json!({"ok": true, "usergroup": {"id": "S01", "name": "g", "handle": "g"}}),
    );
    server.set_api(
        "usergroups.create",
        json!({"ok": true, "usergroup": {"id": "S02", "name": "g", "handle": "g"}}),
    );
    let tmp = TempDir::new("allowlist-writes");
    let factory = TestFactory::new(&server, tmp.path.clone());
    let base = ["slack", "--allow-write", "--allow-channels", "C01ONLY01"];
    let run = |rest: &[&str]| {
        let args: Vec<&str> = base.iter().chain(rest).copied().collect();
        run_args(&factory, &args)
    };

    let blocked: [&[&str]; 3] = [
        &[
            "saved",
            "update",
            "C01OTHER1",
            "1733900000.123456",
            "--mark",
            "completed",
        ],
        &[
            "usergroups",
            "update",
            "S01",
            "--channels",
            "C01ONLY01,C01OTHER1",
        ],
        &["usergroups", "create", "g", "--channels", "C01OTHER1"],
    ];
    for rest in blocked {
        let (code, _, err) = run(rest);
        assert_eq!(code, 6, "args={rest:?} stderr={err}");
    }
    assert!(server.recorded().is_empty());

    let allowed: [&[&str]; 3] = [
        &[
            "saved",
            "update",
            "C01ONLY01",
            "1733900000.123456",
            "--mark",
            "completed",
        ],
        &["usergroups", "update", "S01", "--channels", "C01ONLY01"],
        &["usergroups", "create", "g", "--channels", " C01ONLY01 , "],
    ];
    for rest in allowed {
        let (code, _, err) = run(rest);
        assert_eq!(code, 0, "args={rest:?} stderr={err}");
    }
}
