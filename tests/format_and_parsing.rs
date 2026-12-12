use serde_json::json;
use slack::error::SlackError;
use slack::format::{
    HistoryLimit, build_date_filters, civil_from_days, clean_slack_text, days_from_civil,
    decode_cursor, encode_cursor, extract_attachments_text, extract_blocks_text,
    extract_email_files_text, extract_thread_ts_from_url, has_image_blocks, is_image_mimetype,
    is_text_mimetype, is_unfurling_enabled, markdown_to_blocks, now_unix_secs, parse_flexible_date,
    parse_limit_or_duration, parse_permalink, parse_time_arg, split_and_build_search_query,
    ts_to_iso, unix_to_iso,
};

#[test]
fn timestamps_and_civil_dates() {
    assert!(now_unix_secs() > 1_700_000_000);
    assert_eq!(unix_to_iso(0), "1970-01-01T00:00:00Z");
    assert_eq!(unix_to_iso(-86_400), "1969-12-31T00:00:00Z");
    assert_eq!(ts_to_iso("1733900000.123456"), "2024-12-11T06:53:20Z");
    assert_eq!(ts_to_iso("not-a-ts"), "1970-01-01T00:00:00Z");
    assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
    assert_eq!(civil_from_days(days_from_civil(2026, 1, 1)), (2026, 1, 1));
    assert_eq!(civil_from_days(days_from_civil(1969, 2, 15)), (1969, 2, 15));
}

#[test]
fn parse_time_arg_and_limit_expressions() {
    let now = 1_797_000_000u64; // 2026-12-11T14:40:00Z
    assert_eq!(
        parse_time_arg("1733900000.123456", now).unwrap(),
        "1733900000.123456"
    );
    assert_eq!(
        parse_time_arg("30s", now).unwrap(),
        format!("{}.000000", now - 30)
    );
    assert_eq!(
        parse_time_arg("15m", now).unwrap(),
        format!("{}.000000", now - 900)
    );
    assert_eq!(
        parse_time_arg("2h", now).unwrap(),
        format!("{}.000000", now - 7200)
    );
    assert_eq!(
        parse_time_arg("3d", now).unwrap(),
        format!("{}.000000", now - 3 * 86_400)
    );
    assert_eq!(
        parse_time_arg("1w", now).unwrap(),
        format!("{}.000000", now - 7 * 86_400)
    );
    assert_eq!(
        parse_time_arg("2026-01-01", now).unwrap(),
        "1767225600.000000"
    );

    assert_eq!(parse_time_arg("", now).unwrap_err().code, 2);
    assert_eq!(parse_time_arg("2026-02-30", now).unwrap_err().code, 2);
    assert_eq!(parse_time_arg("10x", now).unwrap_err().code, 2);
    assert_eq!(parse_time_arg("1.2.3", now).unwrap_err().code, 2);

    assert_eq!(
        parse_limit_or_duration("50", now).unwrap(),
        HistoryLimit::Count(50)
    );
    assert_eq!(
        parse_limit_or_duration("500", now).unwrap(),
        HistoryLimit::Count(200)
    );
    assert_eq!(parse_limit_or_duration("0", now).unwrap_err().code, 2);
    assert_eq!(parse_limit_or_duration("", now).unwrap_err().code, 2);
    assert_eq!(parse_limit_or_duration("5x", now).unwrap_err().code, 2);

    let d1 = parse_limit_or_duration("1d", now).unwrap();
    assert!(matches!(d1, HistoryLimit::Duration { .. }));
    let w1 = parse_limit_or_duration("1w", now).unwrap();
    assert!(matches!(w1, HistoryLimit::Duration { .. }));

    // Month-end clamping: 2026-03-31 minus 1m => 2026-02-28.
    let mar31 = (days_from_civil(2026, 3, 31) * 86_400 + 3600) as u64;
    let m1 = parse_limit_or_duration("1m", mar31).unwrap();
    let feb28 = days_from_civil(2026, 2, 28) * 86_400;
    assert_eq!(
        m1,
        HistoryLimit::Duration {
            oldest: format!("{feb28}.000000"),
            latest: format!("{mar31}.000000"),
        }
    );
}

#[test]
fn flexible_dates_and_date_filter_validation() {
    let now = days_from_civil(2026, 12, 11) * 86_400 + 3600;
    assert_eq!(parse_flexible_date("today", now).unwrap().1, "2026-12-11");
    assert_eq!(
        parse_flexible_date("Yesterday", now).unwrap().1,
        "2026-12-10"
    );
    assert_eq!(
        parse_flexible_date("tomorrow", now).unwrap().1,
        "2026-12-12"
    );
    assert_eq!(
        parse_flexible_date("5 days ago", now).unwrap().1,
        "2026-12-06"
    );
    assert_eq!(
        parse_flexible_date("1 day ago", now).unwrap().1,
        "2026-12-10"
    );

    assert_eq!(
        parse_flexible_date("2026-07-04", now).unwrap().1,
        "2026-07-04"
    );
    assert_eq!(
        parse_flexible_date("2026/07/04", now).unwrap().1,
        "2026-07-04"
    );
    assert_eq!(
        parse_flexible_date("07-04-2026", now).unwrap().1,
        "2026-07-04"
    );
    assert_eq!(
        parse_flexible_date("25/12/2026", now).unwrap().1,
        "2026-12-25"
    );
    assert_eq!(
        parse_flexible_date("2026 July", now).unwrap().1,
        "2026-07-01"
    );
    assert_eq!(
        parse_flexible_date("March 2026", now).unwrap().1,
        "2026-03-01"
    );
    assert_eq!(
        parse_flexible_date("2 Jan 2026", now).unwrap().1,
        "2026-01-02"
    );
    assert_eq!(
        parse_flexible_date("Feb 14, 2026", now).unwrap().1,
        "2026-02-14"
    );
    assert_eq!(
        parse_flexible_date("April 1 2026", now).unwrap().1,
        "2026-04-01"
    );
    assert_eq!(
        parse_flexible_date("May 5 2026", now).unwrap().1,
        "2026-05-05"
    );
    assert_eq!(
        parse_flexible_date("June 6 2026", now).unwrap().1,
        "2026-06-06"
    );
    assert_eq!(
        parse_flexible_date("Aug 8 2026", now).unwrap().1,
        "2026-08-08"
    );
    assert_eq!(
        parse_flexible_date("Sept 9 2026", now).unwrap().1,
        "2026-09-09"
    );
    assert_eq!(
        parse_flexible_date("Oct 10 2026", now).unwrap().1,
        "2026-10-10"
    );
    assert_eq!(
        parse_flexible_date("Nov 11 2026", now).unwrap().1,
        "2026-11-11"
    );
    assert_eq!(
        parse_flexible_date("2026-Dec-25", now).unwrap().1,
        "2026-12-25"
    );

    assert_eq!(parse_flexible_date("", now).unwrap_err().code, 2);
    assert_eq!(parse_flexible_date("not a date", now).unwrap_err().code, 2);
    assert_eq!(parse_flexible_date("2026-00-10", now).unwrap_err().code, 2);
    assert_eq!(parse_flexible_date("2026-02-30", now).unwrap_err().code, 2);
    assert_eq!(parse_flexible_date("31/31/2026", now).unwrap_err().code, 2);
    assert_eq!(parse_flexible_date("2026 Foo", now).unwrap_err().code, 2);

    assert_eq!(
        build_date_filters(None, None, Some("today"), None, now).unwrap(),
        vec![("on", "2026-12-11".into())]
    );
    assert_eq!(
        build_date_filters(None, None, None, Some("July 2026"), now).unwrap(),
        vec![("during", "2026-07-01".into())]
    );
    assert_eq!(
        build_date_filters(Some("2026-12-11"), Some("2026-12-01"), None, None, now).unwrap(),
        vec![
            ("before", "2026-12-11".into()),
            ("after", "2026-12-01".into()),
        ]
    );
    assert_eq!(
        build_date_filters(Some("2026-12-01"), None, Some("2026-12-02"), None, now)
            .unwrap_err()
            .code,
        2
    );
    assert_eq!(
        build_date_filters(Some("2026-12-01"), None, None, Some("July 2026"), now)
            .unwrap_err()
            .code,
        2
    );
    assert_eq!(
        build_date_filters(Some("2026-12-01"), Some("2026-12-10"), None, None, now)
            .unwrap_err()
            .code,
        2
    );
}

#[test]
fn permalinks_search_query_unfurling_and_cursors() {
    let (ch, ts, thread) = parse_permalink(
        "https://acme.slack.com/archives/C01ABC234/p1733900000123456?thread_ts=1733899000.000100&cid=C01ABC234",
    )
    .unwrap();
    assert_eq!(ch, "C01ABC234");
    assert_eq!(ts, "1733900000.123456");
    assert_eq!(thread.as_deref(), Some("1733899000.000100"));
    assert_eq!(extract_thread_ts_from_url("not a url"), None);
    assert_eq!(parse_permalink("https://example.com/foo"), None);

    let q = split_and_build_search_query(
        "deploy has:link in:#infra from:@alice from:@alice",
        &[
            ("is", "thread".into()),
            ("in", "#infra".into()),
            ("after", "2026-12-01".into()),
        ],
    );
    assert_eq!(
        q,
        "deploy has:link is:thread in:#infra from:@alice after:2026-12-01"
    );

    // Unfurling security checks.
    assert!(!is_unfurling_enabled("https://github.com/a", ""));
    assert!(!is_unfurling_enabled("https://github.com/a", "false"));
    assert!(!is_unfurling_enabled("https://github.com/a", "0"));
    assert!(!is_unfurling_enabled("https://github.com/a", "no"));
    assert!(is_unfurling_enabled("https://github.com/a", "true"));
    assert!(is_unfurling_enabled("https://github.com/a", "1"));
    assert!(is_unfurling_enabled("https://github.com/a", "yes"));
    assert!(!is_unfurling_enabled("https://github.com/a", " , "));
    assert!(!is_unfurling_enabled(
        "plain message no links",
        "github.com"
    ));
    assert!(is_unfurling_enabled(
        "see https://docs.github.com/x and https://github.com/y",
        "github.com"
    ));
    // Mixed trusted + untrusted MUST disable unfurling!
    assert!(!is_unfurling_enabled(
        "see https://github.com/x and https://evil.example.com/y",
        "github.com"
    ));
    assert!(!is_unfurling_enabled("bad url https://:bad", "github.com"));
    assert!(!is_unfurling_enabled(
        "bad url http:///nohost",
        "github.com"
    ));

    let cur = encode_cursor("page", 3);
    assert_eq!(decode_cursor(&cur, "page").unwrap(), 3);
    assert_eq!(decode_cursor("!!!bad!!!", "page").unwrap_err().code, 2);
    assert_eq!(
        decode_cursor(&encode_cursor("offset", 3), "page")
            .unwrap_err()
            .code,
        2
    );
    assert_eq!(
        decode_cursor(
            &base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [0xff, 0xfe]),
            "page"
        )
        .unwrap_err()
        .code,
        2
    );
    assert_eq!(
        decode_cursor(
            &base64::Engine::encode(&base64::engine::general_purpose::STANDARD, "nocolon"),
            "page"
        )
        .unwrap_err()
        .code,
        2
    );
    assert_eq!(
        decode_cursor(
            &base64::Engine::encode(&base64::engine::general_purpose::STANDARD, "page:abc"),
            "page"
        )
        .unwrap_err()
        .code,
        2
    );
}

#[test]
fn slack_text_blocks_attachments_email_markdown_and_mimetypes() {
    let cleaned = clean_slack_text(
        "hi <@U1> <@U2|bob> in <#C1|ops> <#C2> <#C3> <!here> <!subteam^S1|@eng> <https://a.com|A> <https://b.com|https://b.com> &amp; &lt;ok&gt;",
        |id| {
            if id == "U1" {
                "alice".into()
            } else {
                id.into()
            }
        },
        |cid| {
            if cid == "C2" {
                Some("infra".into())
            } else {
                None
            }
        },
    );
    assert_eq!(
        cleaned,
        "hi @alice @bob in #ops #infra #C3 @here @eng A (https://a.com) https://b.com & <ok>"
    );

    let blocks = json!([
        {"type": "header", "text": {"type": "plain_text", "text": "Incident Alert"}},
        {
            "type": "section",
            "text": {"type": "mrkdwn", "text": "Cluster degraded"},
            "fields": [{"type": "mrkdwn", "text": "Region: us-east"}]
        },
        {
            "type": "rich_text",
            "elements": [
                {
                    "type": "rich_text_section",
                    "elements": [
                        {"type": "text", "text": "Check "},
                        {"type": "link", "url": "https://runbook.local", "text": "runbook"},
                        {"type": "text", "text": " "},
                        {"type": "link", "url": "https://raw.local"},
                        {"type": "text", "text": " "},
                        {"type": "broadcast", "range": "here"},
                        {"type": "user", "user_id": "U1"},
                        {"type": "channel", "channel_id": "C2"},
                        {"type": "emoji", "name": "fire"},
                        {"type": "unknown_inline"}
                    ]
                },
                {
                    "type": "rich_text_list",
                    "elements": [
                        {"type": "rich_text_quote", "elements": [{"type": "text", "text": "quoted"}]},
                        {"type": "rich_text_preformatted", "elements": [{"type": "text", "text": "code"}]},
                        {"type": "unknown_elem"}
                    ]
                }
            ]
        },
        {"type": "context", "elements": [{"type": "mrkdwn", "text": "footer ctx"}]},
        {"type": "image", "image_url": "https://img.local/a.png"},
        {"type": "divider"}
    ]);
    let bt = extract_blocks_text(&blocks);
    assert!(bt.contains("Incident Alert"));
    assert!(bt.contains("Cluster degraded"));
    assert!(bt.contains("Region: us-east"));
    assert!(bt.contains("Check runbook https://raw.local @here<@U1><#C2>:fire:"));
    assert!(bt.contains("quoted code"));
    assert!(bt.contains("footer ctx"));
    assert!(has_image_blocks(&blocks));
    assert!(!has_image_blocks(&json!([])));
    assert_eq!(extract_blocks_text(&json!("not-array")), "");

    let atts = json!([
        {
            "title": "PR #1",
            "title_link": "https://github.com/x/1",
            "author_name": "mike",
            "pretext": "New PR",
            "text": "Fixes bug",
            "fields": [
                {"title": "Env", "value": "prod"},
                {"title": "OnlyTitle", "value": ""},
                {"title": "", "value": "OnlyVal"},
                {"title": "", "value": ""}
            ],
            "footer": "GitHub",
            "ts": 1733900000,
            "blocks": [{"type": "header", "text": {"type": "plain_text", "text": "Nested"}}]
        },
        {
            "title": "PlainTitle",
            "fallback": "Fallback body",
            "footer": "BotNoTs"
        },
        {
            "footer": "BotStrTs",
            "ts": "1733900000.000000"
        },
        {
            "footer": "BotEmptyTs",
            "ts": null
        },
        {}
    ]);
    let at = extract_attachments_text(&atts);
    assert!(at.contains("Title: [PR #1](https://github.com/x/1)"));
    assert!(at.contains("Author: mike"));
    assert!(at.contains("Pretext: New PR"));
    assert!(at.contains("Text: Fixes bug"));
    assert!(at.contains("Env: prod"));
    assert!(at.contains("OnlyTitle"));
    assert!(at.contains("OnlyVal"));
    assert!(at.contains("Footer: GitHub @ 2024-12-11T06:53:20Z"));
    assert!(at.contains("Blocks: Nested"));
    assert!(at.contains("Title: PlainTitle; Text: Fallback body; Footer: BotNoTs"));
    assert!(at.contains("Footer: BotStrTs @ 2024-12-11T06:53:20Z"));
    assert!(at.contains("Footer: BotEmptyTs"));
    assert_eq!(extract_attachments_text(&json!(null)), "");

    let files = json!([
        {"filetype": "png", "name": "pic.png"},
        {
            "filetype": "email",
            "from": [{"name": "Alice", "address": "a@example.com"}],
            "cc": [
                {"name": "Bob", "address": ""},
                {"name": "", "address": "c@example.com"},
                {"name": "", "address": ""}
            ],
            "subject": "Quarterly Update"
        },
        {
            "mode": "email",
            "title": "Fallback Subject"
        }
    ]);
    let et = extract_email_files_text(&files);
    assert_eq!(
        et,
        "Email, From: Alice - a at example.com, CC: Bob/c at example.com, Subject: Quarterly Update Email, Subject: Fallback Subject"
    );
    assert_eq!(extract_email_files_text(&json!(null)), "");
    assert_eq!(
        extract_email_files_text(&json!([
            {"filetype": "email", "subject": "", "from": [], "plain_text": ""}
        ])),
        ""
    );

    // Additional edge cases for complete branch coverage of format helpers.
    assert!(parse_time_arg("x", 1_700_000_000).is_err());
    assert!(parse_time_arg("5x", 1_700_000_000).is_err());
    assert!(parse_limit_or_duration("x", 1_700_000_000).is_err());
    assert!(parse_limit_or_duration("0d", 1_700_000_000).is_err());
    assert!(parse_limit_or_duration("5x", 1_700_000_000).is_err());
    assert!(parse_flexible_date("12-12-26", 1_700_000_000).is_err());
    assert!(parse_flexible_date("31-31-2026", 1_700_000_000).is_err());
    assert!(build_date_filters(None, None, Some("not-a-date"), None, 1_700_000_000).is_err());
    assert!(build_date_filters(None, None, None, Some("not-a-date"), 1_700_000_000).is_err());
    assert!(build_date_filters(Some("not-a-date"), None, None, None, 1_700_000_000).is_err());
    assert!(build_date_filters(None, Some("not-a-date"), None, None, 1_700_000_000).is_err());

    let labeled = clean_slack_text(
        "<@U1|alice_lbl> <#C1|gen> <#C999>",
        |_| "ignored".into(),
        |_| None,
    );
    assert_eq!(labeled, "@alice_lbl #gen #C999");

    // Empty / missing sub-structures inside Block Kit JSON.
    let sparse_blocks = json!([
        {"type": "header"},
        {"type": "section", "fields": [{"text": ""}]},
        {"type": "section"},
        {"type": "rich_text"},
        {"type": "rich_text", "elements": [
            {"type": "rich_text_section"},
            {"type": "rich_text_section", "elements": [
                {"type": "text"},
                {"type": "link"},
                {"type": "broadcast"},
                {"type": "user"},
                {"type": "channel"},
                {"type": "emoji"}
            ]},
            {"type": "rich_text_list"},
            {"type": "rich_text_list", "elements": []}
        ]},
        {"type": "context"},
        {"type": "context", "elements": [{"type": "plain_text", "text": ""}]}
    ]);
    assert_eq!(extract_blocks_text(&sparse_blocks), "");

    let md = markdown_to_blocks("# Heading\n\nLine 1\nLine 2\n---\nAfter").unwrap();
    let arr = md.as_array().unwrap();
    assert_eq!(arr[0]["type"], "header");
    assert_eq!(arr[1]["type"], "section");
    assert_eq!(arr[2]["type"], "divider");
    assert_eq!(arr[3]["type"], "section");

    assert!(is_image_mimetype("image/png"));
    assert!(!is_image_mimetype("text/plain"));
    assert!(is_text_mimetype("text/csv"));
    assert!(is_text_mimetype("application/json"));
    assert!(!is_text_mimetype("application/pdf"));

    let e = SlackError::general("boom");
    assert_eq!(format!("{e}"), "boom");
}

#[test]
fn time_and_limit_with_non_ascii_unit_are_usage_errors_not_panics() {
    for input in ["7д", "1ä", "5–", "ä"] {
        assert_eq!(
            parse_time_arg(input, 1_700_000_000).unwrap_err().code,
            2,
            "since={input}"
        );
        assert_eq!(
            parse_limit_or_duration(input, 1_700_000_000)
                .unwrap_err()
                .code,
            2,
            "limit={input}"
        );
    }
    assert!(parse_time_arg("30m", 1_700_000_000).is_ok());
}

#[test]
fn markdown_fences_stay_verbatim_in_one_section() {
    let md = "Intro\n```bash\n# install\nmake\n\n---\nmake test\n```\nAfter";
    let blocks = markdown_to_blocks(md).unwrap();
    let arr = blocks.as_array().unwrap();
    assert_eq!(arr.len(), 3, "{blocks:#}");
    assert!(arr.iter().all(|b| b["type"] == "section"));
    assert_eq!(
        arr[1]["text"]["text"],
        "```\n# install\nmake\n\n---\nmake test\n```"
    );

    // A long fence is split, and every chunk is wrapped so it renders as code.
    let long = format!("```\n{}\n{}\n```", "a".repeat(2500), "b".repeat(2500));
    let arr = markdown_to_blocks(&long).unwrap();
    let arr = arr.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    for b in arr {
        let t = b["text"]["text"].as_str().unwrap();
        assert!(t.starts_with("```\n") && t.ends_with("\n```"));
        assert!(t.chars().count() <= 3000);
    }

    // An unclosed fence runs to the end of the message.
    let arr = markdown_to_blocks("```\n# not a header").unwrap();
    assert_eq!(arr[0]["text"]["text"], "```\n# not a header\n```");
}

#[test]
fn escaped_entities_decode_once() {
    let out = clean_slack_text(
        "use &amp;lt;br&amp;gt; &amp;amp; &lt;b&gt;",
        |u| u.to_string(),
        |_| None,
    );
    assert_eq!(out, "use &lt;br&gt; &amp; <b>");
}
