mod common;

use std::fs;
use std::path::Path;

use aes::Aes128;
use cbc::cipher::{BlockModeEncrypt, KeyIvInit, block_padding::Pkcs7};
use common::{MockSlackServer, TempDir};
use rusqlite::Connection;
use serde_json::json;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use slack::session::{
    KeychainSource, SlackSession, TABLE_MAGIC, block_entries, decrypt_cookie_with_password,
    discover_sessions_in, find_tokens, read_block, read_cookie_row, read_varint,
    select_session_from, slack_data_root_from, table_values,
};

type Aes128CbcEnc = cbc::Encryptor<Aes128>;

fn write_varint(out: &mut Vec<u8>, mut v: usize) {
    loop {
        let mut b = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            b |= 0x80;
        }
        out.push(b);
        if v == 0 {
            break;
        }
    }
}

fn build_leveldb_block(entries: &[(&[u8], &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut prev: &[u8] = &[];
    for (k, v) in entries {
        let shared = prev
            .iter()
            .zip(k.iter())
            .take_while(|(a, b)| a == b)
            .count();
        let non_shared = k.len() - shared;
        write_varint(&mut out, shared);
        write_varint(&mut out, non_shared);
        write_varint(&mut out, v.len());
        out.extend_from_slice(&k[shared..]);
        out.extend_from_slice(v);
        prev = k;
    }
    // Single restart point at offset 0 + restart_count = 1.
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out
}

fn build_sstable(blocks: &[(&[u8], Vec<u8>, bool)]) -> Vec<u8> {
    let mut file = Vec::new();
    let mut index_entries: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    for (key, raw_block, compress) in blocks {
        let offset = file.len();
        let payload = if *compress {
            snap::raw::Encoder::new().compress_vec(raw_block).unwrap()
        } else {
            raw_block.clone()
        };
        let size = payload.len();
        file.extend_from_slice(&payload);
        file.push(if *compress { 1 } else { 0 });
        file.extend_from_slice(&[0u8; 4]); // CRC placeholder

        let mut handle = Vec::new();
        write_varint(&mut handle, offset);
        write_varint(&mut handle, size);
        index_entries.push((key.to_vec(), handle));
    }

    let index_refs: Vec<(&[u8], &[u8])> = index_entries
        .iter()
        .map(|(k, v)| (k.as_slice(), v.as_slice()))
        .collect();
    let index_block = build_leveldb_block(&index_refs);
    let index_offset = file.len();
    let index_size = index_block.len();
    file.extend_from_slice(&index_block);
    file.push(0); // uncompressed
    file.extend_from_slice(&[0u8; 4]);

    let mut footer = Vec::new();
    // metaindex handle (0, 0)
    write_varint(&mut footer, 0);
    write_varint(&mut footer, 0);
    // index handle
    write_varint(&mut footer, index_offset);
    write_varint(&mut footer, index_size);
    footer.resize(40, 0);
    footer.extend_from_slice(&TABLE_MAGIC);
    file.extend_from_slice(&footer);
    file
}

fn encrypt_chrome_cookie(
    host: &str,
    cookie_val: &[u8],
    schema_version: i64,
    password: &[u8],
    prefix: &[u8],
) -> Vec<u8> {
    let key = pbkdf2::pbkdf2_hmac_array::<Sha1, 16>(password, b"saltysalt", 1003);
    let mut plain = Vec::new();
    if schema_version >= 24 {
        plain.extend_from_slice(&Sha256::digest(host.as_bytes()));
    }
    plain.extend_from_slice(cookie_val);
    let iv = [b' '; 16];
    let mut buf = vec![0u8; plain.len() + 16];
    buf[..plain.len()].copy_from_slice(&plain);
    let ct = Aes128CbcEnc::new(&key.into(), &iv.into())
        .encrypt_padded::<Pkcs7>(&mut buf, plain.len())
        .unwrap();
    let mut out = prefix.to_vec();
    out.extend_from_slice(ct);
    out
}

fn write_cookies_db(
    root: &Path,
    schema_version: i64,
    host: &str,
    value: &str,
    encrypted: &[u8],
    expires_utc: i64,
) {
    let db_path = root.join("Cookies");
    let _ = fs::remove_file(&db_path);
    let conn = Connection::open(&db_path).unwrap();
    conn.execute("CREATE TABLE meta (key TEXT, value TEXT)", [])
        .unwrap();
    conn.execute(
        "INSERT INTO meta (key, value) VALUES ('version', ?1)",
        [schema_version.to_string()],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE cookies (host_key TEXT, name TEXT, path TEXT, value TEXT, encrypted_value BLOB, expires_utc INTEGER, last_access_utc INTEGER)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO cookies VALUES (?1, 'd', '/', ?2, ?3, ?4, 100)",
        rusqlite::params![host, value, encrypted, expires_utc],
    )
    .unwrap();
}

#[test]
fn leveldb_parser_reads_uncompressed_snappy_and_log_tokens_and_rejects_corrupt() {
    let tmp = TempDir::new("leveldb");
    let ldb_dir = tmp.path.join("Local Storage/leveldb");
    fs::create_dir_all(&ldb_dir).unwrap();

    let tok1 = "xoxc-111111111111-222222222222-333333333333-abcdef1234";
    let tok2 = "xoxc-999999999999-888888888888-777777777777-fedcba9876";
    let tok3 = "xoxc-555555555555-666666666666-777777777777-1234567890";

    let b1 = build_leveldb_block(&[
        (b"slack:key1", tok1.as_bytes()),
        (b"slack:key2", b"short xoxc-123456789012"),
    ]);
    let b2 = build_leveldb_block(&[(b"slack:key3", tok2.as_bytes())]);
    let sstable = build_sstable(&[(b"k1", b1, false), (b"k2", b2, true)]);
    fs::write(ldb_dir.join("000001.ldb"), &sstable).unwrap();
    fs::write(ldb_dir.join("000002.log"), format!("prefix {tok3} suffix")).unwrap();
    fs::write(ldb_dir.join("000003.ldb"), b"too short").unwrap();
    fs::write(ldb_dir.join("ignore.txt"), tok1).unwrap();

    let found = find_tokens(&tmp.path);
    assert!(found.contains(tok1));
    assert!(found.contains(tok2));
    assert!(found.contains(tok3));
    assert_eq!(found.len(), 3);

    // Direct low-level edge cases for varint / block / table parsing.
    assert_eq!(read_varint(&[0x80, 0x80], 0), None);
    assert_eq!(read_block(&[1, 2, 3], 1, 5), None);
    assert_eq!(read_block(&[1, 2, 99], 0, 2), None); // unknown compression type
    assert_eq!(block_entries(&[1, 2]), None); // < 4 bytes
    assert_eq!(block_entries(&[0, 0, 0, 99]), None); // footer > len
    // shared > previous.len()
    let mut bad_block = vec![5u8, 1, 1, b'a', b'b'];
    bad_block.extend_from_slice(&0u32.to_le_bytes());
    bad_block.extend_from_slice(&1u32.to_le_bytes());
    assert_eq!(block_entries(&bad_block), None);
    assert_eq!(table_values(&tmp.path.join("missing.ldb")), None);
}

#[test]
fn cookie_decryption_sqlite_and_keychain_paths() {
    let tmp = TempDir::new("cookies");
    let pw = b"super-secret-keychain-pass";

    // Schema 24 with v10 prefix & valid host digest.
    let enc24 = encrypt_chrome_cookie(".slack.com", b"xoxd-decrypted-v24", 24, pw, b"v10");
    assert_eq!(
        decrypt_cookie_with_password(".slack.com", &enc24, 24, pw).unwrap(),
        "xoxd-decrypted-v24"
    );

    // Schema 24 host digest mismatch.
    assert_eq!(
        decrypt_cookie_with_password("evil.com", &enc24, 24, pw)
            .unwrap_err()
            .code,
        3
    );

    // Schema 20 with v11 prefix & without prefix.
    let enc20_v11 = encrypt_chrome_cookie(".slack.com", b"xoxd-v20-v11", 20, pw, b"v11");
    assert_eq!(
        decrypt_cookie_with_password(".slack.com", &enc20_v11, 20, pw).unwrap(),
        "xoxd-v20-v11"
    );
    let enc20_raw = encrypt_chrome_cookie(".slack.com", b"xoxd-v20-raw", 20, pw, b"");
    assert_eq!(
        decrypt_cookie_with_password(".slack.com", &enc20_raw, 20, pw).unwrap(),
        "xoxd-v20-raw"
    );

    // Wrong password => padding failure.
    assert_eq!(
        decrypt_cookie_with_password(".slack.com", &enc24, 24, b"wrong")
            .unwrap_err()
            .code,
        3
    );

    // Invalid UTF-8 after decryption.
    let enc_bad_utf8 = encrypt_chrome_cookie(".slack.com", &[0xff, 0xfe], 20, pw, b"v10");
    assert_eq!(
        decrypt_cookie_with_password(".slack.com", &enc_bad_utf8, 20, pw)
            .unwrap_err()
            .code,
        3
    );

    // SQLite DB reads & error paths.
    assert_eq!(
        read_cookie_row(&tmp.path, 1_700_000_000).unwrap_err().code,
        3
    );
    write_cookies_db(&tmp.path, 24, ".slack.com", "", &enc24, 0);
    let (host, val, enc, ver) = read_cookie_row(&tmp.path, 1_700_000_000).unwrap();
    assert_eq!(host, ".slack.com");
    assert!(val.is_empty());
    assert_eq!(enc, enc24);
    assert_eq!(ver, 24);

    // Expired cookie returns auth error.
    write_cookies_db(&tmp.path, 24, ".slack.com", "xoxd-old", &[], 1);
    assert_eq!(
        read_cookie_row(&tmp.path, 1_700_000_000).unwrap_err().code,
        3
    );

    // Corrupt/empty SQLite schema triggers query error.
    let bad_db = TempDir::new("bad-sql");
    Connection::open(bad_db.path.join("Cookies")).unwrap();
    assert_eq!(
        read_cookie_row(&bad_db.path, 1_700_000_000)
            .unwrap_err()
            .code,
        3
    );

    // KeychainSource command execution paths (no real macOS keychain touched!).
    let ok_kc = KeychainSource {
        program: "/bin/echo",
        args: &["my-pass"],
    };
    assert_eq!(ok_kc.read().unwrap(), b"my-pass");

    let fail_kc = KeychainSource {
        program: "/usr/bin/false",
        args: &[],
    };
    assert_eq!(fail_kc.read().unwrap_err().code, 3);

    let missing_kc = KeychainSource {
        program: "/nonexistent-slack-keychain-bin",
        args: &[],
    };
    assert_eq!(missing_kc.read().unwrap_err().code, 3);
}

#[test]
fn discover_and_select_sessions_end_to_end() {
    let server = MockSlackServer::start();
    let tok_valid = "xoxc-111111111111-222222222222-333333333333-valid00001";
    let tok_invalid = "xoxc-111111111111-222222222222-333333333333-invalid002";
    let tok_missing_team = "xoxc-111111111111-222222222222-333333333333-noteam0003";
    let tok_missing_user = "xoxc-111111111111-222222222222-333333333333-nouser0004";
    let tok_rate_limited = "xoxc-111111111111-222222222222-333333333333-ratelimit5";

    server.on_api("auth.test", move |req| {
        let auth = req
            .headers
            .get("authorization")
            .cloned()
            .unwrap_or_default();
        if auth.contains(tok_valid) {
            json!({
                "ok": true,
                "team_id": "T01ACME",
                "user_id": "U01ALICE",
                "team": "acme",
                "user": "alice",
                "url": "https://acme.slack.com/"
            })
        } else if auth.contains(tok_missing_team) {
            json!({"ok": true, "user_id": "U01"})
        } else if auth.contains(tok_missing_user) {
            json!({"ok": true, "team_id": "T01"})
        } else if auth.contains(tok_rate_limited) {
            json!({"ok": false, "error": "ratelimited"})
        } else {
            json!({"ok": false, "error": "invalid_auth"})
        }
    });

    let tmp = TempDir::new("discover");
    // Missing Slack data dir.
    assert_eq!(slack_data_root_from(&tmp.path).unwrap_err().code, 3);
    let slack_root = tmp.path.join("Library/Application Support/Slack");
    fs::create_dir_all(&slack_root).unwrap();
    assert_eq!(slack_data_root_from(&tmp.path).unwrap(), slack_root);

    // No tokens yet.
    let ok_kc = KeychainSource {
        program: "/bin/echo",
        args: &["pw"],
    };
    assert_eq!(
        discover_sessions_in(
            &slack_root,
            &format!("{}/api", server.base_url),
            &ok_kc,
            1_700_000_000
        )
        .unwrap_err()
        .code,
        3
    );

    // Write tokens + encrypted cookie.
    let ldb_dir = slack_root.join("Local Storage/leveldb");
    fs::create_dir_all(&ldb_dir).unwrap();
    fs::write(
        ldb_dir.join("000001.log"),
        format!("{tok_valid} {tok_invalid} {tok_missing_team} {tok_missing_user}"),
    )
    .unwrap();
    let enc = encrypt_chrome_cookie(".slack.com", b"xoxd-ok-cookie", 24, b"pw", b"v10");
    write_cookies_db(&slack_root, 24, ".slack.com", "", &enc, 0);

    let sessions = discover_sessions_in(
        &slack_root,
        &format!("{}/api", server.base_url),
        &ok_kc,
        1_700_000_000,
    )
    .unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].team_id, "T01ACME");
    assert_eq!(sessions[0].cookie, "xoxd-ok-cookie");

    // Plaintext cookie path as well.
    write_cookies_db(&slack_root, 24, ".slack.com", "xoxd-plain", &[], 0);
    let sessions2 = discover_sessions_in(
        &slack_root,
        &format!("{}/api", server.base_url),
        &ok_kc,
        1_700_000_000,
    )
    .unwrap();
    assert_eq!(sessions2[0].cookie, "xoxd-plain");
    assert_eq!(sessions2[0].unverified_error, None);

    // A rate-limited second token may be another workspace: the found session
    // is marked so selection without --team refuses to guess.
    fs::write(
        ldb_dir.join("000001.log"),
        format!("{tok_valid} {tok_rate_limited}"),
    )
    .unwrap();
    let partial = discover_sessions_in(
        &slack_root,
        &format!("{}/api", server.base_url),
        &ok_kc,
        1_700_000_000,
    )
    .unwrap();
    assert_eq!(partial.len(), 1);
    assert!(
        partial[0]
            .unverified_error
            .as_deref()
            .unwrap()
            .contains("rate limited")
    );
    let err = select_session_from(partial.clone(), None).unwrap_err();
    assert_eq!(err.code, 1);
    assert!(err.hint.unwrap().contains("--team"));
    assert_eq!(
        select_session_from(partial.clone(), Some("acme"))
            .unwrap()
            .team_id,
        "T01ACME"
    );
    // The unchecked token may be the requested team: not a plain "not found".
    assert_eq!(
        select_session_from(partial, Some("other"))
            .unwrap_err()
            .code,
        1
    );

    // Unreachable endpoint reports network error (code 1), not auth error (code 3).
    assert_eq!(
        discover_sessions_in(&slack_root, "http://127.0.0.1:1/api", &ok_kc, 1_700_000_000)
            .unwrap_err()
            .code,
        1
    );

    // select_session_from coverage.
    let s1 = SlackSession {
        token: "t1".into(),
        cookie: "c1".into(),
        team_id: "T01".into(),
        user_id: "U01".into(),
        team: "Alpha".into(),
        user: "u1".into(),
        url: "https://a.slack.com/".into(),
        unverified_error: None,
    };
    let s2 = SlackSession {
        token: "t2".into(),
        cookie: "c2".into(),
        team_id: "T02".into(),
        user_id: "U02".into(),
        team: "Beta".into(),
        user: "u2".into(),
        url: "https://b.slack.com/".into(),
        unverified_error: None,
    };
    assert_eq!(
        select_session_from(vec![s1.clone()], None).unwrap().team_id,
        "T01"
    );
    assert_eq!(
        select_session_from(vec![s1.clone(), s2.clone()], None)
            .unwrap_err()
            .code,
        2
    );
    assert_eq!(
        select_session_from(vec![s1.clone(), s2.clone()], Some("t02"))
            .unwrap()
            .team_id,
        "T02"
    );
    assert_eq!(
        select_session_from(vec![s1.clone(), s2.clone()], Some("beta"))
            .unwrap()
            .team_id,
        "T02"
    );
    assert_eq!(
        select_session_from(vec![s1], Some("missing"))
            .unwrap_err()
            .code,
        5
    );
    assert_eq!(select_session_from(vec![], None).unwrap_err().code, 3);

    // Additional LevelDB edge-case error paths.
    assert!(read_block(&[0u8; 4], usize::MAX, 1).is_none());
    assert!(block_entries(&[0xff, 0xff, 0xff, 0xff]).is_none()); // restart_count overflow
    // Truncated varints in block_entries (shared, added, value_size, overflow end).
    let mut bad_shared = vec![0x80u8];
    bad_shared.extend_from_slice(&0u32.to_le_bytes());
    assert!(block_entries(&bad_shared).is_none());
    let mut bad_added = vec![0x00, 0x80];
    bad_added.extend_from_slice(&0u32.to_le_bytes());
    assert!(block_entries(&bad_added).is_none());
    let mut bad_vsize = vec![0x00, 0x01, 0x80];
    bad_vsize.extend_from_slice(&0u32.to_le_bytes());
    assert!(block_entries(&bad_vsize).is_none());
    // Overflow checked_add on added/value_size.
    let mut ovf = vec![0x00];
    ovf.extend_from_slice(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01]); // u64::MAX
    ovf.push(0x01);
    ovf.extend_from_slice(&0u32.to_le_bytes());
    assert!(block_entries(&ovf).is_none());

    // Corrupt SSTables exercising table_values error branches.
    let mut bad_footer = vec![0x80u8; 40];
    bad_footer.extend_from_slice(&[0x57, 0xfb, 0x80, 0x8b, 0x24, 0x75, 0x47, 0xdb]);
    let bf_path = tmp.path.join("bad_footer.ldb");
    fs::write(&bf_path, &bad_footer).unwrap();
    assert!(table_values(&bf_path).is_none());

    let mut bad_index = vec![0u8; 40];
    bad_index[0] = 0; // meta off
    bad_index[1] = 0; // meta size
    bad_index[2] = 99; // index off out of bounds
    bad_index[3] = 5;
    bad_index.extend_from_slice(&[0x57, 0xfb, 0x80, 0x8b, 0x24, 0x75, 0x47, 0xdb]);
    let bi_path = tmp.path.join("bad_index.ldb");
    fs::write(&bi_path, &bad_index).unwrap();
    assert!(table_values(&bi_path).is_none());

    // discover_sessions_in error paths: missing cookies DB, failing keychain, corrupt encrypted cookie.
    let no_cookie_root = tmp.path.join("no_cookie");
    let nc_ldb = no_cookie_root.join("Local Storage/leveldb");
    fs::create_dir_all(&nc_ldb).unwrap();
    fs::write(nc_ldb.join("000001.log"), tok_valid).unwrap();
    assert_eq!(
        discover_sessions_in(
            &no_cookie_root,
            &format!("{}/api", server.base_url),
            &ok_kc,
            1_700_000_000
        )
        .unwrap_err()
        .code,
        3
    );

    write_cookies_db(&no_cookie_root, 24, ".slack.com", "", b"v10badcipher", 0);
    let fail_kc = KeychainSource {
        program: "/usr/bin/false",
        args: &[],
    };
    assert_eq!(
        discover_sessions_in(
            &no_cookie_root,
            &format!("{}/api", server.base_url),
            &fail_kc,
            1_700_000_000
        )
        .unwrap_err()
        .code,
        3
    );
    assert_eq!(
        discover_sessions_in(
            &no_cookie_root,
            &format!("{}/api", server.base_url),
            &ok_kc,
            1_700_000_000
        )
        .unwrap_err()
        .code,
        3
    );

    // Exercise production discover_sessions() & LiveClientFactory::discover_sessions safely via
    // isolated HOME subprocesses (zero access to real user Slack data, Keychain, or network).
    let bin = env!("CARGO_BIN_EXE_slack");
    // Clear the caller's SLACK_* settings so the subprocesses see only this test's HOME.
    let isolated = || {
        let mut cmd = std::process::Command::new(bin);
        for var in ["SLACK_HOME", "SLACK_CONFIG", "SLACK_CACHE_DIR"] {
            cmd.env_remove(var);
        }
        cmd
    };
    let no_home = isolated()
        .arg("whoami")
        .env_remove("HOME")
        .output()
        .unwrap();
    assert_eq!(no_home.status.code(), Some(2));

    let empty_home = tmp.path.join("empty_home");
    fs::create_dir_all(&empty_home).unwrap();
    let no_slack_dir = isolated()
        .arg("whoami")
        .env("HOME", &empty_home)
        .output()
        .unwrap();
    assert_eq!(no_slack_dir.status.code(), Some(3));

    let fake_home = tmp.path.join("fake_home");
    fs::create_dir_all(fake_home.join("Library/Application Support/Slack")).unwrap();
    let no_tokens = isolated()
        .arg("whoami")
        .env("HOME", &fake_home)
        .output()
        .unwrap();
    assert_eq!(no_tokens.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&no_tokens.stderr).contains("no Slack xoxc tokens"));
}
